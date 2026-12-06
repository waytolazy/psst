//! Mouse geometry and selection helpers: pixel → cell mapping, multi-click
//! detection and selection construction on top of alacritty's `Selection`.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::Term;
use egui::{Pos2, Vec2};
use std::time::{Duration, Instant};

/// Max delay between clicks of a double/triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

/// A cell in the viewport (0-based) plus which half of it the pointer is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewCell {
    pub line: usize,
    pub col: usize,
    pub side: Side,
}

/// Map a pointer position to the viewport cell under it, clamped to the grid.
pub fn cell_at(pos: Pos2, origin: Pos2, cell: Vec2, cols: usize, rows: usize) -> ViewCell {
    let fx = ((pos.x - origin.x) / cell.x.max(1.0)).max(0.0);
    let fy = ((pos.y - origin.y) / cell.y.max(1.0)).max(0.0);
    let col = (fx.floor() as usize).min(cols.saturating_sub(1));
    let line = (fy.floor() as usize).min(rows.saturating_sub(1));
    let past_end = fx >= cols as f32;
    let side = if past_end || fx.fract() >= 0.5 { Side::Right } else { Side::Left };
    ViewCell { line, col, side }
}

/// Viewport cell → grid point.
pub fn to_point(display_offset: usize, c: ViewCell) -> Point {
    Point::new(Line(c.line as i32 - display_offset as i32), Column(c.col))
}

/// Counts consecutive clicks on the same cell (1 = single, 2 = double, 3 = triple).
#[derive(Debug, Default)]
pub struct ClickTracker {
    last: Option<(Instant, Point)>,
    count: u8,
}

impl ClickTracker {
    pub fn press(&mut self, now: Instant, at: Point) -> u8 {
        let continues = self
            .last
            .is_some_and(|(t, p)| now.saturating_duration_since(t) <= MULTI_CLICK && p == at);
        self.count = if continues && self.count < 3 { self.count + 1 } else { 1 };
        self.last = Some((now, at));
        self.count
    }
}

/// Selection kind for a click count.
pub fn selection_type(clicks: u8) -> SelectionType {
    match clicks {
        2 => SelectionType::Semantic,
        3 => SelectionType::Lines,
        _ => SelectionType::Simple,
    }
}

/// Select the whole buffer (scrollback + screen).
pub fn select_all<T>(term: &mut Term<T>) {
    let start = Point::new(term.topmost_line(), Column(0));
    let end = Point::new(term.bottommost_line(), term.last_column());
    let mut sel = Selection::new(SelectionType::Lines, start, Side::Left);
    sel.update(end, Side::Right);
    term.selection = Some(sel);
}

/// Selected text, `None` when nothing (or only empty space) is selected.
pub fn selected_text<T>(term: &Term<T>) -> Option<String> {
    let sel = term.selection.as_ref()?;
    if sel.is_empty() {
        return None;
    }
    term.selection_to_string().filter(|s| !s.is_empty())
}

/// Lines to auto-scroll while drag-selecting outside the grid vertically
/// (positive = up into history).
pub fn drag_autoscroll(pointer_y: f32, top: f32, bottom: f32, cell_h: f32) -> i32 {
    let h = cell_h.max(1.0);
    if pointer_y < top {
        (((top - pointer_y) / h).ceil() as i32).clamp(1, 10)
    } else if pointer_y > bottom {
        -(((pointer_y - bottom) / h).ceil() as i32).clamp(1, 10)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
    use egui::{pos2, vec2};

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

    fn term_with(text: &str, cols: usize, rows: usize) -> Term<VoidListener> {
        let mut t = Term::new(Config::default(), &Size(cols, rows), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut t, text.as_bytes());
        t
    }

    fn select(t: &mut Term<VoidListener>, ty: SelectionType, a: (i32, usize, Side), b: (i32, usize, Side)) -> Option<String> {
        let mut s = Selection::new(ty, Point::new(Line(a.0), Column(a.1)), a.2);
        s.update(Point::new(Line(b.0), Column(b.1)), b.2);
        t.selection = Some(s);
        selected_text(t)
    }

    #[test]
    fn pixel_to_cell() {
        let o = pos2(10.0, 20.0);
        let c = vec2(8.0, 16.0);
        assert_eq!(cell_at(pos2(10.0, 20.0), o, c, 80, 24), ViewCell { line: 0, col: 0, side: Side::Left });
        assert_eq!(cell_at(pos2(15.0, 37.0), o, c, 80, 24), ViewCell { line: 1, col: 0, side: Side::Right });
        // Outside the grid: clamped.
        assert_eq!(cell_at(pos2(-50.0, -5.0), o, c, 80, 24), ViewCell { line: 0, col: 0, side: Side::Left });
        assert_eq!(cell_at(pos2(5000.0, 5000.0), o, c, 80, 24), ViewCell { line: 23, col: 79, side: Side::Right });
        assert_eq!(to_point(5, ViewCell { line: 2, col: 3, side: Side::Left }), Point::new(Line(-3), Column(3)));
    }

    #[test]
    fn click_counting() {
        let mut c = ClickTracker::default();
        let t0 = Instant::now();
        let p = Point::new(Line(0), Column(1));
        assert_eq!(c.press(t0, p), 1);
        assert_eq!(c.press(t0 + Duration::from_millis(100), p), 2);
        assert_eq!(c.press(t0 + Duration::from_millis(200), p), 3);
        assert_eq!(c.press(t0 + Duration::from_millis(300), p), 1);
        assert_eq!(c.press(t0 + Duration::from_millis(1000), p), 1);
        assert_eq!(c.press(t0 + Duration::from_millis(1100), Point::new(Line(0), Column(2))), 1);
        assert_eq!(selection_type(1), SelectionType::Simple);
        assert_eq!(selection_type(2), SelectionType::Semantic);
        assert_eq!(selection_type(3), SelectionType::Lines);
    }

    #[test]
    fn selection_to_text() {
        let mut t = term_with("hello world\r\nsecond line\r\nwide: 日本語!", 20, 5);
        assert_eq!(select(&mut t, SelectionType::Simple, (0, 0, Side::Left), (0, 4, Side::Right)).as_deref(), Some("hello"));
        assert_eq!(
            select(&mut t, SelectionType::Simple, (0, 6, Side::Left), (1, 5, Side::Right)).as_deref(),
            Some("world\nsecond")
        );
        assert_eq!(select(&mut t, SelectionType::Semantic, (1, 8, Side::Left), (1, 8, Side::Left)).as_deref(), Some("line"));
        assert_eq!(select(&mut t, SelectionType::Lines, (1, 3, Side::Left), (1, 3, Side::Left)).as_deref(), Some("second line\n"));
        // Wide characters are copied once, not with their spacer cells.
        assert_eq!(select(&mut t, SelectionType::Simple, (2, 6, Side::Left), (2, 12, Side::Right)).as_deref(), Some("日本語!"));
        // Empty selection.
        assert_eq!(select(&mut t, SelectionType::Simple, (0, 2, Side::Left), (0, 2, Side::Left)), None);
        select_all(&mut t);
        let all = selected_text(&t).unwrap();
        assert!(all.starts_with("hello world\nsecond line\nwide: 日本語!"), "{all:?}");
    }

    #[test]
    fn wrapped_lines_join_without_newline() {
        let mut t = term_with("abcdefghij", 6, 3);
        assert_eq!(select(&mut t, SelectionType::Lines, (0, 0, Side::Left), (1, 0, Side::Left)).as_deref(), Some("abcdefghij\n"));
    }

    #[test]
    fn autoscroll() {
        assert_eq!(drag_autoscroll(50.0, 10.0, 100.0, 16.0), 0);
        assert_eq!(drag_autoscroll(5.0, 10.0, 100.0, 16.0), 1);
        assert_eq!(drag_autoscroll(-100.0, 10.0, 100.0, 16.0), 7);
        assert_eq!(drag_autoscroll(120.0, 10.0, 100.0, 16.0), -2);
        assert_eq!(drag_autoscroll(9000.0, 10.0, 100.0, 16.0), -10);
    }
}
