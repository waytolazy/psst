//! `git status --porcelain=v2 --branch -z` parsing and repository state.

use super::cli::{os_string_from_bytes, GitError, Git, RepoInfo};
use std::ffi::OsString;
use std::path::Path;

/// Which list a change belongs to in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Conflicts,
    Staged,
    Changes,
    Untracked,
}

impl Section {
    /// Display order.
    pub const ALL: [Section; 4] = [Section::Conflicts, Section::Staged, Section::Changes, Section::Untracked];

    /// Section heading.
    pub fn title(self) -> &'static str {
        match self {
            Section::Conflicts => "Merge Conflicts",
            Section::Staged => "Staged Changes",
            Section::Changes => "Changes",
            Section::Untracked => "Untracked",
        }
    }
}

/// One row in the panel: a path with a status letter in a section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Repo-relative path with `/` separators.
    pub path: String,
    /// Source path of a rename/copy.
    pub orig_path: Option<String>,
    /// Exact bytes of `path` when it is not valid UTF-8 (then `path` is only
    /// a lossy display form and must not be handed to git).
    pub raw_path: Option<OsString>,
    /// Same for `orig_path`.
    pub raw_orig_path: Option<OsString>,
    /// `M`, `A`, `D`, `R`, `C`, `T`, `U` (conflict) or `?` (untracked).
    pub letter: char,
    pub section: Section,
}

impl FileChange {
    /// The path exactly as git spelled it.
    pub fn git_path(&self) -> OsString {
        self.raw_path.clone().unwrap_or_else(|| self.path.clone().into())
    }

    /// Every path the change touches, exactly as git spelled it.
    pub fn git_paths(&self) -> Vec<OsString> {
        let mut v = vec![self.git_path()];
        if let Some(o) = &self.orig_path {
            v.push(self.raw_orig_path.clone().unwrap_or_else(|| o.clone().into()));
        }
        v
    }

    /// Long human description of the status letter.
    pub fn describe(&self) -> &'static str {
        match self.letter {
            'M' => "Modified",
            'A' => "Added",
            'D' => "Deleted",
            'R' => "Renamed",
            'C' => "Copied",
            'T' => "Type changed",
            'U' => "Conflict",
            '?' => "Untracked",
            _ => "Changed",
        }
    }
}

/// Branch information from the `# branch.*` headers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchInfo {
    /// Current commit; `None` before the first commit.
    pub oid: Option<String>,
    /// Branch name; `None` when HEAD is detached.
    pub head: Option<String>,
    /// e.g. `origin/main`.
    pub upstream: Option<String>,
    /// Commits ahead/behind upstream; `None` if there's no upstream or it's gone.
    pub ahead_behind: Option<(u32, u32)>,
}

impl BranchInfo {
    /// `main`, or `HEAD@1a2b3c4` when detached.
    pub fn label(&self) -> String {
        match (&self.head, &self.oid) {
            (Some(h), _) => h.clone(),
            (None, Some(oid)) => format!("HEAD@{}", short_hash(oid)),
            (None, None) => "HEAD".to_string(),
        }
    }
}

/// First 7 characters of a hash.
pub fn short_hash(h: &str) -> &str {
    h.get(..7).unwrap_or(h)
}

/// Parsed status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: BranchInfo,
    pub files: Vec<FileChange>,
}

impl Status {
    /// Entries of one section.
    pub fn section(&self, s: Section) -> impl Iterator<Item = &FileChange> {
        self.files.iter().filter(move |f| f.section == s)
    }
    /// Number of entries in a section.
    pub fn count(&self, s: Section) -> usize {
        self.section(s).count()
    }
    /// Number of distinct changed paths (a file both staged and modified counts once).
    pub fn changed_paths(&self) -> usize {
        let mut seen: Vec<&str> = self.files.iter().map(|f| f.path.as_str()).collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    }
}

/// `+2 -1` → `(2, 1)`.
pub fn parse_ahead_behind(s: &str) -> Option<(u32, u32)> {
    let mut it = s.split_whitespace();
    let a = it.next()?.strip_prefix('+')?.parse().ok()?;
    let b = it.next()?.strip_prefix('-')?.parse().ok()?;
    Some((a, b))
}

/// Parse `git status --porcelain=v2 --branch -z` output.
pub fn parse_status(out: &[u8]) -> Status {
    let mut st = Status::default();
    let mut recs = out.split(|b| *b == 0);
    while let Some(raw) = recs.next() {
        if raw.is_empty() {
            continue;
        }
        let rec = String::from_utf8_lossy(raw);
        if let Some(h) = rec.strip_prefix("# ") {
            let (key, val) = h.split_once(' ').unwrap_or((h, ""));
            match key {
                "branch.oid" => st.branch.oid = (val != "(initial)").then(|| val.to_string()),
                "branch.head" => st.branch.head = (val != "(detached)").then(|| val.to_string()),
                "branch.upstream" => st.branch.upstream = Some(val.to_string()),
                "branch.ab" => st.branch.ahead_behind = parse_ahead_behind(val),
                _ => {}
            }
            continue;
        }
        match raw[0] {
            b'1' => {
                // 1 XY sub mH mI mW hH hI path
                if let Some((head, path)) = split_head(raw, 8) {
                    push_xy(&mut st.files, head[1], Name::new(path), None);
                }
            }
            b'2' => {
                // 2 XY sub mH mI mW hH hI Xscore path NUL origPath
                let orig = recs.next().filter(|o| !o.is_empty());
                if let Some((head, path)) = split_head(raw, 9) {
                    push_xy(&mut st.files, head[1], Name::new(path), orig.map(Name::new));
                }
            }
            b'u' => {
                // u XY sub m1 m2 m3 mW h1 h2 h3 path
                if let Some((_, path)) = split_head(raw, 10) {
                    let n = Name::new(path);
                    st.files.push(FileChange {
                        path: n.text,
                        orig_path: None,
                        raw_path: n.raw,
                        raw_orig_path: None,
                        letter: 'U',
                        section: Section::Conflicts,
                    });
                }
            }
            b'?' => {
                if let Some(p) = raw.get(2..) {
                    let n = Name::new(p);
                    st.files.push(FileChange {
                        path: n.text,
                        orig_path: None,
                        raw_path: n.raw,
                        raw_orig_path: None,
                        letter: '?',
                        section: Section::Untracked,
                    });
                }
            }
            _ => {} // '!' ignored entries and anything unknown
        }
    }
    st
}

/// A path from git: display text plus the exact bytes if they aren't UTF-8.
struct Name {
    text: String,
    raw: Option<OsString>,
}

impl Name {
    fn new(bytes: &[u8]) -> Name {
        match std::str::from_utf8(bytes) {
            Ok(s) => Name { text: s.to_string(), raw: None },
            Err(_) => Name { text: String::from_utf8_lossy(bytes).into_owned(), raw: Some(os_string_from_bytes(bytes)) },
        }
    }
}

/// Split off `n` space-separated leading fields; the rest (which may itself
/// contain spaces) is the path.
fn split_head(rec: &[u8], n: usize) -> Option<(Vec<&str>, &[u8])> {
    let mut rest = rec;
    let mut head = Vec::with_capacity(n);
    for _ in 0..n {
        let i = rest.iter().position(|b| *b == b' ')?;
        head.push(std::str::from_utf8(&rest[..i]).unwrap_or(""));
        rest = &rest[i + 1..];
    }
    Some((head, rest))
}

fn push_xy(files: &mut Vec<FileChange>, xy: &str, path: Name, orig: Option<Name>) {
    let mut chars = xy.chars();
    let (x, y) = (chars.next().unwrap_or('.'), chars.next().unwrap_or('.'));
    let mut entry = |letter: char, section: Section, renames: bool| {
        let (orig_path, raw_orig_path) = match orig.as_ref().filter(|_| renames) {
            Some(o) => (Some(o.text.clone()), o.raw.clone()),
            None => (None, None),
        };
        files.push(FileChange { path: path.text.clone(), orig_path, raw_path: path.raw.clone(), raw_orig_path, letter, section });
    };
    if x != '.' {
        entry(x, Section::Staged, matches!(x, 'R' | 'C'));
    }
    if y != '.' {
        // Worktree-side renames only happen for intent-to-add entries.
        entry(y, Section::Changes, matches!(y, 'R' | 'C'));
    }
}

/// An operation in progress in the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoState {
    Normal,
    Merging,
    /// Rebasing, with the branch being rebased if known.
    Rebasing(Option<String>),
    CherryPicking,
    Reverting,
    Bisecting,
}

impl RepoState {
    /// Short uppercase badge text, `None` when nothing is in progress.
    pub fn label(&self) -> Option<String> {
        match self {
            RepoState::Normal => None,
            RepoState::Merging => Some("MERGING".into()),
            RepoState::Rebasing(Some(b)) => Some(format!("REBASING {b}")),
            RepoState::Rebasing(None) => Some("REBASING".into()),
            RepoState::CherryPicking => Some("CHERRY-PICKING".into()),
            RepoState::Reverting => Some("REVERTING".into()),
            RepoState::Bisecting => Some("BISECTING".into()),
        }
    }
}

/// Inspect marker files in the git dir.
pub fn detect_state(git_dir: &Path) -> RepoState {
    for d in ["rebase-merge", "rebase-apply"] {
        let dir = git_dir.join(d);
        if dir.is_dir() && (d == "rebase-merge" || !dir.join("applying").exists()) {
            let name = std::fs::read_to_string(dir.join("head-name"))
                .ok()
                .map(|s| s.trim().trim_start_matches("refs/heads/").to_string())
                .filter(|s| !s.is_empty() && s != "detached HEAD");
            return RepoState::Rebasing(name);
        }
    }
    if git_dir.join("MERGE_HEAD").exists() {
        RepoState::Merging
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        RepoState::CherryPicking
    } else if git_dir.join("REVERT_HEAD").exists() {
        RepoState::Reverting
    } else if git_dir.join("BISECT_LOG").exists() {
        RepoState::Bisecting
    } else {
        RepoState::Normal
    }
}

/// Run status for a repo.
pub fn read_status(repo: &RepoInfo) -> Result<(Vec<u8>, Status), GitError> {
    let out = Git::new(&repo.toplevel).run([
        "--no-optional-locks",
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=dirty",
    ])?;
    let st = parse_status(&out);
    Ok((out, st))
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::*;

    #[test]
    fn ahead_behind() {
        assert_eq!(parse_ahead_behind("+2 -1"), Some((2, 1)));
        assert_eq!(parse_ahead_behind("+0 -0"), Some((0, 0)));
        assert_eq!(parse_ahead_behind("+12 -345"), Some((12, 345)));
        assert_eq!(parse_ahead_behind("2 1"), None);
        assert_eq!(parse_ahead_behind(""), None);
        assert_eq!(parse_ahead_behind("+x -1"), None);
    }

    #[test]
    fn parse_synthetic() {
        let out = b"# branch.oid 1234567890abcdef\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa bbb src/my file.rs\0\
1 MM N... 100644 100644 100644 aaa bbb both.txt\0\
2 R. N... 100644 100644 100644 aaa bbb R100 new name.txt\0old name.txt\0\
u UU N... 100644 100644 100644 100644 a b c conflict \xc3\xa9.txt\0\
? dir/untracked \xe2\x9c\x93.txt\0\
! ignored.log\0";
        let st = parse_status(out);
        assert_eq!(st.branch.head.as_deref(), Some("main"));
        assert_eq!(st.branch.oid.as_deref(), Some("1234567890abcdef"));
        assert_eq!(st.branch.upstream.as_deref(), Some("origin/main"));
        assert_eq!(st.branch.ahead_behind, Some((2, 1)));
        assert_eq!(st.branch.label(), "main");
        let s = |p: &str, o: Option<&str>, l: char, section| FileChange {
            path: p.into(),
            orig_path: o.map(Into::into),
            raw_path: None,
            raw_orig_path: None,
            letter: l,
            section,
        };
        assert_eq!(
            st.files,
            vec![
                s("src/my file.rs", None, 'M', Section::Changes),
                s("both.txt", None, 'M', Section::Staged),
                s("both.txt", None, 'M', Section::Changes),
                s("new name.txt", Some("old name.txt"), 'R', Section::Staged),
                s("conflict é.txt", None, 'U', Section::Conflicts),
                s("dir/untracked ✓.txt", None, '?', Section::Untracked),
            ]
        );
        assert_eq!(st.changed_paths(), 5);
        assert_eq!(st.count(Section::Changes), 2);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_keep_their_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let out = b"1 .M N... 100644 100644 100644 aaa bbb bad \xff name.txt\0? un\xfe.txt\0\
2 R. N... 100644 100644 100644 aaa bbb R100 new\xff.txt\0old\xfe.txt\0";
        let st = parse_status(out);
        assert_eq!(st.files.len(), 3);
        assert_eq!(st.files[0].path, "bad \u{FFFD} name.txt");
        assert_eq!(st.files[0].git_path().as_bytes(), b"bad \xff name.txt");
        assert_eq!(st.files[1].git_path().as_bytes(), b"un\xfe.txt");
        let both = st.files[2].git_paths();
        assert_eq!((both[0].as_bytes(), both[1].as_bytes()), (&b"new\xff.txt"[..], &b"old\xfe.txt"[..]));
        // Valid names carry no raw copy.
        assert!(parse_status(b"? ok.txt\0").files[0].raw_path.is_none());
    }

    #[test]
    fn detached_and_initial() {
        let st = parse_status(b"# branch.oid abcdef0123456789\0# branch.head (detached)\0");
        assert_eq!(st.branch.head, None);
        assert_eq!(st.branch.label(), "HEAD@abcdef0");
        let st = parse_status(b"# branch.oid (initial)\0# branch.head main\0");
        assert_eq!(st.branch.oid, None);
        assert_eq!(st.branch.label(), "main");
        assert_eq!(parse_status(b""), Status::default());
        // Truncated / garbage records never panic.
        let st = parse_status(b"1 .M\0" as &[u8]);
        assert!(st.files.is_empty());
        let st = parse_status(b"2 R. N... 1 1 1 a b R100 x\0");
        assert_eq!(st.files.len(), 1);
        assert_eq!(st.files[0].orig_path, None);
    }

    #[test]
    fn real_repo_status() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "keep.txt", "a\n");
        write(root, "old name.txt", "rename me\nlots of content here\n");
        write(root, "ünï/çødé.txt", "x\n");
        write(root, "conflict.txt", "base\n");
        commit_all(&g, "init");

        // Conflict on conflict.txt.
        g.run(["checkout", "-q", "-b", "other"]).unwrap();
        write(root, "conflict.txt", "theirs\n");
        commit_all(&g, "theirs");
        g.run(["checkout", "-q", "main"]).unwrap();
        write(root, "conflict.txt", "ours\n");
        commit_all(&g, "ours");
        assert!(g.run(["merge", "-q", "other"]).is_err());

        g.run(["mv", "old name.txt", "new name.txt"]).unwrap();
        write(root, "keep.txt", "b\n");
        write(root, "ünï/çødé.txt", "y\n");
        g.run(["add", "ünï/çødé.txt"]).unwrap();
        write(root, "ünï/çødé.txt", "z\n");
        write(root, "new dir/with space.txt", "u\n");

        let repo = match super::super::cli::discover(root).unwrap() {
            super::super::cli::Discovery::Repo(r) => r,
            other => panic!("{other:?}"),
        };
        let (_, st) = read_status(&repo).unwrap();
        let find = |p: &str, s: Section| st.files.iter().find(|f| f.path == p && f.section == s).cloned();
        assert_eq!(find("conflict.txt", Section::Conflicts).map(|f| f.letter), Some('U'));
        let r = find("new name.txt", Section::Staged).expect("rename");
        assert_eq!((r.letter, r.orig_path.as_deref()), ('R', Some("old name.txt")));
        assert_eq!(find("keep.txt", Section::Changes).map(|f| f.letter), Some('M'));
        assert_eq!(find("ünï/çødé.txt", Section::Staged).map(|f| f.letter), Some('M'));
        assert_eq!(find("ünï/çødé.txt", Section::Changes).map(|f| f.letter), Some('M'));
        assert_eq!(find("new dir/with space.txt", Section::Untracked).map(|f| f.letter), Some('?'));
        assert_eq!(st.branch.head.as_deref(), Some("main"));
        assert_eq!(detect_state(&repo.git_dir), RepoState::Merging);
    }
}
