//! Player and video presentation bound to wgpu 30.

#[path = "../../../shared/wgpu/src/compat.rs"]
mod compat;
#[cfg(windows)]
#[path = "../../../shared/wgpu/src/d3d12.rs"]
mod d3d12;
#[path = "../../../shared/wgpu/src/player.rs"]
mod player;
#[path = "../../../shared/wgpu/src/present.rs"]
mod present;
#[cfg(target_os = "linux")]
#[path = "../../../shared/wgpu/src/vaapi.rs"]
mod vaapi;
#[path = "../../../shared/wgpu/src/video.rs"]
mod video;
#[path = "../../../shared/wgpu/src/vulkan.rs"]
mod vulkan;

pub use player::{MediaInput, Player, PrepareError, PreparedPlayer, VideoFrame};
pub use present::{VideoDraw, VideoPassLayout, VideoRect, VideoRenderer};
pub use video_player_core::ash;
pub use video_player_core::{
    DecodeCapabilities, DecodeMethod, DecodePath, Error, FfmpegErrorKind, HardwareAcceleration,
    HardwareBackend, HttpErrorKind, InputOptions, InputStats, PlaybackInfo, PlaybackStatus,
    PlayerOptions, VideoFrameInfo, VideoStreamInfo,
};
pub use vulkan::VulkanDevice;
pub use wgpu;

/// Enumerate all adapters for the requested backends.
pub async fn enumerate_adapters(
    instance: &wgpu::Instance,
    backends: wgpu::Backends,
) -> Vec<wgpu::Adapter> {
    #[cfg(wgpu_30)]
    {
        instance.enumerate_adapters(backends).await
    }
}
