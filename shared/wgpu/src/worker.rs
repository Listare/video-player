//! Keep the decoder and its native handles on a single owner thread.
#[path = "hls.rs"]
pub(crate) mod hls;
#[path = "reconnect.rs"]
pub(crate) mod reconnect;
#[path = "session.rs"]
pub mod session;
use crate::{
    ActiveTracks, Error, MediaInput, PlaybackInfo, Player, PlayerRequest, Repeat, Track,
    VideoFrame, VideoStreamInfo,
};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError, SyncSender, TrySendError},
    },
    time::Duration,
};
use video_player_core::CancellationToken;

/// Commands accepted while the input opens or plays.
#[derive(Debug, Clone)]
pub enum PlaybackCommand {
    /// Start the playback clock.
    Play,
    /// Freeze the playback clock.
    Pause,
    /// Seek in media time.
    Seek(Duration),
    /// Pause and advance a single frame.
    Step,
    /// Change playback speed.
    Speed(f32),
    /// Change linear audio gain.
    Volume(f32),
    /// Select a CPAL output name or return to the system default.
    AudioDevice(Option<Arc<str>>),
    /// Change an audio, video or subtitle track on the worker thread.
    SelectTrack(Track),
    /// Adjust decode and compressed cache targets.
    Buffer(crate::BufferPolicy),
    /// Change the HLS bandwidth ceiling in bits/s and reselect a variant.
    HlsBitrate(Option<u64>),
    /// Reopen at a delay from the live edge, clamped to the DVR window.
    LiveDelay(Duration),
    /// Set the repeat interval.
    Repeat(Repeat),
}

impl PlaybackCommand {
    fn apply(self, player: &mut Player) -> Result<(), Error> {
        match self {
            Self::HlsBitrate(_) | Self::LiveDelay(_) => {
                return Err(Error::Configuration("HLS management is disabled"));
            }
            Self::Play => player.play(),
            Self::Pause => player.pause(),
            Self::Seek(time) => player.seek(time)?,
            Self::Step => player.step_forward()?,
            Self::Speed(speed) => player.set_speed(speed)?,
            Self::AudioDevice(ref name) => player.set_audio_device(name.as_deref())?,
            Self::Volume(volume) => player.set_volume(volume)?,
            Self::SelectTrack(track) => player.select_track(track)?,
            Self::Buffer(policy) => player.set_buffer_policy(policy)?,
            Self::Repeat(repeat) => player.set_repeat(repeat)?,
        }
        Ok(())
    }
}

/// Last known state of a background player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerStage {
    /// Opening the source and discovering streams.
    Probing,
    /// Choosing a decoder and rendering the first frame.
    Preparing,
    /// Ready for playback commands. Consult the playback snapshot for status.
    Ready,
    /// Reopening an interrupted HTTP input and restoring its clock.
    Reconnecting,
    /// Cancelled or stopped after an error.
    Stopped,
}

/// Latest playback state. Frames and errors are consumed by polling.
pub struct WorkerUpdate {
    /// Latest HLS bandwidth and DVR window, when enabled.
    pub hls: Option<crate::HlsStatus>,
    /// Selected presentation adapter, device and queue when choosing across adapters.
    pub graphics: Option<Arc<(wgpu::Adapter, wgpu::Device, wgpu::Queue)>>,
    /// Current stage.
    pub stage: WorkerStage,
    /// Stream and track metadata once probing succeeds.
    pub video: Option<Arc<VideoStreamInfo>>,
    /// Actual stream selection after preparation.
    pub tracks: Option<ActiveTracks>,
    /// Latest clock and counters.
    pub playback: Option<PlaybackInfo>,
    /// Most recent unseen frame. Retain until presentation is submitted.
    pub frame: Option<VideoFrame>,
    /// Current subtitle text.
    pub subtitle: Option<Arc<str>>,
    /// Premultiplied raster overlay for styled and bitmap captions.
    pub overlay: Option<Arc<VideoFrame>>,
    /// Last decision taken by the active decoder.
    pub recovery: Option<crate::RecoveryAction>,
    /// Effective buffering targets.
    pub buffers: Option<crate::BufferPolicy>,
    /// Number of commands reflected in this snapshot, including rejected commands.
    pub processed: u64,
    /// Reconnect attempts since starting this item.
    pub reconnects: u8,
    /// Playback clock intent, also valid while seeking.
    pub playing: bool,
    /// Latest completed track change since polling.
    pub track_result: Option<(Track, Result<(), Error>)>,
    /// Requested output name, absent for the system default or no audio.
    pub audio_device: Option<Arc<str>>,
    /// Available outputs from the audio monitor.
    pub audio_devices: Arc<[String]>,
    /// Most recent failure to change outputs. The old output is retained.
    pub audio_device_error: Option<Error>,
    /// Latest command or playback error.
    pub error: Option<Error>,
}

/// Sendable player handle. Opening, decoding, audio and GPU conversion run
/// on the worker. The caller presents frames on the supplied wgpu device.
pub struct PlaybackWorker {
    commands: SyncSender<PlaybackCommand>,
    state: Arc<Mutex<WorkerUpdate>>,
    token: CancellationToken,
}

impl PlaybackWorker {
    /// Start paused. A Play command can be queued immediately. Dropping
    /// this handle cancels the request's token, including any shared clones.
    pub fn start(
        request: PlayerRequest,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, Error> {
        Self::start_at(request, device, queue, Duration::ZERO)
    }

    fn start_at(
        request: PlayerRequest,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        position: Duration,
    ) -> Result<Self, Error> {
        Self::spawn(request, Some((device.clone(), queue.clone())), position)
    }

    /// Choose the presentation device on the worker. Use WorkerUpdate.graphics
    /// to bind the UI to the chosen device before drawing the first texture.
    #[cfg(feature = "worker-adapters")]
    pub fn start_on_adapters(
        mut request: PlayerRequest,
        adapters: Vec<wgpu::Adapter>,
    ) -> Result<Self, Error> {
        if adapters.is_empty() {
            return Err(Error::Configuration("no presentation adapters"));
        }
        request.worker.adapters = adapters;
        Self::spawn(request, None, Duration::ZERO)
    }
    fn spawn(
        mut request: PlayerRequest,
        graphics: Option<(wgpu::Device, wgpu::Queue)>,
        position: Duration,
    ) -> Result<Self, Error> {
        let token = request
            .media
            .cancellation
            .get_or_insert_with(Default::default)
            .clone();
        let (commands, rx) = mpsc::sync_channel(32);
        let state = Arc::new(Mutex::new(WorkerUpdate {
            hls: None,
            graphics: None,
            stage: WorkerStage::Probing,
            video: None,
            tracks: None,
            playback: None,
            frame: None,
            subtitle: None,
            overlay: None,
            recovery: None,
            buffers: None,
            processed: 0,
            reconnects: 0,
            playing: false,
            track_result: None,
            audio_device: None,
            audio_devices: Default::default(),
            audio_device_error: None,
            error: None,
        }));
        let worker = Self {
            commands,
            state: state.clone(),
            token: token.clone(),
        };

        std::thread::Builder::new()
            .name("video-playback".into())
            .spawn(move || {
                let run = || -> Result<(), Error> {
                    let mut recovery = reconnect::Recovery::new(request, graphics, &state, &token);
                    let mut player = recovery.open()?;
                    if !position.is_zero() {
                        player.seek(position)?;
                    }
                    let mut pending: Option<PlaybackCommand> = None;
                    while !token.is_cancelled() {
                        let applied = pending.take().map(|command| {
                            let result = recovery.apply(command.clone(), &mut player);
                            if result.is_ok() && player.is_seeking() {
                                let stale = state.lock().unwrap().frame.take();
                                drop(stale);
                            }
                            (command, result)
                        });
                        let frame = recovery.update(&mut player).inspect_err(|_| {
                            state.lock().unwrap().recovery = player.last_recovery();
                        })?;
                        if player.is_finished() {
                            player.pause();
                        }
                        let info = player.playback_info();
                        let tracks = player.active_tracks();
                        let overlay = player.subtitle_frame();
                        let subtitle = player.subtitle_text().map(Arc::from);
                        // Only one unpresented texture is retained. Release replaced
                        // frames outside the lock so polling never waits for GPU work.
                        let old = {
                            let mut out = state.lock().unwrap();
                            out.stage = WorkerStage::Ready;
                            out.hls = recovery.status(info.position);
                            out.playing = player.is_playing();
                            if let Some((command, result)) = applied {
                                out.processed += 1;
                                match command {
                                    PlaybackCommand::AudioDevice(_) => {
                                        out.audio_device_error = result.err()
                                    }
                                    PlaybackCommand::SelectTrack(track) => {
                                        out.track_result = Some((track, result))
                                    }
                                    _ => {
                                        if let Err(error) = result {
                                            out.error = Some(error);
                                        }
                                    }
                                }
                            }
                            if out.video.as_ref().and_then(|v| v.index) != tracks.video {
                                out.video = Some(Arc::new(player.video_info().clone()));
                            }
                            if out.audio_device.as_deref() != player.audio_device() {
                                out.audio_device = player.audio_device().map(Arc::from);
                            }
                            out.audio_devices = player.audio_devices();
                            out.tracks = Some(tracks);
                            out.recovery = player.last_recovery();
                            out.buffers = Some(player.buffer_policy());
                            out.playback = Some(info);
                            out.subtitle = subtitle;
                            out.overlay = overlay;
                            frame.and_then(|frame| out.frame.replace(frame))
                        };
                        drop(old);
                        let delay = if player.is_seeking() {
                            0
                        } else if player.is_playing() {
                            4
                        } else {
                            100
                        };
                        match rx.recv_timeout(Duration::from_millis(delay)) {
                            Ok(command) => pending = Some(command),
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    Ok(())
                };
                let result = run();
                let mut out = state.lock().unwrap();
                out.stage = WorkerStage::Stopped;
                if !token.is_cancelled()
                    && let Err(error) = result
                {
                    out.error = Some(error);
                }
            })?;
        Ok(worker)
    }

    /// Enqueue a command without blocking. A full queue returns the command for retry.
    pub fn send(&self, command: PlaybackCommand) -> Result<(), TrySendError<PlaybackCommand>> {
        self.commands.try_send(command)
    }

    /// Take the newest frame and error, retaining the last known state.
    pub fn poll(&self) -> WorkerUpdate {
        let mut out = self.state.lock().unwrap();
        WorkerUpdate {
            hls: out.hls,
            graphics: out.graphics.clone(),
            stage: out.stage,
            video: out.video.clone(),
            playback: out.playback,
            tracks: out.tracks,
            frame: out.frame.take(),
            subtitle: out.subtitle.clone(),
            overlay: out.overlay.clone(),
            recovery: out.recovery,
            buffers: out.buffers,
            processed: out.processed,
            reconnects: out.reconnects,
            playing: out.playing,
            track_result: out.track_result.take(),
            audio_device: out.audio_device.clone(),
            audio_devices: out.audio_devices.clone(),
            audio_device_error: out.audio_device_error.take(),
            error: out.error.take(),
        }
    }

    /// Request shutdown and interrupt FFmpeg reads without joining the thread.
    pub fn cancel(&self) {
        self.token.cancel();
    }
}

impl Drop for PlaybackWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A queue of worker-backed sources with in-memory bookmarks. Polling
/// advances to the next source on natural completion.
pub struct Playlist {
    device: wgpu::Device,
    queue: wgpu::Queue,
    items: Vec<PlayerRequest>,
    positions: Vec<Duration>,
    current: usize,
    worker: PlaybackWorker,
}

impl Playlist {
    /// Open the first item paused. Each item receives a private cancellation token
    /// so navigating away does not cancel later visits to that item.
    pub fn new(
        items: Vec<PlayerRequest>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, Error> {
        let first = items
            .first()
            .ok_or(Error::Configuration("empty playlist"))?;
        let worker = Self::open(first, device, queue, Duration::ZERO)?;
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            positions: vec![Duration::ZERO; items.len()],
            items,
            current: 0,
            worker,
        })
    }

    fn open(
        item: &PlayerRequest,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        position: Duration,
    ) -> Result<PlaybackWorker, Error> {
        let mut request = item.clone();
        request.media.cancellation = item
            .media
            .cancellation
            .as_ref()
            .map(CancellationToken::child);
        PlaybackWorker::start_at(request, device, queue, position)
    }

    /// Capture the most recently polled positions.
    pub fn snapshot(&self) -> crate::PlaylistSnapshot {
        crate::PlaylistSnapshot::capture(self.current, &self.positions)
    }

    /// Reopen the saved item paused. Supply the original item order.
    pub fn from_snapshot(
        items: Vec<PlayerRequest>,
        snapshot: &crate::PlaylistSnapshot,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, Error> {
        let (current, positions) = snapshot.restore(items.len())?;
        let worker = Self::open(&items[current], device, queue, positions[current])?;
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            items,
            positions,
            current,
            worker,
        })
    }

    /// Zero-based current entry.
    pub fn current(&self) -> usize {
        self.current
    }

    /// Saved media positions, in playlist order. Completed items restart at zero.
    pub fn positions(&self) -> &[Duration] {
        &self.positions
    }

    /// Send a playback command to the active item.
    pub fn send(&self, command: PlaybackCommand) -> Result<(), TrySendError<PlaybackCommand>> {
        self.worker.send(command)
    }

    fn remember(&mut self, info: Option<PlaybackInfo>) {
        if let Some(info) = info {
            if info.status == crate::PlaybackStatus::Finished {
                self.positions[self.current] = Duration::ZERO;
            } else if info.duration.is_some() {
                self.positions[self.current] = info.position;
            }
        }
    }

    /// Switch to an item and start playing. Pass an explicit timestamp to
    /// override the saved position, including zero to start over.
    pub fn play_at(&mut self, index: usize, position: Option<Duration>) -> Result<(), Error> {
        let info = self.worker.state.lock().unwrap().playback;
        self.remember(info);
        let item = self
            .items
            .get(index)
            .ok_or(Error::Configuration("invalid playlist index"))?;
        let position = position.unwrap_or(self.positions[index]);
        let worker = Self::open(item, &self.device, &self.queue, position)?;
        worker
            .send(PlaybackCommand::Play)
            .map_err(|_| Error::Configuration("playlist playback unavailable"))?;
        self.positions[index] = position;
        self.current = index;
        self.worker = worker;
        Ok(())
    }

    /// Advance manually. Returns false at the last item.
    pub fn play_next(&mut self) -> Result<bool, Error> {
        if self.current + 1 >= self.items.len() {
            return Ok(false);
        }
        self.play_at(self.current + 1, None)?;
        Ok(true)
    }

    /// Take the latest state, saving the position and switching when finished.
    pub fn poll(&mut self) -> Result<WorkerUpdate, Error> {
        let update = self.worker.poll();
        self.remember(update.playback);
        if update.stage == WorkerStage::Ready
            && update.error.is_none()
            && update
                .playback
                .is_some_and(|p| p.status == crate::PlaybackStatus::Finished)
            && self.play_next()?
        {
            return Ok(self.worker.poll());
        }
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_is_send_and_sync() {
        fn assert_traits<T: Send + Sync>() {}
        assert_traits::<PlaybackWorker>();
    }
}

#[cfg(all(test, feature = "worker-adapters"))]
#[path = "p1_tests.rs"]
mod p1_tests;
