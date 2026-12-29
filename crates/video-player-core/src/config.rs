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
    /// Enables automatic decode-device selection and runtime fallback.
    pub auto_decode: Option<AutoDecodeOptions>,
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
            auto_decode: None,
        }
    }
}

impl PlayerOptions {
    /// Enable automatic decode-device selection with the given policy.
    pub fn with_auto_decode(mut self, options: AutoDecodeOptions) -> Self {
        self.auto_decode = Some(options);
        self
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

    /// Whether decoding happened in hardware (with or without a readback).
    pub fn is_hardware(self) -> bool {
        !matches!(self, Self::SoftwareUpload)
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
}
