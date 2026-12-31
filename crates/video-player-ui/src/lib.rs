#![warn(missing_docs)]

//! Player controls, actions and appearance shared by the GUI frontends.

#[doc(hidden)]
pub use video_player_core::backend::PlaybackBackend;
#[doc(hidden)]
pub use video_player_core::export_clip;
mod config;
#[doc(hidden)]
pub mod control;
mod gesture;
mod i18n;
mod icons;
#[doc(hidden)]
pub mod preview;

pub use config::*;
pub use gesture::{TouchAction, TouchFeedback, TouchGestureRecognizer, TouchPhase};
pub use i18n::Localizer;
pub use icons::Icon;
pub use preview::{PreviewFrame, PreviewProvider, chapter_at};

#[doc(hidden)]
pub mod tracks;
