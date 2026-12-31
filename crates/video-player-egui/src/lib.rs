#![warn(missing_docs)]

//! Native GPU texture widget and a builder-driven player UI for egui 0.38 and
//! egui-wgpu, using wgpu 30.

#[doc(no_inline)]
pub use video_player_wgpu_30::*;

pub use video_player_ui::control;
pub use video_player_ui::{
    ControlPosition, Controls, Icon, InitialState, KeyChord, KeyCode, Keymap, MAX_SPEED, MIN_SPEED,
    OverlayColors, Palette, PlaybackEvent, PlaybackState, PlaybackStatusKind, PlayerAction,
    PlayerTheme, PreviewFrame, Rgb, SEEK_STEP, SEEK_STEP_LARGE, SPEED_STEP, SPEEDS, ShortcutAction,
    ShortcutBinding, Speed, TouchAction, TouchFeedback, TouchGestureRecognizer, TouchPhase,
    VOLUME_STEP, VolumeStyle, clamp_speed, format_time,
};

pub mod fonts;
mod icons;
mod player;
pub use player::MediaAction;
#[cfg(feature = "runner")]
pub mod runner;
mod surface;
mod widget;

// Keep the facade's inline documentation limited to this layer.
#[doc(hidden)]
pub mod api {
    pub use crate::fonts;
    pub use crate::icons::IconCache;
    pub use crate::player::{ErrorUiContext, VideoPlayer, VideoPlayerBuilder};
    #[cfg(feature = "runner")]
    pub use crate::runner;
    pub use crate::surface::surface_config;
    pub use crate::widget::VideoWidget;
}

#[doc(no_inline)]
pub use crate::fonts::{install_cjk_font_provider, install_fallback_font, system_cjk_font_path};
pub use api::*;
