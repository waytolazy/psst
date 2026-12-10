//! The source-control sidebar: branch line with fetch/pull/push, commit box,
//! and collapsible change sections with stage/unstage/discard.

use super::cli::{discover, join_repo_path, Discovery, Git, GitError, RepoInfo};
use super::ops::{self, CommitMode};
use super::status::{detect_state, read_status, BranchInfo, FileChange, RepoState, Section, Status};
use super::task::{Poll, Task};
use super::widgets::{self, confirm_modal, icon_button, paint_text_clipped, status_color, ConfirmResult, ARROW};
use crate::bus::{AppCommand, Ctx, NotifyKind};
use crate::theme::Theme;
use egui::{Align, FontId, Id, Key, Layout, Modifiers, Pos2, Rect, RichText, Sense, Stroke, UiBuilder, Vec2};
use egui_phosphor::regular as icon;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What the panel knows about the workspace root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoView {
    /// Nothing requested yet.
    Idle,
    Loading,
    /// The `git` executable is missing.
    NoGit,
    NotRepo,
    Error(String),
    Repo(Box<Snapshot>),
}

/// A status snapshot of a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub info: RepoInfo,
    pub status: Status,
    pub state: RepoState,
    /// Distinct changed paths (badge count).
    pub changed: usize,
    /// Entries per section, indexed like [`Section::ALL`].
    counts: [usize; 4],
    /// Prepared message of an in-progress merge/cherry-pick/revert.
    pub merge_msg: Option<String>,
}

impl Snapshot {
    fn new(info: RepoInfo, status: Status, state: RepoState) -> Self {
        let changed = status.changed_paths();
        let counts = Section::ALL.map(|s| status.count(s));
        let merge_msg = match state {
            RepoState::Merging | RepoState::CherryPicking | RepoState::Reverting => read_merge_msg(&info.git_dir),
            _ => None,
        };
        Snapshot { info, status, state, changed, counts, merge_msg }
    }

    /// Number of entries in a section.
    pub fn count(&self, s: Section) -> usize {
        Section::ALL.iter().position(|x| *x == s).map_or(0, |i| self.counts[i])
    }
}

/// State shared with the refresh worker.
struct Shared {
    root: Option<PathBuf>,
    /// Another refresh was requested while one was running.
    requested: bool,
    running: bool,
    view: Arc<RepoView>,
    generation: u64,
    repaint: Option<egui::Context>,
}

/// Clears `running` if the worker panics, so refreshes never stall. (On a
/// normal exit the worker clears it itself, under the same lock where it
/// sees there's nothing left to do, so no request can slip in between.)
struct PanicGuard(Arc<Mutex<Shared>>);

impl Drop for PanicGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.lock().running = false;
        }
    }
}

/// `.git/MERGE_MSG` without git's `#` comment lines (bounded read).
fn read_merge_msg(git_dir: &Path) -> Option<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(git_dir.join("MERGE_MSG")).ok()?.take(64 * 1024).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let msg = strip_comments(&text);
    (!msg.is_empty()).then_some(msg)
}

/// Drop `#` comment lines and surrounding blank space, normalize CRLF.
pub fn strip_comments(text: &str) -> String {
    text.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Compute the view for `root` (blocking).
fn compute_view(root: &Path) -> RepoView {
    match discover(root) {
        Err(GitError::NotInstalled) => RepoView::NoGit,
        Err(e) => RepoView::Error(e.to_string()),
        Ok(Discovery::NotRepo) => RepoView::NotRepo,
        Ok(Discovery::Repo(info)) => match read_status(&info) {
            Err(GitError::NotInstalled) => RepoView::NoGit,
            Err(e) => RepoView::Error(e.to_string()),
            Ok((_, status)) => {
                let state = detect_state(&info.git_dir);
                RepoView::Repo(Box::new(Snapshot::new(info, status, state)))
            }
        },
    }
}

fn refresh_worker(shared: Arc<Mutex<Shared>>) {
    let _guard = PanicGuard(shared.clone());
    loop {
        let root = {
            let mut s = shared.lock();
            let root = s.root.clone().filter(|_| s.requested);
            s.requested = false;
            match root {
                Some(r) => r,
                None => {
                    s.running = false;
                    return;
                }
            }
        };
        let view = compute_view(&root);
        let mut s = shared.lock();
        // Drop results for a root that's no longer current.
        if s.root.as_deref() == Some(root.as_path()) && *s.view != view {
            s.view = Arc::new(view);
            s.generation += 1;
            if let Some(ctx) = &s.repaint {
                ctx.request_repaint();
            }
        }
    }
}

/// Whether and how a commit can be made right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitPlan {
    Ready(CommitMode),
    Blocked(&'static str),
}

/// Decide the commit mode from the panel state (pure; see tests).
pub fn commit_plan(message: &str, staged: usize, changes: usize, untracked: usize, conflicts: usize, amend: bool) -> CommitPlan {
    if conflicts > 0 {
        return CommitPlan::Blocked("Resolve merge conflicts first");
    }
    if message.trim().is_empty() {
        return CommitPlan::Blocked("Enter a commit message");
    }
    if staged > 0 || amend {
        CommitPlan::Ready(CommitMode { all: false, amend })
    } else if changes > 0 {
        CommitPlan::Ready(CommitMode { all: true, amend: false })
    } else if untracked > 0 {
        CommitPlan::Blocked("Stage untracked files to commit them")
    } else {
        CommitPlan::Blocked("No changes to commit")
    }
}

/// Label of the commit button.
pub fn commit_label(plan: CommitPlan, staged: usize, changes: usize) -> &'static str {
    match plan {
        CommitPlan::Ready(CommitMode { amend: true, .. }) => "Amend Commit",
        CommitPlan::Ready(CommitMode { all: true, .. }) => "Commit All",
        CommitPlan::Ready(_) => "Commit",
        CommitPlan::Blocked(_) if staged == 0 && changes > 0 => "Commit All",
        CommitPlan::Blocked(_) => "Commit",
    }
}

/// `↑2 ↓1` (only the non-zero parts).
pub fn ahead_behind_label(ab: Option<(u32, u32)>) -> String {
    match ab {
        Some((a, b)) => {
            let mut parts = Vec::new();
            if a > 0 {
                parts.push(format!("{}{a}", icon::ARROW_UP));
            }
            if b > 0 {
                parts.push(format!("{}{b}", icon::ARROW_DOWN));
            }
            parts.join(" ")
        }
        None => String::new(),
    }
}

/// Text shown for a row: `name`, or `old → new` for renames.
pub fn row_label(f: &FileChange) -> String {
    let (name, dir) = widgets::split_path(&f.path);
    match &f.orig_path {
        Some(orig) => {
            let (oname, odir) = widgets::split_path(orig);
            if odir == dir {
                format!("{oname} {ARROW} {name}")
            } else {
                format!("{orig} {ARROW} {name}")
            }
        }
        None => name.to_string(),
    }
}

/// A row in the virtualized list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelRow {
    Header(Section, usize),
    File(usize),
}

fn build_rows(status: &Status, collapsed: &HashSet<Section>) -> Vec<PanelRow> {
    let mut rows = Vec::new();
    for s in Section::ALL {
        let idx: Vec<usize> = status.files.iter().enumerate().filter(|(_, f)| f.section == s).map(|(i, _)| i).collect();
        if idx.is_empty() {
            continue;
        }
        rows.push(PanelRow::Header(s, idx.len()));
        if !collapsed.contains(&s) {
            rows.extend(idx.into_iter().map(PanelRow::File));
        }
    }
    rows
}

/// Operations started from the panel.
#[derive(Clone, Debug)]
enum PanelOp {
    Stage(Vec<std::ffi::OsString>),
    Unstage(Vec<std::ffi::OsString>),
    Discard(Vec<FileChange>),
    Commit { message: String, mode: CommitMode },
    Fetch,
    Pull(BranchInfo),
    Push(BranchInfo),
    Init(PathBuf),
}

impl PanelOp {
    fn busy_label(&self) -> &'static str {
        match self {
            PanelOp::Stage(_) => "Staging…",
            PanelOp::Unstage(_) => "Unstaging…",
            PanelOp::Discard(_) => "Discarding…",
            PanelOp::Commit { .. } => "Committing…",
            PanelOp::Fetch => "Fetching…",
            PanelOp::Pull(_) => "Pulling…",
            PanelOp::Push(_) => "Pushing…",
            PanelOp::Init(_) => "Initializing…",
        }
    }
}

struct OpOutcome {
    result: Result<Option<String>, GitError>,
    committed: bool,
}

fn run_panel_op(toplevel: Option<PathBuf>, op: PanelOp) -> OpOutcome {
    let git = toplevel.map(Git::new);
    let need = || git.clone().ok_or_else(|| GitError::Failed("Not a git repository".into()));
    let mut committed = false;
    let result = (|| -> Result<Option<String>, GitError> {
        match op {
            PanelOp::Stage(p) => ops::stage(&need()?, &p).map(|_| None),
            PanelOp::Unstage(p) => ops::unstage(&need()?, &p).map(|_| None),
            PanelOp::Discard(f) => ops::discard(&need()?, &f).map(|_| None),
            PanelOp::Commit { message, mode } => {
                ops::commit(&need()?, &message, mode)?;
                committed = true;
                Ok(None)
            }
            PanelOp::Fetch => ops::fetch(&need()?).map(|_| Some("Fetched".into())),
            PanelOp::Pull(b) => {
                if b.head.is_some() && b.upstream.is_none() {
                    return Err(GitError::Failed("This branch has no upstream yet. Push it first to publish it.".into()));
                }
                ops::pull(&need()?).map(|_| Some("Pulled".into()))
            }
            PanelOp::Push(b) => ops::push(&need()?, &b).map(|to| Some(format!("Pushed to {to}"))),
            PanelOp::Init(dir) => ops::init(&dir).map(|_| Some("Initialized empty repository".into())),
        }
    })();
    OpOutcome { result, committed }
}

/// Pending destructive action awaiting confirmation.
struct Confirm {
    title: String,
    body: String,
    op: PanelOp,
}

/// Actions collected while drawing (applied after, to keep borrows simple).
enum UiAction {
    Op(PanelOp),
    Confirm(Confirm),
    Toggle(Section),
    Cmd(AppCommand),
    Refresh,
    Commit,
    LoadAmendMessage,
}

/// Sidebar source-control panel.
pub struct GitPanel {
    shared: Arc<Mutex<Shared>>,
    view: Arc<RepoView>,
    seen_generation: u64,
    rows: Vec<PanelRow>,
    collapsed: HashSet<Section>,
    message: String,
    amend: bool,
    op: Option<(PanelOp, Task<OpOutcome>)>,
    amend_message: Option<Task<String>>,
    confirm: Option<Confirm>,
    /// Notifications from finished operations, sent on the next `ui`.
    notices: Vec<AppCommand>,
    /// The merge message we last pre-filled (so clearing it sticks).
    prefilled: Option<String>,
    egui: Option<egui::Context>,
}

impl Default for GitPanel {
    fn default() -> Self {
        GitPanel {
            shared: Arc::new(Mutex::new(Shared {
                root: None,
                requested: false,
                running: false,
                view: Arc::new(RepoView::Idle),
                generation: 0,
                repaint: None,
            })),
            view: Arc::new(RepoView::Idle),
            seen_generation: 0,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            message: String::new(),
            amend: false,
            op: None,
            amend_message: None,
            confirm: None,
            notices: Vec::new(),
            prefilled: None,
            egui: None,
        }
    }
}

impl GitPanel {
    /// An idle panel; call [`GitPanel::refresh`] to load a repository.
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-read status (non-blocking: work happens on a background thread).
    /// Coalesced: at most one refresh runs; requests during a run cause
    /// exactly one more run afterwards.
    pub fn refresh(&mut self, root: &Path) {
        // Operations finish even while the panel is hidden.
        self.poll_tasks(root);
        self.request_status(root);
    }

    fn request_status(&mut self, root: &Path) {
        let mut s = self.shared.lock();
        if s.root.as_deref() != Some(root) {
            s.root = Some(root.to_path_buf());
            s.view = Arc::new(RepoView::Loading);
            s.generation += 1;
        }
        if s.repaint.is_none() {
            s.repaint = self.egui.clone();
        }
        s.requested = true;
        if !s.running {
            s.running = true;
            let shared = self.shared.clone();
            let spawned = std::thread::Builder::new().name("git-status".into()).spawn(move || refresh_worker(shared));
            if let Err(e) = spawned {
                s.running = false;
                log::error!("cannot spawn git status thread: {e}");
            }
        }
    }

    /// Branch label for the status bar, e.g. "main" or "HEAD@1a2b3c4".
    pub fn branch_label(&self) -> Option<String> {
        match &*self.shared.lock().view {
            RepoView::Repo(s) => Some(s.status.branch.label()),
            _ => None,
        }
    }

    /// Count of changed files for the sidebar badge.
    pub fn change_count(&self) -> usize {
        match &*self.shared.lock().view {
            RepoView::Repo(s) => s.changed,
            _ => 0,
        }
    }

    fn sync(&mut self) {
        let s = self.shared.lock();
        if s.generation != self.seen_generation {
            self.seen_generation = s.generation;
            self.view = s.view.clone();
            drop(s);
            self.rebuild_rows();
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows = match &*self.view {
            RepoView::Repo(snap) => build_rows(&snap.status, &self.collapsed),
            _ => Vec::new(),
        };
    }

    fn toplevel(&self) -> Option<PathBuf> {
        match &*self.view {
            RepoView::Repo(s) => Some(s.info.toplevel.clone()),
            _ => None,
        }
    }

    fn start_op(&mut self, op: PanelOp) {
        if self.op.is_some() {
            return;
        }
        let top = self.toplevel();
        let job = op.clone();
        let task = Task::spawn("panel-op", self.egui.clone(), move || run_panel_op(top, job));
        self.op = Some((op, task));
    }

    fn poll_tasks(&mut self, root: &Path) {
        if let Some((_, task)) = &self.op {
            let outcome = match task.poll() {
                Poll::Pending => None,
                Poll::Ready(o) => Some(o),
                Poll::Lost => Some(OpOutcome { result: Err(GitError::Io("operation failed unexpectedly".into())), committed: false }),
            };
            if let Some(o) = outcome {
                self.op = None;
                match o.result {
                    Ok(Some(msg)) => self.notices.push(AppCommand::Notify { text: msg, kind: NotifyKind::Success }),
                    Ok(None) => {}
                    Err(e) => self.notices.push(AppCommand::error(e.to_string())),
                }
                if o.committed {
                    self.message.clear();
                    self.amend = false;
                }
                // Diff panes watch on their own; this refreshes us right away.
                self.request_status(root);
            }
        }
        if let Some(task) = &self.amend_message {
            match task.poll() {
                Poll::Pending => {}
                Poll::Ready(m) => {
                    self.amend_message = None;
                    if self.amend && self.message.trim().is_empty() {
                        self.message = m;
                    }
                }
                Poll::Lost => self.amend_message = None,
            }
        }
    }

    /// Draw the panel inside the sidebar `ui`.
    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx) {
        if self.egui.is_none() {
            self.egui = Some(ui.ctx().clone());
            self.shared.lock().repaint = self.egui.clone();
        }
        let root_changed = self.shared.lock().root.as_deref() != Some(ctx.root);
        if root_changed {
            self.refresh(ctx.root);
        }
        self.sync();
        self.poll_tasks(ctx.root);
        for n in self.notices.drain(..) {
            ctx.send(n);
        }

        let theme = ctx.theme;
        let mut actions: Vec<UiAction> = Vec::new();
        self.title_bar(ui, theme, &mut actions);
        let view = self.view.clone();
        match &*view {
            RepoView::Idle | RepoView::Loading => {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    ui.add(egui::Spinner::new().size(14.0).color(theme.text_dim.0));
                });
            }
            RepoView::NoGit => {
                widgets::empty_state(ui, theme, icon::WARNING, "Git is not installed or not on your PATH. Install Git, then reopen this panel.");
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    if ui.button("Download Git").clicked() {
                        actions.push(UiAction::Cmd(AppCommand::OpenExternal("https://git-scm.com/downloads".into())));
                    }
                });
            }
            RepoView::NotRepo => {
                widgets::empty_state(ui, theme, icon::GIT_BRANCH, "Not a git repository");
                ui.vertical_centered(|ui| {
                    ui.add_space(10.0);
                    let busy = self.op.is_some();
                    if ui.add_enabled(!busy, egui::Button::new("Initialize Repository")).clicked() {
                        actions.push(UiAction::Op(PanelOp::Init(ctx.root.to_path_buf())));
                    }
                });
            }
            RepoView::Error(e) => {
                widgets::empty_state(ui, theme, icon::WARNING, e);
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    if ui.button("Retry").clicked() {
                        actions.push(UiAction::Refresh);
                    }
                });
            }
            RepoView::Repo(snap) => {
                if let Some(m) = &snap.merge_msg {
                    if self.message.is_empty() && self.prefilled.as_ref() != Some(m) {
                        self.message = m.clone();
                        self.prefilled = Some(m.clone());
                    }
                }
                self.branch_line(ui, theme, snap, &mut actions);
                ui.add_space(6.0);
                self.commit_box(ui, theme, snap, &mut actions);
                ui.add_space(6.0);
                if snap.status.files.is_empty() {
                    widgets::empty_state(ui, theme, "", "No changes");
                } else {
                    self.file_list(ui, theme, snap, &mut actions);
                }
            }
        }

        self.confirm_ui(ui, theme);
        for a in actions {
            match a {
                UiAction::Op(op) => self.start_op(op),
                UiAction::Confirm(c) => self.confirm = Some(c),
                UiAction::Toggle(s) => {
                    if !self.collapsed.remove(&s) {
                        self.collapsed.insert(s);
                    }
                    self.rebuild_rows();
                }
                UiAction::Cmd(c) => ctx.send(c),
                UiAction::Refresh => self.refresh(ctx.root),
                UiAction::Commit => self.commit(),
                UiAction::LoadAmendMessage => {
                    if let Some(top) = self.toplevel() {
                        self.amend_message = Some(Task::spawn("amend-msg", self.egui.clone(), move || {
                            ops::head_message(&Git::new(top))
                        }));
                    }
                }
            }
        }
    }

    fn title_bar(&self, ui: &mut egui::Ui, theme: &Theme, actions: &mut Vec<UiAction>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("SOURCE CONTROL").size(11.0).color(theme.text_dim.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if icon_button(ui, theme, icon::ARROW_CLOCKWISE, "Refresh", true).clicked() {
                    actions.push(UiAction::Refresh);
                }
                if icon_button(ui, theme, icon::TREE_STRUCTURE, "Show history", true).clicked() {
                    actions.push(UiAction::Cmd(AppCommand::OpenGitHistory));
                }
                if let Some((op, _)) = &self.op {
                    ui.add(egui::Spinner::new().size(12.0).color(theme.text_dim.0)).on_hover_text(op.busy_label());
                }
            });
        });
        ui.add_space(2.0);
    }

    fn branch_line(&self, ui: &mut egui::Ui, theme: &Theme, snap: &Snapshot, actions: &mut Vec<UiAction>) {
        let b = &snap.status.branch;
        let busy = self.op.is_some();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // Right-side buttons first so the branch text gets the rest.
            let right_w = 3.0 * 22.0;
            let left_w = (ui.available_width() - right_w).max(40.0);
            ui.allocate_ui_with_layout(Vec2::new(left_w, 22.0), Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(icon::GIT_BRANCH).color(theme.text_dim.0));
                let label = crate::util::ellipsize_middle(&b.label(), 28);
                let tip = match (&b.head, &b.oid) {
                    (Some(h), _) => format!("Branch {h}"),
                    (None, Some(oid)) => format!("Detached HEAD at {oid}"),
                    _ => String::new(),
                };
                let ab = ahead_behind_label(b.ahead_behind);
                let gone = b.upstream.is_some() && b.ahead_behind.is_none();
                let extra = if !ab.is_empty() {
                    ui.painter().layout_no_wrap(ab.clone(), FontId::proportional(11.5), theme.text_dim.0).size().x + 6.0
                } else if gone {
                    36.0
                } else {
                    0.0
                };
                let label_w = (ui.available_width() - extra).max(24.0);
                ui.allocate_ui_with_layout(Vec2::new(label_w, 20.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(label).color(theme.text.0)).truncate()).on_hover_text(tip);
                });
                if !ab.is_empty() {
                    let tip = format!("Ahead/behind {}", b.upstream.as_deref().unwrap_or("upstream"));
                    ui.label(RichText::new(ab).size(11.5).color(theme.text_dim.0)).on_hover_text(tip);
                } else if gone {
                    ui.label(RichText::new("gone").size(11.0).color(theme.warning.0))
                        .on_hover_text("The upstream branch no longer exists");
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let push_tip = match (&b.head, &b.upstream) {
                    (None, _) => "Push (needs a branch)".to_string(),
                    (Some(_), Some(u)) => format!("Push to {u}"),
                    (Some(_), None) => "Publish branch (push and set upstream)".to_string(),
                };
                if icon_button(ui, theme, icon::ARROW_UP, &push_tip, !busy && b.head.is_some()).clicked() {
                    actions.push(UiAction::Op(PanelOp::Push(b.clone())));
                }
                let pull_tip = match &b.upstream {
                    Some(u) => format!("Pull from {u} (fast-forward only)"),
                    None => "Pull (fast-forward only)".to_string(),
                };
                if icon_button(ui, theme, icon::ARROW_DOWN, &pull_tip, !busy).clicked() {
                    actions.push(UiAction::Op(PanelOp::Pull(b.clone())));
                }
                if icon_button(ui, theme, icon::ARROWS_DOWN_UP, "Fetch from all remotes", !busy).clicked() {
                    actions.push(UiAction::Op(PanelOp::Fetch));
                }
            });
        });
        if let Some(state) = snap.state.label() {
            ui.horizontal(|ui| {
                ui.add_space(2.0);
                pill(ui, theme, &state);
            });
        }
    }

    fn commit_box(&mut self, ui: &mut egui::Ui, theme: &Theme, snap: &Snapshot, actions: &mut Vec<UiAction>) {
        let (staged, changes, untracked, conflicts) = (
            snap.count(Section::Staged),
            snap.count(Section::Changes),
            snap.count(Section::Untracked),
            snap.count(Section::Conflicts),
        );
        let busy = self.op.is_some();
        let id = Id::unique("psst-git-commit-message");
        let focused = ui.memory(|m| m.has_focus(id));
        if focused {
            // Cmd+Enter (macOS) / Ctrl+Enter. Ctrl+Enter is also accepted on
            // macOS because the app reserves Cmd+Enter for pane zoom there.
            let hit = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter) || i.consume_key(Modifiers::CTRL, Key::Enter));
            if hit {
                actions.push(UiAction::Commit);
            }
        }
        let hint = if cfg!(target_os = "macos") { "Message (Cmd+Enter to commit)" } else { "Message (Ctrl+Enter to commit)" };
        egui::TextEdit::multiline(&mut self.message)
            .id(id)
            .hint_text(RichText::new(hint).color(theme.text_faint.0))
            .desired_rows(3)
            .desired_width(ui.available_width())
            .background_color(theme.bg.0)
            .show(ui);
        ui.add_space(4.0);
        let plan = commit_plan(&self.message, staged, changes, untracked, conflicts, self.amend);
        ui.horizontal(|ui| {
            let check_w = 78.0;
            let w = (ui.available_width() - check_w).max(60.0);
            let label = commit_label(plan, staged, changes);
            let enabled = !busy && matches!(plan, CommitPlan::Ready(_));
            let text = RichText::new(format!("{}  {label}", icon::CHECK)).color(if enabled { theme.bg.0 } else { theme.text_faint.0 });
            let button = egui::Button::new(text)
                .fill(if enabled { theme.text.0 } else { theme.surface.0 })
                .stroke(Stroke::NONE)
                .corner_radius(4.0)
                .min_size(Vec2::new(w, 24.0));
            let mut r = ui.add_enabled(enabled, button);
            r = match plan {
                CommitPlan::Blocked(why) => r.on_disabled_hover_text(why),
                CommitPlan::Ready(CommitMode { all: true, .. }) => r.on_hover_text("Stage all tracked changes and commit"),
                CommitPlan::Ready(_) => r,
            };
            if r.clicked() {
                actions.push(UiAction::Commit);
            }
            let before = self.amend;
            ui.checkbox(&mut self.amend, RichText::new("Amend").size(11.5).color(theme.text_dim.0))
                .on_hover_text("Replace the last commit");
            if self.amend && !before && self.message.trim().is_empty() {
                actions.push(UiAction::LoadAmendMessage);
            }
        });
    }

    fn commit(&mut self) {
        let RepoView::Repo(snap) = &*self.view else { return };
        if self.op.is_some() {
            return;
        }
        let plan = commit_plan(
            &self.message,
            snap.count(Section::Staged),
            snap.count(Section::Changes),
            snap.count(Section::Untracked),
            snap.count(Section::Conflicts),
            self.amend,
        );
        if let CommitPlan::Ready(mode) = plan {
            self.start_op(PanelOp::Commit { message: self.message.clone(), mode });
        }
    }

    fn file_list(&self, ui: &mut egui::Ui, theme: &Theme, snap: &Snapshot, actions: &mut Vec<UiAction>) {
        let row_h = 22.0;
        let busy = self.op.is_some();
        let files = &snap.status.files;
        let area = egui::ScrollArea::vertical().id_salt("git-panel-files").auto_shrink([false, false]);
        crate::theme::scroll_viewport(ui, area, |ui, vp| {
                ui.set_min_height(self.rows.len() as f32 * row_h);
                let origin = ui.max_rect().min;
                let width = ui.max_rect().width();
                let first = (vp.min.y / row_h).floor().max(0.0) as usize;
                let last = ((vp.max.y / row_h).ceil() as usize + 1).min(self.rows.len());
                for (i, row) in self.rows.iter().enumerate().take(last).skip(first) {
                    let rect = Rect::from_min_size(Pos2::new(origin.x, origin.y + i as f32 * row_h), Vec2::new(width, row_h));
                    match *row {
                        PanelRow::Header(section, count) => {
                            self.header_row(ui, theme, rect, section, count, snap, busy, actions);
                        }
                        PanelRow::File(fi) => {
                            if let Some(f) = files.get(fi) {
                                self.file_row(ui, theme, rect, f, fi, &snap.info, busy, actions);
                            }
                        }
                    }
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn header_row(
        &self,
        ui: &mut egui::Ui,
        theme: &Theme,
        rect: Rect,
        section: Section,
        count: usize,
        snap: &Snapshot,
        busy: bool,
        actions: &mut Vec<UiAction>,
    ) {
        let id = ui.scope_id().with(("git-section", section as u8));
        let resp = ui.interact(rect, id, Sense::click());
        let hovered = ui.rect_contains_pointer(rect);
        if hovered {
            ui.painter().rect_filled(rect, 3.0, theme.surface.0);
        }
        let collapsed = self.collapsed.contains(&section);
        let caret = if collapsed { icon::CARET_RIGHT } else { icon::CARET_DOWN };
        let cy = rect.center().y;
        ui.painter().text(Pos2::new(rect.left() + 8.0, cy), egui::Align2::CENTER_CENTER, caret, FontId::proportional(11.0), theme.text_dim.0);
        let title = section.title().to_uppercase();
        let n_actions = match section {
            Section::Staged => 1.0,
            Section::Changes | Section::Untracked => 2.0,
            Section::Conflicts => 0.0,
        };
        let reserved = 18.0 + 34.0 + if hovered { n_actions * 20.0 + 6.0 } else { 0.0 };
        let tw = paint_text_clipped(ui, Pos2::new(rect.left() + 18.0, cy), &title, FontId::proportional(11.0), theme.text_dim.0, rect.width() - reserved);
        // Count badge.
        let ctext = count.to_string();
        let cx = rect.left() + 18.0 + tw + 8.0;
        let galley = ui.painter().layout_no_wrap(ctext, FontId::proportional(10.0), theme.text_dim.0);
        let pill = Rect::from_min_size(Pos2::new(cx, cy - 7.0), Vec2::new(galley.size().x + 10.0, 14.0));
        if pill.right() < rect.right() - 4.0 {
            ui.painter().rect_stroke(pill, crate::theme::radius::SMALL, Stroke::new(1.0, theme.border.0), egui::StrokeKind::Inside);
            ui.painter().galley(pill.center() - galley.size() / 2.0, galley, theme.text_dim.0);
        }

        if resp.clicked() {
            actions.push(UiAction::Toggle(section));
        }
        if !hovered {
            return;
        }
        // Only collect the entries when a button is actually clicked.
        let files = || snap.status.section(section).cloned().collect::<Vec<FileChange>>();
        let n = count;
        let br = Rect::from_min_max(Pos2::new(rect.right() - 4.0 - n_actions * 20.0, rect.top()), Pos2::new(rect.right() - 4.0, rect.bottom()));
        let mut child = ui.new_child(UiBuilder::new().max_rect(br).id_salt(("git-section-actions", section as u8)).layout(Layout::right_to_left(Align::Center)));
        child.spacing_mut().item_spacing.x = 0.0;
        let plural = |n: usize| if n == 1 { "1 file".to_string() } else { format!("{n} files") };
        match section {
            Section::Staged => {
                if icon_button(&mut child, theme, icon::MINUS, "Unstage All", !busy).clicked() {
                    actions.push(UiAction::Op(PanelOp::Unstage(ops::paths_of(&files()))));
                }
            }
            Section::Changes | Section::Untracked => {
                let tip = if section == Section::Changes { "Stage All Changes" } else { "Stage All Untracked" };
                if icon_button(&mut child, theme, icon::PLUS, tip, !busy).clicked() {
                    actions.push(UiAction::Op(PanelOp::Stage(ops::paths_of(&files()))));
                }
                let (tip, title, body) = if section == Section::Changes {
                    (
                        "Discard All Changes",
                        "Discard all changes?".to_string(),
                        format!("Unstaged changes in {} will be lost. This can't be undone.", plural(n)),
                    )
                } else {
                    (
                        "Delete All Untracked Files",
                        "Delete untracked files?".to_string(),
                        format!("{} will be permanently deleted. This can't be undone.", plural(n)),
                    )
                };
                if icon_button(&mut child, theme, icon::ARROW_COUNTER_CLOCKWISE, tip, !busy).clicked() {
                    actions.push(UiAction::Confirm(Confirm { title, body, op: PanelOp::Discard(files()) }));
                }
            }
            Section::Conflicts => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn file_row(
        &self,
        ui: &mut egui::Ui,
        theme: &Theme,
        rect: Rect,
        f: &FileChange,
        index: usize,
        info: &RepoInfo,
        busy: bool,
        actions: &mut Vec<UiAction>,
    ) {
        let abs = join_repo_path(&info.toplevel, &f.path);
        // Deleted files can't be opened (no filesystem calls while drawing).
        let exists = f.letter != 'D';
        let id = ui.scope_id().with(("git-file", index));
        let resp = ui.interact(rect, id, Sense::click());
        let hovered = ui.rect_contains_pointer(rect);
        if hovered {
            ui.painter().rect_filled(rect, 3.0, theme.surface.0);
        }
        let cy = rect.center().y;
        let (name, dir) = widgets::split_path(&f.path);
        let left = rect.left() + 18.0;
        ui.painter().text(Pos2::new(left + 6.0, cy), egui::Align2::CENTER_CENTER, widgets::file_icon(name), FontId::proportional(13.0), theme.text_dim.0);

        // Right side: status letter, and hover actions left of it.
        let letter_w = 16.0;
        let mut right = rect.right() - letter_w - 2.0;
        ui.painter().text(
            Pos2::new(rect.right() - letter_w / 2.0 - 2.0, cy),
            egui::Align2::CENTER_CENTER,
            f.letter.to_string(),
            FontId::monospace(11.5),
            status_color(theme, f.letter),
        );
        if hovered {
            let actions_w = 66.0;
            let br = Rect::from_min_max(Pos2::new(right - actions_w, rect.top()), Pos2::new(right, rect.bottom()));
            right -= actions_w;
            let mut child = ui.new_child(UiBuilder::new().max_rect(br).id_salt(("git-file-actions", index)).layout(Layout::right_to_left(Align::Center)));
            child.spacing_mut().item_spacing.x = 0.0;
            match f.section {
                Section::Staged => {
                    if icon_button(&mut child, theme, icon::MINUS, "Unstage", !busy).clicked() {
                        actions.push(UiAction::Op(PanelOp::Unstage(ops::paths_of(std::slice::from_ref(f)))));
                    }
                }
                Section::Changes | Section::Untracked | Section::Conflicts => {
                    let tip = if f.section == Section::Conflicts { "Mark Resolved (Stage)" } else { "Stage" };
                    if icon_button(&mut child, theme, icon::PLUS, tip, !busy).clicked() {
                        actions.push(UiAction::Op(PanelOp::Stage(ops::paths_of(std::slice::from_ref(f)))));
                    }
                    if f.section != Section::Conflicts && icon_button(&mut child, theme, icon::ARROW_COUNTER_CLOCKWISE, "Discard", !busy).clicked() {
                        actions.push(UiAction::Confirm(discard_confirm(f)));
                    }
                }
            }
            if icon_button(&mut child, theme, icon::ARROW_SQUARE_OUT, "Open File", exists).clicked() {
                actions.push(UiAction::Cmd(AppCommand::OpenFile(abs.clone())));
            }
        }

        // Name + dimmed directory.
        let label = row_label(f);
        let text_left = left + 18.0;
        let avail = (right - text_left - 4.0).max(0.0);
        let strike = f.letter == 'D';
        let name_color = if strike { theme.text_dim.0 } else { theme.text.0 };
        let nw = paint_text_clipped(ui, Pos2::new(text_left, cy), &label, FontId::proportional(12.5), name_color, avail);
        if strike && nw > 0.0 {
            ui.painter().hline(text_left..=text_left + nw, cy, Stroke::new(1.0, theme.text_faint.0));
        }
        if !dir.is_empty() && nw + 30.0 < avail {
            paint_text_clipped(ui, Pos2::new(text_left + nw + 6.0, cy), dir, FontId::proportional(11.0), theme.text_faint.0, avail - nw - 6.0);
        }

        let resp = resp.on_hover_text(format!("{} · {}", f.path, f.describe()));
        if resp.double_clicked() && exists {
            actions.push(UiAction::Cmd(AppCommand::OpenFile(abs.clone())));
        } else if resp.clicked() {
            let cmd = if f.section == Section::Conflicts {
                AppCommand::OpenFile(abs.clone())
            } else {
                AppCommand::OpenDiff { path: abs.clone(), staged: f.section == Section::Staged }
            };
            actions.push(UiAction::Cmd(cmd));
        }
        resp.context_menu(|ui| {
            ui.set_min_width(170.0);
            if ui.add_enabled(exists, egui::Button::new("Open File")).clicked() {
                actions.push(UiAction::Cmd(AppCommand::OpenFile(abs.clone())));
                ui.close();
            }
            if f.section != Section::Conflicts && ui.button("Open Changes").clicked() {
                actions.push(UiAction::Cmd(AppCommand::OpenDiff { path: abs.clone(), staged: f.section == Section::Staged }));
                ui.close();
            }
            ui.separator();
            match f.section {
                Section::Staged => {
                    if ui.add_enabled(!busy, egui::Button::new("Unstage")).clicked() {
                        actions.push(UiAction::Op(PanelOp::Unstage(ops::paths_of(std::slice::from_ref(f)))));
                        ui.close();
                    }
                }
                _ => {
                    if ui.add_enabled(!busy, egui::Button::new("Stage")).clicked() {
                        actions.push(UiAction::Op(PanelOp::Stage(ops::paths_of(std::slice::from_ref(f)))));
                        ui.close();
                    }
                    if f.section != Section::Conflicts
                        && ui.add_enabled(!busy, egui::Button::new(RichText::new("Discard Changes").color(theme.error.0))).clicked()
                    {
                        actions.push(UiAction::Confirm(discard_confirm(f)));
                        ui.close();
                    }
                }
            }
            ui.separator();
            if ui.button("Reveal in Explorer").clicked() {
                actions.push(UiAction::Cmd(AppCommand::RevealInExplorer(abs.clone())));
                ui.close();
            }
            if ui.button("Copy Path").clicked() {
                ui.ctx().copy_text(abs.display().to_string());
                ui.close();
            }
            if ui.button("Copy Relative Path").clicked() {
                ui.ctx().copy_text(f.path.clone());
                ui.close();
            }
        });
    }

    fn confirm_ui(&mut self, ui: &egui::Ui, theme: &Theme) {
        let Some(c) = &self.confirm else { return };
        let id = ui.scope_id().with("git-panel-confirm");
        match confirm_modal(ui.ctx(), theme, id, &c.title, &c.body, "Discard") {
            Some(ConfirmResult::Confirm) => {
                if let Some(c) = self.confirm.take() {
                    self.start_op(c.op);
                }
            }
            Some(ConfirmResult::Cancel) => self.confirm = None,
            None => {}
        }
    }
}

fn discard_confirm(f: &FileChange) -> Confirm {
    if f.section == Section::Untracked {
        Confirm {
            title: "Delete untracked file?".into(),
            body: format!("{} will be permanently deleted. This can't be undone.", f.path),
            op: PanelOp::Discard(vec![f.clone()]),
        }
    } else {
        Confirm {
            title: "Discard changes?".into(),
            body: format!("Unstaged changes to {} will be lost. This can't be undone.", f.path),
            op: PanelOp::Discard(vec![f.clone()]),
        }
    }
}

/// Small outlined label (e.g. "MERGING").
fn pill(ui: &mut egui::Ui, theme: &Theme, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(9.5), theme.warning.0);
    let size = Vec2::new(galley.size().x + 10.0, 15.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, theme.warning.0.gamma_multiply(0.6)), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, theme.warning.0);
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn plans() {
        let ready = |all, amend| CommitPlan::Ready(CommitMode { all, amend });
        assert_eq!(commit_plan("msg", 1, 0, 0, 0, false), ready(false, false));
        assert_eq!(commit_plan("msg", 0, 2, 0, 0, false), ready(true, false));
        assert_eq!(commit_plan("msg", 0, 0, 0, 0, true), ready(false, true));
        assert_eq!(commit_plan("  \n ", 1, 0, 0, 0, false), CommitPlan::Blocked("Enter a commit message"));
        assert!(matches!(commit_plan("m", 0, 0, 3, 0, false), CommitPlan::Blocked(_)));
        assert!(matches!(commit_plan("m", 0, 0, 0, 0, false), CommitPlan::Blocked(_)));
        assert!(matches!(commit_plan("m", 1, 0, 0, 1, false), CommitPlan::Blocked(_)));
        assert_eq!(commit_label(ready(true, false), 0, 2), "Commit All");
        assert_eq!(commit_label(ready(false, true), 0, 0), "Amend Commit");
        assert_eq!(commit_label(CommitPlan::Blocked("x"), 0, 3), "Commit All");
        assert_eq!(commit_label(CommitPlan::Blocked("x"), 1, 3), "Commit");
    }

    #[test]
    fn labels() {
        let (up, down) = (icon::ARROW_UP, icon::ARROW_DOWN);
        assert_eq!(ahead_behind_label(Some((2, 1))), format!("{up}2 {down}1"));
        assert_eq!(ahead_behind_label(Some((0, 3))), format!("{down}3"));
        assert_eq!(ahead_behind_label(Some((0, 0))), "");
        assert_eq!(ahead_behind_label(None), "");
        let f = |p: &str, o: Option<&str>| FileChange { path: p.into(), orig_path: o.map(Into::into), raw_path: None, raw_orig_path: None, letter: 'R', section: Section::Staged };
        assert_eq!(row_label(&f("src/new.rs", Some("src/old.rs"))), format!("old.rs {ARROW} new.rs"));
        assert_eq!(row_label(&f("b/new.rs", Some("a/old.rs"))), format!("a/old.rs {ARROW} new.rs"));
        assert_eq!(row_label(&f("x.rs", None)), "x.rs");
    }

    #[test]
    fn merge_message_comments() {
        assert_eq!(strip_comments("Merge branch 'x'\r\n\n# Conflicts:\n#\tc.txt\n"), "Merge branch 'x'");
        assert_eq!(strip_comments("# only comments\n"), "");
        assert_eq!(strip_comments("a\n\nb # not a comment\n"), "a\n\nb # not a comment");
    }

    #[test]
    fn rows_respect_collapse() {
        let st = super::super::status::parse_status(b"1 MM N... 1 1 1 a b f\0? u\0");
        let rows = build_rows(&st, &HashSet::new());
        assert_eq!(
            rows,
            vec![
                PanelRow::Header(Section::Staged, 1),
                PanelRow::File(0),
                PanelRow::Header(Section::Changes, 1),
                PanelRow::File(1),
                PanelRow::Header(Section::Untracked, 1),
                PanelRow::File(2),
            ]
        );
        let collapsed: HashSet<Section> = [Section::Changes].into_iter().collect();
        assert_eq!(build_rows(&st, &collapsed).len(), 5);
    }

    fn wait_view(p: &mut GitPanel, pred: impl Fn(&RepoView) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            p.sync();
            if pred(&p.view) {
                return;
            }
            assert!(Instant::now() < deadline, "timeout; view = {:?}", p.view);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn refresh_coalesces_and_tracks_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        let g = init_repo(&repo);
        write(&repo, "a.txt", "1\n");
        commit_all(&g, "init");
        write(&repo, "a.txt", "2\n");

        let mut p = GitPanel::new();
        assert_eq!(p.branch_label(), None);
        // Many rapid requests: coalesced, no thread pile-up, final state correct.
        for _ in 0..50 {
            p.refresh(&repo);
        }
        wait_view(&mut p, |v| matches!(v, RepoView::Repo(s) if s.changed == 1));
        assert_eq!(p.branch_label().as_deref(), Some("main"));
        assert_eq!(p.change_count(), 1);

        p.refresh(&plain);
        wait_view(&mut p, |v| matches!(v, RepoView::NotRepo));
        assert_eq!(p.change_count(), 0);
        assert_eq!(p.branch_label(), None);

        // Worker goes idle afterwards.
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.shared.lock().running {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
