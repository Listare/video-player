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
    pub device_name: Option<String>,
    pub label: String,
}

impl DecodeBackend {
    pub fn explicit(method: DecodeMethod) -> Self {
        Self {
            method,
            node: None,
            decode_config: None,
            device_key: format!("{:?}", method.backend()),
            device_name: (method == DecodeMethod::Software).then(|| "CPU".to_owned()),
            label: format!("{method:?}"),
        }
    }

    pub fn new(
        method: DecodeMethod,
        _device: &wgpu::Device,
        config: Option<Arc<vulkan::DecodeConfig>>,
    ) -> Self {
        Self::new_with_device_name(method, _device, config, None)
    }

    fn new_with_device_name(
        method: DecodeMethod,
        _device: &wgpu::Device,
        config: Option<Arc<vulkan::DecodeConfig>>,
        renderer_name: Option<&str>,
    ) -> Self {
        let mut candidate = Self::explicit(method);
        candidate.decode_config = config;
        if method.is_zero_copy() {
            candidate.device_name = renderer_name.map(str::to_owned);
        }
        #[cfg(target_os = "linux")]
        if method.backend() == Some(HardwareBackend::Vaapi)
            && let Some(node) = crate::vaapi::render_node(_device)
        {
            candidate.set_node(node, renderer_name);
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
            device_name,
            label,
        }
    }

    #[cfg(target_os = "linux")]
    fn set_node(&mut self, node: std::ffi::CString, adapter_name: Option<&str>) {
        let node_str = node.to_string_lossy().into_owned();
        self.device_key = node_str.clone();
        self.device_name = Some(match adapter_name {
            Some(name) if !name.is_empty() => format!("{name} ({node_str})"),
            _ => node_str,
        });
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
    caps: DecodeCapabilities,
    import: impl Fn(HardwareBackend) -> bool,
) -> Vec<DecodeMethod> {
    let mut methods = Vec::new();
    for backend in caps.backends() {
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
        if import(backend) {
            methods.push(DecodeMethod::ZeroCopy(backend));
        }
        methods.push(DecodeMethod::Readback(backend));
    }
    if caps.software {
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
        #[cfg(target_os = "linux")]
        let adapters = if self.allows(DecodeMethod::Readback(HardwareBackend::Vaapi)) {
            enumerate_adapters_sync(self)
        } else {
            Vec::new()
        };
        #[cfg(not(target_os = "linux"))]
        let adapters = Vec::new();
        self.prepare_on_target(input, device, queue, &adapters, options, None)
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
        #[cfg(any(feature = "tracing", test))]
        let renderer_name = renderer_device_name(device, observer.as_ref().map(|(a, _)| *a));
        #[cfg(not(any(feature = "tracing", test)))]
        let renderer_name: Option<String> = None;
        let mut candidates = candidates(
            input.capabilities(),
            device,
            adapters,
            self,
            renderer_name.as_deref(),
        );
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
        #[cfg(feature = "tracing")]
        tracing::info!(
            candidates = %format_grouped_candidates(&candidates),
            runtime_monitoring = self.runtime.is_some(),
            "Prepared decoder candidates"
        );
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

#[cfg(any(feature = "tracing", test))]
fn renderer_device_name(device: &wgpu::Device, adapter: Option<&wgpu::Adapter>) -> Option<String> {
    if let Some(adapter) = adapter {
        let name = adapter.get_info().name;
        if !name.is_empty() {
            return Some(name);
        }
    }
    #[cfg(windows)]
    if let Some(name) = crate::d3d12::adapter_name(device) {
        return Some(name);
    }
    crate::vulkan::adapter_name(device)
}

#[cfg(any(feature = "tracing", test))]
pub(crate) fn format_grouped_candidates(candidates: &[DecodeBackend]) -> String {
    let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
    for candidate in candidates {
        let device = candidate.device_name.as_deref().unwrap_or("unknown");
        let method = format!("{:?}", candidate.method);
        if let Some((_, methods)) = groups.iter_mut().find(|(name, _)| *name == device) {
            methods.push(method);
        } else {
            groups.push((device, vec![method]));
        }
    }
    groups
        .into_iter()
        .map(|(device, methods)| format!("{device}: [{}]", methods.join(", ")))
        .collect::<Vec<_>>()
        .join("; ")
}

fn luid_key(luid: (u32, i32)) -> String {
    format!("luid:{:08x}:{:08x}", luid.1 as u32, luid.0)
}

fn candidates(
    caps: DecodeCapabilities,
    device: &wgpu::Device,
    _adapters: &[wgpu::Adapter],
    selection: SelectionOptions,
    renderer_name: Option<&str>,
) -> Vec<DecodeBackend> {
    let mut result = Vec::new();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut vk_devices = crate::vulkan::enumerate_physical_devices();

    #[cfg(windows)]
    let (dxgi_adapters, renderer_luid) = {
        let renderer_luid = crate::d3d12::device_luid(device);
        let mut adapters = crate::d3d12::enumerate_adapters(renderer_luid);
        if let Some(luid) = renderer_luid {
            adapters.sort_by_key(|a| usize::from(a.luid != luid));
            vk_devices.sort_by_key(|d| usize::from(d.luid != Some(luid)));
        }
        (adapters, renderer_luid)
    };

    // Shared Vulkan Video images require a VulkanDevice, which a plain
    // renderer device cannot supply.
    for method in methods(caps, |backend| {
        #[cfg(target_os = "linux")]
        {
            matches!(backend, HardwareBackend::Vaapi | HardwareBackend::Drm)
                && crate::vaapi::is_supported(device)
        }
        #[cfg(not(target_os = "linux"))]
        {
            cfg!(windows) && matches!(backend, HardwareBackend::D3d12 | HardwareBackend::D3d11va)
        }
    })
    .into_iter()
    .filter(|&method| selection.allows(method))
    {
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
                    let name = renderer_luid
                        .and_then(|luid| {
                            dxgi_adapters
                                .iter()
                                .find(|a| a.luid == luid)
                                .map(|a| a.name.clone())
                        })
                        .or_else(|| renderer_name.map(str::to_owned));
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

        result.push(DecodeBackend::new_with_device_name(
            method,
            device,
            None,
            renderer_name,
        ));
        #[cfg(target_os = "linux")]
        if method == DecodeMethod::Readback(HardwareBackend::Vaapi) {
            for adapter in _adapters {
                let Some(node) = crate::vaapi::adapter_render_node(adapter) else {
                    continue;
                };
                if result
                    .iter()
                    .any(|c| c.method == method && c.node.as_ref() == Some(&node))
                {
                    continue;
                }
                let adapter_name = adapter.get_info().name;
                let mut other = DecodeBackend::new_with_device_name(method, device, None, None);
                other.set_node(node, Some(&adapter_name));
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

#[cfg(any(target_os = "linux", test))]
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
    fn groups_candidates_by_device_with_unknown_fallback() {
        let mut d3d12_zero =
            DecodeBackend::explicit(DecodeMethod::ZeroCopy(HardwareBackend::D3d12));
        d3d12_zero.device_name = Some("NVIDIA GeForce RTX 5060".to_owned());
        let candidates = vec![
            d3d12_zero,
            DecodeBackend::explicit(DecodeMethod::Readback(HardwareBackend::D3d12)),
            DecodeBackend::explicit(DecodeMethod::Readback(HardwareBackend::Cuda)),
            DecodeBackend::explicit(DecodeMethod::Software),
        ];
        assert_eq!(
            format_grouped_candidates(&candidates),
            "NVIDIA GeForce RTX 5060: [ZeroCopy(D3d12)]; unknown: [Readback(D3d12), Readback(Cuda)]; CPU: [Software]"
        );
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
        assert!(fixed.update().unwrap().is_some());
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
