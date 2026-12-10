//! The history pane: virtualized commit list with a lane graph, ref badges,
//! filtering/search, and a details split with changed files and diffs.

use super::cli::{discover, Discovery, Git, GitError, RepoInfo};
use super::diff::{parse_diff, FileDiff};
use super::diff_view::{show_diff, DiffLayout, DiffOptions};
use super::graph::{Graph, GraphRow};
use super::log::{
    commit_file_diff, load_details, normalize_query, now_secs, relative_time, ChangedFile, Commit, CommitDetails,
    LogEvent, LogStream, RefKind, RefLabel, StreamMode,
};
use super::remote::web_repo;
use super::status::short_hash;
use super::task::{Poll, Task};
use super::widgets::{self, icon_button, paint_text_clipped, status_color, ARROW};
use super::ops;
use crate::bus::{AppCommand, Ctx, PaneState, PaneView};
use crate::theme::Theme;
use egui::epaint::CubicBezierShape;
use egui::{Align, Color32, CursorIcon, FontId, Key, Layout, Pos2, Rect, RichText, Sense, Stroke, UiBuilder, Vec2};
use egui_phosphor::regular as icon;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Commits per page.
const CHUNK: usize = 300;
/// Load the next page when the last visible row is this close to the end.
const PREFETCH_ROWS: usize = 100;
/// How often a visible history checks whether refs moved.
const SIGNATURE_INTERVAL: Duration = Duration::from_secs(3);
/// Debounce before searching the whole history server-side.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
/// Stop collecting search hits after this many.
const MAX_SEARCH_HITS: usize = 5000;
const ROW_H: f32 = 24.0;
const LANE_W: f32 = 12.0;
const MAX_GRAPH_LANES: usize = 24;

/// Repo identity + a cheap fingerprint of HEAD and all refs.
struct Probe {
    repo: RepoInfo,
    head: Option<String>,
    signature: u64,
}

enum ProbeError {
    NotRepo,
    Git(GitError),
}

fn probe(root: &Path, known: Option<RepoInfo>) -> Result<Probe, ProbeError> {
    let repo = match known {
        Some(r) => r,
        None => match discover(root).map_err(ProbeError::Git)? {
            Discovery::Repo(r) => r,
            Discovery::NotRepo => return Err(ProbeError::NotRepo),
        },
    };
    let git = Git::new(&repo.toplevel);
    let head = git
        .run(["rev-parse", "--verify", "-q", "HEAD^{commit}"])
        .ok()
        .map(|o| String::from_utf8_lossy(&o).trim().to_string())
        .filter(|s| !s.is_empty());
    let refs = git.run(["for-each-ref", "--format=%(objectname) %(refname)"]).map_err(ProbeError::Git)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    head.hash(&mut h);
    refs.hash(&mut h);
    Ok(Probe { repo, head, signature: h.finish() })
}

enum Status {
    Loading,
    NotRepo,
    Error(String),
    Ready,
}

/// Server-side search over the whole history.
struct Search {
    /// `None` once finished (dropping it stops git).
    stream: Option<LogStream>,
    hits: Vec<Commit>,
    done: bool,
}

/// Which list is displayed.
#[derive(Clone, Copy)]
enum Source<'a> {
    All,
    Filtered(&'a [usize]),
    Search(&'a [Commit]),
}

enum DetailsState {
    Loading,
    Error(String),
    Ready(Box<CommitDetails>),
}

enum FileDiffState {
    Loading,
    Error(String),
    Ready(Box<FileDiff>, DiffLayout),
}

enum Action {
    Select(String),
    ScrollToSelected,
    SelectFile(usize),
    OpenRemote(String),
    Cmd(AppCommand),
}

/// Pane with commit history + graph.
pub struct GitHistoryView {
    root: PathBuf,
    repo: Option<RepoInfo>,
    status: Status,
    probe: Option<Task<Result<Probe, ProbeError>>>,
    last_probe: Option<Instant>,
    signature: Option<u64>,

    commits: Vec<Commit>,
    graph: Graph,
    rows: Vec<GraphRow>,
    max_lanes: usize,
    by_hash: HashMap<String, usize>,
    stream: Option<LogStream>,
    /// The next batch replaces the list (a reload is in progress).
    reset_pending: bool,
    next_head: Option<String>,
    waiting: bool,
    complete: bool,

    filter: String,
    query: String,
    filtered: Vec<usize>,
    search: Option<Search>,
    search_due: Option<Instant>,

    selected: Option<String>,
    scroll_to_selected: bool,
    details: Option<DetailsState>,
    details_task: Option<Task<Result<CommitDetails, GitError>>>,
    selected_file: Option<usize>,
    file_diff: Option<FileDiffState>,
    file_task: Option<Task<Result<(FileDiff, DiffLayout), GitError>>>,
    remote_task: Option<Task<Result<String, GitError>>>,
    split: f32,
    egui: Option<egui::Context>,
}

impl GitHistoryView {
    /// History of the repository containing `root` (loaded in the background).
    pub fn new(root: &Path) -> Self {
        GitHistoryView {
            root: root.to_path_buf(),
            repo: None,
            status: Status::Loading,
            probe: None,
            last_probe: None,
            signature: None,
            commits: Vec::new(),
            graph: Graph::default(),
            rows: Vec::new(),
            max_lanes: 1,
            by_hash: HashMap::new(),
            stream: None,
            reset_pending: false,
            next_head: None,
            waiting: false,
            complete: false,
            filter: String::new(),
            query: String::new(),
            filtered: Vec::new(),
            search: None,
            search_due: None,
            selected: None,
            scroll_to_selected: false,
            details: None,
            details_task: None,
            selected_file: None,
            file_diff: None,
            file_task: None,
            remote_task: None,
            split: 0.55,
            egui: None,
        }
    }

    // -------------------------------------------------------------- loading

    fn start_probe(&mut self) {
        let (root, repo) = (self.root.clone(), self.repo.clone());
        self.last_probe = Some(Instant::now());
        self.probe = Some(Task::spawn("history-probe", self.egui.clone(), move || probe(&root, repo)));
    }

    fn poll_probe(&mut self) {
        let Some(task) = &self.probe else { return };
        let r = match task.poll() {
            Poll::Pending => return,
            Poll::Ready(r) => r,
            Poll::Lost => Err(ProbeError::Git(GitError::Io("history probe failed".into()))),
        };
        self.probe = None;
        match r {
            Err(ProbeError::NotRepo) => {
                self.status = Status::NotRepo;
                self.repo = None;
            }
            Err(ProbeError::Git(e)) => {
                if self.commits.is_empty() {
                    self.status = Status::Error(e.to_string());
                }
            }
            Ok(p) => {
                self.repo = Some(p.repo);
                if self.signature != Some(p.signature) {
                    self.signature = Some(p.signature);
                    self.reload(p.head);
                }
            }
        }
    }

    /// (Re)start the log stream; the current list stays until the first
    /// batch arrives so reloads don't flash.
    fn reload(&mut self, head: Option<String>) {
        let Some(repo) = &self.repo else { return };
        self.stream = Some(LogStream::start(repo.toplevel.clone(), StreamMode::Paged { chunk: CHUNK }, self.egui.clone()));
        self.next_head = head;
        self.reset_pending = true;
        self.waiting = true;
        self.complete = false;
        if !self.query.is_empty() {
            // Results may have changed; search again.
            self.search = None;
            self.search_due = Some(Instant::now());
        }
    }

    fn reset_list(&mut self) {
        self.commits.clear();
        self.rows.clear();
        self.by_hash.clear();
        self.filtered.clear();
        self.max_lanes = 1;
        self.graph = Graph::new(self.next_head.take());
        self.reset_pending = false;
        self.status = Status::Ready;
    }

    fn poll_stream(&mut self) {
        while let Some(ev) = self.stream.as_ref().and_then(LogStream::try_recv) {
            match ev {
                LogEvent::Batch(batch) => {
                    if self.reset_pending {
                        self.reset_list();
                    }
                    self.waiting = false;
                    for c in batch {
                        let row = self.graph.push(&c.hash, &c.parents);
                        self.max_lanes = self.max_lanes.max(row.width as usize);
                        if !self.query.is_empty() && c.matches(&self.query) {
                            self.filtered.push(self.commits.len());
                        }
                        self.by_hash.insert(c.hash.clone(), self.commits.len());
                        self.commits.push(c);
                        self.rows.push(row);
                    }
                }
                LogEvent::Done => {
                    if self.reset_pending {
                        self.reset_list();
                    }
                    self.complete = true;
                    self.waiting = false;
                    self.stream = None;
                    // Everything is loaded: client-side filtering is exact.
                    self.search = None;
                    self.search_due = None;
                }
                LogEvent::Error(e) => {
                    if self.reset_pending || self.commits.is_empty() {
                        self.reset_list();
                        self.status = Status::Error(e);
                    }
                    // Let the next probe retry.
                    self.signature = None;
                    self.complete = true;
                    self.waiting = false;
                    self.stream = None;
                }
            }
        }
    }

    fn set_filter(&mut self) {
        let q = normalize_query(&self.filter);
        if q == self.query {
            return;
        }
        self.query = q;
        self.search = None;
        self.filtered = if self.query.is_empty() {
            Vec::new()
        } else {
            self.commits.iter().enumerate().filter(|(_, c)| c.matches(&self.query)).map(|(i, _)| i).collect()
        };
        self.search_due = (!self.query.is_empty() && !self.complete).then(|| Instant::now() + SEARCH_DEBOUNCE);
    }

    fn poll_search(&mut self) {
        if let Some(due) = self.search_due {
            if Instant::now() >= due {
                self.search_due = None;
                if let Some(repo) = &self.repo {
                    let mode = StreamMode::Search { query: self.query.clone(), max_hits: MAX_SEARCH_HITS };
                    let stream = LogStream::start(repo.toplevel.clone(), mode, self.egui.clone());
                    self.search = Some(Search { stream: Some(stream), hits: Vec::new(), done: false });
                }
            } else if let Some(ctx) = &self.egui {
                ctx.request_repaint_after(due.saturating_duration_since(Instant::now()));
            }
        }
        let Some(s) = &mut self.search else { return };
        while let Some(ev) = s.stream.as_ref().and_then(LogStream::try_recv) {
            match ev {
                LogEvent::Batch(b) => s.hits.extend(b),
                LogEvent::Done | LogEvent::Error(_) => {
                    s.done = true;
                    s.stream = None;
                }
            }
        }
    }

    fn source(&self) -> Source<'_> {
        if self.query.is_empty() {
            Source::All
        } else {
            match &self.search {
                Some(s) if s.done => Source::Search(&s.hits),
                _ => Source::Filtered(&self.filtered),
            }
        }
    }

    fn source_len(&self, src: Source<'_>) -> usize {
        match src {
            Source::All => self.commits.len(),
            Source::Filtered(v) => v.len(),
            Source::Search(v) => v.len(),
        }
    }

    fn source_commit<'a>(&'a self, src: Source<'a>, i: usize) -> Option<(&'a Commit, Option<&'a GraphRow>)> {
        match src {
            Source::All => Some((self.commits.get(i)?, self.rows.get(i))),
            Source::Filtered(v) => {
                let idx = *v.get(i)?;
                Some((self.commits.get(idx)?, None))
            }
            Source::Search(v) => Some((v.get(i)?, None)),
        }
    }

    fn select(&mut self, hash: String) {
        let failed = matches!(self.details, Some(DetailsState::Error(_)));
        if self.selected.as_deref() == Some(hash.as_str()) && !failed {
            return;
        }
        self.selected = Some(hash.clone());
        self.selected_file = None;
        self.file_diff = None;
        self.file_task = None;
        let Some(repo) = &self.repo else { return };
        self.details = Some(DetailsState::Loading);
        let top = repo.toplevel.clone();
        self.details_task = Some(Task::spawn("details", self.egui.clone(), move || load_details(&Git::new(top), &hash)));
    }

    fn select_file(&mut self, idx: usize) {
        let (Some(repo), Some(DetailsState::Ready(d))) = (&self.repo, &self.details) else { return };
        let Some(file) = d.files.get(idx).cloned() else { return };
        self.selected_file = Some(idx);
        self.file_diff = Some(FileDiffState::Loading);
        let (top, details) = (repo.toplevel.clone(), (**d).clone());
        self.file_task = Some(Task::spawn("commit-file", self.egui.clone(), move || {
            let out = commit_file_diff(&Git::new(top), &details, &file)?;
            let mut files = parse_diff(&out);
            // With renames git may list the old path separately; prefer ours.
            let pos = files.iter().position(|f| f.path() == file.path).unwrap_or(0);
            let diff = if files.is_empty() { FileDiff::default() } else { files.swap_remove(pos) };
            let layout = DiffLayout::new(&diff);
            Ok((diff, layout))
        }));
    }

    fn poll_details(&mut self, ctx: &mut Ctx) {
        if let Some(t) = &self.details_task {
            match t.poll() {
                Poll::Pending => {}
                Poll::Ready(r) => {
                    self.details_task = None;
                    self.details = Some(match r {
                        Ok(d) => DetailsState::Ready(Box::new(d)),
                        Err(e) => DetailsState::Error(e.to_string()),
                    });
                }
                Poll::Lost => {
                    self.details_task = None;
                    self.details = Some(DetailsState::Error("Loading commit details failed".into()));
                }
            }
        }
        if let Some(t) = &self.file_task {
            match t.poll() {
                Poll::Pending => {}
                Poll::Ready(r) => {
                    self.file_task = None;
                    self.file_diff = Some(match r {
                        Ok((d, layout)) => FileDiffState::Ready(Box::new(d), layout),
                        Err(e) => FileDiffState::Error(e.to_string()),
                    });
                }
                Poll::Lost => {
                    self.file_task = None;
                    self.file_diff = Some(FileDiffState::Error("Loading the diff failed".into()));
                }
            }
        }
        if let Some(t) = &self.remote_task {
            match t.poll() {
                Poll::Pending => {}
                Poll::Ready(r) => {
                    self.remote_task = None;
                    match r {
                        Ok(url) => ctx.send(AppCommand::OpenExternal(url)),
                        Err(e) => ctx.send(AppCommand::error(e.to_string())),
                    }
                }
                Poll::Lost => self.remote_task = None,
            }
        }
    }

    fn open_on_remote(&mut self, hash: String) {
        let Some(repo) = &self.repo else { return };
        let top = repo.toplevel.clone();
        self.remote_task = Some(Task::spawn("remote-url", self.egui.clone(), move || {
            let url = ops::web_remote_url(&Git::new(top))?;
            match web_repo(&url) {
                Some(w) => Ok(w.commit_url(&hash)),
                None => Err(GitError::Failed(format!("Can't build a web link for remote {url}"))),
            }
        }));
    }

    // -------------------------------------------------------------- drawing

    fn toolbar(&mut self, ui: &mut egui::Ui, theme: &Theme) {
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            ui.add_space(8.0);
            ui.label(RichText::new(icon::MAGNIFYING_GLASS).color(theme.text_faint.0));
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text(RichText::new("Filter by message, author or hash").color(theme.text_faint.0))
                    .desired_width((ui.available_width() - 220.0).clamp(120.0, 420.0))
                    .background_color(theme.bg.0),
            );
            if r.changed() {
                self.set_filter();
            }
            if !self.filter.is_empty() && icon_button(ui, theme, icon::X, "Clear filter", true).clicked() {
                self.filter.clear();
                self.set_filter();
            }
            let src = self.source();
            let n = self.source_len(src);
            let searching = !self.query.is_empty() && (self.search_due.is_some() || self.search.as_ref().is_some_and(|s| !s.done));
            let text = if self.query.is_empty() {
                format!("{n} commit{}{}", if n == 1 { "" } else { "s" }, if self.complete { "" } else { "+" })
            } else {
                format!("{n} match{}", if n == 1 { "" } else { "es" })
            };
            ui.label(RichText::new(text).size(11.5).color(theme.text_dim.0));
            if searching || self.waiting || self.probe.is_some() && self.commits.is_empty() {
                ui.add(egui::Spinner::new().size(12.0).color(theme.text_dim.0))
                    .on_hover_text(if searching { "Searching the full history…" } else { "Loading…" });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                if icon_button(ui, theme, icon::ARROW_CLOCKWISE, "Reload", self.repo.is_some()).clicked() {
                    self.signature = None;
                    self.start_probe();
                }
            });
        });
        let y = ui.cursor().top();
        ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, theme.border.0));
    }

    fn lane_color(theme: &Theme, lane: u16, head: bool) -> Color32 {
        if head {
            return theme.accent.0;
        }
        const SHADES: [f32; 5] = [0.0, 0.55, 0.25, 0.8, 0.4];
        let t = SHADES[lane as usize % SHADES.len()];
        theme.text_dim.0.lerp_to_gamma(theme.text_faint.0, t)
    }

    fn paint_graph(ui: &egui::Ui, theme: &Theme, row: &GraphRow, rect: Rect, merge: bool) {
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let x = |lane: u16| rect.left() + 8.0 + lane as f32 * LANE_W;
        let (top, cy, bottom) = (rect.top(), rect.center().y, rect.bottom());
        let seg = |from: Pos2, to: Pos2, color: Color32| {
            let stroke = Stroke::new(1.5, color);
            if (from.x - to.x).abs() < 0.5 {
                painter.line_segment([from, to], stroke);
            } else {
                let my = (from.y + to.y) / 2.0;
                let pts = [from, Pos2::new(from.x, my), Pos2::new(to.x, my), to];
                painter.add(CubicBezierShape::from_points_stroke(pts, false, Color32::TRANSPARENT, stroke));
            }
        };
        // Non-head lines first so HEAD's line is drawn on top.
        for pass in [false, true] {
            for e in row.up.iter().filter(|e| e.head == pass) {
                seg(Pos2::new(x(e.from), top), Pos2::new(x(e.to), cy), Self::lane_color(theme, e.lane, e.head));
            }
            for e in row.down.iter().filter(|e| e.head == pass) {
                seg(Pos2::new(x(e.from), cy), Pos2::new(x(e.to), bottom), Self::lane_color(theme, e.lane, e.head));
            }
        }
        let c = Pos2::new(x(row.col), cy);
        let color = Self::lane_color(theme, row.col, row.on_head);
        if merge {
            crate::theme::marker_outline(&painter, c, 8.0, theme.bg.0, Stroke::new(1.5, color));
        } else {
            crate::theme::marker(&painter, c, 7.0, color);
        }
    }

    /// Ref badges; returns the width used.
    fn paint_refs(ui: &egui::Ui, theme: &Theme, refs: &[RefLabel], left: f32, cy: f32, max_w: f32) -> f32 {
        let mut x = left;
        let font = FontId::proportional(10.5);
        for r in refs {
            let room = left + max_w - x;
            if room < 30.0 {
                break;
            }
            let glyph = match r.kind {
                RefKind::Head => icon::CROSSHAIR,
                RefKind::Branch => icon::GIT_BRANCH,
                RefKind::Remote => icon::CLOUD,
                RefKind::Tag => icon::TAG,
            };
            let (text_c, border_c) = if r.current || r.kind == RefKind::Head {
                (theme.text.0, theme.text_dim.0)
            } else {
                (theme.text_dim.0, theme.text_faint.0)
            };
            let label = format!("{glyph} {}", r.name);
            let mut job = egui::text::LayoutJob::simple_singleline(label, font.clone(), text_c);
            job.wrap = egui::text::TextWrapping::truncate_at_width((room - 10.0).min(160.0));
            let galley = ui.painter().layout_job(job);
            let size = Vec2::new(galley.size().x + 10.0, 16.0);
            let rect = Rect::from_min_size(Pos2::new(x, cy - size.y / 2.0), size);
            ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, border_c), egui::StrokeKind::Inside);
            ui.painter().galley(Pos2::new(x + 5.0, cy - galley.size().y / 2.0), galley, text_c);
            x += size.x + 4.0;
        }
        x - left
    }

    /// Draw the commit list. Returns the index one past the last visible row.
    fn list(&self, ui: &mut egui::Ui, theme: &Theme, active: bool, actions: &mut Vec<Action>) -> usize {
        let src = self.source();
        let total = self.source_len(src);
        if total == 0 {
            let msg = match (&self.status, self.query.is_empty()) {
                (_, false) if self.search.as_ref().is_some_and(|s| s.done) || self.complete => "No matching commits",
                (_, false) => "Searching…",
                (Status::Ready, true) => "No commits yet",
                _ => "Loading history…",
            };
            widgets::empty_state(ui, theme, "", msg);
            return 0;
        }
        let sel_index = self.selected.as_ref().and_then(|h| match src {
            Source::All => self.by_hash.get(h).copied(),
            _ => (0..total).find(|&i| self.source_commit(src, i).is_some_and(|(c, _)| &c.hash == h)),
        });
        // Keyboard navigation.
        if active && !ui.ctx().egui_wants_keyboard_input() {
            let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
            let next = match (sel_index, up, down) {
                (Some(i), true, _) if i > 0 => Some(i - 1),
                (Some(i), _, true) if i + 1 < total => Some(i + 1),
                (None, _, true) => Some(0),
                _ => None,
            };
            if let Some(n) = next {
                if let Some((c, _)) = self.source_commit(src, n) {
                    actions.push(Action::Select(c.hash.clone()));
                    actions.push(Action::ScrollToSelected);
                }
            }
        }
        let graph_on = matches!(src, Source::All);
        let graph_w = if graph_on { 8.0 + self.max_lanes.min(MAX_GRAPH_LANES) as f32 * LANE_W + 4.0 } else { 10.0 };
        let now = now_secs();
        let scroll = egui::ScrollArea::vertical().id_salt("git-history-list").auto_shrink([false, false]);
        let mut last_visible = 0;
        crate::theme::scroll_viewport(ui, scroll, |ui, vp| {
            ui.set_min_height(total as f32 * ROW_H);
            let origin = ui.max_rect().min;
            let width = ui.max_rect().width();
            let first = (vp.min.y / ROW_H).floor().max(0.0) as usize;
            let last = ((vp.max.y / ROW_H).ceil() as usize + 1).min(total);
            last_visible = last;
            if self.scroll_to_selected {
                if let Some(i) = sel_index {
                    let r = Rect::from_min_size(Pos2::new(origin.x, origin.y + i as f32 * ROW_H), Vec2::new(width, ROW_H));
                    ui.scroll_to_rect(r, None);
                }
            }
            let show_author = width > 560.0;
            let show_date = width > 420.0;
            let (hash_w, date_w, author_w) = (70.0, if show_date { 110.0 } else { 0.0 }, if show_author { 140.0 } else { 0.0 });
            for i in first..last {
                let Some((c, grow)) = self.source_commit(src, i) else { continue };
                let rect = Rect::from_min_size(Pos2::new(origin.x, origin.y + i as f32 * ROW_H), Vec2::new(width, ROW_H));
                let resp = ui.interact(rect, ui.scope_id().with(("commit", i)), Sense::click());
                let selected = self.selected.as_deref() == Some(c.hash.as_str());
                if selected {
                    ui.painter().rect_filled(rect, 0.0, theme.surface_active.0);
                } else if ui.rect_contains_pointer(rect) {
                    ui.painter().rect_filled(rect, 0.0, theme.surface.0);
                }
                let cy = rect.center().y;
                let graph_rect = Rect::from_min_size(rect.min, Vec2::new(graph_w, ROW_H));
                match grow {
                    Some(g) => Self::paint_graph(ui, theme, g, graph_rect, c.is_merge()),
                    None => {
                        crate::theme::marker(ui.painter(), Pos2::new(rect.left() + 8.0, cy), 5.0, theme.text_faint.0);
                    }
                }
                let right = rect.right() - 8.0;
                let hash_x = right - hash_w;
                let date_x = hash_x - date_w;
                let author_x = date_x - author_w;
                let mut x = rect.left() + graph_w + 4.0;
                let subj_room = author_x - x - 12.0;
                if !c.refs.is_empty() {
                    x += Self::paint_refs(ui, theme, &c.refs, x, cy, subj_room * 0.5);
                }
                let font = FontId::proportional(12.5);
                paint_text_clipped(ui, Pos2::new(x, cy), &c.subject, font, theme.text.0, author_x - x - 12.0);
                if show_author {
                    paint_text_clipped(ui, Pos2::new(author_x, cy), &c.author, FontId::proportional(12.0), theme.text_dim.0, author_w - 10.0);
                }
                if show_date {
                    paint_text_clipped(ui, Pos2::new(date_x, cy), &relative_time(now, c.time), FontId::proportional(12.0), theme.text_dim.0, date_w - 10.0);
                }
                paint_text_clipped(ui, Pos2::new(hash_x, cy), short_hash(&c.hash), FontId::monospace(11.5), theme.text_faint.0, hash_w);
                if resp.clicked() {
                    actions.push(Action::Select(c.hash.clone()));
                }
                let hash = c.hash.clone();
                resp.context_menu(|ui| {
                    if ui.button("Copy Hash").clicked() {
                        ui.ctx().copy_text(hash.clone());
                        ui.close();
                    }
                    if ui.button("Open on Remote").clicked() {
                        actions.push(Action::OpenRemote(hash.clone()));
                        ui.close();
                    }
                });
            }
        });
        last_visible
    }

    /// Ask the stream for the next page when the end of the (unfiltered)
    /// list comes into view. While filtering, the server-side search covers
    /// commits that aren't loaded yet.
    fn maybe_load_more(&mut self, last_visible: usize) {
        if self.complete || self.waiting || !self.query.is_empty() {
            return;
        }
        if last_visible + PREFETCH_ROWS >= self.commits.len() {
            if let Some(s) = &self.stream {
                s.request_more();
                self.waiting = true;
            }
        }
    }

    fn details_ui(&self, ui: &mut egui::Ui, ctx: &Ctx, actions: &mut Vec<Action>) {
        let theme = ctx.theme;
        let Some(details) = &self.details else { return };
        let d = match details {
            DetailsState::Loading => {
                widgets::empty_state(ui, theme, "", "Loading commit…");
                return;
            }
            DetailsState::Error(e) => {
                widgets::empty_state(ui, theme, icon::WARNING, e);
                return;
            }
            DetailsState::Ready(d) => d,
        };
        let full = ui.available_rect_before_wrap();
        let left_w = (full.width() * 0.42).clamp(220.0, 520.0).min(full.width());
        let left = Rect::from_min_size(full.min, Vec2::new(left_w, full.height()));
        let right = Rect::from_min_max(Pos2::new(left.right() + 1.0, full.top()), full.max);
        ui.painter().vline(left.right() + 0.5, full.y_range(), Stroke::new(1.0, theme.border.0));

        let mut lui = ui.new_child(UiBuilder::new().max_rect(left.shrink2(Vec2::new(10.0, 6.0))).id_salt("commit-meta"));
        crate::theme::scroll(&mut lui, egui::ScrollArea::vertical().id_salt("commit-meta-scroll").auto_shrink([false, false]), |ui| {
            let (subject, body) = d.message.split_once('\n').unwrap_or((&d.message, ""));
            ui.add(egui::Label::new(RichText::new(subject).strong().color(theme.text.0)).wrap());
            let body = body.trim();
            if !body.is_empty() {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(body).color(theme.text_dim.0)).wrap());
            }
            ui.add_space(8.0);
            let meta = |ui: &mut egui::Ui, k: &str, v: String| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(k).size(11.5).color(theme.text_faint.0));
                    ui.add(egui::Label::new(RichText::new(v).size(11.5).color(theme.text_dim.0)).wrap());
                });
            };
            meta(ui, "Author", format!("{} <{}>", d.author, d.email));
            meta(ui, "Date", d.author_date.clone());
            if d.committer != d.author || d.committer_email != d.email {
                meta(ui, "Committer", format!("{} <{}>", d.committer, d.committer_email));
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Commit").size(11.5).color(theme.text_faint.0));
                ui.label(RichText::new(short_hash(&d.hash)).monospace().size(11.5).color(theme.text_dim.0)).on_hover_text(&d.hash);
                if icon_button(ui, theme, icon::COPY, "Copy hash", true).clicked() {
                    ui.ctx().copy_text(d.hash.clone());
                    actions.push(Action::Cmd(AppCommand::info("Commit hash copied")));
                }
                if icon_button(ui, theme, icon::ARROW_SQUARE_OUT, "Open on remote", self.remote_task.is_none()).clicked() {
                    actions.push(Action::OpenRemote(d.hash.clone()));
                }
            });
            if !d.parents.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(if d.parents.len() > 1 { "Parents" } else { "Parent" }).size(11.5).color(theme.text_faint.0));
                    for p in &d.parents {
                        let r = ui.add(egui::Label::new(RichText::new(short_hash(p)).monospace().size(11.5).color(theme.text.0)).sense(Sense::click()));
                        if r.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if r.on_hover_text("Go to parent").clicked() {
                            actions.push(Action::Select(p.clone()));
                        }
                    }
                });
            }
            ui.add_space(10.0);
            ui.label(RichText::new(format!("{} CHANGED FILE{}", d.files.len(), if d.files.len() == 1 { "" } else { "S" })).size(11.0).color(theme.text_dim.0));
            ui.add_space(2.0);
            for (i, f) in d.files.iter().enumerate() {
                file_row(ui, theme, f, self.selected_file == Some(i), || actions.push(Action::SelectFile(i)));
            }
        });

        let mut rui = ui.new_child(UiBuilder::new().max_rect(right).id_salt("commit-file-diff"));
        rui.set_clip_rect(right.intersect(ui.clip_rect()));
        match &self.file_diff {
            None => widgets::empty_state(&mut rui, theme, icon::GIT_DIFF, "Select a file to see its changes"),
            Some(FileDiffState::Loading) => widgets::empty_state(&mut rui, theme, "", "Loading diff…"),
            Some(FileDiffState::Error(e)) => widgets::empty_state(&mut rui, theme, icon::WARNING, e),
            Some(FileDiffState::Ready(diff, layout)) => {
                if diff.binary {
                    widgets::empty_state(&mut rui, theme, icon::FILE, "Binary file: no text diff to show");
                } else if layout.is_empty() {
                    let msg = match diff.mode_change() {
                        Some((a, b)) => format!("File mode changed {a} {ARROW} {b}"),
                        None if diff.renamed => "Renamed without changes".into(),
                        None => "No textual changes".into(),
                    };
                    widgets::empty_state(&mut rui, theme, icon::FILE, &msg);
                } else {
                    let font = ctx.settings.editor.font_size.clamp(8.0, 32.0) - 1.0;
                    let salt = (self.selected.clone(), self.selected_file);
                    let opts = DiffOptions { font_size: font, actions: &[], enabled: false };
                    show_diff(&mut rui, theme, &opts, diff, layout, salt);
                }
            }
        }
        ui.allocate_rect(full, Sense::hover());
    }

    fn apply(&mut self, actions: Vec<Action>, ctx: &mut Ctx) {
        for a in actions {
            match a {
                Action::Select(h) => {
                    let known = self.by_hash.contains_key(&h)
                        || self.search.as_ref().is_some_and(|s| s.hits.iter().any(|c| c.hash == h));
                    if known && self.query.is_empty() {
                        self.scroll_to_selected = true;
                    }
                    self.select(h);
                }
                Action::ScrollToSelected => self.scroll_to_selected = true,
                Action::SelectFile(i) => self.select_file(i),
                Action::OpenRemote(h) => self.open_on_remote(h),
                Action::Cmd(c) => ctx.send(c),
            }
        }
    }
}

/// A changed-file row in the details list.
fn file_row(ui: &mut egui::Ui, theme: &Theme, f: &ChangedFile, selected: bool, on_click: impl FnOnce()) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::click());
    if selected {
        ui.painter().rect_filled(rect, 3.0, theme.surface_active.0);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, theme.surface.0);
    }
    let cy = rect.center().y;
    ui.painter().text(Pos2::new(rect.left() + 8.0, cy), egui::Align2::CENTER_CENTER, f.letter.to_string(), FontId::monospace(11.5), status_color(theme, f.letter));
    let (name, dir) = widgets::split_path(&f.path);
    let label = match &f.orig_path {
        Some(o) => format!("{o} {ARROW} {name}"),
        None => name.to_string(),
    };
    let x = rect.left() + 20.0;
    let w = paint_text_clipped(ui, Pos2::new(x, cy), &label, FontId::proportional(12.0), theme.text.0, rect.width() - 24.0);
    if !dir.is_empty() && w + 40.0 < rect.width() - 24.0 {
        paint_text_clipped(ui, Pos2::new(x + w + 6.0, cy), dir, FontId::proportional(11.0), theme.text_faint.0, rect.width() - 30.0 - w);
    }
    if resp.on_hover_text(&f.path).clicked() {
        on_click();
    }
}

impl PaneView for GitHistoryView {
    fn title(&self) -> String {
        "History".into()
    }

    fn icon(&self) -> &'static str {
        icon::TREE_STRUCTURE
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, active: bool) -> bool {
        if self.egui.is_none() {
            self.egui = Some(ui.ctx().clone());
        }
        if self.root != ctx.root {
            // The workspace root changed: show that repository's history.
            let (egui, split) = (self.egui.take(), self.split);
            *self = GitHistoryView::new(ctx.root);
            self.egui = egui;
            self.split = split;
        }
        self.poll_probe();
        self.poll_stream();
        self.poll_search();
        self.poll_details(ctx);
        let due = self.last_probe.is_none_or(|t| t.elapsed() >= SIGNATURE_INTERVAL);
        if due && self.probe.is_none() {
            self.start_probe();
        }
        ui.ctx().request_repaint_after(SIGNATURE_INTERVAL);

        let theme = ctx.theme;
        match &self.status {
            Status::NotRepo => {
                widgets::empty_state(ui, theme, icon::GIT_BRANCH, "Not a git repository");
                return false;
            }
            Status::Error(e) if self.commits.is_empty() => {
                let e = e.clone();
                widgets::empty_state(ui, theme, icon::WARNING, &e);
                return false;
            }
            _ => {}
        }
        self.toolbar(ui, theme);

        let mut actions = Vec::new();
        let full = ui.available_rect_before_wrap();
        let has_details = self.details.is_some();
        let list_h = if has_details { (full.height() * self.split).clamp(60.0, (full.height() - 80.0).max(60.0)) } else { full.height() };
        let list_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), list_h));
        let mut list_ui = ui.new_child(UiBuilder::new().max_rect(list_rect).id_salt("history-list"));
        list_ui.set_clip_rect(list_rect.intersect(ui.clip_rect()));
        let last_visible = self.list(&mut list_ui, theme, active, &mut actions);
        self.scroll_to_selected = false;
        self.maybe_load_more(last_visible);

        if has_details {
            // Draggable divider.
            let div = Rect::from_min_size(Pos2::new(full.left(), list_rect.bottom() - 3.0), Vec2::new(full.width(), 6.0));
            let resp = ui.interact(div, ui.scope_id().with("history-split"), Sense::drag());
            let hot = resp.hovered() || resp.dragged();
            if hot {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    self.split = ((p.y - full.top()) / full.height().max(1.0)).clamp(0.15, 0.85);
                }
            }
            ui.painter().hline(full.x_range(), list_rect.bottom() + 0.5, Stroke::new(1.0, if hot { theme.text_dim.0 } else { theme.border.0 }));
            let drect = Rect::from_min_max(Pos2::new(full.left(), list_rect.bottom() + 1.0), full.max);
            let mut dui = ui.new_child(UiBuilder::new().max_rect(drect).id_salt("history-details"));
            dui.set_clip_rect(drect.intersect(ui.clip_rect()));
            self.details_ui(&mut dui, ctx, &mut actions);
        }
        ui.allocate_rect(full, Sense::hover());
        let interacted = !actions.is_empty();
        self.apply(actions, ctx);
        interacted
    }

    fn state(&self) -> Option<PaneState> {
        Some(PaneState::GitHistory)
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::*;

    fn pump(v: &mut GitHistoryView, until: impl Fn(&GitHistoryView) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !until(v) {
            assert!(Instant::now() < deadline, "timeout");
            v.poll_probe();
            v.poll_stream();
            v.poll_search();
            if v.probe.is_none() && v.repo.is_none() && !matches!(v.status, Status::NotRepo) {
                v.start_probe();
            }
            // Emulate scrolling to the end.
            if !v.complete && !v.waiting {
                if let Some(s) = &v.stream {
                    s.request_more();
                    v.waiting = true;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn loads_pages_filters_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        // Enough commits for more than two pages, using fast plumbing.
        let mut parent: Option<String> = None;
        let tree = stdout(&g, &["write-tree"]).trim().to_string();
        for i in 0..(CHUNK * 2 + 17) {
            let mut args = vec!["commit-tree".to_string(), tree.clone(), "-m".into(), format!("change number {i}")];
            if let Some(p) = &parent {
                args.extend(["-p".to_string(), p.clone()]);
            }
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            parent = Some(stdout(&g, &args).trim().to_string());
        }
        g.run(["update-ref", "refs/heads/main", parent.as_deref().unwrap()]).unwrap();

        let mut v = GitHistoryView::new(root);
        pump(&mut v, |v| v.complete);
        assert_eq!(v.commits.len(), CHUNK * 2 + 17);
        assert_eq!(v.rows.len(), v.commits.len());
        assert_eq!(v.commits[0].subject, format!("change number {}", CHUNK * 2 + 16));
        assert!(v.rows.iter().all(|r| r.col == 0));
        assert!(v.rows[0].on_head);

        v.filter = "NUMBER 12".into();
        v.set_filter();
        // 12, 120..129
        assert_eq!(v.filtered.len(), 11);
        assert!(matches!(v.source(), Source::Filtered(_)));
        v.filter.clear();
        v.set_filter();
        assert!(matches!(v.source(), Source::All));

        // A new commit changes the signature → reload replaces the list.
        write(root, "f.txt", "x\n");
        commit_all(&g, "latest");
        v.start_probe();
        pump(&mut v, |v| v.complete && !v.reset_pending && v.commits.first().is_some_and(|c| c.subject == "latest"));
        assert_eq!(v.commits.len(), CHUNK * 2 + 18);
    }

    #[test]
    fn server_side_search_finds_unloaded_commits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        let tree = stdout(&g, &["write-tree"]).trim().to_string();
        let mut parent: Option<String> = None;
        for i in 0..(CHUNK + 50) {
            let msg = if i == 3 { "needle in haystack".to_string() } else { format!("c{i}") };
            let mut args = vec!["commit-tree".to_string(), tree.clone(), "-m".into(), msg];
            if let Some(p) = &parent {
                args.extend(["-p".to_string(), p.clone()]);
            }
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            parent = Some(stdout(&g, &args).trim().to_string());
        }
        g.run(["update-ref", "refs/heads/main", parent.as_deref().unwrap()]).unwrap();

        let mut v = GitHistoryView::new(root);
        // Only the first page.
        let deadline = Instant::now() + Duration::from_secs(20);
        while v.commits.is_empty() {
            assert!(Instant::now() < deadline);
            v.poll_probe();
            v.poll_stream();
            if v.probe.is_none() && v.repo.is_none() {
                v.start_probe();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(v.commits.len(), CHUNK);
        v.filter = "needle".into();
        v.set_filter();
        assert!(v.filtered.is_empty());
        v.search_due = Some(Instant::now());
        let deadline = Instant::now() + Duration::from_secs(20);
        while !v.search.as_ref().is_some_and(|s| s.done) {
            assert!(Instant::now() < deadline);
            v.poll_search();
            std::thread::sleep(Duration::from_millis(5));
        }
        match v.source() {
            Source::Search(hits) => {
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].subject, "needle in haystack");
            }
            _ => panic!("expected search results"),
        }
    }

    #[test]
    fn not_a_repo() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = GitHistoryView::new(dir.path());
        v.start_probe();
        pump(&mut v, |v| matches!(v.status, Status::NotRepo));
    }
}
