//! The code editor widget: a custom-painted, virtualized text view with a
//! line-number gutter, incremental highlighting, selection, find highlights,
//! diagnostics, vim mode, completion popup and hover tooltips.
//!
//! Only visible rows are laid out each frame; egui caches the row galleys, so
//! large files stay smooth even in debug builds.

use super::buffer::{floor_boundary, is_word_char, next_boundary, prev_boundary, Document, EditKind, Selection};
use super::find::{self, FindState};
use super::highlight::{self, LineHighlighter};
use super::lang::{self, CommentStyle};
use super::layout::{row_starts, DisplayLine, LineMetrics, MAX_ROW_CHARS};
use super::lsp_ui;
use super::ops::{self, EditPlan, Indent};
use super::themes::{self, EditorColors, SyntaxTheme};
use super::vim::{Mode, Vim, VimHost, VimKey, VimRequest};
use crate::lsp::{CompletionItem, Diagnostic, Severity, TextEdit as LspEdit};
use crate::settings::EditorSettings;
use crate::theme::Theme;
use egui::epaint::text::FontsView;
use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{Color32, Event, FontId, Key, Pos2, Rect, Sense, Stroke, Vec2};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Something the pane must do on the editor's behalf (LSP, saving, closing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Save,
    Close,
    /// Close discarding unsaved changes (`:q!`).
    ForceClose,
    Format,
    Definition(usize),
    Completion(usize),
    Hover(usize),
}

/// Per-frame inputs from the pane.
pub struct Frame<'a> {
    pub settings: &'a EditorSettings,
    pub app: &'a Theme,
    pub active: bool,
    pub diagnostics: &'a [Diagnostic],
    /// A language server handles this file.
    pub lsp: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScrollTo {
    Minimal,
    Center,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Drag {
    Text,
    Word(usize, usize),
    Gutter(usize),
    VBar(f32),
    HBar(f32),
}

struct LineVisual {
    disp: DisplayLine,
    /// Display-byte start of each visual row.
    rows: Vec<usize>,
}

impl LineVisual {
    fn row_range(&self, row: usize) -> Range<usize> {
        let s = self.rows.get(row).copied().unwrap_or(self.disp.text.len());
        let e = self.rows.get(row + 1).copied().unwrap_or(self.disp.text.len());
        s..e
    }
    /// Row containing display byte `d` (a soft-wrap boundary belongs to the next row).
    fn row_of(&self, d: usize) -> usize {
        self.rows.partition_point(|&s| s <= d).saturating_sub(1)
    }
}

/// Glyph advance cache for wrapping (the font is monospace, so ASCII is uniform).
struct Glyphs {
    ascii: f32,
    other: HashMap<char, f32>,
}

impl Glyphs {
    fn width(&mut self, fonts: &mut FontsView<'_>, font: &FontId, c: char) -> f32 {
        if c.is_ascii() {
            return self.ascii;
        }
        *self.other.entry(c).or_insert_with(|| fonts.glyph_width(font, c))
    }
}

/// Completion popup state.
#[derive(Default)]
pub struct Completion {
    items: Vec<CompletionItem>,
    filtered: Vec<usize>,
    selected: usize,
    /// Start of the word being completed.
    anchor: usize,
    line: usize,
    open: bool,
    /// A request is in flight.
    pending: bool,
    /// When to send a debounced request.
    due: Option<Instant>,
    /// When the request was sent (stale requests expire).
    sent: Option<Instant>,
}

impl Completion {
    pub fn is_open(&self) -> bool {
        self.open
    }
    fn close(&mut self) {
        self.open = false;
        self.pending = false;
        self.due = None;
        self.sent = None;
        self.items.clear();
        self.filtered.clear();
    }
}

#[derive(Default)]
struct Hover {
    /// Word under the pointer.
    word: Option<Range<usize>>,
    since: Option<Instant>,
    requested: bool,
    content: Option<String>,
    /// Screen position of the word's top-left.
    anchor: Pos2,
}

/// Parse "line[:col]" (1-based) into a 0-based (line, col).
pub fn parse_goto(s: &str) -> Option<(usize, usize)> {
    let s = s.trim();
    let (l, c) = match s.split_once([':', ',']) {
        Some((l, c)) => (l.trim(), Some(c.trim())),
        None => (s, None),
    };
    let line: usize = l.parse().ok()?;
    let col: usize = match c {
        Some(c) if !c.is_empty() => c.parse().ok()?,
        _ => 1,
    };
    Some((line.saturating_sub(1), col.saturating_sub(1)))
}

const HIGHLIGHT_BUDGET: Duration = Duration::from_millis(8);
const HOVER_DELAY: Duration = Duration::from_millis(600);
const COMPLETION_DELAY: Duration = Duration::from_millis(120);
const TEXT_PAD: f32 = 8.0;

pub struct TextEditor {
    pub doc: Document,
    pub read_only: bool,
    path: PathBuf,
    /// Highlighting allowed (off for huge files).
    highlight: bool,
    hl: Option<LineHighlighter>,
    syntax_name: String,
    comment: CommentStyle,
    colon_indents: bool,
    detected_indent: Option<Indent>,
    pub indent: Indent,
    theme: Arc<SyntaxTheme>,
    metrics: LineMetrics,
    visuals: HashMap<usize, Rc<LineVisual>>,
    visuals_key: (u64, usize, u32, u32),
    glyphs: Glyphs,
    scroll: Vec2,
    scroll_to: Option<ScrollTo>,
    preferred_x: Option<f32>,
    pub vim: Vim,
    vim_on: bool,
    pub find: FindState,
    find_jump: bool,
    completion: Completion,
    hover: Hover,
    goto: Option<String>,
    goto_focus: bool,
    drag: Option<Drag>,
    preedit: String,
    font: FontId,
    row_h: f32,
    char_w: f32,
    wrap: bool,
    line_numbers: bool,
    text_rect: Rect,
    gutter_rect: Rect,
    has_focus: bool,
    /// A find/goto field handled Enter/Escape this frame: don't let the
    /// editor see the same key.
    swallow_keys: bool,
    /// Drop the next text event (it belongs to a handled Alt shortcut).
    suppress_text: bool,
    /// Syntax name detected for files without highlighting.
    detected: bool,
    /// Requests for the pane, drained each frame.
    pub actions: Vec<Action>,
}

impl TextEditor {
    pub fn new(text: String, path: &Path, read_only: bool, highlight: bool) -> Self {
        if highlight {
            highlight::warm_up();
        }
        let detected_indent = ops::detect_indent(&text);
        TextEditor {
            doc: Document::new(text),
            read_only,
            path: path.to_path_buf(),
            highlight,
            hl: None,
            syntax_name: "Plain Text".into(),
            comment: lang::comment_style(path, ""),
            colon_indents: false,
            detected_indent,
            indent: detected_indent.unwrap_or(Indent { use_tabs: false, width: 4 }),
            theme: themes::get(""),
            metrics: LineMetrics::default(),
            visuals: HashMap::new(),
            visuals_key: (u64::MAX, 0, 0, 0),
            glyphs: Glyphs { ascii: 8.0, other: HashMap::new() },
            scroll: Vec2::ZERO,
            scroll_to: None,
            preferred_x: None,
            vim: Vim::new(),
            vim_on: false,
            find: FindState::default(),
            find_jump: false,
            completion: Completion::default(),
            hover: Hover::default(),
            goto: None,
            goto_focus: false,
            drag: None,
            preedit: String::new(),
            font: FontId::monospace(14.0),
            row_h: 20.0,
            char_w: 8.0,
            wrap: false,
            line_numbers: true,
            text_rect: Rect::NOTHING,
            gutter_rect: Rect::NOTHING,
            has_focus: false,
            swallow_keys: false,
            suppress_text: false,
            detected: false,
            actions: Vec::new(),
        }
    }

    // ------------------------------------------------------------ public API

    pub fn language(&self) -> &str {
        &self.syntax_name
    }

    pub fn colors(&self) -> EditorColors {
        self.theme.colors
    }

    pub fn set_path(&mut self, path: &Path) {
        if self.path != path {
            self.path = path.to_path_buf();
            self.hl = None;
            self.detected = false;
            self.comment = lang::comment_style(path, "");
        }
    }

    /// Replace the text after a reload from disk (keeps the caret line).
    pub fn reload(&mut self, text: String) {
        self.detected_indent = ops::detect_indent(&text);
        self.doc.reset(text);
        self.completion.close();
        self.find.invalidate();
        if self.vim_on {
            let mut host = Host::new(&mut self.doc, self.indent, 20, true);
            self.vim.reset(&mut host);
        }
    }

    /// Move the caret to a 0-based line / char column and center it.
    pub fn goto(&mut self, line: usize, col: usize) {
        let buf = self.doc.buf();
        let line = line.min(buf.line_count() - 1);
        let at = buf.offset_of(line, col);
        self.doc.set_caret(at);
        self.scroll_to = Some(ScrollTo::Center);
        self.preferred_x = None;
    }

    /// 0-based (line, char column) of the caret.
    pub fn caret(&self) -> (usize, usize) {
        let head = if self.vim_on { self.vim.block_cursor(self.doc.sel.head) } else { self.doc.sel.head };
        self.doc.buf().pos_of(head)
    }

    /// Selected chars and lines (0 when empty).
    pub fn selection_stats(&self) -> (usize, usize) {
        let r = self.doc.sel.range();
        if r.is_empty() {
            return (0, 0);
        }
        let buf = self.doc.buf();
        let chars = buf.text()[r.clone()].chars().count();
        let lines = buf.line_of(r.end) - buf.line_of(r.start) + 1;
        (chars, lines)
    }

    pub fn open_find(&mut self, replace: bool) {
        self.find.open = true;
        self.find.replace_open = replace || (self.find.replace_open && self.find.open);
        let r = self.doc.sel.range();
        if !r.is_empty() && r.len() < 500 {
            let s = &self.doc.text()[r];
            if !s.contains('\n') {
                self.find.query = s.to_string();
            }
        }
        self.find.focus_query = true;
        self.find_jump = true;
        self.goto = None;
    }

    /// Vim mode label plus the command line / pending keys / message, when
    /// vim mode is on.
    pub fn vim_status(&self) -> Option<(&'static str, String)> {
        if !self.vim_on {
            return None;
        }
        let extra = self
            .vim
            .cmdline()
            .or_else(|| Some(self.vim.pending_keys()).filter(|s| !s.is_empty()))
            .or_else(|| self.vim.message.clone())
            .unwrap_or_default();
        Some((self.vim.mode().label(), extra))
    }

    /// The pane is not drawn this frame: drop transient popups.
    pub fn on_hidden(&mut self) {
        self.completion.close();
        self.hover = Hover::default();
        self.drag = None;
        self.has_focus = false;
    }

    pub fn open_goto(&mut self) {
        self.goto = Some(String::new());
        self.goto_focus = true;
    }

    /// Completion results arrived.
    pub fn completion_arrived(&mut self, items: Vec<CompletionItem>) {
        if !self.completion.pending {
            return;
        }
        self.completion.pending = false;
        let caret = self.doc.sel.head;
        let buf = self.doc.buf();
        if buf.line_of(caret) != self.completion.line || caret < self.completion.anchor || items.is_empty() {
            self.completion.close();
            return;
        }
        self.completion.items = items;
        self.completion.selected = 0;
        self.refilter_completion();
    }

    /// Hover text arrived.
    pub fn hover_arrived(&mut self, text: String) {
        if self.hover.requested && self.hover.word.is_some() && !text.trim().is_empty() {
            self.hover.content = Some(text);
        }
    }

    /// Apply server edits (formatting) as one undo step, keeping the caret.
    pub fn apply_lsp_edits(&mut self, edits: &[LspEdit], now: f64) {
        if self.read_only || edits.is_empty() {
            return;
        }
        let converted = lsp_ui::convert_edits(self.doc.buf(), edits);
        if converted.is_empty() {
            return;
        }
        let sel = ops::map_selection(self.doc.sel, &converted);
        self.doc.apply(converted, sel, EditKind::Other, now);
        self.doc.seal_undo();
    }

    /// Jump to the next/previous diagnostic.
    pub fn jump_diagnostic(&mut self, diags: &[Diagnostic], forward: bool) {
        let at = lsp_ui::offset_to_pos(self.doc.buf(), self.doc.sel.head);
        if let Some(d) = lsp_ui::next_diagnostic(diags, at, forward) {
            let off = lsp_ui::pos_to_offset(self.doc.buf(), d.start);
            self.doc.set_caret(off);
            self.scroll_to = Some(ScrollTo::Center);
        }
    }

    // ------------------------------------------------------------ settings

    fn sync_settings(&mut self, ui: &egui::Ui, f: &Frame) {
        let s = f.settings;
        if self.theme.name != s.syntax_theme && !self.theme.name.eq_ignore_ascii_case(&s.syntax_theme) {
            let t = themes::get(&s.syntax_theme);
            if t.name != self.theme.name {
                self.theme = t.clone();
                if let Some(h) = &mut self.hl {
                    h.set_theme(t);
                }
            }
        }
        self.indent = self.detected_indent.unwrap_or(Indent { use_tabs: !s.insert_spaces, width: s.tab_size.max(1) });
        if self.detected_indent.is_some() {
            self.indent.width = if self.indent.use_tabs { s.tab_size.max(1) } else { self.indent.width };
        }
        // Huge read-only files never wrap (wrapping needs every line measured).
        self.wrap = s.word_wrap && self.highlight;
        self.line_numbers = s.line_numbers;
        let size = s.font_size.clamp(6.0, 72.0);
        if self.font.size != size {
            self.font = FontId::monospace(size);
            self.glyphs.other.clear();
        }
        self.row_h = (size * 1.5).round();
        self.char_w = ui.ctx().fonts_mut(|fo| fo.glyph_width(&self.font, '0')).max(1.0);
        self.glyphs.ascii = self.char_w;
        if s.vim_mode != self.vim_on {
            self.vim_on = s.vim_mode;
            let mut host = Host::new(&mut self.doc, self.indent, 20, self.read_only);
            self.vim.reset(&mut host);
        }
        // Syntax detection once the syntax set is ready.
        if !self.highlight && !self.detected {
            if let Some(ss) = highlight::syntax_set() {
                self.detected = true;
                let syn = highlight::detect(ss, &self.path, self.doc.buf().line(0));
                self.syntax_name = syn.name.clone();
                self.comment = lang::comment_style(&self.path, &syn.name);
            }
        }
        if self.hl.is_none() && self.highlight {
            if let Some(ss) = highlight::syntax_set() {
                let syn = highlight::detect(ss, &self.path, self.doc.buf().line(0));
                self.syntax_name = syn.name.clone();
                self.comment = lang::comment_style(&self.path, &syn.name);
                self.colon_indents = lang::colon_indents(&syn.name);
                self.hl = Some(LineHighlighter::new(syn, self.theme.clone(), self.doc.buf().line_count()));
            }
        }
    }

    // ------------------------------------------------------------ layout

    fn wrap_width(&self) -> f32 {
        (self.text_rect.width() - TEXT_PAD - self.char_w * 2.0).max(self.char_w * 10.0)
    }

    fn tab(&self) -> usize {
        self.indent.width.max(1)
    }

    /// Apply pending edits to caches and refresh line metrics.
    fn ensure_layout(&mut self, ctx: &egui::Context) {
        let deltas = self.doc.take_deltas();
        for d in &deltas {
            if let Some(h) = &mut self.hl {
                h.apply_delta(*d);
            }
            self.metrics.apply_delta(*d);
        }
        let wrap_w = self.wrap.then(|| self.wrap_width());
        let key = (self.doc.version(), self.tab(), wrap_w.map_or(0, f32::to_bits), self.font.size.to_bits());
        if key != self.visuals_key {
            self.visuals.clear();
            self.visuals_key = key;
        }
        let tab = self.tab();
        let (glyphs, metrics, doc, font) = (&mut self.glyphs, &mut self.metrics, &self.doc, &self.font);
        ctx.fonts_mut(|fo| {
            metrics.refresh(doc.buf(), wrap_w, tab, &mut |c| glyphs.width(fo, font, c));
        });
    }

    fn visual(&mut self, ctx: &egui::Context, line: usize) -> Rc<LineVisual> {
        if let Some(v) = self.visuals.get(&line) {
            return v.clone();
        }
        let disp = DisplayLine::new(self.doc.buf().line(line), self.tab());
        let rows = if self.wrap || disp.text.len() > MAX_ROW_CHARS {
            let max_w = if self.wrap { self.wrap_width() } else { f32::INFINITY };
            let (glyphs, font) = (&mut self.glyphs, &self.font);
            ctx.fonts_mut(|fo| row_starts(&disp.text, max_w, MAX_ROW_CHARS, &mut |c| glyphs.width(fo, font, c)))
        } else {
            vec![0]
        };
        let v = Rc::new(LineVisual { disp, rows });
        self.visuals.insert(line, v.clone());
        v
    }

    fn row_job(&self, vis: &LineVisual, line: usize, row: usize) -> LayoutJob {
        let r = vis.row_range(row);
        let text = &vis.disp.text[r.clone()];
        let fg = self.theme.colors.fg;
        let fmt = |color: Color32, italic: bool, underline: bool| TextFormat {
            font_id: self.font.clone(),
            color,
            italics: italic,
            underline: if underline { Stroke::new(1.0, color) } else { Stroke::NONE },
            line_height: Some(self.row_h),
            ..Default::default()
        };
        let mut job = LayoutJob { break_on_newline: false, ..Default::default() };
        job.wrap.max_width = f32::INFINITY;
        let spans = self.hl.as_ref().and_then(|h| h.spans(line)).unwrap_or(&[]);
        let mut pos = r.start;
        for sp in spans {
            let s = vis.disp.to_display(sp.start as usize).clamp(r.start, r.end);
            let e = vis.disp.to_display(sp.end as usize).clamp(r.start, r.end);
            let (s, e) = (floor_boundary(&vis.disp.text, s), floor_boundary(&vis.disp.text, e));
            if e <= s || s < pos {
                continue;
            }
            if s > pos {
                job.append(&vis.disp.text[pos..s], 0.0, fmt(fg, false, false));
            }
            job.append(&vis.disp.text[s..e], 0.0, fmt(sp.color, sp.italic, sp.underline));
            pos = e;
        }
        if pos < r.end {
            job.append(&vis.disp.text[pos..r.end], 0.0, fmt(fg, false, false));
        }
        if text.is_empty() {
            job.append("", 0.0, fmt(fg, false, false));
        }
        job
    }

    fn row_galley(&mut self, ui: &egui::Ui, line: usize, row: usize) -> (Rc<LineVisual>, Arc<egui::Galley>) {
        let vis = self.visual(ui.ctx(), line);
        let job = self.row_job(&vis, line, row);
        let g = ui.painter().layout_job(job);
        (vis, g)
    }

    /// x of display byte `d` within `row` of a line visual.
    fn x_in_row(vis: &LineVisual, galley: &egui::Galley, row: usize, d: usize) -> f32 {
        let r = vis.row_range(row);
        let d = floor_boundary(&vis.disp.text, d.clamp(r.start, r.end));
        let idx = vis.disp.text[r.start..d].chars().count();
        galley.pos_from_cursor(CCursor::new(idx)).min.x
    }

    /// Global visual row and x of a buffer offset.
    fn caret_xy(&mut self, ui: &egui::Ui, off: usize) -> (usize, f32) {
        let buf = self.doc.buf();
        let off = buf.clamp(off);
        let line = buf.line_of(off);
        let in_line = off - buf.line_start(line);
        let vis = self.visual(ui.ctx(), line);
        let d = vis.disp.to_display(in_line);
        let row = vis.row_of(d).min(self.metrics.rows_of(line) - 1);
        let (_, g) = self.row_galley(ui, line, row);
        (self.metrics.line_top(line) + row, Self::x_in_row(&vis, &g, row, d))
    }

    /// Buffer offset at a global row and x (text coordinates).
    fn offset_at(&mut self, ui: &egui::Ui, grow: usize, x: f32) -> usize {
        let (line, row) = self.metrics.locate(grow);
        let (vis, g) = self.row_galley(ui, line, row);
        let r = vis.row_range(row);
        let idx = g.cursor_from_pos(Vec2::new(x, self.row_h * 0.5)).index.0;
        let row_text = &vis.disp.text[r.clone()];
        let mut d = r.start + row_text.char_indices().nth(idx).map_or(row_text.len(), |(i, _)| i);
        // Clicking past the end of a wrapped row lands before the next row's
        // first char, which is the same offset: keep it on this row's end.
        if row + 1 < vis.rows.len() && d >= r.end {
            d = prev_boundary(&vis.disp.text, r.end).max(r.start);
        }
        let b = vis.disp.to_buffer(d);
        let buf = self.doc.buf();
        buf.clamp(buf.line_start(line) + b.min(buf.line_len(line)))
    }

    /// Text-space position of a screen point: (global row, x).
    fn screen_to_text(&self, p: Pos2) -> (usize, f32) {
        let y = p.y - self.text_rect.top() + self.scroll.y;
        let row = (y / self.row_h).floor().max(0.0) as usize;
        let x = p.x - self.text_rect.left() - TEXT_PAD + self.scroll.x;
        (row.min(self.metrics.total_rows().saturating_sub(1)), x)
    }

    fn view_rows(&self) -> usize {
        ((self.text_rect.height() / self.row_h).floor() as usize).max(1)
    }

    fn content_height(&self) -> f32 {
        let rows = self.metrics.total_rows() as f32;
        rows * self.row_h + (self.text_rect.height() - self.row_h * 3.0).max(0.0)
    }

    fn content_width(&self) -> f32 {
        if self.wrap {
            return self.text_rect.width();
        }
        TEXT_PAD + (self.metrics.max_cols() as f32 + 4.0) * self.char_w
    }

    fn max_scroll(&self) -> Vec2 {
        Vec2::new(
            (self.content_width() - self.text_rect.width()).max(0.0),
            (self.content_height() - self.text_rect.height()).max(0.0),
        )
    }

    fn clamp_scroll(&mut self) {
        let m = self.max_scroll();
        self.scroll.x = self.scroll.x.clamp(0.0, m.x);
        self.scroll.y = self.scroll.y.clamp(0.0, m.y);
        if self.wrap {
            self.scroll.x = 0.0;
        }
    }

    fn apply_scroll_to(&mut self, ui: &egui::Ui) {
        let Some(mode) = self.scroll_to.take() else { return };
        if !self.text_rect.is_positive() {
            self.scroll_to = Some(mode);
            return;
        }
        let head = match self.vim_on {
            true => self.vim.block_cursor(self.doc.sel.head),
            false => self.doc.sel.head,
        };
        let (row, x) = self.caret_xy(ui, head);
        let top = row as f32 * self.row_h;
        let h = self.text_rect.height();
        match mode {
            ScrollTo::Center => self.scroll.y = top - (h - self.row_h) / 2.0,
            ScrollTo::Minimal => {
                let margin = (self.row_h * 2.0).min(h / 4.0);
                if top - margin < self.scroll.y {
                    self.scroll.y = top - margin;
                } else if top + self.row_h + margin > self.scroll.y + h {
                    self.scroll.y = top + self.row_h + margin - h;
                }
            }
        }
        if !self.wrap {
            let w = self.text_rect.width() - TEXT_PAD;
            let margin = self.char_w * 4.0;
            if x - margin < self.scroll.x {
                self.scroll.x = (x - margin).max(0.0);
            } else if x + margin > self.scroll.x + w {
                self.scroll.x = x + margin - w;
            }
        }
        self.clamp_scroll();
    }

    // ------------------------------------------------------------ editing helpers

    fn editable(&self) -> bool {
        !self.read_only
    }

    fn apply_plan(&mut self, plan: Option<EditPlan>, kind: EditKind, now: f64) -> bool {
        let Some(plan) = plan else { return false };
        if !self.editable() {
            return false;
        }
        self.doc.apply(plan.edits, plan.sel, kind, now);
        self.after_move();
        true
    }

    fn after_move(&mut self) {
        self.scroll_to = Some(ScrollTo::Minimal);
    }

    fn set_sel(&mut self, sel: Selection) {
        self.doc.set_selection(sel);
        self.after_move();
    }

    fn move_to(&mut self, to: usize, extend: bool) {
        let anchor = if extend { self.doc.sel.anchor } else { to };
        self.set_sel(Selection::new(anchor, to));
        self.preferred_x = None;
    }

    /// Insert typed/pasted text, replacing the selection.
    fn insert_text(&mut self, s: &str, kind: EditKind, now: f64) {
        if !self.editable() || s.is_empty() {
            return;
        }
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let r = self.doc.sel.range();
        let caret = r.start + s.len();
        self.doc.apply(vec![(r, s)], Selection::caret(caret), kind, now);
        self.after_move();
    }

    fn move_vertical(&mut self, ui: &egui::Ui, delta: isize, extend: bool) {
        let head = self.doc.sel.head;
        let (row, x) = self.caret_xy(ui, head);
        let x = self.preferred_x.unwrap_or(x);
        let total = self.metrics.total_rows() as isize;
        let target = row as isize + delta;
        let off = if target < 0 {
            0
        } else if target >= total {
            self.doc.buf().len()
        } else {
            self.offset_at(ui, target as usize, x)
        };
        let anchor = if extend { self.doc.sel.anchor } else { off };
        self.doc.set_selection(Selection::new(anchor, off));
        self.preferred_x = Some(x);
        self.after_move();
    }

    fn copy_text(&self) -> Option<String> {
        let r = self.doc.sel.range();
        let buf = self.doc.buf();
        if r.is_empty() {
            // Copy the whole line, like other editors.
            let line = buf.line_of(r.start);
            return Some(format!("{}\n", buf.line(line)));
        }
        Some(buf.text()[r].to_string())
    }

    fn cut(&mut self, ui: &egui::Ui, now: f64) {
        let Some(t) = self.copy_text() else { return };
        ui.ctx().copy_text(t);
        if !self.editable() {
            return;
        }
        let r = self.doc.sel.range();
        let range = if r.is_empty() {
            let buf = self.doc.buf();
            let line = buf.line_of(r.start);
            let end = if line + 1 < buf.line_count() { buf.line_start(line + 1) } else { buf.len() };
            let start = if line + 1 >= buf.line_count() && line > 0 { buf.line_end(line - 1) } else { buf.line_start(line) };
            start..end
        } else {
            r
        };
        let start = range.start;
        self.doc.apply(vec![(range, String::new())], Selection::caret(start), EditKind::Other, now);
        self.after_move();
    }

    fn select_all(&mut self) {
        let len = self.doc.buf().len();
        self.doc.set_selection(Selection::new(0, len));
        if self.vim_on {
            let sel = self.doc.sel;
            let mut host = Host::new(&mut self.doc, self.indent, 20, self.read_only);
            self.vim.sync_selection(sel, &mut host);
        }
    }

    fn undo(&mut self) {
        if self.doc.undo() {
            self.after_move();
        }
    }

    fn redo(&mut self) {
        if self.doc.redo() {
            self.after_move();
        }
    }

    // ------------------------------------------------------------ completion

    fn refilter_completion(&mut self) {
        let caret = self.doc.sel.head;
        let text = self.doc.text();
        if caret < self.completion.anchor || self.doc.buf().line_of(caret) != self.completion.line {
            self.completion.close();
            return;
        }
        let prefix = &text[self.completion.anchor..caret];
        if prefix.contains(|c: char| !is_word_char(c)) {
            self.completion.close();
            return;
        }
        self.completion.filtered = lsp_ui::filter_items(&self.completion.items, prefix);
        self.completion.open = !self.completion.filtered.is_empty();
        self.completion.selected = self.completion.selected.min(self.completion.filtered.len().saturating_sub(1));
    }

    fn request_completion(&mut self, manual: bool) {
        let caret = self.doc.sel.head;
        let buf = self.doc.buf();
        self.completion.anchor = lsp_ui::word_start(buf.text(), caret);
        self.completion.line = buf.line_of(caret);
        self.completion.pending = true;
        self.completion.due = Some(Instant::now() + if manual { Duration::ZERO } else { COMPLETION_DELAY });
    }

    fn accept_completion(&mut self, now: f64) {
        let Some(&i) = self.completion.filtered.get(self.completion.selected) else {
            self.completion.close();
            return;
        };
        let Some(item) = self.completion.items.get(i).cloned() else { return };
        let e = lsp_ui::completion_edit(self.doc.buf(), self.doc.sel.head, &item);
        self.completion.close();
        if self.editable() {
            self.doc.apply(vec![(e.range, e.text)], Selection::caret(e.caret), EditKind::Other, now);
            self.doc.seal_undo();
            self.after_move();
        }
    }

    /// Keys for the open popup. Returns true if consumed.
    fn completion_key(&mut self, key: Key, mods: egui::Modifiers, now: f64) -> bool {
        if !self.completion.open || mods.command || mods.alt {
            return false;
        }
        let n = self.completion.filtered.len();
        match key {
            Key::ArrowDown => self.completion.selected = (self.completion.selected + 1) % n.max(1),
            Key::ArrowUp => self.completion.selected = (self.completion.selected + n.max(1) - 1) % n.max(1),
            Key::PageDown => self.completion.selected = (self.completion.selected + 8).min(n.saturating_sub(1)),
            Key::PageUp => self.completion.selected = self.completion.selected.saturating_sub(8),
            Key::Enter | Key::Tab if !mods.shift => self.accept_completion(now),
            Key::Escape => self.completion.close(),
            _ => return false,
        }
        true
    }

    // ------------------------------------------------------------ input

    fn focus(&mut self, ui: &egui::Ui, id: egui::Id, resp: &egui::Response, active: bool) {
        let focused = ui.memory(|m| m.focused());
        let clicked = resp.clicked() || resp.drag_started();
        if active && (clicked || (focused.is_none() && self.goto.is_none() && !self.find.focus_query)) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        if !active && focused == Some(id) {
            ui.memory_mut(|m| m.surrender_focus(id));
        }
        self.has_focus = ui.memory(|m| m.has_focus(id));
        if self.has_focus {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                )
            });
        }
    }

    fn keyboard(&mut self, ui: &egui::Ui, f: &Frame, now: f64) {
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            self.ensure_layout(ui.ctx());
            if self.vim_on {
                let was_normal = self.vim.mode() == Mode::Normal && self.vim.pending_keys().is_empty() && self.vim.cmdline().is_none();
                let esc = matches!(ev, Event::Key { key: Key::Escape, pressed: true, .. });
                if self.vim_event(ui, &ev, f, now) {
                    if esc && was_normal {
                        self.find.open = false;
                        self.goto = None;
                    }
                    continue;
                }
                let is_key = matches!(ev, Event::Key { pressed: true, .. } | Event::Copy | Event::Cut | Event::Paste(_));
                self.event(ui, ev, f, now);
                if is_key && self.vim.mode() != Mode::Insert {
                    // Editor commands (undo, select all…) may leave the caret
                    // where normal mode can't be.
                    self.sync_vim_selection();
                }
                continue;
            }
            self.event(ui, ev, f, now);
        }
    }

    /// Route an event through vim. Returns true if vim consumed it.
    fn vim_event(&mut self, ui: &egui::Ui, ev: &Event, f: &Frame, now: f64) -> bool {
        let mode = self.vim.mode();
        let in_cmdline = self.vim.cmdline().is_some();
        let mac = cfg!(target_os = "macos");
        let keys: Vec<VimKey> = match ev {
            Event::Text(t) if mode == Mode::Insert && !in_cmdline => vec![VimKey::Text(t.clone())],
            Event::Text(t) => t.chars().filter(|c| !c.is_control()).map(VimKey::Char).collect(),
            Event::Paste(t) if mode == Mode::Insert => vec![VimKey::Text(t.clone())],
            Event::Paste(t) if in_cmdline => vec![VimKey::Text(t.replace(['\n', '\r'], " "))],
            Event::Ime(egui::ImeEvent::Commit(t)) if mode == Mode::Insert => vec![VimKey::Text(t.clone())],
            Event::Key { key, pressed: true, modifiers: m, .. } => {
                if self.completion.open && mode == Mode::Insert && matches!(key, Key::Escape | Key::Enter | Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown) {
                    return false;
                }
                let letter = key_letter(*key);
                let ctrl_letter = m.ctrl && !m.alt && !(mac && m.command) && letter.is_some();
                if ctrl_letter {
                    let l = letter.unwrap_or('x');
                    let vim_ctrl = matches!(l, 'r' | 'd' | 'u' | 'f' | 'b' | 'n' | 'p' | 'j' | 'c' | 'i');
                    if mac || (vim_ctrl && mode != Mode::Insert) || in_cmdline {
                        vec![VimKey::Ctrl(l)]
                    } else {
                        return false;
                    }
                } else if *key == Key::OpenBracket && m.ctrl && !m.command {
                    vec![VimKey::Esc]
                } else if m.command || m.alt {
                    return false;
                } else {
                    match key {
                        Key::Escape => vec![VimKey::Esc],
                        Key::Enter => vec![VimKey::Enter],
                        Key::Backspace => vec![VimKey::Backspace],
                        Key::Delete => vec![VimKey::Delete],
                        Key::Tab if !m.shift => vec![VimKey::Tab],
                        Key::ArrowUp if !m.shift => vec![VimKey::Up],
                        Key::ArrowDown if !m.shift => vec![VimKey::Down],
                        Key::ArrowLeft if !m.shift => vec![VimKey::Left],
                        Key::ArrowRight if !m.shift => vec![VimKey::Right],
                        Key::Home if !m.shift => vec![VimKey::Home],
                        Key::End if !m.shift => vec![VimKey::End],
                        Key::PageUp => vec![VimKey::PageUp],
                        Key::PageDown => vec![VimKey::PageDown],
                        _ => return false,
                    }
                }
            }
            _ => return false,
        };
        if keys.is_empty() {
            return mode != Mode::Insert;
        }
        let page = self.view_rows();
        let mut handled = false;
        let mut requests = Vec::new();
        for k in keys {
            let mut host = Host::new(&mut self.doc, self.indent, page, self.read_only);
            let r = self.vim.handle_key(k, &mut host);
            handled |= r.handled;
            requests.extend(r.requests);
        }
        for r in requests {
            match r {
                VimRequest::Save => self.actions.push(Action::Save),
                VimRequest::Close => self.actions.push(Action::Close),
                VimRequest::SaveClose => self.actions.extend([Action::Save, Action::Close]),
                VimRequest::ForceClose => self.actions.push(Action::ForceClose),
            }
        }
        if handled {
            self.completion.close();
            self.after_move();
            self.preferred_x = None;
            let _ = (ui, f, now);
        }
        handled
    }

    fn event(&mut self, ui: &egui::Ui, ev: Event, f: &Frame, now: f64) {
        let mac = cfg!(target_os = "macos");
        match ev {
            Event::Copy => {
                if let Some(t) = self.copy_text() {
                    ui.ctx().copy_text(t);
                }
            }
            Event::Cut => self.cut(ui, now),
            Event::Paste(t) => {
                self.insert_text(&t, EditKind::Other, now);
                self.doc.seal_undo();
                self.completion.close();
            }
            Event::Text(t) => {
                if std::mem::take(&mut self.suppress_text) {
                    return;
                }
                self.type_text(&t, f, now)
            }
            Event::Ime(ime) => match ime {
                egui::ImeEvent::Preedit { text, .. } => self.preedit = text,
                egui::ImeEvent::Commit(t) => {
                    self.preedit.clear();
                    self.type_text(&t, f, now);
                }
                _ => {}
            },
            Event::Key { key, pressed: true, modifiers: m, .. } => {
                self.suppress_text = false;
                if self.completion_key(key, m, now) {
                    return;
                }
                let before = (self.doc.version(), self.doc.sel, self.actions.len(), self.find.open, self.goto.is_some());
                self.key(ui, key, m, f, now, mac);
                let after = (self.doc.version(), self.doc.sel, self.actions.len(), self.find.open, self.goto.is_some());
                // Option+key on macOS also produces a text event: drop it when
                // the key did something.
                self.suppress_text = m.alt && before != after;
            }
            _ => {}
        }
    }

    fn type_text(&mut self, t: &str, f: &Frame, now: f64) {
        let t: String = t.chars().filter(|c| !c.is_control() || *c == '\t').collect();
        if t.is_empty() || !self.editable() {
            return;
        }
        let mut chars = t.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let plan = ops::type_char(self.doc.buf(), self.doc.sel, c, self.indent);
            self.apply_plan(Some(plan), EditKind::Typing, now);
        } else {
            self.insert_text(&t, EditKind::Typing, now);
        }
        // Completion: refilter an open popup, or trigger.
        let caret = self.doc.sel.head;
        let buf = self.doc.buf();
        let ls = buf.line_start(buf.line_of(caret));
        let before = &buf.text()[ls..caret];
        if self.completion.open || self.completion.pending {
            if t.chars().all(is_word_char) {
                if self.completion.open {
                    self.refilter_completion();
                }
                return;
            }
            self.completion.close();
        }
        if f.lsp && lsp_ui::auto_trigger(before, &t) {
            self.request_completion(false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn key(&mut self, ui: &egui::Ui, key: Key, m: egui::Modifiers, f: &Frame, now: f64, mac: bool) {
        let cmd = m.command;
        let word = if mac { m.alt } else { m.ctrl };
        let shift = m.shift;
        let sel = self.doc.sel;
        let text_len = self.doc.buf().len();
        match key {
            Key::ArrowLeft | Key::ArrowRight => {
                let left = key == Key::ArrowLeft;
                let head = sel.head;
                let to = if mac && cmd {
                    let buf = self.doc.buf();
                    if left {
                        ops::smart_home(buf, head)
                    } else {
                        buf.line_end(buf.line_of(head))
                    }
                } else if word {
                    if left {
                        ops::word_left(self.doc.text(), head)
                    } else {
                        ops::word_right(self.doc.text(), head)
                    }
                } else if !sel.is_empty() && !shift {
                    let r = sel.range();
                    if left {
                        r.start
                    } else {
                        r.end
                    }
                } else if left {
                    prev_boundary(self.doc.text(), head)
                } else {
                    next_boundary(self.doc.text(), head)
                };
                self.move_to(to, shift);
            }
            Key::ArrowUp | Key::ArrowDown => {
                let up = key == Key::ArrowUp;
                if m.alt && !cmd && !m.ctrl {
                    let plan = ops::move_lines(self.doc.buf(), sel, up);
                    self.apply_plan(plan, EditKind::Other, now);
                    self.doc.seal_undo();
                } else if mac && cmd {
                    self.move_to(if up { 0 } else { text_len }, shift);
                } else if !mac && m.ctrl && !shift {
                    self.scroll.y += if up { -self.row_h } else { self.row_h };
                } else {
                    self.move_vertical(ui, if up { -1 } else { 1 }, shift);
                }
            }
            Key::Home | Key::End => {
                let home = key == Key::Home;
                let to = if cmd || m.ctrl {
                    if home {
                        0
                    } else {
                        text_len
                    }
                } else {
                    let buf = self.doc.buf();
                    if home {
                        ops::smart_home(buf, sel.head)
                    } else {
                        buf.line_end(buf.line_of(sel.head))
                    }
                };
                self.move_to(to, shift);
            }
            Key::PageUp | Key::PageDown => {
                let n = self.view_rows().saturating_sub(1).max(1) as isize;
                let d = if key == Key::PageUp { -n } else { n };
                self.scroll.y += d as f32 * self.row_h;
                self.move_vertical(ui, d, shift);
            }
            Key::Backspace => {
                let plan = if (mac && cmd) && sel.is_empty() {
                    let buf = self.doc.buf();
                    let ls = buf.line_start(buf.line_of(sel.head));
                    ops::delete_to(buf, sel, ls)
                } else if word && sel.is_empty() {
                    ops::delete_to(self.doc.buf(), sel, ops::word_left(self.doc.text(), sel.head))
                } else {
                    ops::backspace(self.doc.buf(), sel, self.indent)
                };
                self.apply_plan(plan, EditKind::Deleting, now);
                if self.completion.open {
                    self.refilter_completion();
                }
            }
            Key::Delete => {
                let plan = if word && sel.is_empty() {
                    ops::delete_to(self.doc.buf(), sel, ops::word_right(self.doc.text(), sel.head))
                } else {
                    ops::delete_forward(self.doc.buf(), sel)
                };
                self.apply_plan(plan, EditKind::Deleting, now);
                self.completion.close();
            }
            Key::Enter if !cmd => {
                let plan = ops::newline(self.doc.buf(), sel, self.indent, self.colon_indents);
                self.apply_plan(Some(plan), EditKind::Other, now);
                self.completion.close();
            }
            Key::Tab if !cmd && !m.ctrl => {
                let plan = if shift {
                    ops::outdent(self.doc.buf(), sel, self.indent)
                } else {
                    ops::tab(self.doc.buf(), sel, self.indent)
                };
                self.apply_plan(plan, EditKind::Other, now);
            }
            Key::Escape => {
                if self.completion.open || self.completion.pending {
                    self.completion.close();
                } else if self.find.open {
                    self.find.open = false;
                } else if self.goto.is_some() {
                    self.goto = None;
                } else if !sel.is_empty() {
                    self.move_to(sel.head, false);
                }
            }
            Key::A if cmd && !shift => self.select_all(),
            Key::Z if cmd && !shift => self.undo(),
            Key::Z if cmd && shift => self.redo(),
            Key::Y if cmd && !mac => self.redo(),
            Key::Slash if cmd => {
                let plan = ops::toggle_comment(self.doc.buf(), sel, &self.comment);
                self.apply_plan(plan, EditKind::Other, now);
                self.doc.seal_undo();
            }
            Key::CloseBracket if cmd && !shift => {
                let plan = ops::indent(self.doc.buf(), sel, self.indent);
                self.apply_plan(plan, EditKind::Other, now);
            }
            Key::OpenBracket if cmd && !shift => {
                let plan = ops::outdent(self.doc.buf(), sel, self.indent);
                self.apply_plan(plan, EditKind::Other, now);
            }
            Key::L if cmd && !shift => {
                let buf = self.doc.buf();
                let r = sel.range();
                let (l1, l2) = (buf.line_of(r.start), buf.line_of(r.end));
                let end = if l2 + 1 < buf.line_count() { buf.line_start(l2 + 1) } else { buf.len() };
                self.set_sel(Selection::new(buf.line_start(l1), end));
            }
            Key::S if cmd && !shift => self.actions.push(Action::Save),
            Key::F if cmd && m.alt => self.open_find(true),
            Key::F if cmd && !shift => self.open_find(false),
            Key::H if m.ctrl && !mac && !shift => self.open_find(true),
            Key::G if cmd && !shift => self.open_goto(),
            Key::F if m.alt && shift && !cmd => self.actions.push(Action::Format),
            Key::F3 => self.find_step(ui, !shift),
            Key::F8 => self.jump_diagnostic(f.diagnostics, !shift),
            Key::F12 => self.actions.push(Action::Definition(sel.head)),
            Key::Space if m.ctrl && f.lsp => self.request_completion(true),
            _ => {}
        }
    }

    fn mouse(&mut self, ui: &egui::Ui, resp: &egui::Response, f: &Frame) {
        let (pointer, mods) = ui.input(|i| (i.pointer.interact_pos(), i.modifiers));
        let in_gutter = pointer.is_some_and(|p| self.gutter_rect.contains(p));
        // Not `is_pointer_button_down_on`: a fast click can press and release
        // within one frame.
        let on_scrollbar = pointer.is_some_and(|p| p.x >= self.text_rect.right() - 10.0 || p.y >= self.text_rect.bottom() - 10.0 && !self.wrap && self.content_width() > self.text_rect.width());
        let pressed = ui.input(|i| i.pointer.primary_pressed()) && resp.contains_pointer() && !on_scrollbar;
        if resp.hovered() {
            let hover = ui.input(|i| i.pointer.hover_pos());
            if hover.is_some_and(|p| self.text_rect.contains(p)) {
                ui.ctx().set_cursor_icon(if mods.command { egui::CursorIcon::PointingHand } else { egui::CursorIcon::Text });
            }
        }
        if pressed {
            if let Some(p) = pointer {
                if self.text_rect.contains(p) || in_gutter {
                    self.completion.close();
                    if in_gutter {
                        let (row, _) = self.screen_to_text(p);
                        let (line, _) = self.metrics.locate(row);
                        let buf = self.doc.buf();
                        let end = if line + 1 < buf.line_count() { buf.line_start(line + 1) } else { buf.len() };
                        let start = buf.line_start(line);
                        self.doc.set_selection(Selection::new(start, end));
                        self.drag = Some(Drag::Gutter(line));
                    } else {
                        let (row, x) = self.screen_to_text(p);
                        let off = self.offset_at(ui, row, x);
                        if mods.command && f.lsp {
                            self.doc.set_caret(off);
                            self.actions.push(Action::Definition(off));
                            self.drag = None;
                        } else {
                            let anchor = if mods.shift { self.doc.sel.anchor } else { off };
                            self.doc.set_selection(Selection::new(anchor, off));
                            self.drag = Some(Drag::Text);
                        }
                    }
                    self.preferred_x = None;
                    self.doc.seal_undo();
                }
            }
        }
        if resp.double_clicked() && !in_gutter {
            if let Some(p) = pointer {
                let (row, x) = self.screen_to_text(p);
                let off = self.offset_at(ui, row, x);
                let r = ops::word_range_at(self.doc.text(), off);
                self.doc.set_selection(Selection::new(r.start, r.end));
                self.drag = Some(Drag::Word(r.start, r.end));
            }
        }
        if resp.triple_clicked() && !in_gutter {
            let buf = self.doc.buf();
            let line = buf.line_of(self.doc.sel.head);
            let end = if line + 1 < buf.line_count() { buf.line_start(line + 1) } else { buf.len() };
            let start = buf.line_start(line);
            self.doc.set_selection(Selection::new(start, end));
            self.drag = None;
        }
        let down = ui.input(|i| i.pointer.primary_down());
        if !down {
            if self.drag.is_some_and(|d| matches!(d, Drag::Text | Drag::Word(..) | Drag::Gutter(_))) && self.vim_on {
                self.sync_vim_selection();
            }
            if matches!(self.drag, Some(Drag::Text | Drag::Word(..) | Drag::Gutter(_))) {
                self.drag = None;
            }
        }
        if let (Some(d), true, Some(p)) = (self.drag, down, ui.input(|i| i.pointer.interact_pos())) {
            if matches!(d, Drag::Text | Drag::Word(..) | Drag::Gutter(_)) {
                // Auto-scroll when dragging past the edges.
                let r = self.text_rect;
                let dt = ui.input(|i| i.stable_dt).min(0.1);
                if p.y < r.top() {
                    self.scroll.y -= (r.top() - p.y) * 12.0 * dt;
                    ui.ctx().request_repaint();
                } else if p.y > r.bottom() {
                    self.scroll.y += (p.y - r.bottom()) * 12.0 * dt;
                    ui.ctx().request_repaint();
                }
                if !self.wrap && p.x > r.right() {
                    self.scroll.x += (p.x - r.right()) * 12.0 * dt;
                    ui.ctx().request_repaint();
                } else if !self.wrap && p.x < r.left() && self.scroll.x > 0.0 {
                    self.scroll.x -= (r.left() - p.x) * 12.0 * dt;
                    ui.ctx().request_repaint();
                }
                self.clamp_scroll();
                let (row, x) = self.screen_to_text(p);
                let off = self.offset_at(ui, row, x);
                match d {
                    Drag::Text => {
                        let anchor = self.doc.sel.anchor;
                        self.doc.set_selection(Selection::new(anchor, off));
                    }
                    Drag::Word(s, e) => {
                        let w = ops::word_range_at(self.doc.text(), off);
                        let sel = if off < s { Selection::new(e, w.start) } else { Selection::new(s, w.end.max(e)) };
                        self.doc.set_selection(sel);
                    }
                    Drag::Gutter(anchor_line) => {
                        let buf = self.doc.buf();
                        let line = buf.line_of(off);
                        let next = |l: usize| if l + 1 < buf.line_count() { buf.line_start(l + 1) } else { buf.len() };
                        let sel = if line >= anchor_line {
                            Selection::new(buf.line_start(anchor_line), next(line))
                        } else {
                            Selection::new(next(anchor_line), buf.line_start(line))
                        };
                        self.doc.set_selection(sel);
                    }
                    _ => {}
                }
            }
        }
        if pressed && self.vim_on && matches!(self.drag, Some(Drag::Text)) {
            self.sync_vim_selection();
        }
    }

    fn sync_vim_selection(&mut self) {
        let sel = self.doc.sel;
        let mut host = Host::new(&mut self.doc, self.indent, 20, self.read_only);
        self.vim.sync_selection(sel, &mut host);
    }

    fn wheel(&mut self, ui: &egui::Ui, resp: &egui::Response) {
        if !resp.hovered() && !resp.contains_pointer() {
            return;
        }
        let d = ui.input(|i| i.smooth_scroll_delta);
        if d != Vec2::ZERO {
            self.scroll -= d;
            if self.wrap {
                self.scroll.x = 0.0;
            }
            self.clamp_scroll();
            ui.ctx().input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            self.hover = Hover::default();
        }
    }

    fn scrollbars(&mut self, ui: &egui::Ui, id: egui::Id, colors: &Theme) {
        let r = self.text_rect;
        let content_h = self.content_height();
        if content_h > r.height() + 0.5 {
            let track = Rect::from_min_max(Pos2::new(r.right() - 10.0, r.top()), Pos2::new(r.right(), r.bottom()));
            let resp = ui.interact(track, id.with("vbar"), Sense::click_and_drag());
            let thumb_h = (r.height() / content_h * r.height()).max(24.0).min(r.height());
            let max = self.max_scroll().y.max(1.0);
            let ty = r.top() + (self.scroll.y / max) * (r.height() - thumb_h);
            let thumb = Rect::from_min_size(Pos2::new(track.left(), ty), Vec2::new(10.0, thumb_h));
            if resp.drag_started() || (resp.is_pointer_button_down_on() && self.drag.is_none()) {
                if let Some(p) = resp.interact_pointer_pos() {
                    let grab = if thumb.contains(p) { p.y - ty } else { thumb_h / 2.0 };
                    self.drag = Some(Drag::VBar(grab));
                }
            }
            if let (Some(Drag::VBar(grab)), Some(p)) = (self.drag, resp.interact_pointer_pos()) {
                if resp.dragged() || resp.is_pointer_button_down_on() {
                    let t = ((p.y - grab - r.top()) / (r.height() - thumb_h).max(1.0)).clamp(0.0, 1.0);
                    self.scroll.y = t * max;
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) && matches!(self.drag, Some(Drag::VBar(_))) {
                self.drag = None;
            }
            let hot = resp.hovered() || matches!(self.drag, Some(Drag::VBar(_)));
            let w = if hot { 8.0 } else { 4.0 };
            let draw = Rect::from_min_size(Pos2::new(r.right() - w - 2.0, ty), Vec2::new(w, thumb_h));
            let c = if hot { colors.text_dim.0 } else { colors.text_faint.0 };
            ui.painter().rect_filled(draw, w / 2.0, c.gamma_multiply(0.7));
        }
        let content_w = self.content_width();
        if !self.wrap && content_w > r.width() + 0.5 {
            let track = Rect::from_min_max(Pos2::new(r.left(), r.bottom() - 10.0), Pos2::new(r.right() - 10.0, r.bottom()));
            let resp = ui.interact(track, id.with("hbar"), Sense::click_and_drag());
            let tw = track.width();
            let thumb_w = (r.width() / content_w * tw).max(24.0).min(tw);
            let max = self.max_scroll().x.max(1.0);
            let tx = track.left() + (self.scroll.x / max) * (tw - thumb_w);
            let thumb = Rect::from_min_size(Pos2::new(tx, track.top()), Vec2::new(thumb_w, 10.0));
            if resp.drag_started() || (resp.is_pointer_button_down_on() && self.drag.is_none()) {
                if let Some(p) = resp.interact_pointer_pos() {
                    let grab = if thumb.contains(p) { p.x - tx } else { thumb_w / 2.0 };
                    self.drag = Some(Drag::HBar(grab));
                }
            }
            if let (Some(Drag::HBar(grab)), Some(p)) = (self.drag, resp.interact_pointer_pos()) {
                if resp.dragged() || resp.is_pointer_button_down_on() {
                    let t = ((p.x - grab - track.left()) / (tw - thumb_w).max(1.0)).clamp(0.0, 1.0);
                    self.scroll.x = t * max;
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) && matches!(self.drag, Some(Drag::HBar(_))) {
                self.drag = None;
            }
            let hot = resp.hovered() || matches!(self.drag, Some(Drag::HBar(_)));
            let h = if hot { 8.0 } else { 4.0 };
            let draw = Rect::from_min_size(Pos2::new(tx, r.bottom() - h - 2.0), Vec2::new(thumb_w, h));
            let c = if hot { colors.text_dim.0 } else { colors.text_faint.0 };
            ui.painter().rect_filled(draw, h / 2.0, c.gamma_multiply(0.7));
        }
    }

    // ------------------------------------------------------------ find

    fn find_step(&mut self, ui: &egui::Ui, forward: bool) {
        self.find.refresh(self.doc.text(), self.doc.version());
        let r = self.doc.sel.range();
        let idx = if forward { self.find.next_from(r.start + usize::from(!r.is_empty())) } else { self.find.prev_from(r.start) };
        self.select_match(idx);
        let _ = ui;
    }

    fn select_match(&mut self, idx: Option<usize>) {
        self.find.current = idx;
        if let Some(m) = idx.and_then(|i| self.find.matches.get(i)).cloned() {
            self.doc.set_selection(Selection::new(m.start, m.end));
            self.scroll_to = Some(ScrollTo::Center);
            if self.vim_on {
                let sel = self.doc.sel;
                let mut host = Host::new(&mut self.doc, self.indent, 20, self.read_only);
                self.vim.sync_selection(sel, &mut host);
            }
        }
    }

    fn replace_current(&mut self, now: f64) {
        if !self.editable() {
            return;
        }
        self.find.refresh(self.doc.text(), self.doc.version());
        let r = self.doc.sel.range();
        let cur = self.find.matches.iter().position(|m| *m == r);
        match (cur, self.find.regex().cloned()) {
            (Some(i), Some(re)) => {
                let m = self.find.matches[i].clone();
                let rep = find::replacement_for(self.doc.text(), &m, &re, &self.find.replacement, self.find.opts.regex);
                let caret = m.start + rep.len();
                self.doc.apply(vec![(m, rep)], Selection::caret(caret), EditKind::Other, now);
                self.doc.seal_undo();
                self.find.refresh(self.doc.text(), self.doc.version());
                let next = self.find.next_from(caret);
                self.select_match(next);
            }
            _ => {
                let next = self.find.next_from(r.start);
                self.select_match(next);
            }
        }
    }

    fn replace_all(&mut self, now: f64) -> usize {
        if !self.editable() {
            return 0;
        }
        self.find.refresh(self.doc.text(), self.doc.version());
        let Some(re) = self.find.regex().cloned() else { return 0 };
        // Use every match (not just the display-limited set).
        let all = find::find_all(self.doc.text(), &re, self.find.opts.whole_word, usize::MAX);
        let n = all.len();
        if let Some((range, text)) = find::replace_all(self.doc.text(), &all, &re, &self.find.replacement, self.find.opts.regex) {
            let caret = range.start;
            self.doc.apply(vec![(range, text)], Selection::caret(caret), EditKind::Other, now);
            self.doc.seal_undo();
            self.after_move();
        }
        n
    }

    fn find_bar(&mut self, ui: &mut egui::Ui, rect: Rect, app: &Theme, now: f64) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(8.0, 3.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        ui.painter().rect_filled(rect, 0.0, app.panel.0);
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, app.border.0));
        let ui = &mut child;
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
        let small = |s: &str, on: bool| egui::RichText::new(s).size(12.0).color(if on { app.text.0 } else { app.text_faint.0 });
        let mut step: Option<bool> = None;
        let mut close = false;
        let mut do_replace = false;
        let mut do_replace_all = false;
        let field_w = (rect.width() - 300.0).clamp(120.0, 420.0);
        ui.horizontal(|ui| {
            let toggle = if self.find.replace_open { egui_phosphor::regular::CARET_DOWN } else { egui_phosphor::regular::CARET_RIGHT };
            if ui.add(egui::Button::new(small(toggle, true)).frame(false)).on_hover_text("Toggle replace").clicked() {
                self.find.replace_open = !self.find.replace_open;
            }
            let before = self.find.query.clone();
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.find.query)
                    .hint_text("Find")
                    .desired_width(field_w)
                    .font(egui::TextStyle::Monospace),
            );
            if self.find.focus_query {
                self.find.focus_query = false;
                resp.request_focus();
                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                    let n = self.find.query.chars().count();
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::two(CCursor::new(0), CCursor::new(n))));
                    st.store(ui.ctx(), resp.id);
                }
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                step = Some(!ui.input(|i| i.modifiers.shift));
                resp.request_focus();
                self.swallow_keys = true;
            }
            if (resp.has_focus() || resp.lost_focus()) && ui.input(|i| i.key_pressed(Key::Escape)) {
                close = true;
                self.swallow_keys = true;
            }
            if before != self.find.query {
                self.find_jump = true;
            }
            for (label, tip, flag) in [
                ("Aa", "Match case", &mut self.find.opts.case_sensitive),
                ("ab", "Whole word", &mut self.find.opts.whole_word),
                (".*", "Regular expression", &mut self.find.opts.regex),
            ] {
                let r = ui.add(egui::Button::new(small(label, *flag)).frame(*flag).min_size(Vec2::new(22.0, 20.0))).on_hover_text(tip);
                if r.clicked() {
                    *flag = !*flag;
                    self.find_jump = true;
                }
            }
            self.find.refresh(self.doc.text(), self.doc.version());
            let label = if let Some(e) = &self.find.error {
                egui::RichText::new(e).size(11.5).color(app.error.0)
            } else if self.find.query.is_empty() {
                egui::RichText::new("").size(11.5)
            } else if self.find.matches.is_empty() {
                egui::RichText::new("No results").size(11.5).color(app.text_dim.0)
            } else {
                let total = if self.find.truncated { format!("{}+", self.find.matches.len()) } else { self.find.matches.len().to_string() };
                let s = match self.find.current {
                    Some(i) => format!("{} of {total}", i + 1),
                    None => format!("{total} found"),
                };
                egui::RichText::new(s).size(11.5).color(app.text_dim.0)
            };
            ui.add(egui::Label::new(label).truncate());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(small(egui_phosphor::regular::X, true)).frame(false)).on_hover_text("Close (Esc)").clicked() {
                    close = true;
                }
                if ui.add(egui::Button::new(small(egui_phosphor::regular::ARROW_DOWN, true)).frame(false)).on_hover_text("Next (Enter)").clicked() {
                    step = Some(true);
                }
                if ui.add(egui::Button::new(small(egui_phosphor::regular::ARROW_UP, true)).frame(false)).on_hover_text("Previous (Shift+Enter)").clicked() {
                    step = Some(false);
                }
            });
        });
        if self.find.replace_open {
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                let resp = ui.add_enabled(
                    self.editable(),
                    egui::TextEdit::singleline(&mut self.find.replacement)
                        .hint_text(if self.find.opts.regex { "Replace ($1 for groups)" } else { "Replace" })
                        .desired_width(field_w)
                        .font(egui::TextStyle::Monospace),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    do_replace = true;
                    resp.request_focus();
                    self.swallow_keys = true;
                }
                if (resp.has_focus() || resp.lost_focus()) && ui.input(|i| i.key_pressed(Key::Escape)) {
                    close = true;
                    self.swallow_keys = true;
                }
                let enabled = self.editable() && !self.find.matches.is_empty();
                if ui.add_enabled(enabled, egui::Button::new(small("Replace", true))).clicked() {
                    do_replace = true;
                }
                if ui.add_enabled(enabled, egui::Button::new(small("All", true))).on_hover_text("Replace all").clicked() {
                    do_replace_all = true;
                }
            });
        }
        if self.find_jump {
            self.find_jump = false;
            self.find.refresh(self.doc.text(), self.doc.version());
            let from = self.doc.sel.range().start;
            let idx = self.find.next_from(from);
            self.select_match(idx);
        }
        if let Some(fwd) = step {
            self.find_step(ui, fwd);
        }
        if do_replace {
            self.replace_current(now);
        }
        if do_replace_all {
            self.replace_all(now);
        }
        if close {
            self.find.open = false;
            self.find.current = None;
        }
    }

    fn goto_bar(&mut self, ui: &mut egui::Ui, rect: Rect, app: &Theme) {
        let Some(mut s) = self.goto.take() else { return };
        ui.painter().rect_filled(rect, 0.0, app.panel.0);
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, app.border.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(10.0, 3.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let n = self.doc.buf().line_count();
        child.label(egui::RichText::new("Go to line").size(12.0).color(app.text_dim.0));
        let resp = child.add(egui::TextEdit::singleline(&mut s).hint_text(format!("1–{n}  (line:col)")).desired_width(160.0).font(egui::TextStyle::Monospace));
        if self.goto_focus {
            self.goto_focus = false;
            resp.request_focus();
        }
        let enter = resp.lost_focus() && child.input(|i| i.key_pressed(Key::Enter));
        let esc = child.input(|i| i.key_pressed(Key::Escape)) && (resp.has_focus() || resp.lost_focus());
        self.swallow_keys |= enter || esc;
        if enter {
            if let Some((l, c)) = parse_goto(&s) {
                self.goto(l, c);
                if self.vim_on {
                    self.sync_vim_selection();
                }
            }
            return;
        }
        if esc || (resp.lost_focus() && !enter) {
            return;
        }
        self.goto = Some(s);
    }

    // ------------------------------------------------------------ painting

    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, ui: &egui::Ui, f: &Frame) {
        let colors = self.theme.colors;
        let painter = ui.painter().with_clip_rect(self.text_rect.union(self.gutter_rect).intersect(ui.clip_rect()));
        painter.rect_filled(self.text_rect.union(self.gutter_rect), 0.0, colors.bg);
        let tp = painter.with_clip_rect(self.text_rect.intersect(ui.clip_rect()));
        let gp = painter.with_clip_rect(self.gutter_rect.intersect(ui.clip_rect()));
        let first = (self.scroll.y / self.row_h).floor().max(0.0) as usize;
        let total = self.metrics.total_rows();
        let last = (first + self.view_rows() + 1).min(total);
        let origin_x = self.text_rect.left() + TEXT_PAD - self.scroll.x;
        let sel = self.doc.sel;
        let sel_r = sel.range();
        let block = self.vim_on && matches!(self.vim.mode(), Mode::Normal | Mode::Visual | Mode::VisualLine) && self.vim.cmdline().is_none();
        let caret_off = if self.vim_on { self.vim.block_cursor(sel.head) } else { sel.head };
        let caret_line = self.doc.buf().line_of(caret_off);
        let find_open = self.find.open && !self.find.query.is_empty();
        if find_open {
            self.find.refresh(self.doc.text(), self.doc.version());
        }
        let current_match = self.find.current.and_then(|i| self.find.matches.get(i)).cloned();
        let app = f.app;
        let (err, warn) = if colors.light {
            (app.error.0.gamma_multiply(0.85), Color32::from_rgb(176, 120, 0))
        } else {
            (app.error.0, app.warning.0)
        };
        let sev_color = |s: Severity| match s {
            Severity::Error => err,
            Severity::Warning => warn,
            Severity::Info => app.info.0,
            Severity::Hint => app.text_faint.0,
        };
        let mut caret_rect: Option<Rect> = None;
        let mut row = first;
        while row < last {
            let (line, r_in_line) = self.metrics.locate(row);
            let line_rows = self.metrics.rows_of(line);
            let buf_ls = self.doc.buf().line_start(line);
            let buf_le = self.doc.buf().line_end(line);
            for rr in r_in_line..line_rows {
                let grow = self.metrics.line_top(line) + rr;
                if grow >= last {
                    break;
                }
                let y = self.text_rect.top() + grow as f32 * self.row_h - self.scroll.y;
                let (vis, galley) = self.row_galley(ui, line, rr);
                let dr = vis.row_range(rr);
                let b_start = buf_ls + vis.disp.to_buffer(dr.start);
                let b_end = if rr + 1 >= vis.rows.len() { buf_le } else { buf_ls + vis.disp.to_buffer(dr.end) };
                let x_of = |b: usize| -> f32 { origin_x + Self::x_in_row(&vis, &galley, rr, vis.disp.to_display(b - buf_ls)) };
                if line == caret_line && sel.is_empty() {
                    painter.rect_filled(Rect::from_min_size(Pos2::new(self.gutter_rect.left(), y), Vec2::new(self.text_rect.right() - self.gutter_rect.left(), self.row_h)), 0.0, colors.line_hl);
                }
                // Selection.
                if !sel_r.is_empty() && sel_r.start <= b_end && sel_r.end >= b_start {
                    let s = sel_r.start.max(b_start);
                    let e = sel_r.end.min(b_end);
                    let mut x1 = x_of(e);
                    if sel_r.end > b_end && rr + 1 >= line_rows {
                        x1 += self.char_w * 0.6;
                    }
                    let x0 = x_of(s);
                    if x1 > x0 {
                        tp.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + self.row_h)), 2.0, colors.selection);
                    }
                }
                // Find matches.
                if find_open {
                    for m in self.find.matches_in(b_start..b_end.max(b_start + 1)) {
                        let s = m.start.max(b_start);
                        let e = m.end.min(b_end);
                        if e <= s {
                            continue;
                        }
                        let rect = Rect::from_min_max(Pos2::new(x_of(s), y + 1.0), Pos2::new(x_of(e), y + self.row_h - 1.0));
                        tp.rect_filled(rect, 2.0, colors.find);
                        if current_match.as_ref() == Some(m) {
                            tp.rect_stroke(rect, 2.0, Stroke::new(1.0, colors.find_current), egui::StrokeKind::Inside);
                        }
                    }
                }
                tp.galley(Pos2::new(origin_x, y), galley.clone(), colors.fg);
                // Diagnostics.
                for d in f.diagnostics.iter().filter(|d| d.start.line as usize <= line && line <= d.end.line as usize) {
                    let buf = self.doc.buf();
                    let ds = lsp_ui::pos_to_offset(buf, d.start);
                    let mut de = lsp_ui::pos_to_offset(buf, d.end);
                    if de <= ds {
                        de = next_boundary(buf.text(), ds).min(buf_le.max(ds));
                    }
                    let s = ds.max(b_start);
                    let e = de.min(b_end);
                    let (x0, x1) = if e > s {
                        (x_of(s), x_of(e))
                    } else if ds == b_end && ds >= b_start && de <= b_end + 1 {
                        let x = x_of(b_end);
                        (x, x + self.char_w)
                    } else {
                        continue;
                    };
                    squiggle(&tp, x0, x1, y + self.row_h - 3.0, sev_color(d.severity));
                }
                // Caret.
                if caret_off >= b_start && caret_off <= b_end && line == caret_line {
                    let on_this_row = caret_off < b_end || rr + 1 >= vis.rows.len() || caret_off == b_start;
                    if on_this_row && caret_rect.is_none() {
                        let x = x_of(caret_off);
                        let w = if block {
                            let n = next_boundary(self.doc.text(), caret_off);
                            if n > caret_off && n <= b_end {
                                (x_of(n) - x).max(2.0)
                            } else {
                                self.char_w
                            }
                        } else {
                            2.0
                        };
                        caret_rect = Some(Rect::from_min_size(Pos2::new(x - if block { 0.0 } else { 1.0 }, y), Vec2::new(w, self.row_h)));
                    }
                }
                // Gutter.
                if rr == 0 {
                    if self.line_numbers {
                        let col = if line == caret_line { colors.gutter_active } else { colors.gutter };
                        gp.text(
                            Pos2::new(self.gutter_rect.right() - 14.0, y + self.row_h / 2.0),
                            egui::Align2::RIGHT_CENTER,
                            (line + 1).to_string(),
                            FontId::monospace(self.font.size * 0.9),
                            col,
                        );
                    }
                    if let Some(sev) = lsp_ui::line_severity(f.diagnostics, line as u32) {
                        gp.circle_filled(Pos2::new(self.gutter_rect.left() + 6.0, y + self.row_h / 2.0), 3.0, sev_color(sev));
                    }
                }
            }
            row = self.metrics.line_top(line) + line_rows;
        }
        if let (Some(r), true) = (caret_rect, self.has_focus) {
            if block {
                tp.rect_filled(r, 1.0, colors.caret);
                // Redraw the char under the block in the background color.
                let n = next_boundary(self.doc.text(), caret_off);
                if let Some(s) = self.doc.text().get(caret_off..n).filter(|s| !s.is_empty() && *s != "\n" && *s != "\t") {
                    let job = LayoutJob::single_section(
                        s.to_string(),
                        TextFormat { font_id: self.font.clone(), color: colors.bg, line_height: Some(self.row_h), ..Default::default() },
                    );
                    let g = ui.painter().layout_job(job);
                    tp.galley(r.min, g, colors.bg);
                }
            } else {
                tp.rect_filled(r, 0.0, colors.caret);
            }
            if !self.preedit.is_empty() {
                let g = ui.painter().layout_no_wrap(self.preedit.clone(), self.font.clone(), colors.fg);
                let pr = Rect::from_min_size(Pos2::new(r.right() + 1.0, r.top() + (self.row_h - g.size().y) / 2.0), g.size());
                tp.rect_filled(pr, 0.0, colors.bg);
                tp.galley(pr.min, g, colors.fg);
                tp.hline(pr.x_range(), pr.bottom(), Stroke::new(1.0, colors.fg));
            }
            // IME position.
            let to_global = ui.ctx().layer_transform_to_global(ui.layer_id()).unwrap_or_default();
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect: to_global * self.text_rect,
                    cursor_rect: to_global * r,
                    should_interrupt_composition: false,
                })
            });
        }
        // Gutter separator.
        if self.gutter_rect.width() > 0.0 {
            painter.vline(self.gutter_rect.right() - 0.5, self.gutter_rect.y_range(), Stroke::new(1.0, colors.line_hl));
        }
    }

    fn completion_popup(&mut self, ui: &egui::Ui, app: &Theme, now: f64) {
        if !self.completion.open || !self.has_focus {
            return;
        }
        let (row, x) = self.caret_xy(ui, self.completion.anchor);
        let y = self.text_rect.top() + (row + 1) as f32 * self.row_h - self.scroll.y;
        let x = self.text_rect.left() + TEXT_PAD + x - self.scroll.x;
        const VISIBLE: usize = 10;
        let n = self.completion.filtered.len();
        let first = self.completion.selected.saturating_sub(VISIBLE - 1).min(n.saturating_sub(VISIBLE));
        let item_h = (self.font.size * 1.6).round();
        let width = 380.0f32;
        let height = item_h * n.min(VISIBLE) as f32 + 8.0;
        let screen = ui.ctx().content_rect();
        let mut pos = Pos2::new(x - 4.0, y + 2.0);
        if pos.y + height > screen.bottom() {
            pos.y = y - self.row_h - height - 2.0;
        }
        pos.x = pos.x.min(screen.right() - width - 4.0).max(screen.left());
        let mut accept: Option<usize> = None;
        let colors = self.theme.colors;
        egui::Area::new(ui.scope_id().with("completion"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(app.panel.0)
                    .stroke(Stroke::new(1.0, app.border.0))
                    .corner_radius(6)
                    .inner_margin(4)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        for (vi, &i) in self.completion.filtered.iter().enumerate().skip(first).take(VISIBLE) {
                            let Some(it) = self.completion.items.get(i) else { continue };
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, item_h), Sense::click());
                            let selected = vi == self.completion.selected;
                            if selected || resp.hovered() {
                                ui.painter().rect_filled(rect, 4.0, if selected { app.surface_active.0 } else { app.surface.0 });
                            }
                            let label = crate::util::ellipsize_middle(&it.label, 40);
                            ui.painter().text(
                                Pos2::new(rect.left() + 8.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                label,
                                FontId::monospace(self.font.size * 0.92),
                                if selected { app.text.0 } else { colors.fg.gamma_multiply(0.9) },
                            );
                            if let Some(d) = &it.detail {
                                let d = crate::util::ellipsize_middle(d.lines().next().unwrap_or(""), 34);
                                ui.painter().text(
                                    Pos2::new(rect.right() - 8.0, rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    d,
                                    FontId::proportional(11.0),
                                    app.text_faint.0,
                                );
                            }
                            if resp.clicked() {
                                accept = Some(vi);
                            }
                        }
                    });
            });
        if let Some(vi) = accept {
            self.completion.selected = vi;
            self.accept_completion(now);
        }
    }

    fn hover_ui(&mut self, ui: &egui::Ui, resp: &egui::Response, f: &Frame) {
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let busy = ui.input(|i| i.pointer.any_down()) || self.completion.open;
        let Some(p) = pointer.filter(|p| self.text_rect.contains(*p) && resp.hovered() && !busy) else {
            self.hover = Hover::default();
            return;
        };
        let (row, x) = self.screen_to_text(p);
        let (line, rr) = self.metrics.locate(row);
        let in_text = row < self.metrics.total_rows() && {
            let (vis, g) = self.row_galley(ui, line, rr);
            x >= 0.0 && x <= g.size().x + self.char_w && vis.rows.len() > rr
        };
        if !in_text {
            self.hover = Hover::default();
            return;
        }
        let off = self.offset_at(ui, row, x);
        let text = self.doc.text();
        let on_word = text[off..].chars().next().is_some_and(is_word_char);
        let word = if on_word { Some(ops::word_range_at(text, off)) } else { None };
        let pos = lsp_ui::offset_to_pos(self.doc.buf(), off);
        let diags: Vec<&Diagnostic> = f
            .diagnostics
            .iter()
            .filter(|d| {
                let s = lsp_ui::pos_to_offset(self.doc.buf(), d.start);
                let e = lsp_ui::pos_to_offset(self.doc.buf(), d.end).max(s + 1);
                (s..e).contains(&off)
            })
            .collect();
        let key = word.clone().or(if diags.is_empty() { None } else { Some(off..off + 1) });
        if key != self.hover.word {
            self.hover = Hover { word: key.clone(), since: Some(Instant::now()), ..Default::default() };
        }
        if self.hover.word.is_none() {
            return;
        }
        let elapsed = self.hover.since.map_or(Duration::ZERO, |s| s.elapsed());
        let cmd = ui.input(|i| i.modifiers.command);
        if f.lsp && word.is_some() && !self.hover.requested && (elapsed >= HOVER_DELAY || cmd) {
            self.hover.requested = true;
            self.actions.push(Action::Hover(off));
        }
        if elapsed < HOVER_DELAY && !cmd {
            ui.ctx().request_repaint_after(HOVER_DELAY - elapsed);
            return;
        }
        let _ = pos;
        if diags.is_empty() && self.hover.content.is_none() {
            return;
        }
        // Underline the hovered word when Cmd is held (go-to-definition hint).
        let anchor = {
            let start = key.as_ref().map_or(off, |r| r.start);
            let (row, x) = self.caret_xy(ui, start);
            Pos2::new(
                self.text_rect.left() + TEXT_PAD + x - self.scroll.x,
                self.text_rect.top() + row as f32 * self.row_h - self.scroll.y,
            )
        };
        self.hover.anchor = anchor;
        let app = f.app;
        let colors = self.theme.colors;
        let content = self.hover.content.clone();
        let screen = ui.ctx().content_rect();
        let below = anchor.y < screen.top() + 220.0;
        let pivot = if below { egui::Align2::LEFT_TOP } else { egui::Align2::LEFT_BOTTOM };
        let at = if below { anchor + Vec2::new(0.0, self.row_h + 2.0) } else { anchor - Vec2::new(0.0, 2.0) };
        egui::Area::new(ui.scope_id().with("hover"))
            .order(egui::Order::Tooltip)
            .fixed_pos(at)
            .pivot(pivot)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(app.panel.0)
                    .stroke(Stroke::new(1.0, app.border.0))
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(520.0);
                        for d in &diags {
                            let (c, ic) = match d.severity {
                                Severity::Error => (app.error.0, egui_phosphor::regular::X_CIRCLE),
                                Severity::Warning => (app.warning.0, egui_phosphor::regular::WARNING),
                                Severity::Info => (app.info.0, egui_phosphor::regular::INFO),
                                Severity::Hint => (app.text_dim.0, egui_phosphor::regular::LIGHTBULB),
                            };
                            let src = d.source.as_deref().map(|s| format!("  {s}")).unwrap_or_default();
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(ic).size(13.0).color(c));
                                ui.label(egui::RichText::new(&d.message).color(app.text.0));
                                if !src.is_empty() {
                                    ui.label(egui::RichText::new(src).size(11.0).color(app.text_faint.0));
                                }
                            });
                        }
                        if let Some(text) = &content {
                            if !diags.is_empty() {
                                ui.separator();
                            }
                            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                                super::markdown::show_inline(ui, text);
                            });
                        }
                        let _ = colors;
                    });
            });
    }

    fn context_menu(&mut self, ui: &egui::Ui, resp: &egui::Response, f: &Frame, now: f64) {
        let mut action: Option<&'static str> = None;
        resp.context_menu(|ui| {
            ui.set_min_width(190.0);
            let editable = self.editable();
            let has_sel = !self.doc.sel.is_empty();
            let k = |s: &str| crate::app::shortcut_label(egui::Modifiers::COMMAND, s);
            let item = |ui: &mut egui::Ui, label: &str, sc: String, enabled: bool| -> bool {
                ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(sc)).clicked()
            };
            if item(ui, "Cut", k("X"), editable) {
                action = Some("cut");
            }
            if item(ui, "Copy", k("C"), true) {
                action = Some("copy");
            }
            if item(ui, "Paste", k("V"), editable) {
                action = Some("paste");
            }
            if item(ui, "Select All", k("A"), true) {
                action = Some("all");
            }
            ui.separator();
            if item(ui, "Find", k("F"), true) {
                action = Some("find");
            }
            if item(ui, "Go to Line…", k("G"), true) {
                action = Some("goto");
            }
            if item(ui, "Toggle Comment", k("/"), editable) {
                action = Some("comment");
            }
            if f.lsp {
                ui.separator();
                if item(ui, "Go to Definition", "F12".into(), true) {
                    action = Some("def");
                }
                if item(ui, "Format Document", crate::app::shortcut_label(egui::Modifiers::SHIFT | egui::Modifiers::ALT, "F"), editable) {
                    action = Some("format");
                }
            }
            let _ = has_sel;
            if action.is_some() {
                ui.close();
            }
        });
        match action {
            Some("cut") => self.cut(ui, now),
            Some("copy") => {
                if let Some(t) = self.copy_text() {
                    ui.ctx().copy_text(t);
                }
            }
            Some("paste") => {
                // egui has no synchronous clipboard read; ask the OS directly.
                match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                    Ok(t) => self.insert_text(&t, EditKind::Other, now),
                    Err(e) => log::warn!("clipboard read failed: {e}"),
                }
            }
            Some("all") => self.select_all(),
            Some("find") => self.open_find(false),
            Some("goto") => self.open_goto(),
            Some("comment") => {
                let plan = ops::toggle_comment(self.doc.buf(), self.doc.sel, &self.comment);
                self.apply_plan(plan, EditKind::Other, now);
            }
            Some("def") => self.actions.push(Action::Definition(self.doc.sel.head)),
            Some("format") => self.actions.push(Action::Format),
            _ => {}
        }
    }

    // ------------------------------------------------------------ frame

    /// Draw the editor into `rect`. Returns true if the user interacted.
    pub fn ui(&mut self, ui: &mut egui::Ui, rect: Rect, f: &Frame) -> bool {
        let now = ui.input(|i| i.time);
        self.sync_settings(ui, f);
        self.swallow_keys = false;
        let id = ui.scope_id().with("editor-text");
        let mut body = rect;
        if self.find.open {
            let h = if self.find.replace_open { 56.0 } else { 30.0 };
            let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width(), h));
            self.find_bar(ui, bar, f.app, now);
            body.min.y += h;
        }
        if self.goto.is_some() {
            let bar = Rect::from_min_size(body.min, Vec2::new(body.width(), 30.0));
            self.goto_bar(ui, bar, f.app);
            body.min.y += 30.0;
        }
        // Gutter width from the number of digits.
        let digits = (self.doc.buf().line_count().max(1) as f64).log10().floor() as usize + 1;
        let gutter_w = if self.line_numbers {
            (digits.max(3) as f32) * self.char_w * 0.9 + 26.0
        } else {
            14.0
        };
        self.gutter_rect = Rect::from_min_size(body.min, Vec2::new(gutter_w.min(body.width() * 0.5), body.height()));
        self.text_rect = Rect::from_min_max(Pos2::new(self.gutter_rect.right(), body.top()), body.max);

        let resp = ui.interact(body, id, Sense::click_and_drag());
        self.focus(ui, id, &resp, f.active);
        self.ensure_layout(ui.ctx());
        let version_before = self.doc.version();
        if self.has_focus && !self.swallow_keys {
            self.keyboard(ui, f, now);
        }
        self.ensure_layout(ui.ctx());
        self.mouse(ui, &resp, f);
        self.ensure_layout(ui.ctx());
        self.wheel(ui, &resp);
        self.scrollbars(ui, id, f.app);
        self.apply_scroll_to(ui);
        self.clamp_scroll();
        if self.doc.version() != version_before && self.completion.open {
            self.refilter_completion();
        }

        // A server that never answers must not block future requests.
        if self.completion.pending && self.completion.sent.is_some_and(|s| s.elapsed() > Duration::from_secs(5)) {
            self.completion.close();
        }
        // Completion timer.
        if let Some(due) = self.completion.due {
            let now_i = Instant::now();
            if now_i >= due {
                self.completion.due = None;
                self.completion.sent = Some(now_i);
                self.actions.push(Action::Completion(self.doc.sel.head));
            } else {
                ui.ctx().request_repaint_after(due - now_i);
            }
        }

        // Highlight what's visible (within budget).
        let first = (self.scroll.y / self.row_h).floor().max(0.0) as usize;
        let last_row = (first + self.view_rows() + 1).min(self.metrics.total_rows().saturating_sub(1));
        let (last_line, _) = self.metrics.locate(last_row);
        if let Some(h) = &mut self.hl {
            if !h.ensure(self.doc.buf(), last_line + 1, Instant::now() + HIGHLIGHT_BUDGET) {
                ui.ctx().request_repaint();
            }
        } else if self.highlight {
            // Syntax set still loading.
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }

        self.paint(ui, f);
        self.completion_popup(ui, f.app, now);
        self.hover_ui(ui, &resp, f);
        self.context_menu(ui, &resp, f, now);
        resp.clicked() || resp.dragged() || self.has_focus
    }
}

/// Wavy underline from x0 to x1 at y.
fn squiggle(p: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    let mut pts = Vec::new();
    let step = 2.0;
    let mut x = x0;
    let mut up = true;
    while x <= x1 {
        pts.push(Pos2::new(x, if up { y } else { y + 2.0 }));
        x += step;
        up = !up;
    }
    if pts.len() >= 2 {
        p.add(egui::Shape::line(pts, Stroke::new(1.0, color)));
    } else {
        p.hline(x0..=x1.max(x0 + 2.0), y + 1.0, Stroke::new(1.0, color));
    }
}

/// Letter of a letter key (lower-case).
fn key_letter(k: Key) -> Option<char> {
    let name = k.name();
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_lowercase()),
        _ => match k {
            Key::OpenBracket => Some('['),
            _ => None,
        },
    }
}

/// [`VimHost`] over a document.
struct Host<'a> {
    doc: &'a mut Document,
    indent: Indent,
    page: usize,
    read_only: bool,
}

impl<'a> Host<'a> {
    fn new(doc: &'a mut Document, indent: Indent, page: usize, read_only: bool) -> Self {
        Host { doc, indent, page, read_only }
    }
}

impl VimHost for Host<'_> {
    fn buf(&self) -> &super::buffer::Buffer {
        self.doc.buf()
    }
    fn cursor(&self) -> usize {
        self.doc.sel.head
    }
    fn set_cursor(&mut self, at: usize) {
        self.doc.set_caret(at);
    }
    fn set_selection(&mut self, anchor: usize, head: usize) {
        self.doc.set_selection(Selection::new(anchor, head));
    }
    fn replace(&mut self, range: Range<usize>, text: &str) {
        if !self.read_only {
            let now = 0.0;
            self.doc.replace(range, text, EditKind::Other, now);
        }
    }
    fn undo(&mut self) -> bool {
        !self.read_only && self.doc.undo()
    }
    fn redo(&mut self) -> bool {
        !self.read_only && self.doc.redo()
    }
    fn begin_group(&mut self) {
        self.doc.begin_group();
    }
    fn end_group(&mut self) {
        self.doc.end_group();
    }
    fn indent(&self) -> Indent {
        self.indent
    }
    fn page_lines(&self) -> usize {
        self.page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goto_parsing() {
        assert_eq!(parse_goto("10"), Some((9, 0)));
        assert_eq!(parse_goto(" 3:7 "), Some((2, 6)));
        assert_eq!(parse_goto("3,7"), Some((2, 6)));
        assert_eq!(parse_goto("3:"), Some((2, 0)));
        assert_eq!(parse_goto("0"), Some((0, 0)));
        assert_eq!(parse_goto("x"), None);
        assert_eq!(parse_goto(""), None);
        assert_eq!(parse_goto("3:x"), None);
    }

    #[test]
    fn key_letters() {
        assert_eq!(key_letter(Key::R), Some('r'));
        assert_eq!(key_letter(Key::OpenBracket), Some('['));
        assert_eq!(key_letter(Key::Enter), None);
        assert_eq!(key_letter(Key::F1), None);
    }

    #[test]
    fn line_visual_rows() {
        let v = LineVisual { disp: DisplayLine::new("aaa bbb", 4), rows: vec![0, 4] };
        assert_eq!(v.row_range(0), 0..4);
        assert_eq!(v.row_range(1), 4..7);
        assert_eq!(v.row_of(3), 0);
        assert_eq!(v.row_of(4), 1);
        assert_eq!(v.row_of(7), 1);
    }

    #[test]
    fn vim_host_respects_read_only() {
        let mut doc = Document::new("abc".into());
        let mut h = Host::new(&mut doc, Indent { use_tabs: false, width: 4 }, 10, true);
        h.replace(0..1, "");
        assert_eq!(h.buf().text(), "abc");
        let mut h = Host::new(&mut doc, Indent { use_tabs: false, width: 4 }, 10, false);
        h.replace(0..1, "");
        assert_eq!(h.buf().text(), "bc");
    }
}

#[cfg(test)]
mod widget_tests {
    //! Drive the real widget headlessly through egui frames.
    use super::*;

    struct Harness {
        ctx: egui::Context,
        ed: TextEditor,
        settings: EditorSettings,
        theme: Theme,
        time: f64,
    }

    impl Harness {
        fn new(text: &str, settings: EditorSettings) -> Self {
            let ed = TextEditor::new(text.to_string(), Path::new("t.rs"), false, true);
            let mut h = Harness { ctx: egui::Context::default(), ed, settings, theme: Theme::oled(), time: 0.0 };
            h.frame(Vec::new());
            h.frame(Vec::new());
            h
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (ed, settings, theme) = (&mut self.ed, &self.settings, &self.theme);
            let mut out = self.ctx.run_ui(input, |ui| {
                let f = Frame { settings, app: theme, active: true, diagnostics: &[], lsp: false };
                let rect = ui.max_rect();
                ed.ui(ui, rect, &f);
            });
            out.textures_delta.clear();
        }

        fn key(&mut self, key: Key, modifiers: egui::Modifiers) {
            self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        }

        fn text(&mut self, s: &str) {
            self.frame(vec![Event::Text(s.into())]);
        }
    }

    #[test]
    fn typing_enter_and_undo() {
        let mut h = Harness::new("fn x() {}", EditorSettings::default());
        assert!(h.ed.has_focus);
        h.key(Key::End, egui::Modifiers::NONE);
        h.key(Key::ArrowLeft, egui::Modifiers::NONE);
        h.key(Key::Enter, egui::Modifiers::NONE);
        assert_eq!(h.ed.doc.text(), "fn x() {\n    \n}");
        h.text("a");
        h.text("b");
        assert_eq!(h.ed.doc.text(), "fn x() {\n    ab\n}");
        h.key(Key::Z, egui::Modifiers::COMMAND);
        assert_eq!(h.ed.doc.text(), "fn x() {\n    \n}");
        h.key(Key::Z, egui::Modifiers::COMMAND | egui::Modifiers::SHIFT);
        assert_eq!(h.ed.doc.text(), "fn x() {\n    ab\n}");
        h.key(Key::Slash, egui::Modifiers::COMMAND);
        assert_eq!(h.ed.doc.text(), "fn x() {\n    // ab\n}");
        h.key(Key::ArrowUp, egui::Modifiers::ALT);
        assert_eq!(h.ed.doc.text(), "    // ab\nfn x() {\n}");
    }

    #[test]
    fn vim_through_events() {
        let s = EditorSettings { vim_mode: true, ..Default::default() };
        let mut h = Harness::new("one two\nthree", s);
        h.text("d");
        h.text("w");
        assert_eq!(h.ed.doc.text(), "two\nthree");
        h.text("A");
        h.text("!");
        h.key(Key::Escape, egui::Modifiers::NONE);
        assert_eq!(h.ed.doc.text(), "two!\nthree");
        assert_eq!(h.ed.vim.mode(), Mode::Normal);
        h.text(":");
        h.text("w");
        h.key(Key::Enter, egui::Modifiers::NONE);
        assert_eq!(h.ed.actions, vec![Action::Save]);
    }

    #[test]
    fn find_selects_and_replaces() {
        let mut h = Harness::new("aa bb aa", EditorSettings::default());
        h.ed.open_find(true);
        h.ed.find.query = "aa".into();
        h.ed.find.replacement = "c".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.ed.find.matches.len(), 2);
        assert_eq!(h.ed.doc.sel.range(), 0..2);
        assert_eq!(h.ed.replace_all(1.0), 2);
        assert_eq!(h.ed.doc.text(), "c bb c");
    }

    #[test]
    fn large_file_frames_are_fast() {
        frames_are_fast(false);
    }

    #[test]
    fn large_file_frames_are_fast_wrapped() {
        frames_are_fast(true);
    }

    fn frames_are_fast(word_wrap: bool) {
        let text: String = (0..10_000).map(|i| format!("    let value_{i} = compute(\"{i}\", {i}) + other; // note {}\n", "w ".repeat(i % 80))).collect();
        let mut h = Harness::new(&text, EditorSettings { word_wrap, ..Default::default() });
        h.ed.goto(5000, 0);
        h.frame(Vec::new());
        // Let highlighting catch up (budgeted per frame).
        for _ in 0..200 {
            h.frame(Vec::new());
        }
        let start = std::time::Instant::now();
        for i in 0..20 {
            h.text(if i % 2 == 0 { "x" } else { "y" });
        }
        let per_frame = start.elapsed() / 20;
        // Generous bound for unoptimized CI builds; typically a few ms.
        assert!(per_frame < Duration::from_millis(60), "typing frame took {per_frame:?}");
        let start = std::time::Instant::now();
        for _ in 0..20 {
            h.key(Key::PageDown, egui::Modifiers::NONE);
        }
        let per_frame = start.elapsed() / 20;
        assert!(per_frame < Duration::from_millis(60), "scroll frame took {per_frame:?}");
    }
}
