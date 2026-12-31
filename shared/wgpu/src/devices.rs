//! Translate selection policy into concrete decode and presentation devices.
use super::*;
use crate::selection::{DecoderCandidate, SelectionHooks, SelectionOptions, default_rank};
use video_player_core::DecodeDevice;

#[derive(Clone)]
pub(super) struct DecodeBackend {
    pub method: DecodeMethod,
    pub node: Option<std::ffi::CString>,
    pub decode_config: Option<Arc<vulkan::DecodeConfig>>,
    pub device_key: String,
    pub label: String,
}

impl DecodeBackend {
    pub fn explicit(method: DecodeMethod) -> Self {
        Self {
            method,
            node: None,
            decode_config: None,
            device_key: format!("{:?}", method.backend()),
            label: format!("{method:?}"),
        }
    }

    pub fn new(
        method: DecodeMethod,
        _device: &wgpu::Device,
        config: Option<Arc<vulkan::DecodeConfig>>,
    ) -> Self {
        let mut candidate = Self::explicit(method);
        candidate.decode_config = config;
        #[cfg(target_os = "linux")]
        if method.backend() == Some(HardwareBackend::Vaapi)
            && let Some(node) = crate::vaapi::render_node(_device)
        {
            candidate.set_node(node);
        }
        candidate
    }

    fn with_device(
        method: DecodeMethod,
        node: Option<std::ffi::CString>,
        device_key: String,
        device_name: Option<String>,
    ) -> Self {
        let label = match &device_name {
            Some(name) => format!("{method:?} ({name})"),
            None => format!("{method:?}"),
        };
        Self {
            method,
            node,
            decode_config: None,
            device_key,
            label,
        }
    }

    #[cfg(target_os = "linux")]
    fn set_node(&mut self, node: std::ffi::CString) {
        let node_str = node.to_string_lossy().into_owned();
        self.device_key = node_str.clone();
        self.label = format!("{:?} {}", self.method, self.device_key);
        self.node = Some(node);
    }

    pub fn open(&self, _device: &wgpu::Device) -> Result<Option<DecodeDevice>, Error> {
        let device = match self.method {
            DecodeMethod::Software => return Ok(None),
            DecodeMethod::ZeroCopy(HardwareBackend::Vulkan) => {
                let config = self
                    .decode_config
                    .as_ref()
                    .ok_or(Error::Hardware("missing shared Vulkan device"))?;
                // Player retains the config and drops the decoder before the renderer.
                unsafe { DecodeDevice::vulkan(&config.native())? }
            }
            #[cfg(windows)]
            DecodeMethod::ZeroCopy(HardwareBackend::D3d12) => {
                let handle = crate::d3d12::native_device(_device);
                if handle == 0 {
                    return Err(Error::Hardware("missing D3D12 device"));
                }
                unsafe { DecodeDevice::d3d12(handle)? }
            }
            DecodeMethod::ZeroCopy(b) | DecodeMethod::Readback(b) => {
                DecodeDevice::open(b, self.node.as_deref())?
            }
        };
        Ok(Some(device))
    }
}

pub(super) fn methods(
    backends: impl Iterator<Item = HardwareBackend>,
    software: bool,
    selection: SelectionOptions,
    import: impl Fn(HardwareBackend) -> bool,
) -> Vec<DecodeMethod> {
    let mut methods = Vec::new();
    for backend in backends {
        #[cfg(windows)]
        if matches!(
            backend,
            HardwareBackend::Vaapi
                | HardwareBackend::Vdpau
                | HardwareBackend::Drm
                | HardwareBackend::VideoToolbox
                | HardwareBackend::MediaCodec
                | HardwareBackend::OhCodec
        ) {
            continue;
        }
        if selection.allows(DecodeMethod::ZeroCopy(backend)) && import(backend) {
            methods.push(DecodeMethod::ZeroCopy(backend));
        }
        if selection.allows(DecodeMethod::Readback(backend)) {
            methods.push(DecodeMethod::Readback(backend));
        }
    }
    if software && selection.software {
        methods.push(DecodeMethod::Software);
    }
    methods.sort_by_key(|&method| default_rank(method));
    methods
}

pub(super) fn can_import(adapter: &wgpu::Adapter, backend: HardwareBackend, codec: &str) -> bool {
    match backend {
        HardwareBackend::Vulkan => vulkan::supports_codec(adapter, codec),
        #[cfg(windows)]
        HardwareBackend::D3d12 | HardwareBackend::D3d11va => {
            adapter.get_info().backend == wgpu::Backend::Dx12
                && !video::planar_features(adapter).is_empty()
        }
        #[cfg(target_os = "linux")]
        HardwareBackend::Vaapi | HardwareBackend::Drm => vulkan::supports_vaapi(adapter),
        _ => false,
    }
}

impl SelectionOptions {
    /// Select a decoder for an existing renderer. Discover VA-API readback
    /// devices at startup independently of runtime performance monitoring.
    pub fn select_on_device(
        self,
        input: MediaInput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        options: PlayerOptions,
    ) -> Result<Player, Error> {
        self.prepare_on_target(input, device, queue, &[], options, None)
            .map(PreparedPlayer::into_player)
    }

    pub(crate) fn prepare_on_target(
        self,
        mut input: MediaInput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adapters: &[wgpu::Adapter],
        options: PlayerOptions,
        mut observer: Option<(&wgpu::Adapter, &mut dyn SelectionHooks)>,
    ) -> Result<PreparedPlayer, Error> {
        let mut candidates = candidates(input.capabilities(), device, adapters, self);
        fn describe(adapter: &wgpu::Adapter, method: DecodeMethod) -> DecoderCandidate<'_> {
            DecoderCandidate {
                adapter,
                method,
                info: adapter.get_info(),
            }
        }
        if let Some((adapter, hooks)) = &mut observer {
            candidates.retain(|b| hooks.filter(&describe(adapter, b.method)));
            candidates.sort_by_key(|b| hooks.rank(&describe(adapter, b.method)));
        }
        let mut last_error = Error::Hardware("no decoder matches the selection");
        for (index, backend) in candidates.iter().enumerate() {
            #[cfg(feature = "tracing")]
            tracing::info!(candidate = %backend.label, "Trying decoder candidate");
            let auto = self
                .runtime
                .map(|policy| AutoDecodeState::new(policy, candidates.clone(), index));
            match input.prepare_backend_on_device(device, queue, backend.clone(), options, auto) {
                Ok(prepared) => {
                    #[cfg(feature = "tracing")]
                    tracing::info!(
                        selected = %backend.label,
                        path = ?prepared.first_frame().path,
                        "Selected decoder candidate"
                    );
                    return Ok(prepared);
                }
                Err(failed) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        candidate = %backend.label,
                        error = %failed.error,
                        "Decoder candidate failed"
                    );
                    if let Some((adapter, hooks)) = &mut observer {
                        hooks.on_attempt_failed(&describe(adapter, backend.method), &failed.error);
                    }
                    last_error = failed.error;
                    input = failed.input;
                }
            }
        }
        Err(last_error)
    }
}

fn luid_key(luid: (u32, i32)) -> String {
    format!("luid:{:08x}:{:08x}", luid.1 as u32, luid.0)
}

fn candidates(
    caps: DecodeCapabilities,
    device: &wgpu::Device,
    _adapters: &[wgpu::Adapter],
    selection: SelectionOptions,
) -> Vec<DecodeBackend> {
    let mut result = Vec::new();
    // Shared Vulkan Video images require a VulkanDevice, which a plain
    // renderer device cannot supply.
    let allowed = methods(caps.backends(), caps.software, selection, |backend| {
        #[cfg(target_os = "linux")]
        {
            matches!(backend, HardwareBackend::Vaapi | HardwareBackend::Drm)
                && crate::vaapi::is_supported(device)
        }
        #[cfg(not(target_os = "linux"))]
        {
            cfg!(windows) && matches!(backend, HardwareBackend::D3d12 | HardwareBackend::D3d11va)
        }
    });

    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut vk_devices = if allowed.contains(&DecodeMethod::Readback(HardwareBackend::Vulkan)) {
        crate::vulkan::enumerate_physical_devices(device, _adapters)
    } else {
        Vec::new()
    };
    #[cfg(windows)]
    let (dxgi_adapters, renderer_luid) = {
        let renderer_luid = crate::d3d12::device_luid(device);
        let mut adapters = if allowed.iter().any(|m| {
            matches!(
                m.backend(),
                Some(
                    HardwareBackend::D3d12
                        | HardwareBackend::D3d11va
                        | HardwareBackend::Dxva2
                        | HardwareBackend::Cuda
                        | HardwareBackend::Qsv
                        | HardwareBackend::Amf
                )
            )
        }) {
            crate::d3d12::enumerate_adapters(renderer_luid)
        } else {
            Vec::new()
        };
        if let Some(luid) = renderer_luid {
            adapters.sort_by_key(|a| usize::from(a.luid != luid));
            vk_devices.sort_by_key(|d| usize::from(d.luid != Some(luid)));
        }
        (adapters, renderer_luid)
    };

    for method in allowed {
        #[cfg(windows)]
        {
            const VENDOR_NVIDIA: u32 = 0x10de;
            const VENDOR_INTEL: u32 = 0x8086;
            const VENDOR_AMD: u32 = 0x1002;

            match method {
                DecodeMethod::ZeroCopy(HardwareBackend::D3d12) => {
                    let key = renderer_luid
                        .map(luid_key)
                        .unwrap_or_else(|| format!("{:?}", method.backend()));
                    let name = renderer_luid.and_then(|luid| {
                        dxgi_adapters
                            .iter()
                            .find(|a| a.luid == luid)
                            .map(|a| a.name.clone())
                    });
                    result.push(DecodeBackend::with_device(method, None, key, name));
                    continue;
                }
                DecodeMethod::ZeroCopy(HardwareBackend::D3d11va) => {
                    let matched = renderer_luid
                        .and_then(|luid| dxgi_adapters.iter().find(|a| a.luid == luid))
                        .or_else(|| dxgi_adapters.first());
                    if let Some(adapter) = matched {
                        let node = std::ffi::CString::new(adapter.index.to_string()).ok();
                        result.push(DecodeBackend::with_device(
                            method,
                            node,
                            luid_key(adapter.luid),
                            Some(adapter.name.clone()),
                        ));
                    }
                    continue;
                }
                DecodeMethod::Readback(
                    HardwareBackend::D3d12 | HardwareBackend::D3d11va | HardwareBackend::Dxva2,
                ) if !dxgi_adapters.is_empty() => {
                    for adapter in &dxgi_adapters {
                        let node = std::ffi::CString::new(adapter.index.to_string()).ok();
                        result.push(DecodeBackend::with_device(
                            method,
                            node,
                            luid_key(adapter.luid),
                            Some(adapter.name.clone()),
                        ));
                    }
                    continue;
                }
                DecodeMethod::Readback(HardwareBackend::Cuda) if !dxgi_adapters.is_empty() => {
                    // CUDA device indices are 0-based among NVIDIA GPUs in original enumeration order.
                    for adapter in &dxgi_adapters {
                        if adapter.vendor_id != VENDOR_NVIDIA {
                            continue;
                        }
                        let cuda_index = dxgi_adapters
                            .iter()
                            .filter(|other| {
                                other.vendor_id == VENDOR_NVIDIA && other.index < adapter.index
                            })
                            .count();
                        let node = std::ffi::CString::new(cuda_index.to_string()).ok();
                        result.push(DecodeBackend::with_device(
                            method,
                            node,
                            luid_key(adapter.luid),
                            Some(adapter.name.clone()),
                        ));
                    }
                    continue;
                }
                DecodeMethod::Readback(HardwareBackend::Qsv) if !dxgi_adapters.is_empty() => {
                    for adapter in &dxgi_adapters {
                        if adapter.vendor_id != VENDOR_INTEL {
                            continue;
                        }
                        let node = std::ffi::CString::new(adapter.index.to_string()).ok();
                        result.push(DecodeBackend::with_device(
                            method,
                            node,
                            luid_key(adapter.luid),
                            Some(adapter.name.clone()),
                        ));
                    }
                    continue;
                }
                DecodeMethod::Readback(HardwareBackend::Amf) if !dxgi_adapters.is_empty() => {
                    for adapter in &dxgi_adapters {
                        if adapter.vendor_id != VENDOR_AMD {
                            continue;
                        }
                        let node = std::ffi::CString::new(adapter.index.to_string()).ok();
                        result.push(DecodeBackend::with_device(
                            method,
                            node,
                            luid_key(adapter.luid),
                            Some(adapter.name.clone()),
                        ));
                    }
                    continue;
                }
                DecodeMethod::Readback(HardwareBackend::Vulkan) if !vk_devices.is_empty() => {
                    for vk in &vk_devices {
                        let matched = vk
                            .luid
                            .and_then(|luid| dxgi_adapters.iter().find(|a| a.luid == luid));
                        let key = matched
                            .map(|a| luid_key(a.luid))
                            .or_else(|| vk.luid.map(luid_key))
                            .unwrap_or_else(|| vk.name.clone());
                        let name = matched
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| vk.name.clone());
                        let node = std::ffi::CString::new(vk.index.to_string()).ok();
                        result.push(DecodeBackend::with_device(method, node, key, Some(name)));
                    }
                    continue;
                }
                _ => {}
            }
        }

        #[cfg(not(windows))]
        if method == DecodeMethod::Readback(HardwareBackend::Vulkan) && !vk_devices.is_empty() {
            for vk in &vk_devices {
                let key = vk.luid.map(luid_key).unwrap_or_else(|| vk.name.clone());
                let node = std::ffi::CString::new(vk.index.to_string()).ok();
                result.push(DecodeBackend::with_device(
                    method,
                    node,
                    key,
                    Some(vk.name.clone()),
                ));
            }
            continue;
        }

        result.push(DecodeBackend::new(method, device, None));
        #[cfg(target_os = "linux")]
        if method == DecodeMethod::Readback(HardwareBackend::Vaapi) {
            let nodes = if _adapters.is_empty() {
                crate::vaapi::render_nodes(device)
            } else {
                _adapters
                    .iter()
                    .filter_map(crate::vaapi::adapter_render_node)
                    .collect()
            };
            for node in nodes {
                if result
                    .iter()
                    .any(|c| c.method == method && c.node.as_ref() == Some(&node))
                {
                    continue;
                }
                let mut other = DecodeBackend::explicit(method);
                other.set_node(node);
                result.push(other);
            }
        }
    }
    result
}

pub(super) async fn request(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
    method: DecodeMethod,
    codec: &str,
) -> Result<(wgpu::Device, wgpu::Queue, Option<Arc<vulkan::DecodeConfig>>), Error> {
    if method == DecodeMethod::ZeroCopy(HardwareBackend::Vulkan) {
        let gpu = VulkanDevice::request_for_stream(adapter, descriptor, Some(codec))?;
        return Ok((
            gpu.device().clone(),
            gpu.queue().clone(),
            Some(gpu.decode.clone()),
        ));
    }
    #[cfg(target_os = "linux")]
    if method.is_zero_copy() {
        let (device, queue) = vulkan::request_vaapi(adapter, descriptor)?;
        return Ok((device, queue, None));
    }
    #[cfg(windows)]
    let descriptor = &{
        let mut desc = descriptor.clone();
        if method.is_zero_copy() {
            desc.required_features |= video::planar_features(adapter);
        }
        desc
    };
    let (device, queue) = adapter
        .request_device(descriptor)
        .await
        .map_err(|e| Error::Graphics(e.to_string()))?;
    Ok((device, queue, None))
}

#[cfg(test)]
pub(super) fn enumerate_adapters_sync(options: SelectionOptions) -> Vec<wgpu::Adapter> {
    let backends = options.backends();
    // Never enable validation/debug layers on a temporary enumeration instance:
    // on Windows D3D12, calling EnableDebugLayer() after a device already exists
    // in the process removes all active D3D12 devices (DXGI_ERROR_DEVICE_RESET).
    #[cfg(wgpu_30)]
    let instance = {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        descriptor.flags = wgpu::InstanceFlags::empty();
        wgpu::Instance::new(descriptor)
    };
    #[cfg(wgpu_27)]
    let instance = {
        let descriptor = wgpu::InstanceDescriptor {
            backends,
            flags: wgpu::InstanceFlags::empty(),
            ..Default::default()
        };
        wgpu::Instance::new(&descriptor)
    };
    #[cfg(wgpu_27)]
    {
        instance.enumerate_adapters(backends)
    }
    #[cfg(wgpu_30)]
    {
        pollster::block_on(instance.enumerate_adapters(backends))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_imports_are_never_queried() {
        let backends = [HardwareBackend::Vulkan, HardwareBackend::Cuda];
        let readback = SelectionOptions {
            zero_copy: false,
            backend: Some(HardwareBackend::Cuda),
            ..Default::default()
        };
        let paths = methods(backends.into_iter(), true, readback, |_| {
            panic!("unexpected import query")
        });
        assert_eq!(
            paths,
            [
                DecodeMethod::Readback(HardwareBackend::Cuda),
                DecodeMethod::Software
            ]
        );

        let vulkan = SelectionOptions {
            backend: Some(HardwareBackend::Vulkan),
            readback: false,
            software: false,
            ..Default::default()
        };
        let paths = methods(backends.into_iter(), true, vulkan, |backend| {
            assert_eq!(backend, HardwareBackend::Vulkan);
            true
        });
        assert_eq!(paths, [DecodeMethod::ZeroCopy(HardwareBackend::Vulkan)]);
    }

    #[test]
    #[ignore = "requires generated fixtures, loopback TCP and a wgpu adapter"]
    fn background_network_playback() {
        use crate::{PlaybackCommand as Cmd, PlaybackWorker, WorkerStage};
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };
        use video_player_core::backend::PlaybackBackend;
        let selection = SelectionOptions {
            zero_copy: false,
            readback: false,
            ..Default::default()
        };
        let adapter = enumerate_adapters_sync(selection).remove(0);
        let (device, queue) =
            pollster::block_on(selection.request_render_device(&adapter, &Default::default()))
                .unwrap();
        let options = PlayerOptions {
            audio: false,
            ..Default::default()
        };
        let fixtures = std::path::PathBuf::from(std::env::var_os("VIDEO_PLAYER_FIXTURES").unwrap());
        let slow = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut request =
            crate::PlayerRequest::new(format!("http://{}/slow", slow.local_addr().unwrap()))
                .options(options)
                .selection(selection);
        let parent = video_player_core::CancellationToken::default();
        request.media.cancellation = Some(parent.clone());
        let mut session = crate::Session::open(&request, &device, &queue, true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        slow.set_nonblocking(true).unwrap();
        let (mut stalled, _) = loop {
            if let Ok(connection) = slow.accept() {
                break connection;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(session.update().unwrap().is_none());
        assert_eq!(session.stage(), Some(WorkerStage::Probing));
        drop(session);
        stalled
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut received = Vec::new();
        std::io::Read::read_to_end(&mut stalled, &mut received).unwrap();
        assert!(!parent.is_cancelled());
        request.source = fixtures.join("switch.mkv");
        let mut session = crate::Session::open(&request, &device, &queue, true).unwrap();
        session.set_speed(1.5).unwrap();
        session.set_volume(0.3).unwrap();
        session.seek(Duration::from_millis(250)).unwrap();
        session.select_track(Track::Video(4)).unwrap();
        loop {
            if let Some(frame) = session.update().unwrap() {
                assert_eq!(frame.texture.width(), 80);
                assert_eq!(session.speed(), 1.5);
                assert_eq!(session.volume(), 0.3);
                assert_eq!(session.position(), Duration::from_millis(250));
                assert!(!session.is_playing());
                assert_eq!(session.track_result().unwrap().0, Track::Video(4));
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(session);
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        request.source = format!("http://{}/vod.mkv", server.local_addr().unwrap()).into();
        let bytes = std::fs::read(fixtures.join("vod.mkv")).unwrap();
        server.set_nonblocking(true).unwrap();
        let (stop, done) = std::sync::mpsc::channel::<()>();
        // 0: initial truncated stream, 1: inject 503 on first reconnect, 2: serve full stream.
        use std::sync::atomic::{AtomicU8, Ordering};
        let phase = Arc::new(AtomicU8::new(0));
        let server_phase = Arc::clone(&phase);
        let server_thread = std::thread::spawn(move || {
            while matches!(done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                let Ok((mut socket, _)) = server.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut start = 0;
                for line in BufReader::new(&socket).lines().map_while(Result::ok) {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("Range: bytes=") {
                        start = value.split('-').next().unwrap().parse::<usize>().unwrap();
                    }
                }
                if server_phase
                    .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let _ = socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let end = if server_phase.load(Ordering::Acquire) == 0 && start < bytes.len() / 2 {
                    bytes.len() / 2
                } else {
                    bytes.len()
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len() - 1,
                    bytes.len(),
                    bytes.len() - start
                );
                let _ = socket.write_all(&bytes[start..end]);
            }
        });
        let worker = PlaybackWorker::start(request, &device, &queue).unwrap();
        for command in [Cmd::Volume(0.4), Cmd::Speed(2.), Cmd::Play] {
            worker.send(command).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut prior = Duration::ZERO;
        let mut reconnecting = false;
        loop {
            let out = worker.poll();
            assert!(out.error.is_none(), "{:?}", out.error);
            if out.stage == WorkerStage::Reconnecting {
                reconnecting = true;
                let _ = phase.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
            }
            if let Some(info) = out.playback {
                assert_ne!(
                    info.status,
                    crate::PlaybackStatus::Finished,
                    "missed disconnect at {info:?}"
                );
                if out.reconnects == 0 {
                    prior = info.position;
                } else if out.stage == WorkerStage::Ready && out.frame.is_some() {
                    assert!(reconnecting && prior > Duration::from_millis(500));
                    assert!(info.position >= prior);
                    assert_eq!((info.speed, info.volume, out.playing), (2., 0.4, true));
                    assert_eq!(out.reconnects, 2);
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "{:?} {:?}",
                out.stage,
                out.playback
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(worker);
        drop(stop);
        server_thread.join().unwrap();
    }

    #[test]
    #[ignore = "requires generated multi-track video and a wgpu adapter"]
    fn switching_tracks_preserves_playback() {
        let path = std::path::PathBuf::from(std::env::var_os("VIDEO_PLAYER_FIXTURES").unwrap())
            .join("switch.mkv");
        let selection = SelectionOptions {
            zero_copy: false,
            readback: false,
            ..Default::default()
        };
        let adapters = enumerate_adapters_sync(selection);
        let adapter = &adapters[0];
        let (device, queue) =
            pollster::block_on(selection.request_render_device(adapter, &Default::default()))
                .unwrap();
        let audio = std::env::var_os("VIDEO_PLAYER_TEST_AUDIO").is_some();
        let options = PlayerOptions {
            audio,
            volume: 0.25,
            ..Default::default()
        };
        let mut player = Player::open_software(&path, &device, &queue, options).unwrap();
        let at = Duration::from_millis(250);
        player.set_speed(1.5).unwrap();
        player.set_repeat(Repeat::All).unwrap();
        player.seek(at).unwrap();
        let first = player.update().unwrap().unwrap();
        assert_eq!(first.texture.width(), 64);
        assert!(player.select_track(Track::Video(2)).is_err());
        assert!(!player.is_seeking());
        assert_eq!(player.active_tracks().video, Some(0));
        if audio {
            let outputs = crate::audio_output_devices().unwrap();
            let name =
                std::env::var("VIDEO_PLAYER_TEST_OUTPUT").unwrap_or_else(|_| outputs[0].clone());
            assert!(outputs.contains(&name));
            player.set_audio_device(Some(&name)).unwrap();
            player.update().unwrap();
            assert_eq!(player.audio_device(), Some(name.as_str()));
            assert!(
                player
                    .set_audio_device(Some("missing-test-output"))
                    .is_err()
            );
            assert_eq!(player.audio_device(), Some(name.as_str()));
            assert_eq!(player.position(), at);
            assert!(!player.is_playing());
            player.set_audio_device(None).unwrap();
            player.update().unwrap();
            assert!(player.audio_device().is_none());
            player.select_track(Track::Audio(2)).unwrap();
            assert_eq!(player.active_tracks().audio, Some(2));
            player.update().unwrap();
        }
        player.select_track(Track::Video(4)).unwrap();
        let changed = player.update().unwrap().unwrap();
        assert_eq!(changed.texture.width(), 80);
        assert_eq!(first.texture.width(), 64);
        assert!(changed.position <= at && changed.position + changed.duration > at);
        assert_eq!(player.video_info().dimensions, Some((80, 60)));
        player.select_track(Track::Subtitle(3)).unwrap();
        player.update().unwrap();
        assert_eq!(player.subtitle_text().as_deref(), Some("hello"));
        player.select_track(Track::SubtitlesOff).unwrap();
        assert!(!player.is_seeking() && player.subtitle_text().is_none());
        assert!(!player.is_playing());
        assert_eq!(player.position(), at);
        assert_eq!(player.volume(), 0.25);
        assert_eq!(player.speed(), 1.5);
        assert_eq!(player.repeat(), Repeat::All);
        player.play();
        player.select_track(Track::Video(0)).unwrap();
        assert!(player.is_playing());
        assert_eq!(player.update().unwrap().unwrap().texture.width(), 64);

        let request = crate::PlayerRequest::new(path)
            .options(options)
            .selection(selection);
        let worker = crate::PlaybackWorker::start(request, &device, &queue).unwrap();
        if audio {
            worker
                .send(crate::PlaybackCommand::AudioDevice(Some(
                    "missing-test-output".into(),
                )))
                .unwrap();
        }
        let mut rejected = false;
        worker
            .send(crate::PlaybackCommand::SelectTrack(Track::Video(4)))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = worker.poll();
            assert!(out.error.is_none(), "{:?}", out.error);
            rejected |= out.audio_device_error.is_some();
            if out.tracks.is_some_and(|t| t.video == Some(4)) {
                assert_eq!(rejected, audio);
                assert_eq!(out.video.unwrap().dimensions, Some((80, 60)));
                assert_eq!(out.frame.unwrap().texture.width(), 80);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[ignore = "requires a wgpu adapter and VIDEO_PLAYER_TEST_FILE"]
    fn headless_first_frame() {
        let path = std::env::var("VIDEO_PLAYER_TEST_FILE").unwrap();
        let options = PlayerOptions {
            audio: false,
            ..Default::default()
        };
        let adapters = enumerate_adapters_sync(SelectionOptions::default());
        assert!(!adapters.is_empty());
        let input = MediaInput::open(&path).unwrap();
        eprintln!(
            "FFmpeg backends {:?}",
            input.capabilities().backends().collect::<Vec<_>>()
        );
        let opened = pollster::block_on(SelectionOptions::default().select_player(
            input,
            &adapters,
            &Default::default(),
            options,
        ))
        .unwrap();
        eprintln!("selected {:?}", opened.decode_path());
        assert_eq!(opened.method(), opened.decode_path());
        let player = opened.player();
        // Startup selection must still verify a frame, with no performance
        // monitor or background probes once an eligible decoder works.
        let mut fixed = SelectionOptions::default()
            .select_on_device(
                MediaInput::open(&path).unwrap(),
                player.device(),
                player.queue(),
                options,
            )
            .unwrap();
        fixed.defer_live_switches();
        fixed.play();
        let frame = fixed.update().unwrap().unwrap();
        let png = frame.screenshot_png(fixed.device(), fixed.queue()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (w, h) = frame.display_size();
        assert_eq!(&png[16..20], &(w.round() as u32).to_be_bytes());
        assert_eq!(&png[20..24], &(h.round() as u32).to_be_bytes());
        if std::env::var_os("VIDEO_PLAYER_FIXTURES").is_some() {
            use crate::{PlaybackCommand, PlaybackWorker, PlayerRequest, WorkerStage};
            let request = PlayerRequest::new(&path)
                .options(options)
                .selection(SelectionOptions {
                    zero_copy: false,
                    readback: false,
                    ..Default::default()
                });
            let worker =
                PlaybackWorker::start(request.clone(), player.device(), player.queue()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let wait_for = |predicate: fn(&crate::WorkerUpdate) -> bool| loop {
                let update = worker.poll();
                assert!(update.error.is_none(), "{:?}", update.error);
                if predicate(&update) {
                    break update;
                }
                assert!(
                    Instant::now() < deadline,
                    "worker timed out at {:?}",
                    update.stage
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            let first = wait_for(|u| u.frame.is_some());
            assert_eq!(first.stage, WorkerStage::Ready);
            assert_eq!(first.playback.unwrap().status, PlaybackStatus::Paused);
            assert!(worker.poll().frame.is_none());
            worker.send(PlaybackCommand::Play).unwrap();
            wait_for(|u| u.frame.is_some());
            worker.cancel();
            wait_for(|u| u.stage == WorkerStage::Stopped);

            let saved =
                crate::PlaylistSnapshot::capture(1, &[Duration::ZERO, Duration::from_millis(400)]);
            let mut restored = crate::Playlist::from_snapshot(
                vec![request.clone(), request.clone()],
                &saved,
                player.device(),
                player.queue(),
            )
            .unwrap();
            loop {
                let out = restored.poll().unwrap();
                assert!(out.error.is_none());
                assert_eq!(restored.snapshot(), saved);
                if out.frame.is_some() {
                    assert!(!out.playing);
                    assert_eq!(out.playback.unwrap().position, Duration::from_millis(400));
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(restored);
            let mut playlist = crate::Playlist::new(
                vec![request.clone(), request],
                player.device(),
                player.queue(),
            )
            .unwrap();
            playlist.send(PlaybackCommand::Play).unwrap();
            while playlist.current() == 0 {
                let state = playlist.poll().unwrap();
                assert!(state.error.is_none(), "{:?}", state.error);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(playlist.current(), 1);
            assert_eq!(playlist.positions()[0], Duration::ZERO);
            assert!(!playlist.play_next().unwrap());
            drop(playlist);
            fixed.step_forward().unwrap();
            let next = fixed.update().unwrap().unwrap();
            assert!(next.position > frame.position);
            assert!(!fixed.is_playing());
            assert!(
                fixed
                    .set_repeat(Repeat::Segment(next.position, frame.position))
                    .is_err()
            );
            fixed
                .set_repeat(Repeat::Segment(frame.position, next.position))
                .unwrap();
            fixed.play();
            assert_eq!(fixed.update().unwrap().unwrap().position, frame.position);
        }
        assert!(!fixed.is_auto_decode());
        assert!(fixed.live_switch().is_none());
        drop(fixed);
        // An explicit request must fail instead of silently trying software.
        assert!(
            Player::open_on_device(
                &path,
                player.device(),
                player.queue(),
                DecodeMethod::ZeroCopy(HardwareBackend::Vulkan),
                options
            )
            .is_err()
        );
        let selection = SelectionOptions {
            zero_copy: false,
            readback: false,
            runtime: Some(AutoDecodeOptions::default()),
            ..Default::default()
        };
        let selected = selection
            .select_on_device(
                MediaInput::open(&path).unwrap(),
                player.device(),
                player.queue(),
                options,
            )
            .unwrap();
        assert_eq!(selected.backend.method, DecodeMethod::Software);
        let mut software =
            Player::open_software(path, player.device(), player.queue(), options).unwrap();
        assert!(!software.is_auto_decode());
        assert_eq!(
            software.update().unwrap().unwrap().path,
            DecodeMethod::Software
        );
    }
}
