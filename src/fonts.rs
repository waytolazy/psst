//! Font setup: egui defaults, Phosphor icons, an optional custom monospace
//! font, and fallbacks to the OS's own fonts for CJK, symbols and emoji
//! (egui's bundled fonts only cover Latin/Greek/Cyrillic).

use crate::settings::Settings;
use egui::{FontData, FontDefinitions, FontFamily};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Candidate system fallback fonts, (path, face index), in priority order.
/// Missing files are skipped.
fn fallback_candidates() -> &'static [(&'static str, u32)] {
    if cfg!(target_os = "windows") {
        &[
            (r"C:\Windows\Fonts\seguisym.ttf", 0), // Segoe UI Symbol
            (r"C:\Windows\Fonts\seguiemj.ttf", 0), // Segoe UI Emoji (monochrome outlines)
            (r"C:\Windows\Fonts\msyh.ttc", 0),     // Microsoft YaHei (CJK)
            (r"C:\Windows\Fonts\YuGothM.ttc", 0),  // Yu Gothic (Japanese)
            (r"C:\Windows\Fonts\malgun.ttf", 0),   // Malgun Gothic (Korean)
        ]
    } else if cfg!(target_os = "macos") {
        &[
            ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
            ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
            ("/System/Library/Fonts/Apple Symbols.ttf", 0),
        ]
    } else {
        &[
            ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
            ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
            ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 0),
            ("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc", 0),
            ("/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf", 0),
            ("/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf", 0),
        ]
    }
}

/// Loaded once per process: reading multi-MB font files on every settings
/// change would be wasteful.
fn system_fallbacks() -> &'static [(String, Arc<FontData>)] {
    static FONTS: OnceLock<Vec<(String, Arc<FontData>)>> = OnceLock::new();
    FONTS.get_or_init(|| {
        fallback_candidates()
            .iter()
            .filter_map(|&(path, index)| {
                let bytes = std::fs::read(path).ok()?;
                if let Err(e) = validate_font(&bytes, index) {
                    log::warn!("skipping fallback font {path}: {e}");
                    return None;
                }
                let mut data = FontData::from_owned(bytes);
                data.index = index;
                Some((format!("fallback:{path}"), Arc::new(data)))
            })
            .collect()
    })
}

/// egui panics on font data it can't parse, so every font is checked first.
pub fn validate_font(bytes: &[u8], index: u32) -> Result<(), String> {
    use skrifa::MetadataProvider as _;
    let font = skrifa::FontRef::from_index(bytes, index).map_err(|e| e.to_string())?;
    if font.charmap().mappings().next().is_none() {
        return Err("it maps no characters".into());
    }
    Ok(())
}

fn load_user_font(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    validate_font(&bytes, 0)?;
    Ok(bytes)
}

pub fn install(ctx: &egui::Context, settings: &Settings) {
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // Icons are available in the monospace family too (terminal/editor gutters).
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.push("phosphor".into());
    }
    if let Some(path) = &settings.mono_font {
        // The file may have been replaced or deleted since it was picked.
        match load_user_font(path) {
            Ok(bytes) => {
                fonts.font_data.insert("user-mono".into(), Arc::new(FontData::from_owned(bytes)));
                if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
                    mono.insert(0, "user-mono".into());
                }
            }
            Err(e) => log::warn!("ignoring custom font {}: {e}", path.display()),
        }
    }
    for (name, data) in system_fallbacks() {
        fonts.font_data.insert(name.clone(), data.clone());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            if let Some(list) = fonts.families.get_mut(&family) {
                list.push(name.clone());
            }
        }
    }
    ctx.set_fonts(fonts);

    // Both style slots (dark + light themes) get the app's fonts and spacing.
    ctx.all_styles_mut(|style| {
        use egui::{FontId, TextStyle};
        let s = settings.ui_font_size;
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(s - 2.0)),
            (TextStyle::Body, FontId::proportional(s)),
            (TextStyle::Button, FontId::proportional(s)),
            (TextStyle::Heading, FontId::proportional(s + 5.0)),
            (TextStyle::Monospace, FontId::monospace(s)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(6.0, 3.0);
        style.spacing.interact_size.y = s + 8.0;
        style.url_in_tooltip = true;
        // The mouse wheel scrolls horizontal-only areas (the tab strip) too.
        style.always_scroll_the_only_direction = true;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_fonts() {
        assert!(validate_font(b"not a font", 0).is_err());
        assert!(validate_font(&[], 0).is_err());
    }

    #[test]
    fn fallbacks_are_valid() {
        // Whatever exists on this machine must have passed validation.
        for (_, data) in system_fallbacks() {
            assert!(validate_font((*data.font).as_ref(), data.index).is_ok());
        }
    }
}
