use std::{num::NonZeroUsize, time::Duration};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HardwareAcceleration {
    Disabled,
    #[default]
    Preferred,
    /// Require zero-copy rendering from hardware decode.
    Required,
    /// Require hardware decode, allowing a GPU readback and texture upload.
    RequireHardware,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HardwareBackend {
    #[default]
    Auto,
    Vulkan,
    Vaapi,
    D3d12,
}

impl HardwareBackend {
    pub fn platform(self) -> i32 {
        match self {
            Self::Auto if cfg!(target_os = "linux") => 1,
            Self::Auto if cfg!(windows) => 2,
            Self::Vaapi if cfg!(target_os = "linux") => 1,
            Self::D3d12 if cfg!(windows) => 2,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PlayerOptions {
    pub hardware: HardwareAcceleration,
    pub hardware_backend: HardwareBackend,
    /// False disables audio decoding and permits playback without an output device.
    pub audio: bool,
    pub volume: f32,
    /// Decode ahead of the playback clock, subject to the frame queue limit.
    pub buffer_ahead: Duration,
    pub buffered_frames: NonZeroUsize,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            hardware: HardwareAcceleration::Preferred,
            hardware_backend: HardwareBackend::Auto,
            audio: true,
            volume: 1.0,
            buffer_ahead: Duration::from_millis(150),
            buffered_frames: NonZeroUsize::new(8).unwrap(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodePath {
    VulkanZeroCopy,
    VaapiZeroCopy,
    D3d12ZeroCopy,
    VaapiReadback,
    D3d12Readback,
    SoftwareUpload,
}

impl DecodePath {
    /// Whether decoded pixels stay on the GPU through RGBA conversion.
    pub fn is_zero_copy(self) -> bool {
        matches!(
            self,
            Self::VulkanZeroCopy | Self::VaapiZeroCopy | Self::D3d12ZeroCopy
        )
    }
}
