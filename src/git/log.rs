//! Commit history: `git log` record parsing, a paced streaming reader, commit
//! details and changed-file lists.

use super::cli::{concise_error, Git, GitError};
use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;

/// `git log` format: 7 NUL-terminated fields per commit (with `-z`).
pub const LOG_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%D%x00%s";
const LOG_FIELDS: usize = 7;

/// Kind of a ref decoration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    /// Detached `HEAD`.
    Head,
    Branch,
    Remote,
    Tag,
}

/// A decoration shown next to a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefLabel {
    pub kind: RefKind,
    /// Short name (`main`, `origin/main`, `v1.0`, `HEAD`).
    pub name: String,
    /// The checked-out branch (`HEAD -> main`).
    pub current: bool,
}

/// Parse a `%D` decoration list produced with `--decorate=full`.
pub fn parse_refs(d: &str) -> Vec<RefLabel> {
    let mut out = Vec::new();
    for part in d.split(", ").map(str::trim).filter(|p| !p.is_empty()) {
        let (full, current) = match part.strip_prefix("HEAD -> ") {
            Some(r) => (r, true),
            None => (part, false),
        };
        let label = |kind, name: &str| RefLabel { kind, name: name.to_string(), current };
        if full == "HEAD" {
            out.push(label(RefKind::Head, "HEAD"));
        } else if let Some(t) = full.strip_prefix("tag: ") {
            out.push(label(RefKind::Tag, t.strip_prefix("refs/tags/").unwrap_or(t)));
        } else if let Some(b) = full.strip_prefix("refs/heads/") {
            out.push(label(RefKind::Branch, b));
        } else if let Some(r) = full.strip_prefix("refs/remotes/") {
            // `origin/HEAD` is a symbolic pointer, not interesting.
            if !r.ends_with("/HEAD") {
                out.push(label(RefKind::Remote, r));
            }
        } else if let Some(t) = full.strip_prefix("refs/tags/") {
            out.push(label(RefKind::Tag, t));
        }
        // refs/stash, notes, etc. are skipped.
    }
    // Current branch first, then branches, remotes, tags.
    out.sort_by_key(|r| (!r.current, r.kind as u8));
    out
}

/// One commit as listed in history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Author time, seconds since the epoch.
    pub time: i64,
    pub refs: Vec<RefLabel>,
    pub subject: String,
    /// Lower-cased "subject author email hash" for filtering.
    haystack: String,
}

impl Commit {
    /// Build a commit (precomputes the filter haystack).
    pub fn new(hash: &str, parents: &[&str], author: &str, email: &str, time: i64, refs: Vec<RefLabel>, subject: &str) -> Self {
        let haystack = format!("{subject}\n{author}\n{email}\n{hash}").to_lowercase();
        Commit {
            hash: hash.to_string(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            author: author.to_string(),
            email: email.to_string(),
            time,
            refs,
            subject: subject.to_string(),
            haystack,
        }
    }

    /// Case-insensitive substring match on subject, author, email or hash.
    /// `query` must already be lower-cased.
    pub fn matches(&self, query_lower: &str) -> bool {
        query_lower.is_empty() || self.haystack.contains(query_lower)
    }

    /// More than one parent.
    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// Lower-case and trim a filter query.
pub fn normalize_query(q: &str) -> String {
    q.trim().to_lowercase()
}

/// Incremental parser for NUL-separated log fields.
#[derive(Default)]
pub struct LogParser {
    fields: Vec<String>,
}

impl LogParser {
    /// Feed one field (without its NUL). Returns a commit when complete.
    pub fn push_field(&mut self, field: &[u8]) -> Option<Commit> {
        let mut s = String::from_utf8_lossy(field).into_owned();
        if self.fields.is_empty() {
            // Defensive: tolerate a stray newline separator between records.
            s = s.trim_start_matches('\n').to_string();
            if s.is_empty() {
                return None;
            }
        }
        self.fields.push(s);
        if self.fields.len() < LOG_FIELDS {
            return None;
        }
        let f = std::mem::take(&mut self.fields);
        let parents: Vec<&str> = f[1].split_whitespace().collect();
        let time = f[4].trim().parse().unwrap_or(0);
        Some(Commit::new(f[0].trim(), &parents, &f[2], &f[3], time, parse_refs(&f[5]), &f[6]))
    }

    /// Parse a complete output buffer.
    pub fn parse_all(out: &[u8]) -> Vec<Commit> {
        let mut p = LogParser::default();
        out.split(|b| *b == 0).filter_map(|f| p.push_field(f)).collect()
    }
}

/// Revisions listed in history: all branches, tags and remotes, plus HEAD
/// when it points at a commit (it may be unborn or detached).
pub fn history_revs(git: &Git) -> Vec<String> {
    let mut revs = vec!["--branches".to_string(), "--tags".to_string(), "--remotes".to_string()];
    if git.run(["rev-parse", "--verify", "-q", "HEAD^{commit}"]).is_ok() {
        revs.push("HEAD".to_string());
    }
    revs
}

/// Messages from a [`LogStream`].
#[derive(Debug)]
pub enum LogEvent {
    Batch(Vec<Commit>),
    /// All commits were delivered.
    Done,
    Error(String),
}

/// What a [`LogStream`] delivers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamMode {
    /// Batches of `chunk` commits; after each batch the reader pauses until
    /// [`LogStream::request_more`] is called.
    Paged { chunk: usize },
    /// Scan the whole history, delivering only commits matching `query`
    /// (lower-cased, see [`Commit::matches`]); stops after `max_hits`.
    Search { query: String, max_hits: usize },
}

/// Streams `git log` from one long-lived process. In paged mode only what's
/// needed gets parsed (git simply blocks on the full pipe); in search mode
/// filtering happens on the reader thread so memory stays bounded.
/// Dropping the stream kills the process.
pub struct LogStream {
    rx: Receiver<LogEvent>,
    more: Sender<()>,
    child: Arc<Mutex<ChildSlot>>,
}

#[derive(Default)]
struct ChildSlot {
    child: Option<Child>,
    cancelled: bool,
}

impl LogStream {
    /// Start `git log --topo-order` over [`history_revs`] in `dir`.
    pub fn start(dir: PathBuf, mode: StreamMode, repaint: Option<egui::Context>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let (more, more_rx) = crossbeam_channel::unbounded();
        let child: Arc<Mutex<ChildSlot>> = Arc::default();
        let slot = child.clone();
        let spawned = std::thread::Builder::new().name("git-log".into()).spawn(move || {
            let result = stream_log(&dir, &mode, &slot, &tx, &more_rx, &repaint);
            if let Err(e) = result {
                let _ = tx.send(LogEvent::Error(e));
            }
            if let Some(ctx) = &repaint {
                ctx.request_repaint();
            }
            kill_slot(&slot);
        });
        if let Err(e) = spawned {
            log::error!("cannot spawn git log thread: {e}");
        }
        LogStream { rx, more, child }
    }

    /// Ask for the next batch (paced mode).
    pub fn request_more(&self) {
        let _ = self.more.send(());
    }

    /// Next pending event, if any.
    pub fn try_recv(&self) -> Option<LogEvent> {
        self.rx.try_recv().ok()
    }
}

impl Drop for LogStream {
    fn drop(&mut self) {
        let mut slot = self.child.lock();
        slot.cancelled = true;
        if let Some(mut c) = slot.child.take() {
            let _ = c.kill();
            // Reap on a helper thread: never block the UI.
            let _ = std::thread::Builder::new().name("git-reap".into()).spawn(move || {
                let _ = c.wait();
            });
        }
    }
}

fn kill_slot(slot: &Mutex<ChildSlot>) {
    if let Some(mut c) = slot.lock().child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn stream_log(
    dir: &std::path::Path,
    mode: &StreamMode,
    slot: &Mutex<ChildSlot>,
    tx: &Sender<LogEvent>,
    more_rx: &Receiver<()>,
    repaint: &Option<egui::Context>,
) -> Result<(), String> {
    let git = Git::new(dir);
    let mut args: Vec<String> = ["log", "--topo-order", "-z", "--decorate=full", LOG_FORMAT]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend(history_revs(&git));
    args.push("--".into());
    let (chunk, paced, query, max_hits) = match mode {
        StreamMode::Paged { chunk } => ((*chunk).max(1), true, None, usize::MAX),
        StreamMode::Search { query, max_hits } => (200, false, Some(query.as_str()), *max_hits),
    };

    let mut child = git.spawn(&args).map_err(|e| e.to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    {
        let mut s = slot.lock();
        if s.cancelled {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        s.child = Some(child);
    }
    let err_handle = stderr.map(|mut e| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = e.read_to_end(&mut buf);
            buf
        })
    });
    let Some(stdout) = stdout else { return Err("git log: no output pipe".into()) };
    let mut reader = BufReader::with_capacity(64 * 1024, stdout);
    let mut parser = LogParser::default();
    let mut batch = Vec::with_capacity(chunk);
    let mut field = Vec::new();
    let mut hits = 0usize;
    let send = |ev: LogEvent| -> bool {
        let ok = tx.send(ev).is_ok();
        if let Some(ctx) = repaint {
            ctx.request_repaint();
        }
        ok
    };
    loop {
        field.clear();
        let n = reader.read_until(0, &mut field).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if field.last() == Some(&0) {
            field.pop();
        }
        if let Some(c) = parser.push_field(&field) {
            if query.is_some_and(|q| !c.matches(q)) {
                continue;
            }
            batch.push(c);
            hits += 1;
            if hits >= max_hits {
                break;
            }
            if batch.len() >= chunk {
                if !send(LogEvent::Batch(std::mem::take(&mut batch))) {
                    return Ok(());
                }
                if paced && more_rx.recv().is_err() {
                    return Ok(());
                }
            }
        }
    }
    if !batch.is_empty() && !send(LogEvent::Batch(batch)) {
        return Ok(());
    }
    if hits >= max_hits {
        // Enough results: stop git and report completion.
        kill_slot(slot);
        send(LogEvent::Done);
        return Ok(());
    }
    // Take the child out so `Drop` never waits on this lock while we reap.
    let child = slot.lock().child.take();
    let status = child.map(|mut c| c.wait());
    let stderr = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    match status {
        Some(Ok(st)) if !st.success() => Err(concise_error(&stderr, b"", st.code())),
        _ => {
            send(LogEvent::Done);
            Ok(())
        }
    }
}

/// Full details of one commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitDetails {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// `2024-01-02 10:11:12 +0100`
    pub author_date: String,
    pub committer: String,
    pub committer_email: String,
    pub committer_date: String,
    pub message: String,
    pub files: Vec<ChangedFile>,
}

/// `git show -s` format for [`parse_details`].
pub const DETAILS_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%ae%x00%ai%x00%cn%x00%ce%x00%ci%x00%B";

/// Parse output of `git show -s DETAILS_FORMAT`.
pub fn parse_details(out: &[u8]) -> Option<CommitDetails> {
    let text = String::from_utf8_lossy(out);
    let f: Vec<&str> = text.splitn(9, '\0').collect();
    if f.len() < 9 || f[0].trim().is_empty() {
        return None;
    }
    Some(CommitDetails {
        hash: f[0].trim().to_string(),
        parents: f[1].split_whitespace().map(str::to_string).collect(),
        author: f[2].to_string(),
        email: f[3].to_string(),
        author_date: f[4].to_string(),
        committer: f[5].to_string(),
        committer_email: f[6].to_string(),
        committer_date: f[7].to_string(),
        message: f[8].replace("\r\n", "\n").trim_end().to_string(),
        files: Vec::new(),
    })
}

/// A file touched by a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub letter: char,
    pub path: String,
    pub orig_path: Option<String>,
}

/// Parse `--name-status -z` output (`M\0path\0R100\0old\0new\0`).
pub fn parse_name_status(out: &[u8]) -> Vec<ChangedFile> {
    let mut it = out.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned());
    let mut files = Vec::new();
    while let Some(status) = it.next() {
        let status = status.trim_start_matches('\n');
        let Some(letter) = status.chars().next() else { continue };
        if !letter.is_ascii_uppercase() {
            continue;
        }
        if matches!(letter, 'R' | 'C') {
            let (Some(old), Some(new)) = (it.next(), it.next()) else { break };
            if old.is_empty() || new.is_empty() {
                break;
            }
            files.push(ChangedFile { letter, path: new, orig_path: Some(old) });
        } else {
            let Some(path) = it.next().filter(|p| !p.is_empty()) else { break };
            files.push(ChangedFile { letter, path, orig_path: None });
        }
    }
    files
}

/// Load details + changed files for `hash`. Merges list changes against
/// their first parent.
pub fn load_details(git: &Git, hash: &str) -> Result<CommitDetails, GitError> {
    let out = git.run(["show", "-s", DETAILS_FORMAT, hash, "--"])?;
    let mut d = parse_details(&out).ok_or_else(|| GitError::Failed("Unexpected git show output".into()))?;
    let files = match d.parents.first() {
        Some(p) if d.parents.len() > 1 => git.run(["diff-tree", "-r", "-z", "--name-status", "-M", p.as_str(), hash, "--"])?,
        _ => git.run(["diff-tree", "-r", "-z", "--name-status", "-M", "--no-commit-id", "--root", hash, "--"])?,
    };
    d.files = parse_name_status(&files);
    Ok(d)
}

/// Common `git diff` options producing parseable, applicable output
/// regardless of user configuration.
pub const DIFF_OPTS: [&str; 6] = [
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-relative",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// The patch of one file in a commit (vs. first parent; root commits vs. empty).
pub fn commit_file_diff(git: &Git, details: &CommitDetails, file: &ChangedFile) -> Result<Vec<u8>, GitError> {
    let mut args: Vec<String> = Vec::new();
    match details.parents.first() {
        Some(p) => {
            args.push("diff".into());
            args.extend(DIFF_OPTS.iter().map(|s| s.to_string()));
            args.extend(["-M".to_string(), p.clone(), details.hash.clone()]);
        }
        None => {
            args.extend(["show".to_string(), "--format=".to_string()]);
            args.extend(DIFF_OPTS.iter().map(|s| s.to_string()));
            args.push(details.hash.clone());
        }
    }
    args.push("--".into());
    if let Some(o) = &file.orig_path {
        args.push(o.clone());
    }
    args.push(file.path.clone());
    git.run(&args)
}

/// "3 hours ago" style relative time.
pub fn relative_time(now: i64, then: i64) -> String {
    let d = now - then;
    if d < 45 {
        return "just now".into();
    }
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    const MIN: i64 = 60;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    if d < HOUR {
        plural((d / MIN).max(1), "minute")
    } else if d < DAY {
        plural(d / HOUR, "hour")
    } else if d < 7 * DAY {
        plural(d / DAY, "day")
    } else if d < 30 * DAY {
        plural(d / (7 * DAY), "week")
    } else if d < 365 * DAY {
        plural((d / (30 * DAY)).max(1), "month")
    } else {
        plural(d / (365 * DAY), "year")
    }
}

/// Seconds since the epoch, now.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn refs() {
        let r = parse_refs("HEAD -> refs/heads/main, tag: refs/tags/v1.0, refs/remotes/origin/main, refs/remotes/origin/HEAD, refs/heads/dev, refs/stash");
        let got: Vec<(RefKind, &str, bool)> = r.iter().map(|r| (r.kind, r.name.as_str(), r.current)).collect();
        assert_eq!(
            got,
            vec![
                (RefKind::Branch, "main", true),
                (RefKind::Branch, "dev", false),
                (RefKind::Remote, "origin/main", false),
                (RefKind::Tag, "v1.0", false),
            ]
        );
        let r = parse_refs("HEAD, refs/heads/x/y");
        assert_eq!(r[0].kind, RefKind::Head);
        assert_eq!(r[1].name, "x/y");
        assert!(parse_refs("").is_empty());
    }

    #[test]
    fn log_records() {
        let out = b"aaa\0bbb ccc\0Ann\0ann@x\x001700000000\0HEAD -> refs/heads/main\0Merge things\0\
bbb\0\0Bob\0bob@x\x001600000000\0\0Root \xc3\xa9\0";
        let c = LogParser::parse_all(out);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].parents, vec!["bbb", "ccc"]);
        assert!(c[0].is_merge());
        assert_eq!(c[0].refs[0].name, "main");
        assert_eq!(c[1].parents.len(), 0);
        assert_eq!(c[1].subject, "Root é");
        assert_eq!(c[1].time, 1_600_000_000);
        assert!(c[1].matches(&normalize_query(" ROOT É ")));
        assert!(c[1].matches("bob@"));
        assert!(c[0].matches("aa"));
        assert!(!c[0].matches("zzz"));
        // Missing trailing NUL / partial record is ignored.
        assert_eq!(LogParser::parse_all(b"aaa\0bbb").len(), 0);
    }

    #[test]
    fn name_status() {
        let out = b"M\0src/a.rs\0R087\0old.txt\0new name.txt\0A\0\xc3\xbc.txt\0D\0gone\0C100\0x\0y\0";
        let f = parse_name_status(out);
        assert_eq!(f.len(), 5);
        assert_eq!(f[1], ChangedFile { letter: 'R', path: "new name.txt".into(), orig_path: Some("old.txt".into()) });
        assert_eq!(f[2].path, "ü.txt");
        assert_eq!(f[4].letter, 'C');
        assert!(parse_name_status(b"").is_empty());
        assert!(parse_name_status(b"R100\0only-one\0").is_empty());
    }

    #[test]
    fn details() {
        let d = parse_details(b"abc\0p1 p2\0A\0a@x\x002024-01-02 10:11:12 +0100\0C\0c@x\x002024-01-03 10:11:12 +0100\0Subject\r\n\r\nBody\n\n").unwrap();
        assert_eq!(d.parents, vec!["p1", "p2"]);
        assert_eq!(d.message, "Subject\n\nBody");
        assert!(parse_details(b"garbage").is_none());
    }

    #[test]
    fn relative() {
        let now = 1_000_000_000;
        assert_eq!(relative_time(now, now), "just now");
        assert_eq!(relative_time(now, now + 100), "just now");
        assert_eq!(relative_time(now, now - 60), "1 minute ago");
        assert_eq!(relative_time(now, now - 3600 * 3), "3 hours ago");
        assert_eq!(relative_time(now, now - 86400), "1 day ago");
        assert_eq!(relative_time(now, now - 86400 * 14), "2 weeks ago");
        assert_eq!(relative_time(now, now - 86400 * 61), "2 months ago");
        assert_eq!(relative_time(now, now - 86400 * 365 * 3), "3 years ago");
    }

    fn drain(stream: &LogStream, paced: bool) -> (Vec<Commit>, Option<String>) {
        let mut all = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline, "timeout");
            match stream.try_recv() {
                Some(LogEvent::Batch(b)) => {
                    all.extend(b);
                    if paced {
                        stream.request_more();
                    }
                }
                Some(LogEvent::Done) => return (all, None),
                Some(LogEvent::Error(e)) => return (all, Some(e)),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    #[test]
    fn stream_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Empty repo: no commits, no error.
        let g = init_repo(root);
        let s = LogStream::start(root.to_path_buf(), StreamMode::Paged { chunk: 3 }, None);
        assert_eq!(drain(&s, true), (vec![], None));

        for i in 0..7 {
            write(root, "f.txt", &format!("{i}\n"));
            commit_all(&g, &format!("commit {i}"));
        }
        g.run(["tag", "v1"]).unwrap();
        let s = LogStream::start(root.to_path_buf(), StreamMode::Paged { chunk: 3 }, None);
        let (commits, err) = drain(&s, true);
        assert_eq!(err, None);
        assert_eq!(commits.len(), 7);
        assert_eq!(commits[0].subject, "commit 6");
        assert!(commits[0].refs.iter().any(|r| r.kind == RefKind::Tag && r.name == "v1"));
        assert!(commits[0].refs.iter().any(|r| r.current && r.name == "main"));
        assert_eq!(commits[6].parents.len(), 0);

        let head = stdout(&g, &["rev-parse", "HEAD"]);
        let d = load_details(&g, head.trim()).unwrap();
        assert_eq!(d.message, "commit 6");
        assert_eq!(d.files, vec![ChangedFile { letter: 'M', path: "f.txt".into(), orig_path: None }]);
        let patch = commit_file_diff(&g, &d, &d.files[0]).unwrap();
        let fd = super::super::diff::parse_diff(&patch);
        assert_eq!(fd[0].stats(), (1, 1));

        // Root commit diff (no parent).
        let root_hash = commits[6].hash.clone();
        let d = load_details(&g, &root_hash).unwrap();
        assert_eq!(d.files.len(), 1);
        let fd = super::super::diff::parse_diff(&commit_file_diff(&g, &d, &d.files[0]).unwrap());
        assert!(fd[0].new_file);

        // Search mode: only matches, capped.
        let s = LogStream::start(
            root.to_path_buf(),
            StreamMode::Search { query: normalize_query("COMMIT"), max_hits: 4 },
            None,
        );
        let (hits, err) = drain(&s, false);
        assert_eq!((hits.len(), err), (4, None));
        let s = LogStream::start(root.to_path_buf(), StreamMode::Search { query: "commit 3".into(), max_hits: 100 }, None);
        let (hits, _) = drain(&s, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject, "commit 3");

        // Dropping a paced stream mid-way kills git promptly.
        let s = LogStream::start(root.to_path_buf(), StreamMode::Paged { chunk: 1 }, None);
        std::thread::sleep(Duration::from_millis(100));
        drop(s);
    }
}
