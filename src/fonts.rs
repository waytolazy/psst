//! Font setup: egui defaults + Phosphor icons + optional custom monospace font.

use crate::settings::Settings;
use egui::{FontData, FontDefinitions, FontFamily};
use std::sync::Arc;

pub fn install(ctx: &egui::Context, settings: &Settings) {
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // Icons are available in the monospace family too (terminal/editor gutters).
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.push("phosphor".into());
    }
    if let Some(path) = &settings.mono_font {
        match std::fs::read(path) {
            Ok(bytes) => {
                fonts.font_data.insert("user-mono".into(), Arc::new(FontData::from_owned(bytes)));
                if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
                    mono.insert(0, "user-mono".into());
                }
            }
            Err(e) => log::warn!("cannot load font {}: {e}", path.display()),
        }
    }
    ctx.set_fonts(fonts);

    ctx.global_style_mut(|style| {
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
    });
}
