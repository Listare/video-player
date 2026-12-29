#![warn(missing_docs)]

//! Player controls, actions and appearance shared by the GUI frontends.

mod config;
#[doc(hidden)]
pub mod control;
mod i18n;
mod icons;

pub use config::*;
pub use i18n::Localizer;
pub use icons::Icon;
