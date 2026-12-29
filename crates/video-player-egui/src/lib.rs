//! Native GPU texture widget and a builder-driven player UI for egui 0.38 and
//! egui-wgpu, using wgpu 30.

pub use video_player_wgpu_30::*;

#[path = "../../../shared/ui/config.rs"]
mod config;
#[path = "../../../shared/ui/control.rs"]
mod control;
#[path = "../../../shared/ui/icon_data.rs"]
mod icon_data;

pub mod fonts;
mod icons;
mod player;
#[cfg(feature = "runner")]
pub mod runner;
mod widget;

pub use config::{
    ControlPosition, Controls, InitialState, KeyChord, KeyCode, Keymap, OverlayColors, Palette,
    PlaybackEvent, PlaybackState, PlaybackStatusKind, PlayerAction, PlayerTheme, Rgb, SEEK_STEP,
    SEEK_STEP_LARGE, SPEEDS, ShortcutAction, Speed, Strings, VOLUME_STEP, VolumeStyle, format_time,
    palette, rgb,
};
pub use fonts::{install_cjk_font_provider, install_fallback_font, system_cjk_font_path};
pub use icons::{Icon, IconCache};
pub use player::{ErrorUiContext, VideoPlayer, VideoPlayerBuilder};
pub use widget::VideoWidget;
