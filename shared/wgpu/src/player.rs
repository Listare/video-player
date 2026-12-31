//! Player implementation shared by the wgpu-versioned crates.

use std::{
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use video_player_core::backend::{AudioOutput, InputMeter};
use video_player_core::{
    ActiveTracks, DecodeCapabilities, DecodeDevice, DecodeMethod, Decoder, Error, FrameEvent,
    HardwareBackend, InputOptions, MediaInput as CoreMediaInput, PlaybackInfo, PlaybackStatus,
    PlayerOptions, Track, VideoFrameInfo, VideoStreamInfo,
};

#[path = "devices.rs"]
mod devices;
use crate::selection::AutoDecodeOptions;
use crate::vulkan::VulkanDevice;
use crate::{video, vulkan};
use devices::DecodeBackend;

/// A decoded RGBA texture and its timing. Keep the frame alive until the last draw using it has been submitted.
pub struct VideoFrame {
    /// RGBA8 or RGB10A2 frame. The same texture can be bound by the caller as a sampled texture.
    ///
    /// The texture keeps this frame for as long as the `VideoFrame` is alive.
    /// Dropping it returns the texture to the player's pool, which may render a
    /// later frame into it, so keep the frame while its texture is on screen.
    pub texture: wgpu::Texture,
    /// Start of the display interval in media time.
    pub position: Duration,
    /// Length of the display interval at normal speed.
    pub duration: Duration,
    /// Pixel aspect ratio, with unknown ratios normalized to 1:1.
    pub sample_aspect_ratio: (u32, u32),
    /// Clockwise display rotation in degrees.
    pub rotation: u16,
    /// Reflect horizontally after rotation.
    pub mirrored: bool,
    /// Decoder and transfer mode used for this frame.
    pub path: DecodeMethod,
    /// Output encoding for this texture.
    pub output: crate::VideoOutput,
    /// Source FFmpeg color primaries and transfer characteristic.
    pub source_color: (i32, i32),
    /// Static source HDR metadata, to forward only on passthrough surfaces.
    pub hdr: crate::HdrMetadata,
    recycler: Option<Arc<video::Recycler>>,
}

impl VideoFrame {
    /// Wrap a standalone RGBA8 texture (such as a hover preview thumbnail) for
    /// presentation through [`VideoRenderer`].
    #[doc(hidden)]
    pub fn from_texture(texture: wgpu::Texture) -> Self {
        Self {
            texture,
            position: Duration::ZERO,
            duration: Duration::ZERO,
            sample_aspect_ratio: (1, 1),
            rotation: 0,
            mirrored: false,
            path: DecodeMethod::Software,
            output: crate::VideoOutput::Sdr8,
            source_color: (0, 0),
            hdr: crate::HdrMetadata::default(),
            recycler: None,
        }
    }

    /// Copy timing, dimensions and decode path without retaining the texture.
    pub fn info(&self) -> VideoFrameInfo {
        VideoFrameInfo {
            position: self.position,
            duration: self.duration,
            width: self.texture.width(),
            height: self.texture.height(),
            rotation: self.rotation,
            mirrored: self.mirrored,
            sample_aspect_ratio: self.sample_aspect_ratio,
            path: self.path,
        }
    }
}

impl Drop for VideoFrame {
    fn drop(&mut self) {
        if let Some(recycler) = &self.recycler {
            recycler.recycle(self.texture.clone(), self.path.is_zero_copy());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PerformanceSample {
    observed_fps: f32,
    skip_ratio: f32,
}

impl PerformanceSample {
    fn meets_target(self, target: f32) -> bool {
        self.observed_fps + 0.5 >= target && self.skip_ratio <= 0.1
    }

    fn cmp_quality(self, other: Self) -> std::cmp::Ordering {
        self.observed_fps
            .total_cmp(&other.observed_fps)
            .then_with(|| other.skip_ratio.total_cmp(&self.skip_ratio))
    }
}

#[derive(Clone)]
struct AutoDecodeState {
    live: bool,
    slow_windows: u8,
    retry_at: Instant,
    retry_delay: Duration,
    policy: AutoDecodeOptions,
    candidates: Vec<DecodeBackend>,
    samples: Vec<Option<PerformanceSample>>,
    failed: Vec<bool>,
    slow_devices: Vec<String>,
    current: usize,
    switches: u32,
    exhausted: bool,
    window_start: Option<Instant>,
    window_delivered: u64,
    window_skipped: u64,
    warmup_until: Instant,
}

impl AutoDecodeState {
    fn new(policy: AutoDecodeOptions, candidates: Vec<DecodeBackend>, current: usize) -> Self {
        let count = candidates.len();
        let mut failed = vec![false; count];
        for slot in failed.iter_mut().take(current.min(count)) {
            *slot = true;
        }
        Self {
            policy,
            candidates,
            samples: vec![None; count],
            failed,
            slow_devices: Vec::new(),
            current,
            live: false,
            slow_windows: 0,
            retry_at: Instant::now(),
            retry_delay: Duration::from_secs(30),
            switches: 0,
            exhausted: false,
            window_start: None,
            window_delivered: 0,
            window_skipped: 0,
            warmup_until: Instant::now() + policy.warmup,
        }
    }

    fn recovery_candidate(&self, now: Instant) -> Option<usize> {
        if now < self.retry_at || self.switches == 0 {
            return None;
        }
        (0..self.current).find(|&i| {
            !self.failed[i] && self.candidates[i].method.is_hardware() && self.samples[i].is_some()
        })
    }

    fn defer_retry(&mut self, now: Instant) {
        self.retry_delay = (self.retry_delay * 2).min(Duration::from_secs(300));
        self.retry_at = now + self.retry_delay;
    }

    fn restart_ranking(&mut self) {
        self.slow_devices.clear();
        self.samples.fill(None);
        self.exhausted = false;
        self.reset_window();
    }

    fn reset_window(&mut self) {
        self.window_start = None;
        self.slow_windows = 0;
    }

    fn observe(&mut self, sample: PerformanceSample, target: f32) -> bool {
        self.record_sample(sample);
        if !sample.meets_target(target) {
            self.slow_windows = self.slow_windows.saturating_add(1);
        } else {
            self.slow_windows = 0;
        }
        self.slow_windows >= 3
    }

    fn record_sample(&mut self, sample: PerformanceSample) {
        // Rank by demonstrated throughput so a stall cannot erase a healthy window.
        if let Some(slot) = self.samples.get_mut(self.current)
            && slot.is_none_or(|old| sample.cmp_quality(old).is_gt())
        {
            *slot = Some(sample);
        }
    }

    fn mark_candidate_failed(&mut self, index: usize) {
        if let Some(slot) = self.failed.get_mut(index) {
            *slot = true;
        }
    }

    fn mark_current_failed(&mut self) {
        self.mark_candidate_failed(self.current);
    }

    fn mark_current_device_slow(&mut self) {
        let Some(current) = self.candidates.get(self.current) else {
            return;
        };
        if current.method.is_hardware()
            && !self.slow_devices.iter().any(|k| k == &current.device_key)
        {
            self.slow_devices.push(current.device_key.clone());
        }
    }

    fn is_device_slow(&self, candidate: &DecodeBackend) -> bool {
        candidate.method.is_hardware()
            && self
                .slow_devices
                .iter()
                .any(|key| key == &candidate.device_key)
    }

    fn ranked_tried_indices(&self) -> Vec<usize> {
        let mut tried: Vec<(usize, PerformanceSample)> = self
            .samples
            .iter()
            .enumerate()
            .filter(|(index, _)| !self.failed.get(*index).copied().unwrap_or(false))
            .filter_map(|(index, sample)| sample.map(|sample| (index, sample)))
            .collect();
        tried.sort_by(|(a_idx, a), (b_idx, b)| b.cmp_quality(*a).then_with(|| a_idx.cmp(b_idx)));
        tried.into_iter().map(|(index, _)| index).collect()
    }

    /// Next candidate when switching due to low performance:
    /// skip all methods on the current GPU and any previously slow GPU so we
    /// only switch between distinct physical devices (or to CPU software).
    fn next_for_low_performance(&self, after: usize) -> Option<usize> {
        let current = self.candidates.get(self.current)?;
        if !current.method.is_hardware() {
            return None;
        }
        for (next, candidate) in self.candidates.iter().enumerate().skip(after + 1) {
            if self.failed.get(next).copied().unwrap_or(false) {
                continue;
            }
            if candidate.method.is_hardware()
                && (candidate.device_key == current.device_key || self.is_device_slow(candidate))
            {
                continue;
            }
            return Some(next);
        }
        None
    }

    /// Next candidate when the active decoder failed (not low performance):
    /// first try another non-failed method on the same device, then another
    /// non-slow device or CPU software, and finally any remaining non-failed
    /// candidate.
    fn next_for_failure(&self) -> Option<usize> {
        let current = self.candidates.get(self.current)?;
        if current.method.is_hardware()
            && !self.is_device_slow(current)
            && let Some((index, _)) =
                self.candidates
                    .iter()
                    .enumerate()
                    .find(|(index, candidate)| {
                        !self.failed.get(*index).copied().unwrap_or(false)
                            && candidate.method.is_hardware()
                            && candidate.device_key == current.device_key
                    })
        {
            return Some(index);
        }
        if let Some((index, _)) = self
            .candidates
            .iter()
            .enumerate()
            .find(|(index, candidate)| {
                !self.failed.get(*index).copied().unwrap_or(false)
                    && !self.is_device_slow(candidate)
            })
        {
            return Some(index);
        }
        self.candidates
            .iter()
            .enumerate()
            .find(|(index, _)| !self.failed.get(*index).copied().unwrap_or(false))
            .map(|(index, _)| index)
    }
}

/// Reason for preparing a replacement on a background thread.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LiveProbeKind {
    /// Current playback has stayed below target.
    Fallback,
    /// Retest previously slow hardware after its cooldown.
    Recovery,
}

/// A snapshot of the fallback order. Prepare it on another thread while the
/// active player keeps decoding. No FFmpeg contexts cross thread boundaries.
pub struct LiveSwitch {
    speed: f32,
    recovery: Option<usize>,
    state: AutoDecodeState,
    options: PlayerOptions,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl LiveSwitch {
    /// Reason for this probe.
    pub fn kind(&self) -> LiveProbeKind {
        if self.recovery.is_some() {
            LiveProbeKind::Recovery
        } else {
            LiveProbeKind::Fallback
        }
    }

    /// Open a separate live input and verify a candidate's first rendered frame.
    /// None means the active player is still the best available choice.
    pub fn prepare(
        self,
        open: impl Fn() -> Result<MediaInput, Error>,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Player>, Error> {
        let mut state = self.state;
        state.mark_current_device_slow();

        let mut cursor = state.current;
        loop {
            if cancelled() {
                return Ok(None);
            }
            let next = if let Some(index) = self.recovery {
                index
            } else if let Some(index) = state.next_for_low_performance(cursor) {
                index
            } else {
                state.exhausted = true;
                let Some(best) = state.ranked_tried_indices().first().copied() else {
                    return Ok(None);
                };
                if best == state.current || Instant::now() < state.retry_at {
                    return Ok(None);
                }
                best
            };
            let backend = state.candidates[next].clone();
            #[cfg(feature = "tracing")]
            tracing::info!(candidate = %backend.label, "Preparing live decoder in background");
            // Device creation can take seconds. Connect afterwards so the
            // candidate does not start from a stale backlog of live packets.
            if !state.exhausted {
                cursor = next;
            }
            let device = match backend.open(&self.device) {
                Ok(device) => device,
                Err(error) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(candidate = %backend.label, %error, "Live decoder unavailable");
                    #[cfg(not(feature = "tracing"))]
                    let _ = error;
                    if self.recovery.is_some() {
                        return Ok(None);
                    }
                    state.mark_candidate_failed(next);
                    continue;
                }
            };
            if cancelled() {
                return Ok(None);
            }
            let input = open()?;
            if cancelled() {
                return Ok(None);
            }
            match input.prepare_frame(
                &self.device,
                &self.queue,
                backend,
                self.options,
                device.as_ref(),
                None,
            ) {
                Ok(prepared) => {
                    let mut player = prepared.into_player();
                    player.set_speed(self.speed)?;
                    if self.recovery.is_some() || state.exhausted {
                        if !player.verify_recovery(state.policy, &cancelled)? {
                            return Ok(None);
                        }
                        player.set_volume(self.options.volume)?;
                        state.restart_ranking();
                        state.retry_delay = Duration::from_secs(30);
                    }
                    state.retry_at = Instant::now() + state.retry_delay;
                    state.current = next;
                    state.switches = state.switches.saturating_add(1);
                    state.reset_window();
                    state.warmup_until = Instant::now() + state.policy.warmup;
                    player.auto = Some(state);
                    return Ok(Some(player));
                }
                Err(failed) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(candidate = %state.candidates[next].label, error = %failed.error, "Live decoder unavailable");
                    if self.recovery.is_some() {
                        return Ok(None);
                    }
                    state.mark_candidate_failed(next);
                    drop(failed);
                }
            }
        }
    }
}

impl Player {
    /// Defer performance fallback to the live playback worker.
    pub fn defer_live_switches(&mut self) {
        if let Some(auto) = &mut self.auto {
            auto.live = true;
        }
    }

    /// Check whether a pending probe is still relevant.
    pub fn live_probe_kind(&self) -> Option<LiveProbeKind> {
        let auto = self.auto.as_ref()?;
        if !auto.live || !self.is_playing() || self.eof {
            return None;
        }
        if auto.recovery_candidate(Instant::now()).is_some() {
            return Some(LiveProbeKind::Recovery);
        }
        (!auto.exhausted && auto.slow_windows >= 3).then_some(LiveProbeKind::Fallback)
    }

    /// Snapshot the current candidate order without disturbing playback.
    pub fn live_switch(&self) -> Option<LiveSwitch> {
        let recovery = self.live_probe_kind()?;
        let state = self.auto.clone()?;
        Some(LiveSwitch {
            speed: self.speed,
            recovery: if recovery == LiveProbeKind::Recovery {
                state.recovery_candidate(Instant::now())
            } else {
                None
            },
            state,
            options: self.options,
            device: self.device().clone(),
            queue: self.queue().clone(),
        })
    }

    /// Keep playing after a failed probe and back off before retrying.
    pub fn finish_live_probe(&mut self, kind: LiveProbeKind) {
        if let Some(auto) = &mut self.auto {
            if kind == LiveProbeKind::Recovery {
                auto.defer_retry(Instant::now());
            } else {
                auto.exhausted = true;
                if auto.retry_at <= Instant::now() {
                    auto.retry_at = Instant::now() + auto.retry_delay;
                }
            }
            auto.reset_window();
        }
    }
}

/// Repetition policy for seekable inputs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    /// Stop at the end.
    #[default]
    Off,
    /// Restart at the beginning.
    All,
    /// Repeat the half-open interval between two media timestamps.
    Segment(Duration, Duration),
}

/// Notifications delivered synchronously on the playback thread.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PlayerEvent {
    /// The first frame was delivered to the application.
    FirstFrame(VideoFrameInfo),
    /// Dimensions, orientation or sample aspect ratio changed.
    FormatChanged(VideoFrameInfo),
    /// Playback status changed, including buffering and end of input.
    Status(PlaybackStatus),
    /// Frame and wall time spent in its delivery update, including demux and rendering.
    Frame(VideoFrameInfo, Duration),
    /// A stream switch was accepted, before any required seek preroll.
    TrackChanged(Track),
    /// An update returned an error.
    Error(String),
}

/// Runtime buffering targets. Smaller limits drain queues without discarding frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferPolicy {
    /// Decode horizon in media time.
    pub ahead: Duration,
    /// Upper bound on the number of queued video frames.
    pub frames: std::num::NonZeroUsize,
    /// Compressed packet queue target in bytes. Zero disables prefetch.
    pub cache_bytes: u64,
}
impl From<PlayerOptions> for BufferPolicy {
    fn from(o: PlayerOptions) -> Self {
        Self {
            ahead: o.buffer_ahead,
            frames: o.buffered_frames,
            cache_bytes: 0,
        }
    }
}

/// How a decode failure was handled by the playback loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    /// Discard a damaged packet and continue.
    SkipPacket,
    /// Restart the same manually chosen decoder.
    RestartDecoder,
    /// Automatic selection changed the decoder.
    Fallback,
    /// The current input cannot continue.
    Reopen,
}

/// A video decoder, playback clock and renderer bound to one wgpu device. Open paused, then call [Self::play] and drive [Self::update] from the render loop.
pub struct Player {
    // The FFmpeg contexts must drop before the Vulkan device and extension names.
    decoder: Decoder,
    renderer: video::Renderer,
    backend: DecodeBackend,
    auto: Option<AutoDecodeState>,
    options: PlayerOptions,
    overlay: Option<Arc<VideoFrame>>,
    overlay_pixels: Vec<u8>,
    audio: Option<AudioOutput>,
    tempo: Option<video_player_core::backend::Tempo>,
    video: VideoStreamInfo,
    input_meter: InputMeter,
    last_decoded_frame: Option<VideoFrameInfo>,
    last_delivered: Option<VideoFrameInfo>,
    repeat: Repeat,
    event_hook: Option<Box<dyn FnMut(PlayerEvent) + Send>>,
    reported_status: Option<PlaybackStatus>,
    decoded_video_frames: u64,
    delivered_video_frames: u64,
    skipped_video_frames: u64,
    decoded: VecDeque<VideoFrame>,
    clock: Duration,
    speed: f32,
    seeking: bool,
    seek_frame: Option<VideoFrame>,
    playing_since: Option<Instant>,
    next_video_pts: Duration,
    audio_cursor: u64,
    audio_start: u64,
    eof: bool,
    failed: bool,
    cache_bytes: u64,
    failures: u8,
    recovery: Option<RecoveryAction>,
}

/// An open demuxer that can be handed to the player after examining the stream.
#[derive(Debug)]
pub struct MediaInput {
    inner: Box<CoreMediaInput>,
}

/// A paused player whose first video frame has already been decoded and rendered.
pub struct PreparedPlayer {
    player: Player,
}

impl PreparedPlayer {
    /// Access the paused player and its GPU device while displaying the preview.
    pub fn player(&self) -> &Player {
        &self.player
    }

    /// Borrow the preview frame that will be returned at the start of playback.
    pub fn first_frame(&self) -> &VideoFrame {
        self.player
            .decoded
            .front()
            .expect("a prepared player has its first frame")
    }

    /// The prepared frame remains queued for normal playback.
    pub fn into_player(self) -> Player {
        self.player
    }
}

/// A failed preparation and the still-open input that can be tried again.
#[derive(Debug, thiserror::Error)]
#[error("could not prepare first video frame: {error}")]
pub struct PrepareError {
    #[source]
    /// Why initialization or rendering the first frame failed.
    pub error: Error,
    /// The original input, ready for another preparation attempt.
    pub input: MediaInput,
}

impl MediaInput {
    /// Open and probe a local file or FFmpeg URL. The demuxer keeps packets read
    /// during probing, so playback can start without reopening the source.
    pub fn open(source: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with_options(source, &InputOptions::default())
    }

    /// Open and probe an input with FFmpeg options passed to
    /// `avformat_open_input`, such as HTTP headers, timeouts or probe limits.
    /// Playback and retries continue using the same input.
    pub fn open_with_options(
        source: impl AsRef<Path>,
        options: &InputOptions,
    ) -> Result<Self, Error> {
        Ok(Self {
            inner: Box::new(CoreMediaInput::open_with_options(source, options)?),
        })
    }

    /// Reuse an already probed input, including the result of a background MediaProbe.
    pub fn from_core(inner: CoreMediaInput) -> Self {
        Self {
            inner: Box::new(inner),
        }
    }

    /// Metadata collected for the selected video stream.
    pub fn video(&self) -> &VideoStreamInfo {
        self.inner.video()
    }

    /// Total media length if reported by the container.
    pub fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }

    /// Create the selected decoder and try to render its first video frame.
    /// On failure the returned input can be used to try another method. The
    /// demuxer retains up to 4096 packets or 64 MiB of packet payload for
    /// replay, including the last packet read before the byte limit.
    ///
    /// Packet reads during first-frame preparation are synchronous, like
    /// [Player::update]. Success verifies the first frame's actual path.
    ///
    /// # Safety
    ///
    /// With Vulkan Video, serialize queue submissions with player updates and
    /// destruction as described by [Player::open_vulkan].
    pub async unsafe fn prepare(
        self,
        method: DecodeMethod,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
    ) -> Result<PreparedPlayer, PrepareError> {
        let (device, queue, config) =
            match devices::request(adapter, descriptor, method, &self.video().codec).await {
                Ok(gpu) => gpu,
                Err(error) => return Err(PrepareError { error, input: self }),
            };
        let backend = DecodeBackend::new(method, &device, config);
        self.prepare_backend_on_device(&device, &queue, backend, options, None)
    }

    /// Capabilities advertised by the FFmpeg shim for this input.
    pub fn capabilities(&self) -> DecodeCapabilities {
        self.inner.capabilities()
    }

    /// Decode on a caller-provided FFmpeg device and render on the supplied wgpu
    /// device. The method must match the FFmpeg backend. This never enumerates
    /// devices or falls back. Use [Player::open_input_vulkan] for shared Vulkan images.
    pub fn prepare_with_device(
        self,
        decode_device: &DecodeDevice,
        method: DecodeMethod,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<PreparedPlayer, PrepareError> {
        if !method.is_hardware()
            || decode_device.backend() != method.backend()
            || method == DecodeMethod::ZeroCopy(HardwareBackend::Vulkan)
        {
            return Err(PrepareError {
                error: Error::Configuration(
                    "expected a matching hardware method (use open_input_vulkan for shared Vulkan images)",
                ),
                input: self,
            });
        }
        self.prepare_frame(
            device,
            queue,
            DecodeBackend::explicit(method),
            options,
            Some(decode_device),
            None,
        )
    }

    fn prepare_backend_on_device(
        self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        backend: DecodeBackend,
        options: PlayerOptions,
        auto: Option<AutoDecodeState>,
    ) -> Result<PreparedPlayer, PrepareError> {
        let decode_device = match backend.open(device) {
            Ok(device) => device,
            Err(error) => return Err(PrepareError { error, input: self }),
        };
        self.prepare_frame(
            device,
            queue,
            backend,
            options,
            decode_device.as_ref(),
            auto,
        )
    }

    fn prepare_frame(
        self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        backend: DecodeBackend,
        options: PlayerOptions,
        decode_device: Option<&DecodeDevice>,
        auto: Option<AutoDecodeState>,
    ) -> Result<PreparedPlayer, PrepareError> {
        let (mut decoder, video, capabilities) = self.inner.into_parts();
        let audio = match Player::start_decoder(&mut decoder, decode_device, options, true) {
            Ok(audio) => audio,
            Err(error) => {
                decoder.reset();
                return Err(PrepareError {
                    error,
                    input: MediaInput {
                        inner: Box::new(CoreMediaInput::from_parts(decoder, video, capabilities)),
                    },
                });
            }
        };

        let mut player =
            Player::from_started(decoder, video, device, queue, options, backend, audio);
        player.auto = auto;
        match player.prepare_first_frame() {
            Ok(()) => Ok(PreparedPlayer { player }),
            Err(error) => {
                player.decoder.reset();
                let Player { decoder, video, .. } = player;
                Err(PrepareError {
                    error,
                    input: MediaInput {
                        inner: Box::new(CoreMediaInput::from_parts(decoder, video, capabilities)),
                    },
                })
            }
        }
    }

    /// Return decoder candidates for this stream and adapter, in order of
    /// preference. Final profile negotiation and texture import can fail
    /// during playback, even for a method listed here.
    pub fn decode_methods(&self, adapter: &wgpu::Adapter) -> Vec<DecodeMethod> {
        self.decode_methods_for(adapter, crate::SelectionOptions::default())
    }

    pub(crate) fn decode_methods_for(
        &self,
        adapter: &wgpu::Adapter,
        selection: crate::SelectionOptions,
    ) -> Vec<DecodeMethod> {
        let caps = self.capabilities();
        devices::methods(caps.backends(), caps.software, selection, |backend| {
            devices::can_import(adapter, backend, &self.video().codec)
        })
    }
}

impl Player {
    /// Request a device on this adapter and open exactly one decode method.
    /// Use [crate::SelectionOptions::select_player] for automatic selection and fallback.
    ///
    /// # Safety
    ///
    /// If Vulkan Video is enabled, serialize submissions on the returned
    /// queue with the player's update and destruction. See [Self::open_vulkan].
    pub async unsafe fn open(
        source: impl AsRef<Path>,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        method: DecodeMethod,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let input = MediaInput::open(source)?;
        unsafe { Self::open_input(input, adapter, descriptor, method, options).await }
    }

    /// Open one method returned by [MediaInput::decode_methods] on the given adapter.
    ///
    /// # Safety
    ///
    /// When using Vulkan Video, serialize queue submissions with player
    /// updates and destruction as described by [Self::open_vulkan].
    pub async unsafe fn open_input(
        input: MediaInput,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        method: DecodeMethod,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        unsafe { input.prepare(method, adapter, descriptor, options) }
            .await
            .map(PreparedPlayer::into_player)
            .map_err(|failed| failed.error)
    }

    /// The device that owns the returned frame textures.
    pub fn device(&self) -> &wgpu::Device {
        self.renderer.device()
    }

    /// The queue used for texture uploads and color conversion.
    pub fn queue(&self) -> &wgpu::Queue {
        self.renderer.queue()
    }

    /// Human-readable name of the currently active decoder backend.
    pub fn decode_backend_name(&self) -> &str {
        &self.backend.label
    }

    /// Number of runtime automatic decoder switches since opening.
    pub fn auto_decode_switches(&self) -> u32 {
        self.auto.as_ref().map_or(0, |auto| auto.switches)
    }

    /// Whether automatic decode-device selection is active for this player.
    pub fn is_auto_decode(&self) -> bool {
        self.auto.is_some()
    }

    /// Open exactly one method on an existing wgpu device. For fallback use
    /// [crate::SelectionOptions::select_on_device]. VA-API and
    /// D3D12 Video can share compatible GPU textures. Vulkan Video needs [Self::open_vulkan].
    /// The device and queue must belong to the same wgpu device.
    pub fn open_on_device(
        source: impl AsRef<Path>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        method: DecodeMethod,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        Self::open_input_on_device(MediaInput::open(source)?, device, queue, method, options)
    }

    /// Create a paused player from an open input on an existing wgpu device.
    /// The device and queue must belong to the same wgpu device. Use
    /// [Self::open_input_vulkan] for Vulkan Video with a shared decode device.
    pub fn open_input_on_device(
        input: MediaInput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        method: DecodeMethod,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let backend = DecodeBackend::new(method, device, None);
        input
            .prepare_backend_on_device(device, queue, backend, options, None)
            .map(PreparedPlayer::into_player)
            .map_err(|failed| failed.error)
    }

    /// Open a local file or FFmpeg URL on an existing wgpu device, using software decoding.
    /// The device and queue must belong to the same wgpu device.
    pub fn open_software(
        source: impl AsRef<Path>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        Self::open_input_on_device(
            MediaInput::open(source)?,
            device,
            queue,
            DecodeMethod::Software,
            options,
        )
    }

    /// Open a local file or FFmpeg URL on a device with Vulkan Video support.
    ///
    /// # Safety
    ///
    /// For the lifetime of this player, serialize calls that submit to either
    /// of its Vulkan queues with player construction, update, and destruction.
    /// A single render thread that owns all queue submissions meets this
    /// requirement. This includes calls to wgpu that may submit implicitly.
    pub unsafe fn open_vulkan(
        source: impl AsRef<Path>,
        gpu: &VulkanDevice,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        unsafe { Self::open_input_vulkan(MediaInput::open(source)?, gpu, options) }
    }

    /// Create a paused player from an open input on a shared Vulkan Video device.
    ///
    /// # Safety
    ///
    /// The queue serialization requirements of [Self::open_vulkan] apply.
    pub unsafe fn open_input_vulkan(
        input: MediaInput,
        gpu: &VulkanDevice,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let backend = DecodeBackend::new(
            DecodeMethod::ZeroCopy(HardwareBackend::Vulkan),
            gpu.device(),
            Some(gpu.decode.clone()),
        );
        input
            .prepare_backend_on_device(gpu.device(), gpu.queue(), backend, options, None)
            .map(PreparedPlayer::into_player)
            .map_err(|failed| failed.error)
    }

    fn start_decoder(
        decoder: &mut Decoder,
        decode_device: Option<&DecodeDevice>,
        options: PlayerOptions,
        open_audio: bool,
    ) -> Result<Option<AudioOutput>, Error> {
        if !options.volume.is_finite() || options.volume < 0.0 {
            return Err(Error::Configuration(
                "volume must be finite and nonnegative",
            ));
        }
        decoder.start(options.audio, decode_device)?;
        let audio = if open_audio && decoder.has_audio() {
            Some(AudioOutput::with_layout(
                None,
                options.volume,
                options.audio_layout,
            )?)
        } else {
            None
        };
        Ok(audio)
    }

    fn from_started(
        decoder: Decoder,
        video: VideoStreamInfo,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
        backend: DecodeBackend,
        audio: Option<AudioOutput>,
    ) -> Self {
        let input_meter = InputMeter::new(Instant::now(), decoder.input_counters());
        Self {
            renderer: video::Renderer::new(
                device,
                queue,
                options.buffered_frames.get(),
                options.output,
                decoder.display_profile(),
            ),
            decoder,
            backend,
            auto: None,
            options,
            audio,
            tempo: None,
            overlay: None,
            overlay_pixels: Vec::new(),
            video,
            input_meter,
            last_decoded_frame: None,
            last_delivered: None,
            repeat: Repeat::Off,
            event_hook: None,
            reported_status: None,
            decoded_video_frames: 0,
            delivered_video_frames: 0,
            skipped_video_frames: 0,
            decoded: VecDeque::new(),
            clock: Duration::ZERO,
            speed: 1.0,
            seeking: false,
            seek_frame: None,
            playing_since: None,
            next_video_pts: Duration::ZERO,
            audio_cursor: 0,
            audio_start: 0,
            eof: false,
            failed: false,
            cache_bytes: 0,
            failures: 0,
            recovery: None,
        }
    }

    /// Start or resume the playback clock. Call [Self::update] to advance decoding.
    pub fn play(&mut self) {
        self.playing_since.get_or_insert_with(Instant::now);
        if !self.seeking
            && let Some(audio) = &self.audio
        {
            audio.play();
        }
    }

    /// Freeze the playback position and pause queued audio.
    pub fn pause(&mut self) {
        if let Some(auto) = &mut self.auto {
            auto.reset_window();
        }
        self.clock = self.position();
        self.playing_since = None;
        if let Some(audio) = &self.audio {
            audio.pause();
        }
    }

    /// Whether the playback clock is running.
    pub fn is_playing(&self) -> bool {
        self.playing_since.is_some()
    }

    /// Current media time, or the target position while seeking.
    pub fn position(&self) -> Duration {
        match self.playing_since {
            Some(started) if !self.seeking => self
                .clock
                .saturating_add(started.elapsed().mul_f64(f64::from(self.speed))),
            _ => self.clock,
        }
    }

    /// Total media duration if known.
    pub fn duration(&self) -> Option<Duration> {
        self.decoder.duration()
    }

    /// Rasterize styled ASS or bitmap subtitles at the current clock.
    /// Draw over the fitted video rectangle with premultiplied alpha.
    pub fn subtitle_frame(&mut self) -> Option<Arc<VideoFrame>> {
        if !self.decoder.has_overlay() {
            self.overlay = None;
            return None;
        }
        let (w, h) = self.video.dimensions.unwrap_or((1280, 720));
        let (a, b) = self.video.sample_aspect_ratio.unwrap_or((1, 1));
        let mut ratio = (w as f32 * a as f32) / (h as f32 * b as f32);
        if matches!(self.video.rotation, 90 | 270) {
            ratio = ratio.recip();
        }
        let width = (1080. * ratio).clamp(1., 1920.) as u32;
        let height = (1920. / ratio).clamp(1., 1080.) as u32;
        let position = self.position();
        let (visible, changed) =
            self.decoder
                .render_subtitles(position, width, height, &mut self.overlay_pixels);
        if !visible {
            self.overlay = None;
        } else if changed || self.overlay.is_none() {
            let size = video::extent(width, height);
            let texture = self.renderer.overlays.take(size, false).unwrap_or_else(|| {
                self.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some("subtitles"),
                    size,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    view_formats: &[],
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                })
            });
            self.queue().write_texture(
                texture.as_image_copy(),
                &self.overlay_pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                size,
            );
            self.overlay = Some(Arc::new(VideoFrame {
                texture,
                position,
                duration: Duration::ZERO,
                sample_aspect_ratio: (1, 1),
                rotation: 0,
                mirrored: false,
                output: Default::default(),
                hdr: Default::default(),
                source_color: (0, 0),
                path: DecodeMethod::Software,
                recycler: Some(self.renderer.overlays.clone()),
            }));
        }
        self.overlay.clone()
    }

    /// Plain-text subtitle overlay at the current clock position.
    pub fn subtitle_text(&self) -> Option<String> {
        if self.decoder.has_overlay() {
            None
        } else {
            self.decoder.subtitles().at(self.position())
        }
    }

    /// Current rate relative to normal playback.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Change the playback rate while preserving the current media position.
    /// New audio samples use pitch-preserving time stretching.
    pub fn set_speed(&mut self, speed: f32) -> Result<(), Error> {
        if !(0.25..=4.0).contains(&speed) {
            return Err(Error::Configuration(
                "playback speed must be within 0.25–4.0",
            ));
        }
        if self.speed == speed {
            return Ok(());
        }
        let replacement = self.new_tempo(speed)?;
        if let (Some(tempo), Some(audio)) = (&mut self.tempo, &self.audio) {
            audio.append_samples(tempo.process(&[])?);
        }
        self.tempo = replacement;
        self.clock = self.position();
        if self.is_playing() {
            self.playing_since = Some(Instant::now());
        }
        self.speed = speed;
        Ok(())
    }

    fn new_tempo(&self, speed: f32) -> Result<Option<video_player_core::backend::Tempo>, Error> {
        self.audio
            .as_ref()
            .filter(|_| speed != 1.0)
            .map(|audio| {
                video_player_core::backend::Tempo::with_channels(
                    audio.sample_rate(),
                    speed,
                    audio.channels(),
                )
            })
            .transpose()
    }

    /// Current linear gain, where 1.0 is unity gain.
    pub fn volume(&self) -> f32 {
        self.options.volume
    }

    /// Set repetition for a seekable source. Segment boundaries use the playback clock.
    pub fn set_repeat(&mut self, repeat: Repeat) -> Result<(), Error> {
        if let Repeat::Segment(a, b) = repeat
            && (a >= b || self.duration().is_some_and(|d| b > d))
        {
            return Err(Error::Configuration("invalid repeat interval"));
        }
        self.repeat = repeat;
        Ok(())
    }

    /// Current repetition policy.
    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// Pause and advance to the next timestamp on a seekable video. Continue
    /// calling update until seeking completes. Audio is repositioned as well.
    pub fn step_forward(&mut self) -> Result<(), Error> {
        if self.video.index.is_none() || self.seeking {
            return Err(Error::Configuration(
                "frame stepping requires a ready video",
            ));
        }
        self.pause();
        let Some(last) = self.last_delivered else {
            return Ok(());
        };
        let mut next = self
            .decoded
            .iter()
            .find(|f| f.position > last.position)
            .map(|f| f.position);
        for _ in 0..64 {
            if next.is_some() || self.eof {
                break;
            }
            if let Some(frame) = self.decode_next(false)?
                && frame.position > last.position
            {
                next = Some(frame.position);
                self.decoded.push_back(frame);
            }
        }
        if let Some(next) = next {
            self.seek(next)?;
        }
        Ok(())
    }

    /// Seek to a chapter by its position in the chapter list.
    pub fn seek_chapter(&mut self, index: usize) -> Result<(), Error> {
        let chapter = self
            .video
            .chapters
            .get(index)
            .ok_or(Error::Configuration("unknown chapter"))?;
        self.seek(chapter.start)
    }

    /// Selected streams, including FFmpeg's default audio choice.
    pub fn active_tracks(&self) -> ActiveTracks {
        ActiveTracks {
            video: self.video.index,
            audio: self.decoder.audio_index(),
            subtitle: self.decoder.subtitle_track(),
            has_external: self.decoder.has_external_subtitle(),
            seekable: self.decoder.can_seek(),
        }
    }

    /// Replace one track in the open demuxer. Stream indices are absolute.
    /// This preserves the clock, playing state, volume, speed and repeat policy.
    /// Switching audio or video requires a seekable input. Live subtitles
    /// start with the next matching packet.
    pub fn select_track(&mut self, track: Track) -> Result<(), Error> {
        if self.active_tracks().contains(track) {
            return Ok(());
        }
        match track {
            Track::Subtitle(_) if !self.decoder.can_seek() => {
                self.decoder.select_track(track, self.position())?;
            }
            Track::ExternalSubtitle | Track::SubtitlesOff => {
                self.decoder.select_track(track, self.position())?;
            }
            _ => {
                self.reposition(self.position(), Some(track))?;
                if matches!(track, Track::Video(_)) {
                    self.video = self.decoder.video_info();
                    self.last_decoded_frame = None;
                    if let Some(auto) = &mut self.auto {
                        auto.restart_ranking();
                    }
                }
            }
        }
        if let Some(hook) = self.event_hook.as_mut() {
            hook(PlayerEvent::TrackChanged(track));
        }
        Ok(())
    }

    /// Jump to a media position, preserving the playing or paused state.
    /// Call [Self::update] while [Self::is_seeking] to decode through the target.
    pub fn seek(&mut self, position: Duration) -> Result<(), Error> {
        self.reposition(position, None)
    }

    fn reposition(&mut self, position: Duration, track: Option<Track>) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Configuration(
                "the player must be reopened after a decode error",
            ));
        }
        let position = self.duration().map_or(position, |end| position.min(end));
        let replacement = self
            .audio
            .as_ref()
            .map(|audio| audio.prepare_sink(self.volume()))
            .transpose()?;
        let tempo = self.new_tempo(self.speed)?;
        match track {
            Some(track) => self.decoder.select_track(track, position)?,
            None => self.decoder.seek(position)?,
        }
        self.tempo = tempo;
        if let (Some(audio), Some(sink)) = (&mut self.audio, replacement) {
            audio.install_sink(sink);
        }
        self.decoded.clear();
        self.seek_frame = None;
        self.clock = position;
        self.next_video_pts = position;
        self.audio_start = self
            .audio
            .as_ref()
            .map_or(0, |audio| audio.frame_offset(position));
        self.audio_cursor = self.audio_start;
        self.eof = false;
        self.seeking = true;
        Ok(())
    }

    /// Whether the decoder is still advancing to the requested seek position.
    pub fn is_seeking(&self) -> bool {
        self.seeking
    }

    /// Latest nonblocking snapshot of available audio outputs.
    pub fn audio_devices(&self) -> Arc<[String]> {
        self.audio
            .as_ref()
            .map(AudioOutput::devices)
            .unwrap_or_default()
    }
    /// Negotiated mixer channel count (2, 6 or 8).
    pub fn audio_channels(&self) -> Option<usize> {
        self.audio.as_ref().map(AudioOutput::channels)
    }

    /// Selected CPAL name. None means system routing or no audio stream.
    pub fn audio_device(&self) -> Option<&str> {
        self.audio.as_ref().and_then(AudioOutput::name)
    }

    /// Switch to an output returned by audio_output_devices, or None for
    /// the system default. Open the replacement before releasing the old sink.
    pub fn set_audio_device(&mut self, name: Option<&str>) -> Result<(), Error> {
        let Some(old) = &self.audio else {
            return Err(Error::Configuration("no audio output is active"));
        };
        if old.name() == name && !old.lost() {
            return Ok(());
        }
        let replacement = AudioOutput::with_layout(name, self.volume(), self.options.audio_layout)?;
        let previous = self.audio.replace(replacement);
        let position = self.position();
        let result = if self.decoder.can_seek() {
            self.seek(position)
        } else {
            self.new_tempo(self.speed).map(|tempo| {
                let audio = self.audio.as_ref().unwrap();
                self.tempo = tempo;
                self.audio_start = audio.frame_offset(position);
                self.audio_cursor = self.audio_start;
                if self.is_playing() && !self.seeking {
                    audio.play();
                }
            })
        };
        if result.is_err() {
            self.audio = previous;
        }
        result
    }

    /// Set linear gain. Negative or non-finite values return a configuration error.
    pub fn set_volume(&mut self, volume: f32) -> Result<(), Error> {
        if !volume.is_finite() || volume < 0.0 {
            return Err(Error::Configuration(
                "volume must be finite and nonnegative",
            ));
        }
        self.options.volume = volume;
        if let Some(audio) = &self.audio {
            audio.set_volume(volume);
        }
        Ok(())
    }

    /// Whether input has ended and both audio and video have finished playing.
    pub fn is_finished(&self) -> bool {
        self.at_end(self.position())
    }

    fn at_end(&self, position: Duration) -> bool {
        (self.repeat == Repeat::Off || !self.is_playing()) && self.finished_at(position)
    }

    fn finished_at(&self, position: Duration) -> bool {
        self.eof
            && position >= self.next_video_pts
            && self.decoded.is_empty()
            && self.audio.as_ref().is_none_or(|audio| audio.is_empty())
    }

    /// The encoded stream metadata gathered during input probing.
    pub fn video_info(&self) -> &VideoStreamInfo {
        &self.video
    }

    /// Current playback state, including buffering, seeking and failure.
    pub fn status(&self) -> PlaybackStatus {
        self.status_at(self.position())
    }

    fn status_at(&self, position: Duration) -> PlaybackStatus {
        if self.failed {
            PlaybackStatus::Failed
        } else if self.seeking {
            PlaybackStatus::Seeking
        } else if self.at_end(position) {
            PlaybackStatus::Finished
        } else if !self.is_playing() {
            PlaybackStatus::Paused
        } else if !self.eof && position >= self.next_video_pts {
            PlaybackStatus::Buffering
        } else {
            PlaybackStatus::Playing
        }
    }

    /// Current queue limits, including compressed network read-ahead.
    pub fn buffer_policy(&self) -> BufferPolicy {
        BufferPolicy {
            cache_bytes: self.cache_bytes,
            ..self.options.into()
        }
    }
    /// Update queue targets without reopening or dropping queued data.
    pub fn set_buffer_policy(&mut self, policy: BufferPolicy) -> Result<(), Error> {
        if policy.cache_bytes > 256 * 1024 * 1024 || policy.frames.get() > 4096 {
            return Err(Error::Configuration(
                "buffer limits exceed 256 MiB or 4096 frames",
            ));
        }
        self.options.buffer_ahead = policy.ahead;
        self.options.buffered_frames = policy.frames;
        self.cache_bytes = policy.cache_bytes;
        self.renderer.set_capacity(policy.frames.get());
        Ok(())
    }
    /// Most recent recovery decision, retained across subsequent successful updates.
    pub fn last_recovery(&self) -> Option<RecoveryAction> {
        self.recovery
    }

    /// Read playback and input counters without advancing the decoder.
    pub fn playback_info(&self) -> PlaybackInfo {
        let position = self.position();
        let audio_buffered = self.audio.as_ref().map(|audio| {
            if audio.is_empty() {
                return Duration::ZERO;
            }
            let rate = u64::from(audio.sample_rate());
            let end = Duration::from_secs(self.audio_cursor / rate)
                + Duration::from_nanos(self.audio_cursor % rate * 1_000_000_000 / rate);
            end.saturating_sub(position)
        });
        PlaybackInfo {
            audio_channels: self.audio_channels(),
            gpu_conversion: self.renderer.conversion_time(),
            mixer_position: self.audio.as_ref().map(AudioOutput::mixer_position),
            audio_latency: self.audio.as_ref().and_then(AudioOutput::latency),
            status: self.status_at(position),
            position,
            duration: self.duration(),
            speed: self.speed,
            volume: self.options.volume,
            video_buffered: self.next_video_pts.saturating_sub(position),
            audio_buffered,
            queued_video_frames: self.decoded.len() + usize::from(self.seek_frame.is_some()),
            decoded_video_frames: self.decoded_video_frames,
            delivered_video_frames: self.delivered_video_frames,
            skipped_video_frames: self.skipped_video_frames,
            auto_decode_switches: self.auto.as_ref().map_or(0, |auto| auto.switches),
            last_decoded_frame: self.last_decoded_frame,
            input: self
                .input_meter
                .stats(Instant::now(), self.decoder.input_counters()),
        }
    }

    /// Install a callback for events observed by update. Keep callbacks brief.
    pub fn on_event(&mut self, callback: impl FnMut(PlayerEvent) + Send + 'static) {
        self.event_hook = Some(Box::new(callback));
        self.reported_status = None;
    }

    /// Stop forwarding playback events.
    pub fn clear_event_hook(&mut self) {
        self.event_hook = None;
    }

    /// Pump demux/decoding and return the newest frame due at the playback clock.
    /// Call regularly on the render thread. It also supports preroll while paused.
    pub fn update(&mut self) -> Result<Option<VideoFrame>, Error> {
        let started = Instant::now();
        let result = self.advance();
        let status = self.status();
        let elapsed = started.elapsed();
        if let Ok(Some(frame)) = &result {
            let info = frame.info();
            let previous = self.last_delivered.replace(info);
            if let Some(hook) = &mut self.event_hook {
                match previous {
                    None => hook(PlayerEvent::FirstFrame(info)),
                    Some(old)
                        if old.width != info.width
                            || old.height != info.height
                            || old.rotation != info.rotation
                            || old.mirrored != info.mirrored
                            || old.sample_aspect_ratio != info.sample_aspect_ratio =>
                    {
                        hook(PlayerEvent::FormatChanged(info))
                    }
                    _ => {}
                }
                hook(PlayerEvent::Frame(info, elapsed));
            }
        }
        if let Some(hook) = &mut self.event_hook {
            if let Err(error) = &result {
                hook(PlayerEvent::Error(error.to_string()));
            }
            if self.reported_status.replace(status) != Some(status) {
                hook(PlayerEvent::Status(status));
            }
        }
        result
    }

    pub(crate) fn interrupted_input(&self, error: &Error) -> bool {
        self.decoder.is_input_error(error) && crate::worker::reconnect::transient(error)
    }

    fn advance(&mut self) -> Result<Option<VideoFrame>, Error> {
        if self.audio.as_ref().is_some_and(AudioOutput::lost) {
            self.set_audio_device(None)?;
        }
        if self.is_playing() && !self.seeking && !self.failed {
            let position = self.position();
            match self.repeat {
                Repeat::All if self.finished_at(position) => self.seek(Duration::ZERO)?,
                Repeat::Segment(a, b) if position >= b || self.finished_at(position) => {
                    self.seek(a)?
                }
                _ => {}
            }
        }
        if self.failed {
            return Err(Error::Configuration(
                "the player must be reopened after a decode error",
            ));
        }
        let result = self.update_inner();
        if result.is_ok()
            && self.cache_bytes != 0
            && self.is_playing()
            && !self.seeking
            && !self.eof
        {
            self.decoder.prefetch(self.cache_bytes);
        }
        self.sample_input();
        match result {
            Ok(Some(frame)) => {
                self.failures = 0;
                self.delivered_video_frames += 1;
                if let Err(error) = self.monitor_auto_decode() {
                    self.failed = true;
                    self.pause();
                    return Err(error);
                }
                Ok(Some(frame))
            }
            Ok(None) => {
                if let Err(error) = self.monitor_auto_decode() {
                    self.failed = true;
                    self.pause();
                    return Err(error);
                }
                Ok(None)
            }
            Err(error) => {
                let input_error = self.decoder.is_input_error(&error)
                    || matches!(
                        error.ffmpeg_kind(),
                        Some(crate::FfmpegErrorKind::Http(_) | crate::FfmpegErrorKind::Cancelled)
                    );
                self.failures = self.failures.saturating_add(1);
                if !input_error && self.auto.is_none() {
                    use crate::FfmpegErrorKind::*;
                    if self.failures <= 3
                        && (matches!(error, Error::InvalidFrame)
                            || matches!(
                                error.ffmpeg_kind(),
                                Some(InvalidData | InputChanged | OutputChanged)
                            ))
                    {
                        self.recovery = Some(RecoveryAction::SkipPacket);
                        return Ok(None);
                    }
                    if self.failures == 1
                        && (matches!(error, Error::Hardware(_))
                            || matches!(error.ffmpeg_kind(), Some(External)))
                    {
                        let backend = self.backend.clone();
                        let position = self.position();
                        if let Ok(device) = backend.open(self.device()) {
                            self.decoder.reset();
                            if self
                                .try_activate_backend(
                                    &backend,
                                    device.as_ref(),
                                    self.options,
                                    position,
                                )
                                .is_ok()
                            {
                                self.recovery = Some(RecoveryAction::RestartDecoder);
                                return Ok(None);
                            }
                        }
                    }
                }
                if self.auto.is_some()
                    && !input_error
                    && matches!(
                        error,
                        Error::Hardware(_) | Error::Ffmpeg { .. } | Error::InvalidFrame
                    )
                    && self.recover_auto_decode_from_failure(&error).is_ok()
                {
                    self.recovery = Some(RecoveryAction::Fallback);
                    return Ok(None);
                }
                self.recovery = Some(RecoveryAction::Reopen);
                self.failed = true;
                self.pause();
                Err(error)
            }
        }
    }

    // A previously slow GPU must sustain real-time playback before taking
    // over again. Keep audio ticking silently to test normal buffering too.
    fn verify_recovery(
        &mut self,
        policy: AutoDecodeOptions,
        cancelled: impl Fn() -> bool,
    ) -> Result<bool, Error> {
        self.set_volume(0.)?;
        self.play();
        let start = Instant::now();
        let mut baseline = None;
        loop {
            if cancelled() || self.is_finished() {
                return Ok(false);
            }
            drop(self.update()?);
            let now = Instant::now();
            if now.duration_since(start) >= policy.warmup {
                let (at, delivered, skipped) = *baseline.get_or_insert((
                    now,
                    self.delivered_video_frames,
                    self.skipped_video_frames,
                ));
                let elapsed = now.duration_since(at);
                if elapsed >= policy.sample_window {
                    let frames = self.delivered_video_frames - delivered;
                    let skips = self.skipped_video_frames - skipped;
                    let sample = PerformanceSample {
                        observed_fps: frames as f32 / elapsed.as_secs_f32().max(0.001),
                        skip_ratio: skips as f32 / (frames + skips).max(1) as f32,
                    };
                    let target = policy.target_fps(self.stream_fps(), self.speed);
                    self.pause();
                    #[cfg(feature = "tracing")]
                    tracing::info!(candidate = %self.backend.label, ?sample, target, "Checked live decoder recovery");
                    return Ok(frames > 0 && !self.eof && sample.meets_target(target));
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    fn stream_fps(&self) -> f32 {
        self.last_decoded_frame
            .map(|frame| {
                let micros = frame.duration.as_micros() as f32;
                if micros > 0.0 {
                    1_000_000.0 / micros
                } else {
                    30.0
                }
            })
            .unwrap_or(30.0)
    }

    fn monitor_auto_decode(&mut self) -> Result<(), Error> {
        let Some(auto) = self.auto.as_ref() else {
            return Ok(());
        };
        if auto.exhausted {
            if auto.live
                && Instant::now() >= auto.retry_at
                && auto.recovery_candidate(Instant::now()).is_none()
            {
                self.auto.as_mut().unwrap().restart_ranking();
            }
            return Ok(());
        }
        let policy = auto.policy;
        let active = self.is_playing() && !self.seeking && !self.eof && !self.is_finished();
        if !active {
            if let Some(auto) = self.auto.as_mut() {
                auto.reset_window();
            }
            return Ok(());
        }
        let now = Instant::now();
        if now < auto.warmup_until {
            if let Some(auto) = self.auto.as_mut() {
                auto.reset_window();
            }
            return Ok(());
        }
        let Some(start) = auto.window_start else {
            let auto = self.auto.as_mut().expect("auto state exists");
            auto.window_start = Some(now);
            auto.window_delivered = self.delivered_video_frames;
            auto.window_skipped = self.skipped_video_frames;
            return Ok(());
        };
        let elapsed = now.duration_since(start);
        if elapsed < policy.sample_window {
            return Ok(());
        }
        let frames = self
            .delivered_video_frames
            .saturating_sub(auto.window_delivered);
        let skips = self
            .skipped_video_frames
            .saturating_sub(auto.window_skipped);
        {
            let auto = self.auto.as_mut().expect("auto state exists");
            auto.window_start = Some(now);
            auto.window_delivered = self.delivered_video_frames;
            auto.window_skipped = self.skipped_video_frames;
        }
        let stream_fps = self.stream_fps();
        let target_fps = policy.target_fps(stream_fps, self.speed);
        let observed = frames as f32 / elapsed.as_secs_f32().max(0.001);
        let skip_ratio = if frames + skips > 0 {
            skips as f32 / (frames + skips) as f32
        } else {
            0.0
        };
        let auto = self.auto.as_mut().expect("auto state exists");
        // A blocked read or suspended worker measures wall time, not decode throughput.
        if elapsed > policy.sample_window.saturating_mul(2) || frames + skips == 0 {
            auto.reset_window();
            return Ok(());
        }
        if auto.observe(
            PerformanceSample {
                observed_fps: observed,
                skip_ratio,
            },
            target_fps,
        ) {
            if auto.live && auto.slow_windows > 3 {
                return Ok(());
            }
            #[cfg(feature = "tracing")]
            tracing::warn!(
                observed_fps = observed,
                target_fps,
                skipped_frames = skips,
                skip_ratio,
                current = %self.backend.label,
                "Automatic decoder performance below target"
            );
            if !auto.live {
                self.switch_auto_decode()?;
            }
        } else {
            #[cfg(feature = "tracing")]
            tracing::debug!(
                observed_fps = observed,
                target_fps,
                skipped_frames = skips,
                skip_ratio,
                current = %self.backend.label,
                "Automatic decoder performance sample"
            );
        }
        Ok(())
    }

    fn recover_auto_decode_from_failure(&mut self, cause: &Error) -> Result<(), Error> {
        let Some(auto) = self.auto.as_mut() else {
            return Err(Error::Hardware("automatic decode is not enabled"));
        };
        auto.mark_current_failed();
        let original = self.backend.clone();
        let position = self.position();
        let options = self.options;
        let device = self.renderer.device().clone();
        let mut last_error = None;

        #[cfg(not(feature = "tracing"))]
        let _ = cause;
        #[cfg(feature = "tracing")]
        tracing::warn!(
            current = %original.label,
            error = %cause,
            "Active decoder failed; trying fallback candidate"
        );

        while let Some(next) = self.auto.as_ref().and_then(|auto| auto.next_for_failure()) {
            let candidate = self.auto.as_ref().expect("auto state exists").candidates[next].clone();
            #[cfg(feature = "tracing")]
            tracing::info!(
                from = %original.label,
                candidate = %candidate.label,
                "Trying fallback decoder candidate after failure"
            );
            let decode_device = match candidate.open(&device) {
                Ok(decode_device) => decode_device,
                Err(error) => {
                    if let Some(auto) = self.auto.as_mut() {
                        auto.mark_candidate_failed(next);
                    }
                    last_error = Some(error);
                    continue;
                }
            };
            self.decoder.reset();
            match self.try_activate_backend(&candidate, decode_device.as_ref(), options, position) {
                Ok(()) => {
                    let switches = if let Some(auto) = self.auto.as_mut() {
                        auto.current = next;
                        auto.switches = auto.switches.saturating_add(1);
                        auto.reset_window();
                        auto.warmup_until = Instant::now() + auto.policy.warmup;
                        auto.exhausted = false;
                        auto.switches
                    } else {
                        0
                    };
                    #[cfg(not(feature = "tracing"))]
                    let _ = switches;
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        from = %original.label,
                        to = %self.backend.label,
                        switches,
                        "Switched decoder after failure"
                    );
                    return Ok(());
                }
                Err(error) => {
                    if let Some(auto) = self.auto.as_mut() {
                        auto.mark_candidate_failed(next);
                    }
                    self.decoder.reset();
                    self.backend = original.clone();
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or(Error::Hardware("all decoder candidates failed")))
    }

    fn switch_auto_decode(&mut self) -> Result<(), Error> {
        let Some(auto) = self.auto.as_mut() else {
            return Ok(());
        };
        auto.mark_current_device_slow();
        let original_index = auto.current;
        let mut index = original_index;
        let position = self.position();
        let original = self.backend.clone();
        let mut decoder_reset = false;
        let mut last_error = None;
        let options = self.options;
        let device = self.renderer.device().clone();

        while let Some(next) = self
            .auto
            .as_ref()
            .and_then(|auto| auto.next_for_low_performance(index))
        {
            let candidate = self.auto.as_ref().expect("auto state exists").candidates[next].clone();
            #[cfg(feature = "tracing")]
            tracing::info!(
                from = %original.label,
                candidate = %candidate.label,
                "Trying automatic decoder candidate"
            );
            // Open the hardware device before tearing down the active decoder,
            // so unavailable backends (e.g. VDPAU without X11) are skipped cleanly.
            let decode_device = match candidate.open(&device) {
                Ok(decode_device) => decode_device,
                Err(error) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        candidate = %candidate.label,
                        error = %error,
                        "Skipping unavailable automatic decoder candidate"
                    );
                    if let Some(auto) = self.auto.as_mut() {
                        auto.mark_candidate_failed(next);
                    }
                    last_error = Some(error);
                    index = next;
                    continue;
                }
            };

            self.decoder.reset();
            decoder_reset = true;
            match self.try_activate_backend(&candidate, decode_device.as_ref(), options, position) {
                Ok(()) => {
                    let switches = if let Some(auto) = self.auto.as_mut() {
                        auto.current = next;
                        auto.switches = auto.switches.saturating_add(1);
                        auto.reset_window();
                        auto.warmup_until = Instant::now() + auto.policy.warmup;
                        auto.exhausted = false;
                        auto.switches
                    } else {
                        0
                    };
                    #[cfg(not(feature = "tracing"))]
                    let _ = switches;
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        from = %original.label,
                        to = %self.backend.label,
                        switches,
                        "Switched automatic decoder"
                    );
                    return Ok(());
                }
                Err(error) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        candidate = %candidate.label,
                        error = %error,
                        "Automatic decoder candidate failed verification"
                    );
                    if let Some(auto) = self.auto.as_mut() {
                        auto.mark_candidate_failed(next);
                    }
                    self.decoder.reset();
                    self.backend = original.clone();
                    last_error = Some(error);
                    index = next;
                }
            }
        }

        // All candidates have been exhausted; pick the best-performing tried candidate.
        let ranked = self
            .auto
            .as_mut()
            .map(|auto| {
                auto.exhausted = true;
                auto.ranked_tried_indices()
            })
            .unwrap_or_default();

        #[cfg(feature = "tracing")]
        if let Some(auto) = self.auto.as_ref() {
            let summary: Vec<String> = ranked
                .iter()
                .filter_map(|&idx| {
                    let sample = auto.samples.get(idx).copied().flatten()?;
                    let label = &auto.candidates[idx].label;
                    Some(format!(
                        "{label} (fps={:.1}, skip_ratio={:.2})",
                        sample.observed_fps, sample.skip_ratio
                    ))
                })
                .collect();
            tracing::info!(
                ranked = ?summary,
                "All automatic decoder candidates exhausted; selecting best tried decoder"
            );
        }

        for best in ranked {
            if best == original_index {
                if !decoder_reset {
                    #[cfg(feature = "tracing")]
                    tracing::info!(
                        current = %original.label,
                        "Keeping current decoder as best performing candidate"
                    );
                    return Ok(());
                }
                let restore = original.open(&device).and_then(|decode_device| {
                    self.try_activate_backend(&original, decode_device.as_ref(), options, position)
                });
                match restore {
                    Ok(()) => {
                        #[cfg(feature = "tracing")]
                        tracing::warn!(
                            current = %original.label,
                            "Restored original decoder as best performing candidate"
                        );
                        return Ok(());
                    }
                    Err(error) => {
                        #[cfg(feature = "tracing")]
                        tracing::warn!(
                            candidate = %original.label,
                            error = %error,
                            "Failed to restore original decoder"
                        );
                        self.decoder.reset();
                        last_error = Some(error);
                        continue;
                    }
                }
            }
            let candidate = self.auto.as_ref().expect("auto state exists").candidates[best].clone();
            #[cfg(feature = "tracing")]
            tracing::info!(
                from = %original.label,
                candidate = %candidate.label,
                "Attempting to restore best performing decoder"
            );
            let decode_device = match candidate.open(&device) {
                Ok(decode_device) => decode_device,
                Err(error) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        candidate = %candidate.label,
                        error = %error,
                        "Failed to reopen best performing decoder candidate"
                    );
                    last_error = Some(error);
                    continue;
                }
            };
            self.decoder.reset();
            decoder_reset = true;
            match self.try_activate_backend(&candidate, decode_device.as_ref(), options, position) {
                Ok(()) => {
                    let switches = if let Some(auto) = self.auto.as_mut() {
                        auto.current = best;
                        auto.switches = auto.switches.saturating_add(1);
                        auto.reset_window();
                        auto.warmup_until = Instant::now() + auto.policy.warmup;
                        auto.switches
                    } else {
                        0
                    };
                    #[cfg(not(feature = "tracing"))]
                    let _ = switches;
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        from = %original.label,
                        to = %self.backend.label,
                        switches,
                        "All automatic decoders exhausted; restored best performing decoder"
                    );
                    return Ok(());
                }
                Err(error) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        candidate = %candidate.label,
                        error = %error,
                        "Failed to reactivate best performing decoder candidate"
                    );
                    self.decoder.reset();
                    self.backend = original.clone();
                    last_error = Some(error);
                }
            }
        }

        if !decoder_reset {
            return Ok(());
        }
        let error = last_error.unwrap_or(Error::Hardware("no usable automatic decoder"));
        #[cfg(feature = "tracing")]
        tracing::error!(error = %error, "Failed to restore any automatic decoder candidate");
        Err(error)
    }

    fn try_activate_backend(
        &mut self,
        backend: &DecodeBackend,
        decode_device: Option<&DecodeDevice>,
        options: PlayerOptions,
        position: Duration,
    ) -> Result<(), Error> {
        Self::start_decoder(&mut self.decoder, decode_device, options, false)?;
        if self.audio.is_none() && options.audio && self.decoder.has_audio() {
            self.audio = Some(AudioOutput::with_layout(
                None,
                options.volume,
                options.audio_layout,
            )?);
        }
        self.backend = backend.clone();
        self.last_decoded_frame = None;
        self.failed = false;

        // Seek back to the current playback position when the input supports
        // seeking; live/non-seekable streams continue from the demuxer head.
        let did_seek = match self.seek(position) {
            Ok(()) => true,
            Err(error) => {
                #[cfg(not(feature = "tracing"))]
                let _ = error;
                #[cfg(feature = "tracing")]
                tracing::info!(
                    candidate = %backend.label,
                    error = %error,
                    "Input is not seekable during decoder switch; continuing from current stream position"
                );
                false
            }
        };
        if !did_seek {
            self.decoded.clear();
            self.seek_frame = None;
            self.eof = false;
            self.seeking = false;
        }

        // Some drivers only reject the stream or texture import on
        // the first decoded frame. Verify it before accepting a switch.
        self.prepare_first_frame()?;

        if !did_seek && let Some(frame) = self.decoded.front() {
            let pts = frame.position;
            let volume = self.volume();
            let playing = self.is_playing();
            self.clock = pts;
            self.next_video_pts = pts.saturating_add(frame.duration);
            if let Some(audio) = &mut self.audio
                && let Ok(sink) = audio.prepare_sink(volume)
            {
                audio.install_sink(sink);
                self.audio_start = audio.frame_offset(pts);
                self.audio_cursor = self.audio_start;
                if playing {
                    audio.play();
                }
            }
            if playing {
                self.playing_since = Some(Instant::now());
            }
        }
        Ok(())
    }

    fn update_inner(&mut self) -> Result<Option<VideoFrame>, Error> {
        let saved = self.seek_frame.take();
        let mut ready = self.take_due_frame().or(saved);
        let playing = self.is_playing() && !self.seeking;
        let horizon = self.position().saturating_add(self.options.buffer_ahead);
        for _ in 0..64 {
            if (playing && ready.is_some())
                || self.eof
                || self.decoded.len() >= self.options.buffered_frames.get()
                || self
                    .decoded
                    .back()
                    .is_some_and(|frame| frame.position >= horizon)
                || (self.video.index.is_none() && self.next_video_pts > horizon)
                || self.audio_buffer_full()
            {
                break;
            }
            if let Some(frame) = self.decode_next(playing)? {
                self.decoded.push_back(frame);
                if let Some(due) = self.take_due_frame() {
                    ready = Some(due);
                }
            }
        }
        if self.seeking {
            if !self.eof
                && self.decoded.is_empty()
                && !self.audio_buffer_full()
                && (self.video.index.is_some() || self.next_video_pts <= self.clock)
            {
                self.seek_frame = ready;
                return Ok(None);
            }
            self.seeking = false;
            if self.is_playing() {
                self.playing_since = Some(Instant::now());
                self.play();
            }
        }
        Ok(ready)
    }

    fn decode_next(&mut self, playing: bool) -> Result<Option<VideoFrame>, Error> {
        match self.decoder.next()? {
            FrameEvent::EndOfStream => {
                self.enqueue_audio(None)?;
                self.eof = true;
            }
            FrameEvent::Video(info) => {
                let duration = Duration::from_micros(
                    info.duration
                        .try_into()
                        .ok()
                        .filter(|&duration| duration > 0)
                        .unwrap_or(33_333),
                );
                let position = if info.pts == i64::MIN {
                    self.next_video_pts
                } else {
                    Duration::from_micros(info.pts.max(0) as u64)
                };
                self.next_video_pts = position.saturating_add(duration);
                self.decoded_video_frames += 1;
                // Decode every packet to keep references intact, but skip pixel
                // conversion when this frame has already missed its display interval.
                if self.seeking
                    && self
                        .next_video_pts
                        .saturating_add(Duration::from_millis(250))
                        < self.clock
                {
                    return Ok(None);
                }
                if playing
                    && self.delivered_video_frames > 0
                    && self.next_video_pts <= self.position()
                {
                    self.skipped_video_frames = self.skipped_video_frames.saturating_add(1);
                    return Ok(None);
                }
                let (texture, path) = self.renderer.render(
                    &mut self.decoder,
                    info,
                    self.backend.decode_config.as_ref(),
                    self.backend.method,
                )?;
                let frame = VideoFrame {
                    texture,
                    position,
                    duration,
                    path,
                    rotation: info.rotation as u16,
                    mirrored: info.mirrored != 0,
                    output: self.options.output,
                    source_color: (info.primaries, info.transfer),
                    hdr: info.hdr,
                    sample_aspect_ratio: if info.sar_num > 0 && info.sar_den > 0 {
                        (info.sar_num as u32, info.sar_den as u32)
                    } else {
                        (1, 1)
                    },
                    recycler: Some(self.renderer.recycler()),
                };
                self.last_decoded_frame = Some(frame.info());
                return Ok(Some(frame));
            }
            FrameEvent::Audio(pts) => {
                self.enqueue_audio(Some(pts))?;
                if self.video.index.is_none() {
                    if let Some(audio) = &self.audio {
                        self.next_video_pts = Duration::from_secs_f64(
                            self.audio_cursor as f64 / f64::from(audio.sample_rate()),
                        );
                    }
                    // Preserve the prepared-player contract for audio-only sources.
                    if self.last_decoded_frame.is_none() {
                        let frame = VideoFrame {
                            texture: self.renderer.audio_placeholder(),
                            position: Duration::ZERO,
                            duration: Duration::ZERO,
                            rotation: 0,
                            mirrored: false,
                            output: self.options.output,
                            source_color: (0, 0),
                            hdr: Default::default(),
                            sample_aspect_ratio: (1, 1),
                            path: DecodeMethod::Software,
                            recycler: None,
                        };
                        self.last_decoded_frame = Some(frame.info());
                        return Ok(Some(frame));
                    }
                }
            }
        }
        Ok(None)
    }

    fn prepare_first_frame(&mut self) -> Result<(), Error> {
        self.decoder.begin_first_frame();
        while !self.eof {
            if let Some(frame) = self.decode_next(false)? {
                if !frame.path.is_zero_copy() {
                    // write_texture defers GPU upload until a submission.
                    self.renderer.submit_and_wait(std::iter::empty())?;
                }
                self.decoded.push_back(frame);
                self.sample_input();
                self.decoder.commit_first_frame();
                return Ok(());
            }
        }
        Err(Error::NoVideoFrame)
    }

    fn sample_input(&mut self) {
        self.input_meter
            .sample(Instant::now(), self.decoder.input_counters());
    }

    fn audio_buffer_full(&self) -> bool {
        self.audio.as_ref().is_some_and(|audio| audio.len() >= 128)
    }

    fn take_due_frame(&mut self) -> Option<VideoFrame> {
        let mut ready = None;
        let now = self.position();
        while self
            .decoded
            .front()
            .is_some_and(|frame| frame.position <= now)
        {
            ready = self.decoded.pop_front();
        }
        ready
    }

    fn enqueue_audio(&mut self, pts: Option<i64>) -> Result<(), Error> {
        let flush = pts.is_none();
        if let Some(audio) = &self.audio {
            let rate = audio.sample_rate();
            let channels = audio.channels();
            let capacity = self
                .decoder
                .audio_interleaved(&mut [], 0, flush, rate, channels)?;
            if capacity != 0 {
                let mut samples = vec![0.0f32; capacity as usize * channels];
                let frames = self.decoder.audio_interleaved(
                    &mut samples,
                    capacity,
                    flush,
                    rate,
                    channels,
                )?;
                samples.truncate(frames as usize * channels);
                if let Some(pts) = pts.filter(|pts| *pts != i64::MIN) {
                    let start = audio.frame_offset(Duration::from_micros(pts.max(0) as u64));
                    let tolerance = u64::from(rate) / 100;
                    let gap = start.saturating_sub(self.audio_cursor);
                    // Ignore small differences from timestamp rounding and resampler latency.
                    if gap > tolerance {
                        let count =
                            usize::try_from(gap.saturating_mul(channels as u64)).map_err(|_| {
                                Error::Configuration("audio timestamp exceeds address space")
                            })?;
                        audio.append_silence(
                            ((count / channels) as f64 / f64::from(self.speed)).round() as usize
                                * channels,
                        );
                        self.audio_cursor = start;
                    } else if start < self.audio_start
                        || self.audio_cursor.saturating_sub(start) > tolerance
                    {
                        let overlap = self.audio_cursor.saturating_sub(start).min(frames as u64);
                        samples.drain(..overlap as usize * channels);
                    }
                }
                if !samples.is_empty() {
                    self.audio_cursor = self
                        .audio_cursor
                        .saturating_add((samples.len() / channels) as u64);
                    audio.append_samples(match &mut self.tempo {
                        Some(tempo) => tempo.process(&samples)?,
                        None => samples,
                    });
                }
            }
            if flush && let Some(mut tempo) = self.tempo.take() {
                audio.append_samples(tempo.process(&[])?);
            }
        }
        Ok(())
    }
}

impl video_player_core::backend::PlaybackBackend for Player {
    type Error = Error;

    fn play(&mut self) {
        Player::play(self);
    }

    fn pause(&mut self) {
        Player::pause(self);
    }

    fn is_playing(&self) -> bool {
        Player::is_playing(self)
    }

    fn is_finished(&self) -> bool {
        Player::is_finished(self)
    }

    fn is_seeking(&self) -> bool {
        Player::is_seeking(self)
    }

    fn position(&self) -> Duration {
        Player::position(self)
    }

    fn duration(&self) -> Option<Duration> {
        Player::duration(self)
    }

    fn speed(&self) -> f32 {
        Player::speed(self)
    }

    fn set_speed(&mut self, speed: f32) -> Result<(), Self::Error> {
        Player::set_speed(self, speed)
    }

    fn volume(&self) -> f32 {
        Player::volume(self)
    }

    fn set_volume(&mut self, volume: f32) -> Result<(), Self::Error> {
        Player::set_volume(self, volume)
    }

    fn seek(&mut self, position: Duration) -> Result<(), Self::Error> {
        Player::seek(self, position)
    }

    fn status(&self) -> PlaybackStatus {
        Player::status(self)
    }

    fn video_buffered(&self) -> Duration {
        Player::playback_info(self).video_buffered
    }

    fn audio_buffered(&self) -> Option<Duration> {
        Player::playback_info(self).audio_buffered
    }

    fn delivered_video_frames(&self) -> u64 {
        Player::playback_info(self).delivered_video_frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(key: &str, method: DecodeMethod) -> DecodeBackend {
        DecodeBackend {
            method,
            node: None,
            decode_config: None,
            device_key: key.into(),
            label: key.into(),
        }
    }

    #[test]
    fn recovery_backoff_is_bounded_and_skips_unavailable_hardware() {
        let mut state = AutoDecodeState::new(
            AutoDecodeOptions::default(),
            vec![
                backend("gpu", DecodeMethod::ZeroCopy(HardwareBackend::Vaapi)),
                backend("cpu", DecodeMethod::Software),
            ],
            0,
        );
        state.record_sample(PerformanceSample {
            observed_fps: 10.,
            skip_ratio: 0.7,
        });
        state.current = 1;
        state.switches = 1;
        let now = Instant::now();
        state.retry_at = now + state.retry_delay;
        assert_eq!(state.recovery_candidate(now), None);
        assert_eq!(
            state.recovery_candidate(now + Duration::from_secs(30)),
            Some(0)
        );
        for delay in [60, 120, 240, 300, 300] {
            let at = state.retry_at;
            state.defer_retry(at);
            assert_eq!(state.retry_at - at, Duration::from_secs(delay));
        }
        state.mark_candidate_failed(0);
        assert_eq!(state.recovery_candidate(state.retry_at), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires VAAPI and VIDEO_PLAYER_TEST_FILE with 5 seconds of H.264"]
    fn live_recovery_verifies_hardware_before_returning_from_software() {
        let path = std::env::var("VIDEO_PLAYER_TEST_FILE").unwrap();
        let open = || MediaInput::open(&path);
        let selection = crate::SelectionOptions {
            backend: Some(HardwareBackend::Vaapi),
            readback: false,
            runtime: Some(AutoDecodeOptions::default()),
            ..Default::default()
        };
        let adapters = devices::enumerate_adapters_sync(selection);
        let adapter = adapters
            .iter()
            .find(|a| a.get_info().device_type == wgpu::DeviceType::IntegratedGpu)
            .unwrap();
        let (device, queue) =
            pollster::block_on(selection.request_render_device(adapter, &Default::default()))
                .unwrap();
        let mut hw = selection
            .select_on_device(
                open().unwrap(),
                &device,
                &queue,
                PlayerOptions {
                    audio: false,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(hw.backend.method.is_hardware());
        hw.defer_live_switches();
        hw.play();
        let state = hw.auto.as_mut().unwrap();
        for _ in 0..3 {
            state.observe(
                PerformanceSample {
                    observed_fps: 8.,
                    skip_ratio: 0.8,
                },
                50.,
            );
        }
        let mut cpu = hw
            .live_switch()
            .unwrap()
            .prepare(open, || false)
            .unwrap()
            .unwrap();
        drop(hw);
        assert_eq!(cpu.backend.method, DecodeMethod::Software);
        cpu.play();
        assert!(cpu.live_switch().is_none());
        cpu.auto.as_mut().unwrap().retry_at = Instant::now();
        let mut plan = cpu.live_switch().unwrap();
        assert!(plan.kind() == LiveProbeKind::Recovery);
        plan.state.policy.min_fps = 500.;
        plan.state.policy.warmup = Duration::ZERO;
        plan.state.policy.sample_window = Duration::from_millis(200);
        assert!(plan.prepare(open, || false).unwrap().is_none());
        let mut recovered = cpu
            .live_switch()
            .unwrap()
            .prepare(open, || false)
            .unwrap()
            .unwrap();
        assert!(recovered.backend.method.is_hardware());
        assert_eq!(recovered.auto_decode_switches(), 2);
        assert_eq!(recovered.volume(), cpu.volume());
        assert!(!recovered.is_playing());
        recovered.play();
        assert!(recovered.live_switch().is_none());
        assert!(recovered.auto.as_ref().unwrap().slow_devices.is_empty());
    }

    #[test]
    fn stall_does_not_displace_healthy_hardware() {
        let mut state = AutoDecodeState::new(
            AutoDecodeOptions::default(),
            vec![
                backend("gpu", DecodeMethod::ZeroCopy(HardwareBackend::Vaapi)),
                backend("cpu", DecodeMethod::Software),
            ],
            0,
        );
        let healthy = PerformanceSample {
            observed_fps: 59.,
            skip_ratio: 0.,
        };
        let stall = PerformanceSample {
            observed_fps: 2.49,
            skip_ratio: 0.78,
        };
        assert!(!state.observe(healthy, 50.));
        assert!(!state.observe(stall, 50.));
        assert!(!state.observe(healthy, 50.));
        assert!(!state.observe(stall, 50.));
        assert!(!state.observe(stall, 50.));
        assert!(state.observe(stall, 50.));
        assert!(!state.observe(healthy, 50.));
        assert_eq!(state.slow_windows, 0);
        assert_eq!(state.samples[0], Some(healthy));
        state.current = 1;
        state.record_sample(PerformanceSample {
            observed_fps: 19.,
            skip_ratio: 0.55,
        });
        assert_eq!(state.ranked_tried_indices(), vec![0, 1]);
    }

    #[test]
    fn pause_breaks_consecutive_high_skip_windows() {
        let mut state = AutoDecodeState::new(
            AutoDecodeOptions::default(),
            vec![backend(
                "gpu",
                DecodeMethod::ZeroCopy(HardwareBackend::Vaapi),
            )],
            0,
        );
        let skips = PerformanceSample {
            observed_fps: 52.,
            skip_ratio: 0.15,
        };
        assert!(!state.observe(skips, 50.));
        assert!(!state.observe(skips, 50.));
        state.reset_window();
        assert!(!state.observe(skips, 50.));
    }

    #[test]
    fn auto_fallback_switches_between_devices_on_low_performance() {
        let candidates = vec![
            backend("gpu-a", DecodeMethod::ZeroCopy(HardwareBackend::D3d12)),
            backend("gpu-a", DecodeMethod::ZeroCopy(HardwareBackend::D3d11va)),
            backend("gpu-b", DecodeMethod::Readback(HardwareBackend::D3d12)),
            backend("gpu-a", DecodeMethod::Readback(HardwareBackend::Cuda)),
            backend("gpu-b", DecodeMethod::Readback(HardwareBackend::Qsv)),
            backend("software", DecodeMethod::Software),
        ];
        let mut state = AutoDecodeState::new(AutoDecodeOptions::default(), candidates, 0);
        // gpu-a is slow: skip gpu-a's D3d11va and jump straight to gpu-b.
        state.mark_current_device_slow();
        assert_eq!(state.next_for_low_performance(0), Some(2));

        // If gpu-b's D3d12 fails (not slow), skip gpu-a's Cuda and try gpu-b's Qsv.
        state.mark_candidate_failed(2);
        assert_eq!(state.next_for_low_performance(2), Some(4));

        // Now suppose gpu-b's Qsv activates and is ALSO slow:
        // must not bounce back to gpu-a; go straight to software.
        state.current = 4;
        state.mark_current_device_slow();
        assert_eq!(state.next_for_low_performance(4), Some(5));

        // Once already on software, no further switch is attempted.
        state.current = 5;
        assert_eq!(state.next_for_low_performance(5), None);
    }

    #[test]
    fn failure_fallback_tries_same_device_other_methods_first() {
        let candidates = vec![
            backend("gpu-a", DecodeMethod::ZeroCopy(HardwareBackend::D3d12)),
            backend("gpu-a", DecodeMethod::ZeroCopy(HardwareBackend::D3d11va)),
            backend("gpu-b", DecodeMethod::Readback(HardwareBackend::D3d12)),
            backend("gpu-a", DecodeMethod::Readback(HardwareBackend::Cuda)),
            backend("software", DecodeMethod::Software),
        ];
        let mut state = AutoDecodeState::new(AutoDecodeOptions::default(), candidates, 0);

        // D3d12 failed on gpu-a -> try D3d11va on gpu-a first.
        state.mark_current_failed();
        assert_eq!(state.next_for_failure(), Some(1));

        // D3d11va also failed on gpu-a -> try Cuda on gpu-a next before leaving gpu-a.
        state.current = 1;
        state.mark_current_failed();
        assert_eq!(state.next_for_failure(), Some(3));

        // Cuda also failed on gpu-a -> move to gpu-b.
        state.current = 3;
        state.mark_current_failed();
        assert_eq!(state.next_for_failure(), Some(2));

        // gpu-b also failed -> fall back to CPU software.
        state.current = 2;
        state.mark_current_failed();
        assert_eq!(state.next_for_failure(), Some(4));
    }

    #[test]
    fn ranked_tried_indices_prefers_higher_fps_then_lower_skip_ratio_then_earlier() {
        let mut state = AutoDecodeState::new(
            AutoDecodeOptions::default(),
            vec![
                backend("gpu-a", DecodeMethod::ZeroCopy(HardwareBackend::Vaapi)),
                backend("gpu-b", DecodeMethod::Readback(HardwareBackend::Vaapi)),
                backend("gpu-c", DecodeMethod::Readback(HardwareBackend::Vulkan)),
                backend("software", DecodeMethod::Software),
            ],
            0,
        );
        state.record_sample(PerformanceSample {
            observed_fps: 40.0,
            skip_ratio: 0.2,
        });
        state.current = 1;
        state.record_sample(PerformanceSample {
            observed_fps: 40.0,
            skip_ratio: 0.1,
        });
        // index 2 was never sampled (e.g. failed to open)
        state.current = 3;
        state.record_sample(PerformanceSample {
            observed_fps: 15.0,
            skip_ratio: 0.5,
        });

        // gpu-b (40fps, 0.1 skip) > gpu-a (40fps, 0.2 skip) > software (15fps)
        assert_eq!(state.ranked_tried_indices(), vec![1, 0, 3]);

        // Equal fps and skip_ratio prefers earlier candidate in preference order.
        state.current = 0;
        state.record_sample(PerformanceSample {
            observed_fps: 40.0,
            skip_ratio: 0.1,
        });
        assert_eq!(state.ranked_tried_indices(), vec![0, 1, 3]);
    }
}

#[cfg(all(test, any(target_os = "linux", windows)))]
#[path = "physical_gpu.rs"]
mod physical_gpu;
