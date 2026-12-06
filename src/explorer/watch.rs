//! Live updates: watches the expanded folders (each one non-recursively, so
//! huge trees do not exhaust OS watch limits) plus the repository's git
//! directory, and the timing logic that turns bursts of events into a few
//! folder re-reads.
//!
//! The OS watcher lives on its own thread: adding and removing watches can be
//! slow (on macOS every change restarts the event stream), and the UI thread
//! must never wait for it.

use super::fs_ops::simplify;
use super::ignore_rules::{find_repo_root, git_dirs};
use super::loader::Waker;
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use notify::event::{EventKind, ModifyKind};
use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- timing

/// Collects keys that changed and releases each one once it has been quiet
/// for a while, so a burst of events causes a single re-read. A key that
/// never goes quiet is still released after `max_wait`.
pub struct Debouncer<K> {
    quiet: Duration,
    max_wait: Duration,
    /// key -> (first event, latest event)
    pending: HashMap<K, (Instant, Instant)>,
}

impl<K: Hash + Eq + Ord + Clone> Debouncer<K> {
    /// Release a key after `quiet` without events, or `max_wait` after its
    /// first event, whichever comes first.
    pub fn new(quiet: Duration, max_wait: Duration) -> Self {
        Debouncer { quiet, max_wait, pending: HashMap::new() }
    }

    /// Record an event for `key` at `now`.
    pub fn push(&mut self, key: K, now: Instant) {
        self.pending.entry(key).and_modify(|(_, last)| *last = now).or_insert((now, now));
    }

    fn due(&self, first: Instant, last: Instant) -> Instant {
        (last + self.quiet).min(first + self.max_wait)
    }

    /// Remove and return the keys that are due at `now`, in sorted order.
    pub fn take_ready(&mut self, now: Instant) -> Vec<K> {
        let mut ready: Vec<K> = self
            .pending
            .iter()
            .filter(|(_, (first, last))| self.due(*first, *last) <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for k in &ready {
            self.pending.remove(k);
        }
        ready.sort();
        ready
    }

    /// When the next key becomes due, if any is pending.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|(first, last)| self.due(*first, *last)).min()
    }

    /// Forget everything that is pending.
    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

/// Coalesces requests for an action: it fires a short moment after the first
/// request (to let a burst finish) and never more often than `min_interval`.
pub struct RateLimiter {
    min_interval: Duration,
    settle: Duration,
    /// Time of the first request that has not fired yet.
    requested: Option<Instant>,
    last_fired: Option<Instant>,
}

impl RateLimiter {
    /// Fire `settle` after a request, but at most once per `min_interval`.
    pub fn new(min_interval: Duration, settle: Duration) -> Self {
        RateLimiter { min_interval, settle, requested: None, last_fired: None }
    }

    /// Ask for the action to happen.
    pub fn request(&mut self, now: Instant) {
        self.requested.get_or_insert(now);
    }

    /// When a pending request may fire.
    pub fn next_deadline(&self) -> Option<Instant> {
        let settled = self.requested? + self.settle;
        Some(match self.last_fired {
            Some(last) => settled.max(last + self.min_interval),
            None => settled,
        })
    }

    /// Returns true (once) when a pending request is due.
    pub fn poll(&mut self, now: Instant) -> bool {
        match self.next_deadline() {
            Some(due) if due <= now => {
                self.requested = None;
                self.last_fired = Some(now);
                true
            }
            _ => false,
        }
    }

    /// Forget a pending request and count `now` as a firing, for when the
    /// action was just performed for another reason.
    pub fn fired(&mut self, now: Instant) {
        self.requested = None;
        self.last_fired = Some(now);
    }
}

// ---------------------------------------------------------------- events

/// What a batch of file-system notifications means for the explorer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchEvent {
    /// Changed paths in the working tree, as the explorer knows them.
    pub paths: Vec<PathBuf>,
    /// Entries may have been added, removed or renamed (as opposed to file
    /// contents changing), so the listings of the parents are out of date.
    pub structural: bool,
    /// The paths themselves appeared, disappeared or were renamed. A watched
    /// folder this happens to is a different folder afterwards and has to be
    /// watched anew.
    pub identity: bool,
    /// Something changed in the git directory (HEAD, index…).
    pub git: bool,
    /// The OS dropped events; everything visible must be re-read.
    pub rescan: bool,
}

/// How raw notification paths map onto what the explorer displays.
#[derive(Clone, Debug, Default)]
pub struct Routing {
    /// The git directory being watched, if the root is in a repository.
    pub git_dir: Option<PathBuf>,
    /// Real path of a watched folder -> the path(s) it is displayed under.
    /// Needed because some backends (FSEvents) report the resolved path of a
    /// folder that was reached through a symlink.
    pub aliases: HashMap<PathBuf, Vec<PathBuf>>,
}

/// Interpret one notification. Returns `None` if it is irrelevant.
pub fn translate(kind: &EventKind, paths: &[PathBuf], rescan: bool, routing: &Routing) -> Option<WatchEvent> {
    let mut ev = WatchEvent { rescan, ..Default::default() };
    if !matches!(kind, EventKind::Access(_)) {
        ev.structural = !matches!(kind, EventKind::Modify(ModifyKind::Data(_)));
        ev.identity =
            matches!(kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)));
        for p in paths {
            let in_git = routing.git_dir.as_deref().is_some_and(|g| p == g || p.parent() == Some(g));
            if in_git {
                // git creates and deletes `index.lock` on every `git status`.
                // Reacting to lock files would refresh git, which runs
                // `git status`, which touches the lock: an endless loop.
                let is_lock = p.extension().is_some_and(|e| e == "lock");
                ev.git |= !is_lock;
                continue;
            }
            ev.paths.push(p.clone());
            if let Some(shown_as) = routing.aliases.get(p) {
                ev.paths.extend(shown_as.iter().cloned());
            }
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                if let Some(shown_as) = routing.aliases.get(parent) {
                    ev.paths.extend(shown_as.iter().map(|a| a.join(name)));
                }
            }
        }
    }
    (ev.rescan || ev.git || !ev.paths.is_empty()).then_some(ev)
}

/// Everything that changed since the UI last looked, with duplicates folded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Paths that were added, removed, renamed or otherwise touched in a way
    /// that can change a listing. Sorted.
    pub structural: Vec<PathBuf>,
    /// Files whose contents changed. Sorted.
    pub content: Vec<PathBuf>,
    /// The subset of `structural` that was created, removed or renamed.
    /// Sorted.
    pub identity: Vec<PathBuf>,
    pub git: bool,
    pub rescan: bool,
}

/// Where the watcher thread leaves events for the UI.
///
/// It folds events instead of queueing them, so memory stays bounded however
/// long the UI does not look (the sidebar may be hidden for hours while a
/// build churns through files).
#[derive(Default)]
pub struct Inbox {
    structural: HashSet<PathBuf>,
    content: HashSet<PathBuf>,
    identity: HashSet<PathBuf>,
    git: bool,
    rescan: bool,
}

/// More distinct pending paths than this are replaced by one "rescan".
const INBOX_LIMIT: usize = 4096;

impl Inbox {
    fn is_empty(&self) -> bool {
        self.structural.is_empty() && self.content.is_empty() && !self.git && !self.rescan
    }

    /// Fold `ev` in. Returns true if the inbox was empty before, which is
    /// when the UI needs a wake-up call.
    pub fn absorb(&mut self, ev: WatchEvent) -> bool {
        let was_empty = self.is_empty();
        self.git |= ev.git;
        self.rescan |= ev.rescan;
        if ev.identity {
            self.identity.extend(ev.paths.iter().cloned());
        }
        let set = if ev.structural { &mut self.structural } else { &mut self.content };
        set.extend(ev.paths);
        if self.structural.len() + self.content.len() > INBOX_LIMIT {
            self.structural.clear();
            self.content.clear();
            self.identity.clear();
            self.rescan = true;
        }
        was_empty
    }

    /// Empty the inbox.
    pub fn take(&mut self) -> Option<Batch> {
        if self.is_empty() {
            return None;
        }
        let sorted = |set: &mut HashSet<PathBuf>| {
            let mut v: Vec<PathBuf> = set.drain().collect();
            v.sort();
            v
        };
        Some(Batch {
            structural: sorted(&mut self.structural),
            content: sorted(&mut self.content),
            identity: sorted(&mut self.identity),
            git: std::mem::take(&mut self.git),
            rescan: std::mem::take(&mut self.rescan),
        })
    }
}

// ---------------------------------------------------------------- watcher

enum Command {
    /// Make the watched set equal to `dirs` (plus the git directory of the
    /// repository containing `root`). `rewatch` lists folders whose watch
    /// must be re-established because they were deleted and recreated.
    Watch { root: PathBuf, dirs: Vec<PathBuf>, rewatch: Vec<PathBuf> },
    /// Stop watching everything at or below `under` and confirm on `done`.
    Release { under: PathBuf, done: Sender<()> },
}

/// Handle to the watcher thread. Dropping it stops the thread.
pub struct FsWatcher {
    commands: Sender<Command>,
    inbox: Arc<Mutex<Inbox>>,
}

/// Lets file operations ask the watcher to let go of a folder first.
///
/// On Windows a watched folder holds an open handle, which prevents renaming
/// or deleting any of its ancestors.
#[derive(Clone)]
pub struct Releaser(Sender<Command>);

impl Releaser {
    /// Stop watching `under` and everything below it. Blocks briefly until
    /// the watcher thread confirms, so call it from a background thread.
    pub fn release(&self, under: &Path) {
        let (done, confirmed) = bounded(1);
        if self.0.send(Command::Release { under: under.to_path_buf(), done }).is_ok() {
            // A watcher that takes this long is stuck; go ahead regardless.
            let _ = confirmed.recv_timeout(Duration::from_secs(2));
        }
    }
}

impl FsWatcher {
    /// Start the watcher thread. Nothing is watched until [`Self::watch`].
    pub fn new(waker: Waker) -> Self {
        let (commands, command_rx) = unbounded();
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let thread_inbox = inbox.clone();
        let spawned = std::thread::Builder::new()
            .name("benchlab-explorer-watch".into())
            .spawn(move || run(command_rx, thread_inbox, waker));
        if let Err(e) = spawned {
            log::error!("explorer: cannot start the file watcher thread: {e}");
        }
        FsWatcher { commands, inbox }
    }

    /// Watch exactly `dirs`, and the git directory of the repository that
    /// `root` belongs to. Cheap to call: the work happens on the watcher
    /// thread.
    pub fn watch(&self, root: &Path, dirs: Vec<PathBuf>, rewatch: Vec<PathBuf>) {
        let _ = self.commands.send(Command::Watch { root: root.to_path_buf(), dirs, rewatch });
    }

    /// A handle for file operations running on other threads.
    pub fn releaser(&self) -> Releaser {
        Releaser(self.commands.clone())
    }

    /// Everything that changed since the last call.
    pub fn take(&self) -> Option<Batch> {
        self.inbox.lock().take()
    }
}

/// State owned by the watcher thread.
struct Worker {
    /// `None` if the OS watcher could not be created; the explorer then
    /// simply has no live updates.
    watcher: Option<notify::RecommendedWatcher>,
    /// Watched path -> its resolved real path.
    watched: HashMap<PathBuf, PathBuf>,
    routing: Arc<Mutex<Routing>>,
    warned: bool,
    /// Where "re-read these folders" events go (see `apply`).
    inbox: Arc<Mutex<Inbox>>,
    waker: Waker,
    /// Folders that failed to be watched and were already reported once, so a
    /// folder that stays missing doesn't cause a re-read loop.
    reported_unwatchable: HashSet<PathBuf>,
}

fn run(commands: Receiver<Command>, inbox: Arc<Mutex<Inbox>>, waker: Waker) {
    let routing = Arc::new(Mutex::new(Routing::default()));
    let worker_inbox = inbox.clone();
    let worker_waker = waker.clone();
    let handler = {
        let routing = routing.clone();
        move |res: notify::Result<notify::Event>| {
            let ev = match res {
                Ok(ev) => translate(&ev.kind, &ev.paths, ev.need_rescan(), &routing.lock()),
                Err(e) => {
                    log::debug!("explorer watcher error: {e}");
                    Some(WatchEvent { rescan: true, ..Default::default() })
                }
            };
            if let Some(ev) = ev {
                // One wake-up per batch is enough; further events just pile
                // into the inbox until the UI empties it.
                let was_empty = inbox.lock().absorb(ev);
                if was_empty {
                    waker.wake();
                }
            }
        }
    };
    let watcher = match notify::recommended_watcher(handler) {
        Ok(w) => Some(w),
        Err(e) => {
            log::warn!("explorer: file watching is unavailable: {e}");
            None
        }
    };
    let mut worker = Worker {
        watcher,
        watched: HashMap::new(),
        routing,
        warned: false,
        inbox: worker_inbox,
        waker: worker_waker,
        reported_unwatchable: HashSet::new(),
    };

    // Ends when the `FsWatcher` and all `Releaser`s are dropped.
    while let Ok(mut cmd) = commands.recv() {
        // Collapse a backlog of watch requests into the newest one; only the
        // final set matters. Releases keep their place in the order.
        while let Ok(next) = commands.try_recv() {
            match (&mut cmd, next) {
                (Command::Watch { root, dirs, rewatch }, Command::Watch { root: r, dirs: d, rewatch: w }) => {
                    *root = r;
                    *dirs = d;
                    rewatch.extend(w);
                }
                (_, next) => {
                    worker.handle(std::mem::replace(&mut cmd, next));
                }
            }
        }
        worker.handle(cmd);
    }
}

impl Worker {
    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Watch { root, dirs, rewatch } => self.set_watched(&root, dirs, &rewatch),
            Command::Release { under, done } => {
                let inside: Vec<PathBuf> = self.watched.keys().filter(|p| p.starts_with(&under)).cloned().collect();
                self.apply(&inside, &[]);
                let _ = done.send(());
            }
        }
    }

    fn set_watched(&mut self, root: &Path, dirs: Vec<PathBuf>, rewatch: &[PathBuf]) {
        let git_dir = find_repo_root(root)
            .and_then(git_dirs)
            .map(|d| simplify(d.git_dir.canonicalize().unwrap_or(d.git_dir)));
        let mut desired: HashSet<PathBuf> = dirs.into_iter().collect();
        desired.extend(git_dir.clone());

        let stale: Vec<PathBuf> = rewatch.iter().filter(|p| self.watched.contains_key(*p)).cloned().collect();
        self.apply(&stale, &[]);
        let remove: Vec<PathBuf> = self.watched.keys().filter(|p| !desired.contains(*p)).cloned().collect();
        let add: Vec<PathBuf> = desired.into_iter().filter(|p| !self.watched.contains_key(p)).collect();
        self.apply(&remove, &add);

        let mut routing = self.routing.lock();
        routing.git_dir = git_dir;
        routing.aliases.clear();
        for (shown, real) in &self.watched {
            if shown != real {
                routing.aliases.entry(real.clone()).or_default().push(shown.clone());
            }
        }
    }

    /// Remove and add watches in one batch.
    fn apply(&mut self, remove: &[PathBuf], add: &[PathBuf]) {
        if remove.is_empty() && add.is_empty() {
            return;
        }
        for p in remove {
            self.watched.remove(p);
        }
        let Some(watcher) = self.watcher.as_mut() else { return };
        let mut paths = watcher.paths_mut();
        for p in remove {
            // Fails if the folder is already gone; nothing to do about it.
            let _ = paths.remove(p);
        }
        // Folders to re-read once their watch is live: anything that changed
        // between their listing and now produced no event.
        let mut reread = Vec::new();
        for p in add {
            match paths.add(p, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    let real = simplify(p.canonicalize().unwrap_or_else(|_| p.clone()));
                    self.watched.insert(p.clone(), real);
                    self.reported_unwatchable.remove(p);
                    reread.push(p.clone());
                }
                // Typically the folder vanished (e.g. renamed away right after
                // it was listed) or the OS watch limit was hit. Re-read it once
                // so a vanished folder shows its error state; never again until
                // it becomes watchable, so a missing folder can't cause a loop.
                Err(e) => {
                    if self.reported_unwatchable.insert(p.clone()) {
                        reread.push(p.clone());
                    }
                    if !self.warned {
                        self.warned = true;
                        log::warn!("explorer: cannot watch {}: {e}", p.display());
                    } else {
                        log::debug!("explorer: cannot watch {}: {e}", p.display());
                    }
                }
            }
        }
        if let Err(e) = paths.commit() {
            log::debug!("explorer: updating watches failed: {e}");
        }
        if !reread.is_empty() {
            let ev = WatchEvent { paths: reread, structural: true, ..Default::default() };
            if self.inbox.lock().absorb(ev) {
                self.waker.wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};

    const MS: Duration = Duration::from_millis(1);

    fn debouncer() -> Debouncer<&'static str> {
        Debouncer::new(150 * MS, 1000 * MS)
    }

    #[test]
    fn debounce_waits_for_quiet() {
        let t0 = Instant::now();
        let mut d = debouncer();
        assert_eq!(d.next_deadline(), None);
        assert_eq!(d.next_deadline(), None);
        d.push("a", t0);
        assert_eq!(d.next_deadline(), Some(t0 + 150 * MS));
        assert!(d.take_ready(t0).is_empty());
        assert!(d.take_ready(t0 + 149 * MS).is_empty());
        assert_eq!(d.take_ready(t0 + 150 * MS), ["a"]);
        assert_eq!(d.next_deadline(), None);
        assert!(d.take_ready(t0 + 500 * MS).is_empty(), "released only once");
    }

    #[test]
    fn debounce_restarts_on_new_events_and_coalesces() {
        let t0 = Instant::now();
        let mut d = debouncer();
        d.push("a", t0);
        d.push("a", t0 + 100 * MS);
        d.push("a", t0 + 200 * MS);
        assert!(d.take_ready(t0 + 300 * MS).is_empty(), "still within 150ms of the last event");
        assert_eq!(d.next_deadline(), Some(t0 + 350 * MS));
        assert_eq!(d.take_ready(t0 + 350 * MS), ["a"], "three events, one re-read");
    }

    #[test]
    fn debounce_keys_are_independent_and_sorted() {
        let t0 = Instant::now();
        let mut d = debouncer();
        d.push("b", t0);
        d.push("a", t0 + 10 * MS);
        d.push("c", t0 + 120 * MS);
        assert_eq!(d.next_deadline(), Some(t0 + 150 * MS));
        assert_eq!(d.take_ready(t0 + 160 * MS), ["a", "b"]);
        assert_eq!(d.next_deadline(), Some(t0 + 270 * MS));
        assert_eq!(d.take_ready(t0 + 270 * MS), ["c"]);
    }

    #[test]
    fn debounce_gives_up_waiting_under_constant_churn() {
        let t0 = Instant::now();
        let mut d = debouncer();
        // An event every 100ms never leaves a 150ms gap.
        for i in 0..10 {
            d.push("busy", t0 + (i * 100) * MS);
            assert!(d.take_ready(t0 + (i * 100 + 50) * MS).is_empty());
        }
        assert_eq!(d.next_deadline(), Some(t0 + 1000 * MS));
        assert_eq!(d.take_ready(t0 + 1000 * MS), ["busy"], "max_wait caps the delay");
        // The cycle starts afresh afterwards.
        d.push("busy", t0 + 1100 * MS);
        assert_eq!(d.next_deadline(), Some(t0 + 1250 * MS));
        d.clear();
        assert_eq!(d.next_deadline(), None);
    }

    #[test]
    fn rate_limiter() {
        let t0 = Instant::now();
        let mut r = RateLimiter::new(1000 * MS, 150 * MS);
        assert!(!r.poll(t0), "nothing requested");
        assert_eq!(r.next_deadline(), None);

        r.request(t0);
        r.request(t0 + 50 * MS);
        assert!(!r.poll(t0 + 100 * MS), "lets the burst settle");
        assert!(r.poll(t0 + 150 * MS));
        assert!(!r.poll(t0 + 151 * MS), "fires once per request burst");

        // A request right after firing waits for the interval.
        r.request(t0 + 200 * MS);
        assert_eq!(r.next_deadline(), Some(t0 + 1150 * MS));
        assert!(!r.poll(t0 + 1000 * MS));
        assert!(r.poll(t0 + 1150 * MS));

        // Constant requests cannot starve it: the first one sets the clock.
        for i in 0..30 {
            r.request(t0 + (1200 + i * 100) * MS);
        }
        assert!(r.poll(t0 + 2150 * MS));

        // `fired` cancels what is pending and restarts the interval.
        r.request(t0 + 5000 * MS);
        r.fired(t0 + 5010 * MS);
        assert!(!r.poll(t0 + 5500 * MS));
        r.request(t0 + 5500 * MS);
        assert!(!r.poll(t0 + 6000 * MS));
        assert!(r.poll(t0 + 6010 * MS));
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn routing() -> Routing {
        Routing { git_dir: Some(p("/r/.git")), aliases: HashMap::new() }
    }

    #[test]
    fn structural_and_content_events() {
        let r = routing();
        let created = translate(&EventKind::Create(CreateKind::File), &[p("/r/src/new.rs")], false, &r).unwrap();
        assert_eq!(
            created,
            WatchEvent { paths: vec![p("/r/src/new.rs")], structural: true, identity: true, git: false, rescan: false }
        );

        for kind in [
            EventKind::Remove(RemoveKind::Any),
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Permissions)),
            EventKind::Modify(ModifyKind::Any),
            EventKind::Any,
            EventKind::Other,
        ] {
            assert!(translate(&kind, &[p("/r/a")], false, &r).unwrap().structural, "{kind:?}");
        }
        // Only appearing, disappearing and renaming change what a path *is*.
        let identity = |kind: EventKind| translate(&kind, &[p("/r/a")], false, &r).unwrap().identity;
        assert!(identity(EventKind::Remove(RemoveKind::Folder)));
        assert!(identity(EventKind::Modify(ModifyKind::Name(RenameMode::From))));
        assert!(!identity(EventKind::Modify(ModifyKind::Any)));
        assert!(!identity(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any))));

        let saved = translate(&EventKind::Modify(ModifyKind::Data(DataChange::Content)), &[p("/r/a.txt")], false, &r);
        assert_eq!(
            saved,
            Some(WatchEvent { paths: vec![p("/r/a.txt")], structural: false, identity: false, git: false, rescan: false })
        );
    }

    #[test]
    fn access_events_are_ignored() {
        let r = routing();
        assert_eq!(translate(&EventKind::Access(AccessKind::Any), &[p("/r/a.txt")], false, &r), None);
        assert_eq!(translate(&EventKind::Access(AccessKind::Any), &[p("/r/.git/HEAD")], false, &r), None);
        assert_eq!(translate(&EventKind::Create(CreateKind::Any), &[], false, &r), None, "no paths, no news");
    }

    #[test]
    fn git_directory_events_only_flag_git() {
        let r = routing();
        let head = translate(&EventKind::Modify(ModifyKind::Any), &[p("/r/.git/HEAD")], false, &r).unwrap();
        assert_eq!(head, WatchEvent { paths: vec![], structural: true, identity: false, git: true, rescan: false });
        let index = translate(&EventKind::Create(CreateKind::File), &[p("/r/.git/index")], false, &r).unwrap();
        assert!(index.git && index.paths.is_empty());

        // Lock files alone are noise (and would cause a refresh loop).
        assert_eq!(translate(&EventKind::Create(CreateKind::File), &[p("/r/.git/index.lock")], false, &r), None);
        assert_eq!(translate(&EventKind::Remove(RemoveKind::File), &[p("/r/.git/HEAD.lock")], false, &r), None);
        // A rename of the lock onto the real file does count.
        let rename = translate(
            &EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[p("/r/.git/index.lock"), p("/r/.git/index")],
            false,
            &r,
        )
        .unwrap();
        assert!(rename.git && rename.paths.is_empty());

        // A file that merely looks similar, outside the git dir, is ordinary.
        let lock = translate(&EventKind::Create(CreateKind::File), &[p("/r/Cargo.lock")], false, &r).unwrap();
        assert!(!lock.git);
        assert_eq!(lock.paths, [p("/r/Cargo.lock")]);

        // Without a repository nothing is special.
        let none = Routing::default();
        let ev = translate(&EventKind::Create(CreateKind::File), &[p("/r/.git/index.lock")], false, &none).unwrap();
        assert!(!ev.git);
    }

    #[test]
    fn rescan_always_gets_through() {
        let r = routing();
        let ev = translate(&EventKind::Other, &[], true, &r).unwrap();
        assert!(ev.rescan && ev.paths.is_empty());
        let ev = translate(&EventKind::Access(AccessKind::Any), &[p("/r/x")], true, &r).unwrap();
        assert!(ev.rescan && ev.paths.is_empty());
    }

    #[test]
    fn symlinked_folders_are_reported_under_their_displayed_path() {
        let mut r = routing();
        r.aliases.insert(p("/real/lib"), vec![p("/r/link")]);
        // A child of the real folder changed.
        let ev = translate(&EventKind::Create(CreateKind::File), &[p("/real/lib/new.rs")], false, &r).unwrap();
        assert_eq!(ev.paths, [p("/real/lib/new.rs"), p("/r/link/new.rs")]);
        // The real folder itself changed.
        let ev = translate(&EventKind::Remove(RemoveKind::Folder), &[p("/real/lib")], false, &r).unwrap();
        assert_eq!(ev.paths, [p("/real/lib"), p("/r/link")]);
    }

    #[test]
    fn inbox_folds_events() {
        let mut inbox = Inbox::default();
        assert_eq!(inbox.take(), None);
        let ev = |path: &str, structural: bool| WatchEvent { paths: vec![p(path)], structural, ..Default::default() };
        assert!(inbox.absorb(ev("/r/b", true)), "first event: wake the UI");
        assert!(!inbox.absorb(ev("/r/a", true)));
        assert!(!inbox.absorb(ev("/r/a", true)), "duplicates fold");
        assert!(!inbox.absorb(ev("/r/c.txt", false)));
        assert!(!inbox.absorb(WatchEvent { paths: vec![p("/r/b")], structural: true, identity: true, ..Default::default() }));
        assert!(!inbox.absorb(WatchEvent { git: true, ..Default::default() }));
        let batch = inbox.take().unwrap();
        assert_eq!(
            batch,
            Batch {
                structural: vec![p("/r/a"), p("/r/b")],
                content: vec![p("/r/c.txt")],
                identity: vec![p("/r/b")],
                git: true,
                rescan: false
            }
        );
        assert_eq!(inbox.take(), None);
        assert!(inbox.absorb(ev("/r/a", false)), "empty again: next event wakes");
    }

    #[test]
    fn inbox_overflow_becomes_a_rescan() {
        let mut inbox = Inbox::default();
        for i in 0..=INBOX_LIMIT {
            let structural = i % 2 == 0;
            inbox.absorb(WatchEvent { paths: vec![p(&format!("/r/f{i}"))], structural, identity: structural, ..Default::default() });
        }
        let batch = inbox.take().unwrap();
        assert!(batch.rescan && batch.structural.is_empty() && batch.content.is_empty() && batch.identity.is_empty());
    }

    /// Collect batches until one satisfies `accept`. Returns everything seen
    /// up to and including that batch, or `None` if time runs out.
    fn wait_for(watcher: &FsWatcher, accept: impl Fn(&Batch) -> bool) -> Option<Vec<Batch>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            match watcher.take() {
                Some(batch) => {
                    let done = accept(&batch);
                    seen.push(batch);
                    if done {
                        return Some(seen);
                    }
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        None
    }

    /// Give the watcher thread time to process the commands sent so far.
    fn settle(watcher: &FsWatcher) {
        watcher.releaser().release(Path::new("/this/path/is/not/watched"));
        // FSEvents needs a moment before a new stream delivers events.
        if cfg!(target_os = "macos") {
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    #[test]
    fn watches_only_requested_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let sub = root.join("sub");
        let other = root.join("other");
        std::fs::create_dir(&sub).unwrap();
        std::fs::create_dir(&other).unwrap();

        let watcher = FsWatcher::new(Waker::default());
        watcher.watch(&root, vec![root.clone(), sub.clone()], vec![]);
        settle(&watcher);

        std::fs::write(sub.join("a.txt"), "x").unwrap();
        let in_sub = |b: &Batch| b.structural.contains(&sub.join("a.txt"));
        assert!(wait_for(&watcher, in_sub).is_some(), "a new file in a watched folder is reported");

        // `other` is not expanded, so changes inside it are not reported.
        // Events arrive in order, so everything up to the marker is in.
        std::fs::write(other.join("quiet.txt"), "x").unwrap();
        std::fs::write(root.join("marker.txt"), "x").unwrap();
        let touched = |b: &Batch, path: &Path| b.structural.iter().chain(&b.content).any(|x| x == path);
        let seen = wait_for(&watcher, |b| touched(b, &root.join("marker.txt"))).expect("marker event");
        assert!(!seen.iter().any(|b| touched(b, &other.join("quiet.txt"))));

        // Releasing stops events below a folder, and watching again resumes.
        watcher.releaser().release(&sub);
        std::fs::write(sub.join("unseen.txt"), "x").unwrap();
        std::fs::write(root.join("marker2.txt"), "x").unwrap();
        let seen = wait_for(&watcher, |b| touched(b, &root.join("marker2.txt"))).expect("marker event");
        assert!(!seen.iter().any(|b| touched(b, &sub.join("unseen.txt"))));
        watcher.watch(&root, vec![root.clone(), sub.clone()], vec![]);
        settle(&watcher);
        std::fs::write(sub.join("b.txt"), "x").unwrap();
        assert!(wait_for(&watcher, |b| touched(b, &sub.join("b.txt"))).is_some());
    }

    #[test]
    fn git_directory_is_watched_without_being_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        let watcher = FsWatcher::new(Waker::default());
        watcher.watch(&root, vec![root.clone()], vec![]);
        settle(&watcher);

        std::fs::write(root.join(".git").join("index.lock"), "x").unwrap();
        std::fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(wait_for(&watcher, |b| b.git).is_some(), "a HEAD change is a git event");
    }

    #[test]
    fn recreated_folder_can_be_rewatched() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let watcher = FsWatcher::new(Waker::default());
        watcher.watch(&root, vec![root.clone(), sub.clone()], vec![]);
        settle(&watcher);

        std::fs::remove_dir(&sub).unwrap();
        std::fs::create_dir(&sub).unwrap();
        assert!(wait_for(&watcher, |b| b.identity.contains(&sub)).is_some());

        watcher.watch(&root, vec![root.clone(), sub.clone()], vec![sub.clone()]);
        settle(&watcher);
        std::fs::write(sub.join("again.txt"), "x").unwrap();
        assert!(wait_for(&watcher, |b| b.structural.contains(&sub.join("again.txt"))).is_some());
    }
}
