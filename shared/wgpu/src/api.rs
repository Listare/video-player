//! Public player and presentation API shared by both wgpu versions.

pub use crate::player::{
    LiveProbeKind, LiveSwitch, MediaInput, Player, PrepareError, PreparedPlayer, VideoFrame,
};
pub use crate::present::{VideoDraw, VideoPassLayout, VideoRect, VideoRenderer};
pub use crate::selection::{
    AutoDecodeOptions, DecoderCandidate, DefaultSelectionHooks, OpenedPlayer, PlayerRequest,
    SelectionHooks, SelectionOptions, SourceProvider, SourceResolveReason, SourceState,
    preferred_display_adapter,
};
pub use crate::vulkan::VulkanDevice;
