//! System CJK font discovery for egui.
//!
//! egui's default fonts only cover Latin/Cyrillic. The bundled control labels
//! and tooltips are localized (including Chinese), so this module installs a
//! lazy `egui::FontProvider` that loads a system CJK font only when a missing
//! glyph is actually requested. Existing application fonts are left untouched.

use std::{
    env, fs,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use egui::{
    FallbackRequest, FontData, FontFamily, FontInsert, FontPriority, FontProvider, InsertFontFamily,
};

const FONT_ID: &str = "video-player-cjk";
const INSTALL_MARKER: &str = "video-player-cjk-font-provider";

/// Install the lazy system CJK fallback provider on `ctx`. Safe to call more
/// than once; only the first call per context installs a provider.
pub fn install_cjk_font_provider(ctx: &egui::Context) {
    let first = ctx.data_mut(|data| {
        let id = egui::Id::unique(INSTALL_MARKER);
        if data.get_temp::<bool>(id).unwrap_or(false) {
            false
        } else {
            data.insert_temp(id, true);
            true
        }
    });
    if first {
        ctx.add_font_provider(Arc::new(SystemCjkFontProvider::default()));
    }
}

/// Add a specific font as the lowest-priority fallback for both proportional
/// and monospace text, preserving all existing fonts.
pub fn install_fallback_font(ctx: &egui::Context, name: &str, data: FontData) {
    ctx.add_font(fallback(name, data));
}

fn fallback(name: &str, data: FontData) -> FontInsert {
    FontInsert::new(
        name,
        data,
        vec![
            InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Lowest,
            },
            InsertFontFamily {
                family: FontFamily::Monospace,
                priority: FontPriority::Lowest,
            },
        ],
    )
}

/// Make sure the built-in CJK fallback provider is registered. Used by the
/// player component and runner automatically.
pub(crate) fn ensure_cjk_font_provider(ctx: &egui::Context) {
    install_cjk_font_provider(ctx);
}

/// Locate a system CJK font file. `VIDEO_PLAYER_CJK_FONT` can override the
/// discovery with an explicit `.ttf`/`.otf`/`.ttc`/`.otc` path.
pub fn system_cjk_font_path() -> Option<PathBuf> {
    SystemCjkFontProvider::default()
        .find('中')
        .map(|(path, _)| path)
}

#[derive(Default)]
struct SystemCjkFontProvider {
    preferred: OnceLock<fontdb::Database>,
    system: OnceLock<fontdb::Database>,
}

impl SystemCjkFontProvider {
    // Discover fonts lazily. A missing glyph in one font must not prevent
    // another script from resolving to a different face in the same context.
    fn find(&self, character: char) -> Option<(PathBuf, u32)> {
        let preferred = self.preferred.get_or_init(|| {
            let mut db = fontdb::Database::new();
            if let Some(path) = env::var_os("VIDEO_PLAYER_CJK_FONT") {
                let _ = db.load_font_file(path);
            }
            db
        });
        matching_face(preferred, character).or_else(|| {
            let system = self.system.get_or_init(|| {
                let mut db = fontdb::Database::new();
                db.load_system_fonts();
                db
            });
            matching_face(system, character)
        })
    }
}

fn matching_face(db: &fontdb::Database, character: char) -> Option<(PathBuf, u32)> {
    let mut faces: Vec<_> = db.faces().collect();
    faces.sort_by_key(|face| {
        (
            face.style != fontdb::Style::Normal,
            face.weight.0.abs_diff(fontdb::Weight::NORMAL.0),
            face.monospaced,
            !face.families.iter().any(|(name, _)| name.ends_with(" SC")),
        )
    });
    faces.into_iter().find_map(|face| {
        let fontdb::Source::File(path) = &face.source else {
            return None;
        };
        db.with_face_data(face.id, |data, index| {
            ttf_parser::Face::parse(data, index)
                .ok()?
                .glyph_index(character)
        })??;
        Some((path.clone(), face.index))
    })
}

impl FontProvider for SystemCjkFontProvider {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let first = request.cluster.chars().next()?;
        if !needs_cjk_fallback(first) {
            return None;
        }
        let (path, index) = self.find(first)?;
        let bytes = fs::read(&path).ok()?;
        #[cfg(feature = "tracing")]
        tracing::info!(path = %path.display(), index, "Loaded CJK fallback font for egui");
        let mut data = FontData::from_owned(bytes);
        data.index = index;
        Some(fallback(
            &format!("{FONT_ID}-{}-{index}", path.display()),
            data,
        ))
    }
}

fn needs_cjk_fallback(character: char) -> bool {
    matches!(
        character as u32,
        0x2E80..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_cjk_characters() {
        assert!(needs_cjk_fallback('中'));
        assert!(needs_cjk_fallback('あ'));
        assert!(needs_cjk_fallback('한'));
        assert!(needs_cjk_fallback('，'));
        assert!(!needs_cjk_fallback('a'));
        assert!(!needs_cjk_fallback('é'));
    }

    #[test]
    fn renders_chinese_when_system_font_is_available() {
        if system_cjk_font_path().is_none() {
            return;
        }
        let ctx = egui::Context::default();
        ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Panic);
        install_cjk_font_provider(&ctx);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 80.0),
            )),
            ..Default::default()
        };
        // Apply the missing-glyph policy before laying out the Chinese label.
        let mut warmup = ctx.run_ui(input(), |_ui| {});
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(input(), |ui| {
            ui.label("中文测试");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn rejects_missing_glyphs() {
        let mut db = fontdb::Database::new();
        db.load_font_data(vec![0; 16]);
        assert!(matching_face(&db, '中').is_none());
    }
}
