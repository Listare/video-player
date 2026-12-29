//! System CJK font discovery for egui.
//!
//! egui's default fonts only cover Latin/Cyrillic. The bundled control labels
//! and tooltips are localized (including Chinese), so this module installs a
//! lazy [`egui::FontProvider`] that loads a system CJK font only when a missing
//! glyph is actually requested. Existing application fonts are left untouched.

use std::{
    env, fs,
    path::{Path, PathBuf},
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
    ctx.add_font(FontInsert::new(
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
    ));
}

/// Make sure the built-in CJK fallback provider is registered. Used by the
/// player component and runner automatically.
pub(crate) fn ensure_cjk_font_provider(ctx: &egui::Context) {
    install_cjk_font_provider(ctx);
}

/// Locate a system CJK font file. `VIDEO_PLAYER_CJK_FONT` can override the
/// discovery with an explicit `.ttf`/`.otf`/`.ttc`/`.otc` path.
pub fn system_cjk_font_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("VIDEO_PLAYER_CJK_FONT").map(PathBuf::from)
        && is_font_file(&path)
    {
        return Some(path);
    }

    let mut best: Option<(u8, u64, PathBuf)> = None;
    for dir in candidate_dirs() {
        collect_fonts(&dir, 0, &mut best);
    }
    best.map(|(_, _, path)| path)
}

#[derive(Default)]
struct SystemCjkFontProvider {
    font: OnceLock<Option<FontInsert>>,
}

impl FontProvider for SystemCjkFontProvider {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let first = request.cluster.chars().next()?;
        if !needs_cjk_fallback(first) {
            return None;
        }
        self.font
            .get_or_init(|| {
                let path = system_cjk_font_path()?;
                let bytes = fs::read(&path).ok()?;
                #[cfg(feature = "tracing")]
                tracing::info!(path = %path.display(), "Loaded CJK fallback font for egui");
                Some(FontInsert::new(
                    FONT_ID,
                    FontData::from_owned(bytes),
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
                ))
            })
            .clone()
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

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join("Library/Fonts"));
    }
    #[cfg(windows)]
    {
        if let Some(windir) = env::var_os("WINDIR").map(PathBuf::from) {
            dirs.push(windir.join("Fonts"));
        }
        if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("Microsoft/Windows/Fonts"));
        }
    }
    dirs.push(PathBuf::from("/usr/share/fonts"));
    dirs.push(PathBuf::from("/usr/local/share/fonts"));
    dirs.push(PathBuf::from("/System/Library/Fonts"));
    dirs.push(PathBuf::from("/Library/Fonts"));
    dirs
}

fn collect_fonts(dir: &Path, depth: u8, best: &mut Option<(u8, u64, PathBuf)>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_fonts(&path, depth + 1, best);
        } else if file_type.is_file()
            && let Some(score) = font_score(&path)
        {
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(u64::MAX);
            let replace = best
                .as_ref()
                .is_none_or(|(best_score, best_size, _)| (score, size) < (*best_score, *best_size));
            if replace {
                *best = Some((score, size, path));
            }
        }
    }
}

fn is_font_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "ttf" | "otf" | "ttc" | "otc"
    )
}

fn font_score(path: &Path) -> Option<u8> {
    if !is_font_file(path) {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.contains("droidsansfallback")
        || name.contains("notosanssc")
        || name.contains("sourcehansanscn")
        || name.contains("sourcehansanssc")
        || name.contains("wqy")
        || name.contains("wenquanyi")
        || name.contains("simhei")
        || name.contains("msyh")
        || name.contains("yahei")
        || name.contains("pingfang")
    {
        Some(0)
    } else if name.contains("notosanscjk")
        || name.contains("notoserifcjk")
        || name.contains("sourcehansans")
    {
        Some(1)
    } else if name.contains("fandol")
        || name.contains("simsun")
        || name.contains("droidsansfallbackfull")
    {
        Some(2)
    } else if name.contains("maple") && name.contains("cn")
        || name.contains("sarasa")
        || name.contains("lxgw")
    {
        Some(3)
    } else if name.contains("cjk") {
        Some(4)
    } else {
        None
    }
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
    fn prefers_compact_sans_cjk_fonts() {
        assert_eq!(font_score(Path::new("DroidSansFallbackFull.ttf")), Some(0));
        assert_eq!(font_score(Path::new("NotoSansCJK-Regular.ttc")), Some(1));
        assert_eq!(font_score(Path::new("FandolHei-Regular.otf")), Some(2));
        assert_eq!(
            font_score(Path::new("MapleMono-NF-CN-Regular.ttf")),
            Some(3)
        );
        assert_eq!(font_score(Path::new("Ubuntu-Light.ttf")), None);
        assert_eq!(font_score(Path::new("NotoSansSC.txt")), None);
    }
}
