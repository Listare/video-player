//! FFmpeg decoding, input probing, audio output, and shared playback types.
//!
//! This crate contains no GPU or window-system dependencies. The wgpu-versioned
//! crates build the GPU texture import and presentation layers on top of it.

mod audio;
mod config;
mod decoder;
mod error;
mod ffi;
mod ffmpeg_log;
mod media;
mod playback;

pub use ash;
pub use audio::{AudioOutput, AudioSink};
pub use config::{
    AutoDecodeOptions, DecodePath, HardwareAcceleration, HardwareBackend, PlayerOptions,
};
pub use decoder::{Decoder, FrameEvent, platform_available};
pub use error::{Error, FfmpegErrorKind, HookError, HookErrorKind, HttpErrorKind};
pub use media::{DecodeCapabilities, DecodeMethod, InputOptions, MediaInput, VideoStreamInfo};
pub use playback::{InputMeter, InputStats, PlaybackInfo, PlaybackStatus, VideoFrameInfo};

#[cfg(target_os = "linux")]
pub use decoder::VaapiExport;
#[cfg(windows)]
pub use ffi::D3d12Frame;
#[cfg(target_os = "linux")]
pub use ffi::DmaBufFrame;
pub use ffi::{FrameInfo, InputCounters, VulkanConfig, VulkanFrame};
