//! Grid rendering. A frame is rendered in three steps:
//! 1. [`snapshot`] copies the visible cells (with resolved colors and
//!    selection/search overlays) while the terminal is locked;
//! 2. [`build`] turns the snapshot into a [`DrawList`] (pure, testable): merged
//!    background runs, one text `LayoutJob` per row with every glyph on its exact
//!    cell, separately placed wide/odd glyphs, builtin box-drawing geometry,
//!    decorations and the cursor;
//! 3. [`paint`] lays out the jobs and emits egui shapes (two meshes + galleys).

use super::blocks::marker_id;
use super::boxdraw::{builtin_prims, is_builtin, Prim};
use super::colors::{cell_colors, lookup, resolve, to_color32, Palette};
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Flags, Hyperlink};
use alacritty_terminal::term::search::Match;
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::{CursorShape, NamedColor};
use egui::text::{ByteIndex, LayoutJob, LayoutSection, TextFormat};
use egui::{pos2, Color32, FontId, Pos2, Rect, Shape, Stroke, Vec2};
use std::collections::HashMap;
use std::sync::Arc;

/// Overlay bits stored per snapshot cell.
pub const OV_SELECTED: u8 = 1;
pub const OV_MATCH: u8 = 2;
pub const OV_FOCUSED_MATCH: u8 = 4;
pub const OV_LINK: u8 = 8;

/// One visible cell with final colors.
#[derive(Clone, Debug)]
pub struct SnapCell {
    pub c: char,
    pub fg: Color32,
    pub bg: Color32,
    pub default_bg: bool,
    pub flags: Flags,
    /// Explicit underline color (SGR 58).
    pub underline: Option<Color32>,
    /// `OV_*` bits.
    pub overlay: u8,
    /// Combining characters attached to the cell.
    pub zerowidth: Option<String>,
    pub hyperlink: Option<Hyperlink>,
}

impl Default for SnapCell {
    fn default() -> Self {
        SnapCell {
            c: ' ',
            fg: Color32::WHITE,
            bg: Color32::BLACK,
            default_bg: true,
            flags: Flags::empty(),
            underline: None,
            overlay: 0,
            zerowidth: None,
            hyperlink: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapCursor {
    pub line: usize,
    pub col: usize,
    pub shape: CursorShape,
    /// The cursor sits on a double-width character.
    pub wide: bool,
    pub blinking: bool,
}

/// Copy of the visible part of the terminal.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<SnapCell>,
    /// Row continues on the next row (soft wrap).
    pub wrapped: Vec<bool>,
    /// Prompt marker (block id) per row.
    pub markers: Vec<Option<u32>>,
    pub cursor: Option<SnapCursor>,
    pub display_offset: usize,
    pub history_size: usize,
    /// Default background (theme or OSC 11 override).
    pub bg: Color32,
    pub cursor_color: Color32,
}

impl Snapshot {
    pub fn cell(&self, line: usize, col: usize) -> Option<&SnapCell> {
        if col >= self.cols {
            return None;
        }
        self.cells.get(line * self.cols + col)
    }

    pub fn cell_mut(&mut self, line: usize, col: usize) -> Option<&mut SnapCell> {
        if col >= self.cols {
            return None;
        }
        self.cells.get_mut(line * self.cols + col)
    }

    /// Text of the logical (soft-wrapped) line containing viewport row `line`,
    /// plus the (row, col) of every char.
    pub fn logical_line(&self, line: usize) -> (String, Vec<(usize, usize)>) {
        let mut first = line.min(self.rows.saturating_sub(1));
        while first > 0 && self.wrapped.get(first - 1).copied().unwrap_or(false) {
            first -= 1;
        }
        let mut last = first;
        while last + 1 < self.rows && self.wrapped.get(last).copied().unwrap_or(false) {
            last += 1;
        }
        let mut text = String::new();
        let mut map = Vec::new();
        for row in first..=last.max(line) {
            for col in 0..self.cols {
                let Some(cell) = self.cell(row, col) else { continue };
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(cell.c);
                map.push((row, col));
                if let Some(zw) = &cell.zerowidth {
                    for ch in zw.chars() {
                        text.push(ch);
                        map.push((row, col));
                    }
                }
            }
        }
        (text, map)
    }
}

/// Mark the cells covered by `m` with `bit`.
fn mark_match(snap: &mut Snapshot, m: &Match, bit: u8) {
    let (start, end) = (*m.start(), *m.end());
    let offset = snap.display_offset as i32;
    for l in start.line.0..=end.line.0 {
        let v = l + offset;
        if v < 0 || v as usize >= snap.rows {
            continue;
        }
        let c0 = if l == start.line.0 { start.column.0 } else { 0 };
        let c1 = if l == end.line.0 { end.column.0 } else { snap.cols.saturating_sub(1) };
        for c in c0..=c1.min(snap.cols.saturating_sub(1)) {
            if let Some(cell) = snap.cell_mut(v as usize, c) {
                cell.overlay |= bit;
            }
        }
    }
}

/// Copy the visible grid. Must be called with the terminal locked; keep it fast.
pub fn snapshot<T: EventListener>(
    term: &Term<T>,
    palette: &Palette,
    matches: &[Match],
    focused_match: Option<&Match>,
) -> Snapshot {
    let grid = term.grid();
    let cols = term.columns();
    let rows = term.screen_lines();
    let offset = grid.display_offset();
    let overrides = term.colors();
    let content = term.renderable_content();
    let selection = content.selection;

    let mut cells = Vec::with_capacity(cols * rows);
    let mut wrapped = Vec::with_capacity(rows);
    let mut markers = Vec::with_capacity(rows);
    for v in 0..rows {
        let line = Line(v as i32 - offset as i32);
        let row = &grid[line];
        let mut marker = None;
        for c in 0..cols {
            let cell = &row[Column(c)];
            let colors = cell_colors(cell.fg, cell.bg, cell.flags, overrides, palette);
            let id = marker_id(cell);
            if marker.is_none() {
                marker = id;
            }
            let point = Point::new(line, Column(c));
            let selected = selection.is_some_and(|s| {
                s.contains(point) || (cell.flags.contains(Flags::WIDE_CHAR) && s.contains(Point::new(line, Column(c + 1))))
            });
            let underline = if id.is_some() {
                None
            } else {
                cell.underline_color().map(|u| to_color32(resolve(u, overrides, palette)))
            };
            cells.push(SnapCell {
                c: cell.c,
                fg: colors.fg,
                bg: colors.bg,
                default_bg: colors.default_bg,
                flags: cell.flags,
                underline,
                overlay: if selected { OV_SELECTED } else { 0 },
                zerowidth: cell.zerowidth().filter(|z| !z.is_empty()).map(|z| z.iter().collect()),
                hyperlink: cell.hyperlink(),
            });
        }
        wrapped.push(row[Column(cols - 1)].flags.contains(Flags::WRAPLINE));
        markers.push(marker);
    }

    let cursor = {
        let rc = content.cursor;
        let v = rc.point.line.0 + offset as i32;
        (rc.shape != CursorShape::Hidden && v >= 0 && (v as usize) < rows && rc.point.column.0 < cols).then(|| {
            let wide = grid[rc.point].flags.contains(Flags::WIDE_CHAR);
            SnapCursor {
                line: v as usize,
                col: rc.point.column.0,
                shape: rc.shape,
                wide,
                blinking: term.cursor_style().blinking,
            }
        })
    };

    let mut snap = Snapshot {
        cols,
        rows,
        cells,
        wrapped,
        markers,
        cursor,
        display_offset: offset,
        history_size: term.history_size(),
        bg: to_color32(lookup(NamedColor::Background as usize, overrides, palette)),
        cursor_color: to_color32(lookup(NamedColor::Cursor as usize, overrides, palette)),
    };
    for m in matches {
        mark_match(&mut snap, m, OV_MATCH);
    }
    if let Some(m) = focused_match {
        mark_match(&mut snap, m, OV_FOCUSED_MATCH);
    }
    snap
}

/// Cell geometry and font.
#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    pub cell: Vec2,
    pub font: FontId,
    /// Natural row height of the font.
    pub font_height: f32,
    pub ascent: f32,
    pub ppp: f32,
}

impl Metrics {
    fn snap(&self, v: f32) -> f32 {
        (v * self.ppp).round() / self.ppp
    }
    fn px(&self) -> f32 {
        1.0 / self.ppp
    }
    /// Vertical offset of text within a cell.
    pub fn text_dy(&self) -> f32 {
        self.snap((self.cell.y - self.font_height) / 2.0)
    }
    /// Decoration line thickness.
    fn line_w(&self) -> f32 {
        self.snap(self.font.size / 14.0).max(self.px())
    }
}

/// Colors that don't come from cells.
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub selection: Color32,
    pub search_match: Color32,
    pub search_focused: Color32,
    pub separator: Color32,
    pub gutter_ok: Color32,
    pub gutter_error: Color32,
}

/// How to draw the cursor this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorDraw {
    /// Pane focused (solid cursor) vs not (hollow block).
    pub focused: bool,
    /// Blink phase allows drawing.
    pub blink_on: bool,
}

/// A glyph placed by itself (wide, non-uniform or combining).
#[derive(Clone, Debug, PartialEq)]
pub struct Single {
    /// The cell span the glyph occupies.
    pub rect: Rect,
    pub text: String,
    pub color: Color32,
    pub italic: bool,
    pub bold: bool,
}

/// Geometry in the foreground layer (after text).
#[derive(Clone, Debug, PartialEq)]
pub enum FgShape {
    Polyline { points: Vec<Pos2>, width: f32, color: Color32 },
    Triangle { points: [Pos2; 3], color: Color32 },
}

/// Everything to paint for one frame of the grid.
#[derive(Default, Debug)]
pub struct DrawList {
    /// Backgrounds, highlights and the block cursor, in paint order.
    pub back: Vec<(Rect, Color32)>,
    /// Text rows: top-left position and job.
    pub rows: Vec<(Pos2, LayoutJob)>,
    /// Bold text rows, painted twice with a 1px offset (faux bold).
    pub bold_rows: Vec<(Pos2, LayoutJob)>,
    pub singles: Vec<Single>,
    /// Builtin glyph rects, decorations and the non-block cursor.
    pub front: Vec<(Rect, Color32)>,
    pub shapes: Vec<FgShape>,
}

/// Emit runs of equal keys over `0..n`: `emit(start, end_exclusive, key)`.
fn runs<K: PartialEq + Copy>(n: usize, key: impl Fn(usize) -> Option<K>, mut emit: impl FnMut(usize, usize, K)) {
    let mut cur: Option<(usize, K)> = None;
    for i in 0..n {
        let k = key(i);
        match (cur, k) {
            (Some((_, ck)), Some(nk)) if ck == nk => {}
            _ => {
                if let Some((s, ck)) = cur {
                    emit(s, i, ck);
                }
                cur = k.map(|k| (i, k));
            }
        }
    }
    if let Some((s, ck)) = cur {
        emit(s, n, ck);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Underline {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

fn underline_kind(flags: Flags) -> Option<Underline> {
    if flags.contains(Flags::UNDERCURL) {
        Some(Underline::Curly)
    } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
        Some(Underline::Double)
    } else if flags.contains(Flags::DOTTED_UNDERLINE) {
        Some(Underline::Dotted)
    } else if flags.contains(Flags::DASHED_UNDERLINE) {
        Some(Underline::Dashed)
    } else if flags.contains(Flags::UNDERLINE) {
        Some(Underline::Single)
    } else {
        None
    }
}

/// Should this cell's glyph be drawn at all?
fn has_glyph(cell: &SnapCell) -> bool {
    !(cell.c == ' ' || cell.c == '\t' || cell.c == '\0')
        && !cell.flags.intersects(Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

/// Per-frame inputs of [`build`] besides the snapshot.
pub struct FrameInfo<'a> {
    /// Top-left of cell (0, 0).
    pub origin: Pos2,
    pub style: &'a Style,
    pub cursor: CursorDraw,
    /// Exit statuses of the blocks visible in the snapshot.
    pub statuses: &'a HashMap<u32, Option<i32>>,
    /// Block the rows above the first visible prompt belong to.
    pub block_above: Option<u32>,
}

/// Build the draw list. `uniform(c)` must say whether the font draws `c` with
/// exactly one cell of advance (so it can go into the row job).
pub fn build(snap: &Snapshot, m: &Metrics, frame: &FrameInfo, uniform: &mut dyn FnMut(char) -> bool) -> DrawList {
    let FrameInfo { origin, style, cursor, statuses, block_above } = *frame;
    let mut out = DrawList::default();
    let cw = m.cell.x;
    let ch = m.cell.y;
    let x_at = |col: usize| m.snap(origin.x + col as f32 * cw);
    let row_top = |row: usize| origin.y + row as f32 * ch;
    let text_dy = m.text_dy();
    let lw = m.line_w();

    // Cursor geometry.
    let cur = snap.cursor.filter(|_| cursor.blink_on || !cursor.focused);
    let block_cursor = cur.filter(|c| cursor.focused && c.shape == CursorShape::Block);
    let cursor_rect = |c: &SnapCursor| {
        let w = if c.wide { 2 } else { 1 };
        Rect::from_min_max(pos2(x_at(c.col), row_top(c.line)), pos2(x_at(c.col + w), row_top(c.line) + ch))
    };
    let cursor_text_color = |cell: &SnapCell| if cell.default_bg { snap.bg } else { cell.bg };
    let is_block_cursor_cell = |row: usize, col: usize| block_cursor.is_some_and(|c| c.line == row && c.col == col);

    for row in 0..snap.rows {
        let y0 = row_top(row);
        let y1 = y0 + ch;
        let cell = |col: usize| snap.cell(row, col);

        // Backgrounds.
        runs(snap.cols, |c| cell(c).filter(|x| !x.default_bg).map(|x| x.bg), |a, b, color| {
            out.back.push((Rect::from_min_max(pos2(x_at(a), y0), pos2(x_at(b), y1)), color));
        });
        // Search highlights, then selection on top.
        runs(
            snap.cols,
            |c| {
                cell(c).and_then(|x| {
                    if x.overlay & OV_FOCUSED_MATCH != 0 {
                        Some(style.search_focused)
                    } else if x.overlay & OV_MATCH != 0 {
                        Some(style.search_match)
                    } else {
                        None
                    }
                })
            },
            |a, b, color| out.back.push((Rect::from_min_max(pos2(x_at(a), y0), pos2(x_at(b), y1)), color)),
        );
        runs(
            snap.cols,
            |c| cell(c).filter(|x| x.overlay & OV_SELECTED != 0).map(|_| ()),
            |a, b, ()| out.back.push((Rect::from_min_max(pos2(x_at(a), y0), pos2(x_at(b), y1)), style.selection)),
        );

        // Text.
        let mut job = RowJob::new(m.font.clone());
        let mut bold_job = RowJob::new(m.font.clone());
        for col in 0..snap.cols {
            let Some(c) = cell(col) else { continue };
            let inverted = is_block_cursor_cell(row, col) || c.overlay & OV_FOCUSED_MATCH != 0;
            let color = if inverted { cursor_text_color(c) } else { c.fg };
            if !has_glyph(c) {
                job.space();
                bold_job.space();
                continue;
            }
            let bold = c.flags.contains(Flags::BOLD);
            let italic = c.flags.contains(Flags::ITALIC);
            if is_builtin(c.c) {
                let span = Rect::from_min_max(pos2(x_at(col), y0), pos2(x_at(col + 1), y1));
                for p in builtin_prims(c.c, span, m.ppp).unwrap_or_default() {
                    match p {
                        Prim::Rect { rect, alpha } => out.front.push((rect, color.gamma_multiply(alpha))),
                        Prim::Polyline { points, width } => out.shapes.push(FgShape::Polyline { points, width, color }),
                        Prim::Triangle { points } => out.shapes.push(FgShape::Triangle { points, color }),
                    }
                }
                job.space();
                bold_job.space();
                continue;
            }
            let wide = c.flags.contains(Flags::WIDE_CHAR);
            if wide || c.zerowidth.is_some() || !uniform(c.c) {
                let w = if wide { 2 } else { 1 };
                let mut text = c.c.to_string();
                if let Some(zw) = &c.zerowidth {
                    text.push_str(zw);
                }
                out.singles.push(Single {
                    rect: Rect::from_min_max(pos2(x_at(col), y0 + text_dy), pos2(x_at(col + w), y0 + text_dy + m.font_height)),
                    text,
                    color,
                    italic,
                    bold,
                });
                job.space();
                bold_job.space();
                continue;
            }
            job.push(c.c, color, italic);
            if bold {
                bold_job.push(c.c, color, italic);
            } else {
                bold_job.space();
            }
        }
        let pos = pos2(x_at(0), m.snap(y0 + text_dy));
        if let Some(j) = job.finish() {
            out.rows.push((pos, j));
        }
        if let Some(j) = bold_job.finish() {
            out.bold_rows.push((pos, j));
        }

        // Decorations.
        let base = y0 + text_dy + m.ascent;
        let ul_y = m.snap(base + lw).min(y1 - lw);
        runs(
            snap.cols,
            |c| {
                cell(c).and_then(|x| {
                    if x.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                        return None;
                    }
                    let color = x.underline.unwrap_or(x.fg);
                    match underline_kind(x.flags) {
                        Some(k) => Some((k, color)),
                        None if x.overlay & OV_LINK != 0 => Some((Underline::Single, x.fg)),
                        None => None,
                    }
                })
            },
            |a, b, (kind, color)| underline(&mut out, kind, color, x_at(a), x_at(b), ul_y, y1, lw, cw, m),
        );
        let strike_y = m.snap(y0 + text_dy + m.ascent * 0.62);
        runs(
            snap.cols,
            |c| cell(c).filter(|x| x.flags.contains(Flags::STRIKEOUT)).map(|x| x.fg),
            |a, b, color| out.front.push((Rect::from_min_max(pos2(x_at(a), strike_y), pos2(x_at(b), strike_y + lw)), color)),
        );
    }

    // Block cursor goes under the text; other shapes over it.
    if let Some(c) = cur {
        let r = cursor_rect(&c);
        let color = snap.cursor_color;
        let t = m.snap((cw * 0.12).max(1.0)).max(m.px());
        if !cursor.focused || c.shape == CursorShape::HollowBlock {
            let px = m.px();
            out.front.push((Rect::from_min_max(r.min, pos2(r.max.x, r.min.y + px)), color));
            out.front.push((Rect::from_min_max(pos2(r.min.x, r.max.y - px), r.max), color));
            out.front.push((Rect::from_min_max(r.min, pos2(r.min.x + px, r.max.y)), color));
            out.front.push((Rect::from_min_max(pos2(r.max.x - px, r.min.y), r.max), color));
        } else {
            match c.shape {
                CursorShape::Block => out.back.push((r, color)),
                CursorShape::Beam => out.front.push((Rect::from_min_max(r.min, pos2(r.min.x + t, r.max.y)), color)),
                CursorShape::Underline => out.front.push((Rect::from_min_max(pos2(r.min.x, r.max.y - t), r.max), color)),
                CursorShape::HollowBlock | CursorShape::Hidden => {}
            }
        }
    }

    // Command blocks: separator above each prompt and a gutter mark per block.
    let gutter_x = origin.x - 5.0;
    let grid_right = x_at(snap.cols);
    let mut current = block_above;
    let mut seg_start = 0usize;
    let flush = |out: &mut DrawList, id: Option<u32>, a: usize, b: usize| {
        if let Some(id) = id {
            if b > a {
                let failed = matches!(statuses.get(&id), Some(Some(code)) if *code != 0);
                let color = if failed { style.gutter_error } else { style.gutter_ok };
                let r = Rect::from_min_max(pos2(m.snap(gutter_x), row_top(a) + 2.0), pos2(m.snap(gutter_x) + 2.0, row_top(b) - 2.0));
                if r.height() > 0.0 {
                    out.back.push((r, color));
                }
            }
        }
    };
    for (row, marker) in snap.markers.iter().enumerate() {
        if let Some(id) = marker {
            flush(&mut out, current, seg_start, row);
            current = Some(*id);
            seg_start = row;
            if row > 0 || snap.display_offset < snap.history_size {
                let y = m.snap(row_top(row));
                out.back.push((Rect::from_min_max(pos2(origin.x, y), pos2(grid_right, y + m.px())), style.separator));
            }
        }
    }
    // The last block ends at the cursor / last written row, not the viewport.
    let last_content = (0..snap.rows)
        .rev()
        .find(|r| (0..snap.cols).any(|c| snap.cell(*r, c).is_some_and(|x| has_glyph(x) || !x.default_bg)))
        .map_or(0, |r| r + 1);
    let cursor_end = snap.cursor.map_or(0, |c| c.line + 1);
    let end = last_content.max(cursor_end).clamp(seg_start + 1, snap.rows.max(seg_start + 1));
    flush(&mut out, current, seg_start, end.min(snap.rows));
    out
}

#[allow(clippy::too_many_arguments)]
fn underline(out: &mut DrawList, kind: Underline, color: Color32, x0: f32, x1: f32, y: f32, row_bottom: f32, lw: f32, cw: f32, m: &Metrics) {
    let rect = |y: f32| Rect::from_min_max(pos2(x0, y), pos2(x1, y + lw));
    match kind {
        Underline::Single => out.front.push((rect(y), color)),
        Underline::Double => {
            let y2 = (y + 2.0 * lw).min(row_bottom - lw);
            let y1 = (y2 - 2.0 * lw).min(y);
            out.front.push((rect(y1), color));
            out.front.push((rect(y2), color));
        }
        Underline::Dotted | Underline::Dashed => {
            let (on, off) = if kind == Underline::Dotted { (lw, lw) } else { (lw * 3.0, lw * 2.0) };
            let mut x = x0;
            while x < x1 {
                let e = (x + on).min(x1);
                out.front.push((Rect::from_min_max(pos2(x, y), pos2(e, y + lw)), color));
                x += on + off;
            }
        }
        Underline::Curly => {
            let amp = lw.max(1.0);
            let yc = (y + lw / 2.0).min(row_bottom - amp);
            let period = cw.max(4.0);
            let steps = (((x1 - x0) / period) * 8.0).ceil().max(1.0) as usize;
            let points = (0..=steps)
                .map(|i| {
                    let x = x0 + (x1 - x0) * i as f32 / steps as f32;
                    let phase = (x - x0) / period * std::f32::consts::TAU;
                    pos2(x, yc + amp * phase.sin())
                })
                .collect();
            out.shapes.push(FgShape::Polyline { points, width: lw, color });
        }
    }
    let _ = m;
}

/// Incrementally built text job for one row: one char per column, spaces for
/// cells drawn elsewhere, sections merged by style.
struct RowJob {
    font: FontId,
    text: String,
    /// Section starts (byte offset) and styles.
    starts: Vec<(usize, Color32, bool)>,
    /// Byte length of the text up to the last real glyph (trailing spaces trimmed).
    used: usize,
}

impl RowJob {
    fn new(font: FontId) -> Self {
        RowJob { font, text: String::new(), starts: Vec::new(), used: 0 }
    }

    fn space(&mut self) {
        self.text.push(' ');
    }

    fn push(&mut self, c: char, color: Color32, italic: bool) {
        if self.starts.last().is_none_or(|(_, col, it)| (*col, *it) != (color, italic)) {
            // The first section also covers leading spaces.
            let start = if self.starts.is_empty() { 0 } else { self.text.len() };
            self.starts.push((start, color, italic));
        }
        self.text.push(c);
        self.used = self.text.len();
    }

    fn finish(mut self) -> Option<LayoutJob> {
        if self.used == 0 {
            return None;
        }
        self.text.truncate(self.used);
        // Each section runs until the next one starts (spaces between styled
        // runs are absorbed by the previous section).
        let ends = self.starts.iter().skip(1).map(|s| s.0).chain(std::iter::once(self.used));
        let sections = self
            .starts
            .iter()
            .zip(ends)
            .map(|(&(start, color, italics), end)| LayoutSection {
                leading_space: 0.0,
                wrap_indent: 0.0,
                byte_range: ByteIndex(start)..ByteIndex(end),
                format: TextFormat { font_id: self.font.clone(), color, italics, ..Default::default() },
            })
            .collect();
        Some(LayoutJob { text: self.text, sections, break_on_newline: false, ..Default::default() })
    }
}

/// Per-character advance cache for the current font.
#[derive(Default)]
pub struct GlyphWidths {
    key: Option<(u32, u32)>,
    cell_w: f32,
    map: HashMap<char, f32>,
}

impl GlyphWidths {
    /// Make sure widths of all chars in `snap` are known (one fonts lock).
    pub fn prepare(&mut self, ctx: &egui::Context, font: &FontId, cell_w: f32, snap: &Snapshot) {
        let key = (font.size.to_bits(), ctx.pixels_per_point().to_bits());
        if self.key != Some(key) || self.cell_w != cell_w {
            self.key = Some(key);
            self.cell_w = cell_w;
            self.map.clear();
        }
        let missing: Vec<char> = {
            let mut v: Vec<char> = snap
                .cells
                .iter()
                .filter(|c| has_glyph(c) && !is_builtin(c.c) && !self.map.contains_key(&c.c))
                .map(|c| c.c)
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        if !missing.is_empty() {
            let widths: Vec<(char, f32)> =
                ctx.fonts_mut(|f| missing.iter().map(|c| (*c, f.glyph_width(font, *c))).collect());
            self.map.extend(widths);
        }
    }

    /// Forget cached widths (e.g. after the font set changed).
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Does `c` advance exactly one cell?
    pub fn uniform(&self, c: char) -> bool {
        self.map.get(&c).is_some_and(|w| (w - self.cell_w).abs() <= self.cell_w * 0.02)
    }
}

/// Lay out text and paint the draw list.
pub fn paint(painter: &egui::Painter, list: DrawList, m: &Metrics) {
    let ctx = painter.ctx().clone();
    let mut back = egui::Mesh::default();
    for (r, c) in &list.back {
        if r.is_positive() {
            back.add_colored_rect(*r, *c);
        }
    }
    painter.add(Shape::mesh(back));

    // Layout every job under one fonts lock, then paint (painting needs the
    // context lock too, so it must happen outside).
    type Laid = (Pos2, Arc<egui::Galley>);
    type LaidSingle = (Single, Arc<egui::Galley>);
    let (rows, bold_rows, singles): (Vec<Laid>, Vec<Laid>, Vec<LaidSingle>) = ctx.fonts_mut(|f| {
        let rows = list.rows.into_iter().map(|(p, j)| (p, f.layout_job(j))).collect();
        let bold = list.bold_rows.into_iter().map(|(p, j)| (p, f.layout_job(j))).collect();
        let singles = list
            .singles
            .into_iter()
            .map(|s| {
                let job = LayoutJob::single_section(
                    s.text.clone(),
                    TextFormat { font_id: m.font.clone(), color: s.color, italics: s.italic, ..Default::default() },
                );
                let g = f.layout_job(job);
                (s, g)
            })
            .collect();
        (rows, bold, singles)
    });
    let bold_dx = m.px();
    for (p, g) in rows {
        painter.galley(p, g, Color32::PLACEHOLDER);
    }
    for (p, g) in bold_rows {
        painter.galley(p + egui::vec2(bold_dx, 0.0), g, Color32::PLACEHOLDER);
    }
    for (s, g) in singles {
        let w = g.size().x;
        let x = if w < s.rect.width() { s.rect.left() + (s.rect.width() - w) / 2.0 } else { s.rect.left() };
        let pos = pos2(m.snap(x), s.rect.top());
        if s.bold {
            painter.galley(pos + egui::vec2(bold_dx, 0.0), g.clone(), Color32::PLACEHOLDER);
        }
        painter.galley(pos, g, Color32::PLACEHOLDER);
    }

    let mut front = egui::Mesh::default();
    for (r, c) in &list.front {
        if r.is_positive() {
            front.add_colored_rect(*r, *c);
        }
    }
    painter.add(Shape::mesh(front));
    for s in list.shapes {
        match s {
            FgShape::Polyline { points, width, color } => {
                painter.add(Shape::line(points, Stroke::new(width, color)));
            }
            FgShape::Triangle { points, color } => {
                painter.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::colors::Palette;
    use crate::theme::Theme;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::Side;
    use alacritty_terminal::selection::{Selection, SelectionType};
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    struct Size(usize, usize);
    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    fn term(text: &str, cols: usize, rows: usize) -> Term<VoidListener> {
        let mut t = Term::new(Config::default(), &Size(cols, rows), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut t, text.as_bytes());
        t
    }

    fn metrics() -> Metrics {
        Metrics {
            cell: egui::vec2(8.0, 16.0),
            font: FontId::monospace(13.0),
            font_height: 15.0,
            ascent: 11.0,
            ppp: 1.0,
        }
    }

    fn style() -> Style {
        Style {
            selection: Color32::from_gray(60),
            search_match: Color32::YELLOW,
            search_focused: Color32::RED,
            separator: Color32::from_gray(28),
            gutter_ok: Color32::from_gray(80),
            gutter_error: Color32::RED,
        }
    }

    fn draw(snap: &Snapshot) -> DrawList {
        let mut ascii_uniform = |c: char| c.is_ascii();
        let statuses = HashMap::new();
        let style = style();
        let frame = FrameInfo {
            origin: pos2(10.0, 20.0),
            style: &style,
            cursor: CursorDraw { focused: true, blink_on: true },
            statuses: &statuses,
            block_above: None,
        };
        build(snap, &metrics(), &frame, &mut ascii_uniform)
    }

    fn pal() -> Palette {
        Palette::from_theme(&Theme::oled())
    }

    #[test]
    fn snapshot_colors_and_cursor() {
        let t = term("a\x1b[31mb\x1b[44mc\x1b[0m", 10, 3);
        let s = snapshot(&t, &pal(), &[], None);
        assert_eq!((s.cols, s.rows, s.cells.len()), (10, 3, 30));
        let theme = Theme::oled();
        assert_eq!(s.cell(0, 1).unwrap().fg, theme.ansi[1].0);
        assert!(s.cell(0, 1).unwrap().default_bg);
        assert_eq!(s.cell(0, 2).unwrap().bg, theme.ansi[4].0);
        assert!(!s.cell(0, 2).unwrap().default_bg);
        let c = s.cursor.unwrap();
        assert_eq!((c.line, c.col, c.shape), (0, 3, CursorShape::Block));
        assert_eq!(s.bg, theme.term_bg.0);
    }

    #[test]
    fn hidden_cursor_and_overrides() {
        let t = term("\x1b[?25l\x1b]11;rgb:10/20/30\x07", 10, 3);
        let s = snapshot(&t, &pal(), &[], None);
        assert!(s.cursor.is_none());
        assert_eq!(s.bg, Color32::from_rgb(0x10, 0x20, 0x30));
    }

    #[test]
    fn row_job_keeps_every_glyph_on_its_cell() {
        // Mixed ASCII, a wide char, a box-drawing char and a combining mark.
        let t = term("ab日c─e\u{301}x", 20, 2);
        let s = snapshot(&t, &pal(), &[], None);
        let d = draw(&s);
        assert_eq!(d.rows.len(), 1);
        let (pos, job) = &d.rows[0];
        assert_eq!(*pos, pos2(10.0, 20.0 + metrics().text_dy()));
        // One char per column up to the last uniform glyph: "ab" + 2 spaces
        // (wide) + "c" + space (box) + space (combining cell) + "x".
        assert_eq!(job.text, "ab  c  x");
        assert_eq!(job.text.chars().nth(7), Some('x'));
        // The wide char and the combining sequence are placed individually.
        assert_eq!(d.singles.len(), 2);
        assert_eq!(d.singles[0].text, "日");
        assert_eq!(d.singles[0].rect.left(), 10.0 + 2.0 * 8.0);
        assert_eq!(d.singles[0].rect.width(), 16.0);
        assert_eq!(d.singles[1].text, "e\u{301}");
        assert_eq!(d.singles[1].rect.left(), 10.0 + 6.0 * 8.0);
        // Box drawing is geometry in its own cell.
        let union = d.front.iter().map(|(r, _)| *r).fold(Rect::NOTHING, |a, b| a.union(b));
        assert_eq!((union.left(), union.right()), (10.0 + 5.0 * 8.0, 10.0 + 6.0 * 8.0));
    }

    #[test]
    fn sections_cover_text_and_merge_by_style() {
        let t = term("\x1b[31mab \x1b[32mcd\x1b[0m  e", 20, 1);
        let s = snapshot(&t, &pal(), &[], None);
        let d = draw(&s);
        let job = &d.rows[0].1;
        assert_eq!(job.text, "ab cd  e");
        let ranges: Vec<_> = job.sections.iter().map(|s| s.byte_range.start.0..s.byte_range.end.0).collect();
        assert_eq!(ranges, vec![0..3, 3..7, 7..8]);
        assert_eq!(ranges.last().unwrap().end, job.text.len());
    }

    #[test]
    fn backgrounds_merge_into_runs() {
        let t = term("\x1b[44mabc\x1b[0md\x1b[41mef", 10, 1);
        let s = snapshot(&t, &pal(), &[], None);
        let d = draw(&s);
        let theme = Theme::oled();
        let blue: Vec<_> = d.back.iter().filter(|(_, c)| *c == theme.ansi[4].0).collect();
        assert_eq!(blue.len(), 1);
        assert_eq!((blue[0].0.left(), blue[0].0.right()), (10.0, 34.0));
        assert_eq!(d.back.iter().filter(|(_, c)| *c == theme.ansi[1].0).count(), 1);
    }

    #[test]
    fn selection_search_and_decorations() {
        let mut t = term("\x1b[4mund\x1b[24m \x1b[9mst\x1b[0m \x1b[4:3mcu\x1b[0m hello", 30, 2);
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        t.selection = Some(sel);
        let m: Match = Point::new(Line(0), Column(13))..=Point::new(Line(0), Column(17));
        let s = snapshot(&t, &pal(), std::slice::from_ref(&m), Some(&m));
        assert_eq!(s.cell(0, 0).unwrap().overlay & OV_SELECTED, OV_SELECTED);
        assert_eq!(s.cell(0, 2).unwrap().overlay & OV_SELECTED, 0);
        assert_eq!(s.cell(0, 13).unwrap().overlay & (OV_MATCH | OV_FOCUSED_MATCH), OV_MATCH | OV_FOCUSED_MATCH);
        let d = draw(&s);
        assert!(d.back.iter().any(|(r, c)| *c == style().selection && r.width() == 16.0));
        assert!(d.back.iter().any(|(r, c)| *c == style().search_focused && r.width() == 40.0));
        // Underline (3 cells), strikeout (2 cells) and a curly underline shape.
        assert!(d.front.iter().any(|(r, _)| r.width() == 24.0 && r.left() == 10.0));
        assert!(d.front.iter().any(|(r, _)| r.width() == 16.0 && r.left() == 10.0 + 4.0 * 8.0));
        assert!(d.shapes.iter().any(|s| matches!(s, FgShape::Polyline { .. })));
    }

    #[test]
    fn cursor_shapes() {
        let t = term("ab", 10, 2);
        let s = snapshot(&t, &pal(), &[], None);
        let cur_color = s.cursor_color;
        let mut uni = |c: char| c.is_ascii();
        let statuses = HashMap::new();
        let st = style();
        let mut d = |focused, blink_on| {
            let frame = FrameInfo {
                origin: pos2(0.0, 0.0),
                style: &st,
                cursor: CursorDraw { focused, blink_on },
                statuses: &statuses,
                block_above: None,
            };
            build(&s, &metrics(), &frame, &mut uni)
        };
        let focused = d(true, true);
        assert!(focused.back.iter().any(|(r, c)| *c == cur_color && r.left() == 16.0 && r.width() == 8.0));
        let blink_off = d(true, false);
        assert!(!blink_off.back.iter().chain(&blink_off.front).any(|(_, c)| *c == cur_color));
        // Unfocused: hollow outline, always visible.
        let hollow = d(false, false);
        assert_eq!(hollow.front.iter().filter(|(_, c)| *c == cur_color).count(), 4);
    }

    #[test]
    fn block_cursor_inverts_its_glyph() {
        let t = term("ab\x1b[D", 10, 1);
        let s = snapshot(&t, &pal(), &[], None);
        let d = draw(&s);
        let job = &d.rows[0].1;
        let b_section = job.sections.iter().find(|sec| sec.byte_range.start.0 <= 1 && 1 < sec.byte_range.end.0).unwrap();
        assert_eq!(b_section.format.color, s.bg);
    }

    #[test]
    fn logical_lines_join_wrapped_rows() {
        let t = term("https://example.com/abc", 10, 4);
        let s = snapshot(&t, &pal(), &[], None);
        let (text, map) = s.logical_line(1);
        assert_eq!(text.trim_end(), "https://example.com/abc");
        assert_eq!(map[10], (1, 0));
        let wide = term("日本", 10, 1);
        let s = snapshot(&wide, &pal(), &[], None);
        let (text, map) = s.logical_line(0);
        assert!(text.starts_with("日本"));
        assert_eq!(map[1], (0, 2));
    }

    #[test]
    fn block_gutters_and_separators() {
        let mut s = snapshot(&term("", 10, 6), &pal(), &[], None);
        s.markers[1] = Some(7);
        s.markers[4] = Some(8);
        let mut statuses = HashMap::new();
        statuses.insert(7, Some(1));
        statuses.insert(8, Some(0));
        let mut uni = |c: char| c.is_ascii();
        let st = style();
        let frame = FrameInfo {
            origin: pos2(10.0, 0.0),
            style: &st,
            cursor: CursorDraw { focused: false, blink_on: false },
            statuses: &statuses,
            block_above: Some(6),
        };
        let d = build(&s, &metrics(), &frame, &mut uni);
        let seps = d.back.iter().filter(|(_, c)| *c == style().separator).count();
        assert_eq!(seps, 2);
        let errs: Vec<_> = d.back.iter().filter(|(_, c)| *c == style().gutter_error).collect();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].0.top(), 16.0 + 2.0);
        assert_eq!(errs[0].0.bottom(), 64.0 - 2.0);
        // Block 6 (above the viewport, unknown status) and block 8 (exit 0).
        assert_eq!(d.back.iter().filter(|(_, c)| *c == style().gutter_ok).count(), 2);
    }

    /// Feed PTY output through one long-lived processor, like the reader thread.
    fn feed(t: &mut Term<VoidListener>, p: &mut Processor<StdSyncHandler>, s: &str) {
        p.advance(t, s.as_bytes());
    }

    /// Cell-sized rects painted in `color` (block cursors and inverse cells).
    fn blocks(d: &DrawList, color: Color32) -> Vec<Rect> {
        let m = metrics();
        d.back
            .iter()
            .chain(&d.front)
            .filter(|(r, c)| *c == color && r.width() == m.cell.x && r.height() == m.cell.y)
            .map(|(r, _)| *r)
            .collect()
    }

    /// Top-left of cell `(row, col)` with the `draw` origin.
    fn cell_pos(row: usize, col: usize) -> Pos2 {
        pos2(10.0 + col as f32 * 8.0, 20.0 + row as f32 * 16.0)
    }

    #[test]
    fn hidden_cursor_is_not_drawn_where_the_redraw_left_it() {
        let mut t = Term::new(Config::default(), &Size(20, 10), VoidListener);
        let mut p = Processor::<StdSyncHandler>::new();
        // Hide, then draw in the middle of the screen: the cursor sits there hidden.
        feed(&mut t, &mut p, "\x1b[?25l\x1b[5;3Hmiddle");
        let s = snapshot(&t, &pal(), &[], None);
        assert!(s.cursor.is_none());
        assert!(blocks(&draw(&s), s.cursor_color).is_empty());
        // Park at the input line and show: exactly one cursor, at the bottom.
        feed(&mut t, &mut p, "\x1b[10;4H\x1b[?25h");
        let s = snapshot(&t, &pal(), &[], None);
        let c = s.cursor.unwrap();
        assert_eq!((c.line, c.col), (9, 3));
        assert_eq!(blocks(&draw(&s), s.cursor_color), vec![Rect::from_min_size(cell_pos(9, 3), metrics().cell)]);
    }

    #[test]
    fn synchronized_update_is_drawn_only_when_complete() {
        let mut t = Term::new(Config::default(), &Size(20, 10), VoidListener);
        let mut p = Processor::<StdSyncHandler>::new();
        feed(&mut t, &mut p, "\x1b[10;3H");
        // A redraw split over several reads: hide, paint mid screen, park, show.
        feed(&mut t, &mut p, "\x1b[?2026h\x1b[?25l\x1b[5;1Hmid");
        let s = snapshot(&t, &pal(), &[], None);
        let c = s.cursor.unwrap();
        assert_eq!((c.line, c.col), (9, 2), "mid-update frames show the previous state");
        assert_eq!(s.cell(4, 0).unwrap().c, ' ');
        feed(&mut t, &mut p, "\x1b[10;6H\x1b[?25h\x1b[?2026l");
        let s = snapshot(&t, &pal(), &[], None);
        let c = s.cursor.unwrap();
        assert_eq!((c.line, c.col), (9, 5));
        assert_eq!(s.cell(4, 0).unwrap().c, 'm');
        // An update that leaves the cursor hidden draws none at all.
        feed(&mut t, &mut p, "\x1b[?2026h\x1b[?25l\x1b[5;9H\x1b[?2026l");
        assert!(snapshot(&t, &pal(), &[], None).cursor.is_none());
    }

    #[test]
    fn expired_synchronized_update_is_flushed() {
        let mut t = Term::new(Config::default(), &Size(20, 10), VoidListener);
        let mut p = Processor::<StdSyncHandler>::new();
        feed(&mut t, &mut p, "\x1b[?2026h\x1b[?25l\x1b[5;1Hmid");
        assert!(p.sync_timeout().sync_timeout().is_some());
        // What `TerminalPane::check_sync_timeout` does once the deadline passes.
        p.stop_sync(&mut t);
        assert!(p.sync_timeout().sync_timeout().is_none());
        let s = snapshot(&t, &pal(), &[], None);
        assert_eq!(s.cell(4, 0).unwrap().c, 'm');
        assert!(s.cursor.is_none());
    }

    #[test]
    fn cursor_follows_the_scrollback_offset() {
        let mut t = Term::new(Config::default(), &Size(20, 10), VoidListener);
        let mut p = Processor::<StdSyncHandler>::new();
        feed(&mut t, &mut p, &"line\r\n".repeat(30));
        feed(&mut t, &mut p, "\x1b[6;2H");
        t.scroll_display(alacritty_terminal::grid::Scroll::Delta(3));
        let c = snapshot(&t, &pal(), &[], None).cursor.unwrap();
        assert_eq!((c.line, c.col), (8, 1));
        t.scroll_display(alacritty_terminal::grid::Scroll::Delta(2));
        assert!(snapshot(&t, &pal(), &[], None).cursor.is_none(), "scrolled below the viewport");
    }

    #[test]
    fn tui_fake_cursor_is_the_only_block() {
        // A TUI that hides the real cursor, draws a reverse-video fake one in
        // its input line and leaves the real one parked mid screen.
        let mut t = Term::new(Config::default(), &Size(20, 10), VoidListener);
        let mut p = Processor::<StdSyncHandler>::new();
        feed(&mut t, &mut p, "\x1b[?25l\x1b[?2026h\x1b[3;1Hout\x1b[10;1H> \x1b[7m \x1b[27m\x1b[5;10H\x1b[?2026l");
        let s = snapshot(&t, &pal(), &[], None);
        assert!(s.cursor.is_none());
        let fake = s.cell(9, 2).unwrap();
        assert!(!fake.default_bg);
        assert_eq!(blocks(&draw(&s), fake.bg), vec![Rect::from_min_size(cell_pos(9, 2), metrics().cell)]);
    }

    #[test]
    fn runs_helper() {
        let keys = [Some(1), Some(1), None, Some(2), Some(2), Some(1)];
        let mut out = Vec::new();
        runs(keys.len(), |i| keys[i], |a, b, k| out.push((a, b, k)));
        assert_eq!(out, vec![(0, 2, 1), (3, 5, 2), (5, 6, 1)]);
    }
}
