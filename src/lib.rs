//! Umbrella crate re-exporting the sub-crates behind Cargo features.
//!
//! - `core` — FFmpeg operations, input probing, audio output, and shared types.
//! - `wgpu-27` — player and presentation for wgpu 27.
//! - `wgpu-30` — player and presentation for wgpu 30.
//! - `egui` — egui 0.38 player component, controls and icons on wgpu 30 (enables `wgpu-30`).
//! - `iced` — iced 0.14 player component, controls and icons on wgpu 27 (enables `wgpu-27`).
//! - `tracing` — FFmpeg log forwarding to the `tracing` crate.

#[cfg(feature = "core")]
pub use video_player_core as core;
#[cfg(feature = "egui")]
pub use video_player_egui as egui;
#[cfg(feature = "iced")]
pub use video_player_iced as iced;
#[cfg(feature = "wgpu-27")]
pub use video_player_wgpu_27 as wgpu27;
#[cfg(feature = "wgpu-30")]
pub use video_player_wgpu_30 as wgpu30;

// Preserve the historical root imports when exactly one backend is selected.
#[cfg(all(feature = "core", not(any(feature = "wgpu-27", feature = "wgpu-30"))))]
pub use video_player_core::*;
#[cfg(all(feature = "wgpu-27", not(feature = "wgpu-30")))]
pub use video_player_wgpu_27::*;
#[cfg(all(feature = "wgpu-30", not(feature = "wgpu-27")))]
pub use video_player_wgpu_30::*;
