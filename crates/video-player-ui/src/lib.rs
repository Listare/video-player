#![warn(missing_docs)]

//! Player controls, actions and appearance shared by the GUI frontends.

#[doc(hidden)]
pub use video_player_core::backend::PlaybackBackend;
#[doc(hidden)]
pub use video_player_core::export_clip;
mod config;
#[doc(hidden)]
pub mod control;
mod i18n;
mod icons;

pub use config::*;
pub use i18n::Localizer;
pub use icons::Icon;

#[doc(hidden)]
pub mod tracks;
