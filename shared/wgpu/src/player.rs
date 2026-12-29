//! Player implementation shared by the wgpu-versioned crates.

use std::{
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use video_player_core::{
    AudioOutput, AutoDecodeOptions, DecodeCapabilities, DecodeMethod, Decoder, Error, FrameEvent,
    HardwareAcceleration, HardwareBackend, InputMeter, InputOptions, MediaInput as CoreMediaInput,
    PlaybackInfo, PlaybackStatus, PlayerOptions, VideoFrameInfo, VideoStreamInfo,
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

fn configured_backend(
    device: &wgpu::Device,
    options: PlayerOptions,
    decode_config: Option<Arc<vulkan::DecodeConfig>>,
    platform: i32,
) -> DecodeBackend {
    let decode_config =
        decode_config.filter(|_| options.hardware != HardwareAcceleration::Disabled);
    #[cfg(target_os = "linux")]
    let vaapi_device = (platform == 1 && options.hardware == HardwareAcceleration::Required)
        .then(|| vaapi::render_node(device))
        .flatten();
    #[cfg(not(target_os = "linux"))]
    let vaapi_device = None;
    #[cfg(windows)]
    let d3d12_device = if platform == 2 {
        d3d12::native_device(device)
    } else {
        0
    };
    #[cfg(not(windows))]
    let d3d12_device = 0;
    let class = match options.hardware {
        HardwareAcceleration::Disabled => DecodeClass::Software,
        HardwareAcceleration::Required => DecodeClass::HardwareZeroCopy,
        _ => DecodeClass::HardwareReadback,
    };
    DecodeBackend {
        platform,
        hardware: options.hardware,
        hardware_backend: options.hardware_backend,
        vaapi_device,
        d3d12_device,
        decode_config,
        device_key: "renderer".into(),
        label: "configured decoder".into(),
        class,
    }
}

fn adapter_matches(adapter: &wgpu::Adapter, info: &wgpu::AdapterInfo) -> bool {
    let other = adapter.get_info();
    other.vendor == info.vendor
        && other.device == info.device
        && other.backend == info.backend
        && other.name == info.name
}

fn resolve_target_info(
    device: &wgpu::Device,
    target_adapter: Option<&wgpu::Adapter>,
) -> Option<wgpu::AdapterInfo> {
    if let Some(adapter) = target_adapter {
        return Some(adapter.get_info());
    }
    #[cfg(wgpu_30)]
    {
        Some(device.adapter_info())
    }
    #[cfg(wgpu_27)]
    {
        let _ = device;
        None
    }
}

fn block_on_adapters(
    future: impl std::future::Future<Output = Vec<wgpu::Adapter>>,
) -> Vec<wgpu::Adapter> {
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread;

    struct WakeThread(thread::Thread);
    impl Wake for WakeThread {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(WakeThread(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(adapters) => return adapters,
            Poll::Pending => thread::park(),
        }
    }
}

fn enumerate_adapters_sync(options: PlayerOptions) -> Vec<wgpu::Adapter> {
    let backends = crate::selection::backends(options);
    #[cfg(wgpu_30)]
    let instance = {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        wgpu::Instance::new(descriptor)
    };
    #[cfg(wgpu_27)]
    let instance = {
        let descriptor = wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        };
        wgpu::Instance::new(&descriptor)
    };
    block_on_adapters(crate::enumerate_adapters(&instance, backends))
}

fn auto_decode_candidates(
    input: &MediaInput,
    target_device: &wgpu::Device,
    target_adapter: Option<&wgpu::Adapter>,
    adapters: &[wgpu::Adapter],
) -> Vec<DecodeBackend> {
    let capabilities: DecodeCapabilities = input.inner.capabilities();
    let target_info = resolve_target_info(target_device, target_adapter);
    let target_name = target_info
        .as_ref()
        .map_or_else(|| "renderer device".to_owned(), |info| info.name.clone());
    let mut candidates = Vec::new();

    #[cfg(target_os = "linux")]
    {
        let target_node = crate::vaapi::render_node(target_device);
        let target_key = target_node
            .as_ref()
            .and_then(|node| node.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("renderer:{target_name}"));
        if capabilities.vaapi {
            let available = target_node.as_ref().map_or_else(
                || video_player_core::platform_available(1, None),
                |node| video_player_core::platform_available(1, Some(node)),
            );
            if available {
                let location = target_node
                    .as_ref()
                    .and_then(|node| node.to_str().ok())
                    .unwrap_or("default VA-API device");
                candidates.push(DecodeBackend {
                    platform: 1,
                    hardware: HardwareAcceleration::Required,
                    hardware_backend: HardwareBackend::Vaapi,
                    vaapi_device: target_node.clone(),
                    d3d12_device: 0,
                    decode_config: None,
                    device_key: target_key.clone(),
                    label: format!("VA-API {location} ({target_name}, zero-copy)"),
                    class: DecodeClass::HardwareZeroCopy,
                });
                candidates.push(DecodeBackend {
                    platform: 1,
                    hardware: HardwareAcceleration::RequireHardware,
                    hardware_backend: HardwareBackend::Vaapi,
                    vaapi_device: target_node.clone(),
                    d3d12_device: 0,
                    decode_config: None,
                    device_key: target_key.clone(),
                    label: format!("VA-API {location} ({target_name}, readback)"),
                    class: DecodeClass::HardwareReadback,
                });
            }
        }
        if capabilities.vaapi {
            let target_node_text = target_node
                .as_ref()
                .and_then(|node| node.to_str().ok())
                .map(str::to_owned);
            let mut others: Vec<&wgpu::Adapter> = adapters
                .iter()
                .filter(|adapter| {
                    if target_info
                        .as_ref()
                        .is_some_and(|info| adapter_matches(adapter, info))
                    {
                        return false;
                    }
                    if let Some(target) = target_node_text.as_deref()
                        && crate::vaapi::adapter_render_node(adapter)
                            .and_then(|node| node.to_str().ok().map(str::to_owned))
                            .as_deref()
                            == Some(target)
                    {
                        return false;
                    }
                    true
                })
                .collect();
            others.sort_by_key(|adapter| match adapter.get_info().device_type {
                wgpu::DeviceType::DiscreteGpu => 0,
                wgpu::DeviceType::IntegratedGpu => 1,
                wgpu::DeviceType::VirtualGpu => 2,
                wgpu::DeviceType::Other => 3,
                wgpu::DeviceType::Cpu => 4,
            });
            let mut seen = vec![target_key.clone()];
            for adapter in others {
                let Some(node) = crate::vaapi::adapter_render_node(adapter) else {
                    continue;
                };
                let key = node.to_string_lossy().into_owned();
                if seen.contains(&key) || !video_player_core::platform_available(1, Some(&node)) {
                    continue;
                }
                seen.push(key.clone());
                let info = adapter.get_info();
                candidates.push(DecodeBackend {
                    platform: 1,
                    hardware: HardwareAcceleration::RequireHardware,
                    hardware_backend: HardwareBackend::Vaapi,
                    vaapi_device: Some(node),
                    d3d12_device: 0,
                    decode_config: None,
                    device_key: key.clone(),
                    label: format!("VA-API {key} ({}, readback)", info.name),
                    class: DecodeClass::HardwareReadback,
                });
            }
        }
    }

    #[cfg(windows)]
    {
        if capabilities.d3d12 && video_player_core::platform_available(2, None) {
            let key = format!("renderer:{target_name}");
            let target_handle = d3d12::native_device(target_device);
            candidates.push(DecodeBackend {
                platform: 2,
                hardware: HardwareAcceleration::Required,
                hardware_backend: HardwareBackend::D3d12,
                vaapi_device: None,
                d3d12_device: target_handle,
                decode_config: None,
                device_key: key.clone(),
                label: format!("D3D12 Video ({target_name}, zero-copy)"),
                class: DecodeClass::HardwareZeroCopy,
            });
            candidates.push(DecodeBackend {
                platform: 2,
                hardware: HardwareAcceleration::RequireHardware,
                hardware_backend: HardwareBackend::D3d12,
                vaapi_device: None,
                d3d12_device: target_handle,
                decode_config: None,
                device_key: key,
                label: format!("D3D12 Video ({target_name}, readback)"),
                class: DecodeClass::HardwareReadback,
            });
            candidates.push(DecodeBackend {
                platform: 2,
                hardware: HardwareAcceleration::RequireHardware,
                hardware_backend: HardwareBackend::D3d12,
                vaapi_device: None,
                d3d12_device: 0,
                decode_config: None,
                device_key: "d3d12-default".into(),
                label: "D3D12 Video (default adapter, readback)".into(),
                class: DecodeClass::HardwareReadback,
            });
        }
    }

    if capabilities.software {
        candidates.push(DecodeBackend {
            platform: 0,
            hardware: HardwareAcceleration::Disabled,
            hardware_backend: HardwareBackend::Auto,
            vaapi_device: None,
            d3d12_device: 0,
            decode_config: None,
            device_key: "software".into(),
            label: "FFmpeg software decoder".into(),
            class: DecodeClass::Software,
        });
    }
    candidates
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodeClass {
    HardwareZeroCopy,
    HardwareReadback,
    Software,
}

impl DecodeClass {
    fn is_hardware(self) -> bool {
        !matches!(self, Self::Software)
    }

    fn accepts(self, path: DecodePath) -> bool {
        match self {
            Self::HardwareZeroCopy => path.is_zero_copy(),
            Self::HardwareReadback => path.is_hardware(),
            Self::Software => matches!(path, DecodePath::SoftwareUpload),
        }
    }
}

/// One concrete FFmpeg decoder configuration that renders into the target
/// (GUI) wgpu device. Hardware backends can decode on another GPU and upload
/// through a CPU readback when direct import is unavailable.
#[derive(Clone)]
struct DecodeBackend {
    platform: i32,
    hardware: HardwareAcceleration,
    hardware_backend: HardwareBackend,
    vaapi_device: Option<std::ffi::CString>,
    d3d12_device: usize,
    decode_config: Option<Arc<vulkan::DecodeConfig>>,
    device_key: String,
    label: String,
    class: DecodeClass,
}

struct AutoDecodeState {
    policy: AutoDecodeOptions,
    candidates: Vec<DecodeBackend>,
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
        Self {
            policy,
            candidates,
            current,
            switches: 0,
            exhausted: false,
            window_start: None,
            window_delivered: 0,
            window_skipped: 0,
            warmup_until: Instant::now() + policy.warmup,
        }
    }

    fn next_index_after(&self, index: usize) -> Option<usize> {
        let current = self.candidates.get(index)?;
        if !current.class.is_hardware() {
            return None;
        }
        for (next, candidate) in self.candidates.iter().enumerate().skip(index + 1) {
            // Switching between readback and zero-copy on the same GPU cannot
            // improve decode throughput; move to another device or software.
            if candidate.class.is_hardware() && candidate.device_key == current.device_key {
                continue;
            }
            return Some(next);
        }
        None
    }
}

pub struct Player {
    // The FFmpeg contexts must drop before the Vulkan device and extension names.
    decoder: Decoder,
    renderer: video::Renderer,
    backend: DecodeBackend,
    auto: Option<AutoDecodeState>,
    options: PlayerOptions,
    audio: Option<AudioOutput>,
    video: VideoStreamInfo,
    input_meter: InputMeter,
    last_decoded_frame: Option<VideoFrameInfo>,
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
        let backend = configured_backend(&gpu.device, options, gpu.decode_config, gpu.platform);
        let audio = match Player::start_decoder(&mut decoder, &gpu.device, options, &backend, true)
        {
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
            backend,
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

    /// Capabilities advertised by the FFmpeg shim for this input.
    pub fn capabilities(&self) -> DecodeCapabilities {
        self.inner.capabilities()
    }

    fn prepare_backend_on_device(
        self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        backend: DecodeBackend,
        options: PlayerOptions,
        auto: Option<AutoDecodeState>,
    ) -> Result<PreparedPlayer, PrepareError> {
        let (mut decoder, video, capabilities) = self.inner.into_parts();
        let mut effective = options;
        effective.hardware = backend.hardware;
        effective.hardware_backend = backend.hardware_backend;
        let audio = match Player::start_decoder(&mut decoder, device, effective, &backend, true) {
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
        let class = backend.class;
        let mut player =
            Player::from_started(decoder, video, device, queue, effective, backend, audio);
        player.auto = auto;
        match player.prepare_first_frame() {
            Ok(()) => {
                let path = player
                    .decoded
                    .front()
                    .map(|frame| frame.path)
                    .expect("prepared frame is queued");
                if !class.accepts(path) {
                    player.decoder.reset();
                    let Player { decoder, video, .. } = player;
                    return Err(PrepareError {
                        error: Error::Graphics(format!(
                            "decoder produced {path:?}, expected {class:?}"
                        )),
                        input: MediaInput {
                            inner: CoreMediaInput::from_parts(decoder, video, capabilities),
                        },
                    });
                }
                Ok(PreparedPlayer { player })
            }
            Err(error) => {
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

    /// Automatically select a decoder for `input` while keeping all output
    /// textures on `target_device`/`target_queue` (the GUI renderer device).
    ///
    /// Preferences are: zero-copy hardware decoding on the target device,
    /// hardware decoding with readback on the target device, hardware decoding
    /// on other adapters with readback/upload, then software decoding. While
    /// playing, poor frame delivery switches to the next fallback backend.
    pub fn open_input_auto(
        input: MediaInput,
        target_device: &wgpu::Device,
        target_queue: &wgpu::Queue,
        target_adapter: Option<&wgpu::Adapter>,
        adapters: &[wgpu::Adapter],
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let policy = options.auto_decode.unwrap_or_default();
        let mut options = options;
        options.auto_decode = Some(policy);
        let candidates = auto_decode_candidates(&input, target_device, target_adapter, adapters);
        if candidates.is_empty() {
            return Err(Error::Hardware(
                "no decoder is available for automatic selection",
            ));
        }
        let mut input = input;
        let mut last_error = Error::Hardware("no automatic decoder succeeded");
        for (index, backend) in candidates.iter().cloned().enumerate() {
            #[cfg(feature = "tracing")]
            tracing::info!(
                candidate = %backend.label,
                class = ?backend.class,
                "Trying automatic decoder"
            );
            let auto = Some(AutoDecodeState::new(policy, candidates.clone(), index));
            match input.prepare_backend_on_device(
                target_device,
                target_queue,
                backend.clone(),
                options,
                auto,
            ) {
                Ok(prepared) => {
                    #[cfg(feature = "tracing")]
                    {
                        let path = prepared.first_frame().path;
                        tracing::info!(
                            candidate = %backend.label,
                            path = ?path,
                            "Selected automatic decoder"
                        );
                    }
                    return Ok(prepared.into_player());
                }
                Err(failed) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        candidate = %backend.label,
                        error = %failed.error,
                        "Automatic decoder attempt failed"
                    );
                    last_error = failed.error;
                    input = failed.input;
                }
            }
        }
        Err(last_error)
    }

    /// Like [`open_input_auto`](Self::open_input_auto), enumerating available
    /// adapters internally when the caller only has the GUI device.
    pub fn open_input_auto_on_device(
        input: MediaInput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        let adapters = enumerate_adapters_sync(options);
        Self::open_input_auto(input, device, queue, None, &adapters, options)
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
        let backend = configured_backend(device, options, decode_config, platform);
        let audio = Self::start_decoder(&mut decoder, device, options, &backend, true)?;
        Ok(Self::from_started(
            decoder, video, device, queue, options, backend, audio,
        ))
    }

    fn start_decoder(
        decoder: &mut Decoder,
        device: &wgpu::Device,
        options: PlayerOptions,
        backend: &DecodeBackend,
        open_audio: bool,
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
        if strict && backend.decode_config.is_none() && backend.platform == 0 {
            return Err(Error::Hardware("no hardware decoder was configured"));
        }
        let vk = backend.decode_config.as_ref().map(|config| config.native());
        let _ = device;
        decoder.start(
            options.audio,
            strict,
            vk.as_ref(),
            backend.platform,
            backend.vaapi_device.as_deref(),
            backend.d3d12_device,
        )?;
        let audio = if open_audio && decoder.has_audio() {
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
        backend: DecodeBackend,
        audio: Option<AudioOutput>,
    ) -> Self {
        let input_meter = InputMeter::new(Instant::now(), decoder.input_counters());
        Self {
            decoder,
            renderer: video::Renderer::new(device, queue, options.buffered_frames.get()),
            backend,
            auto: None,
            options,
            audio,
            video,
            input_meter,
            last_decoded_frame: None,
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
            skipped_video_frames: self.skipped_video_frames,
            auto_decode_switches: self.auto.as_ref().map_or(0, |auto| auto.switches),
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
        if result.is_ok()
            && let Err(error) = self.monitor_auto_decode()
        {
            self.failed = true;
            self.pause();
            return Err(error);
        }
        result
    }

    fn monitor_auto_decode(&mut self) -> Result<(), Error> {
        let Some(auto) = self.auto.as_ref() else {
            return Ok(());
        };
        if auto.exhausted {
            return Ok(());
        }
        let policy = auto.policy;
        let active = self.is_playing() && !self.seeking && !self.eof && !self.is_finished();
        if !active {
            if let Some(auto) = self.auto.as_mut() {
                auto.window_start = None;
            }
            return Ok(());
        }
        let now = Instant::now();
        if now < auto.warmup_until {
            if let Some(auto) = self.auto.as_mut() {
                auto.window_start = None;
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
        let stream_fps = self
            .last_decoded_frame
            .map(|frame| {
                let micros = frame.duration.as_micros() as f32;
                if micros > 0.0 {
                    1_000_000.0 / micros
                } else {
                    30.0
                }
            })
            .unwrap_or(30.0);
        let target_fps = policy.target_fps(stream_fps, self.speed);
        let observed = frames as f32 / elapsed.as_secs_f32().max(0.001);
        let skip_ratio = if frames + skips > 0 {
            skips as f32 / (frames + skips) as f32
        } else {
            0.0
        };
        if observed + 0.5 < target_fps || (skips > 0 && skip_ratio > 0.1) {
            #[cfg(feature = "tracing")]
            tracing::warn!(
                observed_fps = observed,
                target_fps,
                skipped_frames = skips,
                current = %self.backend.label,
                "Automatic decoder performance below target"
            );
            self.switch_auto_decode()?;
        }
        Ok(())
    }

    fn switch_auto_decode(&mut self) -> Result<(), Error> {
        let Some(auto) = self.auto.as_ref() else {
            return Ok(());
        };
        let mut index = auto.current;
        let mut last_error = None;
        loop {
            let Some(next) = self
                .auto
                .as_ref()
                .and_then(|auto| auto.next_index_after(index))
            else {
                if let Some(auto) = self.auto.as_mut() {
                    auto.exhausted = true;
                }
                return match last_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                };
            };
            let backend = self.auto.as_ref().expect("auto state exists").candidates[next].clone();
            let position = self.position();
            self.decoder.reset();
            let mut options = self.options;
            options.hardware = backend.hardware;
            options.hardware_backend = backend.hardware_backend;
            let device = self.renderer.device().clone();
            match Self::start_decoder(&mut self.decoder, &device, options, &backend, false) {
                Ok(_) => {
                    if self.audio.is_none() && options.audio && self.decoder.has_audio() {
                        match AudioOutput::open(options.volume) {
                            Ok(audio) => self.audio = Some(audio),
                            Err(error) => {
                                self.decoder.reset();
                                last_error = Some(error);
                                index = next;
                                continue;
                            }
                        }
                    }
                    let previous = std::mem::replace(&mut self.backend, backend);
                    #[cfg(not(feature = "tracing"))]
                    let _ = previous;
                    self.options = options;
                    self.last_decoded_frame = None;
                    self.failed = false;
                    if let Some(auto) = self.auto.as_mut() {
                        auto.current = next;
                        auto.switches = auto.switches.saturating_add(1);
                        auto.window_start = None;
                        auto.warmup_until = Instant::now() + auto.policy.warmup;
                        auto.exhausted = false;
                    }
                    self.seek(position)?;
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        from = %previous.label,
                        to = %self.backend.label,
                        "Switched automatic decoder"
                    );
                    return Ok(());
                }
                Err(error) => {
                    self.decoder.reset();
                    last_error = Some(error);
                    index = next;
                }
            }
        }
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
                    self.skipped_video_frames = self.skipped_video_frames.saturating_add(1);
                    return Ok(None);
                }
                let (texture, path) = self.renderer.render(
                    &mut self.decoder,
                    info,
                    self.backend.decode_config.as_ref(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(key: &str, class: DecodeClass) -> DecodeBackend {
        DecodeBackend {
            platform: 0,
            hardware: match class {
                DecodeClass::Software => HardwareAcceleration::Disabled,
                DecodeClass::HardwareZeroCopy => HardwareAcceleration::Required,
                DecodeClass::HardwareReadback => HardwareAcceleration::RequireHardware,
            },
            hardware_backend: HardwareBackend::Auto,
            vaapi_device: None,
            d3d12_device: 0,
            decode_config: None,
            device_key: key.into(),
            label: key.into(),
            class,
        }
    }

    #[test]
    fn auto_fallback_skips_same_device_and_reaches_software() {
        let candidates = vec![
            backend("gpu-a", DecodeClass::HardwareZeroCopy),
            backend("gpu-a", DecodeClass::HardwareReadback),
            backend("gpu-b", DecodeClass::HardwareReadback),
            backend("software", DecodeClass::Software),
        ];
        let state = AutoDecodeState::new(AutoDecodeOptions::default(), candidates, 0);
        assert_eq!(state.next_index_after(0), Some(2));
        assert_eq!(state.next_index_after(2), Some(3));
        assert_eq!(state.next_index_after(3), None);

        let readback = AutoDecodeState::new(
            AutoDecodeOptions::default(),
            vec![
                backend("gpu-a", DecodeClass::HardwareZeroCopy),
                backend("gpu-a", DecodeClass::HardwareReadback),
                backend("gpu-b", DecodeClass::HardwareReadback),
                backend("software", DecodeClass::Software),
            ],
            1,
        );
        assert_eq!(readback.next_index_after(1), Some(2));
    }

    #[test]
    fn decode_classes_accept_only_expected_paths() {
        assert!(DecodeClass::HardwareZeroCopy.accepts(DecodePath::VaapiZeroCopy));
        assert!(!DecodeClass::HardwareZeroCopy.accepts(DecodePath::VaapiReadback));
        assert!(DecodeClass::HardwareReadback.accepts(DecodePath::VaapiReadback));
        assert!(DecodeClass::HardwareReadback.accepts(DecodePath::D3d12ZeroCopy));
        assert!(!DecodeClass::HardwareReadback.accepts(DecodePath::SoftwareUpload));
        assert!(DecodeClass::Software.accepts(DecodePath::SoftwareUpload));
        assert!(!DecodeClass::Software.accepts(DecodePath::VaapiReadback));
    }
}
