#![warn(missing_docs)]

//! Native video widget and a builder-driven player UI for iced 0.14 and wgpu 27.

#[doc(no_inline)]
pub use video_player_wgpu_27::*;

pub use video_player_ui::control;
pub use video_player_ui::{
    ControlPosition, Controls, Icon, InitialState, KeyChord, KeyCode, Keymap, OverlayColors,
    Palette, PlaybackEvent, PlaybackState, PlaybackStatusKind, PlayerAction, PlayerTheme, Rgb,
    SEEK_STEP, SEEK_STEP_LARGE, SPEEDS, ShortcutAction, Speed, VOLUME_STEP, VolumeStyle,
    format_time,
};

mod player;
pub use player::MediaAction;
#[cfg(feature = "runner")]
pub mod runner;
mod widget;

// Keep the facade's inline documentation limited to this layer.
#[doc(hidden)]
pub mod api {
    pub use crate::player::{VideoMessage, VideoPlayer, VideoPlayerBuilder, toggle_fullscreen};
    #[cfg(feature = "runner")]
    pub use crate::runner;
    pub use crate::widget::VideoWidget;
}

pub use api::*;
