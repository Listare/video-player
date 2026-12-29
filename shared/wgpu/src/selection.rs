//! Adapter and decoder selection shared by the versioned wgpu crates.

use std::{path::PathBuf, time::Duration};

use video_player_core::{
    DecodeMethod, Error, HardwareBackend, HookError, InputOptions, PlayerOptions,
};

use crate::{MediaInput, Player};

/// Runtime policy for automatic decode-device selection.
///
/// In auto mode the output RGBA textures always live on the GUI renderer's
/// device. Hardware decoding on that same device is preferred so frames can be
/// imported without a readback; other GPUs and software are fallbacks. While
/// playing, delivered frame rate and skipped frames are sampled and the next
/// fallback is selected when performance stays below the target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoDecodeOptions {
    /// Absolute floor for the required delivered frame rate.
    pub min_fps: f32,
    /// Fraction of the stream frame rate (multiplied by playback speed) that
    /// must be delivered while playing.
    pub min_fps_ratio: f32,
    /// Duration of each performance observation window.
    pub sample_window: Duration,
    /// Time after opening or switching before performance is judged.
    pub warmup: Duration,
}

impl Default for AutoDecodeOptions {
    fn default() -> Self {
        Self {
            min_fps: 20.0,
            min_fps_ratio: 0.8,
            sample_window: Duration::from_secs(2),
            warmup: Duration::from_secs(2),
        }
    }
}

impl AutoDecodeOptions {
    /// Required delivered frame rate for a stream at `stream_fps` and `speed`.
    pub fn target_fps(self, stream_fps: f32, speed: f32) -> f32 {
        let stream_fps = if stream_fps.is_finite() && stream_fps > 0.0 {
            stream_fps
        } else {
            30.0
        };
        let ratio = if self.min_fps_ratio.is_finite() {
            self.min_fps_ratio.clamp(0.0, 1.0)
        } else {
            0.8
        };
        let speed = if speed.is_finite() && speed > 0.0 {
            speed
        } else {
            1.0
        };
        self.min_fps.max(0.0).max(stream_fps * speed * ratio)
    }
}

/// Filters used exclusively by automatic selection. Enabled paths are tried
/// in order of zero-copy, readback, then software, subject to selection hooks.
/// For a single attempt use [MediaInput::prepare] or [Player::open_on_device].
#[derive(Debug, Copy, Clone)]
pub struct SelectionOptions {
    /// Limit hardware attempts to one backend. None allows all available backends.
    pub backend: Option<HardwareBackend>,
    /// Allow direct import of hardware frames into the renderer.
    pub zero_copy: bool,
    /// Allow hardware frames to pass through system memory before upload.
    pub readback: bool,
    /// Allow CPU decoding when hardware candidates are unavailable or excluded.
    pub software: bool,
    /// Monitor playback and switch to another eligible device if delivery slows.
    /// None limits fallback to startup.
    pub runtime: Option<AutoDecodeOptions>,
}

impl Default for SelectionOptions {
    fn default() -> Self {
        Self {
            backend: None,
            zero_copy: true,
            readback: true,
            software: true,
            runtime: None,
        }
    }
}

impl SelectionOptions {
    /// Whether the automatic selector may try this concrete method.
    pub fn allows(self, method: DecodeMethod) -> bool {
        let Some(backend) = method.backend() else {
            return self.software;
        };
        self.backend.is_none_or(|b| b == backend)
            && if method.is_zero_copy() {
                self.zero_copy
            } else {
                self.readback
            }
    }
}

/// A media source and the FFmpeg/decoder options used to open it.
#[derive(Clone, Debug)]
pub struct PlayerRequest {
    /// Local file path or FFmpeg URL.
    pub source: PathBuf,
    /// Options passed to FFmpeg when opening the input.
    pub media: InputOptions,
    /// Audio and buffering settings for the new player.
    pub options: PlayerOptions,
    /// Candidate filters and optional runtime monitoring policy.
    pub selection: SelectionOptions,
}

impl PlayerRequest {
    /// Use the given source with default input, playback and selection settings.
    pub fn new(source: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            media: InputOptions::default(),
            options: PlayerOptions::default(),
            selection: SelectionOptions::default(),
        }
    }

    /// Set FFmpeg input options, such as HTTP headers and timeouts.
    pub fn media(mut self, media: InputOptions) -> Self {
        self.media = media;
        self
    }

    /// Replace the candidate filters and runtime fallback policy.
    pub fn selection(mut self, selection: SelectionOptions) -> Self {
        self.selection = selection;
        self
    }

    /// Set audio and buffering preferences independently of decoder selection.
    pub fn options(mut self, options: PlayerOptions) -> Self {
        self.options = options;
        self
    }
}

/// Why a source is being resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceResolveReason {
    /// Resolve the first source for a new player.
    Initial,
    /// Retry after an error or an explicit retry action.
    Retry,
    /// Obtain a replacement source for an existing session.
    Reconnect,
}

/// Result of polling a [`SourceProvider`].
pub enum SourceState {
    /// Resolution is still in progress. The UI will poll again.
    Pending,
    /// Open the supplied request.
    Ready(PlayerRequest),
    /// Report the failure to the player UI.
    Failed(HookError),
}

/// Async-agnostic source resolver. It is polled on the UI/render thread; the
/// implementation may perform network work on its own worker or runtime and
/// return `Pending` until a fresh [`PlayerRequest`] is ready.
pub trait SourceProvider {
    /// Start or poll resolution without blocking the UI thread.
    fn resolve(&mut self, reason: SourceResolveReason) -> SourceState;

    /// Called when a newer source replaces a pending resolution so the
    /// provider can drop stale work/results.
    fn cancel(&mut self) {}
}

impl<T: SourceProvider + ?Sized> SourceProvider for Box<T> {
    fn resolve(&mut self, reason: SourceResolveReason) -> SourceState {
        (**self).resolve(reason)
    }

    fn cancel(&mut self) {
        (**self).cancel();
    }
}

/// Information about one decoder/adapter candidate during selection.
pub struct DecoderCandidate<'a> {
    /// Adapter on which the video will be presented.
    pub adapter: &'a wgpu::Adapter,
    /// Decode backend and transfer mode under consideration.
    pub method: DecodeMethod,
    /// Snapshot of the presentation adapter identity and capabilities.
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

    /// Observe a failed attempt before selection continues.
    fn on_attempt_failed(&mut self, _candidate: &DecoderCandidate<'_>, _error: &Error) {}

    /// Observe the first candidate that produced a usable video frame.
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
    decode_path: DecodeMethod,
}

impl OpenedPlayer {
    /// Borrow the initialized player.
    pub fn player(&self) -> &Player {
        &self.player
    }

    /// Mutate the player while retaining its selection metadata.
    pub fn player_mut(&mut self) -> &mut Player {
        &mut self.player
    }

    /// Take the player and discard the selection metadata.
    pub fn into_player(self) -> Player {
        self.player
    }

    /// Adapter that owns the presentation device.
    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    /// Decoder method selected at startup.
    pub fn method(&self) -> DecodeMethod {
        self.method
    }

    /// Path observed on the first rendered frame, before any runtime switches.
    pub fn decode_path(&self) -> DecodeMethod {
        self.decode_path
    }
}

impl SelectionOptions {
    /// The wgpu backends compatible with this playback configuration.
    pub fn backends(self) -> wgpu::Backends {
        match (cfg!(windows), self.backend.filter(|_| self.zero_copy)) {
            (true, Some(HardwareBackend::D3d12)) => wgpu::Backends::DX12,
            (true, None) => wgpu::Backends::VULKAN | wgpu::Backends::DX12,
            _ => wgpu::Backends::VULKAN,
        }
    }

    /// Request the wgpu device on which the GUI renderer will draw, adding the
    /// optional planar-video import capabilities needed for zero-copy decoding on
    /// the same GPU when available. Falls back to the plain descriptor otherwise.
    pub async fn request_render_device(
        self,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
    ) -> Result<(wgpu::Device, wgpu::Queue), Error> {
        #[cfg(target_os = "linux")]
        if self.zero_copy
            && let Ok(device) = crate::vulkan::request_vaapi(adapter, descriptor)
        {
            return Ok(device);
        }
        #[cfg(windows)]
        if self.zero_copy && adapter.get_info().backend == wgpu::Backend::Dx12 {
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

    /// Enumerate and order adapters that can present to `surface` for this
    /// playback policy.
    pub async fn surface_adapters(
        self,
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'_>,
    ) -> Result<Vec<wgpu::Adapter>, Error> {
        let backends = self.backends();
        if self.backend.is_none() && (self.zero_copy || self.readback) {
            let mut adapters = {
                #[cfg(wgpu_27)]
                {
                    instance.enumerate_adapters(backends)
                }
                #[cfg(wgpu_30)]
                {
                    instance.enumerate_adapters(backends).await
                }
            };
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
                        && self.backend == Some(HardwareBackend::Vaapi)
                        && (self.zero_copy || self.readback)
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
    use ash::{self, vk};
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

impl SelectionOptions {
    /// Try each matching adapter and decoder method, preferring zero-copy paths,
    /// until a first frame can be prepared.
    pub async fn select_player(
        self,
        input: MediaInput,
        adapters: &[wgpu::Adapter],
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
    ) -> Result<OpenedPlayer, Error> {
        let mut hooks = DefaultSelectionHooks;
        self.select_player_with_hooks(input, adapters, descriptor, options, &mut hooks)
            .await
    }

    /// Like [`select_player`](Self::select_player), with application hooks for
    /// filtering, ranking and observing decoder candidates.
    pub async fn select_player_with_hooks(
        self,
        mut input: MediaInput,
        adapters: &[wgpu::Adapter],
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
        hooks: &mut dyn SelectionHooks,
    ) -> Result<OpenedPlayer, Error> {
        if self.runtime.is_some() {
            let adapter = preferred_display_adapter(adapters)
                .ok_or(Error::Hardware("no display adapter available"))?;
            let (device, queue) = self.request_render_device(adapter, descriptor).await?;
            let prepared = self.prepare_on_target(
                input,
                &device,
                &queue,
                adapters,
                options,
                Some((adapter, hooks)),
            )?;
            let method = prepared.first_frame().path;
            let opened = OpenedPlayer {
                player: prepared.into_player(),
                adapter: adapter.clone(),
                method,
                decode_path: method,
            };
            hooks.on_selected(
                &DecoderCandidate {
                    adapter,
                    info: adapter.get_info(),
                    method,
                },
                &opened,
            );
            return Ok(opened);
        }
        let mut candidates: Vec<_> = adapters
            .iter()
            .flat_map(|adapter| {
                input
                    .decode_methods(adapter)
                    .into_iter()
                    .filter(|&method| self.allows(method))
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
        candidates.sort_by_key(|candidate| (hooks.rank(candidate), default_rank(candidate.method)));

        #[cfg(feature = "tracing")]
        {
            let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
            for candidate in &candidates {
                let device = if candidate.method == DecodeMethod::Software {
                    "CPU"
                } else if candidate.method.is_zero_copy() && !candidate.info.name.is_empty() {
                    candidate.info.name.as_str()
                } else {
                    "unknown"
                };
                let method = format!("{:?}", candidate.method);
                if let Some((_, methods)) = groups.iter_mut().find(|(name, _)| *name == device) {
                    methods.push(method);
                } else {
                    groups.push((device, vec![method]));
                }
            }
            let grouped = groups
                .into_iter()
                .map(|(device, methods)| format!("{device}: [{}]", methods.join(", ")))
                .collect::<Vec<_>>()
                .join("; ");
            tracing::info!(
                candidates = %grouped,
                runtime_monitoring = false,
                "Prepared decoder candidates"
            );
        }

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
}

pub(crate) fn default_rank(method: DecodeMethod) -> u8 {
    match method {
        DecodeMethod::ZeroCopy(HardwareBackend::Vulkan) => 0,
        DecodeMethod::ZeroCopy(HardwareBackend::Vaapi | HardwareBackend::D3d12) => 1,
        DecodeMethod::ZeroCopy(_) => 2,
        DecodeMethod::Readback(HardwareBackend::Vaapi | HardwareBackend::D3d12) => 3,
        DecodeMethod::Readback(_) => 4,
        DecodeMethod::Software => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_decode_target_scales_with_stream_and_speed() {
        let policy = AutoDecodeOptions {
            min_fps: 15.0,
            min_fps_ratio: 0.8,
            ..Default::default()
        };
        assert_eq!(policy.target_fps(24.0, 1.0), 19.2);
        assert_eq!(policy.target_fps(60.0, 1.0), 48.0);
        assert_eq!(policy.target_fps(30.0, 2.0), 48.0);
        assert_eq!(policy.target_fps(0.0, 1.0), 24.0);
        assert_eq!(
            AutoDecodeOptions {
                min_fps: 50.0,
                ..policy
            }
            .target_fps(24.0, 1.0),
            50.0
        );
    }

    #[test]
    fn selection_filters_are_independent() {
        for mask in 0..8 {
            let selection = SelectionOptions {
                zero_copy: mask & 1 != 0,
                readback: mask & 2 != 0,
                software: mask & 4 != 0,
                backend: Some(HardwareBackend::Vaapi),
                runtime: None,
            };
            assert_eq!(selection.allows(DecodeMethod::Software), selection.software);
            for backend in HardwareBackend::ALL {
                let direct = DecodeMethod::ZeroCopy(backend);
                let read = DecodeMethod::Readback(backend);
                let allowed = backend == HardwareBackend::Vaapi;
                assert_eq!(selection.allows(direct), allowed && selection.zero_copy);
                assert_eq!(selection.allows(read), allowed && selection.readback);
                assert!(SelectionOptions::default().allows(direct));
                assert!(SelectionOptions::default().allows(read));
                assert!(default_rank(direct) < default_rank(read));
                assert!(default_rank(read) < default_rank(DecodeMethod::Software));
            }
        }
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
