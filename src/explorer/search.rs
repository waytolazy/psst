//! Fuzzy file search: a background index of every file under the workspace
//! root, and ranking of that index against a query.
//!
//! Both the walk and the matching run off the UI thread. The UI sends the
//! query and receives ranked results.

use super::loader::Waker;
use crossbeam_channel::{select, unbounded, Receiver, Sender};
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use std::cmp::Ordering;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

/// The index stops growing at this many files.
pub const MAX_FILES: usize = 100_000;
/// At most this many results are sent to the UI.
pub const MAX_HITS: usize = 500;
/// A match inside the file name always outranks a match that needs the
/// directory part of the path.
const NAME_BONUS: i64 = 1_000_000;

/// One search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Path relative to the root, with `/` separators.
    pub rel: String,
    /// Byte offset in `rel` where the file name starts.
    pub name_start: usize,
    /// Sorted character (not byte) indices in `rel` that matched the query.
    pub indices: Vec<usize>,
    pub score: i64,
}

impl Hit {
    /// The file name.
    pub fn name(&self) -> &str {
        &self.rel[self.name_start..]
    }

    /// The directory part, without a trailing separator. Empty for files
    /// directly in the root.
    pub fn dir(&self) -> &str {
        self.rel[..self.name_start].trim_end_matches('/')
    }

    /// Absolute path of this hit under `root`.
    pub fn path(&self, root: &Path) -> PathBuf {
        // Join component-wise so Windows gets its native separators.
        let mut path = root.to_path_buf();
        path.extend(self.rel.split('/'));
        path
    }
}

/// `rel` as a `/`-separated string. `None` for paths that are not valid
/// Unicode or are not plain relative paths.
fn rel_string(rel: &Path) -> Option<String> {
    let mut out = String::new();
    for c in rel.components() {
        let Component::Normal(part) = c else { return None };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(part.to_str()?);
    }
    (!out.is_empty()).then_some(out)
}

/// List the files under `root` as relative paths, honouring `.gitignore`
/// (inside git repositories), never entering `.git`, and not following
/// directory symlinks, which rules out cycles.
///
/// Returns the files and whether the list was cut off at `cap`, or `None` if
/// `cancel` was set while walking.
pub fn walk_files(root: &Path, show_hidden: bool, cap: usize, cancel: &AtomicBool) -> Option<(Vec<String>, bool)> {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(!show_hidden)
        .ignore(false)
        .parents(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .follow_links(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    let mut files = Vec::new();
    for entry in walker {
        if cancel.load(AtomicOrdering::Relaxed) {
            return None;
        }
        let Ok(entry) = entry else { continue };
        let Some(file_type) = entry.file_type() else { continue };
        // A symlink to a file is a file; a symlink to a folder is skipped.
        let is_file = if file_type.is_symlink() { entry.path().is_file() } else { file_type.is_file() };
        if !is_file {
            continue;
        }
        let Some(rel) = entry.path().strip_prefix(root).ok().and_then(rel_string) else { continue };
        if files.len() >= cap {
            return Some((files, true));
        }
        files.push(rel);
    }
    Some((files, false))
}

/// Whether the characters of `needle_lower` appear in `haystack` in order,
/// ignoring case. A cheap test that rules most files out before the real
/// matcher runs.
fn is_subsequence(haystack: &str, needle_lower: &[char]) -> bool {
    let mut needle = needle_lower.iter().copied().peekable();
    for c in haystack.chars().flat_map(char::to_lowercase) {
        match needle.peek() {
            None => return true,
            Some(n) if *n == c => {
                needle.next();
            }
            Some(_) => {}
        }
    }
    needle.peek().is_none()
}

struct Term<'a> {
    text: &'a str,
    lower: Vec<char>,
    /// Contains a `/`: match against the whole path only.
    path_only: bool,
}

/// Rank `files` against `query` and return the best `limit` hits together
/// with the total number of matching files.
///
/// The query is split on whitespace and every term has to match. A term
/// matches the file name if it can, else the whole relative path. Matching is
/// case-insensitive unless the term contains an uppercase letter.
pub fn rank(files: &[String], query: &str, limit: usize) -> (Vec<Hit>, usize) {
    // Accept Windows-style separators in the query.
    let query = query.replace('\\', "/");
    let terms: Vec<Term<'_>> = query
        .split_whitespace()
        .map(|text| Term {
            text,
            lower: text.chars().flat_map(char::to_lowercase).collect(),
            path_only: text.contains('/'),
        })
        .collect();
    if terms.is_empty() {
        return (Vec::new(), 0);
    }
    let matcher = SkimMatcherV2::default().smart_case();
    let mut hits: Vec<Hit> = files.iter().filter_map(|rel| score(&matcher, rel, &terms)).collect();
    let total = hits.len();
    let by_rank = |a: &Hit, b: &Hit| -> Ordering {
        b.score.cmp(&a.score).then_with(|| a.rel.len().cmp(&b.rel.len())).then_with(|| a.rel.cmp(&b.rel))
    };
    if hits.len() > limit {
        if limit == 0 {
            return (Vec::new(), total);
        }
        hits.select_nth_unstable_by(limit - 1, by_rank);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(by_rank);
    (hits, total)
}

fn score(matcher: &SkimMatcherV2, rel: &str, terms: &[Term<'_>]) -> Option<Hit> {
    let name_start = rel.rfind('/').map_or(0, |i| i + 1);
    let name = &rel[name_start..];
    let mut total = 0i64;
    let mut indices: Vec<usize> = Vec::new();
    let mut name_offset: Option<usize> = None;
    for term in terms {
        if !is_subsequence(rel, &term.lower) {
            return None;
        }
        let in_name = if term.path_only { None } else { matcher.fuzzy_indices(name, term.text) };
        match in_name {
            Some((s, idx)) => {
                let offset = *name_offset.get_or_insert_with(|| rel[..name_start].chars().count());
                total += s + NAME_BONUS;
                indices.extend(idx.into_iter().map(|i| i + offset));
            }
            None => {
                let (s, idx) = matcher.fuzzy_indices(rel, term.text)?;
                total += s;
                indices.extend(idx);
            }
        }
    }
    indices.sort_unstable();
    indices.dedup();
    Some(Hit { rel: rel.to_string(), name_start, indices, score: total })
}

/// Split `text` into runs of matched and unmatched characters for
/// highlighting. `text` starts at character `char_offset` of the string that
/// `indices` (sorted character indices) refer to. Returns byte ranges into
/// `text` with a flag telling whether the run matched.
pub fn highlight_runs(text: &str, char_offset: usize, indices: &[usize]) -> Vec<(Range<usize>, bool)> {
    let mut runs: Vec<(Range<usize>, bool)> = Vec::new();
    let mut next = indices.partition_point(|i| *i < char_offset);
    for (n, (byte, c)) in text.char_indices().enumerate() {
        let matched = indices.get(next) == Some(&(char_offset + n));
        if matched {
            next += 1;
        }
        let end = byte + c.len_utf8();
        match runs.last_mut() {
            Some((range, m)) if *m == matched => range.end = end,
            _ => runs.push((byte..end, matched)),
        }
    }
    runs
}

/// Ranked results for one query against one state of the index.
#[derive(Clone, Debug, Default)]
pub struct SearchResults {
    /// Identifies the workspace root the hits belong to.
    pub generation: u64,
    pub query: String,
    pub hits: Vec<Hit>,
    /// Number of files that matched (`hits` is capped at [`MAX_HITS`]).
    pub total: usize,
    /// A walk is in progress, so the results may be incomplete.
    pub indexing: bool,
    /// The index was cut off at [`MAX_FILES`].
    pub truncated: bool,
}

enum Command {
    /// (Re)build the index for `root`.
    Index { root: PathBuf, show_hidden: bool, generation: u64 },
    Query(String),
}

struct Walked {
    /// Identifies the walk, so results of a cancelled walk are discarded.
    cancel: Arc<AtomicBool>,
    files: Vec<String>,
    truncated: bool,
}

/// Handle to the search thread. Dropping it stops the thread and any walk.
pub struct SearchEngine {
    commands: Sender<Command>,
    results: Receiver<SearchResults>,
}

impl SearchEngine {
    /// Start the search thread. Nothing is indexed until [`Self::index`].
    pub fn new(waker: Waker) -> Self {
        let (commands, command_rx) = unbounded();
        let (result_tx, results) = unbounded();
        let spawned = std::thread::Builder::new()
            .name("benchlab-explorer-search".into())
            .spawn(move || Worker::new(result_tx, waker).run(command_rx));
        if let Err(e) = spawned {
            log::error!("explorer: cannot start the search thread: {e}");
        }
        SearchEngine { commands, results }
    }

    /// Walk `root` again. Results for the current query are sent when the
    /// walk starts (from the old index) and when it finishes.
    pub fn index(&self, root: &Path, show_hidden: bool, generation: u64) {
        let _ = self.commands.send(Command::Index { root: root.to_path_buf(), show_hidden, generation });
    }

    /// Rank the index against `query`. Results arrive through
    /// [`Self::try_recv`].
    pub fn query(&self, query: &str) {
        let _ = self.commands.send(Command::Query(query.to_string()));
    }

    /// The most recent results, if new ones arrived.
    pub fn try_recv(&self) -> Option<SearchResults> {
        self.results.try_iter().last()
    }
}

struct Worker {
    results: Sender<SearchResults>,
    waker: Waker,
    walked_tx: Sender<Walked>,
    walked_rx: Receiver<Walked>,
    files: Vec<String>,
    truncated: bool,
    generation: u64,
    query: String,
    /// Cancel flag of the walk in progress.
    walking: Option<Arc<AtomicBool>>,
}

impl Worker {
    fn new(results: Sender<SearchResults>, waker: Waker) -> Self {
        let (walked_tx, walked_rx) = unbounded();
        Worker {
            results,
            waker,
            walked_tx,
            walked_rx,
            files: Vec::new(),
            truncated: false,
            generation: 0,
            query: String::new(),
            walking: None,
        }
    }

    fn run(mut self, commands: Receiver<Command>) {
        let walked_rx = self.walked_rx.clone();
        loop {
            select! {
                recv(commands) -> cmd => match cmd {
                    Ok(cmd) => self.on_command(cmd),
                    // The `SearchEngine` was dropped.
                    Err(_) => break,
                },
                recv(walked_rx) -> walked => if let Ok(walked) = walked {
                    self.on_walked(walked);
                },
            }
            // Only the latest state matters: absorb whatever else is queued
            // before doing the expensive ranking once.
            while let Ok(cmd) = commands.try_recv() {
                self.on_command(cmd);
            }
            while let Ok(walked) = walked_rx.try_recv() {
                self.on_walked(walked);
            }
            self.publish();
        }
        self.cancel_walk();
    }

    fn cancel_walk(&mut self) {
        if let Some(flag) = self.walking.take() {
            flag.store(true, AtomicOrdering::Relaxed);
        }
    }

    fn on_command(&mut self, cmd: Command) {
        match cmd {
            Command::Query(q) => self.query = q,
            Command::Index { root, show_hidden, generation } => {
                self.cancel_walk();
                if generation != self.generation {
                    // Another root: the old files are meaningless.
                    self.generation = generation;
                    self.files = Vec::new();
                    self.truncated = false;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                self.walking = Some(cancel.clone());
                let tx = self.walked_tx.clone();
                let spawned = std::thread::Builder::new().name("benchlab-explorer-index".into()).spawn(move || {
                    if let Some((files, truncated)) = walk_files(&root, show_hidden, MAX_FILES, &cancel) {
                        let _ = tx.send(Walked { cancel, files, truncated });
                    }
                });
                if let Err(e) = spawned {
                    log::error!("explorer: cannot start the indexing thread: {e}");
                    self.walking = None;
                }
            }
        }
    }

    fn on_walked(&mut self, walked: Walked) {
        if self.walking.as_ref().is_some_and(|current| Arc::ptr_eq(current, &walked.cancel)) {
            self.walking = None;
            self.files = walked.files;
            self.truncated = walked.truncated;
        }
    }

    fn publish(&self) {
        let (hits, total) = rank(&self.files, &self.query, MAX_HITS);
        let results = SearchResults {
            generation: self.generation,
            query: self.query.clone(),
            hits,
            total,
            indexing: self.walking.is_some(),
            truncated: self.truncated,
        };
        if self.results.send(results).is_ok() {
            self.waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    fn files(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn ranked(list: &[&str], query: &str) -> Vec<String> {
        rank(&files(list), query, 100).0.into_iter().map(|h| h.rel).collect()
    }

    #[test]
    fn empty_query_matches_nothing() {
        let f = files(&["a.rs", "b.rs"]);
        assert_eq!(rank(&f, "", 10), (vec![], 0));
        assert_eq!(rank(&f, "   ", 10), (vec![], 0));
        assert_eq!(rank(&[], "a", 10), (vec![], 0));
    }

    #[test]
    fn file_name_matches_rank_above_path_matches() {
        let list = ["src/model/tree.rs", "tree/src/unrelated.md", "docs/tree.md", "src/t/r/e/e.txt"];
        let got = ranked(&list, "tree");
        assert_eq!(got.len(), 4);
        // Both files *named* tree come first, the shorter path leading.
        assert_eq!(&got[..2], ["docs/tree.md", "src/model/tree.rs"]);
        assert_eq!(got[3], "src/t/r/e/e.txt", "scattered single letters rank last");
    }

    #[test]
    fn better_matches_first() {
        let got = ranked(&["src/main.rs", "src/domain.rs", "src/remains.rs", "xmain.rs.bak"], "main");
        assert_eq!(got[0], "src/main.rs", "a match at the start of the name wins");
        assert_eq!(got.len(), 4);

        let got = ranked(&["src/explorer/mod.rs", "src/editor/mod.rs", "src/term/mod.rs"], "mod");
        assert_eq!(got, ["src/term/mod.rs", "src/editor/mod.rs", "src/explorer/mod.rs"], "ties: shorter path first");
    }

    #[test]
    fn non_matches_are_dropped() {
        assert!(ranked(&["src/main.rs", "README.md"], "zzz").is_empty());
        assert_eq!(ranked(&["src/main.rs", "README.md"], "rdm"), ["README.md"]);
        // Order of characters matters.
        assert!(ranked(&["abc.txt"], "cba").is_empty());
    }

    #[test]
    fn smart_case() {
        let list = ["readme.md", "README.md", "ReadMe.txt"];
        assert_eq!(ranked(&list, "readme").len(), 3);
        assert_eq!(ranked(&list, "README"), ["README.md"]);
    }

    #[test]
    fn path_queries_and_separators() {
        let list = ["src/explorer/mod.rs", "src/editor/mod.rs", "tests/mod.rs"];
        assert_eq!(ranked(&list, "expl/mod"), ["src/explorer/mod.rs"]);
        assert_eq!(ranked(&list, "expl\\mod"), ["src/explorer/mod.rs"], "backslashes work too");
        // A directory-only fragment still finds files via the path.
        assert_eq!(ranked(&list, "editor"), ["src/editor/mod.rs"]);
    }

    #[test]
    fn several_terms_must_all_match() {
        let list = ["src/explorer/mod.rs", "src/editor/mod.rs", "src/explorer/tree.rs"];
        assert_eq!(ranked(&list, "mod explorer"), ["src/explorer/mod.rs"]);
        assert_eq!(ranked(&list, "  tree   expl "), ["src/explorer/tree.rs"]);
        assert!(ranked(&list, "mod nothing").is_empty());
    }

    #[test]
    fn indices_point_at_matched_characters() {
        let (hits, _) = rank(&files(&["src/main.rs"]), "main", 10);
        let hit = &hits[0];
        assert_eq!((hit.name(), hit.dir(), hit.name_start), ("main.rs", "src", 4));
        assert_eq!(hit.indices, [4, 5, 6, 7]);

        // Character indices, not bytes, even after multi-byte text.
        let (hits, _) = rank(&files(&["данные/日本語/файл.txt"]), "файл", 10);
        let hit = &hits[0];
        let chars: Vec<char> = hit.rel.chars().collect();
        let matched: String = hit.indices.iter().map(|i| chars[*i]).collect();
        assert_eq!(matched, "файл");
        assert_eq!(hit.name(), "файл.txt");
        assert_eq!(hit.dir(), "данные/日本語");

        // A path match highlights in the directory part.
        let (hits, _) = rank(&files(&["src/explorer/mod.rs"]), "explorer", 10);
        let chars: Vec<char> = hits[0].rel.chars().collect();
        let matched: String = hits[0].indices.iter().map(|i| chars[*i]).collect();
        assert_eq!(matched, "explorer");

        let (hits, _) = rank(&files(&["top.txt"]), "top", 10);
        assert_eq!((hits[0].dir(), hits[0].name_start), ("", 0));
    }

    #[test]
    fn limit_and_total() {
        let list: Vec<String> = (0..1000).map(|i| format!("dir{}/file{i}.txt", i % 7)).collect();
        let (hits, total) = rank(&list, "file", 50);
        assert_eq!(total, 1000);
        assert_eq!(hits.len(), 50);
        // The capped list is the true top of the full ranking, in order.
        let (all, _) = rank(&list, "file", usize::MAX);
        assert_eq!(hits[..], all[..50]);
        assert!(all.windows(2).all(|w| w[0].score >= w[1].score));
        assert_eq!(rank(&list, "file", 0), (vec![], 1000));
    }

    #[test]
    fn subsequence_prefilter() {
        let n = |s: &str| -> Vec<char> { s.chars().collect() };
        assert!(is_subsequence("src/Main.rs", &n("smr")));
        assert!(is_subsequence("src/Main.rs", &n("main")));
        assert!(!is_subsequence("src/Main.rs", &n("mainx")));
        assert!(is_subsequence("anything", &n("")));
        assert!(!is_subsequence("", &n("a")));
        assert!(is_subsequence("ÜBER", &n("über")));
    }

    #[test]
    fn highlight_run_splitting() {
        // "main.rs" is at char offset 4 of "src/main.rs"; "mn" matched.
        assert_eq!(highlight_runs("main.rs", 4, &[4, 7]), [(0..1, true), (1..3, false), (3..4, true), (4..7, false)]);
        assert_eq!(highlight_runs("src", 0, &[4, 7]), [(0..3, false)]);
        assert_eq!(highlight_runs("abc", 0, &[0, 1, 2]), [(0..3, true)]);
        assert_eq!(highlight_runs("", 0, &[0]), []);
        // Byte ranges with multi-byte characters: "日本語", matched 本.
        assert_eq!(highlight_runs("日本語", 2, &[3]), [(0..3, false), (3..6, true), (6..9, false)]);
        // Indices before the offset are skipped, later ones ignored.
        assert_eq!(highlight_runs("ab", 5, &[1, 2, 6, 9]), [(0..1, false), (1..2, true)]);
    }

    #[test]
    fn hit_paths_use_native_separators() {
        let hit = Hit { rel: "a/b/c.txt".into(), name_start: 4, indices: vec![], score: 0 };
        assert_eq!(hit.path(Path::new("/root")), Path::new("/root").join("a").join("b").join("c.txt"));
    }

    fn tree() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join(".git").join("objects")).unwrap();
        fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(root.join("src").join("nested")).unwrap();
        fs::create_dir_all(root.join("target").join("debug")).unwrap();
        fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
        fs::write(root.join("src").join("main.rs"), "").unwrap();
        fs::write(root.join("src").join("nested").join("deep.rs"), "").unwrap();
        fs::write(root.join("target").join("debug").join("app"), "").unwrap();
        fs::write(root.join("debug.log"), "").unwrap();
        fs::write(root.join(".env"), "").unwrap();
        tmp
    }

    fn walk(root: &Path, show_hidden: bool, cap: usize) -> (Vec<String>, bool) {
        let (mut files, truncated) = walk_files(root, show_hidden, cap, &AtomicBool::new(false)).unwrap();
        files.sort();
        (files, truncated)
    }

    #[test]
    fn walk_honours_gitignore_and_skips_dot_git() {
        let tmp = tree();
        let (files, truncated) = walk(tmp.path(), true, MAX_FILES);
        assert_eq!(files, [".env", ".gitignore", "src/main.rs", "src/nested/deep.rs"]);
        assert!(!truncated);

        let (files, _) = walk(tmp.path(), false, MAX_FILES);
        assert_eq!(files, ["src/main.rs", "src/nested/deep.rs"]);
    }

    #[test]
    fn walk_inside_an_ignored_folder() {
        let tmp = tree();
        let (files, _) = walk(&tmp.path().join("target"), true, MAX_FILES);
        assert_eq!(files, ["debug/app"]);
    }

    #[test]
    fn walk_cap_and_cancel() {
        let tmp = tree();
        let (files, truncated) = walk(tmp.path(), true, 2);
        assert_eq!(files.len(), 2);
        assert!(truncated);
        // Exactly at the cap is not truncated.
        let (files, truncated) = walk(tmp.path(), true, 4);
        assert_eq!((files.len(), truncated), (4, false));

        assert!(walk_files(tmp.path(), true, MAX_FILES, &AtomicBool::new(true)).is_none());
        let (files, _) = walk(&tmp.path().join("missing"), true, MAX_FILES);
        assert!(files.is_empty(), "a vanished root is just empty");
    }

    #[cfg(unix)]
    #[test]
    fn walk_does_not_follow_directory_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tree();
        let root = tmp.path();
        // A cycle, a link to a folder and a link to a file.
        symlink(root, root.join("src").join("loop")).unwrap();
        symlink(root.join("src").join("nested"), root.join("alias")).unwrap();
        symlink(root.join("src").join("main.rs"), root.join("main-link.rs")).unwrap();
        symlink(root.join("nowhere"), root.join("dangling")).unwrap();
        let (files, _) = walk(root, false, MAX_FILES);
        assert_eq!(files, ["main-link.rs", "src/main.rs", "src/nested/deep.rs"]);
    }

    fn wait_results(engine: &SearchEngine, accept: impl Fn(&SearchResults) -> bool) -> SearchResults {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(r) = engine.try_recv() {
                if accept(&r) {
                    return r;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for search results");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn engine_indexes_and_answers_queries() {
        let tmp = tree();
        let engine = SearchEngine::new(Waker::default());
        engine.index(tmp.path(), true, 1);
        engine.query("deep");
        let r = wait_results(&engine, |r| !r.indexing && r.query == "deep");
        assert_eq!(r.generation, 1);
        assert_eq!(r.total, 1);
        assert_eq!(r.hits[0].rel, "src/nested/deep.rs");
        assert_eq!(r.hits[0].path(tmp.path()), tmp.path().join("src").join("nested").join("deep.rs"));
        assert!(!r.truncated);

        // A new query runs against the existing index.
        engine.query("main");
        let r = wait_results(&engine, |r| r.query == "main");
        assert_eq!(r.hits[0].rel, "src/main.rs");

        // Re-indexing picks up new files.
        fs::write(tmp.path().join("src").join("mainframe.rs"), "").unwrap();
        engine.index(tmp.path(), true, 1);
        let r = wait_results(&engine, |r| !r.indexing && r.total == 2);
        assert_eq!(r.hits.len(), 2);

        // Switching root drops the old index at once.
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("mainly.txt"), "").unwrap();
        engine.index(other.path(), true, 2);
        let r = wait_results(&engine, |r| r.generation == 2 && !r.indexing);
        assert_eq!(r.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), ["mainly.txt"]);

        engine.query("");
        let r = wait_results(&engine, |r| r.query.is_empty());
        assert!(r.hits.is_empty());
    }
}
