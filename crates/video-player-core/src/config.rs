use std::{num::NonZeroUsize, time::Duration};

/// A concrete FFmpeg 9 AVHWDeviceType.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum HardwareBackend {
    /// Video Decode and Presentation API for Unix.
    Vdpau = 1,
    /// NVIDIA CUDA hardware frames.
    Cuda = 2,
    /// Video Acceleration API (VA-API).
    Vaapi = 3,
    /// DirectX Video Acceleration 2.
    Dxva2 = 4,
    /// Intel Quick Sync Video.
    Qsv = 5,
    /// Apple VideoToolbox.
    VideoToolbox = 6,
    /// Direct3D 11 video acceleration.
    D3d11va = 7,
    /// Direct Rendering Manager (DRM PRIME) frames.
    Drm = 8,
    /// OpenCL device context.
    OpenCl = 9,
    /// Android MediaCodec.
    MediaCodec = 10,
    /// Vulkan Video.
    Vulkan = 11,
    /// Direct3D 12 video acceleration.
    D3d12 = 12,
    /// AMD Advanced Media Framework.
    Amf = 13,
    /// OpenHarmony media codecs.
    OhCodec = 14,
}

impl HardwareBackend {
    /// All device types known to FFmpeg 9. Use [crate::DecodeCapabilities::backends] for a particular stream.
    pub const ALL: [Self; 14] = [
        Self::Vdpau,
        Self::Cuda,
        Self::Vaapi,
        Self::Dxva2,
        Self::Qsv,
        Self::VideoToolbox,
        Self::D3d11va,
        Self::Drm,
        Self::OpenCl,
        Self::MediaCodec,
        Self::Vulkan,
        Self::D3d12,
        Self::Amf,
        Self::OhCodec,
    ];
}

impl std::str::FromStr for HardwareBackend {
    type Err = String;
    fn from_str(name: &str) -> Result<Self, String> {
        if name.eq_ignore_ascii_case("d3d12va") {
            return Ok(Self::D3d12);
        }
        Self::ALL
            .into_iter()
            .find(|backend| format!("{backend:?}").eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("unknown FFmpeg hardware backend {name}"))
    }
}

/// Preferred speaker layout. Surround requests can fall back to fewer speakers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioLayout {
    /// Follow the device default.
    #[default]
    Device,
    /// Left and right.
    Stereo,
    /// Front pair, center, LFE and rear pair.
    Surround51,
    /// 5.1 plus side pair.
    Surround71,
}

/// Color encoding of decoded textures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VideoOutput {
    /// Tone-map to SDR RGBA8.
    #[default]
    Sdr8,
    /// Tone-map to SDR RGB10A2.
    Sdr10,
    /// Preserve source transfer and primaries in RGB10A2 for a matching surface.
    Passthrough10,
}

/// Playback settings shared by manual and automatic decoder selection.
#[derive(Debug, Clone, Copy)]
pub struct PlayerOptions {
    /// Output texture encoding.
    pub output: VideoOutput,
    /// False disables audio decoding and permits playback without an output device.
    pub audio: bool,
    /// Preferred audio layout.
    pub audio_layout: AudioLayout,
    /// Initial linear audio gain. 0.0 is silent and 1.0 is unity gain.
    pub volume: f32,
    /// Decode ahead of the playback clock, subject to the frame queue limit.
    pub buffer_ahead: Duration,
    /// Maximum number of decoded video frames to keep ahead of presentation.
    pub buffered_frames: NonZeroUsize,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            output: VideoOutput::default(),
            audio_layout: AudioLayout::Device,
            audio: cfg!(feature = "audio"),
            volume: 1.0,
            buffer_ahead: Duration::from_millis(150),
            buffered_frames: NonZeroUsize::new(8).unwrap(),
        }
    }
}

/// Precomputed sRGB to monitor RGB transform. Cheap to clone across reopens.
#[derive(Clone)]
pub struct DisplayProfile(std::sync::Arc<[u32]>);
impl std::fmt::Debug for DisplayProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DisplayProfile")
    }
}
impl DisplayProfile {
    /// Load a trusted RGB monitor profile using Little CMS.
    #[cfg(feature = "icc")]
    pub fn from_icc(data: &[u8]) -> Result<Self, crate::Error> {
        unsafe extern "C" {
            fn vp_icc(data: *const u8, length: u32, lut: *mut u32) -> i32;
        }
        let error = || crate::Error::Configuration("invalid RGB display profile");
        let length = u32::try_from(data.len()).map_err(|_| error())?;
        let mut lut = vec![0; 33 * 33 * 33];
        if length == 0 || unsafe { vp_icc(data.as_ptr(), length, lut.as_mut_ptr()) } == 0 {
            return Err(error());
        }
        Ok(Self(lut.into()))
    }
    #[doc(hidden)]
    pub fn lut(&self) -> &[u32] {
        &self.0
    }
}
