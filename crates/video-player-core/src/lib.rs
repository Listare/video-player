#![warn(missing_docs)]

//! FFmpeg decoding, input probing, audio output, and shared playback types.
//!
//! This crate contains no GPU or window-system dependencies. The wgpu-versioned
//! crates build the GPU texture import and presentation layers on top of it.

#[cfg(feature = "audio")]
mod audio;
#[cfg(not(feature = "audio"))]
#[path = "no_audio.rs"]
mod audio;
mod config;
mod resume;
pub use resume::PlaylistSnapshot;
mod decoder;
mod error;
mod export;
pub use export::export_clip;
mod ffi;
mod ffmpeg_log;
mod media;
mod subtitle;
#[cfg(feature = "audio")]
mod tempo;
pub use subtitle::Subtitles;
mod playback;

pub use audio::audio_output_devices;
pub use config::{AudioLayout, DisplayProfile, HardwareBackend, PlayerOptions, VideoOutput};
pub use decoder::{DecodeDevice, Decoder, FrameEvent, VideoTarget, read_hls_manifest};
pub use error::{Error, FfmpegErrorKind, HookError, HookErrorKind, HttpErrorKind};
pub use media::{
    ActiveTracks, CancellationToken, Chapter, DecodeCapabilities, DecodeMethod, InputOptions,
    MediaInput, MediaProbe, Track, TrackInfo, VideoStreamInfo,
};
pub use playback::{InputStats, PlaybackInfo, PlaybackStatus, VideoFrameInfo};

pub use ffi::{FrameInfo, HdrMetadata};

// The versioned renderers are separate crates and share this private protocol.
// Do not include these raw handles or queue internals in the application API.
#[doc(hidden)]
pub mod backend {
    pub use crate::audio::AudioOutput;
    #[cfg(not(feature = "audio"))]
    pub use crate::audio::Tempo;
    #[cfg(windows)]
    pub use crate::ffi::{D3d11SharedFrame, D3d12Frame};
    pub use crate::ffi::{InputCounters, VulkanConfig, VulkanFrame};
    pub use crate::playback::{InputMeter, PlaybackBackend};
    #[cfg(feature = "audio")]
    pub use crate::tempo::Tempo;
    #[cfg(target_os = "linux")]
    pub use crate::{decoder::DmaBufExport, ffi::DmaBufFrame};
}

use backend::*;
