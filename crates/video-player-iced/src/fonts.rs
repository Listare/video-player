//! System CJK font fallback verification and optional override for iced.
//!
//! iced 0.14 shapes text through `cosmic-text` and `fontdb`, which
//! automatically resolves CJK characters from installed system fonts. This
//! module allows overriding the font path with `VIDEO_PLAYER_CJK_FONT`
//! (matching the egui frontend) and provides helpers to verify that Chinese UI
//! labels shape to real glyphs rather than missing-glyph boxes.

use std::{borrow::Cow, env, fs, path::PathBuf, sync::OnceLock};

use iced_widget::graphics::text::{cosmic_text, font_system};

static OVERRIDE_INSTALLED: OnceLock<()> = OnceLock::new();

/// Load `VIDEO_PLAYER_CJK_FONT` into iced's global font system if set. Safe to
/// call multiple times; only the first call performs I/O.
pub fn install_cjk_font_override() {
    OVERRIDE_INSTALLED.get_or_init(|| {
        let Some(path) = env::var_os("VIDEO_PLAYER_CJK_FONT") else {
            return;
        };
        let Ok(bytes) = fs::read(&path) else {
            return;
        };
        if let Ok(mut system) = font_system().write() {
            system.load_font(Cow::Owned(bytes));
        }
    });
}

/// Locate a system font file in iced's font database that contains `'中'`.
pub fn system_cjk_font_path() -> Option<PathBuf> {
    install_cjk_font_override();
    let mut system = font_system().write().ok()?;
    let raw = system.raw();
    let mut buffer = cosmic_text::Buffer::new(raw, cosmic_text::Metrics::new(14.0, 20.0));
    buffer.set_text(
        raw,
        "中",
        &cosmic_text::Attrs::new(),
        cosmic_text::Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(raw, false);
    let glyph = buffer
        .layout_runs()
        .flat_map(|run| run.glyphs.iter())
        .find(|glyph| glyph.glyph_id != 0)?;
    let face = raw.db().face(glyph.font_id)?;
    match &face.source {
        cosmic_text::fontdb::Source::File(path) => Some(path.clone()),
        _ => None,
    }
}

/// Verify that every non-whitespace character in `sample` resolves to a real
/// glyph (non-zero `glyph_id`) through iced's `cosmic-text` font fallback.
pub fn has_cjk_fallback(sample: &str) -> bool {
    install_cjk_font_override();
    let Ok(mut system) = font_system().write() else {
        return false;
    };
    shapes_without_missing_glyphs(system.raw(), sample)
}

fn shapes_without_missing_glyphs(raw: &mut cosmic_text::FontSystem, sample: &str) -> bool {
    if raw.db().is_empty() {
        return false;
    }
    let mut buffer = cosmic_text::Buffer::new(raw, cosmic_text::Metrics::new(14.0, 20.0));
    buffer.set_text(
        raw,
        sample,
        &cosmic_text::Attrs::new(),
        cosmic_text::Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(raw, false);
    let mut count = 0usize;
    let mut total_width = 0.0f32;
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            if glyph.glyph_id == 0 {
                return false;
            }
            count += 1;
            total_width += glyph.w;
        }
    }
    count > 0 && total_width > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_chinese_with_system_fallback() {
        if system_cjk_font_path().is_none() {
            return;
        }
        assert!(has_cjk_fallback("中文测试 · 播放设置与快捷键"));
    }

    #[test]
    fn detects_missing_glyphs_without_fonts() {
        let mut empty = cosmic_text::FontSystem::new_with_locale_and_db(
            "zh-CN".into(),
            cosmic_text::fontdb::Database::new(),
        );
        assert!(!shapes_without_missing_glyphs(&mut empty, "中文测试"));
    }
}
