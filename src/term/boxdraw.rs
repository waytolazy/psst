//! Built-in glyphs drawn as geometry instead of font glyphs, so that lines of
//! box-drawing characters (U+2500-257F), block elements (U+2580-259F) and the
//! basic powerline separators join seamlessly across cells, like Alacritty's
//! builtin font.

use egui::{pos2, Pos2, Rect};

/// A primitive in screen coordinates, painted with the cell's foreground color.
#[derive(Clone, Debug, PartialEq)]
pub enum Prim {
    /// Filled rectangle; `alpha` scales the color (shades use < 1).
    Rect { rect: Rect, alpha: f32 },
    /// Stroked open polyline (arcs, diagonals, thin powerline arrows).
    Polyline { points: Vec<Pos2>, width: f32 },
    /// Filled triangle, clockwise.
    Triangle { points: [Pos2; 3] },
}

/// Line weight of one arm of a box-drawing character.
const NONE: u8 = 0;
const LIGHT: u8 = 1;
const HEAVY: u8 = 2;
const DOUBLE: u8 = 3;

/// Arms (up, right, down, left) of the "plain" box-drawing characters.
fn arms(c: char) -> Option<[u8; 4]> {
    const L: u8 = LIGHT;
    const H: u8 = HEAVY;
    const D: u8 = DOUBLE;
    const N: u8 = NONE;
    Some(match c {
        '─' => [N, L, N, L],
        '━' => [N, H, N, H],
        '│' => [L, N, L, N],
        '┃' => [H, N, H, N],
        '┌' => [N, L, L, N],
        '┍' => [N, H, L, N],
        '┎' => [N, L, H, N],
        '┏' => [N, H, H, N],
        '┐' => [N, N, L, L],
        '┑' => [N, N, L, H],
        '┒' => [N, N, H, L],
        '┓' => [N, N, H, H],
        '└' => [L, L, N, N],
        '┕' => [L, H, N, N],
        '┖' => [H, L, N, N],
        '┗' => [H, H, N, N],
        '┘' => [L, N, N, L],
        '┙' => [L, N, N, H],
        '┚' => [H, N, N, L],
        '┛' => [H, N, N, H],
        '├' => [L, L, L, N],
        '┝' => [L, H, L, N],
        '┞' => [H, L, L, N],
        '┟' => [L, L, H, N],
        '┠' => [H, L, H, N],
        '┡' => [H, H, L, N],
        '┢' => [L, H, H, N],
        '┣' => [H, H, H, N],
        '┤' => [L, N, L, L],
        '┥' => [L, N, L, H],
        '┦' => [H, N, L, L],
        '┧' => [L, N, H, L],
        '┨' => [H, N, H, L],
        '┩' => [H, N, L, H],
        '┪' => [L, N, H, H],
        '┫' => [H, N, H, H],
        '┬' => [N, L, L, L],
        '┭' => [N, L, L, H],
        '┮' => [N, H, L, L],
        '┯' => [N, H, L, H],
        '┰' => [N, L, H, L],
        '┱' => [N, L, H, H],
        '┲' => [N, H, H, L],
        '┳' => [N, H, H, H],
        '┴' => [L, L, N, L],
        '┵' => [L, L, N, H],
        '┶' => [L, H, N, L],
        '┷' => [L, H, N, H],
        '┸' => [H, L, N, L],
        '┹' => [H, L, N, H],
        '┺' => [H, H, N, L],
        '┻' => [H, H, N, H],
        '┼' => [L, L, L, L],
        '┽' => [L, L, L, H],
        '┾' => [L, H, L, L],
        '┿' => [L, H, L, H],
        '╀' => [H, L, L, L],
        '╁' => [L, L, H, L],
        '╂' => [H, L, H, L],
        '╃' => [H, L, L, H],
        '╄' => [H, H, L, L],
        '╅' => [L, L, H, H],
        '╆' => [L, H, H, L],
        '╇' => [H, H, L, H],
        '╈' => [L, H, H, H],
        '╉' => [H, L, H, H],
        '╊' => [H, H, H, L],
        '╋' => [H, H, H, H],
        '═' => [N, D, N, D],
        '║' => [D, N, D, N],
        '╒' => [N, D, L, N],
        '╓' => [N, L, D, N],
        '╔' => [N, D, D, N],
        '╕' => [N, N, L, D],
        '╖' => [N, N, D, L],
        '╗' => [N, N, D, D],
        '╘' => [L, D, N, N],
        '╙' => [D, L, N, N],
        '╚' => [D, D, N, N],
        '╛' => [L, N, N, D],
        '╜' => [D, N, N, L],
        '╝' => [D, N, N, D],
        '╞' => [L, D, L, N],
        '╟' => [D, L, D, N],
        '╠' => [D, D, D, N],
        '╡' => [L, N, L, D],
        '╢' => [D, N, D, L],
        '╣' => [D, N, D, D],
        '╤' => [N, D, L, D],
        '╥' => [N, L, D, L],
        '╦' => [N, D, D, D],
        '╧' => [L, D, N, D],
        '╨' => [D, L, N, L],
        '╩' => [D, D, N, D],
        '╪' => [L, D, L, D],
        '╫' => [D, L, D, L],
        '╬' => [D, D, D, D],
        '╴' => [N, N, N, L],
        '╵' => [L, N, N, N],
        '╶' => [N, L, N, N],
        '╷' => [N, N, L, N],
        '╸' => [N, N, N, H],
        '╹' => [H, N, N, N],
        '╺' => [N, H, N, N],
        '╻' => [N, N, H, N],
        '╼' => [N, H, N, L],
        '╽' => [L, N, H, N],
        '╾' => [N, L, N, H],
        '╿' => [H, N, L, N],
        _ => return None,
    })
}

/// Dashed lines: (horizontal, heavy, dash count).
fn dashes(c: char) -> Option<(bool, bool, u8)> {
    Some(match c {
        '┄' => (true, false, 3),
        '┅' => (true, true, 3),
        '┆' => (false, false, 3),
        '┇' => (false, true, 3),
        '┈' => (true, false, 4),
        '┉' => (true, true, 4),
        '┊' => (false, false, 4),
        '┋' => (false, true, 4),
        '╌' => (true, false, 2),
        '╍' => (true, true, 2),
        '╎' => (false, false, 2),
        '╏' => (false, true, 2),
        _ => return None,
    })
}

/// Block elements as unit rects `[x0, y0, x1, y1]` plus an alpha (shades).
fn block_parts(c: char) -> Option<(&'static [[f32; 4]], f32)> {
    const UL: [f32; 4] = [0.0, 0.0, 0.5, 0.5];
    const UR: [f32; 4] = [0.5, 0.0, 1.0, 0.5];
    const LL: [f32; 4] = [0.0, 0.5, 0.5, 1.0];
    const LR: [f32; 4] = [0.5, 0.5, 1.0, 1.0];
    const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    Some(match c {
        '▀' => (&[[0.0, 0.0, 1.0, 0.5]], 1.0),
        '▁' => (&[[0.0, 0.875, 1.0, 1.0]], 1.0),
        '▂' => (&[[0.0, 0.75, 1.0, 1.0]], 1.0),
        '▃' => (&[[0.0, 0.625, 1.0, 1.0]], 1.0),
        '▄' => (&[[0.0, 0.5, 1.0, 1.0]], 1.0),
        '▅' => (&[[0.0, 0.375, 1.0, 1.0]], 1.0),
        '▆' => (&[[0.0, 0.25, 1.0, 1.0]], 1.0),
        '▇' => (&[[0.0, 0.125, 1.0, 1.0]], 1.0),
        '█' => (&[FULL], 1.0),
        '▉' => (&[[0.0, 0.0, 0.875, 1.0]], 1.0),
        '▊' => (&[[0.0, 0.0, 0.75, 1.0]], 1.0),
        '▋' => (&[[0.0, 0.0, 0.625, 1.0]], 1.0),
        '▌' => (&[[0.0, 0.0, 0.5, 1.0]], 1.0),
        '▍' => (&[[0.0, 0.0, 0.375, 1.0]], 1.0),
        '▎' => (&[[0.0, 0.0, 0.25, 1.0]], 1.0),
        '▏' => (&[[0.0, 0.0, 0.125, 1.0]], 1.0),
        '▐' => (&[[0.5, 0.0, 1.0, 1.0]], 1.0),
        '░' => (&[FULL], 0.25),
        '▒' => (&[FULL], 0.5),
        '▓' => (&[FULL], 0.75),
        '▔' => (&[[0.0, 0.0, 1.0, 0.125]], 1.0),
        '▕' => (&[[0.875, 0.0, 1.0, 1.0]], 1.0),
        '▖' => (&[LL], 1.0),
        '▗' => (&[LR], 1.0),
        '▘' => (&[UL], 1.0),
        '▙' => (&[UL, LL, LR], 1.0),
        '▚' => (&[UL, LR], 1.0),
        '▛' => (&[UL, UR, LL], 1.0),
        '▜' => (&[UL, UR, LR], 1.0),
        '▝' => (&[UR], 1.0),
        '▞' => (&[UR, LL], 1.0),
        '▟' => (&[UR, LL, LR], 1.0),
        _ => return None,
    })
}

/// Is `c` drawn by [`builtin_prims`] rather than the font?
pub fn is_builtin(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259F}' | '\u{E0B0}'..='\u{E0B3}')
}

/// Pixel snapping helper.
#[derive(Clone, Copy)]
struct Snap(f32);

impl Snap {
    fn px(self, v: f32) -> f32 {
        (v * self.0).round() / self.0
    }
    /// One physical pixel in points.
    fn one(self) -> f32 {
        1.0 / self.0
    }
}

/// Geometry for a builtin glyph occupying `cell`, or `None` if `c` isn't builtin.
/// `ppp` = pixels per point (for crisp, pixel-aligned lines).
pub fn builtin_prims(c: char, cell: Rect, ppp: f32) -> Option<Vec<Prim>> {
    if !is_builtin(c) {
        return None;
    }
    let s = Snap(ppp.max(0.1));
    let light = s.px(cell.width() / 8.0).max(s.one());
    let heavy = s.px(light * 2.0).max(light + s.one());
    let mut out = Vec::new();

    if let Some((parts, alpha)) = block_parts(c) {
        for p in parts {
            let rect = Rect::from_min_max(
                pos2(s.px(cell.left() + p[0] * cell.width()), s.px(cell.top() + p[1] * cell.height())),
                pos2(s.px(cell.left() + p[2] * cell.width()), s.px(cell.top() + p[3] * cell.height())),
            );
            out.push(Prim::Rect { rect, alpha });
        }
        return Some(out);
    }
    if let Some(a) = arms(c) {
        lines(&mut out, a, cell, light, heavy, s);
        return Some(out);
    }
    if let Some((horizontal, is_heavy, n)) = dashes(c) {
        let t = if is_heavy { heavy } else { light };
        let n = n as f32;
        if horizontal {
            let y = s.px(cell.center().y - t / 2.0);
            let seg = cell.width() / n;
            for i in 0..n as usize {
                let x0 = cell.left() + seg * i as f32 + seg * 0.2;
                let x1 = x0 + seg * 0.6;
                out.push(rect(s.px(x0), y, s.px(x1).max(s.px(x0) + s.one()), y + t));
            }
        } else {
            let x = s.px(cell.center().x - t / 2.0);
            let seg = cell.height() / n;
            for i in 0..n as usize {
                let y0 = cell.top() + seg * i as f32 + seg * 0.2;
                let y1 = y0 + seg * 0.6;
                out.push(rect(x, s.px(y0), x + t, s.px(y1).max(s.px(y0) + s.one())));
            }
        }
        return Some(out);
    }
    let cx = s.px(cell.center().x - light / 2.0) + light / 2.0;
    let cy = s.px(cell.center().y - light / 2.0) + light / 2.0;
    let (l, r, t, b) = (cell.left(), cell.right(), cell.top(), cell.bottom());
    match c {
        // Rounded corners: straight segment + quarter circle + straight segment.
        '╭' | '╮' | '╯' | '╰' => {
            let rad = (cell.width().min(cell.height()) / 2.0).max(1.0);
            // (horizontal edge x, vertical edge y, x direction, y direction)
            let (hx, vy, dx, dy) = match c {
                '╭' => (r, b, 1.0, 1.0),
                '╮' => (l, b, -1.0, 1.0),
                '╯' => (l, t, -1.0, -1.0),
                _ => (r, t, 1.0, -1.0),
            };
            let center = pos2(cx + dx * rad, cy + dy * rad);
            let mut points = vec![pos2(hx, cy)];
            const STEPS: usize = 10;
            for i in 0..=STEPS {
                let a = std::f32::consts::FRAC_PI_2 * i as f32 / STEPS as f32;
                // From the horizontal tangent point to the vertical one.
                points.push(pos2(center.x - dx * rad * a.sin(), center.y - dy * rad * a.cos()));
            }
            points.push(pos2(cx, vy));
            out.push(Prim::Polyline { points, width: light });
        }
        '╱' => out.push(Prim::Polyline { points: vec![pos2(r, t), pos2(l, b)], width: light }),
        '╲' => out.push(Prim::Polyline { points: vec![pos2(l, t), pos2(r, b)], width: light }),
        '╳' => {
            out.push(Prim::Polyline { points: vec![pos2(r, t), pos2(l, b)], width: light });
            out.push(Prim::Polyline { points: vec![pos2(l, t), pos2(r, b)], width: light });
        }
        '\u{E0B0}' => out.push(Prim::Triangle { points: [pos2(l, t), pos2(r, cell.center().y), pos2(l, b)] }),
        '\u{E0B2}' => out.push(Prim::Triangle { points: [pos2(r, t), pos2(r, b), pos2(l, cell.center().y)] }),
        '\u{E0B1}' => out.push(Prim::Polyline {
            points: vec![pos2(l, t), pos2(r, cell.center().y), pos2(l, b)],
            width: light,
        }),
        '\u{E0B3}' => out.push(Prim::Polyline {
            points: vec![pos2(r, t), pos2(l, cell.center().y), pos2(r, b)],
            width: light,
        }),
        _ => return None,
    }
    Some(out)
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Prim {
    Prim::Rect { rect: Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)), alpha: 1.0 }
}

/// Solid (light/heavy/double) box-drawing lines.
fn lines(out: &mut Vec<Prim>, a: [u8; 4], cell: Rect, light: f32, heavy: f32, s: Snap) {
    let [up, right, down, left] = a;
    let (l, r, t, b) = (cell.left(), cell.right(), cell.top(), cell.bottom());
    let thick = |w: u8| if w == HEAVY { heavy } else { light };
    // Start of a centered line of thickness `w` (pixel aligned).
    let start = |center: f32, w: f32| s.px(center - w / 2.0);
    let cx = cell.center().x;
    let cy = cell.center().y;
    // Distance from the center to each line of a double pair.
    let d = light;

    // Thickness of the single (non-double) perpendicular cores.
    let v_single = [up, down].iter().filter(|w| **w == LIGHT || **w == HEAVY).map(|w| thick(*w)).fold(0.0, f32::max);
    let h_single = [left, right].iter().filter(|w| **w == LIGHT || **w == HEAVY).map(|w| thick(*w)).fold(0.0, f32::max);
    let v_double = up == DOUBLE || down == DOUBLE;
    let h_double = left == DOUBLE || right == DOUBLE;

    // Horizontal arms.
    for (w, is_right) in [(right, true), (left, false)] {
        match w {
            NONE => {}
            DOUBLE => {
                for (offset, toward_up) in [(-d, true), (d, false)] {
                    let y0 = start(cy + offset, light);
                    // Where this line meets the vertical structure.
                    let inner = if toward_up { up == DOUBLE } else { down == DOUBLE };
                    let meet = if v_double {
                        if inner { d - light / 2.0 } else { -d - light / 2.0 }
                    } else if v_single > 0.0 {
                        -v_single / 2.0
                    } else {
                        0.0
                    };
                    // `meet` is measured from the center toward the opposite arm.
                    let (x0, x1) = if is_right {
                        (start(cx + meet, 0.0), r)
                    } else {
                        (l, s.px(cx - meet))
                    };
                    out.push(rect(x0, y0, x1.max(x0), y0 + light));
                }
            }
            _ => {
                let tw = thick(w);
                let y0 = start(cy, tw);
                let meet = if v_double {
                    if up == DOUBLE && down == DOUBLE { d - light / 2.0 } else { -d - light / 2.0 }
                } else if v_single > 0.0 {
                    -v_single / 2.0
                } else {
                    -tw / 2.0
                };
                let (x0, x1) = if is_right { (s.px(cx + meet), r) } else { (l, s.px(cx - meet)) };
                out.push(rect(x0, y0, x1.max(x0), y0 + tw));
            }
        }
    }
    // Vertical arms.
    for (w, is_down) in [(down, true), (up, false)] {
        match w {
            NONE => {}
            DOUBLE => {
                for (offset, toward_left) in [(-d, true), (d, false)] {
                    let x0 = start(cx + offset, light);
                    let inner = if toward_left { left == DOUBLE } else { right == DOUBLE };
                    let meet = if h_double {
                        if inner { d - light / 2.0 } else { -d - light / 2.0 }
                    } else if h_single > 0.0 {
                        -h_single / 2.0
                    } else {
                        0.0
                    };
                    let (y0, y1) = if is_down { (start(cy + meet, 0.0), b) } else { (t, s.px(cy - meet)) };
                    out.push(rect(x0, y0, x0 + light, y1.max(y0)));
                }
            }
            _ => {
                let tw = thick(w);
                let x0 = start(cx, tw);
                let meet = if h_double {
                    if left == DOUBLE && right == DOUBLE { d - light / 2.0 } else { -d - light / 2.0 }
                } else if h_single > 0.0 {
                    -h_single / 2.0
                } else {
                    -tw / 2.0
                };
                let (y0, y1) = if is_down { (s.px(cy + meet), b) } else { (t, s.px(cy - meet)) };
                out.push(rect(x0, y0, x0 + tw, y1.max(y0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell() -> Rect {
        Rect::from_min_size(pos2(10.0, 20.0), egui::vec2(8.0, 17.0))
    }

    fn bounds(p: &Prim) -> Rect {
        match p {
            Prim::Rect { rect, .. } => *rect,
            Prim::Polyline { points, .. } => Rect::from_points(points),
            Prim::Triangle { points } => Rect::from_points(points),
        }
    }

    #[test]
    fn builtin_range() {
        assert!(is_builtin('─'));
        assert!(is_builtin('█'));
        assert!(is_builtin('\u{E0B0}'));
        assert!(!is_builtin('a'));
        assert!(!is_builtin('\u{E0A0}'));
        assert!(builtin_prims('a', cell(), 1.0).is_none());
    }

    #[test]
    fn every_builtin_char_stays_inside_its_cell() {
        let c = cell();
        for ch in ('\u{2500}'..='\u{259F}').chain('\u{E0B0}'..='\u{E0B3}') {
            for ppp in [1.0, 1.5, 2.0] {
                let prims = builtin_prims(ch, c, ppp).unwrap_or_else(|| panic!("{ch:?} not drawn"));
                assert!(!prims.is_empty(), "{ch:?} has no geometry");
                for p in &prims {
                    let r = bounds(p);
                    assert!(c.expand(1.0).contains_rect(r), "{ch:?} {r:?} outside {c:?}");
                    if let Prim::Rect { rect, .. } = p {
                        assert!(rect.width() >= 0.0 && rect.height() >= 0.0, "{ch:?} negative rect");
                    }
                }
            }
        }
    }

    #[test]
    fn horizontal_line_spans_full_width() {
        let c = cell();
        let prims = builtin_prims('─', c, 1.0).unwrap();
        let union = prims.iter().map(bounds).fold(Rect::NOTHING, |a, b| a.union(b));
        assert_eq!(union.left(), c.left());
        assert_eq!(union.right(), c.right());
        assert!(union.height() >= 1.0 && union.height() <= 2.0);
        let v = builtin_prims('│', c, 1.0).unwrap();
        let union = v.iter().map(bounds).fold(Rect::NOTHING, |a, b| a.union(b));
        assert_eq!(union.top(), c.top());
        assert_eq!(union.bottom(), c.bottom());
    }

    #[test]
    fn heavy_is_thicker_and_double_has_two_lines() {
        let c = cell();
        let h = |ch| match &builtin_prims(ch, c, 1.0).unwrap()[0] {
            Prim::Rect { rect, .. } => rect.height(),
            _ => 0.0,
        };
        assert!(h('━') > h('─'));
        assert_eq!(builtin_prims('═', c, 1.0).unwrap().len(), 4);
        assert_eq!(builtin_prims('╬', c, 1.0).unwrap().len(), 8);
    }

    #[test]
    fn corners_join() {
        // ┌: the horizontal arm must reach the vertical arm's left edge.
        let c = cell();
        let prims = builtin_prims('┌', c, 1.0).unwrap();
        let (hr, vr) = match (&prims[0], &prims[1]) {
            (Prim::Rect { rect: a, .. }, Prim::Rect { rect: b, .. }) => (*a, *b),
            _ => panic!("expected rects"),
        };
        assert!(hr.left() <= vr.left());
        assert!(vr.top() <= hr.top());
    }

    #[test]
    fn blocks_and_shades() {
        let c = cell();
        let full = builtin_prims('█', c, 1.0).unwrap();
        assert_eq!(full, vec![Prim::Rect { rect: c, alpha: 1.0 }]);
        let half = builtin_prims('▄', c, 2.0).unwrap();
        assert_eq!(bounds(&half[0]).bottom(), c.bottom());
        assert!((bounds(&half[0]).top() - (c.top() + 8.5)).abs() < 0.01);
        match builtin_prims('▒', c, 1.0).unwrap()[0] {
            Prim::Rect { alpha, .. } => assert_eq!(alpha, 0.5),
            _ => panic!(),
        }
        assert_eq!(builtin_prims('▚', c, 1.0).unwrap().len(), 2);
    }
}
