//! The diff pane (one file, staged or unstaged, with per-hunk actions) and
//! the virtualized diff renderer shared with the history view.

use super::cli::{discover, join_repo_path, repo_relative, Discovery, Git, GitError, RepoInfo};
use super::diff::{display_width, parse_diff, read_capped, untracked_diff, FileDiff, LineKind};
use super::log::DIFF_OPTS;
use super::ops;
use super::patch::{apply_hunk, HunkAction};
use super::task::{Poll, Task};
use super::widgets::{self, confirm_modal, small_button, ConfirmResult, ARROW};
use crate::bus::{AppCommand, Ctx, PaneState, PaneView};
use crate::theme::Theme;
use egui::{Align, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, UiBuilder, Vec2};
use egui_phosphor::regular as icon;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often a visible diff re-checks the file.
const AUTO_REFRESH: Duration = Duration::from_secs(2);
/// Larger diffs are not rendered.
const MAX_DIFF_BYTES: usize = 64 * 1024 * 1024;

// ------------------------------------------------------------------ renderer

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// Spacer between hunks.
    Gap,
    Hunk(usize),
    Line(usize, usize),
}

/// Precomputed row list for rendering a [`FileDiff`] with virtualization.
#[derive(Clone, Debug, Default)]
pub struct DiffLayout {
    rows: Vec<Row>,
    max_chars: usize,
    digits: usize,
}

impl DiffLayout {
    /// Build the row list (O(lines); run it off the UI thread for big diffs).
    pub fn new(diff: &FileDiff) -> Self {
        let mut rows = Vec::new();
        let mut max_chars = 0;
        let mut max_no = 0u32;
        for (hi, h) in diff.hunks.iter().enumerate() {
            if hi > 0 {
                rows.push(Row::Gap);
            }
            rows.push(Row::Hunk(hi));
            max_chars = max_chars.max(h.header().chars().count());
            for (li, l) in h.lines.iter().enumerate() {
                rows.push(Row::Line(hi, li));
                let n = display_width(&l.raw);
                // Room for the "⊘ no newline" marker.
                max_chars = max_chars.max(n + if l.no_newline { 14 } else { 0 });
                max_no = max_no.max(l.old_no.unwrap_or(0)).max(l.new_no.unwrap_or(0));
            }
        }
        let digits = max_no.max(1).to_string().len().max(3);
        DiffLayout { rows, max_chars, digits }
    }

    /// No rows (no hunks).
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// Rendering options for [`show_diff`].
pub struct DiffOptions<'a> {
    /// Monospace font size in points.
    pub font_size: f32,
    /// Buttons shown on each hunk header (empty = read-only).
    pub actions: &'a [HunkAction],
    /// Whether the buttons are clickable.
    pub enabled: bool,
}

/// Draw a diff filling the available space. Returns a clicked hunk action.
pub fn show_diff(
    ui: &mut egui::Ui,
    theme: &Theme,
    opts: &DiffOptions,
    diff: &FileDiff,
    layout: &DiffLayout,
    salt: impl Hash + std::fmt::Debug,
) -> Option<(usize, HunkAction)> {
    let (font_size, actions, enabled) = (opts.font_size, opts.actions, opts.enabled);
    let font = FontId::monospace(font_size);
    let small = FontId::monospace((font_size - 1.0).max(8.0));
    let row_h = (font_size * 1.5).round().max(14.0);
    let char_w = ui.ctx().fonts_mut(|f| f.glyph_width(&font, '0')).max(1.0);
    let num_w = char_w * layout.digits as f32 + 10.0;
    let marker_w = char_w + 10.0;
    let gutter = num_w * 2.0 + marker_w;
    let text_x = gutter + 6.0;
    let content_w = text_x + layout.max_chars as f32 * char_w + 24.0;
    let add_bg = theme.success.0.gamma_multiply(0.12);
    let del_bg = theme.error.0.gamma_multiply(0.14);
    let add_gutter = theme.success.0.gamma_multiply(0.18);
    let del_gutter = theme.error.0.gamma_multiply(0.20);
    let mut clicked = None;

    let area = egui::ScrollArea::both().id_salt(("git-diff", salt)).auto_shrink([false, false]);
    crate::theme::scroll_viewport(ui, area, |ui, vp| {
            let total_h = layout.rows.len() as f32 * row_h;
            ui.set_min_size(Vec2::new(content_w, total_h));
            let origin = ui.max_rect().min;
            let vis_left = origin.x + vp.min.x;
            let vis_right = origin.x + vp.max.x;
            let first = (vp.min.y / row_h).floor().max(0.0) as usize;
            let last = ((vp.max.y / row_h).ceil() as usize + 1).min(layout.rows.len());
            let clip = ui.clip_rect();
            for (i, row) in layout.rows.iter().enumerate().take(last).skip(first) {
                let y = origin.y + i as f32 * row_h;
                let full = Rect::from_min_max(Pos2::new(vis_left, y), Pos2::new(vis_right, y + row_h));
                match *row {
                    Row::Gap => {
                        let mid = full.center().y;
                        ui.painter().hline(full.x_range(), mid, Stroke::new(1.0, theme.border.0));
                    }
                    Row::Hunk(hi) => {
                        let Some(h) = diff.hunks.get(hi) else { continue };
                        ui.painter().rect_filled(full, 0.0, theme.surface.0);
                        let (add, del) = h.stats();
                        let mut btn_w = 0.0;
                        if !actions.is_empty() {
                            btn_w = actions.len() as f32 * 96.0;
                            let br = Rect::from_min_max(
                                Pos2::new((vis_right - btn_w - 6.0).max(vis_left), y),
                                Pos2::new(vis_right - 6.0, y + row_h),
                            );
                            let mut child = ui.new_child(
                                UiBuilder::new()
                                    .max_rect(br)
                                    .id_salt(("hunk-actions", hi))
                                    .layout(Layout::right_to_left(Align::Center)),
                            );
                            child.set_clip_rect(br.intersect(clip));
                            child.spacing_mut().item_spacing.x = 4.0;
                            for a in actions.iter().rev() {
                                if small_button(&mut child, theme, a.label(), enabled).clicked() {
                                    clicked = Some((hi, *a));
                                }
                            }
                        }
                        let header = format!("{}   +{add} −{del}", h.header());
                        let tw = (vis_right - vis_left - btn_w - 16.0).max(0.0);
                        widgets::paint_text_clipped(
                            ui,
                            Pos2::new(vis_left + 8.0, full.center().y),
                            &header,
                            small.clone(),
                            theme.text_dim.0,
                            tw,
                        );
                    }
                    Row::Line(hi, li) => {
                        let Some(h) = diff.hunks.get(hi) else { continue };
                        let Some(l) = h.lines.get(li) else { continue };
                        let resp = ui.interact(full, ui.scope_id().with(("diff-line", i)), Sense::click());
                        resp.context_menu(|ui| {
                            if ui.button("Copy Line").clicked() {
                                ui.ctx().copy_text(l.text());
                                ui.close();
                            }
                            if ui.button("Copy Hunk").clicked() {
                                ui.ctx().copy_text(h.to_text());
                                ui.close();
                            }
                        });
                        let (bg, gbg, marker, mcolor) = match l.kind {
                            LineKind::Add => (Some(add_bg), Some(add_gutter), "+", theme.success.0),
                            LineKind::Del => (Some(del_bg), Some(del_gutter), "-", theme.error.0),
                            LineKind::Context => (None, None, " ", theme.text_faint.0),
                        };
                        if let Some(bg) = bg {
                            ui.painter().rect_filled(full, 0.0, bg);
                        }
                        // Text scrolls horizontally; the gutter stays put.
                        let text_clip = Rect::from_min_max(Pos2::new(vis_left + gutter, y), full.max).intersect(clip);
                        let color = if l.kind == LineKind::Context { theme.text_dim.0 } else { theme.text.0 };
                        let galley = ui.painter().layout_no_wrap(l.display(), font.clone(), color);
                        let gy = full.center().y - galley.size().y / 2.0;
                        let tx = origin.x + text_x;
                        let tw = galley.size().x;
                        ui.painter().with_clip_rect(text_clip).galley(Pos2::new(tx, gy), galley, color);
                        if l.no_newline {
                            ui.painter().with_clip_rect(text_clip).text(
                                Pos2::new(tx + tw + char_w, full.center().y),
                                egui::Align2::LEFT_CENTER,
                                "⊘ no newline",
                                small.clone(),
                                theme.text_faint.0,
                            );
                        }
                        // Gutter.
                        let g = Rect::from_min_size(Pos2::new(vis_left, y), Vec2::new(gutter, row_h));
                        ui.painter().rect_filled(g, 0.0, theme.bg.0);
                        if let Some(gbg) = gbg {
                            ui.painter().rect_filled(g, 0.0, gbg);
                        }
                        let num = |n: Option<u32>, right: f32| {
                            if let Some(n) = n {
                                ui.painter().text(
                                    Pos2::new(right, full.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    n.to_string(),
                                    small.clone(),
                                    theme.text_faint.0,
                                );
                            }
                        };
                        num(l.old_no, vis_left + num_w - 4.0);
                        num(l.new_no, vis_left + num_w * 2.0 - 4.0);
                        ui.painter().text(
                            Pos2::new(vis_left + num_w * 2.0 + marker_w / 2.0, full.center().y),
                            egui::Align2::CENTER_CENTER,
                            marker,
                            font.clone(),
                            mcolor,
                        );
                    }
                }
            }
            // Gutter separator.
            let top = origin.y + vp.min.y;
            ui.painter().vline(
                vis_left + gutter - 0.5,
                top..=top + vp.height(),
                Stroke::new(1.0, theme.border.0),
            );
        });
    clicked
}

// ------------------------------------------------------------------ pane

/// What the background loader found.
#[derive(Debug)]
enum Loaded {
    Diff { diff: FileDiff, layout: DiffLayout, untracked: bool },
    Empty,
}

#[derive(Debug)]
enum LoadError {
    NotRepo,
    Outside,
    Git(GitError),
}

struct LoadResult {
    repo: RepoInfo,
    rel: String,
    /// The working-tree file exists (checked off the UI thread).
    exists: bool,
    fingerprint: u64,
    loaded: Loaded,
}

enum ViewState {
    Loading,
    Error(String),
    Ready { diff: FileDiff, layout: DiffLayout, untracked: bool },
    Empty,
}

/// User-triggered operations.
#[derive(Clone, Debug)]
enum Op {
    StageFile,
    UnstageFile,
    DiscardFile { untracked: bool },
    /// Hunk index and the hunk as the user saw it, so a diff that changed
    /// meanwhile can never redirect the action to a different hunk.
    Hunk(usize, HunkAction, Box<super::diff::Hunk>),
}

/// Turn a hunk action into the operation to run, or `None` when the diff no
/// longer has the hunk the user acted on at that index.
fn resolve_hunk_op(
    diff: &FileDiff,
    untracked: bool,
    index: usize,
    action: HunkAction,
    seen: &super::diff::Hunk,
) -> Option<(Op, Option<super::diff::Hunk>)> {
    if diff.hunks.get(index) != Some(seen) {
        return None;
    }
    if diff.hunks_are_partial() {
        return Some((Op::Hunk(index, action, Box::new(seen.clone())), Some(seen.clone())));
    }
    // New/deleted/renamed files: the hunk is the whole file.
    let file_op = match action {
        HunkAction::Stage => Op::StageFile,
        HunkAction::Unstage => Op::UnstageFile,
        HunkAction::Discard => Op::DiscardFile { untracked },
    };
    Some((file_op, None))
}

/// Pane showing a file diff with per-hunk stage/unstage/discard.
pub struct GitDiffView {
    root: PathBuf,
    path: PathBuf,
    staged: bool,
    repo: Option<RepoInfo>,
    rel: Option<String>,
    file_exists: bool,
    state: ViewState,
    fingerprint: Option<u64>,
    load: Option<Task<Result<LoadResult, LoadError>>>,
    last_load: Option<Instant>,
    /// A reload was requested while one was in flight: its result is stale.
    dirty: bool,
    /// An operation changed the file and the diff hasn't been reloaded yet:
    /// hunk indices may be wrong, so actions are disabled.
    stale: bool,
    op: Option<Task<Result<(), GitError>>>,
    confirm: Option<Op>,
    egui: Option<egui::Context>,
}

impl GitDiffView {
    /// `path` is absolute or relative to `root`; `staged` = index vs HEAD,
    /// otherwise working tree vs index.
    pub fn new(root: &Path, path: &Path, staged: bool) -> Self {
        let path = if path.is_relative() { root.join(path) } else { path.to_path_buf() };
        GitDiffView {
            root: root.to_path_buf(),
            path,
            staged,
            repo: None,
            rel: None,
            file_exists: false,
            state: ViewState::Loading,
            fingerprint: None,
            load: None,
            last_load: None,
            dirty: false,
            stale: false,
            op: None,
            confirm: None,
            egui: None,
        }
    }

    fn start_load(&mut self) {
        if self.load.is_some() {
            self.dirty = true;
            return;
        }
        self.dirty = false;
        self.last_load = Some(Instant::now());
        let (root, path, staged, repo) = (self.root.clone(), self.path.clone(), self.staged, self.repo.clone());
        self.load = Some(Task::spawn("diff", self.egui.clone(), move || load(&root, &path, staged, repo)));
    }

    fn poll_load(&mut self) {
        let Some(task) = &self.load else { return };
        let result = match task.poll() {
            Poll::Pending => return,
            Poll::Ready(r) => Some(r),
            Poll::Lost => None,
        };
        self.load = None;
        if self.dirty {
            // Something changed since this load started; its result is stale.
            self.start_load();
            return;
        }
        self.stale = false;
        match result {
            None => self.state = ViewState::Error("Loading the diff failed unexpectedly".into()),
            Some(Err(LoadError::NotRepo)) => self.state = ViewState::Error("Not a git repository".into()),
            Some(Err(LoadError::Outside)) => {
                self.state = ViewState::Error(format!("{} is outside the repository", self.path.display()))
            }
            Some(Err(LoadError::Git(e))) => {
                self.fingerprint = None;
                self.state = ViewState::Error(e.to_string());
            }
            Some(Ok(r)) => {
                self.repo = Some(r.repo);
                self.rel = Some(r.rel);
                self.file_exists = r.exists;
                if self.fingerprint == Some(r.fingerprint) && !matches!(self.state, ViewState::Loading | ViewState::Error(_)) {
                    return; // unchanged: keep layout and scroll state
                }
                self.fingerprint = Some(r.fingerprint);
                self.state = match r.loaded {
                    Loaded::Empty => ViewState::Empty,
                    Loaded::Diff { diff, layout, untracked } => ViewState::Ready { diff, layout, untracked },
                };
            }
        }
    }

    fn poll_op(&mut self, ctx: &mut Ctx) {
        let Some(task) = &self.op else { return };
        let result = match task.poll() {
            Poll::Pending => return,
            Poll::Ready(r) => r,
            Poll::Lost => Err(GitError::Io("operation failed unexpectedly".into())),
        };
        self.op = None;
        if let Err(e) = result {
            ctx.send(AppCommand::error(e.to_string()));
        }
        ctx.send(AppCommand::RefreshGit);
        self.stale = true;
        self.start_load();
    }

    fn busy(&self) -> bool {
        self.op.is_some() || self.stale
    }

    fn run_op(&mut self, op: Op) {
        let (Some(repo), Some(rel)) = (self.repo.clone(), self.rel.clone()) else { return };
        let (op, hunk) = match (&self.state, op) {
            (ViewState::Ready { diff, untracked, .. }, Op::Hunk(i, action, seen)) => {
                match resolve_hunk_op(diff, *untracked, i, action, &seen) {
                    Some(resolved) => resolved,
                    None => {
                        // The diff changed under the dialog: show the new one instead.
                        self.start_load();
                        return;
                    }
                }
            }
            (_, Op::Hunk(..)) => return,
            (_, op) => (op, None),
        };
        self.spawn_op(repo, rel, op, hunk);
    }

    fn spawn_op(&mut self, repo: RepoInfo, rel: String, op: Op, hunk: Option<super::diff::Hunk>) {
        self.op = Some(Task::spawn("diff-op", self.egui.clone(), move || {
            let git = Git::new(&repo.toplevel);
            let paths = [rel.clone()];
            match op {
                Op::StageFile => ops::stage(&git, &paths),
                Op::UnstageFile => ops::unstage(&git, &paths),
                Op::DiscardFile { untracked: true } => ops::clean_untracked(&git, &paths),
                Op::DiscardFile { untracked: false } => ops::discard_tracked(&git, &paths),
                Op::Hunk(_, action, _) => match hunk {
                    Some(h) => apply_hunk(&git, &rel, &h, action),
                    None => Err(GitError::Failed("That hunk no longer exists".into())),
                },
            }
        }));
    }

    fn header(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx) {
        let t = ctx.theme;
        let rel = self.rel.clone().unwrap_or_else(|| self.path.display().to_string());
        let (name, dir) = widgets::split_path(&rel);
        let ready = matches!(self.state, ViewState::Ready { .. });
        let untracked = matches!(self.state, ViewState::Ready { untracked: true, .. });
        let stats = match &self.state {
            ViewState::Ready { diff, .. } => Some(diff.stats()),
            _ => None,
        };
        let enabled = !self.busy() && self.repo.is_some();
        let mut op = None;
        ui.horizontal(|ui| {
            ui.set_height(30.0);
            ui.add_space(8.0);
            ui.label(RichText::new(widgets::file_icon(name)).color(t.text_dim.0));
            ui.label(RichText::new(name).color(t.text.0));
            if !dir.is_empty() {
                ui.label(RichText::new(dir).size(11.5).color(t.text_faint.0));
            }
            let tag = if self.staged {
                "STAGED"
            } else if untracked {
                "UNTRACKED"
            } else {
                "WORKING TREE"
            };
            ui.label(RichText::new(tag).size(10.5).color(t.text_dim.0));
            if let Some((a, d)) = stats {
                ui.label(RichText::new(format!("+{a}")).size(11.5).color(t.success.0));
                ui.label(RichText::new(format!("-{d}")).size(11.5).color(t.error.0));
            }
            if self.op.is_some() || (self.load.is_some() && !ready) {
                ui.add(egui::Spinner::new().size(12.0).color(t.text_dim.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                if self.staged {
                    if small_button(ui, t, "Unstage File", enabled && ready).clicked() {
                        op = Some(Op::UnstageFile);
                    }
                } else {
                    if small_button(ui, t, "Discard File", enabled && ready).clicked() {
                        self.confirm = Some(Op::DiscardFile { untracked });
                    }
                    if small_button(ui, t, "Stage File", enabled && ready).clicked() {
                        op = Some(Op::StageFile);
                    }
                }
                if small_button(ui, t, "Open File", self.file_exists).clicked() {
                    ctx.send(AppCommand::OpenFile(self.path.clone()));
                }
            });
        });
        let r = ui.min_rect();
        ui.painter().hline(r.x_range(), ui.cursor().top(), Stroke::new(1.0, t.border.0));
        if let Some(op) = op {
            self.run_op(op);
        }
    }

    fn confirm_ui(&mut self, ui: &egui::Ui, theme: &Theme) {
        let Some(op) = self.confirm.clone() else { return };
        let name = self.rel.clone().unwrap_or_default();
        let (title, body) = match op {
            Op::DiscardFile { untracked: true } => (
                "Delete untracked file?".to_string(),
                format!("{name} will be permanently deleted. This can't be undone."),
            ),
            Op::DiscardFile { .. } => (
                "Discard changes?".to_string(),
                format!("All unstaged changes to {name} will be lost. This can't be undone."),
            ),
            _ => (
                "Discard hunk?".to_string(),
                "The changes in this hunk will be lost. This can't be undone.".to_string(),
            ),
        };
        let id = ui.scope_id().with("git-diff-confirm");
        match confirm_modal(ui.ctx(), theme, id, &title, &body, "Discard") {
            Some(ConfirmResult::Confirm) => {
                self.confirm = None;
                self.run_op(op);
            }
            Some(ConfirmResult::Cancel) => self.confirm = None,
            None => {}
        }
    }
}

fn fingerprint(data: &[u8], untracked: bool) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    untracked.hash(&mut h);
    data.hash(&mut h);
    h.finish()
}

/// Background: find the repo, run the diff, fall back to untracked content.
fn load(root: &Path, path: &Path, staged: bool, repo: Option<RepoInfo>) -> Result<LoadResult, LoadError> {
    let repo = match repo {
        Some(r) => r,
        None => match discover(root).map_err(LoadError::Git)? {
            Discovery::Repo(r) => r,
            Discovery::NotRepo => return Err(LoadError::NotRepo),
        },
    };
    let rel = repo_relative(&repo.toplevel, path).ok_or(LoadError::Outside)?;
    let abs = join_repo_path(&repo.toplevel, &rel);
    let exists = abs.is_file();
    let git = Git::new(&repo.toplevel);
    let mut args: Vec<&str> = vec!["diff"];
    if staged {
        args.push("--cached");
    }
    args.extend(DIFF_OPTS);
    args.extend(["--", rel.as_str()]);
    let out = git.run(&args).map_err(LoadError::Git)?;
    if out.len() > MAX_DIFF_BYTES {
        return Err(LoadError::Git(GitError::Failed("This diff is too large to display".into())));
    }
    if out.is_empty() && !staged && exists {
        let others = git
            .run(["ls-files", "--others", "--exclude-standard", "-z", "--", rel.as_str()])
            .map_err(LoadError::Git)?;
        if !others.is_empty() {
            let (data, truncated) = read_capped(&abs).map_err(|e| LoadError::Git(GitError::Io(e.to_string())))?;
            let diff = untracked_diff(&rel, &data, truncated);
            let layout = DiffLayout::new(&diff);
            return Ok(LoadResult {
                fingerprint: fingerprint(&data, true),
                repo,
                rel,
                exists,
                loaded: Loaded::Diff { diff, layout, untracked: true },
            });
        }
    }
    let fp = fingerprint(&out, false);
    let loaded = match parse_diff(&out).into_iter().next() {
        Some(diff) => {
            let layout = DiffLayout::new(&diff);
            Loaded::Diff { diff, layout, untracked: false }
        }
        None => Loaded::Empty,
    };
    Ok(LoadResult { repo, rel, exists, fingerprint: fp, loaded })
}

impl PaneView for GitDiffView {
    fn title(&self) -> String {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if self.staged {
            format!("{name} (staged)")
        } else {
            format!("{name} (diff)")
        }
    }

    fn icon(&self) -> &'static str {
        icon::GIT_DIFF
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, _active: bool) -> bool {
        if self.egui.is_none() {
            self.egui = Some(ui.ctx().clone());
        }
        self.poll_load();
        self.poll_op(ctx);
        let due = self.last_load.is_none_or(|t| t.elapsed() >= AUTO_REFRESH);
        if due && self.load.is_none() && self.op.is_none() {
            self.start_load();
        }
        ui.ctx().request_repaint_after(AUTO_REFRESH);

        let theme = ctx.theme;
        self.header(ui, ctx);
        let font_size = ctx.settings.editor.font_size.clamp(8.0, 32.0);
        let mut action = None;
        match &self.state {
            ViewState::Loading => widgets::empty_state(ui, theme, "", "Loading diff…"),
            ViewState::Error(e) => widgets::empty_state(ui, theme, icon::WARNING, e),
            ViewState::Empty => widgets::empty_state(ui, theme, icon::CHECK, "No changes"),
            ViewState::Ready { diff, layout, untracked } => {
                if diff.combined {
                    widgets::empty_state(ui, theme, icon::GIT_MERGE, "This file has merge conflicts. Resolve them in the editor, then stage the file.");
                } else if diff.binary {
                    widgets::empty_state(ui, theme, icon::FILE, "Binary file: no text diff to show");
                } else if layout.is_empty() {
                    let msg = match diff.mode_change() {
                        Some((a, b)) => format!("File mode changed {a} {ARROW} {b}"),
                        None if *untracked || diff.new_file => "Empty file".to_string(),
                        None if diff.deleted_file => "Empty file deleted".to_string(),
                        None if diff.renamed => "Renamed without changes".to_string(),
                        None => "No textual changes".to_string(),
                    };
                    widgets::empty_state(ui, theme, icon::FILE, &msg);
                } else {
                    if diff.truncated {
                        ui.label(RichText::new("  Large file: showing the first 2 MB").size(11.5).color(theme.warning.0));
                    }
                    if let Some((a, b)) = diff.mode_change() {
                        ui.label(RichText::new(format!("  File mode changed {a} {ARROW} {b}")).size(11.5).color(theme.text_dim.0));
                    }
                    let actions: &[HunkAction] = if self.staged {
                        &[HunkAction::Unstage]
                    } else {
                        &[HunkAction::Stage, HunkAction::Discard]
                    };
                    let opts = DiffOptions { font_size, actions, enabled: !self.busy() };
                    action = show_diff(ui, theme, &opts, diff, layout, (&self.path, self.staged));
                }
            }
        }
        let interacted = action.is_some();
        let seen = action.and_then(|(hi, _)| match &self.state {
            ViewState::Ready { diff, .. } => diff.hunks.get(hi).cloned(),
            _ => None,
        });
        if let (Some((hi, a)), Some(seen)) = (action, seen) {
            let op = Op::Hunk(hi, a, Box::new(seen));
            if a == HunkAction::Discard {
                self.confirm = Some(op);
            } else {
                self.run_op(op);
            }
        }
        self.confirm_ui(ui, theme);
        interacted
    }

    fn on_path_renamed(&mut self, from: &Path, to: &Path) {
        if let Ok(rest) = self.path.strip_prefix(from) {
            self.path = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
            self.rel = None;
            self.fingerprint = None;
            self.state = ViewState::Loading;
            self.last_load = None;
        }
    }

    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Diff { path: self.path.clone(), staged: self.staged })
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::*;

    #[test]
    fn layout_rows() {
        let out = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n a\n-b\n+c\n@@ -100,1 +100,1 @@\n-x\n\\ No newline at end of file\n+y\n";
        let d = &parse_diff(out)[0];
        let l = DiffLayout::new(d);
        assert_eq!(
            l.rows,
            vec![Row::Hunk(0), Row::Line(0, 0), Row::Line(0, 1), Row::Line(0, 2), Row::Gap, Row::Hunk(1), Row::Line(1, 0), Row::Line(1, 1)]
        );
        assert_eq!(l.digits, 3);
        assert!(DiffLayout::new(&FileDiff::default()).is_empty());
    }

    #[test]
    fn hunk_action_is_bound_to_the_hunk_the_user_saw() {
        let old = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\n-a\n+b\n@@ -10,1 +10,1 @@\n-x\n+y\n";
        let new = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\n-a\n+b\n@@ -10,1 +10,1 @@\n-p\n+q\n";
        let (old, new) = (&parse_diff(old)[0], &parse_diff(new)[0]);
        let seen = old.hunks[1].clone();
        let ok = resolve_hunk_op(old, false, 1, HunkAction::Discard, &seen);
        assert!(matches!(ok, Some((Op::Hunk(1, HunkAction::Discard, _), Some(h))) if h == seen));
        // The diff was replaced: hunk 1 is now a different hunk, so refuse.
        assert!(resolve_hunk_op(new, false, 1, HunkAction::Discard, &seen).is_none());
        // Hunk vanished entirely.
        assert!(resolve_hunk_op(&FileDiff::default(), false, 1, HunkAction::Discard, &seen).is_none());
    }

    #[test]
    fn loader_states() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "a.txt", "1\n2\n");
        commit_all(&g, "init");

        let r = load(root, &root.join("a.txt"), false, None).unwrap();
        assert!(matches!(r.loaded, Loaded::Empty));
        assert_eq!(r.rel, "a.txt");

        write(root, "a.txt", "1\nchanged\n");
        let r1 = load(root, &root.join("a.txt"), false, Some(r.repo.clone())).unwrap();
        match &r1.loaded {
            Loaded::Diff { diff, untracked, .. } => {
                assert!(!untracked);
                assert_eq!(diff.stats(), (1, 1));
            }
            other => panic!("{other:?}"),
        }
        assert_ne!(r1.fingerprint, r.fingerprint);
        let view = GitDiffView::new(root, Path::new("a.txt"), false);
        assert_eq!(view.path, root.join("a.txt"));

        assert!(matches!(load(root, &root.join("a.txt"), true, None).unwrap().loaded, Loaded::Empty));

        write(root, "sub/new file.txt", "x\ny");
        let r = load(&root.join("sub"), &root.join("sub/new file.txt"), false, None).unwrap();
        match &r.loaded {
            Loaded::Diff { diff, untracked, .. } => {
                assert!(untracked);
                assert_eq!(diff.stats(), (2, 0));
                assert_eq!(r.rel, "sub/new file.txt");
            }
            other => panic!("{other:?}"),
        }

        let outside = tempfile::tempdir().unwrap();
        assert!(matches!(load(root, &outside.path().join("x"), false, None), Err(LoadError::Outside)));
        assert!(matches!(load(outside.path(), &outside.path().join("x"), false, None), Err(LoadError::NotRepo)));
    }
}
