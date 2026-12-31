#![warn(missing_docs)]

//! Player and video presentation bound to wgpu 30.

#[cfg(windows)]
#[path = "../../../shared/wgpu/src/d3d12.rs"]
mod d3d12;
#[path = "../../../shared/wgpu/src/player.rs"]
mod player;
#[path = "../../../shared/wgpu/src/present.rs"]
mod present;
#[path = "../../../shared/wgpu/src/selection.rs"]
mod selection;
#[cfg(target_os = "linux")]
#[path = "../../../shared/wgpu/src/vaapi.rs"]
mod vaapi;
#[path = "../../../shared/wgpu/src/video.rs"]
mod video;
#[path = "../../../shared/wgpu/src/vulkan.rs"]
mod vulkan;
#[path = "../../../shared/wgpu/src/worker.rs"]
mod worker;

#[doc(no_inline)]
pub use video_player_core::{
    ActiveTracks, DecodeCapabilities, DecodeMethod, Error, FfmpegErrorKind, HardwareBackend,
    HookError, HookErrorKind, HttpErrorKind, InputOptions, InputStats, PlaybackInfo,
    PlaybackStatus, PlayerOptions, Track, VideoFrameInfo, VideoStreamInfo, audio_output_devices,
};

// Keep the facade's inline documentation limited to this layer.
#[doc(hidden)]
#[path = "../../../shared/wgpu/src/api.rs"]
pub mod api;

pub use api::*;
