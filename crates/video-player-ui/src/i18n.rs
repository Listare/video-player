//! Per-player Fluent localization for built-in UI text.

use std::sync::Arc;

use fluent_bundle::{FluentResource, concurrent::FluentBundle};
use unic_langid::LanguageIdentifier;

use crate::PlaybackStatusKind;

const EN_FTL: &str = include_str!("../locales/en.ftl");
const ZH_CN_FTL: &str = include_str!("../locales/zh-CN.ftl");

/// Localized text bundle owned by one player instance.
#[derive(Clone)]
pub struct Localizer {
    bundle: Arc<FluentBundle<FluentResource>>,
}

impl Localizer {
    /// Build a localizer for `language`, falling back to the system language and then English.
    pub fn new(language: Option<LanguageIdentifier>) -> Self {
        let requested = language.or_else(system_language).unwrap_or_else(|| {
            "en".parse()
                .expect("English is a valid language identifier")
        });
        let (language, source) = if requested.language.as_str() == "zh" {
            (
                "zh-CN"
                    .parse()
                    .expect("zh-CN is a valid language identifier"),
                ZH_CN_FTL,
            )
        } else {
            (
                "en".parse().expect("en is a valid language identifier"),
                EN_FTL,
            )
        };
        let resource = FluentResource::try_new(source.to_owned()).expect("valid Fluent resource");
        let mut bundle = FluentBundle::new_concurrent(vec![language]);
        bundle
            .add_resource(resource)
            .expect("Fluent resource must load");
        Self {
            bundle: Arc::new(bundle),
        }
    }

    /// Translate one message key in this player's language.
    pub fn text(&self, key: &str) -> String {
        let Some(message) = self.bundle.get_message(key) else {
            return key.to_owned();
        };
        let Some(pattern) = message.value() else {
            return key.to_owned();
        };
        let mut errors = Vec::new();
        self.bundle
            .format_pattern(pattern, None, &mut errors)
            .into_owned()
    }

    /// Return the localized label for a playback status.
    pub fn status_text(&self, status: PlaybackStatusKind) -> String {
        let key = match status {
            PlaybackStatusKind::Paused => "status_paused",
            PlaybackStatusKind::Buffering => "status_buffering",
            PlaybackStatusKind::Playing => "status_playing",
            PlaybackStatusKind::Seeking => "status_seeking",
            PlaybackStatusKind::Finished => "status_finished",
            PlaybackStatusKind::Failed => "status_failed",
        };
        self.text(key)
    }
}

fn system_language() -> Option<LanguageIdentifier> {
    sys_locale::get_locale()
        .map(|locale| locale.replace('_', "-"))
        .and_then(|locale| locale.parse().ok())
}
