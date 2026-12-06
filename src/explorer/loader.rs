//! Reads directories on background threads so that expanding a folder never
//! blocks the UI, however large or slow it is.

use super::ignore_rules::IgnoreRules;
use super::sort::entry_cmp;
use super::tree::Entry;
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Lets background threads ask the UI for a repaint when they have results.
///
/// The egui context is only known once the explorer is first drawn, so it is
/// filled in late; until then waking is a no-op and results are picked up on
/// the first frame anyway.
#[derive(Clone, Default)]
pub struct Waker(Arc<Mutex<Option<egui::Context>>>);

impl Waker {
    /// Remember the context to wake. Only the first call has an effect.
    pub fn set(&self, ctx: &egui::Context) {
        let mut slot = self.0.lock();
        if slot.is_none() {
            *slot = Some(ctx.clone());
        }
    }

    /// Ask for a repaint so the UI picks up new results.
    pub fn wake(&self) {
        // Clone out of the lock so no lock is held while calling into egui.
        let ctx = self.0.lock().clone();
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

/// The result of reading one directory.
pub struct Listing {
    pub dir: PathBuf,
    /// The generation passed to [`Loader::request`], to tell results for a
    /// previous workspace root apart.
    pub generation: u64,
    pub result: Result<Vec<Entry>, String>,
}

struct Request {
    dir: PathBuf,
    /// The workspace root, which decides what counts as git-ignored.
    workspace: PathBuf,
    generation: u64,
}

/// A small pool of threads that list directories.
pub struct Loader {
    requests: Sender<Request>,
    results: Receiver<Listing>,
}

/// Enough to keep one slow directory (a network mount, say) from holding up
/// the rest.
const WORKERS: usize = 3;

impl Loader {
    /// Start the reader threads. They stop when the loader is dropped.
    pub fn new(waker: Waker) -> Self {
        let (requests, request_rx) = unbounded::<Request>();
        let (result_tx, results) = unbounded::<Listing>();
        for i in 0..WORKERS {
            let rx = request_rx.clone();
            let tx = result_tx.clone();
            let waker = waker.clone();
            let spawned = std::thread::Builder::new().name(format!("benchlab-explorer-read-{i}")).spawn(move || {
                // Ends when the `Loader` (the only request sender) is dropped.
                while let Ok(req) = rx.recv() {
                    let rules = IgnoreRules::for_dir(&req.dir, &req.workspace);
                    let result = list_dir(&req.dir, &rules).map_err(|e| describe_error(&e));
                    if tx.send(Listing { dir: req.dir, generation: req.generation, result }).is_err() {
                        break;
                    }
                    waker.wake();
                }
            });
            if let Err(e) = spawned {
                log::error!("explorer: cannot start a directory reader thread: {e}");
            }
        }
        Loader { requests, results }
    }

    /// Queue `dir`, a folder in the workspace rooted at `workspace`, for
    /// reading. The result arrives through [`Self::try_recv`].
    pub fn request(&self, dir: PathBuf, workspace: &Path, generation: u64) {
        // Sending only fails if every worker died, in which case there is
        // nobody left to do the work anyway.
        let _ = self.requests.send(Request { dir, workspace: workspace.to_path_buf(), generation });
    }

    /// The next finished listing, if any.
    pub fn try_recv(&self) -> Option<Listing> {
        self.results.try_recv().ok()
    }
}

/// A short, human-readable reason for a failed directory read.
pub fn describe_error(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
        io::ErrorKind::NotFound => "Folder no longer exists".to_string(),
        io::ErrorKind::NotADirectory => "Not a folder".to_string(),
        _ => e.to_string(),
    }
}

#[cfg(windows)]
fn has_hidden_attribute(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    // On Windows the metadata comes with the directory entry: no extra IO.
    entry.metadata().map(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0).unwrap_or(false)
}

#[cfg(not(windows))]
fn has_hidden_attribute(_entry: &std::fs::DirEntry) -> bool {
    false
}

/// List `dir`: folders first, then natural order. `.git` is never listed.
/// Entries that cannot be inspected are still listed, as plain files.
pub fn list_dir(dir: &Path, rules: &IgnoreRules) -> io::Result<Vec<Entry>> {
    let mut items: Vec<(String, Entry)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let os_name = entry.file_name();
        if os_name == ".git" {
            continue;
        }
        let name = os_name.to_string_lossy().into_owned();
        let path = entry.path();
        let file_type = entry.file_type().ok();
        let is_symlink = file_type.is_some_and(|t| t.is_symlink());
        let is_dir = if is_symlink {
            // Follow the link once to learn what it points at. A dangling
            // link is shown as a file.
            std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false)
        } else {
            file_type.is_some_and(|t| t.is_dir())
        };
        let hidden = name.starts_with('.') || has_hidden_attribute(&entry);
        let ignored = rules.is_ignored(&path, is_dir);
        items.push((name, Entry { path: Arc::from(path), is_dir, is_symlink, hidden, ignored }));
    }
    items.sort_by(|a, b| entry_cmp(a.1.is_dir, &a.0, b.1.is_dir, &b.0));
    Ok(items.into_iter().map(|(_, e)| e).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    fn names(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| e.name().into_owned()).collect()
    }

    #[test]
    fn lists_sorted_without_dot_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in [".git", "src", "Docs", "target"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        for f in ["file10.txt", "file2.txt", "README.md", ".env", "a.log"] {
            fs::write(root.join(f), "").unwrap();
        }
        fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();

        let entries = list_dir(root, &IgnoreRules::for_dir(root, root)).unwrap();
        assert_eq!(
            names(&entries),
            ["Docs", "src", "target", ".env", ".gitignore", "a.log", "file2.txt", "file10.txt", "README.md"]
        );
        let get = |n: &str| entries.iter().find(|e| e.name() == n).unwrap();
        assert!(get("src").is_dir && !get("src").ignored && !get("src").hidden);
        assert!(get("target").ignored && get("a.log").ignored);
        assert!(get(".env").hidden && !get(".env").is_dir);
        assert!(!get("README.md").hidden && !get("README.md").ignored && !get("README.md").is_symlink);
        assert_eq!(&*get("src").path, root.join("src"));
    }

    #[test]
    fn empty_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(list_dir(tmp.path(), &IgnoreRules::none()).unwrap().is_empty());
        let err = list_dir(&tmp.path().join("nope"), &IgnoreRules::none()).unwrap_err();
        assert_eq!(describe_error(&err), "Folder no longer exists");
        let file = tmp.path().join("f");
        fs::write(&file, "").unwrap();
        assert!(list_dir(&file, &IgnoreRules::none()).is_err());
        assert_eq!(describe_error(&io::Error::from(io::ErrorKind::PermissionDenied)), "Permission denied");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_marked() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("real")).unwrap();
        fs::write(root.join("file"), "").unwrap();
        symlink(root.join("real"), root.join("link-dir")).unwrap();
        symlink(root.join("file"), root.join("link-file")).unwrap();
        symlink(root.join("missing"), root.join("dangling")).unwrap();
        // A link to its own parent must not hang the listing.
        symlink(root, root.join("real").join("loop")).unwrap();

        let entries = list_dir(root, &IgnoreRules::none()).unwrap();
        assert_eq!(names(&entries), ["link-dir", "real", "dangling", "file", "link-file"]);
        let get = |n: &str| entries.iter().find(|e| e.name() == n).unwrap();
        assert!(get("link-dir").is_symlink && get("link-dir").is_dir);
        assert!(get("link-file").is_symlink && !get("link-file").is_dir);
        assert!(get("dangling").is_symlink && !get("dangling").is_dir);
        assert!(!get("real").is_symlink);

        // Listing through the link works and yields paths under the link.
        let inner = list_dir(&root.join("link-dir"), &IgnoreRules::none()).unwrap();
        assert_eq!(&*inner[0].path, root.join("link-dir").join("loop"));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_folder_reports_permission_denied() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = list_dir(&locked, &IgnoreRules::none());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        // root ignores permission bits, so only check when it did fail.
        if let Err(e) = result {
            assert_eq!(describe_error(&e), "Permission denied");
        }
    }

    #[test]
    fn loader_delivers_results_and_wakes() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a"), "").unwrap();
        let loader = Loader::new(Waker::default());
        loader.request(tmp.path().to_path_buf(), tmp.path(), 7);
        loader.request(tmp.path().join("missing"), tmp.path(), 8);

        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while got.len() < 2 && Instant::now() < deadline {
            match loader.try_recv() {
                Some(l) => got.push(l),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        got.sort_by_key(|l| l.generation);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].generation, 7);
        assert_eq!(names(got[0].result.as_ref().unwrap()), ["a"]);
        assert_eq!(got[1].result.as_ref().unwrap_err(), "Folder no longer exists");
        assert!(loader.try_recv().is_none());
    }
}
