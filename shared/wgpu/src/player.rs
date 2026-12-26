//! Player implementation shared by the wgpu-versioned crates.

use std::{
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use video_player_core::{
    AudioOutput, DecodeMethod, Decoder, Error, FrameEvent, HardwareAcceleration, HardwareBackend,
    InputMeter, InputOptions, MediaInput as CoreMediaInput, PlaybackInfo, PlaybackStatus,
    PlayerOptions, VideoFrameInfo, VideoStreamInfo,
};

#[cfg(target_os = "linux")]
use crate::vaapi;
use crate::vulkan::VulkanDevice;
use crate::{video, vulkan};

pub use video_player_core::DecodePath;

pub struct VideoFrame {
    /// RGBA8 frame. The same texture can be bound by the caller as a sampled texture.
    ///
    /// The texture keeps this frame for as long as the `VideoFrame` is alive.
    /// Dropping it returns the texture to the player's pool, which may render a
    /// later frame into it, so keep the frame while its texture is on screen.
    pub texture: wgpu::Texture,
    pub position: Duration,
    pub duration: Duration,
    pub path: DecodePath,
    recycler: Option<Arc<video::Recycler>>,
}

impl VideoFrame {
    pub fn info(&self) -> VideoFrameInfo {
        VideoFrameInfo {
            position: self.position,
            duration: self.duration,
            width: self.texture.width(),
            height: self.texture.height(),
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

struct PlaybackDevice {
    device: wgpu::Device,
    queue: wgpu::Queue,
    decode_config: Option<Arc<vulkan::DecodeConfig>>,
    platform: i32,
}

pub struct Player {
    // The FFmpeg contexts must drop before the Vulkan device and extension names.
    decoder: Decoder,
    renderer: video::Renderer,
    decode_config: Option<Arc<vulkan::DecodeConfig>>,
    options: PlayerOptions,
    audio: Option<AudioOutput>,
    video: VideoStreamInfo,
    input_meter: InputMeter,
    last_decoded_frame: Option<VideoFrameInfo>,
    decoded_video_frames: u64,
    delivered_video_frames: u64,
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
}

/// An open demuxer that can be handed to the player after examining the stream.
#[derive(Debug)]
pub struct MediaInput {
    inner: CoreMediaInput,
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
    pub error: Error,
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
            inner: CoreMediaInput::open_with_options(source, options)?,
        })
    }

    pub fn video(&self) -> &VideoStreamInfo {
        self.inner.video()
    }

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
        let options = method.apply(options);
        let gpu =
            match Player::request_input_device(&self.inner, adapter, descriptor, options).await {
                Ok(gpu) => gpu,
                Err(error) => return Err(PrepareError { error, input: self }),
            };
        let (mut decoder, video, capabilities) = self.inner.into_parts();
        let audio = match Player::start_decoder(
            &mut decoder,
            &gpu.device,
            options,
            gpu.decode_config.as_ref(),
            gpu.platform,
        ) {
            Ok(audio) => audio,
            Err(error) => {
                decoder.reset();
                return Err(PrepareError {
                    error,
                    input: MediaInput {
                        inner: CoreMediaInput::from_parts(decoder, video, capabilities),
                    },
                });
            }
        };
        let mut player = Player::from_started(
            decoder,
            video,
            &gpu.device,
            &gpu.queue,
            options,
            gpu.decode_config,
            audio,
        );
        match player.prepare_first_frame() {
            Ok(()) => Ok(PreparedPlayer { player }),
            Err(error) => {
                // Close the failed decoder before its wgpu device is dropped.
                player.decoder.reset();
                let Player { decoder, video, .. } = player;
                Err(PrepareError {
                    error,
                    input: MediaInput {
                        inner: CoreMediaInput::from_parts(decoder, video, capabilities),
                    },
                })
            }
        }
    }

    /// Return decoder candidates for this stream and adapter, in order of
    /// preference. Final profile negotiation and texture import can fail
    /// during playback, even for a method listed here.
    pub fn decode_methods(&self, adapter: &wgpu::Adapter) -> Vec<DecodeMethod> {
        let capabilities = self.inner.capabilities();
        let mut methods = Vec::new();
        if capabilities.vulkan && crate::vulkan::supports_codec(adapter, &self.video().codec) {
            methods.push(DecodeMethod::VulkanVideo);
        }
        #[cfg(target_os = "linux")]
        if capabilities.vaapi {
            let default_device = video_player_core::platform_available(1, None);
            if crate::vulkan::supports_vaapi(adapter) {
                let node = crate::vaapi::adapter_render_node(adapter);
                let available = node.as_ref().map_or(default_device, |node| {
                    video_player_core::platform_available(1, Some(node))
                });
                if available {
                    methods.push(DecodeMethod::Vaapi {
                        allow_readback: false,
                    });
                }
            }
            if default_device {
                methods.push(DecodeMethod::Vaapi {
                    allow_readback: true,
                });
            }
        }
        #[cfg(windows)]
        if capabilities.d3d12 && video_player_core::platform_available(2, None) {
            if adapter.get_info().backend == wgpu::Backend::Dx12
                && !crate::video::planar_features(adapter).is_empty()
            {
                methods.push(DecodeMethod::D3d12 {
                    allow_readback: false,
                });
            }
            methods.push(DecodeMethod::D3d12 {
                allow_readback: true,
            });
        }
        if capabilities.software {
            methods.push(DecodeMethod::Software);
        }
        methods
    }
}

impl Player {
    /// Request a device for this adapter and open a local file or FFmpeg URL. The default
    /// policy tries Vulkan Video, then VA-API on Linux or D3D12 Video on Windows.
    ///
    /// # Safety
    ///
    /// If Vulkan Video is enabled, serialize submissions on the returned
    /// queue with the player's update and destruction. See [Self::open_vulkan].
    pub async unsafe fn open(
        source: impl AsRef<Path>,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let input = MediaInput::open(source)?;
        unsafe { Self::open_input(input, adapter, descriptor, options).await }
    }

    /// Create a paused player from a previously probed input. Use
    /// [DecodeMethod::apply] to apply a method returned by [MediaInput::decode_methods].
    ///
    /// # Safety
    ///
    /// When using Vulkan Video, serialize queue submissions with player
    /// updates and destruction as described by [Self::open_vulkan].
    pub async unsafe fn open_input(
        input: MediaInput,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let gpu = Self::request_input_device(&input.inner, adapter, descriptor, options).await?;
        Self::open_inner(
            input.inner,
            &gpu.device,
            &gpu.queue,
            options,
            gpu.decode_config,
            gpu.platform,
        )
    }

    async fn request_input_device(
        input: &CoreMediaInput,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
    ) -> Result<PlaybackDevice, Error> {
        let backend = options.hardware_backend;
        let platform = if options.hardware == HardwareAcceleration::Disabled {
            0
        } else {
            backend.platform()
        };
        if options.hardware != HardwareAcceleration::Disabled
            && matches!(backend, HardwareBackend::Auto | HardwareBackend::Vulkan)
        {
            match VulkanDevice::request_for_stream(adapter, descriptor, Some(&input.video().codec))
            {
                Ok(gpu) => {
                    return Ok(PlaybackDevice {
                        device: gpu.device().clone(),
                        queue: gpu.queue().clone(),
                        decode_config: Some(gpu.decode.clone()),
                        platform,
                    });
                }
                Err(error)
                    if platform == 0
                        && matches!(
                            options.hardware,
                            HardwareAcceleration::Required | HardwareAcceleration::RequireHardware
                        ) =>
                {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        if platform == 0
            && matches!(
                options.hardware,
                HardwareAcceleration::Required | HardwareAcceleration::RequireHardware
            )
        {
            return Err(Error::Hardware(
                "the selected decode backend is unavailable for this policy or platform",
            ));
        }
        #[cfg(target_os = "linux")]
        if platform == 1 {
            match vulkan::request_vaapi(adapter, descriptor) {
                Ok((device, queue)) => {
                    return Ok(PlaybackDevice {
                        device,
                        queue,
                        decode_config: None,
                        platform,
                    });
                }
                Err(error) if options.hardware == HardwareAcceleration::Required => {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        #[cfg(windows)]
        let descriptor = if platform == 2 && adapter.get_info().backend == wgpu::Backend::Dx12 {
            let mut descriptor = descriptor.clone();
            descriptor.required_features |= video::planar_features(adapter);
            descriptor
        } else {
            descriptor.clone()
        };
        #[cfg(windows)]
        let descriptor = &descriptor;
        let (device, queue) = adapter
            .request_device(descriptor)
            .await
            .map_err(|error| Error::Graphics(error.to_string()))?;
        Ok(PlaybackDevice {
            device,
            queue,
            decode_config: None,
            platform,
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        self.renderer.device()
    }

    pub fn queue(&self) -> &wgpu::Queue {
        self.renderer.queue()
    }

    /// Open a local file or FFmpeg URL on an existing wgpu device. VA-API and
    /// D3D12 Video can share compatible GPU textures. Vulkan Video needs [Self::open_vulkan].
    /// The device and queue must belong to the same wgpu device.
    pub fn open_on_device(
        source: impl AsRef<Path>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        Self::open_input_on_device(MediaInput::open(source)?, device, queue, options)
    }

    /// Create a paused player from an open input on an existing wgpu device.
    /// The device and queue must belong to the same wgpu device. Use
    /// [Self::open_input_vulkan] for Vulkan Video with a shared decode device.
    pub fn open_input_on_device(
        input: MediaInput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let platform = match options.hardware {
            HardwareAcceleration::Preferred
            | HardwareAcceleration::RequireHardware
            | HardwareAcceleration::Required => options.hardware_backend.platform(),
            _ => 0,
        };
        Self::open_inner(input.inner, device, queue, options, None, platform)
    }

    /// Open a local file or FFmpeg URL on an existing wgpu device, using software decoding.
    /// The device and queue must belong to the same wgpu device.
    pub fn open_software(
        source: impl AsRef<Path>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        Self::open_inner(
            MediaInput::open(source)?.inner,
            device,
            queue,
            options,
            None,
            0,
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
        Self::open_inner(
            input.inner,
            gpu.device(),
            gpu.queue(),
            options,
            Some(gpu.decode.clone()),
            0,
        )
    }

    fn open_inner(
        input: CoreMediaInput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
        decode_config: Option<Arc<vulkan::DecodeConfig>>,
        platform: i32,
    ) -> Result<Self, Error> {
        let (mut decoder, video, _) = input.into_parts();
        let decode_config =
            decode_config.filter(|_| options.hardware != HardwareAcceleration::Disabled);
        let audio = Self::start_decoder(
            &mut decoder,
            device,
            options,
            decode_config.as_ref(),
            platform,
        )?;
        Ok(Self::from_started(
            decoder,
            video,
            device,
            queue,
            options,
            decode_config,
            audio,
        ))
    }

    fn start_decoder(
        decoder: &mut Decoder,
        device: &wgpu::Device,
        options: PlayerOptions,
        decode_config: Option<&Arc<vulkan::DecodeConfig>>,
        platform: i32,
    ) -> Result<Option<AudioOutput>, Error> {
        if !options.volume.is_finite() || options.volume < 0.0 {
            return Err(Error::Configuration(
                "volume must be finite and nonnegative",
            ));
        }
        let strict = matches!(
            options.hardware,
            HardwareAcceleration::Required | HardwareAcceleration::RequireHardware
        );
        if strict && decode_config.is_none() && platform == 0 {
            return Err(Error::Hardware("no hardware decoder was configured"));
        }
        #[cfg(target_os = "linux")]
        let vaapi_device = (platform == 1 && options.hardware == HardwareAcceleration::Required)
            .then(|| vaapi::render_node(device))
            .flatten();
        #[cfg(target_os = "linux")]
        let vaapi_device = vaapi_device.as_deref();
        #[cfg(not(target_os = "linux"))]
        let vaapi_device = None;
        #[cfg(windows)]
        let d3d12_device = if platform == 2 {
            crate::d3d12::native_device(device)
        } else {
            0
        };
        #[cfg(not(windows))]
        let d3d12_device = 0;
        let vk = decode_config.map(|config| config.native());
        decoder.start(
            options.audio,
            strict,
            vk.as_ref(),
            platform,
            vaapi_device,
            d3d12_device,
        )?;
        let audio = if decoder.has_audio() {
            Some(AudioOutput::open(options.volume)?)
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
        decode_config: Option<Arc<vulkan::DecodeConfig>>,
        audio: Option<AudioOutput>,
    ) -> Self {
        let input_meter = InputMeter::new(Instant::now(), decoder.input_counters());
        Self {
            decoder,
            renderer: video::Renderer::new(device, queue, options.buffered_frames.get()),
            decode_config,
            options,
            audio,
            video,
            input_meter,
            last_decoded_frame: None,
            decoded_video_frames: 0,
            delivered_video_frames: 0,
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
        }
    }

    pub fn play(&mut self) {
        self.playing_since.get_or_insert_with(Instant::now);
        if !self.seeking
            && let Some(audio) = &self.audio
        {
            audio.play();
        }
    }

    pub fn pause(&mut self) {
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

    pub fn position(&self) -> Duration {
        match self.playing_since {
            Some(started) if !self.seeking => self
                .clock
                .saturating_add(started.elapsed().mul_f64(f64::from(self.speed))),
            _ => self.clock,
        }
    }

    pub fn duration(&self) -> Option<Duration> {
        self.decoder.duration()
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Change the playback rate while preserving the current media position.
    /// Audio pitch changes along with the rate.
    pub fn set_speed(&mut self, speed: f32) -> Result<(), Error> {
        if !(0.25..=4.0).contains(&speed) {
            return Err(Error::Configuration(
                "playback speed must be within 0.25–4.0",
            ));
        }
        self.clock = self.position();
        if self.is_playing() {
            self.playing_since = Some(Instant::now());
        }
        self.speed = speed;
        if let Some(audio) = &self.audio {
            audio.set_speed(speed);
        }
        Ok(())
    }

    pub fn volume(&self) -> f32 {
        self.options.volume
    }

    /// Jump to a media position, preserving the playing or paused state.
    /// Call [Self::update] while [Self::is_seeking] to decode through the target.
    pub fn seek(&mut self, position: Duration) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Configuration(
                "the player must be reopened after a decode error",
            ));
        }
        let position = self.duration().map_or(position, |end| position.min(end));
        let replacement = self
            .audio
            .as_ref()
            .map(|audio| audio.prepare_sink(self.volume(), self.speed))
            .transpose()?;
        self.decoder.seek(position)?;
        if let (Some(audio), Some(sink)) = (&mut self.audio, replacement) {
            audio.install_sink(sink);
        }
        self.decoded.clear();
        self.seek_frame = None;
        self.clock = position;
        self.next_video_pts = position;
        self.audio_start =
            position.as_secs() * 48_000 + u64::from(position.subsec_micros()) * 48_000 / 1_000_000;
        self.audio_cursor = self.audio_start;
        self.eof = false;
        self.seeking = true;
        Ok(())
    }

    pub fn is_seeking(&self) -> bool {
        self.seeking
    }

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

    pub fn is_finished(&self) -> bool {
        self.finished_at(self.position())
    }

    fn finished_at(&self, position: Duration) -> bool {
        self.eof
            && position >= self.next_video_pts
            && self.decoded.is_empty()
            && self.audio.as_ref().is_none_or(|audio| audio.empty())
    }

    /// The encoded stream metadata gathered during input probing.
    pub fn video_info(&self) -> &VideoStreamInfo {
        &self.video
    }

    pub fn status(&self) -> PlaybackStatus {
        self.status_at(self.position())
    }

    fn status_at(&self, position: Duration) -> PlaybackStatus {
        if self.failed {
            PlaybackStatus::Failed
        } else if self.seeking {
            PlaybackStatus::Seeking
        } else if self.finished_at(position) {
            PlaybackStatus::Finished
        } else if !self.is_playing() {
            PlaybackStatus::Paused
        } else if !self.eof && position >= self.next_video_pts {
            PlaybackStatus::Buffering
        } else {
            PlaybackStatus::Playing
        }
    }

    /// Read playback and input counters without advancing the decoder.
    pub fn playback_info(&self) -> PlaybackInfo {
        let position = self.position();
        let audio_buffered = self.audio.as_ref().map(|audio| {
            if audio.empty() {
                return Duration::ZERO;
            }
            let end = Duration::from_secs(self.audio_cursor / 48_000)
                + Duration::from_nanos(self.audio_cursor % 48_000 * 1_000_000_000 / 48_000);
            end.saturating_sub(position)
        });
        PlaybackInfo {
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
            last_decoded_frame: self.last_decoded_frame,
            input: self
                .input_meter
                .stats(Instant::now(), self.decoder.input_counters()),
        }
    }

    /// Pump demux/decoding and return the newest frame due at the playback clock.
    /// Call regularly on the render thread. It also supports preroll while paused.
    pub fn update(&mut self) -> Result<Option<VideoFrame>, Error> {
        if self.failed {
            return Err(Error::Configuration(
                "the player must be reopened after a decode error",
            ));
        }
        let result = self.update_inner();
        self.sample_input();
        match &result {
            Ok(Some(_)) => self.delivered_video_frames += 1,
            Ok(None) => {}
            Err(_) => {
                self.failed = true;
                self.pause();
            }
        }
        result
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
            if !self.eof && self.decoded.is_empty() && !self.audio_buffer_full() {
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
                if playing
                    && self.delivered_video_frames > 0
                    && self.next_video_pts <= self.position()
                {
                    return Ok(None);
                }
                let (texture, path) = self.renderer.render(
                    &mut self.decoder,
                    info,
                    self.decode_config.as_ref(),
                    self.options.hardware == HardwareAcceleration::Required,
                )?;
                let frame = VideoFrame {
                    texture,
                    position,
                    duration,
                    path,
                    recycler: Some(self.renderer.recycler()),
                };
                self.last_decoded_frame = Some(frame.info());
                return Ok(Some(frame));
            }
            FrameEvent::Audio(pts) => self.enqueue_audio(Some(pts))?,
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
            let capacity = self.decoder.audio(&mut [], 0, flush)?;
            if capacity != 0 {
                let mut samples = vec![0.0f32; capacity as usize * 2];
                let frames = self.decoder.audio(&mut samples, capacity, flush)?;
                samples.truncate(frames as usize * 2);
                if let Some(pts) = pts.filter(|pts| *pts != i64::MIN) {
                    let start = pts.max(0) as u64 / 1_000_000 * 48_000
                        + pts.max(0) as u64 % 1_000_000 * 48_000 / 1_000_000;
                    let gap = start.saturating_sub(self.audio_cursor);
                    // Ignore small differences from timestamp rounding and resampler latency.
                    if gap > 480 {
                        let count = usize::try_from(gap.saturating_mul(2)).map_err(|_| {
                            Error::Configuration("audio timestamp exceeds address space")
                        })?;
                        audio.append_silence(count);
                        self.audio_cursor = start;
                    } else if start < self.audio_start
                        || self.audio_cursor.saturating_sub(start) > 480
                    {
                        let overlap = self.audio_cursor.saturating_sub(start).min(frames as u64);
                        samples.drain(..overlap as usize * 2);
                    }
                }
                if !samples.is_empty() {
                    self.audio_cursor = self.audio_cursor.saturating_add(samples.len() as u64 / 2);
                    audio.append_samples(samples);
                }
            }
        }
        Ok(())
    }
}
