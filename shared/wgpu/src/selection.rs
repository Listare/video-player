//! Adapter and decoder selection shared by the versioned wgpu crates.

use std::path::PathBuf;

use video_player_core::{
    DecodeMethod, DecodePath, Error, HardwareAcceleration, HardwareBackend, HookError,
    InputOptions, PlayerOptions,
};

use crate::{MediaInput, Player, wgpu};

/// A media source and the FFmpeg/decoder options used to open it.
#[derive(Clone, Debug)]
pub struct PlayerRequest {
    pub source: PathBuf,
    pub media: InputOptions,
    pub options: PlayerOptions,
}

impl PlayerRequest {
    pub fn new(source: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            media: InputOptions::default(),
            options: PlayerOptions::default(),
        }
    }

    pub fn media(mut self, media: InputOptions) -> Self {
        self.media = media;
        self
    }

    pub fn options(mut self, options: PlayerOptions) -> Self {
        self.options = options;
        self
    }
}

/// Why a source is being resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceReason {
    Initial,
    Retry,
    Reconnect,
}

/// Result of polling a [`SourceProvider`].
pub enum SourceState {
    Pending,
    Ready(PlayerRequest),
    Failed(HookError),
}

/// Async-agnostic source resolver. It is polled on the UI/render thread; the
/// implementation may perform network work on its own worker or runtime and
/// return `Pending` until a fresh [`PlayerRequest`] is ready.
pub trait SourceProvider {
    fn resolve(&mut self, reason: SourceReason) -> SourceState;

    /// Called when a newer source replaces a pending resolution so the
    /// provider can drop stale work/results.
    fn cancel(&mut self) {}
}

impl<T: SourceProvider + ?Sized> SourceProvider for Box<T> {
    fn resolve(&mut self, reason: SourceReason) -> SourceState {
        (**self).resolve(reason)
    }

    fn cancel(&mut self) {
        (**self).cancel();
    }
}

/// Information about one decoder/adapter candidate during selection.
pub struct DecoderCandidate<'a> {
    pub adapter: &'a wgpu::Adapter,
    pub method: DecodeMethod,
    pub info: wgpu::AdapterInfo,
}

/// Optional hooks around adapter/decoder selection.
pub trait SelectionHooks {
    /// Return false to skip this candidate.
    fn filter(&mut self, _candidate: &DecoderCandidate<'_>) -> bool {
        true
    }

    /// Lower values are tried first. The default key is `(rank, default_rank)`,
    /// so returning 0 keeps the built-in zero-copy-first ordering.
    fn rank(&mut self, _candidate: &DecoderCandidate<'_>) -> i64 {
        0
    }

    fn on_attempt_failed(&mut self, _candidate: &DecoderCandidate<'_>, _error: &Error) {}

    fn on_selected(&mut self, _candidate: &DecoderCandidate<'_>, _opened: &OpenedPlayer) {}
}

/// Default no-op selection hooks.
#[derive(Default)]
pub struct DefaultSelectionHooks;

impl SelectionHooks for DefaultSelectionHooks {}

/// A player together with the adapter and decoder path that were selected.
pub struct OpenedPlayer {
    player: Player,
    adapter: wgpu::Adapter,
    method: DecodeMethod,
    decode_path: DecodePath,
}

impl OpenedPlayer {
    pub fn player(&self) -> &Player {
        &self.player
    }

    pub fn player_mut(&mut self) -> &mut Player {
        &mut self.player
    }

    pub fn into_player(self) -> Player {
        self.player
    }

    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    pub fn method(&self) -> DecodeMethod {
        self.method
    }

    pub fn decode_path(&self) -> DecodePath {
        self.decode_path
    }
}

/// The wgpu backends compatible with a playback configuration.
pub fn backends(options: PlayerOptions) -> wgpu::Backends {
    match (cfg!(windows), options.hardware_backend) {
        (true, HardwareBackend::D3d12) => wgpu::Backends::DX12,
        (true, HardwareBackend::Auto) => wgpu::Backends::VULKAN | wgpu::Backends::DX12,
        _ => wgpu::Backends::VULKAN,
    }
}

/// Request the wgpu device on which the GUI renderer will draw, adding the
/// optional planar-video import capabilities needed for zero-copy decoding on
/// the same GPU when available. Falls back to the plain descriptor otherwise.
pub async fn request_render_device(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
    options: PlayerOptions,
) -> Result<(wgpu::Device, wgpu::Queue), Error> {
    #[cfg(target_os = "linux")]
    if options.hardware != HardwareAcceleration::Disabled
        && let Ok(device) = crate::vulkan::request_vaapi(adapter, descriptor)
    {
        return Ok(device);
    }
    #[cfg(windows)]
    if options.hardware != HardwareAcceleration::Disabled
        && adapter.get_info().backend == wgpu::Backend::Dx12
    {
        let mut descriptor = descriptor.clone();
        descriptor.required_features |= crate::video::planar_features(adapter);
        if let Ok(device) = adapter.request_device(&descriptor).await {
            return Ok(device);
        }
    }
    adapter
        .request_device(descriptor)
        .await
        .map_err(|error| Error::Graphics(error.to_string()))
}

/// Enumerate and order adapters that can present to `surface` for the given
/// playback policy.
pub async fn surface_adapters(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
    options: PlayerOptions,
) -> Result<Vec<wgpu::Adapter>, Error> {
    let backends = backends(options);
    if options.hardware_backend == HardwareBackend::Auto
        && options.hardware != HardwareAcceleration::Disabled
    {
        let mut adapters = crate::enumerate_adapters(instance, backends).await;
        adapters.retain(|adapter| adapter.is_surface_supported(surface));
        adapters.sort_by_key(|adapter| match adapter.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu => 1,
            wgpu::DeviceType::VirtualGpu => 2,
            wgpu::DeviceType::Other => 3,
            wgpu::DeviceType::Cpu => 4,
        });
        if adapters.is_empty() {
            return Err(Error::Graphics(
                "no GPU adapter can present to this window".into(),
            ));
        }
        Ok(adapters)
    } else {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: if cfg!(target_os = "linux")
                    && options.hardware_backend == HardwareBackend::Vaapi
                {
                    wgpu::PowerPreference::LowPower
                } else {
                    wgpu::PowerPreference::HighPerformance
                },
                compatible_surface: Some(surface),
                ..Default::default()
            })
            .await
            .map_err(|error| Error::Graphics(error.to_string()))?;
        Ok(vec![adapter])
    }
}

fn method_matches(method: DecodeMethod, options: PlayerOptions) -> bool {
    let candidate = method.apply(options);
    if candidate.hardware == HardwareAcceleration::Disabled {
        return matches!(
            options.hardware,
            HardwareAcceleration::Disabled | HardwareAcceleration::Preferred
        );
    }
    if options.hardware_backend != HardwareBackend::Auto
        && options.hardware_backend != candidate.hardware_backend
    {
        return false;
    }
    match options.hardware {
        HardwareAcceleration::Disabled => false,
        HardwareAcceleration::Required => candidate.hardware == HardwareAcceleration::Required,
        HardwareAcceleration::Preferred | HardwareAcceleration::RequireHardware => true,
    }
}

/// Pick the adapter that should own the GUI renderer.
///
/// On Linux, prefer an adapter whose DRM primary device has a connected
/// connector, so a hybrid laptop renders on the GPU driving its panel instead
/// of a headless discrete GPU. Falls back to the first adapter in the given
/// order when the display owner cannot be determined.
pub fn preferred_display_adapter(adapters: &[wgpu::Adapter]) -> Option<&wgpu::Adapter> {
    #[cfg(target_os = "linux")]
    if let Some(adapter) = adapters
        .iter()
        .find(|adapter| adapter_has_connected_display(adapter))
    {
        return Some(adapter);
    }
    adapters.first()
}

#[cfg(target_os = "linux")]
fn adapter_has_connected_display(adapter: &wgpu::Adapter) -> bool {
    use video_player_core::ash::{self, vk};
    use wgpu::hal::vulkan::Api;

    let Some(raw) = (unsafe { adapter.as_hal::<Api>() }) else {
        return false;
    };
    let shared = raw.shared_instance();
    let instance = shared.raw_instance();
    let physical = raw.raw_physical_device();
    let Ok(extensions) = (unsafe { instance.enumerate_device_extension_properties(physical) })
    else {
        return false;
    };
    if !extensions.iter().any(|extension| {
        extension.extension_name_as_c_str().ok() == Some(ash::ext::physical_device_drm::NAME)
    }) {
        return false;
    }
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    unsafe {
        instance.get_physical_device_properties2(
            physical,
            &mut vk::PhysicalDeviceProperties2::default().push_next(&mut drm),
        );
    }
    if drm.has_primary == 0 {
        return false;
    }
    let prefix = format!("card{}-", drm.primary_minor);
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(&prefix) {
            return false;
        }
        std::fs::read_to_string(entry.path().join("status"))
            .is_ok_and(|status| status.trim() == "connected")
    })
}

/// Try each matching adapter and decoder method, preferring zero-copy paths,
/// until a first frame can be prepared.
pub async fn select_player(
    input: MediaInput,
    adapters: &[wgpu::Adapter],
    descriptor: &wgpu::DeviceDescriptor<'_>,
    options: PlayerOptions,
) -> Result<OpenedPlayer, Error> {
    let mut hooks = DefaultSelectionHooks;
    select_player_with_hooks(input, adapters, descriptor, options, &mut hooks).await
}

/// Like [`select_player`], with application hooks for filtering, ranking and
/// observing decoder candidates.
pub async fn select_player_with_hooks(
    mut input: MediaInput,
    adapters: &[wgpu::Adapter],
    descriptor: &wgpu::DeviceDescriptor<'_>,
    options: PlayerOptions,
    hooks: &mut dyn SelectionHooks,
) -> Result<OpenedPlayer, Error> {
    let mut candidates: Vec<_> = adapters
        .iter()
        .flat_map(|adapter| {
            input
                .decode_methods(adapter)
                .into_iter()
                .filter(|&method| method_matches(method, options))
                .filter_map(|method| {
                    let candidate = DecoderCandidate {
                        adapter,
                        method,
                        info: adapter.get_info(),
                    };
                    hooks.filter(&candidate).then_some(candidate)
                })
                .collect::<Vec<_>>()
        })
        .collect();
    candidates.sort_by_key(|candidate| {
        (
            hooks.rank(candidate),
            default_rank(candidate.method, options),
        )
    });

    let mut last_error = Error::Hardware("no decoder matches the requested options");
    for candidate in candidates {
        #[cfg(feature = "tracing")]
        let name = candidate.info.name.clone();
        #[cfg(feature = "tracing")]
        tracing::info!(adapter = %name, ?candidate.method, "Trying decoder");
        // Initialization, playback and queue submissions run on the render thread.
        match unsafe { input.prepare(candidate.method, candidate.adapter, descriptor, options) }
            .await
        {
            Ok(prepared) => {
                let decode_path = prepared.first_frame().path;
                #[cfg(feature = "tracing")]
                tracing::info!(
                    adapter = %name,
                    ?candidate.method,
                    path = ?decode_path,
                    "Selected decoder"
                );
                let opened = OpenedPlayer {
                    player: prepared.into_player(),
                    adapter: candidate.adapter.clone(),
                    method: candidate.method,
                    decode_path,
                };
                hooks.on_selected(&candidate, &opened);
                return Ok(opened);
            }
            Err(failed) => {
                #[cfg(feature = "tracing")]
                tracing::warn!(
                    adapter = %name,
                    ?candidate.method,
                    error = %failed.error,
                    "Decoder attempt failed"
                );
                hooks.on_attempt_failed(&candidate, &failed.error);
                last_error = failed.error;
                input = failed.input;
            }
        }
    }
    Err(last_error)
}

fn default_rank(method: DecodeMethod, options: PlayerOptions) -> u8 {
    match method {
        DecodeMethod::VulkanVideo => 0,
        method => match method.apply(options).hardware {
            HardwareAcceleration::Required => 1,
            HardwareAcceleration::Disabled => 3,
            _ => 2,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_policy_filters_software_and_restricted_backends() {
        let preferred = PlayerOptions::default();
        assert!(method_matches(DecodeMethod::Software, preferred));
        assert!(method_matches(DecodeMethod::VulkanVideo, preferred));

        let software_only = PlayerOptions {
            hardware: HardwareAcceleration::Disabled,
            ..preferred
        };
        assert!(method_matches(DecodeMethod::Software, software_only));
        assert!(!method_matches(DecodeMethod::VulkanVideo, software_only));

        let required = PlayerOptions {
            hardware: HardwareAcceleration::Required,
            ..preferred
        };
        assert!(!method_matches(DecodeMethod::Software, required));
        assert!(method_matches(
            DecodeMethod::Vaapi {
                allow_readback: false
            },
            required
        ));

        let vaapi_only = PlayerOptions {
            hardware_backend: HardwareBackend::Vaapi,
            ..preferred
        };
        assert!(method_matches(
            DecodeMethod::Vaapi {
                allow_readback: true
            },
            vaapi_only
        ));
        assert!(!method_matches(DecodeMethod::VulkanVideo, vaapi_only));
    }

    #[test]
    fn default_rank_prefers_zero_copy_and_software_falls_back() {
        let preferred = PlayerOptions::default();
        assert_eq!(default_rank(DecodeMethod::VulkanVideo, preferred), 0);
        assert_eq!(
            default_rank(
                DecodeMethod::Vaapi {
                    allow_readback: false
                },
                preferred
            ),
            1
        );
        assert_eq!(
            default_rank(
                DecodeMethod::Vaapi {
                    allow_readback: true
                },
                preferred
            ),
            2
        );
        assert_eq!(default_rank(DecodeMethod::Software, preferred), 3);
    }

    #[test]
    fn request_builders_store_media_and_options() {
        let options = PlayerOptions {
            audio: false,
            ..Default::default()
        };
        let request = PlayerRequest::new("video.mp4")
            .media(InputOptions::default().with_referer("https://example.com"))
            .options(options);
        assert_eq!(request.source, PathBuf::from("video.mp4"));
        assert_eq!(
            request.media.referer.as_deref(),
            Some("https://example.com")
        );
        assert!(!request.options.audio);
    }
}
