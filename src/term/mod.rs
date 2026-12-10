//! Terminal emulator pane: PTY + alacritty_terminal grid + egui renderer.
//!
//! - [`pty`]: process spawning, writer/waiter threads, non-blocking shutdown.
//! - [`emulator`]: event listener, shared state and the PTY reader thread.
//! - [`render`]: snapshot → draw list → egui shapes; [`boxdraw`] builtin glyphs.
//! - [`input`]: key / paste / mouse encodings; [`selection`]: mouse selection.
//! - [`search`], [`links`], [`blocks`] (OSC 133), [`inputbar`], [`procinfo`].

mod blocks;
mod boxdraw;
mod colors;
mod emulator;
mod input;
mod inputbar;
mod links;
mod procinfo;
mod pty;
mod render;
mod search;
mod selection;

use crate::bus::{AppCommand, Ctx, PaneState, PaneView, SplitDir};
use crate::settings::{CursorStyle as SettingsCursor, Settings, TerminalSettings};
use crate::shell::ShellProfile;
use crate::theme::Theme;
use alacritty_terminal::event::WindowSize;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::Line;
use alacritty_terminal::selection::Selection;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config as TermConfig, Osc52, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Processor, StdSyncHandler};
use colors::Palette;
use egui::{pos2, vec2, Color32, CursorIcon, Event, EventFilter, FontId, Id, Key, Modifiers, PointerButton, Rect, Sense};
use emulator::{Engine, GridSize, Listener, Shared, Term, UiEvent};
use input::{KeyMode, MouseAction, MouseButton, MouseEncoding, Platform, ScrollAccumulator};
use inputbar::{InputBar, InputBarAction};
use links::LinkTarget;
use parking_lot::Mutex;
use procinfo::ProcWatch;
use pty::PtyProcess;
use render::{CursorDraw, FrameInfo, GlyphWidths, Metrics, Snapshot, Style, OV_LINK};
use search::{SearchAction, SearchState};
use selection::{ClickTracker, ViewCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Padding around the grid (left leaves room for the block gutter).
const PAD_LEFT: f32 = 10.0;
const PAD_RIGHT: f32 = 10.0;
const PAD_TOP: f32 = 4.0;
const PAD_BOTTOM: f32 = 4.0;
/// Width of the scrollbar hit area at the right edge.
const SCROLLBAR_W: f32 = 8.0;
/// Cursor blink half-period and how long it keeps blinking after input.
const BLINK: Duration = Duration::from_millis(530);
const BLINK_TIMEOUT: Duration = Duration::from_secs(15);
/// Visual bell duration.
const BELL: Duration = Duration::from_millis(160);
/// How far to look above the viewport for the block the top rows belong to.
const BLOCK_SCAN_LIMIT: usize = 2000;
/// Largest grid accepted (guards against absurd sizes).
const MAX_COLS: usize = 2000;
const MAX_ROWS: usize = 1000;

/// Settings that are pushed into alacritty's `Term` config.
#[derive(Clone, Debug, PartialEq)]
struct Applied {
    scrollback: usize,
    cursor: SettingsCursor,
    blink: bool,
    clipboard_read: bool,
}

impl Applied {
    fn from(t: &TerminalSettings) -> Self {
        Applied {
            scrollback: t.scrollback_lines,
            cursor: t.cursor_style,
            blink: t.cursor_blink,
            clipboard_read: t.allow_clipboard_read,
        }
    }

    fn config(&self) -> TermConfig {
        let shape = match self.cursor {
            SettingsCursor::Block => CursorShape::Block,
            SettingsCursor::Bar => CursorShape::Beam,
            SettingsCursor::Underline => CursorShape::Underline,
        };
        TermConfig {
            scrolling_history: self.scrollback,
            default_cursor_style: CursorStyle { shape, blinking: self.blink },
            osc52: if self.clipboard_read { Osc52::CopyPaste } else { Osc52::OnlyCopy },
            ..TermConfig::default()
        }
    }
}

/// Key for cached font metrics.
#[derive(Clone, Debug, PartialEq)]
struct MetricsKey {
    size: u32,
    line_height: u32,
    ppp: u32,
    font: Option<PathBuf>,
}

/// Link under the pointer while Cmd/Ctrl is held.
#[derive(Clone, Debug)]
struct HoverLink {
    /// (generation, display offset, row, col) it was computed for.
    key: (u64, usize, usize, usize),
    target: Option<OpenTarget>,
    /// Viewport cells to underline.
    cells: Vec<(usize, usize)>,
}

/// What a link click does.
#[derive(Clone, Debug, PartialEq)]
enum OpenTarget {
    External(String),
    File { path: PathBuf, line: Option<u32>, col: Option<u32> },
    Dir(PathBuf),
}

/// Mouse button pressed while reporting to the application.
#[derive(Clone, Copy, Debug)]
struct ReportState {
    button: Option<MouseButton>,
    last_cell: Option<(usize, usize)>,
}

/// Scroll position for the scrollbar.
#[derive(Clone, Copy, Debug)]
struct ScrollPos {
    history: usize,
    offset: usize,
    rows: usize,
}

/// Cached block id above the viewport, keyed by (generation, offset, rows).
type BlockAboveCache = Option<((u64, usize, usize), Option<u32>)>;

/// Geometry of the pane for this frame.
#[derive(Clone, Copy, Debug)]
struct Layout {
    origin: egui::Pos2,
    /// Area that receives grid mouse input (pane minus input bar).
    hit: Rect,
    /// Exact cell area.
    grid: Rect,
    bar: Option<Rect>,
    scrollbar: Rect,
}

pub struct TerminalPane {
    profile: ShellProfile,
    spawn_cwd: Option<PathBuf>,
    egui_ctx: egui::Context,
    term: Arc<FairMutex<Term>>,
    engine: Arc<Mutex<Engine>>,
    shared: Arc<Shared>,
    pty: PtyProcess,
    watch: Option<ProcWatch>,
    size: GridSize,
    applied: Applied,
    theme: Option<Theme>,
    palette: Palette,
    metrics: Option<(MetricsKey, Metrics)>,
    widths: GlyphWidths,
    clicks: ClickTracker,
    /// Primary button held for a selection drag.
    selecting: bool,
    report: ReportState,
    scroll: ScrollAccumulator,
    scrollbar_grab: Option<f32>,
    search: SearchState,
    /// Screen rect of the search bar last frame.
    search_rect: Option<Rect>,
    input_bar: InputBar,
    /// Per-pane override of `settings.terminal.input_bar`.
    input_bar_override: Option<bool>,
    hover: Option<HoverLink>,
    preedit: String,
    bell_at: Option<Instant>,
    blink_epoch: Instant,
    was_focused: bool,
    /// Drop the next `Event::Text` (its key was already encoded).
    suppress_text: bool,
    block_above: BlockAboveCache,
    /// A bell or notification arrived while the pane wasn't being looked at.
    attention: bool,
    /// Notification texts waiting for the app to show (`take_notification`).
    notifications: Vec<String>,
    /// The pane was the active, visible pane last frame.
    looking: bool,
    /// Privacy terminal: shell history off, never restored by spaces.
    private: bool,
}

/// Optional behaviour for [`TerminalPane::spawn_with`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpawnExtras {
    /// Privacy terminal: the shell keeps no history file and the pane is not
    /// saved in spaces.
    pub private: bool,
    /// Force the command input bar on/off for this pane ("Blocks" tabs).
    pub input_bar: Option<bool>,
}

/// Environment that turns shell history persistence off. The shell
/// integration scripts also honour `PSST_PRIVATE` after the user's rc files
/// ran (which commonly set `HISTFILE` again).
fn private_env() -> [(String, String); 3] {
    [
        ("PSST_PRIVATE".into(), "1".into()),
        // bash/zsh without integration: an empty HISTFILE disables saving.
        ("HISTFILE".into(), String::new()),
        // fish reads this at startup.
        ("fish_private_mode".into(), "1".into()),
    ]
}

impl TerminalPane {
    /// Spawn `profile` in a new PTY. `initial_command` is typed + executed once
    /// the shell starts. The reader thread must call `egui_ctx.request_repaint()`
    /// when new output arrives.
    pub fn spawn(
        profile: &ShellProfile,
        cwd: Option<&Path>,
        initial_command: Option<&str>,
        settings: &Settings,
        egui_ctx: &egui::Context,
    ) -> anyhow::Result<Self> {
        Self::spawn_with(profile, cwd, initial_command, &SpawnExtras::default(), settings, egui_ctx)
    }

    /// [`Self::spawn`] with extra options (privacy mode, input bar).
    pub fn spawn_with(
        profile: &ShellProfile,
        cwd: Option<&Path>,
        initial_command: Option<&str>,
        extras: &SpawnExtras,
        settings: &Settings,
        egui_ctx: &egui::Context,
    ) -> anyhow::Result<Self> {
        let mut spec =
            crate::shell::prepare_launch(profile, cwd, settings.terminal.shell_integration, initial_command)?;
        if extras.private {
            spec.env.extend(private_env());
        }
        let size = GridSize { cols: 80, rows: 24 };
        let repaint_ctx = egui_ctx.clone();
        let (pty, reader) =
            PtyProcess::spawn(&spec, pty::pty_size(size.cols as u16, size.rows as u16, 0, 0), move || {
                repaint_ctx.request_repaint()
            })?;
        let theme = Theme::default();
        let palette = Palette::from_theme(&theme);
        let shared = Arc::new(Shared::new(palette.clone(), pty.writer()));
        let applied = Applied::from(&settings.terminal);
        let term = Term::new(applied.config(), &size, Listener::new(shared.clone()));
        let term = Arc::new(FairMutex::new(term));
        let engine = Arc::new(Mutex::new(Engine::default()));
        emulator::spawn_reader(reader, Arc::downgrade(&term), engine.clone(), shared.clone(), egui_ctx.clone())?;
        if let Some(input) = spec.pending_input.as_deref() {
            pty.writer().write(input.as_bytes());
        }
        let watch = pty.pid().map(|pid| ProcWatch::new(pid, cfg!(windows)));
        Ok(TerminalPane {
            profile: profile.clone(),
            spawn_cwd: spec.cwd.clone().or_else(|| cwd.map(Path::to_path_buf)),
            egui_ctx: egui_ctx.clone(),
            term,
            engine,
            shared,
            pty,
            watch,
            size,
            applied,
            theme: None,
            palette,
            metrics: None,
            widths: GlyphWidths::default(),
            clicks: ClickTracker::default(),
            selecting: false,
            report: ReportState { button: None, last_cell: None },
            scroll: ScrollAccumulator::default(),
            scrollbar_grab: None,
            search: SearchState::default(),
            search_rect: None,
            input_bar: InputBar::default(),
            input_bar_override: extras.input_bar,
            hover: None,
            preedit: String::new(),
            bell_at: None,
            blink_epoch: Instant::now(),
            was_focused: false,
            suppress_text: false,
            block_above: None,
            attention: false,
            notifications: Vec::new(),
            looking: false,
            private: extras.private,
        })
    }

    /// Show/hide the command input bar for this pane.
    pub fn set_input_bar(&mut self, on: bool) {
        self.input_bar_override = Some(on);
        if on {
            self.input_bar.focus_request = true;
        }
    }

    /// Privacy terminal (no history file, not restored by spaces).
    pub fn is_private(&self) -> bool {
        self.private
    }

    /// Paste text into the shell (bracketed paste when the app enabled it).
    pub fn send_text(&mut self, text: &str) {
        self.paste(text);
    }

    /// Current working directory of the shell (OSC 7, else OS query).
    pub fn cwd(&self) -> Option<PathBuf> {
        if let Some(p) = self.shared.osc_cwd.lock().clone() {
            return Some(p);
        }
        self.watch.as_ref().and_then(|w| w.cwd()).or_else(|| self.spawn_cwd.clone())
    }

    pub fn profile(&self) -> &ShellProfile {
        &self.profile
    }

    pub fn is_exited(&self) -> bool {
        self.pty.is_exited() || self.shared.exit_requested.load(Ordering::SeqCst)
    }

    // ------------------------------------------------------------------ io

    /// Send user input: scrolls to the bottom and restarts the cursor blink.
    fn write_user_input(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.term.lock().scroll_display(Scroll::Bottom);
        self.blink_epoch = Instant::now();
        self.shared.writer.write(bytes);
    }

    fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.write_user_input(input::paste_bytes(text, bracketed));
    }

    fn paste_from_clipboard(&mut self) {
        match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(text) => self.paste(&text),
            Err(e) => log::debug!("clipboard read failed: {e}"),
        }
    }

    fn selected_text(&self) -> Option<String> {
        selection::selected_text(&self.term.lock())
    }

    /// Copy the selection; returns whether there was one.
    fn copy_selection(&self) -> bool {
        match self.selected_text() {
            Some(text) => {
                self.egui_ctx.copy_text(text);
                true
            }
            None => false,
        }
    }

    fn clear_selection(&self) {
        self.term.lock().selection = None;
    }

    /// Clear scrollback and screen, keeping the cursor line (like Cmd+K).
    fn clear_buffer(&mut self) {
        let mut term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let line = term.grid().cursor.point.line.0.max(0);
        let mut seq = String::new();
        if line > 0 {
            // Scroll the cursor line to the top, then move the cursor with it.
            seq.push_str(&format!("\x1b[{line}S\x1b[{line}A"));
        }
        seq.push_str("\x1b[3J");
        // A private parser so the reader's parse state is untouched.
        Processor::<StdSyncHandler>::new().advance(&mut *term, seq.as_bytes());
        term.selection = None;
        term.scroll_display(Scroll::Bottom);
    }

    // ------------------------------------------------------------------ events

    /// Handle events queued by the listener / reader. Dev-server URLs need a
    /// `Ctx`; without one (hidden pane) they stay queued.
    fn process_events(&mut self, mut ctx: Option<&mut Ctx>) {
        let events = std::mem::take(&mut *self.shared.ui_events.lock());
        let mut keep = Vec::new();
        for ev in events {
            match ev {
                UiEvent::ClipboardStore(text) => self.egui_ctx.copy_text(text),
                UiEvent::Bell => {
                    self.bell_at = Some(Instant::now());
                    if !self.looking {
                        self.attention = true;
                    }
                }
                UiEvent::Notify { title, body } => {
                    if !self.looking {
                        self.attention = true;
                        let text = match title {
                            Some(t) if !body.is_empty() => format!("{t}: {body}"),
                            Some(t) => t,
                            None => body,
                        };
                        // Bounded: a chatty program must not grow this forever.
                        if self.notifications.len() < 8 {
                            self.notifications.push(text);
                        }
                    }
                }
                UiEvent::DevServer(url) => match ctx.as_deref_mut() {
                    Some(c) => {
                        if c.settings.detect_dev_servers {
                            c.send(AppCommand::DevServerDetected(url));
                        }
                    }
                    None => keep.push(UiEvent::DevServer(url)),
                },
            }
        }
        if !keep.is_empty() {
            let mut q = self.shared.ui_events.lock();
            keep.append(&mut q);
            *q = keep;
        }
    }

    /// Apply settings/theme changes.
    fn sync_settings(&mut self, settings: &Settings, theme: &Theme) {
        let applied = Applied::from(&settings.terminal);
        if applied != self.applied {
            self.term.lock().set_options(applied.config());
            self.applied = applied;
        }
        if self.theme.as_ref() != Some(theme) {
            self.palette = Palette::from_theme(theme);
            *self.shared.palette.write() = self.palette.clone();
            self.theme = Some(theme.clone());
        }
    }

    /// End a synchronized update (DCS 2026) whose timeout expired, so a
    /// crashed program can't freeze the screen.
    fn check_sync_timeout(&self) {
        let Some(mut eng) = self.engine.try_lock() else { return };
        if let Some(deadline) = eng.processor.sync_timeout().sync_timeout() {
            let now = Instant::now();
            if now >= deadline {
                eng.processor.stop_sync(&mut *self.term.lock());
            } else {
                self.egui_ctx.request_repaint_after(deadline - now);
            }
        }
    }

    fn metrics(&mut self, ctx: &egui::Context, settings: &Settings) -> Metrics {
        let t = &settings.terminal;
        let ppp = ctx.pixels_per_point();
        let key = MetricsKey {
            size: t.font_size.to_bits(),
            line_height: t.line_height.to_bits(),
            ppp: ppp.to_bits(),
            font: settings.mono_font.clone(),
        };
        if let Some((k, m)) = &self.metrics {
            if *k == key {
                return m.clone();
            }
        }
        let font = FontId::monospace(t.font_size);
        let (w, h, ascent) = ctx.fonts_mut(|f| {
            let w = f.glyph_width(&font, 'M');
            let h = f.row_height(&font);
            let g = f.layout_no_wrap("M".into(), font.clone(), Color32::WHITE);
            let ascent = g.rows.first().and_then(|r| r.row.glyphs.first()).map(|g| g.font_ascent);
            (w, h, ascent.unwrap_or(h * 0.8))
        });
        let snap = |v: f32| (v * ppp).round() / ppp;
        let m = Metrics {
            cell: vec2(w.max(1.0), snap(h * t.line_height).max(1.0)),
            font,
            font_height: h,
            ascent,
            ppp,
        };
        self.widths.clear();
        self.metrics = Some((key, m.clone()));
        m
    }

    fn resize(&mut self, cols: usize, rows: usize, m: &Metrics) {
        let size = GridSize { cols: cols.clamp(2, MAX_COLS), rows: rows.clamp(1, MAX_ROWS) };
        let ws = WindowSize {
            num_lines: size.rows as u16,
            num_cols: size.cols as u16,
            cell_width: (m.cell.x * m.ppp).round() as u16,
            cell_height: (m.cell.y * m.ppp).round() as u16,
        };
        *self.shared.window_size.lock() = ws;
        if size == self.size {
            return;
        }
        self.size = size;
        self.term.lock().resize(size);
        self.pty.resize(pty::pty_size(
            ws.num_cols,
            ws.num_lines,
            ws.num_cols.saturating_mul(ws.cell_width),
            ws.num_lines.saturating_mul(ws.cell_height),
        ));
        self.hover = None;
    }

    fn input_bar_visible(&self, settings: &Settings) -> bool {
        self.input_bar_override.unwrap_or(settings.terminal.input_bar)
    }

    // ------------------------------------------------------------------ keyboard

    /// Terminal-level shortcuts. Returns true if `key` was consumed.
    fn shortcut(&mut self, key: Key, m: Modifiers, plat: Platform, mode: TermMode) -> bool {
        let mac = plat.mac;
        let primary = if mac { plat.cmd(m) && !m.ctrl } else { m.ctrl && m.shift && !m.alt };
        let alt_screen = mode.contains(TermMode::ALT_SCREEN);
        match key {
            Key::F if primary && (mac && !m.shift || !mac) => {
                self.search.open();
                true
            }
            Key::A if primary && (mac && !m.shift || !mac) => {
                selection::select_all(&mut self.term.lock());
                true
            }
            Key::C if !mac && primary => {
                self.copy_selection();
                true
            }
            Key::V if !mac && primary => {
                self.paste_from_clipboard();
                true
            }
            Key::K if mac && primary && !m.shift => {
                self.clear_buffer();
                true
            }
            Key::ArrowUp | Key::ArrowDown if primary && (!mac || m.shift) && !alt_screen => {
                self.jump_prompt(key == Key::ArrowUp);
                true
            }
            Key::PageUp | Key::PageDown | Key::Home | Key::End
                if m.shift && !m.ctrl && !m.alt && !plat.cmd(m) && !alt_screen =>
            {
                let scroll = match key {
                    Key::PageUp => Scroll::PageUp,
                    Key::PageDown => Scroll::PageDown,
                    Key::Home => Scroll::Top,
                    _ => Scroll::Bottom,
                };
                self.term.lock().scroll_display(scroll);
                true
            }
            _ => false,
        }
    }

    /// Scroll so the previous/next prompt is at the top of the viewport.
    fn jump_prompt(&mut self, up: bool) {
        let mut term = self.term.lock();
        let top = Line(-(term.grid().display_offset() as i32));
        let limit = term.total_lines();
        let target = blocks::find_prompt(&term, top, up, limit);
        match target {
            Some(line) => {
                let offset = (-line.0).max(0);
                let cur = term.grid().display_offset() as i32;
                term.scroll_display(Scroll::Delta(offset - cur));
            }
            None if !up => term.scroll_display(Scroll::Bottom),
            None => {}
        }
    }

    fn handle_keyboard(&mut self, events: &[Event], ui_mods: Modifiers, settings: &Settings, mode: TermMode) {
        let plat = Platform::current(settings.terminal.option_as_meta);
        let key_mode = KeyMode {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            newline_mode: mode.contains(TermMode::LINE_FEED_NEW_LINE),
        };
        let mut mods = ui_mods;
        let mut out: Vec<u8> = Vec::new();
        for ev in events {
            match ev {
                Event::Key { key, pressed: true, modifiers, .. } => {
                    mods = *modifiers;
                    self.suppress_text = false;
                    if self.shortcut(*key, *modifiers, plat, mode) {
                        self.suppress_text = true;
                        continue;
                    }
                    if let Some(bytes) = input::encode_key(*key, *modifiers, key_mode, plat) {
                        out.extend_from_slice(&bytes);
                        // egui may also send the character as text: drop it.
                        self.suppress_text = input::key_char(*key, modifiers.shift).is_some();
                    }
                }
                Event::Text(text) => {
                    if std::mem::take(&mut self.suppress_text) || plat.cmd(mods) {
                        continue;
                    }
                    out.extend(input::encode_text(text, plat.alt_is_meta(mods)));
                }
                Event::Ime(egui::ImeEvent::Preedit { text, .. }) => self.preedit = text.clone(),
                Event::Ime(egui::ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    out.extend_from_slice(text.as_bytes());
                }
                Event::Copy => {
                    if plat.mac {
                        self.copy_selection();
                    } else if self.copy_selection() {
                        self.clear_selection();
                    } else {
                        out.push(0x03);
                    }
                }
                Event::Cut => {
                    if !plat.mac {
                        out.push(0x18);
                    }
                }
                Event::Paste(text) => {
                    self.write_user_input(std::mem::take(&mut out));
                    self.paste(text);
                }
                _ => {}
            }
        }
        self.write_user_input(out);
    }

    // ------------------------------------------------------------------ mouse

    fn mouse_encoding(mode: TermMode) -> MouseEncoding {
        if mode.contains(TermMode::SGR_MOUSE) {
            MouseEncoding::Sgr
        } else if mode.contains(TermMode::UTF8_MOUSE) {
            MouseEncoding::Utf8
        } else {
            MouseEncoding::Legacy
        }
    }

    fn report(&mut self, button: MouseButton, action: MouseAction, cell: ViewCell, mods: Modifiers, mode: TermMode) {
        if let Some(bytes) = input::encode_mouse(button, action, cell.col, cell.line, mods, Self::mouse_encoding(mode)) {
            self.shared.writer.write(bytes);
        }
    }

    /// Move the end of the selection being dragged to `cell`.
    fn extend_selection(&self, cell: ViewCell) {
        let mut term = self.term.lock();
        let point = selection::to_point(term.grid().display_offset(), cell);
        if let Some(sel) = term.selection.as_mut() {
            sel.update(point, cell.side);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_mouse(
        &mut self,
        ui: &egui::Ui,
        ctx: &mut Ctx,
        resp: &egui::Response,
        events: &[Event],
        lay: &Layout,
        m: &Metrics,
        mode: TermMode,
        snap_rows: usize,
        history: usize,
    ) {
        let cols = self.size.cols;
        let rows = snap_rows;
        let offset = self.term.lock().grid().display_offset();
        let cell_at = |p: egui::Pos2| selection::cell_at(p, lay.origin, m.cell, cols, rows);
        let hovered = resp.hovered() || resp.is_pointer_button_down_on();
        let search_rect = self.search_rect.filter(|_| self.search.open);
        let in_grid = |p: egui::Pos2| {
            lay.hit.contains(p)
                && !(history > 0 && lay.scrollbar.contains(p))
                && !search_rect.is_some_and(|r| r.contains(p))
        };
        let plat = Platform::current(ctx.settings.terminal.option_as_meta);
        let link_mod = |mods: Modifiers| if plat.mac { mods.mac_cmd || mods.command } else { mods.ctrl };
        let reporting = |mods: Modifiers| mode.intersects(TermMode::MOUSE_MODE) && !mods.shift;

        for ev in events {
            match ev {
                Event::PointerButton { pos, button, pressed: true, modifiers } if hovered && in_grid(*pos) => {
                    let cell = cell_at(*pos);
                    if reporting(*modifiers) {
                        let b = match button {
                            PointerButton::Primary => MouseButton::Left,
                            PointerButton::Middle => MouseButton::Middle,
                            PointerButton::Secondary => MouseButton::Right,
                            _ => continue,
                        };
                        self.report.button = Some(b);
                        self.report.last_cell = Some((cell.line, cell.col));
                        self.report(b, MouseAction::Press, cell, *modifiers, mode);
                        continue;
                    }
                    if *button != PointerButton::Primary {
                        continue;
                    }
                    if link_mod(*modifiers) {
                        if let Some(target) = self.hover.as_ref().and_then(|h| h.target.clone()) {
                            open_target(ctx, target);
                            continue;
                        }
                    }
                    let point = selection::to_point(offset, cell);
                    let mut term = self.term.lock();
                    if modifiers.shift && term.selection.is_some() {
                        if let Some(sel) = term.selection.as_mut() {
                            sel.update(point, cell.side);
                        }
                    } else {
                        let clicks = self.clicks.press(Instant::now(), point);
                        term.selection = Some(Selection::new(selection::selection_type(clicks), point, cell.side));
                    }
                    self.selecting = true;
                }
                Event::PointerButton { pos, button, pressed: false, modifiers } => {
                    if let Some(b) = self.report.button.take() {
                        let released = matches!(
                            (b, button),
                            (MouseButton::Left, PointerButton::Primary)
                                | (MouseButton::Middle, PointerButton::Middle)
                                | (MouseButton::Right, PointerButton::Secondary)
                        );
                        if released {
                            if mode.intersects(TermMode::MOUSE_MODE) {
                                self.report(b, MouseAction::Release, cell_at(*pos), *modifiers, mode);
                            }
                        } else {
                            self.report.button = Some(b);
                        }
                    }
                    if *button == PointerButton::Primary && self.selecting {
                        self.extend_selection(cell_at(*pos));
                        self.selecting = false;
                        if ctx.settings.terminal.copy_on_select {
                            self.copy_selection();
                        }
                    }
                }
                Event::PointerMoved(pos) if self.selecting => self.extend_selection(cell_at(*pos)),
                // Linux primary-selection paste (middle click), unless the app wants the mouse.
                Event::MiddleClickPaste { pos, text } if hovered && in_grid(*pos) && !reporting(Modifiers::NONE) => {
                    self.paste(text);
                }
                Event::MouseWheel { unit, delta, modifiers, .. } if hovered => {
                    let lines = match unit {
                        egui::MouseWheelUnit::Point => delta.y / m.cell.y,
                        egui::MouseWheelUnit::Line => delta.y * 3.0,
                        egui::MouseWheelUnit::Page => delta.y * rows as f32,
                    };
                    let n = self.scroll.add(lines);
                    if n == 0 {
                        continue;
                    }
                    let pos = ui.input(|i| i.pointer.hover_pos()).unwrap_or(lay.origin);
                    if reporting(*modifiers) {
                        let b = if n > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
                        for _ in 0..n.unsigned_abs().min(20) {
                            self.report(b, MouseAction::Press, cell_at(pos), *modifiers, mode);
                        }
                    } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
                        let key = if n > 0 { Key::ArrowUp } else { Key::ArrowDown };
                        let km = KeyMode { app_cursor: mode.contains(TermMode::APP_CURSOR), newline_mode: false };
                        if let Some(bytes) = input::encode_key(key, Modifiers::NONE, km, plat) {
                            self.shared.writer.write(bytes.repeat(n.unsigned_abs().min(50) as usize));
                        }
                    } else {
                        self.term.lock().scroll_display(Scroll::Delta(n));
                    }
                }
                _ => {}
            }
        }

        // Motion: drag-select / motion reports (once per frame).
        let pointer = ui.input(|i| i.pointer.latest_pos());
        let mods = ui.input(|i| i.modifiers);
        if let Some(pos) = pointer {
            let cell = cell_at(pos);
            if self.selecting && ui.input(|i| i.pointer.primary_down()) {
                let auto = selection::drag_autoscroll(pos.y, lay.grid.top(), lay.grid.bottom(), m.cell.y);
                let mut term = self.term.lock();
                if auto != 0 {
                    term.scroll_display(Scroll::Delta(auto));
                    ui.ctx().request_repaint_after(Duration::from_millis(30));
                }
                drop(term);
                self.extend_selection(cell);
            } else if self.selecting {
                // Release happened outside our events (e.g. window lost focus).
                self.selecting = false;
            }
            let motion = mode.contains(TermMode::MOUSE_MOTION)
                || (mode.contains(TermMode::MOUSE_DRAG) && self.report.button.is_some());
            if motion && !mods.shift && (hovered || self.report.button.is_some()) && lay.hit.contains(pos) {
                let at = (cell.line, cell.col);
                if self.report.last_cell != Some(at) {
                    self.report.last_cell = Some(at);
                    let b = self.report.button.unwrap_or(MouseButton::NoButton);
                    self.report(b, MouseAction::Motion, cell, mods, mode);
                }
            }
        }
    }

    /// Recompute the hovered link (Cmd/Ctrl held) if the pointer cell changed.
    fn update_hover(&mut self, snap: &Snapshot, cell: Option<ViewCell>, generation: u64, cwd: Option<PathBuf>) {
        let Some(cell) = cell else {
            self.hover = None;
            return;
        };
        let key = (generation, snap.display_offset, cell.line, cell.col);
        if self.hover.as_ref().is_some_and(|h| h.key == key) {
            return;
        }
        let mut hover = HoverLink { key, target: None, cells: Vec::new() };
        if let Some(link) = snap.cell(cell.line, cell.col).and_then(|c| c.hyperlink.clone()) {
            // OSC 8 hyperlink. A refused target is neither underlined nor clickable.
            if let Some(target) = url_target(link.uri()) {
                // Underline every visible cell of the same link.
                for row in 0..snap.rows {
                    for col in 0..snap.cols {
                        if snap.cell(row, col).and_then(|c| c.hyperlink.as_ref()).is_some_and(|h| h.id() == link.id()) {
                            hover.cells.push((row, col));
                        }
                    }
                }
                hover.target = Some(target);
            }
        } else {
            let (text, map) = snap.logical_line(cell.line);
            if let Some(idx) = map.iter().position(|rc| *rc == (cell.line, cell.col)) {
                if let Some(l) = links::link_at(&text, idx) {
                    let target = match &l.target {
                        LinkTarget::Url(u) => url_target(u),
                        LinkTarget::Path { path, line, col } => {
                            let home = dirs::home_dir();
                            links::resolve_path(path, cwd.as_deref(), home.as_deref()).and_then(|p| {
                                if p.is_dir() {
                                    Some(OpenTarget::Dir(p))
                                } else if p.is_file() {
                                    Some(OpenTarget::File { path: p, line: *line, col: *col })
                                } else {
                                    None
                                }
                            })
                        }
                    };
                    if target.is_some() {
                        hover.cells = map.get(l.start..l.end).map(|s| s.to_vec()).unwrap_or_default();
                        hover.target = target;
                    }
                }
            }
        }
        self.hover = Some(hover);
    }


    // ------------------------------------------------------------------ overlays

    fn scrollbar(&mut self, ui: &mut egui::Ui, id: Id, track: Rect, theme: &Theme, pos: ScrollPos) {
        let ScrollPos { history, offset, rows } = pos;
        if history == 0 {
            self.scrollbar_grab = None;
            return;
        }
        let resp = ui.interact(track, id, Sense::click_and_drag());
        let total = (history + rows) as f32;
        let track_h = track.height();
        let thumb_h = (track_h * rows as f32 / total).clamp(16.0_f32.min(track_h), track_h);
        let free = (track_h - thumb_h).max(1.0);
        let frac = 1.0 - offset as f32 / history as f32;
        let thumb = Rect::from_min_size(pos2(track.left(), track.top() + free * frac), vec2(track.width(), thumb_h));

        if resp.drag_started() || resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                self.scrollbar_grab = Some(if thumb.contains(p) { p.y - thumb.top() } else { thumb_h / 2.0 });
            }
        }
        if let (Some(grab), Some(p)) = (self.scrollbar_grab, resp.interact_pointer_pos()) {
            if resp.dragged() || resp.clicked() {
                let f = ((p.y - grab - track.top()) / free).clamp(0.0, 1.0);
                let target = ((1.0 - f) * history as f32).round() as i32;
                let mut term = self.term.lock();
                let cur = term.grid().display_offset() as i32;
                term.scroll_display(Scroll::Delta(target - cur));
            }
        }
        if resp.drag_stopped() || (!resp.dragged() && !resp.is_pointer_button_down_on()) {
            self.scrollbar_grab = None;
        }
        let active = resp.hovered() || resp.dragged();
        if offset > 0 || active {
            let color = if active { theme.text_dim.0 } else { theme.text_faint.0 };
            let w = if active { 6.0 } else { 4.0 };
            let r = Rect::from_min_max(pos2(track.right() - w - 1.0, thumb.top()), pos2(track.right() - 1.0, thumb.bottom()));
            ui.painter().rect_filled(r, crate::theme::soft_radius(w), color);
        }
        if active {
            ui.ctx().set_cursor_icon(CursorIcon::Default);
        }
    }

    fn context_menu(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, has_selection: bool, show_bar: bool) {
        ui.set_min_width(180.0);
        if ui.add_enabled(has_selection, egui::Button::new("Copy")).clicked() {
            self.copy_selection();
            ui.close();
        }
        if ui.button("Paste").clicked() {
            self.paste_from_clipboard();
            ui.close();
        }
        if ui.button("Select All").clicked() {
            selection::select_all(&mut self.term.lock());
            ui.close();
        }
        if ui.button("Clear").clicked() {
            self.clear_buffer();
            ui.close();
        }
        if ui.button("Find…").clicked() {
            self.search.open();
            ui.close();
        }
        ui.separator();
        if ui.button(if show_bar { "Hide Input Bar" } else { "Show Input Bar" }).clicked() {
            self.input_bar_override = Some(!show_bar);
            if !show_bar {
                self.input_bar.focus_request = true;
            }
            ui.close();
        }
        ui.separator();
        if ui.button("Split Right").clicked() {
            ctx.send(AppCommand::SplitTerminal(SplitDir::Horizontal));
            ui.close();
        }
        if ui.button("Split Down").clicked() {
            ctx.send(AppCommand::SplitTerminal(SplitDir::Vertical));
            ui.close();
        }
        ui.separator();
        if ui.button("Close").clicked() {
            ctx.send(AppCommand::CloseActivePane);
            ui.close();
        }
    }
}

/// Block id the top visible rows belong to (prompt above the viewport),
/// cached per (output generation, scroll offset, rows).
fn block_above(
    cache: &mut BlockAboveCache,
    term: &Term,
    snap: &Snapshot,
    generation: u64,
) -> Option<u32> {
    let key = (generation, snap.display_offset, snap.rows);
    if let Some((k, v)) = *cache {
        if k == key {
            return v;
        }
    }
    let top = Line(-(snap.display_offset as i32));
    let v = blocks::find_prompt(term, top, true, BLOCK_SCAN_LIMIT).and_then(|l| blocks::line_marker(term, l));
    *cache = Some((key, v));
    v
}

/// Classify a URL for opening: local `file://` targets open in the app. Other
/// URLs go to the OS handler only for web and mail schemes, so a hyperlink
/// cannot launch arbitrary handlers (`ms-msdt:`, `vscode:`, `smb:`) or programs.
/// `None` means the link must not be opened.
fn url_target(url: &str) -> Option<OpenTarget> {
    if let Some(path) = links::file_url_to_path(url) {
        if path.is_dir() {
            return Some(OpenTarget::Dir(path));
        }
        if path.is_file() {
            return Some(OpenTarget::File { path, line: None, col: None });
        }
        return None;
    }
    let scheme = url::Url::parse(url).ok()?.scheme().to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto").then(|| OpenTarget::External(url.to_string()))
}

fn open_target(ctx: &mut Ctx, target: OpenTarget) {
    let cmd = match target {
        OpenTarget::External(url) => AppCommand::OpenExternal(url),
        OpenTarget::Dir(path) => AppCommand::RevealInExplorer(path),
        OpenTarget::File { path, line: Some(line), col } => AppCommand::OpenFileAt {
            path,
            line: line.saturating_sub(1),
            col: col.unwrap_or(1).saturating_sub(1),
        },
        OpenTarget::File { path, line: None, .. } => AppCommand::OpenFile(path),
    };
    ctx.send(cmd);
}

impl PaneView for TerminalPane {
    fn title(&self) -> String {
        if let Some(t) = self.shared.title.lock().as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            return t.to_string();
        }
        if let Some(cwd) = self.cwd() {
            return cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.display().to_string());
        }
        self.profile.name.clone()
    }

    fn icon(&self) -> &'static str {
        if self.private {
            egui_phosphor::regular::DETECTIVE
        } else {
            egui_phosphor::regular::TERMINAL_WINDOW
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, active: bool) -> bool {
        self.looking = active;
        if active {
            self.attention = false;
        }
        self.process_events(Some(ctx));
        self.sync_settings(ctx.settings, ctx.theme);
        self.check_sync_timeout();
        let theme = ctx.theme;
        let egui_ctx = ui.ctx().clone();
        let rect = ui.max_rect();
        let m = self.metrics(&egui_ctx, ctx.settings);
        let mode = *self.term.lock().mode();
        let alt_screen = mode.contains(TermMode::ALT_SCREEN);

        // ---- layout
        let show_bar = self.input_bar_visible(ctx.settings) && !alt_screen;
        let bar_h = if show_bar { self.input_bar.height(m.font_height).min(rect.height() * 0.5) } else { 0.0 };
        let snap_px = |v: f32| (v * m.ppp).round() / m.ppp;
        let origin = pos2(snap_px(rect.left() + PAD_LEFT), snap_px(rect.top() + PAD_TOP));
        let avail = vec2(rect.right() - PAD_RIGHT - origin.x, rect.bottom() - PAD_BOTTOM - bar_h - origin.y);
        let cols = ((avail.x / m.cell.x).floor().max(0.0) as usize).max(2);
        let rows = ((avail.y / m.cell.y).floor().max(0.0) as usize).max(1);
        self.resize(cols, rows, &m);
        let (cols, rows) = (self.size.cols, self.size.rows);
        let grid = Rect::from_min_size(origin, vec2(cols as f32 * m.cell.x, rows as f32 * m.cell.y));
        let hit = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - bar_h));
        let bar = show_bar.then(|| Rect::from_min_max(pos2(rect.left(), rect.bottom() - bar_h), rect.max));
        let scrollbar = Rect::from_min_max(pos2(rect.right() - SCROLLBAR_W, grid.top()), pos2(rect.right(), grid.bottom()));
        let lay = Layout { origin, hit, grid, bar, scrollbar };

        // ---- focus
        let id = ui.scope_id().with("psst-term-grid");
        let bar_id = id.with("input-bar");
        let search_id = id.with("search-field");
        let resp = ui.interact(hit, id, Sense::click_and_drag());
        let events = ui.input(|i| i.events.clone());
        let pressed_here = events.iter().any(|e| {
            matches!(e, Event::PointerButton { pos, pressed: true, .. } if hit.contains(*pos))
        }) && resp.hovered();
        let mut interacted = pressed_here;
        if pressed_here {
            ui.memory_mut(|mem| mem.request_focus(id));
        }
        let focused_id = ui.memory(|mem| mem.focused());
        if active {
            if focused_id.is_none() {
                if show_bar {
                    self.input_bar.focus_request = true;
                } else {
                    ui.memory_mut(|mem| mem.request_focus(id));
                }
            } else if !show_bar && focused_id == Some(bar_id) {
                ui.memory_mut(|mem| mem.request_focus(id));
            }
        } else if focused_id.is_some_and(|f| [id, bar_id, search_id].contains(&f)) {
            // Another pane became active: let it take keyboard focus.
            ui.memory_mut(|mem| {
                for own in [id, bar_id, search_id] {
                    mem.surrender_focus(own);
                }
            });
            egui_ctx.request_repaint();
        }
        let grid_focused = active && ui.memory(|mem| mem.has_focus(id));
        let pane_focused = grid_focused || (active && ui.memory(|mem| mem.has_focus(bar_id)));
        if grid_focused {
            ui.memory_mut(|mem| {
                mem.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true })
            });
        }
        if pane_focused != self.was_focused {
            self.was_focused = pane_focused;
            self.blink_epoch = Instant::now();
            let mut term = self.term.lock();
            term.is_focused = pane_focused;
            if mode.contains(TermMode::FOCUS_IN_OUT) {
                self.shared.writer.write(if pane_focused { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] });
            }
        }
        if !pane_focused {
            self.preedit.clear();
        }
        self.suppress_text = false;

        // ---- input
        if grid_focused {
            let mods = ui.input(|i| i.modifiers);
            self.handle_keyboard(&events, mods, ctx.settings, mode);
            interacted |= events.iter().any(|e| matches!(e, Event::Key { pressed: true, .. } | Event::Text(_)));
        }
        let history_now = self.term.lock().history_size();
        self.handle_mouse(ui, ctx, &resp, &events, &lay, &m, mode, rows, history_now);

        // ---- snapshot
        let generation = self.shared.generation.load(Ordering::Relaxed);
        let (mut snap, block_above, history, selection_present) = {
            let term = self.term.lock();
            let (matches, focused_match) = if self.search.open {
                let focused = self.search.focused.clone();
                (self.search.visible_matches(&term, generation).to_vec(), focused)
            } else {
                (Vec::new(), None)
            };
            let snap = render::snapshot(&term, &self.palette, &matches, focused_match.as_ref());
            let above = if snap.markers.first().copied().flatten().is_none() {
                block_above(&mut self.block_above, &term, &snap, generation)
            } else {
                None
            };
            let sel = term.selection.as_ref().is_some_and(|s| !s.is_empty());
            (snap, above, term.history_size(), sel)
        };

        // ---- links (hover with Cmd/Ctrl)
        let plat = Platform::current(ctx.settings.terminal.option_as_meta);
        let mods = ui.input(|i| i.modifiers);
        let link_mod = if plat.mac { mods.mac_cmd || mods.command } else { mods.ctrl };
        let pointer = ui.input(|i| i.pointer.hover_pos()).filter(|p| resp.hovered() && grid.contains(*p));
        let reporting = mode.intersects(TermMode::MOUSE_MODE) && !mods.shift;
        if link_mod && pointer.is_some() {
            let cell = pointer.map(|p| selection::cell_at(p, origin, m.cell, cols, rows));
            let cwd = self.cwd();
            self.update_hover(&snap, cell, generation, cwd);
        } else {
            self.hover = None;
        }
        let over_link = self.hover.as_ref().is_some_and(|h| h.target.is_some());
        if let Some(h) = &self.hover {
            if h.target.is_some() {
                for (r, c) in &h.cells {
                    if let Some(cell) = snap.cell_mut(*r, *c) {
                        cell.overlay |= OV_LINK;
                    }
                }
            }
        }
        if resp.hovered() && hit.contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or(rect.center())) {
            let icon = if over_link {
                CursorIcon::PointingHand
            } else if reporting {
                CursorIcon::Default
            } else {
                CursorIcon::Text
            };
            ui.ctx().set_cursor_icon(icon);
        }

        // ---- paint
        let painter = ui.painter_at(rect);
        let fill = theme.pane_fill(crate::theme::Hex(snap.bg));
        painter.rect_filled(rect, 0.0, fill);
        self.widths.prepare(&egui_ctx, &m.font, m.cell.x, &snap);
        let now = Instant::now();
        let since_input = now.saturating_duration_since(self.blink_epoch);
        let blinking = grid_focused
            && snap.cursor.is_some_and(|c| c.blinking)
            && since_input < BLINK_TIMEOUT;
        let blink_on = !blinking || (since_input.as_millis() / BLINK.as_millis()) % 2 == 0;
        if blinking {
            let ms = BLINK.as_millis() as u64;
            let into = (since_input.as_millis() as u64) % ms;
            egui_ctx.request_repaint_after(Duration::from_millis(ms - into));
        }
        let style = Style {
            selection: theme.term_selection.0,
            search_match: theme.warning.0.gamma_multiply(0.35),
            search_focused: theme.warning.0,
            separator: theme.border.0,
            gutter_ok: theme.text_faint.0,
            gutter_error: theme.error.0,
        };
        let statuses: HashMap<u32, Option<i32>> = {
            let all = self.shared.block_status.lock();
            snap.markers
                .iter()
                .flatten()
                .chain(block_above.iter())
                .filter_map(|id| all.get(id).map(|s| (*id, *s)))
                .collect()
        };
        let widths = &self.widths;
        let mut uniform = |c: char| widths.uniform(c);
        let cursor_info = snap.cursor;
        let frame = FrameInfo {
            origin,
            style: &style,
            cursor: CursorDraw { focused: grid_focused, blink_on },
            statuses: &statuses,
            block_above,
        };
        let list = render::build(&snap, &m, &frame, &mut uniform);
        render::paint(&painter, list, &m);

        // IME: tell the platform where the cursor is; draw the preedit text.
        if let Some(c) = cursor_info {
            let cursor_rect = Rect::from_min_size(
                pos2(origin.x + c.col as f32 * m.cell.x, origin.y + c.line as f32 * m.cell.y),
                m.cell,
            );
            if grid_focused {
                let to_global = ui.ctx().layer_transform_to_global(ui.layer_id()).unwrap_or_default();
                egui_ctx.output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Normal,
                        rect: to_global * grid,
                        cursor_rect: to_global * cursor_rect,
                        should_interrupt_composition: false,
                    })
                });
            }
            if !self.preedit.is_empty() {
                let galley = painter.layout_no_wrap(self.preedit.clone(), m.font.clone(), theme.text.0);
                let r = Rect::from_min_size(cursor_rect.min, vec2(galley.size().x, m.cell.y));
                painter.rect_filled(r, 0.0, theme.surface_active.0);
                painter.galley(pos2(r.left(), r.top() + m.text_dy()), galley, theme.text.0);
                painter.hline(r.x_range(), r.bottom() - 1.0, egui::Stroke::new(1.0, theme.text_dim.0));
            }
        }

        // Visual bell.
        if let Some(t) = self.bell_at {
            let age = now.saturating_duration_since(t);
            if age < BELL {
                let a = 1.0 - age.as_secs_f32() / BELL.as_secs_f32();
                painter.rect_filled(rect, 0.0, theme.text.0.gamma_multiply(0.07 * a));
                egui_ctx.request_repaint();
            } else {
                self.bell_at = None;
            }
        }

        // ---- overlays
        let offset = snap.display_offset;
        self.scrollbar(ui, id.with("scrollbar"), lay.scrollbar, theme, ScrollPos { history, offset, rows });
        if let Some(bar_rect) = lay.bar {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
            child.set_clip_rect(bar_rect.intersect(ui.clip_rect()));
            let font = FontId::monospace(ctx.settings.terminal.font_size);
            let action = self.input_bar.ui(&mut child, bar_id, theme, font);
            if self.input_bar.height(m.font_height) != bar_h {
                egui_ctx.request_repaint();
            }
            match action {
                InputBarAction::None => {}
                InputBarAction::Submit(text) => {
                    let bracketed = mode.contains(TermMode::BRACKETED_PASTE);
                    self.write_user_input(inputbar::submit_bytes(&text, bracketed));
                }
                InputBarAction::FocusGrid => ui.memory_mut(|mem| mem.request_focus(id)),
            }
            interacted |= child.ui_contains_pointer() && ui.input(|i| i.pointer.any_pressed());
        }
        // ---- search
        if self.search.open {
            let font_size = ctx.settings.terminal.font_size;
            let area = egui::Area::new(id.with("search"))
                .order(egui::Order::Middle)
                .fixed_pos(pos2(rect.right() - 6.0, rect.top() + 6.0))
                .pivot(egui::Align2::RIGHT_TOP)
                .constrain_to(rect)
                .show(&egui_ctx, |ui| self.search.bar_ui(ui, search_id, theme, font_size));
            self.search_rect = Some(area.response.rect);
            let action = area.inner;
            match action {
                SearchAction::None => {}
                SearchAction::Changed => {
                    self.search.recompile();
                    self.search.step(&mut self.term.lock(), true);
                }
                SearchAction::Older => {
                    self.search.step(&mut self.term.lock(), true);
                }
                SearchAction::Newer => {
                    self.search.step(&mut self.term.lock(), false);
                }
                SearchAction::Close => {
                    self.search.close();
                    ui.memory_mut(|mem| mem.request_focus(id));
                }
            }
            if action != SearchAction::None {
                egui_ctx.request_repaint();
            }
        }

        if !reporting || resp.context_menu_opened() {
            resp.context_menu(|ui| self.context_menu(ui, ctx, selection_present, show_bar));
        }
        interacted
    }

    fn is_busy(&self) -> bool {
        if self.is_exited() {
            return false;
        }
        match self.pty.foreground_job_running() {
            Some(busy) => busy,
            None => self.watch.as_ref().is_some_and(|w| w.has_children()),
        }
    }

    fn needs_attention(&self) -> bool {
        self.attention
    }

    fn take_notification(&mut self) -> Option<String> {
        (!self.notifications.is_empty()).then(|| self.notifications.remove(0))
    }

    fn on_hidden(&mut self) {
        self.looking = false;
        self.process_events(None);
        self.selecting = false;
        self.hover = None;
    }

    fn on_close(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.watch = None;
        self.pty.shutdown();
    }

    fn state(&self) -> Option<PaneState> {
        if self.private {
            return None;
        }
        Some(PaneState::Terminal { cwd: self.cwd(), profile: Some(self.profile.id.clone()) })
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::shell::{ShellKind, ShellProfile};
    use alacritty_terminal::index::Column;

    fn sh() -> ShellProfile {
        ShellProfile {
            id: "sh".into(),
            name: "sh".into(),
            program: "/bin/sh".into(),
            args: vec![],
            kind: ShellKind::Sh,
        }
    }

    #[test]
    fn link_targets_allow_only_web_mail_and_existing_files() {
        for url in ["https://example.com/a?b=1", "http://x.org", "mailto:someone@example.com"] {
            assert!(matches!(url_target(url), Some(OpenTarget::External(ref u)) if u == url), "{url}");
        }
        for url in [
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:query=x",
            "vscode://file/etc/passwd",
            "smb://server/share",
            "C:\\Users\\x\\evil.exe",
            "file:///definitely/not/here/psst-test",
        ] {
            assert!(url_target(url).is_none(), "{url} must not be opened");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "x").unwrap();
        let url = url::Url::from_file_path(&file).unwrap();
        assert!(matches!(url_target(url.as_str()), Some(OpenTarget::File { .. })));
    }

    fn settings() -> Settings {
        let mut s = Settings::default();
        s.terminal.shell_integration = false;
        s
    }

    fn screen_text(p: &TerminalPane) -> String {
        let term = p.term.lock();
        let mut out = String::new();
        for l in term.topmost_line().0..=term.bottommost_line().0 {
            let row = &term.grid()[Line(l)];
            for c in 0..term.columns() {
                out.push(row[Column(c)].c);
            }
            out.push('\n');
        }
        out
    }

    fn wait_for(p: &TerminalPane, what: &str) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if screen_text(p).contains(what) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn echo_marker_appears_in_grid() {
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir();
        let mut p = TerminalPane::spawn(&sh(), Some(&dir), None, &settings(), &ctx).unwrap();
        p.send_text("echo psst-$((40+2))-marker\n");
        assert!(wait_for(&p, "psst-42-marker"), "{}", screen_text(&p));
        assert!(!p.is_exited());
        p.on_close();
    }

    #[test]
    fn initial_command_runs_and_resize_reaches_the_pty() {
        let ctx = egui::Context::default();
        let mut p = TerminalPane::spawn(&sh(), None, Some("printf 'init-%s\\n' ok"), &settings(), &ctx).unwrap();
        assert!(wait_for(&p, "init-ok"), "{}", screen_text(&p));
        let m = Metrics { cell: vec2(8.0, 16.0), font: FontId::monospace(13.0), font_height: 15.0, ascent: 11.0, ppp: 1.0 };
        p.resize(57, 13, &m);
        assert_eq!(p.term.lock().columns(), 57);
        assert_eq!(p.term.lock().screen_lines(), 13);
        p.send_text("stty size\n");
        assert!(wait_for(&p, "13 57"), "{}", screen_text(&p));
        p.on_close();
    }

    #[test]
    fn notifications_and_bell_raise_attention_while_hidden() {
        let ctx = egui::Context::default();
        let mut p = TerminalPane::spawn(&sh(), None, None, &settings(), &ctx).unwrap();
        assert!(!p.needs_attention());
        p.send_text("printf '\\033]9;Claude needs your input\\007\\033]777;notify;Codex;done\\007'; echo sent-$((1+1))-notes\n");
        // Wait for the command's output, not the echo of the typed line.
        assert!(wait_for(&p, "sent-2-notes"), "{}", screen_text(&p));
        // The pane isn't visible: events are processed in `on_hidden`.
        p.on_hidden();
        assert!(p.needs_attention());
        assert_eq!(p.take_notification().as_deref(), Some("Claude needs your input"));
        assert_eq!(p.take_notification().as_deref(), Some("Codex: done"));
        assert_eq!(p.take_notification(), None);

        // A bell alone raises attention but queues no toast.
        p.attention = false;
        p.send_text("printf '\\007'; echo rang-$((1+1))\n");
        assert!(wait_for(&p, "rang-2"));
        p.on_hidden();
        assert!(p.needs_attention());
        assert_eq!(p.take_notification(), None);
        p.on_close();
    }

    #[test]
    fn private_terminals_are_not_restored_and_keep_no_history() {
        let ctx = egui::Context::default();
        let extras = SpawnExtras { private: true, input_bar: Some(true) };
        let mut p = TerminalPane::spawn_with(&sh(), None, None, &extras, &settings(), &ctx).unwrap();
        assert!(p.is_private());
        assert_eq!(p.state(), None, "never saved in spaces");
        assert_eq!(p.icon(), egui_phosphor::regular::DETECTIVE);
        assert_eq!(p.input_bar_override, Some(true));
        p.send_text("echo \"hist=[$HISTFILE] priv=$PSST_PRIVATE\"\n");
        assert!(wait_for(&p, "hist=[] priv=1"), "{}", screen_text(&p));
        p.on_close();
    }

    #[test]
    fn exit_is_detected() {
        let ctx = egui::Context::default();
        let p = TerminalPane::spawn(&sh(), None, Some("exit 0"), &settings(), &ctx).unwrap();
        let start = Instant::now();
        while !p.is_exited() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(p.is_exited());
        assert!(!p.is_busy());
    }

    #[test]
    fn device_status_reports_are_answered() {
        // `read` gets the terminal's reply to DSR 6 (cursor position report).
        let ctx = egui::Context::default();
        let mut p = TerminalPane::spawn(&sh(), None, None, &settings(), &ctx).unwrap();
        p.send_text("stty -echo -icanon min 1 time 0; printf '\\033[6n'; dd bs=1 count=6 2>/dev/null | od -c | head -1; stty sane\n");
        assert!(wait_for(&p, "033   ["), "{}", screen_text(&p));
        p.on_close();
    }

    #[test]
    fn title_and_cwd() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut p = TerminalPane::spawn(&sh(), Some(dir.path()), None, &settings(), &ctx).unwrap();
        let want = dir.path().file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(p.title(), want);
        p.send_text("printf '\\033]0;my-title\\007'; echo done-title\n");
        assert!(wait_for(&p, "done-title"));
        assert_eq!(p.title(), "my-title");
        assert_eq!(
            p.cwd().unwrap().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        p.on_close();
    }

    #[test]
    fn busy_while_a_foreground_job_runs() {
        let ctx = egui::Context::default();
        let mut p = TerminalPane::spawn(&sh(), None, None, &settings(), &ctx).unwrap();
        p.send_text("echo ready-busy\n");
        assert!(wait_for(&p, "ready-busy"));
        assert!(!p.is_busy());
        p.send_text("sleep 3\n");
        let start = Instant::now();
        while !p.is_busy() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(p.is_busy());
        p.on_close();
    }

    #[test]
    fn clear_buffer_keeps_cursor_line() {
        let ctx = egui::Context::default();
        let mut p = TerminalPane::spawn(&sh(), None, None, &settings(), &ctx).unwrap();
        p.send_text("for i in 1 2 3 4 5 6 7 8 9; do echo line-$i; done; echo end-clear\n");
        assert!(wait_for(&p, "end-clear"));
        std::thread::sleep(Duration::from_millis(200));
        p.clear_buffer();
        let text = screen_text(&p);
        assert!(!text.contains("line-1"), "{text}");
        assert_eq!(p.term.lock().history_size(), 0);
        p.on_close();
    }
}
