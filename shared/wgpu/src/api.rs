//! Public player and presentation API shared by both wgpu versions.

pub use crate::player::{
    LiveProbeKind, LiveSwitch, MediaInput, Player, PlayerEvent, PrepareError, PreparedPlayer,
    Repeat, VideoFrame,
};
pub use crate::present::{VideoDraw, VideoPassLayout, VideoRect, VideoRenderer};
pub use crate::selection::{
    AutoDecodeOptions, DecoderCandidate, DefaultSelectionHooks, OpenedPlayer, PlayerRequest,
    SelectionHooks, SelectionOptions, SourceProvider, SourceResolveReason, SourceState,
    preferred_display_adapter,
};
pub use crate::vulkan::VulkanDevice;
pub use video_player_core::{
    AudioLayout, DisplayProfile, HdrMetadata, PlaylistSnapshot, VideoOutput,
};

#[doc(hidden)]
pub use crate::worker::session::Session;
pub use crate::worker::{PlaybackCommand, PlaybackWorker, Playlist, WorkerStage, WorkerUpdate};
