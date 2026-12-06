//! Incremental syntax highlighting with syntect.
//!
//! The syntax set is loaded once, on a background thread, into a static.
//! Highlighting runs lazily on the UI thread within a per-frame time budget:
//! only lines up to the visible area are processed, parser states are
//! checkpointed every [`CHECKPOINT`] lines, and after an edit stale spans stay
//! aligned with their lines so the text never flashes unhighlighted.

use super::buffer::{Buffer, LineDelta};
use super::lang;
use super::themes::SyntaxTheme;
use egui::Color32;
use std::path::Path;
use std::sync::{Arc, Once, OnceLock};
use std::time::Instant;
use syntect::highlighting::{FontStyle, HighlightIterator, HighlightState, Highlighter as SynHighlighter};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static WARM: Once = Once::new();

/// Lines longer than this are not highlighted (minified files).
const MAX_LINE: usize = 20_000;
/// Parser state checkpoint interval (lines).
const CHECKPOINT: usize = 32;

/// Start loading the syntax set in the background (idempotent).
pub fn warm_up() {
    WARM.call_once(|| {
        let spawned = std::thread::Builder::new().name("syntax-load".into()).spawn(|| {
            SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines);
        });
        if spawned.is_err() {
            SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines);
        }
    });
}

/// The syntax set if it finished loading (never blocks).
pub fn syntax_set() -> Option<&'static SyntaxSet> {
    warm_up();
    SYNTAX_SET.get()
}

/// The syntax set, loading it on this thread if needed (tests, background work).
pub fn syntax_set_blocking() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Pick a syntax for a file from its extension, name, aliases or first line.
pub fn detect<'a>(ss: &'a SyntaxSet, path: &Path, first_line: &str) -> &'a SyntaxReference {
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let lower = lang::ext_or_name(path);
    ext.as_deref()
        .and_then(|e| ss.find_syntax_by_extension(e))
        .or_else(|| name.as_deref().and_then(|n| ss.find_syntax_by_extension(n)))
        .or_else(|| ss.find_syntax_by_extension(&lower))
        .or_else(|| lang::syntax_alias(&lower).and_then(|a| ss.find_syntax_by_extension(a)))
        .or_else(|| ss.find_syntax_by_first_line(first_line))
        .unwrap_or_else(|| ss.find_syntax_plain_text())
}

/// A colored byte range of one line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub color: Color32,
    pub italic: bool,
    pub underline: bool,
}

type State = (ParseState, HighlightState);

/// Per-document highlighting cache.
pub struct LineHighlighter {
    syntax: &'static SyntaxReference,
    theme: Arc<SyntaxTheme>,
    /// Spans per line (`None` = plain). Entries at and after `valid` may be stale.
    lines: Vec<Option<Arc<[Span]>>>,
    /// `lines[..valid]` are exact.
    valid: usize,
    /// `checkpoints[k]` is the state at the start of line `k * CHECKPOINT`.
    checkpoints: Vec<State>,
    /// State at the start of line `valid`, if known.
    running: Option<State>,
    line_buf: String,
}

impl LineHighlighter {
    pub fn new(syntax: &'static SyntaxReference, theme: Arc<SyntaxTheme>, line_count: usize) -> Self {
        let mut h = LineHighlighter {
            syntax,
            theme,
            lines: vec![None; line_count],
            valid: 0,
            checkpoints: Vec::new(),
            running: None,
            line_buf: String::new(),
        };
        h.restart();
        h
    }

    fn initial_state(&self) -> State {
        let hl = SynHighlighter::new(&self.theme.theme);
        (ParseState::new(self.syntax), HighlightState::new(&hl, ScopeStack::new()))
    }

    fn restart(&mut self) {
        self.valid = 0;
        self.running = None;
        self.checkpoints = vec![self.initial_state()];
    }

    pub fn syntax_name(&self) -> &str {
        &self.syntax.name
    }

    pub fn theme_name(&self) -> &str {
        self.theme.name
    }

    /// Switch theme; spans recompute lazily (old colors show meanwhile).
    pub fn set_theme(&mut self, theme: Arc<SyntaxTheme>) {
        self.theme = theme;
        self.restart();
    }

    /// Follow an edit.
    pub fn apply_delta(&mut self, d: LineDelta) {
        let end = (d.line + d.old_lines).min(self.lines.len());
        let start = d.line.min(end);
        self.lines.splice(start..end, std::iter::repeat_n(None, d.new_lines));
        if self.valid > d.line {
            self.valid = d.line;
            self.running = None;
        }
        self.checkpoints.truncate(d.line / CHECKPOINT + 1);
    }

    /// Spans for `line` (possibly stale while re-highlighting is in progress).
    pub fn spans(&self, line: usize) -> Option<&[Span]> {
        self.lines.get(line).and_then(|s| s.as_deref())
    }

    /// Highlight lines up to (excluding) `upto` until `deadline`. Returns true
    /// when everything up to `upto` is exact.
    pub fn ensure(&mut self, buf: &Buffer, upto: usize, deadline: Instant) -> bool {
        let Some(ss) = syntax_set() else { return false };
        if self.lines.len() != buf.line_count() {
            // Defensive: deltas were lost somewhere; start over.
            self.lines = vec![None; buf.line_count()];
            self.restart();
        }
        let upto = upto.min(buf.line_count());
        if self.valid >= upto {
            return true;
        }
        let mut state = match self.running.take() {
            Some(s) => s,
            None => {
                let k = (self.valid / CHECKPOINT).min(self.checkpoints.len().saturating_sub(1));
                self.valid = k * CHECKPOINT;
                match self.checkpoints.get(k) {
                    Some(s) => s.clone(),
                    None => self.initial_state(),
                }
            }
        };
        let theme = self.theme.clone();
        let hl = SynHighlighter::new(&theme.theme);
        let mut n = 0usize;
        while self.valid < upto {
            if self.valid % CHECKPOINT == 0 && self.valid / CHECKPOINT == self.checkpoints.len() {
                self.checkpoints.push(state.clone());
            }
            let spans = self.highlight_line(&mut state, buf.line(self.valid), ss, &hl);
            self.lines[self.valid] = spans;
            self.valid += 1;
            n += 1;
            if n % 16 == 0 && Instant::now() >= deadline {
                break;
            }
        }
        self.running = Some(state);
        self.valid >= upto
    }

    fn highlight_line(
        &mut self,
        state: &mut State,
        line: &str,
        ss: &SyntaxSet,
        hl: &SynHighlighter,
    ) -> Option<Arc<[Span]>> {
        if line.len() > MAX_LINE {
            return None;
        }
        self.line_buf.clear();
        self.line_buf.push_str(line);
        self.line_buf.push('\n');
        let ops = state.0.parse_line(&self.line_buf, ss).ok()?;
        let default_fg = self.theme.colors.fg;
        let mut spans: Vec<Span> = Vec::new();
        let mut pos = 0usize;
        for (style, piece) in HighlightIterator::new(&mut state.1, &ops, &self.line_buf, hl) {
            let start = pos;
            pos += piece.len();
            let end = pos.min(line.len());
            if end <= start {
                continue;
            }
            let f = style.foreground;
            let color = Color32::from_rgb(f.r, f.g, f.b);
            let italic = style.font_style.contains(FontStyle::ITALIC);
            let underline = style.font_style.contains(FontStyle::UNDERLINE);
            if color == default_fg && !italic && !underline {
                continue;
            }
            if let Some(last) = spans.last_mut() {
                if last.end as usize == start && last.color == color && last.italic == italic && last.underline == underline {
                    last.end = end as u32;
                    continue;
                }
            }
            spans.push(Span { start: start as u32, end: end as u32, color, italic, underline });
        }
        Some(spans.into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::themes;
    use super::*;
    use std::time::Duration;

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    fn hl_for(path: &str, text: &str) -> (LineHighlighter, Buffer) {
        let ss = syntax_set_blocking();
        let buf = Buffer::new(text.into());
        let syn = detect(ss, Path::new(path), buf.line(0));
        (LineHighlighter::new(syn, themes::get("Dracula"), buf.line_count()), buf)
    }

    #[test]
    fn detection() {
        let ss = syntax_set_blocking();
        assert_eq!(detect(ss, Path::new("a.rs"), "").name, "Rust");
        assert_eq!(detect(ss, Path::new("A.PY"), "").name, "Python");
        assert_eq!(detect(ss, Path::new("x.tsx"), "").name, "JavaScript");
        assert_eq!(detect(ss, Path::new("Makefile"), "").name, "Makefile");
        assert_eq!(detect(ss, Path::new("script"), "#!/bin/bash").name, "Bourne Again Shell (bash)");
        assert_eq!(detect(ss, Path::new("notes.zzz"), "hello").name, "Plain Text");
    }

    #[test]
    fn multiline_state_and_invalidation() {
        let (mut h, mut buf) = hl_for("a.rs", "/* start\nstill comment\n*/ fn x() {}");
        assert!(h.ensure(&buf, 3, far()));
        let comment = themes::get("Dracula").theme.scopes.len(); // sanity: theme built
        assert!(comment > 0);
        let l1 = h.spans(1).unwrap();
        assert_eq!(l1.len(), 1);
        assert_eq!((l1[0].start, l1[0].end), (0, 13));
        // Close the comment on line 0: line 1 is no longer a comment.
        let d = buf.replace(8..8, " */");
        h.apply_delta(d);
        assert!(h.ensure(&buf, 3, far()));
        let l1 = h.spans(1).map(|s| s.to_vec()).unwrap_or_default();
        assert!(l1.iter().all(|s| s.end - s.start < 13), "{l1:?}");
    }

    #[test]
    fn deltas_keep_alignment() {
        let text: String = (0..200).map(|i| format!("let x{i} = \"s\";\n")).collect();
        let (mut h, mut buf) = hl_for("a.rs", &text);
        assert!(h.ensure(&buf, buf.line_count(), far()));
        let d = buf.replace(0..0, "\n\n");
        h.apply_delta(d);
        assert_eq!(h.lines.len(), buf.line_count());
        // Stale spans of shifted lines stay attached to their text.
        assert!(h.spans(150).is_some());
        assert!(h.ensure(&buf, buf.line_count(), far()));
        let d = buf.replace(buf.line_start(5)..buf.line_start(50), "");
        h.apply_delta(d);
        assert_eq!(h.lines.len(), buf.line_count());
        assert!(h.ensure(&buf, buf.line_count(), far()));
    }

    #[test]
    fn budget_is_respected_and_resumes() {
        let text: String = (0..5000).map(|i| format!("fn f{i}() {{ }}\n")).collect();
        let (mut h, buf) = hl_for("a.rs", &text);
        assert!(!h.ensure(&buf, 5000, Instant::now()));
        assert!(h.valid < 5000);
        let before = h.valid;
        assert!(h.ensure(&buf, 5000, far()));
        assert!(h.valid >= before);
    }

    #[test]
    fn long_lines_are_plain() {
        let long = "a".repeat(MAX_LINE + 1);
        let (mut h, buf) = hl_for("a.rs", &format!("\"{long}\"\nfn x() {{}}"));
        assert!(h.ensure(&buf, 2, far()));
        assert!(h.spans(0).is_none());
        assert!(h.spans(1).is_some());
    }
}
