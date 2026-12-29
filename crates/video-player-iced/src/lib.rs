//! Native video widget and a builder-driven player UI for iced 0.14 and wgpu 27.

pub use video_player_wgpu_27::*;

#[path = "../../../shared/ui/config.rs"]
mod config;
#[path = "../../../shared/ui/control.rs"]
mod control;
#[path = "../../../shared/ui/icon_data.rs"]
mod icon_data;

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
pub use icons::Icon;
pub use player::{
    ActionControl, CustomControl, VideoMessage, VideoPlayer, VideoPlayerBuilder, toggle_fullscreen,
};
pub use widget::VideoWidget;
