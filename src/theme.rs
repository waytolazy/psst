//! Application theme. The default is "OLED": true #000000 black everywhere so
//! OLED pixels switch fully off, with white/gray text and a muted ANSI palette.

use egui::Color32;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::path::PathBuf;

/// A color that (de)serializes as `"#rrggbb"` or `"#rrggbbaa"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hex(pub Color32);

impl Hex {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Hex(Color32::from_rgb(r, g, b))
    }
    pub fn to_hex(self) -> String {
        let [r, g, b, a] = self.0.to_srgba_unmultiplied();
        if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('#');
        if !s.is_ascii() {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
        match s.len() {
            6 => Some(Hex(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?))),
            8 => Some(Hex(Color32::from_rgba_unmultiplied(
                byte(0)?,
                byte(2)?,
                byte(4)?,
                byte(6)?,
            ))),
            _ => None,
        }
    }
}

impl Serialize for Hex {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Hex::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid color {s:?}")))
    }
}

impl From<Hex> for Color32 {
    fn from(h: Hex) -> Self {
        h.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Theme {
    pub name: String,
    /// Window / app background.
    pub bg: Hex,
    /// Sidebars, header, status bar.
    pub panel: Hex,
    /// Hovered / raised surfaces (buttons, list hover).
    pub surface: Hex,
    /// Active / selected surfaces (active tab, selected list row).
    pub surface_active: Hex,
    pub border: Hex,
    pub text: Hex,
    pub text_dim: Hex,
    pub text_faint: Hex,
    pub accent: Hex,
    pub selection: Hex,
    pub error: Hex,
    pub warning: Hex,
    pub success: Hex,
    pub info: Hex,
    // Terminal
    pub term_bg: Hex,
    pub term_fg: Hex,
    pub term_cursor: Hex,
    pub term_selection: Hex,
    /// ANSI 0-15: black red green yellow blue magenta cyan white, then brights.
    pub ansi: [Hex; 16],
    // Background image
    pub background_image: Option<PathBuf>,
    /// 0.0..=1.0 opacity of the background image.
    pub background_opacity: f32,
    /// Blur radius in pixels applied when loading the image.
    pub background_blur: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Theme::oled()
    }
}

impl Theme {
    /// Default: pure black, white text, muted terminal colors.
    pub fn oled() -> Self {
        Theme {
            name: "OLED".into(),
            bg: Hex::rgb(0, 0, 0),
            panel: Hex::rgb(0, 0, 0),
            surface: Hex::rgb(18, 18, 18),
            surface_active: Hex::rgb(30, 30, 30),
            border: Hex::rgb(28, 28, 28),
            text: Hex::rgb(236, 236, 236),
            text_dim: Hex::rgb(140, 140, 140),
            text_faint: Hex::rgb(78, 78, 78),
            accent: Hex::rgb(255, 255, 255),
            selection: Hex::rgb(52, 52, 52),
            error: Hex::rgb(230, 105, 105),
            warning: Hex::rgb(215, 190, 120),
            success: Hex::rgb(140, 200, 140),
            info: Hex::rgb(150, 180, 215),
            term_bg: Hex::rgb(0, 0, 0),
            term_fg: Hex::rgb(230, 230, 230),
            term_cursor: Hex::rgb(255, 255, 255),
            term_selection: Hex::rgb(60, 60, 60),
            ansi: [
                Hex::rgb(0, 0, 0),
                Hex::rgb(215, 95, 95),
                Hex::rgb(135, 175, 135),
                Hex::rgb(215, 200, 135),
                Hex::rgb(135, 165, 205),
                Hex::rgb(175, 145, 205),
                Hex::rgb(135, 195, 195),
                Hex::rgb(200, 200, 200),
                Hex::rgb(100, 100, 100),
                Hex::rgb(240, 120, 120),
                Hex::rgb(160, 210, 160),
                Hex::rgb(235, 220, 160),
                Hex::rgb(160, 190, 230),
                Hex::rgb(200, 170, 230),
                Hex::rgb(160, 220, 220),
                Hex::rgb(255, 255, 255),
            ],
            background_image: None,
            background_opacity: 0.25,
            background_blur: 0.0,
        }
    }

    /// Strict monochrome: even the terminal palette is grayscale.
    pub fn oled_mono() -> Self {
        let g = Hex::rgb;
        Theme {
            name: "OLED Mono".into(),
            error: g(255, 255, 255),
            warning: g(200, 200, 200),
            success: g(200, 200, 200),
            info: g(200, 200, 200),
            ansi: [
                g(0, 0, 0),
                g(190, 190, 190),
                g(170, 170, 170),
                g(210, 210, 210),
                g(150, 150, 150),
                g(180, 180, 180),
                g(160, 160, 160),
                g(210, 210, 210),
                g(96, 96, 96),
                g(235, 235, 235),
                g(220, 220, 220),
                g(245, 245, 245),
                g(205, 205, 205),
                g(225, 225, 225),
                g(215, 215, 215),
                g(255, 255, 255),
            ],
            ..Theme::oled()
        }
    }

    /// Bundled presets. The first entry is the default.
    pub fn presets() -> Vec<Theme> {
        vec![Theme::oled(), Theme::oled_mono()]
    }

    /// Background fill for panes. Translucent when a background image is set so
    /// the image shows through.
    pub fn pane_fill(&self, base: Hex) -> Color32 {
        if self.background_image.is_some() {
            let [r, g, b, _] = base.0.to_srgba_unmultiplied();
            let a = ((1.0 - self.background_opacity.clamp(0.0, 1.0)) * 255.0) as u8;
            Color32::from_rgba_unmultiplied(r, g, b, a)
        } else {
            base.0
        }
    }

    /// Apply this theme to egui's global style.
    pub fn apply(&self, ctx: &egui::Context) {
        use egui::{Stroke, Visuals};
        let mut v = Visuals::dark();
        let c = |h: Hex| h.0;
        v.dark_mode = true;
        v.override_text_color = Some(c(self.text));
        v.panel_fill = c(self.panel);
        v.window_fill = c(self.panel);
        v.extreme_bg_color = c(self.bg);
        v.faint_bg_color = c(self.surface);
        v.window_stroke = Stroke::new(1.0, c(self.border));
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow::NONE;
        v.hyperlink_color = c(self.text);
        v.error_fg_color = c(self.error);
        v.warn_fg_color = c(self.warning);
        v.selection.bg_fill = c(self.selection);
        v.selection.stroke = Stroke::new(1.0, c(self.accent));
        v.text_cursor.stroke = Stroke::new(2.0, c(self.accent));

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = c(self.panel);
        w.noninteractive.weak_bg_fill = c(self.panel);
        w.noninteractive.bg_stroke = Stroke::new(1.0, c(self.border));
        w.noninteractive.fg_stroke = Stroke::new(1.0, c(self.text_dim));

        w.inactive.bg_fill = c(self.surface);
        w.inactive.weak_bg_fill = c(self.bg);
        w.inactive.bg_stroke = Stroke::new(1.0, c(self.border));
        w.inactive.fg_stroke = Stroke::new(1.0, c(self.text));

        w.hovered.bg_fill = c(self.surface_active);
        w.hovered.weak_bg_fill = c(self.surface);
        w.hovered.bg_stroke = Stroke::new(1.0, c(self.text_faint));
        w.hovered.fg_stroke = Stroke::new(1.5, c(self.accent));

        w.active.bg_fill = c(self.surface_active);
        w.active.weak_bg_fill = c(self.surface_active);
        w.active.bg_stroke = Stroke::new(1.0, c(self.text_dim));
        w.active.fg_stroke = Stroke::new(2.0, c(self.accent));

        w.open.bg_fill = c(self.surface);
        w.open.weak_bg_fill = c(self.surface);
        w.open.bg_stroke = Stroke::new(1.0, c(self.border));
        w.open.fg_stroke = Stroke::new(1.0, c(self.text));

        for wv in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            wv.corner_radius = 4.into();
            wv.expansion = 0.0;
        }
        v.window_corner_radius = 8.into();
        v.menu_corner_radius = 6.into();

        ctx.set_visuals_of(egui::Theme::Dark, v.clone());
        ctx.set_visuals_of(egui::Theme::Light, v);
        ctx.set_theme(egui::ThemePreference::Dark);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() {
        for s in ["#000000", "#ffffff", "#12abef", "#12abef80"] {
            assert_eq!(Hex::parse(s).unwrap().to_hex(), s);
        }
        assert!(Hex::parse("#12345").is_none());
        assert!(Hex::parse("zzzzzz").is_none());
        assert!(Hex::parse("#ééé").is_none());
    }

    #[test]
    fn oled_is_true_black() {
        let t = Theme::oled();
        assert_eq!(t.bg.0, Color32::BLACK);
        assert_eq!(t.panel.0, Color32::BLACK);
        assert_eq!(t.term_bg.0, Color32::BLACK);
    }

    #[test]
    fn theme_toml_roundtrip() {
        let t = Theme::oled_mono();
        let s = toml::to_string(&t).unwrap();
        let back: Theme = toml::from_str(&s).unwrap();
        assert_eq!(t, back);
    }
}
