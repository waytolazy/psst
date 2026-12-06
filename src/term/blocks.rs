//! OSC 133 command blocks.
//!
//! When the shell marks a prompt start, the first cell of the prompt gets an
//! otherwise unused cell flag bit plus a block id (stored in the cell's unused
//! underline-color slot). Because the marker lives *in the grid*, it scrolls,
//! reflows on resize and disappears on clear exactly like the prompt text,
//! with no separate line bookkeeping that could drift once the scrollback is
//! full.

use crate::shell::ShellEvent;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, Rgb};
use std::collections::{HashMap, VecDeque};

/// Cell flag bit not used by alacritty (`Flags` is a u16 using bits 0..=14).
const MARK_BIT: u16 = 1 << 15;

fn mark_flag() -> Flags {
    Flags::from_bits_retain(MARK_BIT)
}

/// Maximum number of block statuses kept.
const MAX_STATUSES: usize = 4096;

/// Block id stored in a marked cell, if the cell carries a prompt marker.
pub fn marker_id(cell: &Cell) -> Option<u32> {
    if cell.flags.bits() & MARK_BIT == 0 {
        return None;
    }
    match cell.underline_color() {
        Some(Color::Spec(Rgb { r, g, b })) => Some(((r as u32) << 16) | ((g as u32) << 8) | b as u32),
        _ => None,
    }
}

fn set_marker(cell: &mut Cell, id: u32) {
    cell.flags.insert(mark_flag());
    let rgb = Rgb { r: (id >> 16) as u8, g: (id >> 8) as u8, b: id as u8 };
    cell.set_underline_color(Some(Color::Spec(rgb)));
}

/// Marker id on a grid line, if any.
pub fn line_marker<T>(term: &Term<T>, line: Line) -> Option<u32> {
    let row = &term.grid()[line];
    (0..term.columns()).find_map(|c| marker_id(&row[Column(c)]))
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    point: Point,
    history: usize,
    id: u32,
}

/// Tracks prompt markers and command exit statuses from shell events.
#[derive(Debug, Default)]
pub struct BlockTracker {
    next_id: u32,
    pending: Option<Pending>,
    /// Id of the block whose command is current (finished events apply to it).
    current: Option<u32>,
    statuses: HashMap<u32, Option<i32>>,
    order: VecDeque<u32>,
}

impl BlockTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Exit code of a finished block (`Some(None)` = finished, code unknown).
    pub fn status(&self, id: u32) -> Option<Option<i32>> {
        self.statuses.get(&id).copied()
    }

    /// The most recent block and its status, if it finished.
    pub fn latest(&self) -> Option<(u32, Option<i32>)> {
        let id = self.current?;
        Some((id, self.status(id)?))
    }

    /// Number of finished blocks remembered.
    pub fn finished_count(&self) -> usize {
        self.statuses.len()
    }

    /// Handle a shell integration event at the terminal's current state.
    pub fn on_event<T>(&mut self, ev: &ShellEvent, term: &mut Term<T>) {
        match ev {
            ShellEvent::PromptStart => {
                self.apply_pending(term);
                if term.mode().contains(TermMode::ALT_SCREEN) {
                    return;
                }
                self.next_id = (self.next_id % 0x00ff_ffff) + 1;
                self.pending = Some(Pending {
                    point: term.grid().cursor.point,
                    history: term.history_size(),
                    id: self.next_id,
                });
            }
            ShellEvent::CommandStart | ShellEvent::CommandExecuted => self.apply_pending(term),
            ShellEvent::CommandFinished { exit_code } => {
                self.apply_pending(term);
                if let Some(id) = self.current {
                    if !self.statuses.contains_key(&id) {
                        self.order.push_back(id);
                        if self.order.len() > MAX_STATUSES {
                            if let Some(old) = self.order.pop_front() {
                                self.statuses.remove(&old);
                            }
                        }
                    }
                    self.statuses.insert(id, *exit_code);
                }
            }
            ShellEvent::Cwd(_) | ShellEvent::Notify { .. } => {}
        }
    }

    /// Called after each chunk of output: once the prompt has been printed
    /// (the cursor moved away from the prompt start), place the marker.
    pub fn flush<T>(&mut self, term: &mut Term<T>) {
        if let Some(p) = self.pending {
            let moved = term.grid().cursor.point != shifted(p, term.history_size());
            if moved {
                self.apply_pending(term);
            }
        }
    }

    fn apply_pending<T>(&mut self, term: &mut Term<T>) {
        let Some(p) = self.pending.take() else { return };
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let point = shifted(p, term.history_size());
        if point.line < term.topmost_line() || point.line > term.bottommost_line() || point.column.0 >= term.columns() {
            return;
        }
        set_marker(&mut term.grid_mut()[point], p.id);
        self.current = Some(p.id);
    }
}

/// The pending point adjusted for lines that scrolled into history since.
fn shifted(p: Pending, history_now: usize) -> Point {
    let delta = history_now.saturating_sub(p.history) as i32;
    Point::new(Line(p.point.line.0 - delta), p.point.column)
}

/// Find the nearest prompt line strictly above (`up`) or below `from`,
/// scanning at most `limit` lines.
pub fn find_prompt<T>(term: &Term<T>, from: Line, up: bool, limit: usize) -> Option<Line> {
    let top = term.topmost_line();
    let bottom = term.bottommost_line();
    let mut line = from;
    for _ in 0..limit {
        line = if up { line - 1usize } else { line + 1usize };
        if line < top || line > bottom {
            return None;
        }
        if line_marker(term, line).is_some() {
            return Some(line);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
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

    fn term(history: usize) -> Term<VoidListener> {
        let config = Config { scrolling_history: history, ..Config::default() };
        Term::new(config, &Size(20, 5), VoidListener)
    }

    fn feed(t: &mut Term<VoidListener>, p: &mut Processor<StdSyncHandler>, s: &str) {
        p.advance(t, s.as_bytes());
    }

    fn markers(t: &Term<VoidListener>) -> Vec<(i32, u32)> {
        (t.topmost_line().0..=t.bottommost_line().0)
            .filter_map(|l| line_marker(t, Line(l)).map(|id| (l, id)))
            .collect()
    }

    #[test]
    fn marks_prompt_and_tracks_status() {
        let mut t = term(100);
        let mut p = Processor::<StdSyncHandler>::new();
        let mut b = BlockTracker::new();
        b.on_event(&ShellEvent::PromptStart, &mut t);
        feed(&mut t, &mut p, "$ ");
        b.on_event(&ShellEvent::CommandStart, &mut t);
        feed(&mut t, &mut p, "false\r\n");
        b.on_event(&ShellEvent::CommandExecuted, &mut t);
        b.on_event(&ShellEvent::CommandFinished { exit_code: Some(1) }, &mut t);
        b.on_event(&ShellEvent::PromptStart, &mut t);
        feed(&mut t, &mut p, "$ ");
        b.flush(&mut t);
        assert_eq!(markers(&t), vec![(0, 1), (1, 2)]);
        assert_eq!(b.status(1), Some(Some(1)));
        assert_eq!(b.status(2), None);
        // The marker doesn't change the text.
        assert_eq!(t.grid()[Line(0)][Column(0)].c, '$');
    }

    #[test]
    fn markers_scroll_with_content_and_survive_full_history() {
        let mut t = term(3);
        let mut p = Processor::<StdSyncHandler>::new();
        let mut b = BlockTracker::new();
        b.on_event(&ShellEvent::PromptStart, &mut t);
        feed(&mut t, &mut p, "$ ls\r\n");
        b.flush(&mut t);
        for i in 0..5 {
            feed(&mut t, &mut p, &format!("line{i}\r\n"));
        }
        // 6 lines written on a 5-line screen with 3 lines of history: the
        // prompt is now one line into the scrollback.
        assert_eq!(markers(&t), vec![(-2, 1)]);
        for i in 0..10 {
            feed(&mut t, &mut p, &format!("more{i}\r\n"));
        }
        // Scrolled out of the (full) history: gone, no stale marker elsewhere.
        assert!(markers(&t).is_empty());
    }

    #[test]
    fn marker_after_scroll_during_prompt() {
        let mut t = term(100);
        let mut p = Processor::<StdSyncHandler>::new();
        let mut b = BlockTracker::new();
        feed(&mut t, &mut p, "a\r\nb\r\nc\r\nd\r\n");
        b.on_event(&ShellEvent::PromptStart, &mut t);
        // A two-line prompt at the bottom scrolls the screen by one line.
        feed(&mut t, &mut p, "user@host\r\n$ ");
        b.on_event(&ShellEvent::CommandStart, &mut t);
        let m = markers(&t);
        assert_eq!(m.len(), 1);
        assert_eq!(t.grid()[Line(m[0].0)][Column(0)].c, 'u');
    }

    #[test]
    fn clear_removes_markers_and_find_prompt() {
        let mut t = term(100);
        let mut p = Processor::<StdSyncHandler>::new();
        let mut b = BlockTracker::new();
        for _ in 0..3 {
            b.on_event(&ShellEvent::PromptStart, &mut t);
            feed(&mut t, &mut p, "$ x\r\nout\r\n");
            b.flush(&mut t);
        }
        let lines: Vec<i32> = markers(&t).iter().map(|m| m.0).collect();
        assert_eq!(lines.len(), 3);
        let bottom = t.bottommost_line();
        let last = find_prompt(&t, bottom + 1usize, true, 1000).unwrap();
        assert_eq!(last.0, *lines.last().unwrap());
        let prev = find_prompt(&t, last, true, 1000).unwrap();
        assert_eq!(prev.0, lines[lines.len() - 2]);
        assert_eq!(find_prompt(&t, prev, false, 1000), Some(last));
        feed(&mut t, &mut p, "\x1b[H\x1b[2J\x1b[3J");
        assert!(markers(&t).is_empty());
    }

    #[test]
    fn no_markers_in_alt_screen() {
        let mut t = term(100);
        let mut p = Processor::<StdSyncHandler>::new();
        let mut b = BlockTracker::new();
        feed(&mut t, &mut p, "\x1b[?1049h");
        b.on_event(&ShellEvent::PromptStart, &mut t);
        feed(&mut t, &mut p, "$ ");
        b.flush(&mut t);
        assert!(markers(&t).is_empty());
    }
}
