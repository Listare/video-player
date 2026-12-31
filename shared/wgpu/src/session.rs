//! Adapter for the two built-in control surfaces.
use super::*;
use crate::PlaybackStatus;
use std::collections::VecDeque;
use video_player_core::backend::PlaybackBackend;

#[doc(hidden)]
pub enum Session {
    Local(Box<Player>),
    Remote(Box<Remote>),
}

#[doc(hidden)]
pub struct Remote {
    worker: PlaybackWorker,
    device: wgpu::Device,
    queue: wgpu::Queue,
    video: Arc<VideoStreamInfo>,
    tracks: ActiveTracks,
    subtitle: Option<Arc<str>>,
    overlay: Option<Arc<VideoFrame>>,
    held: Option<VideoFrame>,
    audio_device: Option<Arc<str>>,
    audio_devices: Arc<[String]>,
    audio_error: Option<Error>,
    stage: WorkerStage,
    info: PlaybackInfo,
    playing: bool,
    sent: u64,
    processed: u64,
    pending: VecDeque<PlaybackCommand>,
    track_result: Option<(Track, Result<(), Error>)>,
}

impl Remote {
    fn enqueue(&mut self, command: PlaybackCommand) {
        use PlaybackCommand::*;
        // Coalesce consecutive slider changes while the decoder is busy.
        if matches!(
            (self.pending.back(), &command),
            (Some(Seek(_)), Seek(_))
                | (Some(Volume(_)), Volume(_))
                | (Some(Speed(_)), Speed(_))
                | (Some(Play | Pause), Play | Pause)
        ) {
            self.pending.pop_back();
        }
        self.pending.push_back(command);
        self.flush();
    }

    fn flush(&mut self) {
        while let Some(command) = self.pending.front() {
            if self.worker.send(command.clone()).is_err() {
                break;
            }
            self.sent += 1;
            self.pending.pop_front();
        }
    }

    fn busy(&self) -> bool {
        self.sent != self.processed
            || !self.pending.is_empty()
            || !matches!(self.stage, WorkerStage::Ready | WorkerStage::Stopped)
    }

    fn update(&mut self) -> Result<Option<VideoFrame>, Error> {
        self.flush();
        let out = self.worker.poll();
        self.stage = out.stage;
        self.audio_device = out.audio_device;
        self.audio_devices = out.audio_devices;
        if out.audio_device_error.is_some() {
            self.audio_error = out.audio_device_error;
        }
        if self.stage == WorkerStage::Reconnecting {
            self.info.status = PlaybackStatus::Buffering;
        }
        if let Some(error) = out.error {
            self.worker.cancel();
            self.playing = false;
            self.stage = WorkerStage::Stopped;
            return Err(error);
        }
        if out.stage == WorkerStage::Stopped {
            self.playing = false;
            return Err(Error::Source(crate::HookError::new(
                crate::HookErrorKind::Cancelled,
                "background playback was cancelled",
            )));
        }
        if let Some(video) = out.video {
            self.video = video;
        }
        if let Some(tracks) = out.tracks {
            self.tracks = tracks;
        }
        if let Some(frame) = out.frame {
            self.held = Some(frame);
        }
        self.processed = out.processed;
        self.track_result = out.track_result;
        if !self.busy()
            && let Some(info) = out.playback
        {
            self.info = info;
            self.playing = out.playing;
            self.subtitle = out.subtitle;
            self.overlay = out.overlay;
            return Ok(self.held.take());
        }
        Ok(None)
    }
}

impl Session {
    pub fn local(player: Player) -> Self {
        Self::Local(Box::new(player))
    }
    pub fn open(
        request: &PlayerRequest,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        background: bool,
    ) -> Result<Self, Error> {
        if !background {
            let input = MediaInput::open_with_options(&request.source, &request.media)?;
            return request
                .selection
                .select_on_device(input, device, queue, request.options)
                .map(Self::local);
        }
        let mut owned = request.clone();
        // Each retry owns its interrupt signal. Dropping an old session must
        // never cancel a new one built from the same request.
        owned.media.cancellation = request
            .media
            .cancellation
            .as_ref()
            .map(CancellationToken::child);
        let worker = PlaybackWorker::start(owned, device, queue)?;
        Ok(Self::Remote(Box::new(Remote {
            worker,
            device: device.clone(),
            queue: queue.clone(),
            video: Arc::default(),
            tracks: ActiveTracks {
                video: None,
                audio: None,
                subtitle: Track::SubtitlesOff,
                has_external: false,
                seekable: false,
            },
            subtitle: None,
            overlay: None,
            held: None,
            audio_device: None,
            audio_devices: Default::default(),
            audio_error: None,
            stage: WorkerStage::Probing,
            playing: false,
            sent: 0,
            processed: 0,
            pending: VecDeque::new(),
            track_result: None,
            info: PlaybackInfo {
                audio_channels: None,
                gpu_conversion: None,
                mixer_position: None,
                audio_latency: None,
                status: PlaybackStatus::Buffering,
                position: Duration::ZERO,
                duration: None,
                speed: 1.,
                volume: request.options.volume,
                video_buffered: Duration::ZERO,
                audio_buffered: None,
                queued_video_frames: 0,
                decoded_video_frames: 0,
                delivered_video_frames: 0,
                skipped_video_frames: 0,
                auto_decode_switches: 0,
                last_decoded_frame: None,
                input: Default::default(),
            },
        })))
    }
    pub fn player(&self) -> Option<&Player> {
        if let Self::Local(p) = self {
            Some(p)
        } else {
            None
        }
    }
    pub fn player_mut(&mut self) -> Option<&mut Player> {
        if let Self::Local(p) = self {
            Some(p)
        } else {
            None
        }
    }
    pub fn stage(&self) -> Option<WorkerStage> {
        if let Self::Remote(r) = self {
            Some(r.stage)
        } else {
            None
        }
    }
    pub fn cancel(&self) {
        if let Self::Remote(r) = self {
            r.worker.cancel()
        }
    }
    pub fn device(&self) -> &wgpu::Device {
        match self {
            Self::Local(p) => p.device(),
            Self::Remote(r) => &r.device,
        }
    }
    pub fn queue(&self) -> &wgpu::Queue {
        match self {
            Self::Local(p) => p.queue(),
            Self::Remote(r) => &r.queue,
        }
    }
    pub fn video_info(&self) -> &VideoStreamInfo {
        match self {
            Self::Local(p) => p.video_info(),
            Self::Remote(r) => &r.video,
        }
    }
    pub fn active_tracks(&self) -> ActiveTracks {
        match self {
            Self::Local(p) => p.active_tracks(),
            Self::Remote(r) => r.tracks,
        }
    }
    pub fn playback_info(&self) -> PlaybackInfo {
        match self {
            Self::Local(p) => p.playback_info(),
            Self::Remote(r) => r.info,
        }
    }
    pub fn subtitle_frame(&mut self) -> Option<Arc<VideoFrame>> {
        match self {
            Self::Local(p) => p.subtitle_frame(),
            Self::Remote(r) => r.overlay.clone(),
        }
    }
    pub fn step_forward(&mut self) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.step_forward(),
            Self::Remote(r) => {
                r.enqueue(PlaybackCommand::Step);
                Ok(())
            }
        }
    }
    pub fn set_repeat(&mut self, repeat: Repeat) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.set_repeat(repeat),
            Self::Remote(r) => {
                r.enqueue(PlaybackCommand::Repeat(repeat));
                Ok(())
            }
        }
    }
    pub fn subtitle_text(&self) -> Option<String> {
        match self {
            Self::Local(p) => p.subtitle_text(),
            Self::Remote(r) => r.subtitle.as_deref().map(str::to_owned),
        }
    }
    pub fn update(&mut self) -> Result<Option<VideoFrame>, Error> {
        match self {
            Self::Local(p) => p.update(),
            Self::Remote(r) => r.update(),
        }
    }
    pub fn set_audio_device(&mut self, name: Option<&str>) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.set_audio_device(name),
            Self::Remote(r) => {
                r.audio_error = None;
                r.enqueue(PlaybackCommand::AudioDevice(name.map(Arc::from)));
                Ok(())
            }
        }
    }
    pub fn audio_devices(&self) -> Arc<[String]> {
        match self {
            Self::Local(p) => p.audio_devices(),
            Self::Remote(r) => r.audio_devices.clone(),
        }
    }
    pub fn audio_device(&self) -> Option<&str> {
        match self {
            Self::Local(p) => p.audio_device(),
            Self::Remote(r) => r.audio_device.as_deref(),
        }
    }
    pub fn take_audio_device_error(&mut self) -> Option<Error> {
        match self {
            Self::Local(_) => None,
            Self::Remote(r) => r.audio_error.take(),
        }
    }
    pub fn select_track(&mut self, track: Track) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.select_track(track),
            Self::Remote(r) => {
                r.enqueue(PlaybackCommand::SelectTrack(track));
                Ok(())
            }
        }
    }
    pub fn track_result(&mut self) -> Option<(Track, Result<(), Error>)> {
        match self {
            Self::Local(_) => None,
            Self::Remote(r) => r.track_result.take(),
        }
    }
}

impl PlaybackBackend for Session {
    type Error = Error;
    fn play(&mut self) {
        match self {
            Self::Local(p) => p.play(),
            Self::Remote(r) => {
                r.playing = true;
                r.enqueue(PlaybackCommand::Play)
            }
        }
    }
    fn pause(&mut self) {
        match self {
            Self::Local(p) => p.pause(),
            Self::Remote(r) => {
                if r.playing {
                    r.playing = false;
                    r.enqueue(PlaybackCommand::Pause)
                }
            }
        }
    }
    fn is_playing(&self) -> bool {
        match self {
            Self::Local(p) => p.is_playing(),
            Self::Remote(r) => r.playing,
        }
    }
    fn is_finished(&self) -> bool {
        self.status() == PlaybackStatus::Finished
    }
    fn is_seeking(&self) -> bool {
        match self {
            Self::Local(p) => p.is_seeking(),
            Self::Remote(r) => r.busy() || r.info.status == PlaybackStatus::Seeking,
        }
    }
    fn position(&self) -> Duration {
        self.playback_info().position
    }
    fn duration(&self) -> Option<Duration> {
        self.playback_info().duration
    }
    fn speed(&self) -> f32 {
        self.playback_info().speed
    }
    fn volume(&self) -> f32 {
        self.playback_info().volume
    }
    fn status(&self) -> PlaybackStatus {
        self.playback_info().status
    }
    fn video_buffered(&self) -> Duration {
        self.playback_info().video_buffered
    }
    fn audio_buffered(&self) -> Option<Duration> {
        self.playback_info().audio_buffered
    }
    fn delivered_video_frames(&self) -> u64 {
        self.playback_info().delivered_video_frames
    }
    fn set_speed(&mut self, speed: f32) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.set_speed(speed),
            Self::Remote(r) => {
                if !(0.25..=4.).contains(&speed) {
                    return Err(Error::Configuration("invalid playback speed"));
                }
                r.info.speed = speed;
                r.enqueue(PlaybackCommand::Speed(speed));
                Ok(())
            }
        }
    }
    fn set_volume(&mut self, volume: f32) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.set_volume(volume),
            Self::Remote(r) => {
                if !volume.is_finite() || volume < 0. {
                    return Err(Error::Configuration("invalid volume"));
                }
                r.info.volume = volume;
                r.enqueue(PlaybackCommand::Volume(volume));
                Ok(())
            }
        }
    }
    fn seek(&mut self, time: Duration) -> Result<(), Error> {
        match self {
            Self::Local(p) => p.seek(time),
            Self::Remote(r) => {
                r.info.position = time;
                r.info.status = PlaybackStatus::Seeking;
                r.enqueue(PlaybackCommand::Seek(time));
                Ok(())
            }
        }
    }
}
