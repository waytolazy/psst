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
    /// Opaque color from a `0xRRGGBB` literal.
    pub const fn from_u32(rgb: u32) -> Self {
        Hex::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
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
    /// `false` for light themes: egui's light widget visuals are used as the base.
    pub dark: bool,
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
            dark: true,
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

    /// Near-black neutral grays: a softer take on OLED for LCD panels.
    pub fn graphite() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Graphite".into(),
            bg: h(0x0b0b0b),
            panel: h(0x0f0f0f),
            surface: h(0x1a1a1a),
            surface_active: h(0x262626),
            border: h(0x232323),
            text: h(0xe4e4e4),
            text_dim: h(0x9a9a9a),
            text_faint: h(0x5c5c5c),
            accent: h(0xf2f2f2),
            selection: h(0x3a3a3a),
            term_bg: h(0x0b0b0b),
            term_fg: h(0xdcdcdc),
            term_cursor: h(0xf2f2f2),
            term_selection: h(0x3d3d3d),
            ansi: palette([
                0x1a1a1a, 0xd76f6f, 0x8fb78f, 0xd7c387, 0x87a5cd, 0xaf91cd, 0x87c3c3, 0xc8c8c8,
                0x6a6a6a, 0xf08a8a, 0xa8d6a8, 0xebdca0, 0xa0bee6, 0xc8aae6, 0xa0dcdc, 0xffffff,
            ]),
            ..Theme::oled()
        }
    }

    /// A clean light theme: white paper, ink-black text, restrained colors.
    pub fn paper() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Paper".into(),
            dark: false,
            bg: h(0xffffff),
            panel: h(0xf7f7f5),
            surface: h(0xededea),
            surface_active: h(0xe1e1dd),
            border: h(0xdcdcd8),
            text: h(0x1a1a1a),
            text_dim: h(0x5f5f5c),
            text_faint: h(0xa3a39f),
            accent: h(0x111111),
            selection: h(0xd5dbe6),
            error: h(0xb3261e),
            warning: h(0x8a6100),
            success: h(0x1e7b34),
            info: h(0x1f5fa8),
            term_bg: h(0xffffff),
            term_fg: h(0x1f1f1f),
            term_cursor: h(0x111111),
            term_selection: h(0xd5dbe6),
            ansi: palette([
                0x1a1a1a, 0xb3261e, 0x1e7b34, 0x8a6100, 0x1f5fa8, 0x8b3fa0, 0x0f7b83, 0x6e6e6a,
                0x57575a, 0xd1362d, 0x2a9647, 0xa67700, 0x2f78cf, 0xa655bd, 0x1697a0, 0x8c8c88,
            ]),
            ..Theme::oled()
        }
    }

    /// Kanagawa (wave) by rebelot.
    pub fn kanagawa() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Kanagawa".into(),
            bg: h(0x1f1f28),
            panel: h(0x16161d),
            surface: h(0x2a2a37),
            surface_active: h(0x363646),
            border: h(0x2a2a37),
            text: h(0xdcd7ba),
            text_dim: h(0xa6a69c),
            text_faint: h(0x727169),
            accent: h(0x7e9cd8),
            selection: h(0x2d4f67),
            error: h(0xe82424),
            warning: h(0xff9e3b),
            success: h(0x98bb6c),
            info: h(0x7fb4ca),
            term_bg: h(0x1f1f28),
            term_fg: h(0xdcd7ba),
            term_cursor: h(0xc8c093),
            term_selection: h(0x2d4f67),
            ansi: palette([
                0x16161d, 0xc34043, 0x76946a, 0xc0a36e, 0x7e9cd8, 0x957fb8, 0x6a9589, 0xc8c093,
                0x727169, 0xe82424, 0x98bb6c, 0xe6c384, 0x7fb4ca, 0x938aa9, 0x7aa89f, 0xdcd7ba,
            ]),
            ..Theme::oled()
        }
    }

    /// Catppuccin Mocha.
    pub fn catppuccin_mocha() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Catppuccin Mocha".into(),
            bg: h(0x1e1e2e),
            panel: h(0x181825),
            surface: h(0x313244),
            surface_active: h(0x45475a),
            border: h(0x313244),
            text: h(0xcdd6f4),
            text_dim: h(0xa6adc8),
            text_faint: h(0x6c7086),
            accent: h(0xcba6f7),
            selection: h(0x45475a),
            error: h(0xf38ba8),
            warning: h(0xf9e2af),
            success: h(0xa6e3a1),
            info: h(0x89b4fa),
            term_bg: h(0x1e1e2e),
            term_fg: h(0xcdd6f4),
            term_cursor: h(0xf5e0dc),
            term_selection: h(0x585b70),
            ansi: palette([
                0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
                0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
            ]),
            ..Theme::oled()
        }
    }

    /// Rosé Pine (main variant).
    pub fn rose_pine() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Rosé Pine".into(),
            bg: h(0x191724),
            panel: h(0x1f1d2e),
            surface: h(0x26233a),
            surface_active: h(0x403d52),
            border: h(0x2a273f),
            text: h(0xe0def4),
            text_dim: h(0x908caa),
            text_faint: h(0x6e6a86),
            accent: h(0xebbcba),
            selection: h(0x403d52),
            error: h(0xeb6f92),
            warning: h(0xf6c177),
            success: h(0x9ccfd8),
            info: h(0xc4a7e7),
            term_bg: h(0x191724),
            term_fg: h(0xe0def4),
            term_cursor: h(0xe0def4),
            term_selection: h(0x403d52),
            ansi: palette([
                0x26233a, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
                0x6e6a86, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
            ]),
            ..Theme::oled()
        }
    }

    /// Tokyo Night (night variant) by folke / enkia.
    pub fn tokyo_night() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Tokyo Night".into(),
            bg: h(0x1a1b26),
            panel: h(0x16161e),
            surface: h(0x1f2335),
            surface_active: h(0x292e42),
            border: h(0x24283b),
            text: h(0xc0caf5),
            text_dim: h(0x9aa5ce),
            text_faint: h(0x565f89),
            accent: h(0x7aa2f7),
            selection: h(0x283457),
            error: h(0xf7768e),
            warning: h(0xe0af68),
            success: h(0x9ece6a),
            info: h(0x7dcfff),
            term_bg: h(0x1a1b26),
            term_fg: h(0xc0caf5),
            term_cursor: h(0xc0caf5),
            term_selection: h(0x283457),
            ansi: palette([
                0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
                0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
            ]),
            ..Theme::oled()
        }
    }

    /// Nord by Arctic Ice Studio.
    pub fn nord() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Nord".into(),
            bg: h(0x2e3440),
            panel: h(0x2e3440),
            surface: h(0x3b4252),
            surface_active: h(0x434c5e),
            border: h(0x3b4252),
            text: h(0xd8dee9),
            text_dim: h(0x9da5b4),
            text_faint: h(0x616e88),
            accent: h(0x88c0d0),
            selection: h(0x434c5e),
            error: h(0xbf616a),
            warning: h(0xebcb8b),
            success: h(0xa3be8c),
            info: h(0x81a1c1),
            term_bg: h(0x2e3440),
            term_fg: h(0xd8dee9),
            term_cursor: h(0xd8dee9),
            term_selection: h(0x4c566a),
            ansi: palette([
                0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
            ]),
            ..Theme::oled()
        }
    }

    /// Dracula.
    pub fn dracula() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Dracula".into(),
            bg: h(0x282a36),
            panel: h(0x21222c),
            surface: h(0x343746),
            surface_active: h(0x44475a),
            border: h(0x3a3d4d),
            text: h(0xf8f8f2),
            text_dim: h(0xa9adc1),
            text_faint: h(0x6272a4),
            accent: h(0xbd93f9),
            selection: h(0x44475a),
            error: h(0xff5555),
            warning: h(0xffb86c),
            success: h(0x50fa7b),
            info: h(0x8be9fd),
            term_bg: h(0x282a36),
            term_fg: h(0xf8f8f2),
            term_cursor: h(0xf8f8f2),
            term_selection: h(0x44475a),
            ansi: palette([
                0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
                0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
            ]),
            ..Theme::oled()
        }
    }

    /// Everforest (dark, medium contrast) by sainnhe.
    pub fn everforest() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Everforest".into(),
            bg: h(0x2d353b),
            panel: h(0x232a2e),
            surface: h(0x343f44),
            surface_active: h(0x3d484d),
            border: h(0x3d484d),
            text: h(0xd3c6aa),
            text_dim: h(0x9da9a0),
            text_faint: h(0x7a8478),
            accent: h(0xa7c080),
            selection: h(0x543a48),
            error: h(0xe67e80),
            warning: h(0xdbbc7f),
            success: h(0xa7c080),
            info: h(0x7fbbb3),
            term_bg: h(0x2d353b),
            term_fg: h(0xd3c6aa),
            term_cursor: h(0xd3c6aa),
            term_selection: h(0x543a48),
            // Bright black is grey0 instead of the upstream bg3 so dim output
            // (e.g. shell autosuggestions) stays readable.
            ansi: palette([
                0x475258, 0xe67e80, 0xa7c080, 0xdbbc7f, 0x7fbbb3, 0xd699b6, 0x83c092, 0xd3c6aa,
                0x7a8478, 0xe67e80, 0xa7c080, 0xdbbc7f, 0x7fbbb3, 0xd699b6, 0x83c092, 0xd3c6aa,
            ]),
            ..Theme::oled()
        }
    }

    /// Solarized Dark by Ethan Schoonover.
    pub fn solarized_dark() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "Solarized Dark".into(),
            bg: h(0x002b36),
            panel: h(0x00212b),
            // base02 is the only palette tone light enough to read as "raised"
            // while keeping body text at AA contrast, so hover sits just below it.
            surface: h(0x04303b),
            surface_active: h(0x073642),
            border: h(0x0a3d4a),
            text: h(0x93a1a1),
            text_dim: h(0x657b83),
            text_faint: h(0x586e75),
            accent: h(0x268bd2),
            selection: h(0x073642),
            error: h(0xdc322f),
            warning: h(0xb58900),
            success: h(0x859900),
            info: h(0x2aa198),
            term_bg: h(0x002b36),
            term_fg: h(0x839496),
            term_cursor: h(0x93a1a1),
            term_selection: h(0x073642),
            // The canonical mapping uses base tones for most bright colors
            // (bright black equals the background). Like most modern ports,
            // keep bright black readable and the brights colorful.
            ansi: palette([
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
                0x586e75, 0xcb4b16, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198, 0xfdf6e3,
            ]),
            ..Theme::oled()
        }
    }

    /// GitHub Dark (default) from Primer.
    pub fn github_dark() -> Self {
        let h = Hex::from_u32;
        Theme {
            name: "GitHub Dark".into(),
            bg: h(0x0d1117),
            panel: h(0x010409),
            surface: h(0x161b22),
            surface_active: h(0x21262d),
            border: h(0x30363d),
            text: h(0xe6edf3),
            text_dim: h(0x8b949e),
            text_faint: h(0x6e7681),
            accent: h(0x58a6ff),
            selection: h(0x1e4273),
            error: h(0xf85149),
            warning: h(0xd29922),
            success: h(0x3fb950),
            info: h(0x58a6ff),
            term_bg: h(0x0d1117),
            term_fg: h(0xe6edf3),
            term_cursor: h(0xe6edf3),
            term_selection: h(0x1e4273),
            ansi: palette([
                0x484f58, 0xff7b72, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xb1bac4,
                0x6e7681, 0xffa198, 0x56d364, 0xe3b341, 0x79c0ff, 0xd2a8ff, 0x56d4dd, 0xffffff,
            ]),
            ..Theme::oled()
        }
    }

    /// Bundled presets. The first entry is the default.
    pub fn presets() -> Vec<Theme> {
        vec![
            Theme::oled(),
            Theme::oled_mono(),
            Theme::graphite(),
            Theme::paper(),
            Theme::kanagawa(),
            Theme::catppuccin_mocha(),
            Theme::rose_pine(),
            Theme::tokyo_night(),
            Theme::nord(),
            Theme::dracula(),
            Theme::everforest(),
            Theme::solarized_dark(),
            Theme::github_dark(),
        ]
    }

    /// Parse a theme file. Unlike plain deserialization (where every field is
    /// optional and falls back to OLED), this rejects files that are not
    /// recognizably themes: `bg` and `text` must be present. A file without a
    /// `name` yields an empty name for the caller to fill in.
    pub fn from_toml(src: &str) -> anyhow::Result<Theme> {
        let table: toml::Table = toml::from_str(src)?;
        for key in ["bg", "text"] {
            anyhow::ensure!(table.contains_key(key), "not a theme file: `{key}` is missing");
        }
        let named = table.contains_key("name");
        let mut theme: Theme = table.try_into()?;
        if !named {
            theme.name.clear();
        }
        Ok(theme.sanitized())
    }

    /// Serialize to the TOML format read by [`Theme::from_toml`].
    pub fn to_toml(&self) -> anyhow::Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Trim the name and clamp the background image parameters into range.
    pub fn sanitized(mut self) -> Self {
        let trimmed = self.name.trim();
        if trimmed.len() != self.name.len() {
            self.name = trimmed.to_string();
        }
        let finite_or = |v: f32, default: f32| if v.is_finite() { v } else { default };
        self.background_opacity = finite_or(self.background_opacity, 0.25).clamp(0.0, 1.0);
        self.background_blur = finite_or(self.background_blur, 0.0).clamp(0.0, MAX_BACKGROUND_BLUR);
        self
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
        let mut v = if self.dark { Visuals::dark() } else { Visuals::light() };
        let c = |h: Hex| h.0;
        v.dark_mode = self.dark;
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
            wv.corner_radius = radius::MEDIUM.into();
            wv.expansion = 0.0;
        }
        v.window_corner_radius = radius::XLARGE.into();
        v.menu_corner_radius = radius::LARGE.into();
        v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.75 };

        // Both of egui's style slots get the same visuals and the "dark" slot
        // stays the active one even for light themes. egui keeps a whole
        // `Style` per slot, and the app's fonts and spacing are installed into
        // the active one: switching slots would silently drop them.
        ctx.set_visuals_of(egui::Theme::Dark, v.clone());
        ctx.set_visuals_of(egui::Theme::Light, v);
        ctx.set_theme(egui::ThemePreference::Dark);
    }
}

/// Corner radii. Psst never draws circles: every shape is a rounded square or
/// a rounded rectangle, with its radius taken from this scale.
pub mod radius {
    /// Badges, close buttons, chips.
    pub const SMALL: u8 = 4;
    /// Buttons, inputs, toasts.
    pub const MEDIUM: u8 = 6;
    /// Tabs, menus, the + button.
    pub const LARGE: u8 = 8;
    /// Windows, dialogs, cards.
    pub const XLARGE: u8 = 10;
}

/// Corner radius for a shape `size` points across its short side (markers,
/// scrollbar thumbs): clearly rounded, never a circle or a pill.
pub fn soft_radius(size: f32) -> f32 {
    (size * 0.22).max(1.0)
}

/// Runs `show` with scrollbar-sized corner radii on `ui` and the normal ones
/// inside the scroll area. egui rounds scrollbar handles with the widget
/// radius, which turns them into pills.
fn with_scrollbar_radii<R>(ui: &mut egui::Ui, show: impl FnOnce(&mut egui::Ui, &dyn Fn(&mut egui::Ui)) -> R) -> R {
    let saved = ui.visuals().widgets.clone();
    let radius = soft_radius(ui.spacing().scroll.bar_width);
    let w = &mut ui.visuals_mut().widgets;
    for wv in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        wv.corner_radius = radius.into();
    }
    let restore = |ui: &mut egui::Ui| ui.visuals_mut().widgets = saved.clone();
    let out = show(ui, &restore);
    restore(ui);
    out
}

/// `area.show(ui, add)` with rounded-rectangle scrollbars.
pub fn scroll<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    with_scrollbar_radii(ui, |ui, restore| {
        area.show(ui, |ui| {
            restore(ui);
            add(ui)
        })
    })
}

/// `area.show_viewport(ui, add)` with rounded-rectangle scrollbars.
pub fn scroll_viewport<R>(
    ui: &mut egui::Ui,
    area: egui::ScrollArea,
    add: impl FnOnce(&mut egui::Ui, egui::Rect) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    with_scrollbar_radii(ui, |ui, restore| {
        area.show_viewport(ui, |ui, viewport| {
            restore(ui);
            add(ui, viewport)
        })
    })
}

/// Adds `slider` with a thin, slightly rounded rail and a rounded-rectangle
/// handle. egui rounds both with the widget radius, which turns them into a
/// pill and an oval at slider sizes.
pub fn slider(ui: &mut egui::Ui, slider: egui::Slider<'_>) -> egui::Response {
    const RAIL: f32 = 6.0;
    ui.scope(|ui| {
        ui.spacing_mut().slider_rail_height = RAIL;
        let w = &mut ui.visuals_mut().widgets;
        for wv in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            wv.corner_radius = soft_radius(RAIL).into();
        }
        ui.add(slider)
    })
    .inner
}

/// A filled rounded-square marker (status, attention, dirty, graph node),
/// `size` points wide, centered on `center`.
pub fn marker(painter: &egui::Painter, center: egui::Pos2, size: f32, fill: Color32) {
    let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(size));
    painter.rect_filled(rect, soft_radius(size), fill);
}

/// A rounded-square marker outline, the "off" twin of [`marker`].
pub fn marker_outline(painter: &egui::Painter, center: egui::Pos2, size: f32, fill: Color32, stroke: egui::Stroke) {
    let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(size));
    painter.rect(rect, soft_radius(size), fill, stroke, egui::StrokeKind::Inside);
}

/// A busy indicator: a pulsing rounded square (egui's spinner is a circle).
pub fn busy_marker(ui: &mut egui::Ui, size: f32, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
    let time = ui.input(|i| i.time) as f32;
    let pulse = 0.35 + 0.65 * (0.5 + 0.5 * (time * 5.0).sin());
    marker(ui.painter(), rect.center(), size * 0.75, color.gamma_multiply(pulse));
    ui.ctx().request_repaint();
    resp
}

/// Largest accepted background blur radius, in pixels.
pub const MAX_BACKGROUND_BLUR: f32 = 64.0;

/// Sixteen ANSI colors from `0xRRGGBB` literals.
const fn palette(rgb: [u32; 16]) -> [Hex; 16] {
    let mut out = [Hex::rgb(0, 0, 0); 16];
    let mut i = 0;
    while i < 16 {
        out[i] = Hex::from_u32(rgb[i]);
        i += 1;
    }
    out
}

/// WCAG 2 relative luminance of an (opaque) sRGB color, `0.0..=1.0`.
pub fn relative_luminance(color: Color32) -> f32 {
    let channel = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// WCAG 2 contrast ratio between two colors, `1.0..=21.0`. Body text should
/// reach 4.5 against its background.
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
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

    #[test]
    fn from_u32_matches_rgb() {
        assert_eq!(Hex::from_u32(0x12abef), Hex::rgb(0x12, 0xab, 0xef));
        assert_eq!(Hex::from_u32(0x12abef).to_hex(), "#12abef");
    }

    #[test]
    fn oled_default_is_unchanged() {
        let t = Theme::default();
        assert_eq!(t.name, "OLED");
        assert!(t.dark);
        assert_eq!(t.text, Hex::rgb(236, 236, 236));
        assert_eq!(t.accent, Hex::rgb(255, 255, 255));
        assert_eq!(t.ansi[1], Hex::rgb(215, 95, 95));
        assert_eq!(t.background_image, None);
    }

    #[test]
    fn presets_are_ordered_and_uniquely_named() {
        let presets = Theme::presets();
        let names: Vec<&str> = presets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "OLED",
                "OLED Mono",
                "Graphite",
                "Paper",
                "Kanagawa",
                "Catppuccin Mocha",
                "Rosé Pine",
                "Tokyo Night",
                "Nord",
                "Dracula",
                "Everforest",
                "Solarized Dark",
                "GitHub Dark",
            ]
        );
        let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len());
        assert_eq!(presets[0], Theme::default());
    }

    #[test]
    fn every_preset_roundtrips_through_toml() {
        for t in Theme::presets() {
            let s = t.to_toml().unwrap();
            assert_eq!(Theme::from_toml(&s).unwrap(), t, "{}", t.name);
        }
    }

    #[test]
    fn contrast_ratio_matches_wcag_reference_values() {
        let (black, white) = (Color32::BLACK, Color32::WHITE);
        assert!((contrast_ratio(black, white) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(white, black) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 0.001);
        // #767676 on white is the canonical "just passes AA" gray (4.54:1).
        let gray = Color32::from_rgb(0x76, 0x76, 0x76);
        assert!((contrast_ratio(gray, white) - 4.54).abs() < 0.01);
    }

    #[test]
    fn every_preset_is_readable() {
        for t in Theme::presets() {
            let ratio = |fg: Hex, bg: Hex| contrast_ratio(fg.0, bg.0);
            let n = &t.name;
            assert!(ratio(t.text, t.bg) >= 4.5, "{n}: text on bg {}", ratio(t.text, t.bg));
            assert!(ratio(t.text, t.panel) >= 4.5, "{n}: text on panel");
            assert!(ratio(t.text, t.surface_active) >= 4.5, "{n}: text on active surface");
            assert!(ratio(t.text, t.selection) >= 4.5, "{n}: text on selection");
            assert!(ratio(t.term_fg, t.term_bg) >= 4.5, "{n}: terminal fg on bg");
            assert!(ratio(t.term_fg, t.term_selection) >= 3.0, "{n}: terminal fg on selection");
            assert!(ratio(t.term_cursor, t.term_bg) >= 3.0, "{n}: terminal cursor");
            assert!(ratio(t.text_dim, t.bg) >= 3.0, "{n}: dim text on bg");
            assert!(ratio(t.text_dim, t.panel) >= 3.0, "{n}: dim text on panel");
            for (what, c) in [
                ("accent", t.accent),
                ("error", t.error),
                ("warning", t.warning),
                ("success", t.success),
                ("info", t.info),
            ] {
                assert!(ratio(c, t.bg) >= 3.0, "{n}: {what} on bg {}", ratio(c, t.bg));
            }
        }
    }

    #[test]
    fn light_and_dark_flags_match_backgrounds() {
        for t in Theme::presets() {
            let bg_is_dark = relative_luminance(t.bg.0) < 0.5;
            assert_eq!(t.dark, bg_is_dark, "{}", t.name);
        }
        assert!(!Theme::paper().dark);
    }

    #[test]
    fn missing_dark_flag_defaults_to_dark() {
        let t = Theme::from_toml("name = \"Old\"\nbg = \"#101010\"\ntext = \"#eeeeee\"\n").unwrap();
        assert!(t.dark);
        assert_eq!(t.name, "Old");
        assert_eq!(t.bg, Hex::rgb(16, 16, 16));
        // Unspecified colors fall back to OLED.
        assert_eq!(t.border, Theme::oled().border);
        // But an unnamed theme is not silently called "OLED".
        let unnamed = Theme::from_toml("bg = \"#101010\"\ntext = \"#eeeeee\"\n").unwrap();
        assert_eq!(unnamed.name, "");
    }

    #[test]
    fn from_toml_rejects_non_themes() {
        assert!(Theme::from_toml("").is_err());
        assert!(Theme::from_toml("theme = \"OLED\"\nui_scale = 1.0\n").is_err());
        assert!(Theme::from_toml("this is = = not toml").is_err());
        assert!(Theme::from_toml("bg = \"#000000\"").is_err(), "text missing");
        assert!(Theme::from_toml("bg = \"nope\"\ntext = \"#ffffff\"").is_err(), "bad color");
        assert!(Theme::from_toml("bg = 3\ntext = \"#ffffff\"").is_err(), "wrong type");
        assert!(Theme::from_toml("bg = \"#000\"\ntext = \"#fff\"\nansi = [\"#000000\"]").is_err(), "short ansi");
    }

    #[test]
    fn sanitized_clamps_background_and_trims_name() {
        let t = Theme {
            name: "  Mine \n".into(),
            background_opacity: 7.0,
            background_blur: f32::NAN,
            ..Theme::oled()
        }
        .sanitized();
        assert_eq!(t.name, "Mine");
        assert_eq!(t.background_opacity, 1.0);
        assert_eq!(t.background_blur, 0.0);
        let t = Theme { background_opacity: f32::INFINITY, background_blur: 1e9, ..Theme::oled() }.sanitized();
        assert_eq!(t.background_opacity, 0.25);
        assert_eq!(t.background_blur, MAX_BACKGROUND_BLUR);
    }

    #[test]
    fn markers_are_squares_not_circles() {
        for size in [4.0, 6.0, 7.0, 8.0, 12.0] {
            assert!(soft_radius(size) < size / 2.0 - 0.5, "{size}");
            // Slider radii are stored as whole points.
            assert!(egui::CornerRadius::from(soft_radius(size)).nw as f32 <= size / 2.0 - 0.5, "{size}");
        }
    }

    #[test]
    fn light_theme_applies_light_visuals() {
        let ctx = egui::Context::default();
        // Text styles installed by the app (see `fonts::install`) must survive
        // switching between dark and light themes.
        let small = egui::FontId::proportional(11.0);
        ctx.global_style_mut(|style| {
            style.text_styles.insert(egui::TextStyle::Small, small.clone());
        });
        for theme in [Theme::paper(), Theme::oled(), Theme::paper()] {
            theme.apply(&ctx);
            assert_eq!(ctx.global_style().text_styles[&egui::TextStyle::Small], small, "{}", theme.name);
            assert_eq!(ctx.global_style().visuals.dark_mode, theme.dark);
        }
        Theme::paper().apply(&ctx);
        assert!(!ctx.global_style().visuals.dark_mode);
        assert_eq!(ctx.global_style().visuals.panel_fill, Theme::paper().panel.0);
        Theme::oled().apply(&ctx);
        assert!(ctx.global_style().visuals.dark_mode);
        assert_eq!(ctx.global_style().visuals.panel_fill, Color32::BLACK);
    }
}
