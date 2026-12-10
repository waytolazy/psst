//! File-level and repository-level git operations (blocking; run them on a
//! background thread).

use super::cli::{chunk_paths, os_string_from_bytes, Git, GitError};
use super::remote::{pick_remote, push_args, upstream_remote};
use super::status::{BranchInfo, FileChange, Section};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::time::Duration;

/// Commit hooks (linters, tests) may legitimately take a while.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(900);

/// Stage paths (additions, modifications and deletions).
pub fn stage<P: AsRef<OsStr>>(git: &Git, paths: &[P]) -> Result<(), GitError> {
    git.run_paths(&["add", "-A"], paths)
}

/// Remove paths from the index, back to HEAD (works before the first commit).
pub fn unstage<P: AsRef<OsStr>>(git: &Git, paths: &[P]) -> Result<(), GitError> {
    git.run_paths(&["reset", "-q"], paths)
}

/// Entries among `paths` that are intent-to-add (`git add -N`): the index
/// holds an empty placeholder for them, so `checkout` would blank the file.
fn intent_to_add<P: AsRef<OsStr>>(git: &Git, paths: &[P]) -> Result<Vec<OsString>, GitError> {
    let mut found = Vec::new();
    for chunk in chunk_paths(paths, 6000) {
        let mut args: Vec<&OsStr> = ["diff", "--name-only", "--diff-filter=A", "-z", "--"].iter().map(OsStr::new).collect();
        args.extend(chunk.iter().map(AsRef::as_ref));
        let out = git.run(&args)?;
        found.extend(out.split(|b| *b == 0).filter(|n| !n.is_empty()).map(os_string_from_bytes));
    }
    Ok(found)
}

/// Revert tracked files in the working tree to their index version.
/// Intent-to-add files have no real index version: they are unstaged and
/// deleted, like untracked files.
pub fn discard_tracked<P: AsRef<OsStr>>(git: &Git, paths: &[P]) -> Result<(), GitError> {
    let added = intent_to_add(git, paths)?;
    if !added.is_empty() {
        git.run_paths(&["rm", "--cached", "-q", "-f"], &added)?;
        git.run_paths(&["clean", "-f", "-q"], &added)?;
    }
    let skip: HashSet<&OsStr> = added.iter().map(OsString::as_os_str).collect();
    let rest: Vec<&OsStr> = paths.iter().map(AsRef::as_ref).filter(|p| !skip.contains(p)).collect();
    if rest.is_empty() {
        return Ok(());
    }
    git.run_paths(&["checkout", "-q"], &rest)
}

/// Delete untracked files.
pub fn clean_untracked<P: AsRef<OsStr>>(git: &Git, paths: &[P]) -> Result<(), GitError> {
    git.run_paths(&["clean", "-f", "-q"], paths)
}

/// Discard working-tree changes of panel entries: untracked files are
/// deleted, tracked ones restored from the index.
pub fn discard(git: &Git, files: &[FileChange]) -> Result<(), GitError> {
    let (untracked, tracked): (Vec<&FileChange>, Vec<&FileChange>) =
        files.iter().partition(|f| f.section == Section::Untracked);
    let tracked: Vec<OsString> = tracked.iter().map(|f| f.git_path()).collect();
    let untracked: Vec<OsString> = untracked.iter().map(|f| f.git_path()).collect();
    if !tracked.is_empty() {
        discard_tracked(git, &tracked)?;
    }
    if !untracked.is_empty() {
        clean_untracked(git, &untracked)?;
    }
    Ok(())
}

/// Every path (both sides of renames) of the given entries, deduplicated.
pub fn paths_of(files: &[FileChange]) -> Vec<OsString> {
    let mut v: Vec<OsString> = files.iter().flat_map(FileChange::git_paths).collect();
    v.sort();
    v.dedup();
    v
}

/// How to commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitMode {
    /// Stage all tracked changes first (`-a`).
    pub all: bool,
    pub amend: bool,
}

/// Commit with `message` (passed via stdin, so any text is safe).
pub fn commit(git: &Git, message: &str, mode: CommitMode) -> Result<(), GitError> {
    let mut args = vec!["commit", "-q"];
    if mode.all {
        args.push("-a");
    }
    if mode.amend {
        args.push("--amend");
    }
    args.extend(["-F", "-"]);
    git.clone().timeout(COMMIT_TIMEOUT).run_input(args, message.as_bytes()).map(|_| ())
}

/// Full message of HEAD (for amending), empty if there is no commit.
pub fn head_message(git: &Git) -> String {
    git.run(["log", "-1", "--format=%B", "HEAD", "--"])
        .map(|o| String::from_utf8_lossy(&o).replace("\r\n", "\n").trim_end().to_string())
        .unwrap_or_default()
}

/// Names of all remotes.
pub fn remotes(git: &Git) -> Result<Vec<String>, GitError> {
    let out = git.run(["remote"])?;
    Ok(String::from_utf8_lossy(&out).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

fn config_get(git: &Git, key: &str) -> Option<String> {
    git.run(["config", "--get", key])
        .ok()
        .map(|o| String::from_utf8_lossy(&o).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `git fetch` from all remotes.
pub fn fetch(git: &Git) -> Result<(), GitError> {
    git.clone().network().run(["fetch", "--all", "--prune"]).map(|_| ())
}

/// Fast-forward-only pull.
pub fn pull(git: &Git) -> Result<(), GitError> {
    git.clone().network().run(["pull", "--ff-only"]).map(|_| ())
}

/// Push the current branch, setting the upstream on first push.
/// Returns a short description of where it went.
pub fn push(git: &Git, branch: &BranchInfo) -> Result<String, GitError> {
    let remotes = remotes(git)?;
    let branch_remote = branch.head.as_deref().and_then(|b| config_get(git, &format!("branch.{b}.remote")));
    let args = push_args(branch.head.as_deref(), branch.upstream.as_deref(), branch_remote.as_deref(), &remotes)
        .map_err(GitError::Failed)?;
    git.clone().network().run(&args)?;
    Ok(match &branch.upstream {
        Some(u) => u.clone(),
        None => format!(
            "{}/{}",
            pick_remote(branch_remote.as_deref(), &remotes).unwrap_or_default(),
            branch.head.as_deref().unwrap_or_default()
        ),
    })
}

/// The remote to use for web links: the upstream's remote, else the
/// branch's configured remote, else `origin`, else the only one.
pub fn web_remote_url(git: &Git) -> Result<String, GitError> {
    let remotes = remotes(git)?;
    let upstream = git
        .run(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"])
        .ok()
        .map(|o| String::from_utf8_lossy(&o).trim().to_string());
    let from_upstream = upstream.as_deref().and_then(|u| upstream_remote(u, &remotes)).map(str::to_string);
    let name = from_upstream
        .or_else(|| pick_remote(None, &remotes))
        .or_else(|| remotes.first().cloned())
        .ok_or_else(|| GitError::Failed("This repository has no remotes".into()))?;
    let url = git.run(["remote", "get-url", &name])?;
    Ok(String::from_utf8_lossy(&url).trim().to_string())
}

/// `git init` in `dir`.
pub fn init(dir: &std::path::Path) -> Result<(), GitError> {
    Git::new(dir).run(["init", "-q"]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::super::status::parse_status;
    use super::*;

    fn status(g: &Git) -> super::super::status::Status {
        parse_status(&g.run(["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).unwrap())
    }

    #[test]
    fn stage_unstage_discard_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);

        // Before the first commit: stage and unstage still work.
        write(root, "a b.txt", "1\n");
        stage(&g, &["a b.txt"]).unwrap();
        assert_eq!(status(&g).count(Section::Staged), 1);
        unstage(&g, &["a b.txt"]).unwrap();
        assert_eq!(status(&g).count(Section::Untracked), 1);

        // Literal pathspecs: a glob-looking name only matches itself.
        write(root, "[x].txt", "x\n");
        write(root, "x.txt", "x\n");
        stage(&g, &["[x].txt"]).unwrap();
        let st = status(&g);
        assert_eq!(st.section(Section::Staged).map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["[x].txt"]);

        commit(&g, "first: ünïcode\n\nbody", CommitMode { all: false, amend: false }).unwrap();
        assert_eq!(head_message(&g), "first: ünïcode\n\nbody");
        stage(&g, &["a b.txt", "x.txt"]).unwrap();
        commit(&g, "second", CommitMode { all: false, amend: false }).unwrap();

        // Commit All stages tracked modifications only.
        write(root, "a b.txt", "2\n");
        write(root, "new.txt", "n\n");
        commit(&g, "third", CommitMode { all: true, amend: false }).unwrap();
        let st = status(&g);
        assert_eq!(st.count(Section::Changes), 0);
        assert_eq!(st.count(Section::Untracked), 1);

        // Amend keeps the commit count and replaces the message.
        let count = |g: &Git| stdout(g, &["rev-list", "--count", "HEAD"]).trim().to_string();
        let before = count(&g);
        commit(&g, "third, amended", CommitMode { all: false, amend: true }).unwrap();
        assert_eq!(count(&g), before);
        assert_eq!(head_message(&g), "third, amended");

        // Nothing to commit → concise error.
        let err = commit(&g, "nothing", CommitMode { all: false, amend: false }).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("nothing"), "{err}");

        // Discard: tracked change reverted, untracked deleted.
        write(root, "a b.txt", "dirty\n");
        let st = status(&g);
        let files: Vec<FileChange> = st.files.iter().filter(|f| f.section != Section::Staged).cloned().collect();
        discard(&g, &files).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a b.txt")).unwrap(), "2\n");
        assert!(!root.join("new.txt").exists());
        assert!(status(&g).files.is_empty());
    }

    #[test]
    fn discard_intent_to_add_deletes_instead_of_blanking() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "tracked.txt", "1\n");
        commit_all(&g, "init");
        write(root, "tracked.txt", "2\n");
        write(root, "new.txt", "hi\n");
        g.run(["add", "-N", "new.txt"]).unwrap();
        let st = status(&g);
        let new = st.files.iter().find(|f| f.path == "new.txt").unwrap();
        assert_eq!((new.section, new.letter), (Section::Changes, 'A'));
        // Discarding both together must not blank new.txt, and must still revert the tracked file.
        let files: Vec<FileChange> = st.files.clone();
        discard(&g, &files).unwrap();
        assert!(!root.join("new.txt").exists());
        assert_eq!(std::fs::read_to_string(root.join("tracked.txt")).unwrap(), "1\n");
        assert!(status(&g).files.is_empty());
    }

    // macOS file systems reject non-UTF-8 names, so only Linux can create them.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_names_are_staged_and_discarded_exactly() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "keep.txt", "1\n");
        commit_all(&g, "init");
        let bad = std::ffi::OsStr::from_bytes(b"bad\xff.txt");
        std::fs::write(root.join(bad), "x").unwrap();
        let st = status(&g);
        let f = st.files.iter().find(|f| f.raw_path.is_some()).expect("raw name kept");
        assert_eq!(f.path, "bad\u{FFFD}.txt");
        stage(&g, &paths_of(std::slice::from_ref(f))).unwrap();
        let st = status(&g);
        assert_eq!(st.count(Section::Staged), 1);
        assert_eq!(st.count(Section::Untracked), 0);
        unstage(&g, &paths_of(&st.files)).unwrap();
        let st = status(&g);
        discard(&g, &st.files).unwrap();
        assert!(!root.join(bad).exists());
    }

    #[test]
    fn unstage_rename_restores_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "old.txt", "content that is long enough to be detected\n");
        commit_all(&g, "init");
        g.run(["mv", "old.txt", "new.txt"]).unwrap();
        let st = status(&g);
        let staged: Vec<FileChange> = st.section(Section::Staged).cloned().collect();
        assert_eq!(staged[0].orig_path.as_deref(), Some("old.txt"));
        unstage(&g, &paths_of(&staged)).unwrap();
        let st = status(&g);
        assert_eq!(st.count(Section::Staged), 0);
        assert!(st.files.iter().any(|f| f.path == "old.txt" && f.letter == 'D'));
        assert!(st.files.iter().any(|f| f.path == "new.txt" && f.letter == '?'));
    }

    #[test]
    fn push_to_bare_remote_sets_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote.git");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        Git::new(dir.path()).run(["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()]).unwrap();
        let g = init_repo(&work);
        write(&work, "f", "1\n");
        commit_all(&g, "c1");

        // No remote yet → friendly error.
        let err = push(&g, &status(&g).branch).unwrap_err();
        assert!(err.to_string().contains("no remotes"), "{err}");

        g.run(["remote", "add", "origin", remote.to_str().unwrap()]).unwrap();
        let st = status(&g);
        assert_eq!(st.branch.upstream, None);
        assert_eq!(push(&g, &st.branch).unwrap(), "origin/main");
        let st = status(&g);
        assert_eq!(st.branch.upstream.as_deref(), Some("origin/main"));
        assert_eq!(st.branch.ahead_behind, Some((0, 0)));

        write(&work, "f", "2\n");
        commit_all(&g, "c2");
        assert_eq!(status(&g).branch.ahead_behind, Some((1, 0)));
        push(&g, &status(&g).branch).unwrap();
        fetch(&g).unwrap();
        pull(&g).unwrap();
        assert_eq!(status(&g).branch.ahead_behind, Some((0, 0)));

        // Web URL for a local-path remote: resolvable remote, but not a web host.
        let url = web_remote_url(&g).unwrap();
        assert!(super::super::remote::web_repo(&url).is_none());
    }
}
