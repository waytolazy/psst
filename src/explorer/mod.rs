//! File explorer sidebar. OWNER: explorer agent.
//!
//! A lazily loaded, virtualized file tree with inline rename and create,
//! trash-backed delete, drag and drop, fuzzy file search and live updates.
//!
//! Layout of the module:
//! - [`tree`]: the pure tree model (rows, expansion, selection, keyboard).
//! - [`loader`]: background directory reads; [`ignore_rules`]: `.gitignore`.
//! - [`watch`]: file watching of expanded folders, debouncing.
//! - [`search`]: background file index and fuzzy ranking.
//! - [`fs_ops`], [`jobs`]: file operations, run off the UI thread.
//! - [`edit`]: inline name editor state and validation.
//! - `view`, `dialogs`: drawing.
//!
//! Nothing here blocks the UI thread on the file system: directories are
//! read, watched, walked and modified on background threads that hand their
//! results back through channels and request a repaint.

mod dialogs;
mod edit;
mod fs_ops;
mod icons;
mod ignore_rules;
mod jobs;
mod loader;
mod search;
mod sort;
#[cfg(test)]
mod tests;
mod tree;
mod view;
mod watch;

use crate::bus::{AppCommand, Ctx};
use crate::settings::Settings;
use crate::shell::ShellKind;
use crossbeam_channel::{unbounded, Receiver, Sender};
use dialogs::Dialog;
use edit::InlineEdit;
use jobs::{Job, Outcome};
use loader::{Loader, Waker};
use search::{SearchEngine, SearchResults};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tree::{DirState, Entry, Filter, Reveal, Tree};
use watch::{Debouncer, FsWatcher, RateLimiter};

/// Quiet time after a file-system event before a folder is re-read.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// A folder under constant change is still re-read this often.
const DEBOUNCE_MAX: Duration = Duration::from_secs(1);
/// Minimum time between two `RefreshGit` commands caused by watching.
const GIT_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// How often a missing or unreadable root is tried again.
const ROOT_RETRY: Duration = Duration::from_secs(2);
/// A reveal waits this long for the entry to show up before giving up.
const REVEAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Typing pauses longer than this start a new type-ahead prefix.
const TYPE_AHEAD_RESET: Duration = Duration::from_millis(700);
/// Changed paths per watcher batch that are checked against the ignore
/// state individually.
const MAX_IGNORE_LOOKUPS: usize = 32;
/// With an active query, the index is rebuilt at most this often when files
/// change.
const REINDEX_INTERVAL: Duration = Duration::from_secs(2);
/// An index older than this is rebuilt when a search starts, to catch
/// changes in folders that are not expanded (and therefore not watched).
const INDEX_MAX_AGE: Duration = Duration::from_secs(10);

/// Something the user asked for. Collected while drawing and carried out
/// afterwards, when nothing borrows the explorer any more.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    Open(PathBuf),
    ToggleDir(PathBuf),
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
    Delete(Vec<PathBuf>),
    Duplicate(Vec<PathBuf>),
    CopyPath(Vec<PathBuf>),
    CopyRelativePath(Vec<PathBuf>),
    RevealInFileManager(PathBuf),
    OpenInTerminal(PathBuf),
    InsertPathInTerminal(Vec<PathBuf>),
    OpenExternally(PathBuf),
    SetWorkspaceRoot(PathBuf),
    Move { sources: Vec<PathBuf>, dest: PathBuf },
    RevealInTree(PathBuf),
    Run(Job),
    Refresh,
    CollapseAll,
    OpenFolder,
}

/// What a context menu was opened on.
#[derive(Clone, Debug)]
enum MenuTarget {
    /// Empty space: the workspace root.
    Root,
    Entry(Entry),
    /// A search result.
    Hit(PathBuf),
}

/// A request to select a path as soon as it is visible.
struct PendingReveal {
    path: PathBuf,
    since: Instant,
    /// A stale listing was already refreshed once on this path's behalf.
    retried: bool,
}

/// UI-side state of the fuzzy search.
struct SearchState {
    engine: SearchEngine,
    query: String,
    /// The query the engine was last told about.
    sent: String,
    results: SearchResults,
    selected: usize,
    scroll_to_selected: bool,
    /// Root generation and hidden-file setting the index was requested for.
    indexed_for: Option<(u64, bool)>,
    indexed_at: Option<Instant>,
    /// Files changed since the index was requested.
    dirty: bool,
}

impl SearchState {
    fn new(waker: Waker) -> Self {
        SearchState {
            engine: SearchEngine::new(waker),
            query: String::new(),
            sent: String::new(),
            results: SearchResults::default(),
            selected: 0,
            scroll_to_selected: false,
            indexed_for: None,
            indexed_at: None,
            dirty: false,
        }
    }

    /// A non-blank query replaces the tree with the result list.
    fn active(&self) -> bool {
        !self.query.trim().is_empty()
    }
}

/// The file explorer shown in the sidebar.
pub struct Explorer {
    /// Canonical root shown in the tree.
    root: PathBuf,
    /// The root exactly as the app passed it, to notice when it changes.
    given_root: PathBuf,
    /// Bumped on every root change; tags background results.
    generation: u64,
    tree: Tree,
    /// Expanded folders of roots visited earlier, restored when coming back.
    remembered: HashMap<PathBuf, Vec<PathBuf>>,

    waker: Waker,
    loader: Loader,
    /// Folders being read, with the time the read was requested.
    in_flight: HashMap<PathBuf, Instant>,
    /// Folders that changed again while being read.
    reload_again: HashSet<PathBuf>,
    root_retry_at: Option<Instant>,

    watcher: FsWatcher,
    /// The folder set last sent to the watcher.
    watched: Vec<PathBuf>,
    /// Folders whose watch must be re-established.
    rewatch: Vec<PathBuf>,
    debounce: Debouncer<PathBuf>,
    git_refresh: RateLimiter,

    job_tx: Sender<Outcome>,
    job_rx: Receiver<Outcome>,
    jobs_running: usize,

    search: SearchState,
    edit: Option<InlineEdit>,
    dialog: Option<Dialog>,
    menu: MenuTarget,
    reveal: Option<PendingReveal>,
    /// Scroll the tree so the cursor row is visible.
    scroll_to_cursor: bool,
    /// Jump back to the top (after a root change).
    reset_scroll: bool,
    focus_search: bool,
    focus_tree: bool,
    type_ahead: String,
    type_ahead_at: Option<Instant>,
    /// Folder row a drag is hovering over, and since when.
    drag_hover: Option<(PathBuf, Instant)>,
}

impl Explorer {
    /// Create an explorer showing `root`.
    pub fn new(root: PathBuf) -> Self {
        let waker = Waker::default();
        let (job_tx, job_rx) = unbounded();
        let normalized = fs_ops::normalize(&root);
        Explorer {
            tree: Tree::new(normalized.clone()),
            root: normalized,
            given_root: root,
            generation: 1,
            remembered: HashMap::new(),
            loader: Loader::new(waker.clone()),
            in_flight: HashMap::new(),
            reload_again: HashSet::new(),
            root_retry_at: None,
            watcher: FsWatcher::new(waker.clone()),
            watched: Vec::new(),
            rewatch: Vec::new(),
            debounce: Debouncer::new(DEBOUNCE, DEBOUNCE_MAX),
            git_refresh: RateLimiter::new(GIT_REFRESH_INTERVAL, DEBOUNCE),
            job_tx,
            job_rx,
            jobs_running: 0,
            search: SearchState::new(waker.clone()),
            waker,
            edit: None,
            dialog: None,
            menu: MenuTarget::Root,
            reveal: None,
            scroll_to_cursor: false,
            reset_scroll: false,
            focus_search: false,
            focus_tree: false,
            type_ahead: String::new(),
            type_ahead_at: None,
            drag_hover: None,
        }
    }

    /// The (canonical) folder shown in the tree.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Show another folder. State, watchers and the search index are reset;
    /// the expansion state of the previous root is remembered for when it is
    /// shown again. Setting the current root again changes nothing.
    pub fn set_root(&mut self, root: PathBuf) {
        let normalized = fs_ops::normalize(&root);
        self.given_root = root;
        if normalized == self.root {
            return;
        }
        let expanded: Vec<PathBuf> = self.tree.expanded_dirs().map(Path::to_path_buf).collect();
        self.remembered.insert(self.root.clone(), expanded);

        let filter = self.tree.filter();
        self.generation += 1;
        self.root = normalized.clone();
        self.tree = Tree::new(normalized);
        self.tree.set_filter(filter);
        if let Some(expanded) = self.remembered.remove(&self.root) {
            self.tree.restore_expanded(expanded);
        }
        self.in_flight.clear();
        self.reload_again.clear();
        self.root_retry_at = None;
        self.debounce.clear();
        self.watched.clear();
        self.rewatch.clear();
        self.edit = None;
        self.dialog = None;
        self.menu = MenuTarget::Root;
        self.reveal = None;
        self.scroll_to_cursor = false;
        self.reset_scroll = true;
        self.type_ahead.clear();
        self.drag_hover = None;
        self.search.query.clear();
        self.search.results = SearchResults::default();
        self.search.selected = 0;
        self.search.dirty = false;
    }

    /// Expand the parents of `path`, select it and scroll it into view.
    /// Paths outside the root are ignored.
    pub fn reveal(&mut self, path: &Path) {
        let path = if path.starts_with(&self.root) {
            path.to_path_buf()
        } else {
            // The same file may be spelled differently (through a symlink,
            // or with the Windows verbatim prefix): resolve its folder.
            match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => fs_ops::normalize(parent).join(name),
                _ => fs_ops::normalize(path),
            }
        };
        if !path.starts_with(&self.root) || path == self.root {
            return;
        }
        self.search.query.clear();
        self.reveal = Some(PendingReveal { path, since: Instant::now(), retried: false });
        self.waker.wake();
    }

    /// Focus the fuzzy search box.
    pub fn focus_search(&mut self) {
        self.focus_search = true;
        self.waker.wake();
    }

    /// Process results of background work (directory listings, file-system
    /// events, finished file operations) and emit the resulting commands.
    ///
    /// [`Self::ui`] does this itself. Calling it every frame from the app
    /// (also while the explorer is hidden) keeps `RefreshGit` flowing when
    /// the sidebar shows something else.
    pub fn poll(&mut self, egui_ctx: &egui::Context, settings: &Settings, cmds: &mut Vec<AppCommand>) {
        self.waker.set(egui_ctx);
        let now = Instant::now();
        self.tree.set_filter(Filter {
            show_hidden: settings.explorer.show_hidden,
            hide_ignored: settings.explorer.respect_gitignore,
        });

        self.poll_listings();
        self.poll_watcher(now);
        for dir in self.debounce.take_ready(now) {
            self.tree.mark_stale(&dir);
        }
        while let Ok(outcome) = self.job_rx.try_recv() {
            self.jobs_running = self.jobs_running.saturating_sub(1);
            self.finish_job(outcome, cmds, now);
        }
        if self.git_refresh.poll(now) {
            cmds.push(AppCommand::RefreshGit);
        }
        self.retry_failed_root(now);
        self.progress_reveal(now);
        for dir in self.tree.take_stale_visible() {
            self.request_load(dir, now);
        }
        self.sync_watcher();
        self.poll_search(now);
        self.schedule_repaint(egui_ctx, now);
    }

    /// Draw inside the sidebar `ui`.
    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx) {
        if ctx.root != self.given_root {
            self.set_root(ctx.root.to_path_buf());
        }
        self.poll(ui.ctx(), ctx.settings, ctx.cmds);

        let mut actions = Vec::new();
        self.draw(ui, ctx.theme, &mut actions);
        self.dialog_ui(ui.ctx(), ctx.theme, &mut actions);
        if !actions.is_empty() {
            // What the actions change is picked up by the next `poll`.
            ui.ctx().request_repaint();
        }
        for action in actions {
            self.perform(action, ui.ctx(), ctx);
        }
    }

    // ------------------------------------------------------------ background

    fn request_load(&mut self, dir: PathBuf, now: Instant) {
        if self.in_flight.contains_key(&dir) {
            // A read is under way but may predate the change: read again
            // once it is back.
            self.reload_again.insert(dir);
        } else {
            self.in_flight.insert(dir.clone(), now);
            self.loader.request(dir, &self.root, self.generation);
        }
    }

    fn poll_listings(&mut self) {
        while let Some(listing) = self.loader.try_recv() {
            if listing.generation != self.generation {
                continue;
            }
            self.in_flight.remove(&listing.dir);
            let was_failed = matches!(self.tree.dir_state(&listing.dir), Some(DirState::Failed(_)));
            let ok = listing.result.is_ok();
            if self.tree.apply_listing(&listing.dir, listing.result) && was_failed && ok {
                // The folder is back; its old watch died with it.
                self.rewatch.push(listing.dir.clone());
            }
            if self.reload_again.remove(&listing.dir) {
                self.tree.mark_stale(&listing.dir);
            }
        }
    }

    fn poll_watcher(&mut self, now: Instant) {
        let Some(batch) = self.watcher.take() else { return };
        if batch.rescan {
            // Events were lost: trust nothing.
            self.tree.mark_all_stale();
            self.tree.refresh();
            self.rewatch.extend(self.tree.visible_dirs().iter().cloned());
            self.search.dirty = true;
            self.git_refresh.request(now);
        }
        if batch.git {
            self.git_refresh.request(now);
        }
        for path in &batch.structural {
            if let Some(parent) = path.parent().filter(|p| self.tree.tracks(p)) {
                self.debounce.push(parent.to_path_buf(), now);
            }
            if self.tree.tracks(path) {
                self.debounce.push(path.clone(), now);
            }
        }
        for path in batch.identity.iter().filter(|p| self.tree.tracks(p)) {
            // A tracked folder was deleted, replaced or moved. Whatever is
            // at its path now is not what is being watched.
            self.rewatch.push(path.clone());
        }
        // Git does not care about ignored files, and neither does the search
        // index. Looking a path up scans its folder's listing, so only do it
        // for small batches; a big one is assumed to matter.
        let changed = || batch.structural.iter().chain(&batch.content);
        let relevant = changed().count() > MAX_IGNORE_LOOKUPS || changed().any(|p| !self.is_ignored(p));
        if relevant {
            self.git_refresh.request(now);
            self.search.dirty = true;
        }
    }

    /// Whether `path` is known to be git-ignored (itself, or by being in an
    /// ignored folder). Unknown paths count as not ignored.
    fn is_ignored(&self, path: &Path) -> bool {
        let ignored = |p: &Path| self.tree.entry(p).is_some_and(|e| e.ignored);
        ignored(path) || path.parent().is_some_and(ignored)
    }

    /// A root that vanished (deleted, renamed, unmounted) or cannot be read
    /// may come back: look again every now and then.
    fn retry_failed_root(&mut self, now: Instant) {
        let failed = matches!(self.tree.dir_state(&self.root), Some(DirState::Failed(_)));
        if !failed {
            self.root_retry_at = None;
            return;
        }
        match self.root_retry_at {
            Some(at) if at <= now => {
                self.root_retry_at = Some(now + ROOT_RETRY);
                let root = self.root.clone();
                self.tree.mark_stale(&root);
            }
            Some(_) => {}
            None => self.root_retry_at = Some(now + ROOT_RETRY),
        }
    }

    fn progress_reveal(&mut self, now: Instant) {
        let Some(pending) = self.reveal.as_mut() else { return };
        match self.tree.reveal(&pending.path) {
            Reveal::Done => {
                self.reveal = None;
                self.scroll_to_cursor = true;
            }
            Reveal::Pending if now.duration_since(pending.since) < REVEAL_TIMEOUT => {}
            Reveal::NotFound if now.duration_since(pending.since) < REVEAL_TIMEOUT => {
                // The entry may be newer than the listing we have: read its
                // folder once more before giving up.
                if !pending.retried {
                    pending.retried = true;
                    if let Some(parent) = pending.path.parent() {
                        self.tree.mark_stale(parent);
                    }
                } else if pending.path.parent().is_none_or(|p| !self.in_flight.contains_key(p) && !self.tree.is_stale(p)) {
                    self.reveal = None;
                }
            }
            _ => self.reveal = None,
        }
    }

    fn sync_watcher(&mut self) {
        // While a file operation runs, the watcher has let go of the folders
        // involved. Do not grab them again until it is done.
        if self.jobs_running > 0 {
            return;
        }
        self.tree.refresh();
        let dirs = self.tree.visible_dirs();
        if dirs != self.watched.as_slice() || !self.rewatch.is_empty() {
            self.watched = dirs.to_vec();
            self.watcher.watch(&self.root, self.watched.clone(), std::mem::take(&mut self.rewatch));
        }
    }

    fn poll_search(&mut self, now: Instant) {
        if let Some(results) = self.search.engine.try_recv() {
            if results.generation == self.generation {
                self.search.results = results;
                self.search.selected = self.search.selected.min(self.search.results.hits.len().saturating_sub(1));
            }
        }
        let search = &mut self.search;
        if !search.active() {
            if !search.sent.is_empty() {
                search.sent.clear();
                search.engine.query("");
                search.results.hits.clear();
                search.results.total = 0;
            }
            return;
        }
        let wanted = (self.generation, self.tree.filter().show_hidden);
        let age = search.indexed_at.map(|at| now.duration_since(at));
        let starting = search.sent.is_empty();
        let outdated = search.indexed_for != Some(wanted)
            || (starting && age.is_none_or(|a| a > INDEX_MAX_AGE))
            || (search.dirty && !search.results.indexing && age.is_none_or(|a| a > REINDEX_INTERVAL));
        if outdated {
            search.indexed_for = Some(wanted);
            search.indexed_at = Some(now);
            search.dirty = false;
            search.results.indexing = true;
            search.engine.index(&self.root, wanted.1, wanted.0);
        }
        if search.query != search.sent {
            search.sent = search.query.clone();
            search.selected = 0;
            search.scroll_to_selected = true;
            search.engine.query(&search.query);
        }
    }

    /// Wake up for the next timer even if no input arrives.
    fn schedule_repaint(&self, egui_ctx: &egui::Context, now: Instant) {
        let mut next: Option<Instant> = None;
        let mut consider = |at: Option<Instant>| {
            if let Some(at) = at {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        };
        consider(self.debounce.next_deadline());
        consider(self.git_refresh.next_deadline());
        consider(self.root_retry_at);
        if self.search.active() && self.search.dirty && !self.search.results.indexing {
            consider(self.search.indexed_at.map(|at| at + REINDEX_INTERVAL));
        }
        // Loading spinners appear after a short delay and then animate.
        consider(self.in_flight.values().min().map(|started| *started + view::SPINNER_DELAY));
        if let Some(at) = next {
            egui_ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }

    // ------------------------------------------------------------ jobs

    fn spawn(&mut self, job: Job, cmds: &mut Vec<AppCommand>) {
        let tx = self.job_tx.clone();
        let waker = self.waker.clone();
        let releaser = self.watcher.releaser();
        let spawned = std::thread::Builder::new().name("psst-explorer-fs".into()).spawn(move || {
            let outcome = jobs::run_guarded(job, &|dir| releaser.release(dir));
            if tx.send(outcome).is_ok() {
                waker.wake();
            }
        });
        match spawned {
            Ok(_) => self.jobs_running += 1,
            Err(e) => cmds.push(AppCommand::error(format!("Cannot start the file operation: {e}"))),
        }
    }

    fn finish_job(&mut self, outcome: Outcome, cmds: &mut Vec<AppCommand>, now: Instant) {
        for dir in outcome.touched_dirs() {
            self.tree.mark_stale(&dir);
        }
        for (from, to) in &outcome.renamed {
            self.tree.rename_path(from, to);
            cmds.push(AppCommand::PathRenamed { from: from.clone(), to: to.clone() });
        }
        for path in &outcome.deleted {
            cmds.push(AppCommand::PathDeleted(path.clone()));
        }
        if let Some(path) = outcome.focus().filter(|p| p.starts_with(&self.root)) {
            self.reveal = Some(PendingReveal { path: path.to_path_buf(), since: now, retried: false });
        }
        if let Some(path) = &outcome.open {
            cmds.push(AppCommand::OpenFile(path.clone()));
        }
        if outcome.changed() {
            self.search.dirty = true;
            self.git_refresh.fired(now);
            cmds.push(AppCommand::RefreshGit);
        }
        if !outcome.errors.is_empty() {
            cmds.push(AppCommand::error(outcome.errors.join("\n")));
        }
        // Folders were released from the watcher for the operation.
        self.watched.clear();
        if let Some(conflicts) = outcome.conflicts {
            self.dialog = Some(Dialog::Replace { sources: conflicts.sources, dest: conflicts.dest });
        } else if let Some(untrashed) = outcome.untrashed {
            self.dialog = Some(Dialog::DeleteForever { paths: untrashed.paths, reason: untrashed.reason });
        }
    }

    // ------------------------------------------------------------ actions

    fn start_create(&mut self, parent: &Path, is_dir: bool) {
        self.search.query.clear();
        self.tree.set_creating(Some((parent, is_dir)));
        self.edit = Some(InlineEdit::create(parent, is_dir));
    }

    fn start_rename(&mut self, path: &Path) {
        let Some(entry) = self.tree.entry(path) else { return };
        let is_dir = entry.is_dir;
        self.tree.set_creating(None);
        self.tree.select_only(path);
        self.edit = Some(InlineEdit::rename(path, is_dir));
        self.scroll_to_cursor = true;
    }

    /// Close the inline editor. With `refocus` the tree takes the keyboard
    /// focus back.
    fn close_edit(&mut self, refocus: bool) {
        if self.edit.take().is_some() {
            self.tree.set_creating(None);
            self.focus_tree |= refocus;
        }
    }

    fn perform(&mut self, action: Action, egui_ctx: &egui::Context, ctx: &mut Ctx) {
        let joined = |paths: &[PathBuf], root: Option<&Path>| -> String {
            let line = |p: &PathBuf| match root {
                Some(root) => fs_ops::relative_path(root, p).display().to_string(),
                None => p.display().to_string(),
            };
            paths.iter().map(line).collect::<Vec<_>>().join("\n")
        };
        match action {
            Action::Open(path) => ctx.send(AppCommand::OpenFile(path)),
            Action::ToggleDir(path) => self.tree.toggle_expanded(&path),
            Action::NewFile(parent) => self.start_create(&parent, false),
            Action::NewFolder(parent) => self.start_create(&parent, true),
            Action::Rename(path) => self.start_rename(&path),
            Action::Delete(paths) => {
                let paths = fs_ops::top_level(paths);
                if !paths.is_empty() {
                    self.dialog = Some(Dialog::Trash { paths });
                }
            }
            Action::Duplicate(paths) => {
                let sources = fs_ops::top_level(paths);
                if !sources.is_empty() {
                    self.spawn(Job::Duplicate { sources }, ctx.cmds);
                }
            }
            Action::CopyPath(paths) => egui_ctx.copy_text(joined(&paths, None)),
            Action::CopyRelativePath(paths) => egui_ctx.copy_text(joined(&paths, Some(&self.root))),
            Action::RevealInFileManager(path) => {
                if let Some(folder) = fs_ops::reveal_in_file_manager(&path) {
                    ctx.send(AppCommand::OpenExternal(folder.display().to_string()));
                }
            }
            Action::OpenInTerminal(dir) => ctx.send(AppCommand::OpenTerminal { cwd: Some(dir), profile: None }),
            Action::InsertPathInTerminal(paths) => {
                let kind = if cfg!(windows) { ShellKind::Pwsh } else { ShellKind::Sh };
                let text = paths.iter().map(|p| crate::shell::quote_path(p, kind)).collect::<Vec<_>>().join(" ");
                ctx.send(AppCommand::SendToTerminal(text));
            }
            Action::OpenExternally(path) => ctx.send(AppCommand::OpenExternal(path.display().to_string())),
            Action::SetWorkspaceRoot(path) => ctx.send(AppCommand::SetWorkspaceRoot(path)),
            Action::Move { sources, dest } => {
                let sources = fs_ops::top_level(sources);
                if !sources.is_empty() {
                    self.spawn(Job::Move { sources, dest, overwrite: false }, ctx.cmds);
                }
            }
            Action::RevealInTree(path) => {
                self.reveal(&path);
                self.focus_tree = true;
            }
            Action::Run(job) => self.spawn(job, ctx.cmds),
            Action::Refresh => {
                self.tree.mark_all_stale();
                self.rewatch.extend(self.tree.visible_dirs().iter().cloned());
                self.search.dirty = true;
                ctx.send(AppCommand::RefreshGit);
            }
            Action::CollapseAll => self.tree.collapse_all(),
            Action::OpenFolder => {
                // A native modal dialog; it has to run on the UI thread.
                if let Some(dir) = rfd::FileDialog::new().set_directory(&self.root).pick_folder() {
                    ctx.send(AppCommand::SetWorkspaceRoot(dir));
                }
            }
        }
    }
}
