//! Running the `git` CLI: consistent options/environment, stdin piping,
//! timeouts, and concise error messages. Every function here blocks, so call
//! them from background threads only.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Default timeout for local git commands. Generous: huge repos are slow, but
/// a wedged process must not keep a view "busy" forever.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);
/// Network operations (fetch/pull/push) can legitimately take a while.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(600);
/// After git exits, how long we wait for its output pipes to close (they can
/// be held open by a detached grandchild such as `git gc --auto`).
const PIPE_GRACE: Duration = Duration::from_secs(5);

/// Errors from running git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    /// The `git` executable could not be found.
    NotInstalled,
    /// git ran and failed; the message is concise and user-presentable.
    Failed(String),
    /// git did not finish in time and was killed.
    Timeout,
    /// Spawning or talking to the process failed.
    Io(String),
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::NotInstalled => f.write_str("Git is not installed (or not on PATH)"),
            GitError::Failed(m) => f.write_str(m),
            GitError::Timeout => f.write_str("git took too long and was stopped"),
            GitError::Io(m) => write!(f, "git: {m}"),
        }
    }
}

impl std::error::Error for GitError {}

/// Raw result of a git invocation.
#[derive(Debug)]
pub struct GitOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl GitOutput {
    /// Turn a non-zero exit into [`GitError::Failed`].
    pub fn into_result(self) -> Result<Vec<u8>, GitError> {
        if self.status.success() {
            Ok(self.stdout)
        } else {
            Err(GitError::Failed(concise_error(&self.stderr, &self.stdout, self.status.code())))
        }
    }
}

/// A git invocation context: working directory + options.
#[derive(Clone, Debug)]
pub struct Git {
    dir: PathBuf,
    timeout: Duration,
    network: bool,
}

impl Git {
    /// Run git commands in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Git { dir: dir.into(), timeout: LOCAL_TIMEOUT, network: false }
    }

    /// The working directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Configure for remote operations: longer timeout and SSH in batch mode
    /// (so a passphrase/host-key prompt fails instead of hanging invisibly).
    pub fn network(mut self) -> Self {
        self.network = true;
        self.timeout = NETWORK_TIMEOUT;
        self
    }

    /// Override the timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A configured `git` command (not yet spawned). Global options and the
    /// environment are applied; `args` follow.
    pub fn command<I, S>(&self, args: I) -> std::process::Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut c = crate::util::command("git");
        c.current_dir(&self.dir)
            .args(["-c", "core.quotepath=false", "-c", "color.ui=never", "--no-pager"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_MERGE_AUTOEDIT", "no")
            .env("GIT_PAGER", "cat")
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C");
        if self.network && std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
            // Respect a configured core.sshCommand by not overriding it.
            if !self.has_config("core.sshCommand") {
                c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
            }
        }
        c
    }

    fn has_config(&self, key: &str) -> bool {
        let mut c = crate::util::command("git");
        c.current_dir(&self.dir)
            .args(["config", "--get", key])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.status().map(|s| s.success()).unwrap_or(false)
    }

    /// Run and require success; returns stdout.
    pub fn run<I, S>(&self, args: I) -> Result<Vec<u8>, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.output(args, None)?.into_result()
    }

    /// Run with `input` on stdin and require success; returns stdout.
    pub fn run_input<I, S>(&self, args: I, input: &[u8]) -> Result<Vec<u8>, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.output(args, Some(input))?.into_result()
    }

    /// Run `base` followed by `--` and `paths`, splitting `paths` into
    /// several invocations so the command line stays well below OS limits
    /// (Windows: 32K characters).
    pub fn run_paths<P: AsRef<OsStr>>(&self, base: &[&str], paths: &[P]) -> Result<(), GitError> {
        for chunk in chunk_paths(paths, 6000) {
            let mut args: Vec<&OsStr> = base.iter().map(OsStr::new).collect();
            args.push(OsStr::new("--"));
            args.extend(chunk.iter().map(AsRef::as_ref));
            self.run(&args)?;
        }
        Ok(())
    }

    /// Run git, capturing stdout/stderr, without interpreting the exit code.
    pub fn output<I, S>(&self, args: I, input: Option<&[u8]>) -> Result<GitOutput, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.check_dir()?;
        let mut cmd = self.command(args);
        cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(spawn_error)?;
        let deadline = Instant::now() + self.timeout;

        let stdout = read_pipe(child.stdout.take());
        let stderr = read_pipe(child.stderr.take());
        if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
            let data = data.to_vec();
            // A separate thread so a large input can't deadlock against
            // git filling its output pipes.
            let _ = std::thread::Builder::new().name("git-stdin".into()).spawn(move || {
                let _ = stdin.write_all(&data);
            });
        }

        // The reader threads drain both pipes while we wait for git to exit.
        let status = wait_until(&mut child, deadline)?;
        // git has exited. A detached grandchild may still hold the pipes open;
        // keep what arrived within the grace period instead of failing.
        let grace_end = Instant::now() + PIPE_GRACE;
        let out = collect_pipe(&stdout, grace_end);
        let err = collect_pipe(&stderr, grace_end);
        Ok(GitOutput { status, stdout: out, stderr: err })
    }

    /// Spawn git with stdout piped (for streaming large outputs). stderr is
    /// piped too; the caller must drain it.
    pub fn spawn<I, S>(&self, args: I) -> Result<Child, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.check_dir()?;
        let mut cmd = self.command(args);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.spawn().map_err(spawn_error)
    }
}

impl Git {
    /// A missing working directory also makes spawning fail with `NotFound`;
    /// report it as such rather than as "git is not installed".
    fn check_dir(&self) -> Result<(), GitError> {
        if self.dir.is_dir() {
            Ok(())
        } else {
            Err(GitError::Failed(format!("Folder not found: {}", self.dir.display())))
        }
    }
}

fn spawn_error(e: std::io::Error) -> GitError {
    if e.kind() == std::io::ErrorKind::NotFound {
        GitError::NotInstalled
    } else {
        GitError::Io(e.to_string())
    }
}

/// Output chunks from a pipe reader thread; the channel disconnects at end of file.
type PipeRx = crossbeam_channel::Receiver<Vec<u8>>;

/// Drain `pipe` on a thread, sending chunks as they arrive. A pipe that is
/// absent (or whose thread cannot start) reads as empty.
fn read_pipe<R: Read + Send + 'static>(pipe: Option<R>) -> PipeRx {
    let (tx, rx) = crossbeam_channel::unbounded();
    if let Some(mut p) = pipe {
        // If the thread cannot start, `tx` is dropped and the pipe reads as empty.
        let _ = std::thread::Builder::new().name("git-pipe".into()).spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match p.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        });
    }
    rx
}

/// Collect a pipe's output until it closes or `until` passes, whichever is first.
/// Output still pending at `until` is dropped.
fn collect_pipe(rx: &PipeRx, until: Instant) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(chunk) => out.extend_from_slice(&chunk),
            // End of file, or the grace period is over.
            Err(_) => return out,
        }
    }
}

fn wait_until(child: &mut Child, deadline: Instant) -> Result<ExitStatus, GitError> {
    let mut nap = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Ok(st),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(nap);
                nap = (nap * 2).min(Duration::from_millis(50));
            }
            Ok(None) => return Err(kill(child)),
            Err(e) => return Err(GitError::Io(e.to_string())),
        }
    }
}

fn kill(child: &mut Child) -> GitError {
    let _ = child.kill();
    let _ = child.wait();
    GitError::Timeout
}

/// An OS string holding exactly `bytes` (lossy on platforms where paths are
/// not byte strings).
pub fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

/// Split `paths` into groups whose joined length stays under `max_chars`.
pub fn chunk_paths<P: AsRef<OsStr>>(paths: &[P], max_chars: usize) -> Vec<&[P]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut len = 0;
    for (i, p) in paths.iter().enumerate() {
        let l = p.as_ref().len() + 3;
        if i > start && len + l > max_chars {
            out.push(&paths[start..i]);
            start = i;
            len = 0;
        }
        len += l;
    }
    if start < paths.len() {
        out.push(&paths[start..]);
    }
    out
}

/// Condense git's stderr into a short, user-facing message: drop hints and
/// progress noise, prefer `fatal:`/`error:` lines, cap the length.
pub fn concise_error(stderr: &[u8], stdout: &[u8], code: Option<i32>) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.rsplit('\r').next().unwrap_or(l).trim())
        .filter(|l| !l.is_empty())
        .filter(|l| !l.starts_with("hint:"))
        .collect();
    let strip = |l: &str| -> String {
        let l = l
            .strip_prefix("fatal: ")
            .or_else(|| l.strip_prefix("error: "))
            .unwrap_or(l);
        let mut s = l.to_string();
        if let Some(c) = s.get(..1) {
            let up = c.to_uppercase();
            s.replace_range(..1, &up);
        }
        s
    };
    let important: Vec<String> = lines
        .iter()
        .filter(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .map(|l| strip(l))
        .collect();
    // Otherwise the first line that isn't transfer progress tends to be the
    // explanation ("There is no tracking information…").
    let is_progress = |l: &&str| {
        l.contains('%')
            || ["From ", "To ", "remote: Counting", "remote: Compressing", "remote: Total", "remote: Enumerating"]
                .iter()
                .any(|p| l.starts_with(p))
    };
    let mut msg = if !important.is_empty() {
        important.join(" · ")
    } else if let Some(first) = lines.iter().find(|l| !is_progress(l)).or(lines.last()) {
        strip(first)
    } else {
        // Some commands (e.g. `commit` with nothing to commit) explain on stdout.
        // The summary is the last line, e.g. "nothing added to commit but
        // untracked files present (use "git add" to track)".
        let out = String::from_utf8_lossy(stdout);
        match out.lines().map(str::trim).rfind(|l| !l.is_empty()) {
            Some(l) => match l.find(" (use ") {
                Some(i) if l.ends_with(')') => l[..i].to_string(),
                _ => l.to_string(),
            },
            None => format!("git exited with code {}", code.map_or("?".to_string(), |c| c.to_string())),
        }
    };
    const MAX: usize = 300;
    if msg.chars().count() > MAX {
        msg = msg.chars().take(MAX - 1).collect::<String>() + "…";
    }
    msg
}

/// Paths of a repository, as reported by `git rev-parse`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInfo {
    /// Working tree top-level directory.
    pub toplevel: PathBuf,
    /// The `.git` directory (absolute; may live elsewhere for worktrees).
    pub git_dir: PathBuf,
}

/// Outcome of looking for a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    Repo(RepoInfo),
    /// `dir` is not inside a git work tree.
    NotRepo,
}

/// Find the repository containing `dir`.
pub fn discover(dir: &Path) -> Result<Discovery, GitError> {
    if !dir.is_dir() {
        return Err(GitError::Failed(format!("Folder not found: {}", dir.display())));
    }
    let out = Git::new(dir).output(["rev-parse", "--show-toplevel", "--absolute-git-dir"], None)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("not a git repository") || err.contains("must be run in a work tree") {
            return Ok(Discovery::NotRepo);
        }
        return Err(GitError::Failed(concise_error(&out.stderr, &out.stdout, out.status.code())));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
    match (lines.next(), lines.next()) {
        (Some(top), Some(gd)) if !top.is_empty() && !gd.is_empty() => Ok(Discovery::Repo(RepoInfo {
            toplevel: native_path(top),
            git_dir: native_path(gd),
        })),
        _ => Ok(Discovery::NotRepo),
    }
}

/// Convert a path printed by git (forward slashes, also on Windows) into a
/// native `PathBuf`.
pub fn native_path(s: &str) -> PathBuf {
    Path::new(s).components().collect()
}

/// Absolute path of a repo-relative git path (`a/b.txt`).
pub fn join_repo_path(toplevel: &Path, rel: &str) -> PathBuf {
    let mut p = toplevel.to_path_buf();
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}

/// Repo-relative git path (forward slashes) for `path`, which may be absolute
/// or relative to `toplevel`. Falls back to canonicalized comparison so
/// symlinked roots (macOS `/var` vs `/private/var`) and Windows verbatim
/// prefixes still match. `None` if the path is outside the repository.
pub fn repo_relative(toplevel: &Path, path: &Path) -> Option<String> {
    if path.is_relative() {
        return components_to_git(path);
    }
    if let Some(rel) = path.strip_prefix(toplevel).ok().and_then(components_to_git) {
        return Some(rel);
    }
    let top = canonical(toplevel)?;
    // The file itself may not exist (deleted); canonicalize the closest
    // existing ancestor and re-append the rest.
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Some(c) = canonical(&existing) {
            let mut full = c;
            for t in tail.iter().rev() {
                full.push(t);
            }
            return full.strip_prefix(&top).ok().and_then(components_to_git);
        }
        let name = existing.file_name()?.to_os_string();
        tail.push(name);
        if !existing.pop() {
            return None;
        }
    }
}

fn canonical(p: &Path) -> Option<PathBuf> {
    let c = p.canonicalize().ok()?;
    Some(strip_verbatim(c))
}

/// Remove the `\\?\` prefix Windows adds to canonical paths.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if !rest.starts_with("UNC\\") {
                return PathBuf::from(rest.to_string());
            }
        }
    }
    p
}

fn components_to_git(p: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    //! Helpers for tests that build real repositories.
    use super::Git;
    use std::path::Path;

    /// A fresh repo with a deterministic identity and LF line endings.
    pub fn init_repo(dir: &Path) -> Git {
        let g = Git::new(dir);
        g.run(["init", "-q", "-b", "main"]).expect("git init");
        for (k, v) in [
            ("user.name", "Test User"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.safecrlf", "false"),
        ] {
            g.run(["config", k, v]).expect("git config");
        }
        g
    }

    pub fn write(dir: &Path, rel: &str, content: &str) {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(p, content).expect("write");
    }

    pub fn commit_all(g: &Git, msg: &str) {
        g.run(["add", "-A"]).expect("add");
        g.run(["commit", "-q", "--no-verify", "-m", msg]).expect("commit");
    }

    pub fn stdout(g: &Git, args: &[&str]) -> String {
        String::from_utf8_lossy(&g.run(args).expect("git")).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concise_errors() {
        let e = b"hint: Updates were rejected\nerror: failed to push some refs to 'x'\nhint: blah\n";
        assert_eq!(concise_error(e, b"", Some(1)), "Failed to push some refs to 'x'");
        let e = b"fatal: not a git repository (or any of the parent directories): .git\n";
        assert_eq!(concise_error(e, b"", Some(128)), "Not a git repository (or any of the parent directories): .git");
        assert_eq!(concise_error(b"", b"\nnothing to commit, working tree clean\n", Some(1)), "nothing to commit, working tree clean");
        assert_eq!(
            concise_error(b"", b"On branch main\nUntracked files:\n  x\n\nnothing added to commit but untracked files present (use \"git add\" to track)\n", Some(1)),
            "nothing added to commit but untracked files present"
        );
        assert_eq!(concise_error(b"", b"", Some(3)), "git exited with code 3");
        assert_eq!(concise_error(b"Counting\rremote: oops\n", b"", Some(1)), "Remote: oops");
        let e = b"There is no tracking information for the current branch.\nPlease specify which branch.\n\n    git pull <remote> <branch>\n";
        assert_eq!(concise_error(e, b"", Some(1)), "There is no tracking information for the current branch.");
        assert_eq!(concise_error(b"From x\nremote: Total 3\nweird\n", b"", Some(1)), "Weird");
        let long = format!("fatal: {}", "é".repeat(1000));
        assert_eq!(concise_error(long.as_bytes(), b"", None).chars().count(), 300);
    }

    #[test]
    fn chunks() {
        let paths: Vec<String> = (0..10).map(|i| format!("file{i}")).collect();
        let c = chunk_paths(&paths, 20);
        assert!(c.len() > 1);
        assert_eq!(c.iter().map(|c| c.len()).sum::<usize>(), 10);
        assert!(chunk_paths::<String>(&[], 10).is_empty());
        // A single huge path still gets its own chunk.
        let big = vec!["x".repeat(100)];
        assert_eq!(chunk_paths(&big, 10).len(), 1);
    }

    #[test]
    fn relative_paths() {
        let top = std::env::temp_dir().join("psst-repo-rel");
        assert_eq!(repo_relative(&top, &top.join("a").join("b c.txt")).as_deref(), Some("a/b c.txt"));
        assert_eq!(repo_relative(&top, Path::new("src/x.rs")).as_deref(), Some("src/x.rs"));
        assert_eq!(repo_relative(&top, &top), None);
        assert_eq!(join_repo_path(&top, "a/b.txt"), top.join("a").join("b.txt"));
    }

    #[test]
    fn relative_through_symlinked_root() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        let canon = real.canonicalize().unwrap();
        // A path that's spelled differently but resolves inside the repo,
        // including a file that doesn't exist (deleted).
        let odd = real.join("sub").join("..").join("sub").join("gone.txt");
        assert_eq!(repo_relative(&canon, &odd).as_deref(), Some("sub/gone.txt"));
        assert_eq!(repo_relative(&canon, &dir.path().join("elsewhere.txt")), None);
    }

    #[test]
    fn discover_repo_and_not_repo() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(discover(dir.path()).unwrap(), Discovery::NotRepo);
        testutil::init_repo(dir.path());
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        match discover(&dir.path().join("sub")).unwrap() {
            Discovery::Repo(info) => {
                assert_eq!(info.toplevel.canonicalize().unwrap(), dir.path().canonicalize().unwrap());
                assert!(info.git_dir.ends_with(".git"));
            }
            other => panic!("{other:?}"),
        }
        assert!(discover(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn input_and_failure() {
        let dir = tempfile::tempdir().unwrap();
        let g = testutil::init_repo(dir.path());
        let out = g.run_input(["hash-object", "--stdin"], b"hello\n").unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "ce013625030ba8dba906f756967f9e9ca394464a");
        let err = g.run(["rev-parse", "--verify", "nope"]).unwrap_err();
        assert!(matches!(err, GitError::Failed(_)));
        let gone = Git::new(dir.path().join("gone")).run(["status"]).unwrap_err();
        assert!(matches!(gone, GitError::Failed(ref m) if m.starts_with("Folder not found")), "{gone:?}");
    }

    #[cfg(unix)]
    #[test]
    fn successful_command_is_not_timed_out_by_a_background_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let g = testutil::init_repo(dir.path());
        // The shell exits at once, but its background `sleep` keeps the pipes open.
        g.run(["config", "alias.bg", "!sh -c 'sleep 30 &'; echo ok"]).unwrap();
        let t = Instant::now();
        let out = g.clone().timeout(Duration::from_secs(2)).output(["bg"], None);
        let out = out.expect("exit status 0 must count as success");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
        assert!(t.elapsed() < Duration::from_secs(15), "waited for the grandchild: {:?}", t.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills() {
        let dir = tempfile::tempdir().unwrap();
        let g = testutil::init_repo(dir.path());
        // `git hash-object --stdin` waits for stdin; our stdin pipe stays
        // open only while writing, so use a long-running alias instead.
        g.run(["config", "alias.slow", "!sleep 5"]).unwrap();
        let t = Instant::now();
        let r = g.clone().timeout(Duration::from_millis(300)).run(["slow"]);
        assert_eq!(r, Err(GitError::Timeout));
        assert!(t.elapsed() < Duration::from_secs(4));
    }
}
