//! File operations as self-contained jobs that run on a background thread
//! and report what actually happened, so the UI can update the tree, tell
//! the rest of the app, and ask follow-up questions.

use super::fs_ops::{self, display_name, Disposer, MoveError};
use std::path::{Path, PathBuf};

/// A file operation requested through the explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    CreateFile { parent: PathBuf, name: String },
    CreateDir { parent: PathBuf, name: String },
    Rename { from: PathBuf, name: String },
    /// Move `sources` into the folder `dest`. With `overwrite`, entries of
    /// the same name in `dest` are moved to the trash first.
    Move { sources: Vec<PathBuf>, dest: PathBuf, overwrite: bool },
    Duplicate { sources: Vec<PathBuf> },
    /// Move to the OS trash.
    Trash { paths: Vec<PathBuf> },
    /// Delete permanently.
    Delete { paths: Vec<PathBuf> },
}

/// Sources of a move that were not moved because `dest` already has an
/// entry of the same name. The user is asked whether to replace them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflicts {
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
}

/// Paths that could not be moved to the trash. The user is asked whether to
/// delete them permanently instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Untrashed {
    pub paths: Vec<PathBuf>,
    pub reason: String,
}

/// What a job did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// New files and folders (created or duplicated).
    pub created: Vec<PathBuf>,
    /// A newly created file that should be opened in an editor.
    pub open: Option<PathBuf>,
    /// `(from, to)` for everything renamed or moved.
    pub renamed: Vec<(PathBuf, PathBuf)>,
    pub deleted: Vec<PathBuf>,
    /// Human-readable failures.
    pub errors: Vec<String>,
    pub conflicts: Option<Conflicts>,
    pub untrashed: Option<Untrashed>,
}

impl Outcome {
    /// Whether anything on disk changed.
    pub fn changed(&self) -> bool {
        !(self.created.is_empty() && self.renamed.is_empty() && self.deleted.is_empty())
    }

    /// Folders whose listings are out of date after this job.
    pub fn touched_dirs(&self) -> Vec<PathBuf> {
        let paths = self
            .created
            .iter()
            .chain(self.deleted.iter())
            .chain(self.renamed.iter().flat_map(|(from, to)| [from, to]));
        let mut dirs: Vec<PathBuf> = paths.filter_map(|p| p.parent()).map(Path::to_path_buf).collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }

    /// The entry to select once the tree has caught up: the last thing that
    /// was created or the new location of the last thing moved.
    pub fn focus(&self) -> Option<&Path> {
        self.created.last().or_else(|| self.renamed.last().map(|(_, to)| to)).map(PathBuf::as_path)
    }
}

/// Run `job` to completion. `release` is called with each folder that is
/// about to be renamed, moved or deleted, so that watchers holding it open
/// can let go first (required on Windows).
pub fn run(job: Job, release: &dyn Fn(&Path)) -> Outcome {
    run_with(job, release, &fs_ops::move_to_trash)
}

/// [`run`] for the worker thread: a panic is turned into an error outcome, so
/// the app always hears back and its job bookkeeping stays correct.
pub fn run_guarded(job: Job, release: &dyn Fn(&Path)) -> Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(job, release))).unwrap_or_else(|_| Outcome {
        errors: vec!["The file operation failed unexpectedly.".into()],
        ..Outcome::default()
    })
}

/// [`run`] with the trash implementation passed in.
pub fn run_with(job: Job, release: &dyn Fn(&Path), trash: Disposer<'_>) -> Outcome {
    let mut out = Outcome::default();
    let release_dir = |p: &Path| {
        if p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            release(p);
        }
    };
    match job {
        Job::CreateFile { parent, name } => match fs_ops::create_file(&parent, &name) {
            Ok(path) => {
                out.open = Some(path.clone());
                out.created.push(path);
            }
            Err(e) => out.errors.push(format!("Cannot create {name}: {e}")),
        },
        Job::CreateDir { parent, name } => match fs_ops::create_dir(&parent, &name) {
            Ok(path) => out.created.push(path),
            Err(e) => out.errors.push(format!("Cannot create {name}: {e}")),
        },
        Job::Rename { from, name } => {
            release_dir(&from);
            match fs_ops::rename(&from, &name) {
                Ok(to) if to != from => out.renamed.push((from, to)),
                Ok(_) => {}
                Err(e) => out.errors.push(format!("Cannot rename {}: {e}", display_name(&from))),
            }
        }
        Job::Move { sources, dest, overwrite } => {
            let mut conflicts = Vec::new();
            // Sources sharing a name would clash with each other once the first
            // has moved (and Replace would trash it again), so refuse the rest.
            let mut names = std::collections::HashSet::new();
            for src in sources {
                // Items already in `dest` are no-ops and never clash.
                if src.parent() != Some(dest.as_path()) && !names.insert(src.file_name().map(|n| n.to_os_string())) {
                    out.errors.push(format!(
                        "Cannot move {}: another item with the same name is moved together with it",
                        display_name(&src)
                    ));
                    continue;
                }
                release_dir(&src);
                if overwrite {
                    release_dir(&dest.join(src.file_name().unwrap_or_default()));
                }
                match fs_ops::move_into(&src, &dest, overwrite.then_some(trash)) {
                    Ok(Some(to)) => out.renamed.push((src, to)),
                    Ok(None) => {}
                    Err(MoveError::Exists(_)) => conflicts.push(src),
                    Err(e) => out.errors.push(format!("Cannot move {}: {e}", display_name(&src))),
                }
            }
            if !conflicts.is_empty() {
                out.conflicts = Some(Conflicts { sources: conflicts, dest });
            }
        }
        Job::Duplicate { sources } => {
            for src in sources {
                match fs_ops::duplicate(&src) {
                    Ok(copy) => out.created.push(copy),
                    Err(e) => out.errors.push(format!("Cannot duplicate {}: {e}", display_name(&src))),
                }
            }
        }
        Job::Trash { paths } => {
            for p in &paths {
                release_dir(p);
            }
            let result = trash(&paths);
            // Trust the disk, not the return value: the trash may have taken
            // some of the paths before failing on another.
            let (left, gone): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| fs_ops::exists(p));
            out.deleted = gone;
            if !left.is_empty() {
                let reason = result.err().unwrap_or_else(|| "the system trash did not accept them".to_string());
                out.untrashed = Some(Untrashed { paths: left, reason });
            }
        }
        Job::Delete { paths } => {
            for p in paths {
                release_dir(&p);
                match fs_ops::delete_permanently(&p) {
                    Ok(()) => out.deleted.push(p),
                    Err(e) => out.errors.push(format!("Cannot delete {}: {e}", display_name(&p))),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;

    fn no_release(_: &Path) {}

    #[test]
    fn create_file_and_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();

        let out = run(Job::CreateFile { parent: root.clone(), name: "a.txt".into() }, &no_release);
        assert_eq!(out.created, [root.join("a.txt")]);
        assert_eq!(out.open, Some(root.join("a.txt")), "new files are opened");
        assert!(out.changed() && out.errors.is_empty());
        assert_eq!(out.focus(), Some(root.join("a.txt").as_path()));
        assert_eq!(out.touched_dirs(), vec![root.clone()]);

        let out = run(Job::CreateDir { parent: root.clone(), name: "dir".into() }, &no_release);
        assert_eq!(out.created, [root.join("dir")]);
        assert_eq!(out.open, None, "folders are not");

        // Clashes are reported, not overwritten.
        fs::write(root.join("a.txt"), "keep").unwrap();
        let out = run(Job::CreateFile { parent: root.clone(), name: "a.txt".into() }, &no_release);
        assert!(!out.changed());
        assert_eq!(out.errors.len(), 1);
        assert!(out.errors[0].starts_with("Cannot create a.txt"));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "keep");
        assert_eq!(out.focus(), None);
    }

    #[test]
    fn panicking_job_reports_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir(root.join("dir")).unwrap();
        let boom = |_: &Path| panic!("simulated failure");
        let out = run_guarded(Job::Rename { from: root.join("dir"), name: "moved".into() }, &boom);
        assert_eq!(out.errors.len(), 1);
        assert!(out.renamed.is_empty());
    }

    #[test]
    fn rename_reports_old_and_new_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::write(root.join("old.txt"), "").unwrap();
        fs::write(root.join("taken.txt"), "").unwrap();

        let out = run(Job::Rename { from: root.join("old.txt"), name: "new.txt".into() }, &no_release);
        assert_eq!(out.renamed, [(root.join("old.txt"), root.join("new.txt"))]);
        assert_eq!(out.focus(), Some(root.join("new.txt").as_path()));

        let out = run(Job::Rename { from: root.join("new.txt"), name: "new.txt".into() }, &no_release);
        assert_eq!(out, Outcome::default(), "renaming to the same name does nothing");

        let out = run(Job::Rename { from: root.join("new.txt"), name: "taken.txt".into() }, &no_release);
        assert!(out.renamed.is_empty());
        assert!(out.errors[0].starts_with("Cannot rename new.txt"));
    }

    #[test]
    fn folders_are_released_before_they_move() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("file"), "").unwrap();
        let released = RefCell::new(Vec::new());
        let record = |p: &Path| released.borrow_mut().push(p.to_path_buf());

        run(Job::Rename { from: root.join("file"), name: "file2".into() }, &record);
        assert!(released.borrow().is_empty(), "files hold no watches");
        run(Job::Rename { from: root.join("dir"), name: "dir2".into() }, &record);
        assert_eq!(*released.borrow(), [root.join("dir")]);
        released.borrow_mut().clear();
        run(Job::Delete { paths: vec![root.join("dir2"), root.join("file2")] }, &record);
        assert_eq!(*released.borrow(), [root.join("dir2")]);
    }

    #[test]
    fn move_collects_conflicts_and_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let dest = root.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::create_dir(root.join("folder")).unwrap();
        for f in ["a.txt", "b.txt"] {
            fs::write(root.join(f), "new").unwrap();
        }
        fs::write(dest.join("b.txt"), "old").unwrap();

        let sources = vec![
            root.join("a.txt"),
            root.join("b.txt"),
            dest.clone(),         // a folder into itself
            root.join("missing"), // vanished meanwhile
            dest.join("b.txt"),   // already there
        ];
        let out = run(Job::Move { sources, dest: dest.clone(), overwrite: false }, &no_release);
        assert_eq!(out.renamed, [(root.join("a.txt"), dest.join("a.txt"))]);
        assert_eq!(out.conflicts, Some(Conflicts { sources: vec![root.join("b.txt")], dest: dest.clone() }));
        assert_eq!(out.errors.len(), 2);
        assert!(out.errors[0].contains("into itself"), "{:?}", out.errors);
        assert!(out.errors[1].starts_with("Cannot move missing"));
        assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "old", "nothing was overwritten");
        assert_eq!(out.touched_dirs(), [root.clone(), dest.clone()]);

        // Moving a folder keeps its contents and is reported as one rename.
        fs::write(root.join("folder").join("inner"), "").unwrap();
        let out = run(Job::Move { sources: vec![root.join("folder")], dest: dest.clone(), overwrite: false }, &no_release);
        assert_eq!(out.renamed, [(root.join("folder"), dest.join("folder"))]);
        assert!(dest.join("folder").join("inner").is_file());
        assert_eq!(out.conflicts, None);
    }

    #[test]
    fn duplicate_names_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::write(root.join("x.txt"), "data").unwrap();
        let out = run(Job::Duplicate { sources: vec![root.join("x.txt"), root.join("x.txt"), root.join("nope")] }, &no_release);
        assert_eq!(out.created, [root.join("x copy.txt"), root.join("x copy 2.txt")]);
        assert_eq!(out.open, None);
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.focus(), Some(root.join("x copy 2.txt").as_path()));
    }

    #[test]
    fn permanent_delete_reports_each_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("d").join("inner"), "").unwrap();
        fs::write(root.join("f"), "").unwrap();
        let out = run(Job::Delete { paths: vec![root.join("d"), root.join("f"), root.join("ghost")] }, &no_release);
        assert_eq!(out.deleted, [root.join("d"), root.join("f")]);
        assert_eq!(out.errors.len(), 1);
        assert!(!root.join("d").exists() && !root.join("f").exists());
        assert_eq!(out.touched_dirs(), [root]);
    }

    /// A stand-in for the OS trash that deletes for real.
    fn fake_trash(paths: &[PathBuf]) -> Result<(), String> {
        paths.iter().try_for_each(|p| fs_ops::delete_permanently(p).map_err(|e| e.to_string()))
    }

    #[test]
    fn move_with_overwrite_replaces_through_the_trash() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let dest = root.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(root.join("b.txt"), "new").unwrap();
        fs::write(dest.join("b.txt"), "old").unwrap();
        let job = Job::Move { sources: vec![root.join("b.txt")], dest: dest.clone(), overwrite: true };
        let out = run_with(job, &no_release, &fake_trash);
        assert_eq!(out.renamed, [(root.join("b.txt"), dest.join("b.txt"))]);
        assert_eq!((out.conflicts, out.errors.len()), (None, 0));
        assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "new");
    }

    #[test]
    fn move_refuses_sources_with_the_same_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["p", "q", "d"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        fs::write(root.join("p/x.txt"), "p").unwrap();
        fs::write(root.join("q/x.txt"), "q").unwrap();
        for overwrite in [false, true] {
            let sources = vec![root.join("p/x.txt"), root.join("q/x.txt")];
            let job = Job::Move { sources, dest: root.join("d"), overwrite };
            let out = run_with(job, &no_release, &fake_trash);
            assert_eq!(out.renamed, [(root.join("p/x.txt"), root.join("d/x.txt"))]);
            assert!(out.conflicts.is_none(), "no Replace offered for an item this job moved");
            assert_eq!(out.errors.len(), 1);
            assert_eq!(fs::read_to_string(root.join("q/x.txt")).unwrap(), "q");
            assert_eq!(fs::read_to_string(root.join("d/x.txt")).unwrap(), "p");
            fs::rename(root.join("d/x.txt"), root.join("p/x.txt")).unwrap();
        }
    }

    #[test]
    fn trash_success() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("f"), "").unwrap();
        let released = RefCell::new(Vec::new());
        let record = |p: &Path| released.borrow_mut().push(p.to_path_buf());
        let out = run_with(Job::Trash { paths: vec![root.join("d"), root.join("f")] }, &record, &fake_trash);
        assert_eq!(out.deleted, [root.join("d"), root.join("f")]);
        assert_eq!(out.untrashed, None);
        assert!(out.errors.is_empty() && out.changed());
        assert_eq!(*released.borrow(), [root.join("d")]);
    }

    #[test]
    fn trash_failure_offers_permanent_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::write(root.join("f"), "").unwrap();
        fs::write(root.join("g"), "").unwrap();
        let broken = |_: &[PathBuf]| -> Result<(), String> { Err("no trash on this volume".into()) };
        let out = run_with(Job::Trash { paths: vec![root.join("f"), root.join("g")] }, &no_release, &broken);
        assert!(out.deleted.is_empty() && !out.changed());
        assert_eq!(
            out.untrashed,
            Some(Untrashed { paths: vec![root.join("f"), root.join("g")], reason: "no trash on this volume".into() })
        );
        assert!(root.join("f").exists(), "nothing is deleted without asking");
    }

    #[test]
    fn trash_outcome_follows_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::write(root.join("f"), "").unwrap();
        fs::write(root.join("g"), "").unwrap();
        // A trash that takes the first path and then fails.
        let partial = |paths: &[PathBuf]| -> Result<(), String> {
            fake_trash(&paths[..1])?;
            Err("disk full".into())
        };
        let out = run_with(Job::Trash { paths: vec![root.join("f"), root.join("g")] }, &no_release, &partial);
        assert_eq!(out.deleted, [root.join("f")]);
        assert_eq!(out.untrashed, Some(Untrashed { paths: vec![root.join("g")], reason: "disk full".into() }));

        // A trash that claims success without doing anything.
        let liar = |_: &[PathBuf]| -> Result<(), String> { Ok(()) };
        let out = run_with(Job::Trash { paths: vec![root.join("g")] }, &no_release, &liar);
        assert!(out.deleted.is_empty());
        assert_eq!(out.untrashed.map(|u| u.paths), Some(vec![root.join("g")]));

        // Paths that were already gone count as deleted.
        let out = run_with(Job::Trash { paths: vec![root.join("ghost")] }, &no_release, &fake_trash);
        assert_eq!(out.untrashed, None);
    }
}
