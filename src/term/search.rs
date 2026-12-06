//! Find-in-terminal: regex compilation (with literal / case options), match
//! navigation over the whole scrollback and highlighting of visible matches,
//! plus the inline search bar UI.

use super::input::consume_exact;
use crate::theme::Theme;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::Term;
use egui::{Key, RichText, Stroke};
use egui_phosphor::regular as icon;

/// Most matches highlighted at once.
const MAX_VISIBLE_MATCHES: usize = 2000;

/// Build the regex pattern for a query. `None` for an empty query.
pub fn build_pattern(query: &str, regex: bool, case_sensitive: bool) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    let body = if regex { query.to_string() } else { regex::escape(query) };
    // Explicit flags override alacritty's smart-case default.
    Some(if case_sensitive { format!("(?-i:{body})") } else { format!("(?i:{body})") })
}

/// What the search bar asked for this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchAction {
    None,
    /// Query or options changed: re-run the search from the bottom.
    Changed,
    /// Next match upwards (older output).
    Older,
    /// Next match downwards (newer output).
    Newer,
    Close,
}

#[derive(Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub regex: bool,
    pub case_sensitive: bool,
    compiled: Option<RegexSearch>,
    /// The current pattern failed to compile.
    pub invalid: bool,
    /// The last search found nothing.
    pub no_match: bool,
    /// The match navigated to (highlighted more strongly).
    pub focused: Option<Match>,
    /// Visible matches and the key they were computed for.
    visible: Vec<Match>,
    visible_key: Option<(u64, usize, usize, usize, u64)>,
    /// Bumped on every recompile (part of the visible-match cache key).
    version: u64,
    /// Focus the text field on the next frame.
    pub focus_field: bool,
}

impl SearchState {
    pub fn open(&mut self) {
        self.open = true;
        self.focus_field = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focused = None;
        self.visible.clear();
        self.visible_key = None;
    }

    /// Recompile after the query/options changed.
    pub fn recompile(&mut self) {
        self.version += 1;
        self.focused = None;
        self.no_match = false;
        self.visible_key = None;
        self.compiled = None;
        self.invalid = false;
        if let Some(p) = build_pattern(&self.query, self.regex, self.case_sensitive) {
            match RegexSearch::new(&p) {
                Ok(r) => self.compiled = Some(r),
                Err(_) => self.invalid = true,
            }
        }
    }

    /// Move to the next match (`older` = upwards). Scrolls it into view.
    /// Returns the match found.
    pub fn step<T: alacritty_terminal::event::EventListener>(&mut self, term: &mut Term<T>, older: bool) -> Option<Match> {
        let regex = self.compiled.as_mut()?;
        let (origin, direction, side) = match (&self.focused, older) {
            (Some(m), true) => (m.start().sub(term, Boundary::None, 1), Direction::Left, Side::Right),
            (Some(m), false) => (m.end().add(term, Boundary::None, 1), Direction::Right, Side::Left),
            (None, true) => {
                // Start from the bottom of the viewport.
                let line = Line(term.screen_lines() as i32 - 1 - term.grid().display_offset() as i32);
                (Point::new(line, term.last_column()), Direction::Left, Side::Right)
            }
            (None, false) => {
                let line = Line(-(term.grid().display_offset() as i32));
                (Point::new(line, Column(0)), Direction::Right, Side::Left)
            }
        };
        let found = term.search_next(regex, origin, direction, side, None);
        self.no_match = found.is_none();
        if let Some(m) = &found {
            term.scroll_to_point(*m.start());
            term.scroll_to_point(*m.end());
        }
        self.focused = found.clone();
        found
    }

    /// Matches in the viewport, cached until output/scroll/size change.
    pub fn visible_matches<T>(&mut self, term: &Term<T>, generation: u64) -> &[Match] {
        let offset = term.grid().display_offset();
        let key = (generation, offset, term.screen_lines(), term.columns(), self.version);
        if self.visible_key != Some(key) {
            self.visible_key = Some(key);
            self.visible.clear();
            if let Some(regex) = self.compiled.as_mut() {
                let start = Point::new(Line(-(offset as i32)), Column(0));
                let end = Point::new(Line(term.screen_lines() as i32 - 1 - offset as i32), term.last_column());
                self.visible
                    .extend(RegexIter::new(start, end, Direction::Right, term, regex).take(MAX_VISIBLE_MATCHES));
            }
        }
        &self.visible
    }

    /// Draw the search bar into `ui` (already positioned); `field_id` is the
    /// id of its text field. Returns the action.
    pub fn bar_ui(&mut self, ui: &mut egui::Ui, field_id: egui::Id, theme: &Theme, font_size: f32) -> SearchAction {
        let mut action = SearchAction::None;
        // Handle keys before the text field so Enter doesn't lose focus.
        let focused = ui.memory(|m| m.has_focus(field_id));
        if focused {
            ui.input_mut(|i| {
                if consume_exact(i, egui::Modifiers::SHIFT, Key::Enter) {
                    action = SearchAction::Newer;
                } else if consume_exact(i, egui::Modifiers::NONE, Key::Enter) {
                    action = SearchAction::Older;
                } else if consume_exact(i, egui::Modifiers::NONE, Key::Escape) {
                    action = SearchAction::Close;
                }
            });
        }
        egui::Frame::new()
            .fill(theme.panel.0)
            .stroke(Stroke::new(1.0, theme.border.0))
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let text_color = if self.invalid || (self.no_match && !self.query.is_empty()) {
                        theme.error.0
                    } else {
                        theme.text.0
                    };
                    let edit = egui::TextEdit::singleline(&mut self.query)
                        .id(field_id)
                        .desired_width(180.0)
                        .font(egui::FontId::monospace(font_size.clamp(10.0, 16.0)))
                        .text_color(text_color)
                        .hint_text("Find");
                    let r = ui.add(edit);
                    if self.focus_field {
                        r.request_focus();
                        self.focus_field = false;
                    }
                    if r.changed() {
                        action = SearchAction::Changed;
                    }
                    let toggle = |ui: &mut egui::Ui, on: &mut bool, label: &str, tip: &str| {
                        let color = if *on { theme.text.0 } else { theme.text_faint.0 };
                        let b = egui::Button::new(RichText::new(label).monospace().color(color))
                            .selected(*on)
                            .min_size(egui::vec2(24.0, 20.0));
                        let clicked = ui.add(b).on_hover_text(tip).clicked();
                        if clicked {
                            *on = !*on;
                        }
                        clicked
                    };
                    if toggle(ui, &mut self.case_sensitive, "Aa", "Match case") {
                        action = SearchAction::Changed;
                    }
                    if toggle(ui, &mut self.regex, ".*", "Regular expression") {
                        action = SearchAction::Changed;
                    }
                    let small = |ui: &mut egui::Ui, glyph: &str, tip: &str| {
                        ui.add(egui::Button::new(RichText::new(glyph).color(theme.text_dim.0)).frame(false))
                            .on_hover_text(tip)
                            .clicked()
                    };
                    if small(ui, icon::ARROW_UP, "Previous (Enter)") {
                        action = SearchAction::Older;
                    }
                    if small(ui, icon::ARROW_DOWN, "Next (Shift+Enter)") {
                        action = SearchAction::Newer;
                    }
                    if small(ui, icon::X, "Close (Esc)") {
                        action = SearchAction::Close;
                    }
                });
            });
        action
    }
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

    fn term(text: &str) -> Term<VoidListener> {
        let mut t = Term::new(Config::default(), &Size(20, 4), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut t, text.as_bytes());
        t
    }

    fn search(q: &str, regex: bool, case: bool) -> SearchState {
        let mut s = SearchState { query: q.into(), regex, case_sensitive: case, ..Default::default() };
        s.recompile();
        s
    }

    #[test]
    fn patterns() {
        assert_eq!(build_pattern("", false, false), None);
        assert_eq!(build_pattern("a.b", false, false).as_deref(), Some(r"(?i:a\.b)"));
        assert_eq!(build_pattern("a.b", true, true).as_deref(), Some("(?-i:a.b)"));
        assert!(search("(", true, false).invalid);
        assert!(!search("(", false, false).invalid);
    }

    #[test]
    fn navigate_matches_in_scrollback() {
        // 8 lines on a 4-line screen: matches end up in the scrollback.
        let mut t = term("foo 1\r\nbar\r\nfoo 2\r\nbaz\r\nqux\r\nfoo 3\r\nend\r\nlast");
        let mut s = search("foo", false, false);
        let pos = |m: &Match| (m.start().line.0, m.start().column.0);
        let m1 = s.step(&mut t, true).unwrap();
        assert_eq!(pos(&m1), (1, 0)); // "foo 3" is on screen line 1
        let m2 = s.step(&mut t, true).unwrap();
        assert_eq!(pos(&m2), (-2, 0));
        let m3 = s.step(&mut t, true).unwrap();
        assert_eq!(pos(&m3), (-4, 0));
        // The match was scrolled into view.
        assert!(t.grid().display_offset() >= 4);
        // Going down again returns to the newer match.
        let back = s.step(&mut t, false).unwrap();
        assert_eq!(pos(&back), (-2, 0));
    }

    #[test]
    fn case_and_regex_options() {
        let mut t = term("Hello hello");
        assert_eq!(search("HELLO", false, false).step(&mut t, true).map(|m| m.start().column.0), Some(6));
        let mut cs = search("Hello", false, true);
        assert_eq!(cs.step(&mut t, true).map(|m| m.start().column.0), Some(0));
        assert_eq!(cs.step(&mut t, true).map(|m| m.start().column.0), Some(0), "wraps to the only match");
        let mut none = search("hellO", false, true);
        assert!(none.step(&mut t, true).is_none());
        assert!(none.no_match);
        let mut re = search(r"h\w+o", true, true);
        assert_eq!(re.step(&mut t, true).map(|m| (m.start().column.0, m.end().column.0)), Some((6, 10)));
    }

    #[test]
    fn visible_matches_cached_by_key() {
        let t = term("ab ab\r\nab");
        let mut s = search("ab", false, false);
        assert_eq!(s.visible_matches(&t, 1).len(), 3);
        let mut empty = search("", false, false);
        assert!(empty.visible_matches(&t, 1).is_empty());
    }
}
