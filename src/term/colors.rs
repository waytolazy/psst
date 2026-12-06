//! Terminal color palette: maps the app [`Theme`] onto alacritty's 269-entry
//! color table and resolves per-cell colors (dim, inverse, hidden, OSC 4/10/11
//! overrides).

use crate::theme::Theme;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::{Colors, COUNT};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use egui::Color32;

/// Factor applied to colors rendered with the DIM (faint) attribute.
const DIM_FACTOR: f32 = 0.66;

/// The full color table used by the terminal (indices follow alacritty:
/// 0-15 ANSI, 16-231 color cube, 232-255 gray ramp, 256 fg, 257 bg, 258 cursor,
/// 259-266 dim ANSI, 267 bright fg, 268 dim fg).
#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    colors: [Rgb; COUNT],
}

impl Palette {
    /// Build the palette for `theme`.
    pub fn from_theme(theme: &Theme) -> Self {
        let mut colors = [Rgb::default(); COUNT];
        for (i, c) in theme.ansi.iter().enumerate() {
            colors[i] = to_rgb(c.0);
        }
        for (i, slot) in colors.iter_mut().enumerate().take(256).skip(16) {
            *slot = indexed_256(i as u8).unwrap_or_default();
        }
        let fg = to_rgb(theme.term_fg.0);
        colors[NamedColor::Foreground as usize] = fg;
        colors[NamedColor::Background as usize] = to_rgb(theme.term_bg.0);
        colors[NamedColor::Cursor as usize] = to_rgb(theme.term_cursor.0);
        for i in 0..8 {
            colors[NamedColor::DimBlack as usize + i] = dim(colors[i]);
        }
        colors[NamedColor::BrightForeground as usize] = fg;
        colors[NamedColor::DimForeground as usize] = dim(fg);
        Palette { colors }
    }

    /// Color at `index` (clamped into range).
    pub fn get(&self, index: usize) -> Rgb {
        self.colors[index.min(COUNT - 1)]
    }
}

/// The xterm 256-color table for indices 16..=255 (cube + gray ramp).
/// Returns `None` for the 16 theme-defined colors.
pub fn indexed_256(i: u8) -> Option<Rgb> {
    match i {
        0..=15 => None,
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Some(Rgb { r: level(i / 36), g: level((i / 6) % 6), b: level(i % 6) })
        }
        232..=255 => {
            let v = 8 + 10 * (i - 232);
            Some(Rgb { r: v, g: v, b: v })
        }
    }
}

pub fn to_rgb(c: Color32) -> Rgb {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    Rgb { r, g, b }
}

pub fn to_color32(c: Rgb) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

/// Darken a color for the DIM attribute.
pub fn dim(c: Rgb) -> Rgb {
    let f = |v: u8| (v as f32 * DIM_FACTOR).round() as u8;
    Rgb { r: f(c.r), g: f(c.g), b: f(c.b) }
}

/// Look up a palette index, honoring runtime overrides (OSC 4/10/11/12).
pub fn lookup(index: usize, overrides: &Colors, palette: &Palette) -> Rgb {
    overrides[index.min(COUNT - 1)].unwrap_or_else(|| palette.get(index))
}

/// Resolve a cell color to RGB.
pub fn resolve(color: Color, overrides: &Colors, palette: &Palette) -> Rgb {
    match color {
        Color::Named(n) => lookup(n as usize, overrides, palette),
        Color::Indexed(i) => lookup(i as usize, overrides, palette),
        Color::Spec(rgb) => rgb,
    }
}

/// Final colors of a cell after applying its attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellColors {
    pub fg: Color32,
    pub bg: Color32,
    /// The background is the terminal default (no rect needs to be painted).
    pub default_bg: bool,
}

/// Compute the colors of a cell: DIM darkens the foreground, INVERSE swaps
/// foreground and background, HIDDEN paints the text in the background color.
/// Bold text keeps its color (no bold-as-bright).
pub fn cell_colors(fg: Color, bg: Color, flags: Flags, overrides: &Colors, palette: &Palette) -> CellColors {
    let mut fg_rgb = if flags.contains(Flags::DIM) {
        match fg {
            Color::Named(n) => {
                let dimmed = n.to_dim();
                if dimmed == n {
                    dim(lookup(n as usize, overrides, palette))
                } else {
                    lookup(dimmed as usize, overrides, palette)
                }
            }
            other => dim(resolve(other, overrides, palette)),
        }
    } else {
        resolve(fg, overrides, palette)
    };
    let mut bg_rgb = resolve(bg, overrides, palette);
    let mut default_bg = bg == Color::Named(NamedColor::Background);
    if flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut fg_rgb, &mut bg_rgb);
        default_bg = false;
    }
    if flags.contains(Flags::HIDDEN) {
        fg_rgb = bg_rgb;
    }
    CellColors { fg: to_color32(fg_rgb), bg: to_color32(bg_rgb), default_bg }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pal() -> Palette {
        Palette::from_theme(&Theme::oled())
    }

    #[test]
    fn cube_and_gray_ramp() {
        assert_eq!(indexed_256(3), None);
        assert_eq!(indexed_256(16), Some(Rgb { r: 0, g: 0, b: 0 }));
        assert_eq!(indexed_256(196), Some(Rgb { r: 255, g: 0, b: 0 }));
        assert_eq!(indexed_256(21), Some(Rgb { r: 0, g: 0, b: 255 }));
        assert_eq!(indexed_256(231), Some(Rgb { r: 255, g: 255, b: 255 }));
        assert_eq!(indexed_256(67), Some(Rgb { r: 95, g: 135, b: 175 }));
        assert_eq!(indexed_256(232), Some(Rgb { r: 8, g: 8, b: 8 }));
        assert_eq!(indexed_256(255), Some(Rgb { r: 238, g: 238, b: 238 }));
    }

    #[test]
    fn palette_uses_theme() {
        let t = Theme::oled();
        let p = pal();
        assert_eq!(to_color32(p.get(1)), t.ansi[1].0);
        assert_eq!(to_color32(p.get(15)), t.ansi[15].0);
        assert_eq!(to_color32(p.get(NamedColor::Foreground as usize)), t.term_fg.0);
        assert_eq!(to_color32(p.get(NamedColor::Background as usize)), t.term_bg.0);
        assert_eq!(p.get(NamedColor::DimRed as usize), dim(p.get(1)));
        assert_eq!(p.get(9999), p.get(COUNT - 1));
    }

    #[test]
    fn named_indexed_truecolor() {
        let p = pal();
        let o = Colors::default();
        let t = Theme::oled();
        let c = |fg| cell_colors(fg, Color::Named(NamedColor::Background), Flags::empty(), &o, &p);
        assert_eq!(c(Color::Named(NamedColor::Green)).fg, t.ansi[2].0);
        assert_eq!(c(Color::Indexed(2)).fg, t.ansi[2].0);
        assert_eq!(c(Color::Indexed(196)).fg, Color32::from_rgb(255, 0, 0));
        assert_eq!(c(Color::Spec(Rgb { r: 1, g: 2, b: 3 })).fg, Color32::from_rgb(1, 2, 3));
        assert!(c(Color::Indexed(2)).default_bg);
    }

    #[test]
    fn overrides_win() {
        let p = pal();
        let mut o = Colors::default();
        o[1] = Some(Rgb { r: 9, g: 9, b: 9 });
        let cc = cell_colors(Color::Indexed(1), Color::Named(NamedColor::Background), Flags::empty(), &o, &p);
        assert_eq!(cc.fg, Color32::from_rgb(9, 9, 9));
    }

    #[test]
    fn attributes() {
        let p = pal();
        let o = Colors::default();
        let t = Theme::oled();
        let fg = Color::Named(NamedColor::Red);
        let bg = Color::Named(NamedColor::Background);

        let inv = cell_colors(fg, bg, Flags::INVERSE, &o, &p);
        assert_eq!(inv.fg, t.term_bg.0);
        assert_eq!(inv.bg, t.ansi[1].0);
        assert!(!inv.default_bg);

        let hidden = cell_colors(fg, Color::Indexed(4), Flags::HIDDEN, &o, &p);
        assert_eq!(hidden.fg, hidden.bg);

        let dimmed = cell_colors(fg, bg, Flags::DIM, &o, &p);
        assert_eq!(dimmed.fg, to_color32(dim(to_rgb(t.ansi[1].0))));
        let dim_true = cell_colors(Color::Spec(Rgb { r: 100, g: 200, b: 0 }), bg, Flags::DIM, &o, &p);
        assert_eq!(dim_true.fg, Color32::from_rgb(66, 132, 0));

        // Bold keeps the same color (no bold-as-bright).
        let bold = cell_colors(fg, bg, Flags::BOLD, &o, &p);
        assert_eq!(bold.fg, t.ansi[1].0);
    }
}
