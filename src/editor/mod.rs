//! Code editor / file viewer pane.
//!
//! - Text files open in [`view::TextEditor`] (syntax highlighting, find/replace,
//!   vim mode, LSP integration). Markdown gets a rendered preview.
//! - Images open in an image viewer; binary, media and huge files show an info
//!   view with "Open Externally".
//! - Line endings, a UTF-8 BOM and UTF-16 are preserved on save; external
//!   changes are detected and reloaded (or flagged when there are unsaved edits).

pub mod buffer;
pub mod file;
pub mod find;
pub mod highlight;
pub mod image_view;
pub mod lang;
pub mod layout;
pub mod lsp_ui;
pub mod markdown;
pub mod ops;
pub mod themes;
pub mod view;
pub mod vim;

use crate::bus::{AppCommand, Ctx, NotifyKind, PaneState, PaneView};
use crate::lsp::LspResponse;
use crate::theme::Theme;
use egui::{Align2, FontId, Pos2, Rect, RichText, Stroke, Vec2};
use egui_phosphor::regular as icon;
use file::{Encoding, Fingerprint, LineEnding, Loaded, MediaKind};
use image_view::ImageView;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use view::{Action, TextEditor};

/// Names of the available syntax themes (first = default "OLED").
pub fn syntax_theme_names() -> Vec<String> {
    themes::names()
}

const DISK_CHECK: Duration = Duration::from_millis(1500);
const LSP_DEBOUNCE: Duration = Duration::from_millis(250);
const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);
const FORMAT_TIMEOUT: Duration = Duration::from_millis(1500);
const STATUS_H: f32 = 22.0;
const BANNER_H: f32 = 28.0;

/// Markdown display mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MdMode {
    Source,
    Split,
    Preview,
}

/// What a non-text file view shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InfoKind {
    Binary,
    Media(MediaKind),
    TooLarge,
}

/// A text file being edited.
struct TextFile {
    ed: TextEditor,
    encoding: Encoding,
    eol: LineEnding,
    size: u64,
    /// Dismissible notice (read-only reasons, mixed line endings).
    notice: Option<String>,
    markdown: bool,
    md_mode: Option<MdMode>,
}

enum Content {
    Loading(Receiver<io::Result<Loaded>>),
    Text(Box<TextFile>),
    Image(ImageView),
    Info { kind: InfoKind, size: u64 },
    Error(String),
}

pub struct EditorPane {
    path: PathBuf,
    content: Content,
    /// Last known on-disk state (our own saves update it).
    disk: Option<Fingerprint>,
    last_check: Instant,
    /// Changed on disk while there were unsaved edits.
    conflict: bool,
    deleted: bool,
    /// Path the language server knows this document by.
    lsp_open: Option<PathBuf>,
    lsp_version: u64,
    lsp_dirty_since: Option<Instant>,
    autosave_due: Option<Instant>,
    last_version: u64,
    /// Saving waits for formatting until this deadline.
    format_then_save: Option<Instant>,
    /// Line ending changed (not part of the text history).
    meta_dirty: bool,
    /// `:q!` — close without the unsaved-changes prompt.
    force_clean: bool,
    pending_goto: Option<(u32, u32)>,
    /// Background reload of a big file after an external change.
    reload_rx: Option<Receiver<io::Result<Loaded>>>,
    /// Set on first draw so the loader thread can wake the UI.
    egui_ctx: Arc<OnceLock<egui::Context>>,
    view_size: Vec2,
}

impl EditorPane {
    /// Open `path`: text files get the editor, images an image viewer,
    /// markdown an editor with rendered preview toggle.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let meta = std::fs::metadata(path)?;
        if meta.is_dir() {
            anyhow::bail!("{} is a directory", path.display());
        }
        let size = meta.len();
        let egui_ctx: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
        let content = match file::media_kind(path) {
            Some(MediaKind::Image) if size <= file::TOO_LARGE_LIMIT => Content::Image(ImageView::new(path)),
            Some(kind) => Content::Info { kind: InfoKind::Media(kind), size },
            None if size > file::TOO_LARGE_LIMIT => Content::Info { kind: InfoKind::TooLarge, size },
            None if size <= file::SYNC_READ_LIMIT => Self::content_from(path, file::load(path)?),
            None => {
                let wake = egui_ctx.clone();
                Content::Loading(file::load_async(path.to_path_buf(), move || {
                    if let Some(c) = wake.get() {
                        c.request_repaint();
                    }
                }))
            }
        };
        if matches!(content, Content::Loading(_) | Content::Text(_)) {
            highlight::warm_up();
            if lang::is_markdown(path) {
                markdown::warm_up();
            }
        }
        Ok(EditorPane {
            path: path.to_path_buf(),
            disk: file::fingerprint(path).ok(),
            content,
            last_check: Instant::now(),
            conflict: false,
            deleted: false,
            lsp_open: None,
            lsp_version: 0,
            lsp_dirty_since: None,
            autosave_due: None,
            last_version: 0,
            format_then_save: None,
            meta_dirty: false,
            force_clean: false,
            pending_goto: None,
            reload_rx: None,
            egui_ctx,
            view_size: Vec2::ZERO,
        })
    }

    fn content_from(path: &Path, loaded: Loaded) -> Content {
        match loaded {
            Loaded::Binary { size } => Content::Info { kind: InfoKind::Binary, size },
            Loaded::TooLarge { size } => Content::Info { kind: InfoKind::TooLarge, size },
            Loaded::Text { decoded, size, .. } => {
                let big = size > file::READ_ONLY_LIMIT;
                let lossy = decoded.encoding == Encoding::Lossy;
                let notice = if big {
                    Some(format!("Large file ({}): read-only, syntax highlighting off.", file::human_size(size)))
                } else if lossy {
                    Some("Not valid UTF-8: shown read-only with replacement characters.".to_string())
                } else if decoded.mixed_eol {
                    Some(format!("Mixed line endings: saving converts all to {}.", decoded.eol.label()))
                } else {
                    None
                };
                let markdown = lang::is_markdown(path);
                Content::Text(Box::new(TextFile {
                    ed: TextEditor::new(decoded.text, path, big || lossy, !big),
                    encoding: decoded.encoding,
                    eol: decoded.eol,
                    size,
                    notice,
                    markdown,
                    md_mode: None,
                }))
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Move cursor to 0-based line / char column and scroll it into view.
    pub fn goto(&mut self, line: u32, col: u32) {
        match &mut self.content {
            Content::Text(t) => {
                t.ed.goto(line as usize, col as usize);
                if t.md_mode == Some(MdMode::Preview) {
                    t.md_mode = Some(MdMode::Split);
                }
            }
            _ => self.pending_goto = Some((line, col)),
        }
    }

    /// Write the file now (no formatting). Errors are also reported via a toast.
    pub fn save(&mut self, ctx: &mut Ctx) -> anyhow::Result<()> {
        let r = self.write(ctx);
        if let Err(e) = &r {
            ctx.send(AppCommand::Notify {
                text: format!("Saving {} failed: {e:#}", self.title()),
                kind: NotifyKind::Error,
            });
        }
        r
    }

    fn write(&mut self, ctx: &mut Ctx) -> anyhow::Result<()> {
        let Content::Text(t) = &mut self.content else {
            anyhow::bail!("not a text file");
        };
        if t.ed.read_only {
            anyhow::bail!("file is read-only in the editor");
        }
        let bytes = file::encode(t.ed.doc.text(), t.encoding, t.eol);
        file::write_file(&self.path, &bytes)?;
        t.ed.doc.mark_saved();
        t.size = bytes.len() as u64;
        self.meta_dirty = false;
        self.deleted = false;
        self.conflict = false;
        self.autosave_due = None;
        self.format_then_save = None;
        self.disk = file::fingerprint(&self.path).ok();
        // Make sure the server has the saved text before `didSave`.
        self.flush_lsp(ctx);
        if self.lsp_open.is_some() {
            ctx.lsp.did_save(&self.path);
        }
        ctx.send(AppCommand::RefreshGit);
        Ok(())
    }

    /// Save, formatting first if configured (with a timeout).
    fn request_save(&mut self, ctx: &mut Ctx) {
        let read_only = matches!(&self.content, Content::Text(t) if t.ed.read_only);
        if read_only {
            ctx.send(AppCommand::info("This file is open read-only"));
            return;
        }
        if ctx.settings.editor.format_on_save && ctx.lsp.is_active_for(&self.path) && self.format_then_save.is_none() {
            self.flush_lsp(ctx);
            let (tab, spaces) = self.indent_params();
            ctx.lsp.request_formatting(&self.path, tab, spaces);
            self.format_then_save = Some(Instant::now() + FORMAT_TIMEOUT);
            return;
        }
        let _ = self.save(ctx);
    }

    fn indent_params(&self) -> (u32, bool) {
        match &self.content {
            Content::Text(t) => (t.ed.indent.width as u32, !t.ed.indent.use_tabs),
            _ => (4, true),
        }
    }

    /// Send a pending `didChange` right away.
    fn flush_lsp(&mut self, ctx: &mut Ctx) {
        let Content::Text(t) = &self.content else { return };
        if self.lsp_open.is_some() && t.ed.doc.version() != self.lsp_version {
            ctx.lsp.did_change(&self.path, t.ed.doc.text());
            self.lsp_version = t.ed.doc.version();
        }
        self.lsp_dirty_since = None;
    }

    fn sync_lsp(&mut self, ctx: &mut Ctx) {
        let Content::Text(t) = &self.content else { return };
        if self.lsp_open.as_deref() != Some(self.path.as_path()) {
            if let Some(old) = self.lsp_open.take() {
                ctx.lsp.did_close(&old);
            }
            ctx.lsp.did_open(&self.path, t.ed.doc.text());
            self.lsp_open = Some(self.path.clone());
            self.lsp_version = t.ed.doc.version();
        }
        if t.ed.doc.version() != self.lsp_version {
            let since = *self.lsp_dirty_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= LSP_DEBOUNCE {
                self.flush_lsp(ctx);
            } else if let Some(c) = self.egui_ctx.get() {
                c.request_repaint_after(LSP_DEBOUNCE - since.elapsed());
            }
        }
    }

    fn handle_lsp_responses(&mut self, ctx: &mut Ctx, now: f64) {
        if self.lsp_open.is_none() {
            return;
        }
        let responses = ctx.lsp.take_responses(&self.path);
        let Content::Text(t) = &mut self.content else { return };
        let mut save_now = false;
        for r in responses {
            match r {
                LspResponse::Completion(items) => t.ed.completion_arrived(items),
                LspResponse::Hover(text) => t.ed.hover_arrived(text),
                LspResponse::Definition(locs) => match locs.first() {
                    Some((p, pos)) if p == &self.path => t.ed.goto(pos.line as usize, pos.col as usize),
                    Some((p, pos)) => ctx.send(AppCommand::OpenFileAt { path: p.clone(), line: pos.line, col: pos.col }),
                    None => ctx.send(AppCommand::info("No definition found")),
                },
                LspResponse::Formatting(edits) => {
                    t.ed.apply_lsp_edits(&edits, now);
                    if self.format_then_save.is_some() {
                        save_now = true;
                    }
                }
            }
        }
        if save_now {
            let _ = self.save(ctx);
        }
    }

    fn handle_actions(&mut self, ctx: &mut Ctx) {
        let Content::Text(t) = &mut self.content else { return };
        let actions = std::mem::take(&mut t.ed.actions);
        let lsp = ctx.lsp.is_active_for(&self.path);
        // `:wq`: save synchronously (no format-on-save round trip) so the
        // close doesn't hit the unsaved-changes prompt.
        let closing = actions.contains(&Action::Close);
        for a in actions {
            let pos_of = |t: &TextFile, off: usize| lsp_ui::offset_to_pos(t.ed.doc.buf(), off);
            match a {
                Action::Save if closing => {
                    if self.save(ctx).is_err() {
                        return;
                    }
                }
                Action::Save => self.request_save(ctx),
                Action::Close => ctx.send(AppCommand::CloseActivePane),
                Action::ForceClose => {
                    self.force_clean = true;
                    ctx.send(AppCommand::CloseActivePane);
                }
                Action::Format | Action::Definition(_) | Action::Completion(_) | Action::Hover(_) if !lsp => {
                    if matches!(a, Action::Format | Action::Definition(_)) {
                        ctx.send(AppCommand::info("No language server is running for this file"));
                    }
                }
                Action::Format => {
                    self.flush_lsp(ctx);
                    let (tab, spaces) = self.indent_params();
                    ctx.lsp.request_formatting(&self.path, tab, spaces);
                }
                Action::Definition(off) | Action::Completion(off) | Action::Hover(off) => {
                    self.flush_lsp(ctx);
                    let Content::Text(t) = &self.content else { return };
                    let pos = pos_of(t, off);
                    match a {
                        Action::Definition(_) => ctx.lsp.request_definition(&self.path, pos),
                        Action::Completion(_) => ctx.lsp.request_completion(&self.path, pos),
                        _ => ctx.lsp.request_hover(&self.path, pos),
                    }
                }
            }
            if !matches!(self.content, Content::Text(_)) {
                return;
            }
        }
    }

    /// Poll the disk for external changes.
    fn check_disk(&mut self) {
        if self.last_check.elapsed() < DISK_CHECK || self.reload_rx.is_some() {
            return;
        }
        self.last_check = Instant::now();
        match file::fingerprint(&self.path) {
            Ok(fp) => {
                let reappeared = self.deleted;
                self.deleted = false;
                if Some(fp) == self.disk && !reappeared {
                    return;
                }
                let dirty = self.is_dirty();
                match &mut self.content {
                    Content::Text(_) if dirty => {
                        if !self.conflict {
                            self.conflict = true;
                        }
                    }
                    Content::Text(_) => self.reload(),
                    Content::Image(img) => {
                        if let Some(c) = self.egui_ctx.get() {
                            img.reload(c, &self.path);
                        }
                        self.disk = Some(fp);
                    }
                    _ => self.disk = Some(fp),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.deleted = true,
            Err(_) => {}
        }
    }

    /// Reload from disk, discarding local edits.
    fn reload(&mut self) {
        self.conflict = false;
        let size = file::fingerprint(&self.path).map(|f| f.len).unwrap_or(0);
        if size > file::SYNC_READ_LIMIT {
            let wake = self.egui_ctx.clone();
            self.reload_rx = Some(file::load_async(self.path.clone(), move || {
                if let Some(c) = wake.get() {
                    c.request_repaint();
                }
            }));
            return;
        }
        let r = file::load(&self.path);
        self.apply_reload(r);
    }

    fn apply_reload(&mut self, r: io::Result<Loaded>) {
        match r {
            Ok(Loaded::Text { decoded, size, fingerprint }) => {
                self.disk = fingerprint;
                self.meta_dirty = false;
                self.force_clean = false;
                if let Content::Text(t) = &mut self.content {
                    let big = size > file::READ_ONLY_LIMIT;
                    if big == t.ed.read_only || decoded.encoding == Encoding::Lossy {
                        t.ed.reload(decoded.text);
                        t.ed.read_only = big || decoded.encoding == Encoding::Lossy;
                        t.encoding = decoded.encoding;
                        t.eol = decoded.eol;
                        t.size = size;
                        return;
                    }
                }
                // Size class changed: rebuild the view.
                self.content = Self::content_from(&self.path, Loaded::Text { decoded, size, fingerprint });
            }
            Ok(other) => {
                self.disk = file::fingerprint(&self.path).ok();
                self.content = Self::content_from(&self.path, other);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.deleted = true,
            Err(e) => log::warn!("reload {}: {e}", self.path.display()),
        }
    }

    fn poll_loading(&mut self) {
        if let Content::Loading(rx) = &self.content {
            match rx.try_recv() {
                Ok(r) => {
                    self.content = match r {
                        Ok(l) => Self::content_from(&self.path, l),
                        Err(e) => Content::Error(format!("Cannot read file: {e}")),
                    };
                    self.disk = file::fingerprint(&self.path).ok();
                    if let (Some((l, c)), Content::Text(t)) = (self.pending_goto.take(), &mut self.content) {
                        t.ed.goto(l as usize, c as usize);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.content = Content::Error("Loading failed".into()),
            }
        }
        if let Some(rx) = &self.reload_rx {
            match rx.try_recv() {
                Ok(r) => {
                    self.reload_rx = None;
                    if self.is_dirty() {
                        self.conflict = true;
                    } else {
                        self.apply_reload(r);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.reload_rx = None,
            }
        }
        if let (Some((l, c)), Content::Text(t)) = (self.pending_goto, &mut self.content) {
            t.ed.goto(l as usize, c as usize);
            self.pending_goto = None;
        }
    }

    // ------------------------------------------------------------ drawing

    /// A one-line banner with buttons. Returns the clicked button index.
    fn banner(ui: &mut egui::Ui, rect: Rect, t: &Theme, color: egui::Color32, text: &str, buttons: &[&str]) -> Option<usize> {
        ui.painter().rect_filled(rect, 0.0, t.panel.0);
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, t.border.0));
        let mut clicked = None;
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(10.0, 2.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.label(RichText::new(icon::INFO).size(14.0).color(color));
        child.label(RichText::new(text).size(12.0).color(t.text.0));
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (i, b) in buttons.iter().enumerate().rev() {
                if ui.add(egui::Button::new(RichText::new(*b).size(12.0))).clicked() {
                    clicked = Some(i);
                }
            }
        });
        clicked
    }

    fn info_view(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, rect: Rect, kind: InfoKind, size: u64) {
        let t = ctx.theme;
        let (ic, title, detail) = match kind {
            InfoKind::Binary => (icon::FILE, "Binary file".to_string(), "This file can't be displayed as text."),
            InfoKind::TooLarge => (icon::FILE, "File too large".to_string(), "Files over 50 MB are not opened in the editor."),
            InfoKind::Media(m) => (
                match m {
                    MediaKind::Pdf => icon::FILE_PDF,
                    MediaKind::Audio => icon::FILE_AUDIO,
                    MediaKind::Video => icon::FILE_VIDEO,
                    MediaKind::Archive => icon::FILE_ZIP,
                    MediaKind::Image => icon::FILE_IMAGE,
                },
                m.label().to_string(),
                "Preview is not supported for this file type.",
            ),
        };
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)));
        child.add_space((rect.height() / 2.0 - 90.0).max(12.0));
        child.label(RichText::new(ic).size(40.0).color(t.text_faint.0));
        child.add_space(8.0);
        child.label(RichText::new(title).size(16.0).color(t.text.0));
        child.label(RichText::new(self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).color(t.text_dim.0));
        child.label(RichText::new(format!("{} · {}", file::human_size(size), detail)).size(12.0).color(t.text_faint.0));
        child.add_space(12.0);
        if child.button(format!("{}  Open Externally", icon::ARROW_SQUARE_OUT)).clicked() {
            ctx.send(AppCommand::OpenExternal(self.path.display().to_string()));
        }
        if child.add(egui::Button::new(RichText::new("Reveal in Explorer").color(t.text_dim.0)).frame(false)).clicked() {
            ctx.send(AppCommand::RevealInExplorer(self.path.clone()));
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, rect: Rect) {
        let t = ctx.theme;
        let (bg, line_c) = match &self.content {
            Content::Text(tf) => (tf.ed.colors().bg, t.border.0),
            _ => (t.bg.0, t.border.0),
        };
        ui.painter().rect_filled(rect, 0.0, bg);
        ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, line_c));
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(10.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.spacing_mut().item_spacing.x = 14.0;
        let dim = |s: String| RichText::new(s).size(11.5).color(t.text_dim.0);
        let faint = |s: String| RichText::new(s).size(11.5).color(t.text_faint.0);
        match &mut self.content {
            Content::Text(tf) => {
                let ed = &mut tf.ed;
                if let Some((label, extra)) = ed.vim_status() {
                    child.label(RichText::new(label).size(11.5).strong().color(t.text.0));
                    if !extra.is_empty() {
                        child.label(RichText::new(extra).size(11.5).monospace().color(t.text.0));
                    }
                }
                let (l, c) = ed.caret();
                let mut pos = format!("Ln {}, Col {}", l + 1, c + 1);
                let (chars, lines) = ed.selection_stats();
                if chars > 0 {
                    pos.push_str(&if lines > 1 { format!("  ({chars} selected, {lines} lines)") } else { format!("  ({chars} selected)") });
                }
                child.label(dim(pos));
                if ed.read_only {
                    child.label(faint(format!("{} Read-only", icon::LOCK_SIMPLE)));
                }
                let diags = ctx.lsp.diagnostics(&self.path);
                let (e, w) = lsp_ui::diag_counts(diags);
                child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tf.markdown {
                        let mode = tf.md_mode.unwrap_or(MdMode::Source);
                        for (m, ic, tip) in [(MdMode::Preview, icon::EYE, "Preview"), (MdMode::Split, icon::COLUMNS, "Split"), (MdMode::Source, icon::CODE, "Source")] {
                            let on = mode == m;
                            let r = ui
                                .add(egui::Button::new(RichText::new(ic).size(13.0).color(if on { t.text.0 } else { t.text_faint.0 })).frame(false))
                                .on_hover_text(tip);
                            if r.clicked() {
                                tf.md_mode = Some(m);
                            }
                        }
                    }
                    let eol = ui.add(egui::Button::new(dim(tf.eol.label().into())).frame(false)).on_hover_text("Line endings (click to toggle)");
                    if eol.clicked() && !tf.ed.read_only {
                        tf.eol = match tf.eol {
                            LineEnding::Lf => LineEnding::CrLf,
                            LineEnding::CrLf => LineEnding::Lf,
                        };
                        self.meta_dirty = true;
                    }
                    ui.label(dim(tf.encoding.label().into()));
                    let ind = tf.ed.indent;
                    ui.label(dim(if ind.use_tabs { format!("Tabs: {}", ind.width) } else { format!("Spaces: {}", ind.width) }));
                    ui.label(dim(tf.ed.language().to_string()));
                    if e + w > 0 {
                        let r = ui.add(
                            egui::Button::new(
                                RichText::new(format!("{} {e}  {} {w}", icon::X_CIRCLE, icon::WARNING))
                                    .size(11.5)
                                    .color(if e > 0 { t.error.0 } else { t.warning.0 }),
                            )
                            .frame(false),
                        );
                        if r.on_hover_text("Next problem (F8)").clicked() {
                            tf.ed.jump_diagnostic(diags, true);
                        }
                    }
                });
            }
            Content::Image(img) => {
                if let Some(sz) = img.size {
                    child.label(dim(format!("{} × {}", sz.x as u32, sz.y as u32)));
                }
                let size = self.disk.map(|d| d.len).unwrap_or(0);
                child.label(dim(file::human_size(size)));
                child.label(dim(img.zoom_label(self.view_size)));
                child.label(faint("Scroll to zoom · drag to pan · double-click to fit".into()));
            }
            Content::Info { size, .. } => {
                child.label(dim(file::human_size(*size)));
            }
            Content::Loading(_) | Content::Error(_) => {}
        }
    }

    fn text_ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, rect: Rect, active: bool) -> bool {
        let now = ui.input(|i| i.time);
        let diags = ctx.lsp.diagnostics(&self.path).to_vec();
        let lsp = ctx.lsp.is_active_for(&self.path);
        let Content::Text(tf) = &mut self.content else { return false };
        let frame = view::Frame { settings: &ctx.settings.editor, app: ctx.theme, active, diagnostics: &diags, lsp };
        if tf.markdown && tf.md_mode.is_none() {
            tf.md_mode = Some(if rect.width() >= 1000.0 { MdMode::Split } else { MdMode::Source });
        }
        let mode = if tf.markdown { tf.md_mode.unwrap_or(MdMode::Source) } else { MdMode::Source };
        let mut interacted = false;
        let id = ui.scope_id().with("md-preview");
        match mode {
            MdMode::Source => interacted = tf.ed.ui(ui, rect, &frame),
            MdMode::Preview => Self::preview(ui, ctx.theme, rect, id, tf.ed.doc.text(), &self.path),
            MdMode::Split => {
                let mid = (rect.center().x).round();
                let left = Rect::from_min_max(rect.min, Pos2::new(mid, rect.bottom()));
                let right = Rect::from_min_max(Pos2::new(mid + 1.0, rect.top()), rect.max);
                interacted = tf.ed.ui(ui, left, &frame);
                ui.painter().vline(mid + 0.5, rect.y_range(), Stroke::new(1.0, ctx.theme.border.0));
                Self::preview(ui, ctx.theme, right, id, tf.ed.doc.text(), &self.path);
            }
        }
        let _ = now;
        interacted
    }

    fn preview(ui: &mut egui::Ui, t: &Theme, rect: Rect, id: egui::Id, text: &str, path: &Path) {
        ui.painter().rect_filled(rect, 0.0, t.bg.0);
        // Keep a right margin: code blocks fill the available width.
        let inner = Rect::from_min_max(rect.min, Pos2::new((rect.right() - 16.0).max(rect.left()), rect.bottom()));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt("md").layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        if !markdown::show(&mut child, id, text, path) {
            child.painter().text(rect.center(), Align2::CENTER_CENTER, "Loading preview…", FontId::proportional(12.0), t.text_faint.0);
            ui.ctx().request_repaint_after(Duration::from_millis(60));
        }
    }

    fn autosave(&mut self, ctx: &mut Ctx) {
        let Content::Text(t) = &self.content else { return };
        let version = t.ed.doc.version();
        let changed = version != self.last_version;
        self.last_version = version;
        if !ctx.settings.editor.autosave || t.ed.read_only || self.deleted || self.conflict {
            self.autosave_due = None;
            return;
        }
        if changed && self.is_dirty() {
            self.autosave_due = Some(Instant::now() + AUTOSAVE_DELAY);
        }
        if let Some(due) = self.autosave_due {
            if Instant::now() >= due {
                self.autosave_due = None;
                if self.is_dirty() {
                    self.request_save(ctx);
                }
            } else if let Some(c) = self.egui_ctx.get() {
                c.request_repaint_after(due - Instant::now());
            }
        }
    }
}

impl PaneView for EditorPane {
    fn title(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn icon(&self) -> &'static str {
        match &self.content {
            Content::Image(_) => icon::FILE_IMAGE,
            Content::Text(t) if t.markdown => icon::FILE_TEXT,
            Content::Info { kind: InfoKind::Media(MediaKind::Pdf), .. } => icon::FILE_PDF,
            Content::Info { .. } => icon::FILE,
            _ => icon::FILE_CODE,
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, active: bool) -> bool {
        let _ = self.egui_ctx.set(ui.ctx().clone());
        let now = ui.input(|i| i.time);
        self.poll_loading();
        self.check_disk();
        if let Content::Text(_) = self.content {
            self.sync_lsp(ctx);
            self.handle_lsp_responses(ctx, now);
            if let Some(deadline) = self.format_then_save {
                if Instant::now() >= deadline {
                    // Formatting timed out: save as is.
                    let _ = self.save(ctx);
                } else {
                    ui.ctx().request_repaint_after(deadline - Instant::now());
                }
            }
            if active && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
                self.request_save(ctx);
            }
        }
        ui.ctx().request_repaint_after(DISK_CHECK);

        let full = ui.max_rect();
        let bg = match &self.content {
            Content::Text(t) => t.ed.colors().bg,
            _ => ctx.theme.bg.0,
        };
        ui.painter().rect_filled(full, 0.0, bg);
        let mut body = Rect::from_min_max(full.min, Pos2::new(full.right(), full.bottom() - STATUS_H));
        let t = ctx.theme;

        // Banners.
        if self.conflict {
            let r = Rect::from_min_size(body.min, Vec2::new(body.width(), BANNER_H));
            match Self::banner(ui, r, t, t.warning.0, "File changed on disk.", &["Reload", "Keep mine"]) {
                Some(0) => self.reload(),
                Some(_) => {
                    self.conflict = false;
                    self.disk = file::fingerprint(&self.path).ok();
                }
                None => {}
            }
            body.min.y += BANNER_H;
        }
        if self.deleted {
            let r = Rect::from_min_size(body.min, Vec2::new(body.width(), BANNER_H));
            let can_save = matches!(&self.content, Content::Text(t) if !t.ed.read_only);
            let buttons: &[&str] = if can_save { &["Save", "Close"] } else { &["Close"] };
            match Self::banner(ui, r, t, t.error.0, "File was deleted from disk.", buttons) {
                Some(0) if can_save => {
                    let _ = self.save(ctx);
                }
                Some(_) => ctx.send(AppCommand::CloseActivePane),
                None => {}
            }
            body.min.y += BANNER_H;
        }
        if let Content::Text(tf) = &mut self.content {
            if let Some(n) = tf.notice.clone() {
                let r = Rect::from_min_size(body.min, Vec2::new(body.width(), BANNER_H));
                if Self::banner(ui, r, t, t.info.0, &n, &["Dismiss"]).is_some() {
                    tf.notice = None;
                }
                body.min.y += BANNER_H;
            }
        }
        self.view_size = body.size();

        let mut interacted = false;
        match &mut self.content {
            Content::Loading(_) => {
                ui.painter().text(body.center(), Align2::CENTER_CENTER, "Loading…", FontId::proportional(13.0), t.text_dim.0);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            Content::Error(e) => {
                let e = e.clone();
                ui.painter().text(body.center(), Align2::CENTER_CENTER, e, FontId::proportional(13.0), t.error.0);
            }
            Content::Info { kind, size } => {
                let (k, s) = (*kind, *size);
                self.info_view(ui, ctx, body, k, s);
            }
            Content::Image(img) => {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
                child.set_clip_rect(body.intersect(ui.clip_rect()));
                img.ui(&mut child, t);
            }
            Content::Text(_) => {
                interacted = self.text_ui(ui, ctx, body, active);
                self.handle_actions(ctx);
                self.autosave(ctx);
            }
        }
        let status = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - STATUS_H), full.max);
        self.status_bar(ui, ctx, status);
        interacted
    }

    fn is_dirty(&self) -> bool {
        if self.force_clean {
            return false;
        }
        match &self.content {
            Content::Text(t) => t.ed.doc.is_modified() || self.meta_dirty,
            _ => false,
        }
    }

    fn on_hidden(&mut self) {
        if let Content::Text(t) = &mut self.content {
            t.ed.on_hidden();
        }
    }

    fn on_path_renamed(&mut self, from: &Path, to: &Path) {
        let Some(new) = file::renamed_path(&self.path, from, to) else { return };
        self.path = new;
        match &mut self.content {
            Content::Text(t) => {
                t.ed.set_path(&self.path);
                t.markdown = lang::is_markdown(&self.path);
            }
            Content::Image(img) => {
                if let Some(c) = self.egui_ctx.get() {
                    img.reload(c, &self.path);
                }
            }
            _ => {}
        }
        self.disk = file::fingerprint(&self.path).ok();
        self.deleted = false;
    }

    fn on_path_deleted(&mut self, path: &Path) {
        if file::is_affected_by_delete(&self.path, path) {
            self.deleted = true;
        }
    }

    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Editor { path: self.path.clone() })
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::AppCommand;
    use crate::lsp::LspManager;
    use crate::settings::Settings;

    struct Env {
        theme: Theme,
        settings: Settings,
        cmds: Vec<AppCommand>,
        lsp: LspManager,
    }

    impl Env {
        fn new() -> Self {
            Env { theme: Theme::oled(), settings: Settings::default(), cmds: Vec::new(), lsp: LspManager::new() }
        }
        fn ctx(&mut self) -> Ctx<'_> {
            Ctx {
                theme: &self.theme,
                settings: &self.settings,
                root: Path::new("/"),
                cmds: &mut self.cmds,
                lsp: &mut self.lsp,
                window: None,
            }
        }
    }

    fn editor(p: &mut EditorPane) -> &mut TextEditor {
        match &mut p.content {
            Content::Text(t) => &mut t.ed,
            _ => panic!("not text"),
        }
    }

    #[test]
    fn crlf_bom_roundtrip_through_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"\xEF\xBB\xBFone\r\ntwo\r\n").unwrap();
        let mut pane = EditorPane::open(&path).unwrap();
        assert!(!pane.is_dirty());
        let ed = editor(&mut pane);
        assert_eq!(ed.doc.text(), "one\ntwo\n");
        ed.doc.replace(3..3, "!", buffer::EditKind::Typing, 0.0);
        assert!(pane.is_dirty());
        let mut env = Env::new();
        pane.save(&mut env.ctx()).unwrap();
        assert!(!pane.is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), b"\xEF\xBB\xBFone!\r\ntwo\r\n");
        assert!(env.cmds.contains(&AppCommand::RefreshGit));
    }

    #[test]
    fn kinds() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("x.dat");
        std::fs::write(&bin, b"\x00\x01\x02").unwrap();
        let p = EditorPane::open(&bin).unwrap();
        assert!(matches!(p.content, Content::Info { kind: InfoKind::Binary, .. }));
        let img = dir.path().join("x.png");
        std::fs::write(&img, b"not really").unwrap();
        assert!(matches!(EditorPane::open(&img).unwrap().content, Content::Image(_)));
        let pdf = dir.path().join("x.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        assert!(matches!(EditorPane::open(&pdf).unwrap().content, Content::Info { kind: InfoKind::Media(MediaKind::Pdf), .. }));
        assert!(EditorPane::open(dir.path()).is_err());
        assert!(EditorPane::open(&dir.path().join("missing")).is_err());
        let lossy = dir.path().join("l.txt");
        std::fs::write(&lossy, b"caf\xE9").unwrap();
        let mut p = EditorPane::open(&lossy).unwrap();
        assert!(editor(&mut p).read_only);
        let mut env = Env::new();
        assert!(p.save(&mut env.ctx()).is_err());
        assert_eq!(std::fs::read(&lossy).unwrap(), b"caf\xE9");
    }

    #[test]
    fn big_files_load_in_background() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.txt");
        let line = "0123456789".repeat(10) + "\n";
        std::fs::write(&path, line.repeat(20_000)).unwrap();
        let mut p = EditorPane::open(&path).unwrap();
        assert!(matches!(p.content, Content::Loading(_)));
        p.goto(500, 3);
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(p.content, Content::Loading(_)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            p.poll_loading();
        }
        let ed = editor(&mut p);
        assert_eq!(ed.doc.buf().line_count(), 20_001);
        assert_eq!(ed.caret(), (500, 3));
        assert!(!ed.read_only);
    }

    #[test]
    fn external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "one\n").unwrap();
        let mut p = EditorPane::open(&path).unwrap();
        // Clean: silent reload.
        std::fs::write(&path, "one\ntwo and more\n").unwrap();
        p.last_check = Instant::now() - DISK_CHECK;
        p.check_disk();
        assert_eq!(editor(&mut p).doc.text(), "one\ntwo and more\n");
        assert!(!p.conflict);
        // Dirty: conflict banner instead.
        editor(&mut p).doc.replace(0..0, "x", buffer::EditKind::Typing, 0.0);
        std::fs::write(&path, "changed\n").unwrap();
        p.last_check = Instant::now() - DISK_CHECK;
        p.check_disk();
        assert!(p.conflict);
        assert!(editor(&mut p).doc.text().starts_with("xone"));
        p.reload();
        assert_eq!(editor(&mut p).doc.text(), "changed\n");
        assert!(!p.is_dirty());
        // Deleted.
        std::fs::remove_file(&path).unwrap();
        p.last_check = Instant::now() - DISK_CHECK;
        p.check_disk();
        assert!(p.deleted);
        // Saving recreates it.
        let mut env = Env::new();
        p.save(&mut env.ctx()).unwrap();
        assert!(path.exists());
        assert!(!p.deleted);
    }

    #[test]
    fn rename_and_delete_notifications() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let path = sub.join("a.rs");
        std::fs::write(&path, "fn x() {}\n").unwrap();
        let mut p = EditorPane::open(&path).unwrap();
        let moved = dir.path().join("moved");
        std::fs::rename(&sub, &moved).unwrap();
        p.on_path_renamed(&sub, &moved);
        assert_eq!(p.path(), moved.join("a.rs"));
        assert!(!p.deleted);
        p.on_path_deleted(&dir.path().join("other"));
        assert!(!p.deleted);
        p.on_path_deleted(&moved);
        assert!(p.deleted);
        assert_eq!(p.state(), Some(PaneState::Editor { path: moved.join("a.rs") }));
    }

    #[test]
    fn goto_before_first_frame_and_force_clean() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "a\nbé c\n").unwrap();
        let mut p = EditorPane::open(&path).unwrap();
        p.goto(1, 2);
        assert_eq!(editor(&mut p).caret(), (1, 2));
        editor(&mut p).doc.replace(0..0, "x", buffer::EditKind::Typing, 0.0);
        assert!(p.is_dirty());
        p.force_clean = true;
        assert!(!p.is_dirty());
        assert_eq!(syntax_theme_names()[0], "OLED");
    }
}
