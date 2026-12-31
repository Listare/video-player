//! Public player and presentation API shared by both wgpu versions.

#[path = "diagnostics.rs"]
mod diagnostics;
pub use crate::player::{
    BufferPolicy, LiveProbeKind, LiveSwitch, MediaInput, Player, PlayerEvent, PrepareError,
    PreparedPlayer, RecoveryAction, Repeat, VideoFrame,
};
pub use crate::present::{VideoDraw, VideoPassLayout, VideoRect, VideoRenderer};
pub use crate::selection::{
    AutoDecodeOptions, DecoderCandidate, DefaultSelectionHooks, OpenedPlayer, PlayerRequest,
    SelectionHooks, SelectionOptions, SourceProvider, SourceResolveReason, SourceState,
    preferred_display_adapter,
};
pub use crate::vulkan::VulkanDevice;
pub use diagnostics::diagnostic_report;
pub use video_player_core::{
    AudioLayout, DisplayProfile, HdrMetadata, PlaylistSnapshot, VideoOutput,
};

pub use crate::worker::hls::{HlsOptions, HlsStatus};
pub use crate::worker::reconnect::{RetryPolicy, WorkerOptions};
#[doc(hidden)]
pub use crate::worker::session::Session;
pub use crate::worker::{PlaybackCommand, PlaybackWorker, Playlist, WorkerStage, WorkerUpdate};
