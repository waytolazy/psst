//! [`LspManager`]: documents, server lifecycles and request bookkeeping.
//!
//! Everything here runs on the UI thread and never blocks: processes are
//! started, stopped and talked to through `client::Connection`, whose
//! threads do the waiting.

use super::client::{Connection, Event, LaunchSpec, Outgoing, Process, SpawnError, Waker};
use super::convert::{language_id, units_to_col, DocText, Encoding, WirePos};
use super::protocol::{self, ProgressEvent, ServerCapabilities};
use super::response::{self, WireLocation};
use super::transport::{self, Incoming, RpcError};
use super::types::{Diagnostic, LspResponse, Pos};
use super::uri::{path_key, path_to_uri, uri_to_path};
use crate::settings::{LspServerConfig, LspSettings};
use crossbeam_channel::{unbounded, Receiver, Sender};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A crashed server is restarted at most this often per [`RESTART_WINDOW`].
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Pause before the first restart; quadrupled for each further one.
const RESTART_DELAY: Duration = Duration::from_secs(1);
/// How long to wait before looking again for a server that was not found.
const RETRY_MISSING_AFTER: Duration = Duration::from_secs(10);
/// How long an error message from a server stays in the status line.
const NOTICE_TTL: Duration = Duration::from_secs(12);
/// Messages handled per `poll`, so a chatty server cannot stall a frame.
const MAX_EVENTS_PER_POLL: usize = 512;
/// Responses kept per document if the editor never collects them.
const MAX_QUEUED_RESPONSES: usize = 64;
/// Files (not open in the editor) whose diagnostics are remembered per server.
const MAX_UNOPENED_DIAGNOSTICS: usize = 4096;
/// Progress reports tracked per server.
const MAX_PROGRESS: usize = 32;
/// Longest status line, in chars.
const MAX_STATUS_CHARS: usize = 72;
/// How long `Drop` waits for servers to exit by themselves before killing.
const DROP_GRACE: Duration = Duration::from_millis(400);

type Launcher = Box<dyn FnMut(LaunchSpec, Waker) -> Connection + Send>;

/// The kinds of request the editor can make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestKind {
    Completion,
    Hover,
    Definition,
    Formatting,
}

impl RequestKind {
    const ALL: [RequestKind; 4] = [
        RequestKind::Completion,
        RequestKind::Hover,
        RequestKind::Definition,
        RequestKind::Formatting,
    ];

    fn index(self) -> usize {
        self as usize
    }

    fn method(self) -> &'static str {
        match self {
            RequestKind::Completion => "textDocument/completion",
            RequestKind::Hover => "textDocument/hover",
            RequestKind::Definition => "textDocument/definition",
            RequestKind::Formatting => "textDocument/formatting",
        }
    }

    /// The "nothing" answer, delivered when a request cannot be served.
    fn empty(self) -> LspResponse {
        match self {
            RequestKind::Completion => LspResponse::Completion(Vec::new()),
            RequestKind::Hover => LspResponse::Hover(String::new()),
            RequestKind::Definition => LspResponse::Definition(Vec::new()),
            RequestKind::Formatting => LspResponse::Formatting(Vec::new()),
        }
    }

    fn supported_by(self, caps: &ServerCapabilities) -> bool {
        match self {
            RequestKind::Completion => caps.completion,
            RequestKind::Hover => caps.hover,
            RequestKind::Definition => caps.definition,
            RequestKind::Formatting => caps.formatting,
        }
    }

    /// Whether an answer computed for older text is useless (or, for
    /// formatting, harmful) once the document has changed. A definition is
    /// still worth jumping to.
    fn stale_after_edit(self) -> bool {
        !matches!(self, RequestKind::Definition)
    }
}

/// A request awaiting its response.
struct Pending {
    path: PathBuf,
    kind: RequestKind,
}

/// An open document.
struct Document {
    uri: Arc<str>,
    /// Normalised path, for matching URIs a server spells differently.
    key: String,
    /// Lower-case file extension.
    extension: String,
    text: DocText,
    version: i32,
    /// Workspace root this document was last used under.
    root: PathBuf,
    /// Position in the order documents were opened.
    seq: u64,
    /// Id of the server handling it, if any.
    server: Option<u64>,
    /// The server has been sent the document (so it is initialised).
    synced: bool,
    /// Saved while the server was still starting.
    save_pending: bool,
    diagnostics: Vec<Diagnostic>,
    /// Diagnostics as published, to hand back to the server record on close.
    published: Option<Value>,
    /// Id of the newest unanswered request of each kind.
    latest: [Option<i64>; RequestKind::ALL.len()],
    /// Counts definition requests, to drop late results of older ones.
    definition_epoch: u64,
    responses: VecDeque<LspResponse>,
}

impl Document {
    fn push_response(&mut self, response: LspResponse) {
        if self.responses.len() >= MAX_QUEUED_RESPONSES {
            self.responses.pop_front();
        }
        self.responses.push_back(response);
    }

    /// Forget the server: its diagnostics go, and whoever waits for one of
    /// its answers gets an empty one.
    fn detach(&mut self) {
        self.server = None;
        self.synced = false;
        self.save_pending = false;
        self.diagnostics.clear();
        self.published = None;
        for kind in RequestKind::ALL {
            if self.latest[kind.index()].take().is_some() {
                self.push_response(kind.empty());
            }
        }
    }
}

/// Why a server is not running.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Failure {
    NotInstalled,
    Spawn(String),
    /// Exited on its own, or failed to initialise.
    Crashed {
        detail: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// The process is launching or `initialize` is in flight.
    Starting,
    Ready,
    Failed(Failure),
}

/// Work the server reports via `$/progress`.
struct Progress {
    token: String,
    title: String,
    message: Option<String>,
    percentage: Option<u32>,
}

/// Limits restarts of a crashing server: at most [`MAX_RESTARTS`] per
/// [`RESTART_WINDOW`], with a growing pause before each.
#[derive(Default)]
struct RestartPolicy {
    restarts: VecDeque<Instant>,
}

impl RestartPolicy {
    /// Whether a server that stopped at `stopped` may be restarted at `now`.
    /// A granted restart is recorded.
    fn try_restart(&mut self, stopped: Instant, now: Instant) -> bool {
        while self
            .restarts
            .front()
            .is_some_and(|&t| now.duration_since(t) >= RESTART_WINDOW)
        {
            self.restarts.pop_front();
        }
        let recent = self.restarts.len();
        if recent >= MAX_RESTARTS {
            return false;
        }
        let delay = RESTART_DELAY * 4u32.pow(recent as u32);
        if now.duration_since(stopped) < delay {
            return false;
        }
        self.restarts.push_back(now);
        true
    }
}

/// One language server (running or not) for one server configuration.
struct Server {
    id: u64,
    config: LspServerConfig,
    /// Name shown in the status bar.
    name: String,
    phase: Phase,
    conn: Option<Connection>,
    caps: ServerCapabilities,
    /// Workspace folders announced to this server.
    folders: Value,
    next_request_id: i64,
    initialize_id: i64,
    pending: HashMap<i64, Pending>,
    progress: Vec<Progress>,
    /// Latest error the server asked to show, and when.
    notice: Option<(Instant, String)>,
    /// Diagnostics published for files that are not open, by path key.
    unopened: HashMap<String, Value>,
    restarts: RestartPolicy,
    /// When the server last failed.
    stopped_at: Instant,
}

impl Server {
    fn new(id: u64, config: LspServerConfig, now: Instant) -> Self {
        Self {
            id,
            name: display_name(&config),
            config,
            phase: Phase::Starting,
            conn: None,
            caps: ServerCapabilities::default(),
            folders: Value::Null,
            next_request_id: 1,
            initialize_id: 0,
            pending: HashMap::new(),
            progress: Vec::new(),
            notice: None,
            unopened: HashMap::new(),
            restarts: RestartPolicy::default(),
            stopped_at: now,
        }
    }

    fn next_id(&mut self) -> i64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }

    fn send(&self, message: Outgoing) {
        if let Some(conn) = &self.conn {
            conn.send(message);
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(Outgoing::Message(transport::notification(method, params)));
    }

    /// Give up on request `id` and tell the server not to bother.
    fn cancel(&mut self, id: i64) {
        self.pending.remove(&id);
        self.notify("$/cancelRequest", json!({ "id": id }));
    }

    /// Drop everything that belonged to the session that just ended.
    fn end_session(&mut self) -> Option<Connection> {
        self.caps = ServerCapabilities::default();
        self.pending.clear();
        self.progress.clear();
        self.notice = None;
        self.unopened.clear();
        self.conn.take()
    }

    fn remember_unopened(&mut self, key: String, diagnostics: Value) {
        let has_items = diagnostics
            .as_array()
            .is_some_and(|items| !items.is_empty());
        if !has_items {
            self.unopened.remove(&key);
        } else if self.unopened.len() < MAX_UNOPENED_DIAGNOSTICS || self.unopened.contains_key(&key)
        {
            self.unopened.insert(key, diagnostics);
        }
    }

    fn on_progress(&mut self, token: String, event: ProgressEvent) {
        match event {
            ProgressEvent::Begin {
                title,
                message,
                percentage,
            } => {
                self.progress.retain(|p| p.token != token);
                if self.progress.len() >= MAX_PROGRESS {
                    self.progress.remove(0);
                }
                self.progress.push(Progress {
                    token,
                    title,
                    message,
                    percentage,
                });
            }
            ProgressEvent::Report {
                message,
                percentage,
            } => {
                if let Some(progress) = self.progress.iter_mut().find(|p| p.token == token) {
                    if message.is_some() {
                        progress.message = message;
                    }
                    if percentage.is_some() {
                        progress.percentage = percentage;
                    }
                }
            }
            ProgressEvent::End => self.progress.retain(|p| p.token != token),
        }
    }

    fn status(&self, now: Instant) -> String {
        let name = &self.name;
        let line = match &self.phase {
            Phase::Starting => format!("{name}: starting…"),
            Phase::Failed(Failure::NotInstalled) => format!("{name}: not installed"),
            Phase::Failed(Failure::Spawn(error)) => format!("{name}: failed to start ({error})"),
            Phase::Failed(Failure::Crashed {
                detail: Some(detail),
            }) => format!("{name}: crashed ({detail})"),
            Phase::Failed(Failure::Crashed { detail: None }) => format!("{name}: crashed"),
            Phase::Ready => {
                let notice = self
                    .notice
                    .as_ref()
                    .filter(|(at, _)| now.duration_since(*at) < NOTICE_TTL);
                match (notice, self.progress.last()) {
                    (Some((_, text)), _) => format!("{name}: {text}"),
                    (None, Some(progress)) => {
                        let detail = match (progress.percentage, &progress.message) {
                            (Some(percentage), _) => format!("{percentage}%"),
                            (None, Some(message)) => message.clone(),
                            (None, None) => String::new(),
                        };
                        let work: Vec<&str> = [progress.title.as_str(), detail.as_str()]
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect();
                        format!("{name}: {}", work.join(" "))
                    }
                    // U+2713 is not in the app's fonts; the icon font has a check.
                    (None, None) => format!("{name} {}", egui_phosphor::regular::CHECK),
                }
            }
        };
        truncate(&line, MAX_STATUS_CHARS)
    }
}

/// First line of `text`, cut to `max_chars` with an ellipsis.
fn truncate(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let mut cut: String = line.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The command's file name without a Windows executable suffix.
fn display_name(config: &LspServerConfig) -> String {
    let command = config.command.trim();
    let file = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let lower = file.to_ascii_lowercase();
    let stem = [".exe", ".cmd", ".bat"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        // The suffix is ASCII, so this cuts on a char boundary.
        .map_or(file, |suffix| &file[..file.len() - suffix.len()]);
    if stem.is_empty() {
        config.language.clone()
    } else {
        stem.to_string()
    }
}

fn extension_of(path: &Path) -> Option<String> {
    Some(path.extension()?.to_str()?.to_ascii_lowercase())
}

fn handles(config: &LspServerConfig, extension: &str) -> bool {
    config.extensions.iter().any(|e| {
        e.trim()
            .trim_start_matches('.')
            .eq_ignore_ascii_case(extension)
    })
}

/// The enabled server configuration responsible for `path`.
fn config_for<'a>(configs: &'a [LspServerConfig], path: &Path) -> Option<&'a LspServerConfig> {
    let extension = extension_of(path)?;
    configs
        .iter()
        .find(|c| c.enabled && !c.command.trim().is_empty() && handles(c, &extension))
}

/// Where a URI sent by a server points.
enum UriTarget {
    /// An open document, by the path the editor knows it under.
    Open(PathBuf),
    /// A file that is not open.
    Closed { path: PathBuf, key: String },
    /// Not a local file.
    Unknown,
}

fn locate(docs: &HashMap<PathBuf, Document>, uri: &str) -> UriTarget {
    if let Some((path, _)) = docs.iter().find(|(_, d)| &*d.uri == uri) {
        return UriTarget::Open(path.clone());
    }
    // Servers may encode or capitalise the URI differently than we did.
    let Some(path) = uri_to_path(uri) else {
        return UriTarget::Unknown;
    };
    let key = path_key(&path);
    match docs.iter().find(|(_, d)| d.key == key) {
        Some((open, _)) => UriTarget::Open(open.clone()),
        None => UriTarget::Closed { path, key },
    }
}

/// Send `doc` to `server`, which must be initialised.
fn open_on_server(server: &mut Server, doc: &mut Document) {
    doc.synced = true;
    if server.caps.open_close {
        server.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": &*doc.uri,
                    "languageId": language_id(&doc.extension, &server.config.language),
                    "version": doc.version,
                    "text": doc.text.as_str(),
                }
            }),
        );
    }
    // Diagnostics the server published before the file was opened.
    if let Some(published) = server.unopened.remove(&doc.key) {
        doc.diagnostics = response::diagnostics(&published, &doc.text, server.caps.encoding);
        doc.published = Some(published);
    }
    if std::mem::take(&mut doc.save_pending) {
        send_did_save(server, doc);
    }
}

fn send_did_save(server: &Server, doc: &Document) {
    let Some(include_text) = server.caps.save else {
        return;
    };
    let mut params = json!({ "textDocument": { "uri": &*doc.uri } });
    if include_text {
        params["text"] = Value::from(doc.text.as_str());
    }
    server.notify("textDocument/didSave", params);
}

/// A definition target whose column may still need the file's text.
enum DefinitionTarget {
    Resolved(PathBuf, Pos),
    /// Not open in the editor: the line has to be read from disk to convert
    /// the server's code-unit offset into a char column.
    OnDisk(PathBuf, WirePos),
}

/// Definition results converted on a background thread.
struct ResolvedDefinition {
    path: PathBuf,
    epoch: u64,
    locations: Vec<(PathBuf, Pos)>,
}

/// Read line `line` (0-based, without terminator) of the file at `path`.
fn read_line(path: &Path, line: u32) -> Option<String> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    for _ in 0..line {
        if reader.skip_until(b'\n').ok()? == 0 {
            return None;
        }
    }
    let mut bytes = Vec::new();
    reader.read_until(b'\n', &mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(text.trim_end_matches(['\r', '\n']).to_string())
}

/// Turn targets into final locations, reading files where that is needed
/// (so: not on the UI thread, unless every target is already resolved).
fn finish_targets(targets: Vec<DefinitionTarget>, encoding: Encoding) -> Vec<(PathBuf, Pos)> {
    targets
        .into_iter()
        .map(|target| match target {
            DefinitionTarget::Resolved(path, pos) => (path, pos),
            DefinitionTarget::OnDisk(path, wire) => {
                // If the file cannot be read the raw offset is the best guess
                // (and exact for ASCII lines).
                let col = read_line(&path, wire.line).map_or(wire.character, |line| {
                    units_to_col(&line, wire.character, encoding)
                });
                (
                    path,
                    Pos {
                        line: wire.line,
                        col,
                    },
                )
            }
        })
        .collect()
}

/// The LSP client: owns the language servers and mirrors the open documents
/// to them.
///
/// The app calls [`configure`](Self::configure) on startup and whenever the
/// settings or the workspace root change, and [`poll`](Self::poll) once per
/// frame. The editor reports documents with `did_*`, asks with `request_*`
/// and collects answers with [`take_responses`](Self::take_responses).
///
/// Nothing here blocks: servers are started lazily in the background when a
/// document they handle is opened (one per configured server per workspace
/// root), and all waiting happens on other threads.
pub struct LspManager {
    enabled: bool,
    configs: Vec<LspServerConfig>,
    root: PathBuf,
    servers: Vec<Server>,
    docs: HashMap<PathBuf, Document>,
    next_server_id: u64,
    next_doc_seq: u64,
    launcher: Launcher,
    waker: Waker,
    /// Processes being shut down in the background, kept so `Drop` can make
    /// sure none of them outlives the app.
    stopping: Vec<Arc<Process>>,
    /// Commands already reported as missing in the log.
    reported_missing: HashSet<String>,
    resolved_tx: Sender<ResolvedDefinition>,
    resolved_rx: Receiver<ResolvedDefinition>,
    /// Lets tests move the clock forward.
    #[cfg(test)]
    clock_skew: Duration,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self::with_launcher(Box::new(Connection::spawn))
    }

    fn with_launcher(launcher: Launcher) -> Self {
        let (resolved_tx, resolved_rx) = unbounded();
        Self {
            enabled: false,
            configs: Vec::new(),
            root: PathBuf::new(),
            servers: Vec::new(),
            docs: HashMap::new(),
            next_server_id: 1,
            next_doc_seq: 0,
            launcher,
            waker: Waker::default(),
            stopping: Vec::new(),
            reported_missing: HashSet::new(),
            resolved_tx,
            resolved_rx,
            #[cfg(test)]
            clock_skew: Duration::ZERO,
        }
    }

    #[cfg(not(test))]
    fn now(&self) -> Instant {
        Instant::now()
    }

    #[cfg(test)]
    fn now(&self) -> Instant {
        Instant::now() + self.clock_skew
    }

    /// Register a callback that makes the UI run another frame. It is called
    /// from background threads whenever something arrived for
    /// [`poll`](Self::poll), e.g. `move || egui_ctx.request_repaint()`.
    /// Without it, results only show up on the next frame that happens
    /// anyway.
    pub fn set_waker(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.waker.set(wake);
    }

    /// Apply settings (start/stop servers as needed).
    ///
    /// Servers whose configuration is unchanged keep running. A different
    /// `root`, a disabled or edited server entry, or turning LSP off shuts
    /// the affected servers down gracefully in the background. Documents
    /// that were open under the (new) root are picked up again right away.
    /// Calling this with unchanged arguments does nothing.
    pub fn configure(&mut self, settings: &LspSettings, root: &Path) {
        let root_changed = self.root != root;
        if !root_changed && self.enabled == settings.enabled && self.configs == settings.servers {
            return;
        }
        self.enabled = settings.enabled;
        self.configs.clone_from(&settings.servers);
        if root_changed {
            self.root = root.to_path_buf();
        }

        let (keep, retire): (Vec<Server>, Vec<Server>) = std::mem::take(&mut self.servers)
            .into_iter()
            .partition(|s| {
                !root_changed
                    && self.enabled
                    && self.configs.iter().any(|c| c.enabled && *c == s.config)
            });
        self.servers = keep;
        for server in retire {
            self.retire(server);
        }

        let mut waiting: Vec<(u64, PathBuf)> = self
            .docs
            .iter()
            .filter(|(_, doc)| doc.server.is_none() && doc.root == self.root)
            .map(|(path, doc)| (doc.seq, path.clone()))
            .collect();
        waiting.sort();
        for (_, path) in waiting {
            self.attach(&path, true);
        }
    }

    /// Process incoming messages; call once per frame.
    pub fn poll(&mut self) {
        let mut budget = MAX_EVENTS_PER_POLL;
        for index in 0..self.servers.len() {
            while budget > 0 {
                let Some(event) = self.servers[index]
                    .conn
                    .as_ref()
                    .and_then(Connection::try_recv)
                else {
                    break;
                };
                budget -= 1;
                self.handle_event(index, event);
            }
        }
        if budget == 0 {
            // There may be more: make sure another frame follows.
            self.waker.wake();
        }
        while let Ok(resolved) = self.resolved_rx.try_recv() {
            if let Some(doc) = self.docs.get_mut(&resolved.path) {
                if doc.definition_epoch == resolved.epoch {
                    doc.push_response(LspResponse::Definition(resolved.locations));
                }
            }
        }
        self.stopping.retain(|process| !process.has_exited());
    }

    /// Human-readable status per running server, for the status bar, e.g.
    /// "rust-analyzer: Indexing 45%". A server that is up and idle shows its
    /// name and a check mark; one that failed to start or crashed is listed
    /// for as long as a document it should handle is open.
    pub fn status(&self) -> Vec<String> {
        let now = self.now();
        let mut servers: Vec<&Server> = self
            .servers
            .iter()
            .filter(|server| match server.phase {
                Phase::Failed(_) => self
                    .docs
                    .keys()
                    .any(|path| config_for(&self.configs, path) == Some(&server.config)),
                Phase::Starting | Phase::Ready => true,
            })
            .collect();
        servers.sort_by_key(|server| self.configs.iter().position(|c| *c == server.config));
        servers
            .into_iter()
            .map(|server| server.status(now))
            .collect()
    }

    /// The editor opened `path` with content `text`. Starts the responsible
    /// server if necessary. Files no configured server handles are ignored.
    pub fn did_open(&mut self, path: &Path, text: &str) {
        if self.docs.contains_key(path) {
            self.update_text(path, text);
        } else {
            let Some(extension) = extension_of(path) else {
                return;
            };
            // Tracked even while LSP is off or the server entry is disabled,
            // so that turning it on picks up the documents already open.
            if !self.configs.iter().any(|c| handles(c, &extension)) {
                return;
            }
            let Some(uri) = path_to_uri(path) else { return };
            let key =
                uri_to_path(&uri).map_or_else(|| path_key(path), |absolute| path_key(&absolute));
            let seq = self.next_doc_seq;
            self.next_doc_seq += 1;
            self.docs.insert(
                path.to_path_buf(),
                Document {
                    uri: uri.into(),
                    key,
                    extension,
                    text: DocText::new(text),
                    version: 1,
                    root: self.root.clone(),
                    seq,
                    server: None,
                    synced: false,
                    save_pending: false,
                    diagnostics: Vec::new(),
                    published: None,
                    latest: [None; RequestKind::ALL.len()],
                    definition_epoch: 0,
                    responses: VecDeque::new(),
                },
            );
        }
        self.attach(path, true);
    }

    /// Full-text sync. Does nothing if `text` is what the server already
    /// has; a path that is not open yet is opened.
    pub fn did_change(&mut self, path: &Path, text: &str) {
        if !self.docs.contains_key(path) {
            return self.did_open(path, text);
        }
        self.update_text(path, text);
        self.attach(path, false);
    }

    /// The editor wrote `path` to disk.
    pub fn did_save(&mut self, path: &Path) {
        self.attach(path, false);
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        let Some(server) = doc
            .server
            .and_then(|id| self.servers.iter().find(|s| s.id == id))
        else {
            return;
        };
        if doc.synced {
            send_did_save(server, doc);
        } else {
            doc.save_pending = true;
        }
    }

    /// The editor closed `path`.
    pub fn did_close(&mut self, path: &Path) {
        let Some(mut doc) = self.docs.remove(path) else {
            return;
        };
        let Some(server) = doc
            .server
            .and_then(|id| self.servers.iter_mut().find(|s| s.id == id))
        else {
            return;
        };
        for id in doc.latest.iter_mut().filter_map(Option::take) {
            server.cancel(id);
        }
        if doc.synced && server.caps.open_close {
            server.notify(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": &*doc.uri } }),
            );
        }
        // The server will not repeat what it found (a compiler run, say)
        // just because the file is opened again: keep it for then.
        if let Some(published) = doc.published.take() {
            server.remember_unopened(doc.key, published);
        }
    }

    /// A file or directory was renamed on disk: every open document at or
    /// below `from` is closed on its server and reopened under `to`, with
    /// the text it had.
    pub fn did_rename(&mut self, from: &Path, to: &Path) {
        let moved: Vec<(PathBuf, PathBuf)> = self
            .docs
            .keys()
            .filter_map(|path| {
                let below = path.strip_prefix(from).ok()?;
                let target = if below.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(below)
                };
                Some((path.clone(), target))
            })
            .collect();
        for (old, new) in moved {
            let Some(text) = self.docs.get(&old).map(|doc| doc.text.shared()) else {
                continue;
            };
            self.did_close(&old);
            self.did_open(&new, &text);
        }
    }

    /// Diagnostics for `path`, sorted by position. Positions refer to the
    /// text the server knew when it published them.
    pub fn diagnostics(&self, path: &Path) -> &[Diagnostic] {
        self.docs
            .get(path)
            .map_or(&[], |doc| doc.diagnostics.as_slice())
    }

    /// Ask for completions at `pos`. The answer arrives through
    /// [`take_responses`](Self::take_responses) unless the document changes
    /// or a newer completion request is made first.
    pub fn request_completion(&mut self, path: &Path, pos: Pos) {
        self.request(path, RequestKind::Completion, |doc, encoding| {
            position_params(doc, pos, encoding)
        });
    }

    /// Ask for hover information at `pos`; dropped like a completion if the
    /// document changes or a newer hover request is made.
    pub fn request_hover(&mut self, path: &Path, pos: Pos) {
        self.request(path, RequestKind::Hover, |doc, encoding| {
            position_params(doc, pos, encoding)
        });
    }

    /// Ask where the symbol at `pos` is defined.
    pub fn request_definition(&mut self, path: &Path, pos: Pos) {
        self.request(path, RequestKind::Definition, |doc, encoding| {
            position_params(doc, pos, encoding)
        });
    }

    /// Ask for the whole document to be formatted. If the document changes
    /// before the server answers, an empty edit list is delivered instead of
    /// edits that no longer fit.
    pub fn request_formatting(&mut self, path: &Path, tab_size: u32, insert_spaces: bool) {
        self.request(path, RequestKind::Formatting, |doc, _| {
            json!({
                "textDocument": { "uri": &*doc.uri },
                "options": { "tabSize": tab_size, "insertSpaces": insert_spaces },
            })
        });
    }

    /// Drain responses that arrived for `path`.
    ///
    /// Every request made for an open document is answered at most once. If
    /// it cannot be served (no server, unsupported, server error or crash)
    /// the answer is an empty one, so nobody waits forever.
    pub fn take_responses(&mut self, path: &Path) -> Vec<LspResponse> {
        // Whoever polls a document is showing it: bring its server (back) up.
        self.attach(path, false);
        self.docs
            .get_mut(path)
            .map(|doc| doc.responses.drain(..).collect())
            .unwrap_or_default()
    }

    /// Whether a server is handling `path`: it is initialised and has been
    /// sent the document.
    pub fn is_active_for(&self, path: &Path) -> bool {
        self.docs.get(path).is_some_and(|doc| doc.synced)
    }

    /// Record new text for an open document and pass it on.
    fn update_text(&mut self, path: &Path, text: &str) {
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        if doc.text.as_str() == text {
            return;
        }
        doc.text = DocText::new(text);
        doc.version = doc.version.wrapping_add(1);
        let Some(server) = doc
            .server
            .and_then(|id| self.servers.iter_mut().find(|s| s.id == id))
        else {
            return;
        };
        for kind in RequestKind::ALL
            .into_iter()
            .filter(|kind| kind.stale_after_edit())
        {
            if let Some(id) = doc.latest[kind.index()].take() {
                server.cancel(id);
                if kind == RequestKind::Formatting {
                    // Someone may be waiting to save: "no edits" is safe.
                    doc.push_response(kind.empty());
                }
            }
        }
        if doc.synced && server.caps.change {
            server.send(Outgoing::DidChange {
                uri: Arc::clone(&doc.uri),
                version: doc.version,
                text: doc.text.shared(),
            });
        }
    }

    /// Make sure the open document `path` has a server, starting or
    /// restarting one if that is allowed. `explicit` marks deliberate user
    /// action (opening a file, changing settings), which also retries a
    /// server that could not be found earlier.
    fn attach(&mut self, path: &Path, explicit: bool) {
        if !self.enabled {
            return;
        }
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        if doc.server.is_some() {
            return;
        }
        let Some(config) = config_for(&self.configs, path) else {
            return;
        };
        if doc.root != self.root {
            doc.root.clone_from(&self.root);
        }
        let now = self.now();
        let index = match self.servers.iter().position(|s| s.config == *config) {
            Some(index) => {
                let server = &mut self.servers[index];
                let relaunch = match &server.phase {
                    Phase::Starting | Phase::Ready => false,
                    Phase::Failed(Failure::Crashed { .. }) => {
                        if !server.restarts.try_restart(server.stopped_at, now) {
                            return;
                        }
                        true
                    }
                    Phase::Failed(Failure::NotInstalled | Failure::Spawn(_)) => {
                        if !explicit || now.duration_since(server.stopped_at) < RETRY_MISSING_AFTER
                        {
                            return;
                        }
                        true
                    }
                };
                if relaunch {
                    self.launch(index);
                }
                index
            }
            None => {
                let id = self.next_server_id;
                self.next_server_id += 1;
                self.servers.push(Server::new(id, config.clone(), now));
                let index = self.servers.len() - 1;
                self.launch(index);
                index
            }
        };
        let server = &mut self.servers[index];
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        doc.server = Some(server.id);
        if server.phase == Phase::Ready {
            open_on_server(server, doc);
        }
    }

    /// Start (or restart) the process of `servers[index]` and send
    /// `initialize`. Documents follow once the server has answered.
    fn launch(&mut self, index: usize) {
        let root_uri = path_to_uri(&self.root);
        // Round-tripping through the URI yields the plain spelling of the
        // path (no `\\?\` prefix on Windows).
        let root_path = root_uri
            .as_deref()
            .and_then(uri_to_path)
            .map(|path| path.to_string_lossy().into_owned());
        let root_name = self
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let server = &mut self.servers[index];
        let spec = LaunchSpec {
            name: server.name.clone(),
            command: server.config.command.clone(),
            args: server.config.args.clone(),
            root: self.root.clone(),
        };
        if let Some(leftover) = server.end_session() {
            self.stopping.push(leftover.close(None));
        }
        server.phase = Phase::Starting;
        server.folders = protocol::workspace_folders(root_uri.as_deref(), &root_name);
        let conn = (self.launcher)(spec, self.waker.clone());
        let id = server.next_id();
        server.initialize_id = id;
        let params =
            protocol::initialize_params(root_uri.as_deref(), root_path.as_deref(), &root_name);
        conn.send(Outgoing::Message(transport::request(
            id,
            "initialize",
            params,
        )));
        server.conn = Some(conn);
    }

    /// Shut `server` down for good (settings or root changed).
    fn retire(&mut self, mut server: Server) {
        for doc in self
            .docs
            .values_mut()
            .filter(|doc| doc.server == Some(server.id))
        {
            doc.detach();
        }
        let shutdown_id = (server.phase == Phase::Ready).then(|| server.next_id());
        if let Some(conn) = server.end_session() {
            self.stopping.push(conn.close(shutdown_id));
        }
    }

    /// `servers[index]` failed to start or stopped on its own.
    fn fail(&mut self, index: usize, failure: Failure) {
        let now = self.now();
        let server = &mut self.servers[index];
        match &failure {
            Failure::NotInstalled => {
                // Say it once, not on every retry.
                if self.reported_missing.insert(server.config.command.clone()) {
                    log::warn!(
                        "language server `{}` is not installed (not found on PATH)",
                        server.config.command
                    );
                }
            }
            Failure::Spawn(error) => {
                log::warn!("could not start language server {}: {error}", server.name)
            }
            Failure::Crashed { detail } => {
                log::warn!(
                    "language server {} stopped unexpectedly: {}",
                    server.name,
                    detail.as_deref().unwrap_or("no output")
                );
            }
        }
        server.phase = Phase::Failed(failure);
        server.stopped_at = now;
        let id = server.id;
        if let Some(conn) = server.end_session() {
            // Reaps the process, or kills it should it linger.
            self.stopping.push(conn.close(None));
        }
        for doc in self.docs.values_mut().filter(|doc| doc.server == Some(id)) {
            doc.detach();
        }
    }

    fn handle_event(&mut self, index: usize, event: Event) {
        match event {
            Event::Message(Incoming::Response { id, result }) => {
                self.on_response(index, id, result)
            }
            Event::Message(Incoming::Notification { method, params }) => {
                self.on_notification(index, &method, params)
            }
            Event::Message(Incoming::Request { id, method, params }) => {
                let server = &self.servers[index];
                let answer = protocol::answer_server_request(&method, &params, &server.folders);
                server.send(Outgoing::Message(transport::response(id, answer)));
            }
            Event::SpawnFailed(SpawnError::NotFound) => self.fail(index, Failure::NotInstalled),
            Event::SpawnFailed(SpawnError::Io(error)) => self.fail(index, Failure::Spawn(error)),
            Event::Closed { stderr } => {
                let detail = stderr.map(|line| truncate(&line, MAX_STATUS_CHARS));
                self.fail(index, Failure::Crashed { detail });
            }
        }
    }

    fn on_response(&mut self, index: usize, id: i64, result: Result<Value, RpcError>) {
        let server = &mut self.servers[index];
        if server.phase == Phase::Starting && id == server.initialize_id {
            match result {
                Ok(result) => {
                    server.caps = ServerCapabilities::parse(&result);
                    server.phase = Phase::Ready;
                    server.notify("initialized", json!({}));
                    // Everything opened while the server was starting, in
                    // the order it was opened.
                    let server_id = server.id;
                    let mut docs: Vec<&mut Document> = self
                        .docs
                        .values_mut()
                        .filter(|doc| doc.server == Some(server_id))
                        .collect();
                    docs.sort_by_key(|doc| doc.seq);
                    for doc in docs {
                        open_on_server(server, doc);
                    }
                }
                Err(error) => {
                    let detail = truncate(
                        &format!("initialize failed: {}", error.message),
                        MAX_STATUS_CHARS,
                    );
                    self.fail(
                        index,
                        Failure::Crashed {
                            detail: Some(detail),
                        },
                    );
                }
            }
            return;
        }
        // Answers to cancelled or superseded requests find no entry here.
        let Some(Pending { path, kind }) = server.pending.remove(&id) else {
            return;
        };
        let Some(doc) = self.docs.get_mut(&path) else {
            return;
        };
        if doc.latest[kind.index()] != Some(id) {
            return;
        }
        doc.latest[kind.index()] = None;
        let result = result.unwrap_or_else(|error| {
            log::debug!(
                "{} failed on {}: {} ({})",
                kind.method(),
                server.name,
                error.message,
                error.code
            );
            Value::Null
        });
        let encoding = server.caps.encoding;
        match kind {
            RequestKind::Completion => {
                let items = response::completion(&result, &doc.text, encoding);
                doc.push_response(LspResponse::Completion(items));
            }
            RequestKind::Hover => doc.push_response(LspResponse::Hover(response::hover(&result))),
            RequestKind::Formatting => {
                let edits = response::text_edits(&result, &doc.text, encoding);
                doc.push_response(LspResponse::Formatting(edits));
            }
            RequestKind::Definition => {
                let epoch = doc.definition_epoch;
                self.deliver_definition(path, epoch, response::definition(&result), encoding);
            }
        }
    }

    /// Turn definition locations into paths and char positions. Targets in
    /// files that are not open need those files read, which happens on a
    /// background thread; the result then arrives through `poll`.
    fn deliver_definition(
        &mut self,
        path: PathBuf,
        epoch: u64,
        locations: Vec<WireLocation>,
        encoding: Encoding,
    ) {
        let mut targets = Vec::with_capacity(locations.len());
        let mut needs_disk = false;
        for location in locations {
            match locate(&self.docs, &location.uri) {
                UriTarget::Open(open) => {
                    if let Some(doc) = self.docs.get(&open) {
                        let pos = doc.text.wire_to_pos(location.pos, encoding);
                        targets.push(DefinitionTarget::Resolved(open, pos));
                    }
                }
                // Offsets and char columns agree: no need to look.
                UriTarget::Closed { path: target, .. }
                    if encoding == Encoding::Utf32 || location.pos.character == 0 =>
                {
                    let pos = Pos {
                        line: location.pos.line,
                        col: location.pos.character,
                    };
                    targets.push(DefinitionTarget::Resolved(target, pos));
                }
                UriTarget::Closed { path: target, .. } => {
                    needs_disk = true;
                    targets.push(DefinitionTarget::OnDisk(target, location.pos));
                }
                UriTarget::Unknown => {}
            }
        }
        if !needs_disk {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.push_response(LspResponse::Definition(finish_targets(targets, encoding)));
            }
            return;
        }
        let tx = self.resolved_tx.clone();
        let waker = self.waker.clone();
        let origin = path.clone();
        let resolver = move || {
            let locations = finish_targets(targets, encoding);
            let _ = tx.send(ResolvedDefinition {
                path: origin,
                epoch,
                locations,
            });
            waker.wake();
        };
        if std::thread::Builder::new()
            .name("lsp-definition".into())
            .spawn(resolver)
            .is_err()
        {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.push_response(RequestKind::Definition.empty());
            }
        }
    }

    fn on_notification(&mut self, index: usize, method: &str, mut params: Value) {
        let now = self.now();
        let server = &mut self.servers[index];
        match method {
            "textDocument/publishDiagnostics" => {
                let published = params
                    .get_mut("diagnostics")
                    .map(Value::take)
                    .unwrap_or(Value::Null);
                let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                    return;
                };
                match locate(&self.docs, uri) {
                    UriTarget::Open(path) => {
                        // Only the server in charge of a document annotates it.
                        if let Some(doc) = self
                            .docs
                            .get_mut(&path)
                            .filter(|doc| doc.server == Some(server.id))
                        {
                            doc.diagnostics =
                                response::diagnostics(&published, &doc.text, server.caps.encoding);
                            doc.published = Some(published);
                        }
                    }
                    UriTarget::Closed { key, .. } => server.remember_unopened(key, published),
                    UriTarget::Unknown => {}
                }
            }
            "$/progress" => {
                if let Some((token, event)) = ProgressEvent::parse(&params) {
                    server.on_progress(token, event);
                }
            }
            "window/showMessage" | "window/logMessage" => {
                let Some((kind, text)) = protocol::server_message(&params) else {
                    return;
                };
                if kind == protocol::MESSAGE_TYPE_ERROR {
                    log::warn!("[{}] {text}", server.name);
                    if method == "window/showMessage" {
                        server.notice = Some((now, text.to_string()));
                    }
                } else {
                    log::debug!("[{}] {text}", server.name);
                }
            }
            _ => {}
        }
    }

    /// Send a request for the open document `path`, or answer it with an
    /// empty response right away if no server can take it.
    fn request(
        &mut self,
        path: &Path,
        kind: RequestKind,
        params: impl FnOnce(&Document, Encoding) -> Value,
    ) {
        self.attach(path, false);
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        let server = doc
            .server
            .filter(|_| doc.synced)
            .and_then(|id| self.servers.iter_mut().find(|s| s.id == id))
            .filter(|server| kind.supported_by(&server.caps));
        let Some(server) = server else {
            doc.push_response(kind.empty());
            return;
        };
        // Only the newest request of a kind is of interest.
        if let Some(superseded) = doc.latest[kind.index()].take() {
            server.cancel(superseded);
        }
        let id = server.next_id();
        server.send(Outgoing::Message(transport::request(
            id,
            kind.method(),
            params(doc, server.caps.encoding),
        )));
        server.pending.insert(
            id,
            Pending {
                path: path.to_path_buf(),
                kind,
            },
        );
        doc.latest[kind.index()] = Some(id);
        if kind == RequestKind::Definition {
            doc.definition_epoch += 1;
        }
    }
}

fn position_params(doc: &Document, pos: Pos, encoding: Encoding) -> Value {
    let wire = doc.text.pos_to_wire(pos, encoding);
    json!({
        "textDocument": { "uri": &*doc.uri },
        "position": { "line": wire.line, "character": wire.character },
    })
}

impl Drop for LspManager {
    /// Say goodbye to every server, give them a moment, then kill whatever
    /// is left so no process outlives the app.
    fn drop(&mut self) {
        let mut processes = std::mem::take(&mut self.stopping);
        for mut server in std::mem::take(&mut self.servers) {
            let shutdown_id = (server.phase == Phase::Ready).then(|| server.next_id());
            if let Some(conn) = server.conn.take() {
                processes.push(conn.close_now(shutdown_id));
            }
        }
        let deadline = Instant::now() + DROP_GRACE;
        while processes.iter().any(|process| process.is_running()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        for process in processes {
            process.kill();
        }
    }
}

#[cfg(test)]
mod tests;
