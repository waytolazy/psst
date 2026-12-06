//! Git ignore rules that apply to the entries of one directory, and
//! discovery of the repository a directory belongs to.
//!
//! Like git, rules only apply inside a repository. They come, from lowest to
//! highest precedence, from the user's global excludes file, the repository's
//! `info/exclude`, and every `.gitignore` from the repository root down to
//! the directory itself.

use ignore::gitignore::{gitconfig_excludes_path, Gitignore, GitignoreBuilder};
use ignore::Match;
use std::path::{Path, PathBuf};

/// The nearest ancestor of `dir` (or `dir` itself) that contains a `.git`
/// entry, i.e. the working tree root.
pub fn find_repo_root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|d| d.join(".git").symlink_metadata().is_ok())
}

/// Where a working tree keeps its git data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDirs {
    /// Holds this working tree's `HEAD` and `index`.
    pub git_dir: PathBuf,
    /// Holds what all working trees share (`info/exclude`, refs, objects).
    /// Same as `git_dir` except in linked worktrees.
    pub common_dir: PathBuf,
}

/// Resolve the git directories of the working tree rooted at `repo_root`.
///
/// `.git` is normally a directory. In linked worktrees and submodules it is a
/// file containing `gitdir: <path>`, and a `commondir` file inside that
/// directory points at the shared one.
pub fn git_dirs(repo_root: &Path) -> Option<GitDirs> {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return Some(GitDirs { git_dir: dot_git.clone(), common_dir: dot_git });
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    if target.is_empty() {
        return None;
    }
    let git_dir = repo_root.join(target);
    if !git_dir.is_dir() {
        return None;
    }
    let common_dir = std::fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|c| git_dir.join(c.trim()))
        .filter(|c| c.is_dir())
        .unwrap_or_else(|| git_dir.clone());
    Some(GitDirs { git_dir, common_dir })
}

struct Rules {
    /// Directory the patterns are relative to.
    base: PathBuf,
    matcher: Gitignore,
}

/// The ignore rules in effect for the entries of one directory.
pub struct IgnoreRules {
    /// Highest precedence first.
    rules: Vec<Rules>,
    /// The directory itself is ignored, and with it everything inside.
    dir_ignored: bool,
}

impl IgnoreRules {
    /// Rules that ignore nothing.
    pub fn none() -> Self {
        IgnoreRules { rules: Vec::new(), dir_ignored: false }
    }

    /// Gather the rules that apply to entries directly inside `dir`.
    ///
    /// `workspace` is the folder the user opened. It counts as wanted even if
    /// git ignores it (or a folder above it): someone who opens `target/`
    /// expects to see what is inside. Ignored folders below it still hide
    /// everything in them.
    pub fn for_dir(dir: &Path, workspace: &Path) -> Self {
        let Some(repo) = find_repo_root(dir) else {
            return Self::none();
        };
        let mut rules = Vec::new();
        let mut add = |base: &Path, file: &Path| {
            if !file.is_file() {
                return;
            }
            let mut builder = GitignoreBuilder::new(base);
            // Invalid lines are skipped; the valid ones still apply.
            let _ = builder.add(file);
            if let Ok(matcher) = builder.build() {
                if !matcher.is_empty() {
                    rules.push(Rules { base: base.to_path_buf(), matcher });
                }
            }
        };
        if let Some(global) = gitconfig_excludes_path() {
            add(repo, &global);
        }
        if let Some(dirs) = git_dirs(repo) {
            add(repo, &dirs.common_dir.join("info").join("exclude"));
        }
        let mut cur = repo.to_path_buf();
        add(&cur, &cur.join(".gitignore"));
        let below_repo: Vec<_> = dir.strip_prefix(repo).map(|rel| rel.components().collect()).unwrap_or_default();
        for c in &below_repo {
            cur.push(c);
            add(&cur, &cur.join(".gitignore"));
        }
        rules.reverse();

        let mut this = IgnoreRules { rules, dir_ignored: false };
        // Git does not look inside an ignored directory, so nothing in it can
        // be re-included: check the directory and its ancestors top-down.
        let mut cur = repo.to_path_buf();
        for c in &below_repo {
            cur.push(c);
            let below_workspace = cur != workspace && cur.starts_with(workspace);
            if below_workspace && this.matches(&cur, true) {
                this.dir_ignored = true;
                break;
            }
        }
        this
    }

    /// First decisive rule wins. Only rule files located in an ancestor
    /// directory of `path` apply to it.
    fn matches(&self, path: &Path, is_dir: bool) -> bool {
        let Some(parent) = path.parent() else { return false };
        for r in self.rules.iter().filter(|r| parent.starts_with(&r.base)) {
            match r.matcher.matched(path, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        false
    }

    /// Whether git ignores `path`, which must be an entry of the directory
    /// these rules were gathered for.
    pub fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        self.dir_ignored || self.matches(path, is_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A fake repository: `.git/` is all git and the `ignore` crate look for.
    fn repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(".git").join("info")).unwrap();
        tmp
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn nothing_is_ignored_outside_a_repository() {
        let tmp = tempfile::tempdir().unwrap();
        // Only meaningful if the temp dir is not itself inside a repository.
        if find_repo_root(tmp.path()).is_some() {
            return;
        }
        write(&tmp.path().join(".gitignore"), "*.log\n");
        let rules = IgnoreRules::for_dir(tmp.path(), tmp.path());
        assert!(!rules.is_ignored(&tmp.path().join("a.log"), false));
    }

    #[test]
    fn root_gitignore() {
        let tmp = repo();
        let root = tmp.path();
        write(&root.join(".gitignore"), "target/\n*.log\n!keep.log\n/only-root.txt\n");
        let rules = IgnoreRules::for_dir(root, root);
        assert!(rules.is_ignored(&root.join("target"), true));
        assert!(!rules.is_ignored(&root.join("target"), false), "`target/` only matches folders");
        assert!(rules.is_ignored(&root.join("debug.log"), false));
        assert!(!rules.is_ignored(&root.join("keep.log"), false));
        assert!(rules.is_ignored(&root.join("only-root.txt"), false));
        assert!(!rules.is_ignored(&root.join("src"), true));

        fs::create_dir(root.join("src")).unwrap();
        let rules = IgnoreRules::for_dir(&root.join("src"), root);
        assert!(rules.is_ignored(&root.join("src").join("x.log"), false), "rules apply in subfolders");
        assert!(!rules.is_ignored(&root.join("src").join("only-root.txt"), false), "anchored rule");
        assert!(!rules.is_ignored(&root.join("src").join("main.rs"), false));
    }

    #[test]
    fn nested_gitignore_overrides_parent() {
        let tmp = repo();
        let root = tmp.path();
        write(&root.join(".gitignore"), "*.gen\n");
        write(&root.join("sub").join(".gitignore"), "!important.gen\nlocal.txt\n");
        let rules = IgnoreRules::for_dir(&root.join("sub"), root);
        assert!(rules.is_ignored(&root.join("sub").join("a.gen"), false));
        assert!(!rules.is_ignored(&root.join("sub").join("important.gen"), false));
        assert!(rules.is_ignored(&root.join("sub").join("local.txt"), false));
        // The nested file says nothing about its parent directory's entries.
        let rules = IgnoreRules::for_dir(root, root);
        assert!(!rules.is_ignored(&root.join("local.txt"), false));
        assert!(rules.is_ignored(&root.join("important.gen"), false));
    }

    #[test]
    fn everything_inside_an_ignored_folder_is_ignored() {
        let tmp = repo();
        let root = tmp.path();
        write(&root.join(".gitignore"), "build/\n");
        // A re-include inside an ignored folder has no effect in git.
        write(&root.join("build").join("out").join(".gitignore"), "!*\n");
        let rules = IgnoreRules::for_dir(&root.join("build"), root);
        assert!(rules.is_ignored(&root.join("build").join("x"), false));
        let rules = IgnoreRules::for_dir(&root.join("build").join("out"), root);
        assert!(rules.is_ignored(&root.join("build").join("out").join("anything"), false));
    }

    #[test]
    fn an_ignored_workspace_root_still_shows_its_contents() {
        let tmp = repo();
        let root = tmp.path();
        write(&root.join(".gitignore"), "target/\n*.log\ncache/\n");
        let target = root.join("target");
        write(&target.join("debug").join("app"), "");
        write(&target.join("cache").join("blob"), "");

        // Seen from the repository, everything in target/ is ignored.
        let rules = IgnoreRules::for_dir(&target, root);
        assert!(rules.is_ignored(&target.join("debug"), true));

        // Opened as the workspace, its contents are ordinary files...
        let rules = IgnoreRules::for_dir(&target, &target);
        assert!(!rules.is_ignored(&target.join("debug"), true));
        let rules = IgnoreRules::for_dir(&target.join("debug"), &target);
        assert!(!rules.is_ignored(&target.join("debug").join("app"), false));
        // ...but rules from above still apply inside it.
        assert!(rules.is_ignored(&target.join("debug").join("build.log"), false));
        let rules = IgnoreRules::for_dir(&target, &target);
        assert!(rules.is_ignored(&target.join("cache"), true));
        let rules = IgnoreRules::for_dir(&target.join("cache"), &target);
        assert!(rules.is_ignored(&target.join("cache").join("blob"), false));
    }

    #[test]
    fn info_exclude_applies() {
        let tmp = repo();
        let root = tmp.path();
        write(&root.join(".git").join("info").join("exclude"), "secret.txt\n");
        write(&root.join(".gitignore"), "!allowed-secret.txt\n");
        let rules = IgnoreRules::for_dir(root, root);
        assert!(rules.is_ignored(&root.join("secret.txt"), false));
        assert!(!rules.is_ignored(&root.join("other.txt"), false));
    }

    #[test]
    fn repo_root_discovery() {
        let tmp = repo();
        let deep = tmp.path().join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(find_repo_root(&deep), Some(tmp.path()));
        assert_eq!(find_repo_root(tmp.path()), Some(tmp.path()));
        let dirs = git_dirs(tmp.path()).unwrap();
        assert_eq!(dirs.git_dir, tmp.path().join(".git"));
        assert_eq!(dirs.common_dir, dirs.git_dir);
    }

    #[test]
    fn linked_worktree_git_file() {
        let main = repo();
        let admin = main.path().join(".git").join("worktrees").join("wt");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        write(&main.path().join(".git").join("info").join("exclude"), "shared-secret\n");

        let wt = tempfile::tempdir().unwrap();
        fs::write(wt.path().join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        let dirs = git_dirs(wt.path()).unwrap();
        assert_eq!(dirs.git_dir, admin);
        assert_eq!(dirs.common_dir.canonicalize().unwrap(), main.path().join(".git").canonicalize().unwrap());
        assert_eq!(find_repo_root(wt.path()), Some(wt.path()));

        // The shared info/exclude is honoured in the worktree.
        let rules = IgnoreRules::for_dir(wt.path(), wt.path());
        assert!(rules.is_ignored(&wt.path().join("shared-secret"), false));

        // Garbage in `.git` is not a repository layout we understand.
        fs::write(wt.path().join(".git"), "nonsense").unwrap();
        assert_eq!(git_dirs(wt.path()), None);
        fs::write(wt.path().join(".git"), "gitdir: /definitely/not/here\n").unwrap();
        assert_eq!(git_dirs(wt.path()), None);
    }
}
