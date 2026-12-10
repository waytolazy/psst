//! The explorer's tree model: which folders are loaded and expanded, the
//! flattened list of visible rows, and the selection.
//!
//! This is pure data with no IO and no UI. Directory listings are fed in with
//! [`Tree::apply_listing`]; folders that need to be (re)read are handed out by
//! [`Tree::take_stale_visible`]. All state is keyed by path, so refreshing a
//! folder keeps expansion and selection of everything that still exists.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Folders nested deeper than this are not descended into. Real trees never
/// get close; it only bounds recursion through hand-expanded symlink loops.
const MAX_DEPTH: u16 = 256;

/// One file or folder in a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: Arc<Path>,
    /// A folder, or a symlink that points to a folder.
    pub is_dir: bool,
    pub is_symlink: bool,
    /// A dotfile, or a file with the hidden attribute on Windows.
    pub hidden: bool,
    /// Matched by a `.gitignore` rule.
    pub ignored: bool,
}

impl Entry {
    /// The file name for display.
    pub fn name(&self) -> Cow<'_, str> {
        file_name(&self.path)
    }
}

/// Final component of `path` for display (lossy), or the whole path if it has
/// none.
pub fn file_name(path: &Path) -> Cow<'_, str> {
    match path.file_name() {
        Some(n) => n.to_string_lossy(),
        None => path.to_string_lossy(),
    }
}

/// Which entries are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    pub show_hidden: bool,
    /// Hide git-ignored entries instead of only dimming them.
    pub hide_ignored: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Filter { show_hidden: true, hide_ignored: false }
    }
}

impl Filter {
    /// Whether `e` passes the filter.
    pub fn shows(&self, e: &Entry) -> bool {
        (self.show_hidden || !e.hidden) && !(self.hide_ignored && e.ignored)
    }
}

/// Load state of a tracked folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirState {
    /// Never listed yet.
    Unloaded,
    Loaded,
    /// The last attempt to read it failed (permission denied, deleted…).
    Failed(Arc<str>),
}

struct Dir {
    entries: Vec<Entry>,
    state: DirState,
    /// Wants a (re)read the next time it is visible.
    stale: bool,
}

impl Dir {
    fn unloaded() -> Self {
        Dir { entries: Vec::new(), state: DirState::Unloaded, stale: true }
    }
}

/// A non-interactive placeholder row inside a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    Loading,
    Empty,
    Error(Arc<str>),
}

/// What a row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    Entry(Entry),
    /// Placeholder shown inside `dir`.
    Note { dir: Arc<Path>, note: Note },
    /// The inline editor row for a file or folder being created in `parent`.
    Create { parent: Arc<Path>, is_dir: bool },
}

/// One visible line of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub depth: u16,
    pub kind: RowKind,
}

impl Row {
    /// The file or folder of this row, if it is not a placeholder.
    pub fn entry(&self) -> Option<&Entry> {
        match &self.kind {
            RowKind::Entry(e) => Some(e),
            _ => None,
        }
    }
}

/// Outcome of [`Tree::reveal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reveal {
    /// The row is visible and selected.
    Done,
    /// Ancestors are expanded but some are still loading; try again when
    /// listings arrive.
    Pending,
    /// The path is outside the root, does not exist or is filtered out.
    NotFound,
}

/// The tree model. See the module documentation.
pub struct Tree {
    root: Arc<Path>,
    dirs: HashMap<PathBuf, Dir>,
    expanded: HashSet<PathBuf>,
    filter: Filter,
    creating: Option<(Arc<Path>, bool)>,
    rows: Vec<Row>,
    /// The root and every expanded folder reachable from it, in row order.
    visible_dirs: Vec<PathBuf>,
    dirty: bool,
    selected: HashSet<Arc<Path>>,
    /// The row keyboard navigation starts from.
    cursor: Option<Arc<Path>>,
    /// Fixed end of a Shift-range selection.
    anchor: Option<Arc<Path>>,
}

/// Path equality by components, so `C:\r\a` and `C:\r/a` (a joined path vs.
/// a listed one on Windows, where both separators are valid) are the same.
/// `Path`'s `Hash` agrees with this, so map lookups by `&Path` do too.
fn same(a: &Path, b: &Path) -> bool {
    a == b
}

/// Lowercase-insensitive prefix test without allocating.
fn starts_with_ignore_case(name: &str, prefix_lower: &str) -> bool {
    let mut n = name.chars().flat_map(char::to_lowercase);
    prefix_lower.chars().all(|p| n.next() == Some(p))
}

impl Tree {
    /// An unloaded tree rooted at `root`.
    pub fn new(root: PathBuf) -> Self {
        let mut dirs = HashMap::new();
        dirs.insert(root.clone(), Dir::unloaded());
        Tree {
            root: Arc::from(root),
            dirs,
            expanded: HashSet::new(),
            filter: Filter::default(),
            creating: None,
            rows: Vec::new(),
            visible_dirs: Vec::new(),
            dirty: true,
            selected: HashSet::new(),
            cursor: None,
            anchor: None,
        }
    }

    /// The filter in effect.
    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Change which entries are shown.
    pub fn set_filter(&mut self, filter: Filter) {
        if self.filter != filter {
            self.filter = filter;
            self.dirty = true;
        }
    }

    // ------------------------------------------------------------- rows

    /// Rebuild the row list if anything changed. Call before [`Self::rows`].
    pub fn refresh(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let mut rows = std::mem::take(&mut self.rows);
        let mut visible = std::mem::take(&mut self.visible_dirs);
        rows.clear();
        visible.clear();
        self.push_dir(&self.root, 0, &mut rows, &mut visible);
        self.rows = rows;
        self.visible_dirs = visible;
        self.prune_hidden_selection();
    }

    fn push_dir(&self, dir: &Arc<Path>, depth: u16, rows: &mut Vec<Row>, visible: &mut Vec<PathBuf>) {
        visible.push(dir.to_path_buf());
        let creating = self.creating.as_ref().filter(|(p, _)| same(p, dir));
        if let Some((_, is_dir)) = creating {
            rows.push(Row { depth, kind: RowKind::Create { parent: dir.clone(), is_dir: *is_dir } });
        }
        let note = |note| Row { depth, kind: RowKind::Note { dir: dir.clone(), note } };
        let Some(d) = self.dirs.get(&**dir) else {
            return;
        };
        if let DirState::Failed(msg) = &d.state {
            rows.push(note(Note::Error(msg.clone())));
            return;
        }
        let mut shown = 0usize;
        for e in d.entries.iter().filter(|e| self.filter.shows(e)) {
            shown += 1;
            rows.push(Row { depth, kind: RowKind::Entry(e.clone()) });
            if e.is_dir && depth < MAX_DEPTH && self.expanded.contains(&*e.path) {
                self.push_dir(&e.path, depth + 1, rows, visible);
            }
        }
        if shown == 0 && creating.is_none() {
            match d.state {
                // A folder row shows its own spinner; only the root needs a
                // placeholder while its first listing is on the way.
                DirState::Unloaded if depth == 0 => rows.push(note(Note::Loading)),
                DirState::Unloaded => {}
                _ => rows.push(note(Note::Empty)),
            }
        }
    }

    /// Selection can only contain visible rows. Drop what a filter change or a
    /// collapse hid.
    fn prune_hidden_selection(&mut self) {
        if self.selected.is_empty() && self.cursor.is_none() && self.anchor.is_none() {
            return;
        }
        let visible: HashSet<&Path> = self.rows.iter().filter_map(Row::entry).map(|e| &*e.path).collect();
        self.selected.retain(|p| visible.contains(&**p));
        if self.cursor.as_ref().is_some_and(|p| !visible.contains(&**p)) {
            self.cursor = None;
        }
        if self.anchor.as_ref().is_some_and(|p| !visible.contains(&**p)) {
            self.anchor = None;
        }
    }

    /// The visible rows. Only current after [`Self::refresh`].
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The root and all expanded folders that are currently reachable: the
    /// set of folders worth watching for changes.
    pub fn visible_dirs(&self) -> &[PathBuf] {
        &self.visible_dirs
    }

    /// Row index of `path`, if it is visible.
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|r| r.entry().is_some_and(|e| same(&e.path, path)))
    }

    /// Row index of the inline "new file / folder" editor, if one is open.
    pub fn create_row_index(&self) -> Option<usize> {
        self.rows.iter().position(|r| matches!(r.kind, RowKind::Create { .. }))
    }

    // ------------------------------------------------------------- folders

    /// Whether `dir` is expanded (it may still be hidden inside a collapsed
    /// ancestor).
    pub fn is_expanded(&self, dir: &Path) -> bool {
        self.expanded.contains(dir)
    }

    /// All expanded folders (for remembering the state of a workspace root).
    pub fn expanded_dirs(&self) -> impl Iterator<Item = &Path> {
        self.expanded.iter().map(PathBuf::as_path)
    }

    /// Load state of a tracked folder.
    pub fn dir_state(&self, dir: &Path) -> Option<&DirState> {
        self.dirs.get(dir).map(|d| &d.state)
    }

    /// Whether `dir` is the root or a folder that has been expanded at some
    /// point and is still tracked.
    pub fn tracks(&self, dir: &Path) -> bool {
        self.dirs.contains_key(dir)
    }

    /// Look up the listing entry for `path`.
    pub fn entry(&self, path: &Path) -> Option<&Entry> {
        let parent = path.parent()?;
        self.dirs.get(parent)?.entries.iter().find(|e| same(&e.path, path))
    }

    /// Names of everything in `dir`, including entries hidden by the filter.
    /// Empty if `dir` is not loaded.
    pub fn child_names(&self, dir: &Path) -> impl Iterator<Item = Cow<'_, str>> {
        self.dirs.get(dir).into_iter().flat_map(|d| d.entries.iter().map(Entry::name))
    }

    /// Expand a folder. Its listing is requested through
    /// [`Self::take_stale_visible`].
    pub fn expand(&mut self, dir: &Path) {
        if same(dir, &self.root) {
            return;
        }
        if self.expanded.insert(dir.to_path_buf()) {
            self.dirs.entry(dir.to_path_buf()).or_insert_with(Dir::unloaded);
            self.dirty = true;
        }
    }

    /// Collapse a folder. Nested folders stay expanded for when it is opened
    /// again. A selection inside the folder moves to the folder itself.
    pub fn collapse(&mut self, dir: &Path) {
        if !self.expanded.remove(dir) {
            return;
        }
        self.dirty = true;
        // Nothing below is watched while hidden, so re-read it when shown.
        for (p, d) in self.dirs.iter_mut() {
            if p.starts_with(dir) {
                d.stale = true;
            }
        }
        let inside = |p: &Path| !same(p, dir) && p.starts_with(dir);
        let cursor_inside = self.cursor.as_deref().is_some_and(inside);
        let anchor_inside = self.anchor.as_deref().is_some_and(inside);
        let before = self.selected.len();
        self.selected.retain(|p| !inside(p));
        if cursor_inside || anchor_inside || self.selected.len() != before {
            let dir: Arc<Path> = self.shared(dir);
            if cursor_inside {
                self.cursor = Some(dir.clone());
            }
            if anchor_inside {
                self.anchor = Some(dir.clone());
            }
            if self.selected.is_empty() || cursor_inside {
                self.selected.insert(dir);
            }
        }
    }

    /// Expand a collapsed folder, collapse an expanded one.
    pub fn toggle_expanded(&mut self, dir: &Path) {
        if self.is_expanded(dir) {
            self.collapse(dir);
        } else {
            self.expand(dir);
        }
    }

    /// Collapse everything and forget all cached listings except the root's.
    pub fn collapse_all(&mut self) {
        let root = self.root.clone();
        // Reuse the row's own path so it keeps the listing's spelling.
        let top = |p: &Arc<Path>| -> Option<Arc<Path>> {
            let first = p.strip_prefix(&root).ok()?.components().next()?;
            Some(self.shared(&root.join(first)))
        };
        let selected = self.selected.iter().filter_map(top).collect();
        let cursor = self.cursor.as_ref().and_then(top);
        let anchor = self.anchor.as_ref().and_then(top);
        (self.selected, self.cursor, self.anchor) = (selected, cursor, anchor);
        self.expanded.clear();
        self.dirs.retain(|p, _| same(p, &root));
        self.dirty = true;
    }

    /// Replace the set of expanded folders (restoring a remembered state).
    pub fn restore_expanded(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        for dir in dirs {
            if dir.starts_with(&*self.root) {
                self.expand(&dir);
            }
        }
    }

    /// Ask for `dir` to be read again (it changed on disk).
    pub fn mark_stale(&mut self, dir: &Path) {
        if let Some(d) = self.dirs.get_mut(dir) {
            d.stale = true;
        }
    }

    /// Whether `dir` is waiting to be read (again).
    pub fn is_stale(&self, dir: &Path) -> bool {
        self.dirs.get(dir).is_some_and(|d| d.stale)
    }

    /// Ask for every tracked folder to be read again.
    pub fn mark_all_stale(&mut self) {
        for d in self.dirs.values_mut() {
            d.stale = true;
        }
    }

    /// Visible folders that need a (re)read. They are handed out once: the
    /// caller is expected to load them and call [`Self::apply_listing`].
    pub fn take_stale_visible(&mut self) -> Vec<PathBuf> {
        self.refresh();
        let mut out = Vec::new();
        for dir in &self.visible_dirs {
            if let Some(d) = self.dirs.get_mut(dir) {
                if std::mem::take(&mut d.stale) {
                    out.push(dir.clone());
                }
            }
        }
        out
    }

    /// The entry of `dir` that is `p` or contains `p`.
    fn child_towards(dir: &Path, p: &Path) -> Option<PathBuf> {
        let first = p.strip_prefix(dir).ok()?.components().next()?;
        Some(dir.join(first))
    }

    /// Stop tracking everything strictly inside `dir`.
    fn forget_below(&mut self, dir: &Path) {
        let below = |p: &Path| !same(p, dir) && p.starts_with(dir);
        self.expanded.retain(|p| !below(p));
        self.dirs.retain(|p, _| !below(p));
    }

    /// Store the result of reading `dir`. Expansion and selection of entries
    /// that still exist are kept; state of vanished entries is dropped and the
    /// cursor moves to a neighbour. Returns false if `dir` is not tracked
    /// (any more), in which case the listing is ignored.
    pub fn apply_listing(&mut self, dir: &Path, result: Result<Vec<Entry>, String>) -> bool {
        if !self.dirs.contains_key(dir) {
            return false;
        }
        self.dirty = true;
        let entries = match result {
            Ok(entries) => entries,
            Err(msg) => {
                self.forget_below(dir);
                if let Some(d) = self.dirs.get_mut(dir) {
                    d.entries = Vec::new();
                    d.state = DirState::Failed(msg.into());
                }
                let fallback = (!same(dir, &self.root)).then(|| self.shared(dir));
                let below = |p: &Path| !same(p, dir) && p.starts_with(dir);
                self.selected.retain(|p| !below(p));
                if self.cursor.as_deref().is_some_and(below) {
                    self.cursor = fallback.clone();
                    self.selected.extend(fallback.clone());
                }
                if self.anchor.as_deref().is_some_and(below) {
                    self.anchor = fallback;
                }
                return true;
            }
        };

        // name -> is_dir of the new listing.
        let now: HashMap<&Path, bool> = entries.iter().map(|e| (&*e.path, e.is_dir)).collect();
        // `p` (at or below `dir`) no longer exists: its entry is gone, or `p`
        // is inside something that is not a folder any more.
        let lost = |p: &Path| -> bool {
            match Self::child_towards(dir, p) {
                Some(child) => match now.get(child.as_path()) {
                    None => true,
                    Some(is_dir) => !is_dir && !same(&child, p),
                },
                None => false,
            }
        };

        // Move the cursor off a vanished row before the old listing is gone:
        // to whatever now has its name, else the entry that takes its place
        // in the list, else the previous one, else the folder itself.
        let cursor_lost = self.cursor.as_deref().is_some_and(lost);
        let mut replacement: Option<Arc<Path>> = None;
        if cursor_lost {
            let old_child = self.cursor.as_deref().and_then(|c| Self::child_towards(dir, c));
            let visible: Vec<&Entry> = entries.iter().filter(|e| self.filter.shows(e)).collect();
            let same_name = old_child.as_ref().and_then(|child| visible.iter().find(|e| same(&e.path, child)));
            let old_visible_index = old_child.as_ref().and_then(|child| {
                let d = self.dirs.get(dir)?;
                d.entries.iter().filter(|e| self.filter.shows(e)).position(|e| same(&e.path, child))
            });
            replacement = match (same_name, old_visible_index) {
                (Some(e), _) => Some(e.path.clone()),
                (None, Some(i)) if !visible.is_empty() => Some(visible[i.min(visible.len() - 1)].path.clone()),
                _ => None,
            };
            if replacement.is_none() && !same(dir, &self.root) {
                replacement = Some(self.shared(dir));
            }
        }

        let cursor_was_selected = self.cursor.as_ref().is_some_and(|c| self.selected.contains(c));
        self.selected.retain(|p| !lost(p));
        if cursor_lost {
            self.cursor = replacement.clone();
            if cursor_was_selected || self.selected.is_empty() {
                self.selected.extend(replacement.clone());
            }
        }
        if self.anchor.as_deref().is_some_and(lost) {
            self.anchor = self.cursor.clone();
        }

        // Forget folders that vanished or turned into files.
        let no_longer_a_dir = |p: &Path| -> bool {
            Self::child_towards(dir, p).is_some_and(|child| now.get(child.as_path()) != Some(&true))
        };
        let gone: Vec<PathBuf> =
            self.dirs.keys().chain(self.expanded.iter()).filter(|p| no_longer_a_dir(p)).cloned().collect();
        for p in gone {
            self.expanded.remove(&p);
            self.dirs.remove(&p);
        }
        drop(now);

        if let Some(d) = self.dirs.get_mut(dir) {
            d.entries = entries;
            d.state = DirState::Loaded;
        }
        true
    }

    /// Carry the expansion state over when `from` was renamed or moved to
    /// `to`. Listings below `from` are dropped and read again at the new
    /// location once the new path shows up in its parent's listing.
    pub fn rename_path(&mut self, from: &Path, to: &Path) {
        let map = |p: &Path| -> Option<PathBuf> {
            let rest = p.strip_prefix(from).ok()?;
            Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
        };
        let moved: Vec<PathBuf> = self.expanded.iter().filter(|p| p.starts_with(from)).cloned().collect();
        for old in moved {
            self.expanded.remove(&old);
            if let Some(new) = map(&old).filter(|n| n.starts_with(&*self.root)) {
                self.expanded.insert(new);
            }
        }
        self.dirs.retain(|p, _| !p.starts_with(from));
        for dir in self.expanded.iter().filter(|p| p.starts_with(to)) {
            self.dirs.entry(dir.clone()).or_insert_with(Dir::unloaded);
        }
        self.dirty = true;
    }

    // ------------------------------------------------------------- creating

    /// Show (or hide, with `None`) the inline editor row for a new entry in
    /// `parent`, expanding `parent` so the row is visible.
    pub fn set_creating(&mut self, creating: Option<(&Path, bool)>) {
        self.creating = creating.map(|(parent, is_dir)| {
            self.expand(parent);
            (Arc::from(parent), is_dir)
        });
        self.dirty = true;
    }

    // ------------------------------------------------------------- selection

    /// An `Arc` for `path`, reusing the one of its row when there is one.
    fn shared(&self, path: &Path) -> Arc<Path> {
        self.entry(path).map(|e| e.path.clone()).unwrap_or_else(|| Arc::from(path))
    }

    /// The row keyboard navigation starts from.
    pub fn cursor(&self) -> Option<&Path> {
        self.cursor.as_deref()
    }

    /// Whether the row of `path` is selected.
    pub fn is_selected(&self, path: &Path) -> bool {
        self.selected.contains(path)
    }

    /// Number of selected rows.
    pub fn selection_len(&self) -> usize {
        self.selected.len()
    }

    /// Selected paths in the order they appear in the tree.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            return Vec::new();
        }
        self.rows
            .iter()
            .filter_map(Row::entry)
            .filter(|e| self.selected.contains(&e.path))
            .map(|e| e.path.to_path_buf())
            .collect()
    }

    /// Select exactly `path` and make it the cursor and range anchor.
    pub fn select_only(&mut self, path: &Path) {
        let p = self.shared(path);
        self.selected.clear();
        self.selected.insert(p.clone());
        self.cursor = Some(p.clone());
        self.anchor = Some(p);
    }

    /// Add `path` to the selection or remove it (Cmd/Ctrl-click).
    pub fn toggle_selected(&mut self, path: &Path) {
        let p = self.shared(path);
        if !self.selected.remove(&p) {
            self.selected.insert(p.clone());
        }
        self.cursor = Some(p.clone());
        self.anchor = Some(p);
    }

    /// Select every row between the anchor and `path` (Shift-click).
    pub fn select_range_to(&mut self, path: &Path) {
        self.refresh();
        let Some(to) = self.index_of(path) else { return };
        let from = self.anchor.as_deref().and_then(|a| self.index_of(a)).unwrap_or(to);
        self.select_rows(from, to);
    }

    /// Select the entry rows between two indices; `to` becomes the cursor
    /// while the anchor stays at `from`.
    fn select_rows(&mut self, from: usize, to: usize) {
        let (lo, hi) = (from.min(to), from.max(to));
        let Some(rows) = self.rows.get(lo..=hi) else { return };
        self.selected = rows.iter().filter_map(Row::entry).map(|e| e.path.clone()).collect();
        self.cursor = self.rows[to].entry().map(|e| e.path.clone());
        self.anchor = self.rows[from].entry().map(|e| e.path.clone());
    }

    /// Select every visible entry.
    pub fn select_all(&mut self) {
        self.refresh();
        self.selected = self.rows.iter().filter_map(Row::entry).map(|e| e.path.clone()).collect();
    }

    /// Deselect everything and forget the cursor.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
    }

    // ------------------------------------------------------------- keyboard

    fn cursor_index(&self) -> Option<usize> {
        self.cursor.as_deref().and_then(|c| self.index_of(c))
    }

    fn go_to(&mut self, index: usize, extend: bool) {
        if extend {
            let from = self.anchor.as_deref().and_then(|a| self.index_of(a)).unwrap_or(index);
            self.select_rows(from, index);
        } else if let Some(path) = self.rows.get(index).and_then(Row::entry).map(|e| e.path.clone()) {
            self.select_only(&path);
        }
    }

    /// Move the cursor by `delta` entry rows (placeholders are skipped),
    /// stopping at the ends. With `extend` the selection grows from the anchor
    /// (Shift+Arrow). Returns whether the cursor moved.
    pub fn move_cursor(&mut self, delta: isize, extend: bool) -> bool {
        self.refresh();
        if delta == 0 {
            return false;
        }
        let is_entry = |i: usize| self.rows[i].entry().is_some();
        let target = match self.cursor_index() {
            Some(cur) => {
                let mut best = cur;
                let mut left = delta.unsigned_abs();
                let mut i = cur;
                while left > 0 {
                    let next = if delta > 0 { i + 1 } else { i.wrapping_sub(1) };
                    if next >= self.rows.len() {
                        break;
                    }
                    i = next;
                    if is_entry(i) {
                        best = i;
                        left -= 1;
                    }
                }
                (best != cur).then_some(best)
            }
            // No cursor yet: Down starts at the top, Up at the bottom.
            None if delta > 0 => (0..self.rows.len()).find(|i| is_entry(*i)),
            None => (0..self.rows.len()).rev().find(|i| is_entry(*i)),
        };
        match target {
            Some(i) => {
                self.go_to(i, extend);
                true
            }
            None => false,
        }
    }

    /// Jump to the first (Home) or last (End) entry row.
    pub fn move_to_edge(&mut self, first: bool, extend: bool) -> bool {
        self.refresh();
        let mut entries = (0..self.rows.len()).filter(|i| self.rows[*i].entry().is_some());
        let target = if first { entries.next() } else { entries.next_back() };
        match target {
            Some(i) if Some(i) != self.cursor_index() => {
                self.go_to(i, extend);
                true
            }
            _ => false,
        }
    }

    /// Left arrow: collapse the folder under the cursor, or go to its parent.
    pub fn key_left(&mut self) -> bool {
        self.refresh();
        let Some(entry) = self.cursor_index().and_then(|i| self.rows[i].entry().cloned()) else {
            return false;
        };
        if entry.is_dir && self.is_expanded(&entry.path) {
            self.collapse(&entry.path);
            return true;
        }
        match entry.path.parent().map(Path::to_path_buf) {
            Some(parent) if !same(&parent, &self.root) && self.index_of(&parent).is_some() => {
                self.select_only(&parent);
                true
            }
            _ => false,
        }
    }

    /// Right arrow: expand the folder under the cursor, or go to its first
    /// child if it is already expanded.
    pub fn key_right(&mut self) -> bool {
        self.refresh();
        let Some(i) = self.cursor_index() else { return false };
        let Some(entry) = self.rows[i].entry().cloned() else { return false };
        if !entry.is_dir {
            return false;
        }
        if !self.is_expanded(&entry.path) {
            self.expand(&entry.path);
            return true;
        }
        let depth = self.rows[i].depth;
        match self.rows.get(i + 1) {
            Some(Row { depth: d, kind: RowKind::Entry(child) }) if *d == depth + 1 => {
                let child = child.path.clone();
                self.select_only(&child);
                true
            }
            _ => false,
        }
    }

    /// Jump to the next entry whose name starts with `prefix` (ignoring
    /// case), wrapping around. With `include_current` the row under the cursor
    /// may match again, which is what continuing to type a longer prefix
    /// needs. Returns whether a match was found.
    pub fn type_ahead(&mut self, prefix: &str, include_current: bool) -> bool {
        self.refresh();
        let n = self.rows.len();
        if n == 0 || prefix.is_empty() {
            return false;
        }
        let prefix: String = prefix.to_lowercase();
        let start = match self.cursor_index() {
            Some(i) if include_current => i,
            Some(i) => i + 1,
            None => 0,
        };
        let hit = (0..n).map(|k| (start + k) % n).find(|i| {
            self.rows[*i].entry().is_some_and(|e| starts_with_ignore_case(&e.name(), &prefix))
        });
        match hit {
            Some(i) => {
                self.go_to(i, false);
                true
            }
            None => false,
        }
    }

    // ------------------------------------------------------------- reveal

    /// Expand all ancestors of `path` and select its row.
    pub fn reveal(&mut self, path: &Path) -> Reveal {
        let root = self.root.clone();
        let Ok(rel) = path.strip_prefix(&root) else { return Reveal::NotFound };
        let mut components: Vec<_> = rel.components().collect();
        if components.pop().is_none() {
            return Reveal::NotFound;
        }
        // Check `child` against the listing of `dir`.
        let lookup = |tree: &Tree, dir: &Path, child: &Path, want_dir: bool| -> Reveal {
            let Some(d) = tree.dirs.get(dir) else { return Reveal::Pending };
            match d.state {
                DirState::Unloaded => Reveal::Pending,
                DirState::Failed(_) => Reveal::NotFound,
                DirState::Loaded => match d.entries.iter().find(|e| same(&e.path, child)) {
                    Some(e) if tree.filter.shows(e) && (e.is_dir || !want_dir) => Reveal::Done,
                    _ => Reveal::NotFound,
                },
            }
        };
        let mut dir = root.to_path_buf();
        for c in components {
            let child = dir.join(c);
            match lookup(self, &dir, &child, true) {
                Reveal::Done => {}
                other => return other,
            }
            self.expand(&child);
            dir = child;
        }
        match lookup(self, &dir, path, false) {
            Reveal::Done => {}
            other => return other,
        }
        self.refresh();
        self.select_only(path);
        Reveal::Done
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A plain entry for tests.
    pub fn entry(path: impl AsRef<Path>, is_dir: bool) -> Entry {
        Entry { path: Arc::from(path.as_ref()), is_dir, is_symlink: false, hidden: false, ignored: false }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::entry;
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// /r with: a/ (x.txt, y.txt, sub/ (deep.txt)), b/, f1.txt, f2.txt
    fn sample() -> Tree {
        let mut t = Tree::new(p("/r"));
        t.apply_listing(
            Path::new("/r"),
            Ok(vec![entry("/r/a", true), entry("/r/b", true), entry("/r/f1.txt", false), entry("/r/f2.txt", false)]),
        );
        t
    }

    fn load_a(t: &mut Tree) {
        t.apply_listing(
            Path::new("/r/a"),
            Ok(vec![entry("/r/a/sub", true), entry("/r/a/x.txt", false), entry("/r/a/y.txt", false)]),
        );
    }

    fn load_sub(t: &mut Tree) {
        t.apply_listing(Path::new("/r/a/sub"), Ok(vec![entry("/r/a/sub/deep.txt", false)]));
    }

    /// Rows as "depth:name" / "depth:<note>" strings.
    fn view(t: &mut Tree) -> Vec<String> {
        t.refresh();
        t.rows()
            .iter()
            .map(|r| match &r.kind {
                RowKind::Entry(e) => format!("{}:{}", r.depth, e.name()),
                RowKind::Note { note: Note::Loading, .. } => format!("{}:<loading>", r.depth),
                RowKind::Note { note: Note::Empty, .. } => format!("{}:<empty>", r.depth),
                RowKind::Note { note: Note::Error(m), .. } => format!("{}:<error {m}>", r.depth),
                RowKind::Create { is_dir, .. } => format!("{}:<new {}>", r.depth, if *is_dir { "dir" } else { "file" }),
            })
            .collect()
    }

    fn cursor(t: &Tree) -> Option<String> {
        t.cursor().map(|c| c.display().to_string())
    }

    fn selected(t: &mut Tree) -> Vec<String> {
        t.refresh();
        t.selected_paths().iter().map(|p| p.display().to_string()).collect()
    }

    #[test]
    fn root_states() {
        let mut t = Tree::new(p("/r"));
        assert_eq!(view(&mut t), ["0:<loading>"]);
        assert_eq!(t.take_stale_visible(), [p("/r")]);
        assert!(t.take_stale_visible().is_empty(), "handed out only once");

        t.apply_listing(Path::new("/r"), Ok(vec![]));
        assert_eq!(view(&mut t), ["0:<empty>"]);

        t.apply_listing(Path::new("/r"), Err("Permission denied".into()));
        assert_eq!(view(&mut t), ["0:<error Permission denied>"]);
        assert_eq!(t.dir_state(Path::new("/r")), Some(&DirState::Failed("Permission denied".into())));

        t.apply_listing(Path::new("/r"), Ok(vec![entry("/r/x", false)]));
        assert_eq!(view(&mut t), ["0:x"]);
    }

    #[test]
    fn listing_for_untracked_dir_is_ignored() {
        let mut t = sample();
        assert!(!t.apply_listing(Path::new("/r/a"), Ok(vec![entry("/r/a/x.txt", false)])));
        assert!(!t.apply_listing(Path::new("/elsewhere"), Ok(vec![])));
        assert_eq!(view(&mut t), ["0:a", "0:b", "0:f1.txt", "0:f2.txt"]);
    }

    #[test]
    fn expand_loads_lazily_and_collapse_keeps_nested_state() {
        let mut t = sample();
        t.take_stale_visible();
        t.expand(Path::new("/r/a"));
        // Not loaded yet: the folder row carries the spinner, no placeholder.
        assert_eq!(view(&mut t), ["0:a", "0:b", "0:f1.txt", "0:f2.txt"]);
        assert_eq!(t.dir_state(Path::new("/r/a")), Some(&DirState::Unloaded));
        assert_eq!(t.take_stale_visible(), [p("/r/a")]);
        load_a(&mut t);
        assert_eq!(view(&mut t), ["0:a", "1:sub", "1:x.txt", "1:y.txt", "0:b", "0:f1.txt", "0:f2.txt"]);

        t.expand(Path::new("/r/a/sub"));
        assert_eq!(t.take_stale_visible(), [p("/r/a/sub")]);
        load_sub(&mut t);
        assert_eq!(view(&mut t)[..3], ["0:a", "1:sub", "2:deep.txt"]);
        assert_eq!(t.visible_dirs(), [p("/r"), p("/r/a"), p("/r/a/sub")]);

        t.collapse(Path::new("/r/a"));
        assert_eq!(view(&mut t), ["0:a", "0:b", "0:f1.txt", "0:f2.txt"]);
        assert_eq!(t.visible_dirs(), [p("/r")]);
        assert!(t.take_stale_visible().is_empty(), "hidden folders are not reloaded");

        // Re-expanding shows the cached nested state at once and re-reads
        // everything that became visible.
        t.expand(Path::new("/r/a"));
        assert_eq!(view(&mut t)[..3], ["0:a", "1:sub", "2:deep.txt"]);
        assert_eq!(t.take_stale_visible(), [p("/r/a"), p("/r/a/sub")]);
    }

    #[test]
    fn empty_and_failed_folders_show_a_note() {
        let mut t = sample();
        t.expand(Path::new("/r/b"));
        t.apply_listing(Path::new("/r/b"), Ok(vec![]));
        assert_eq!(view(&mut t), ["0:a", "0:b", "1:<empty>", "0:f1.txt", "0:f2.txt"]);
        t.apply_listing(Path::new("/r/b"), Err("Permission denied".into()));
        assert_eq!(view(&mut t), ["0:a", "0:b", "1:<error Permission denied>", "0:f1.txt", "0:f2.txt"]);
    }

    #[test]
    fn refresh_preserves_expansion_and_selection() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.expand(Path::new("/r/a/sub"));
        load_sub(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/x.txt"));
        t.toggle_selected(Path::new("/r/f2.txt"));

        // A new file appears in /r/a and another in the root.
        t.apply_listing(
            Path::new("/r/a"),
            Ok(vec![
                entry("/r/a/sub", true),
                entry("/r/a/new.txt", false),
                entry("/r/a/x.txt", false),
                entry("/r/a/y.txt", false),
            ]),
        );
        t.apply_listing(
            Path::new("/r"),
            Ok(vec![
                entry("/r/a", true),
                entry("/r/b", true),
                entry("/r/f0.txt", false),
                entry("/r/f1.txt", false),
                entry("/r/f2.txt", false),
            ]),
        );
        assert_eq!(
            view(&mut t),
            ["0:a", "1:sub", "2:deep.txt", "1:new.txt", "1:x.txt", "1:y.txt", "0:b", "0:f0.txt", "0:f1.txt", "0:f2.txt"]
        );
        assert_eq!(selected(&mut t), ["/r/a/x.txt", "/r/f2.txt"]);
        assert_eq!(cursor(&t).as_deref(), Some("/r/f2.txt"));
    }

    #[test]
    fn refresh_drops_state_of_vanished_entries() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.expand(Path::new("/r/a/sub"));
        load_sub(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/sub/deep.txt"));
        t.toggle_selected(Path::new("/r/f1.txt"));

        // `a` is deleted.
        t.apply_listing(Path::new("/r"), Ok(vec![entry("/r/b", true), entry("/r/f1.txt", false)]));
        assert_eq!(view(&mut t), ["0:b", "0:f1.txt"]);
        assert!(!t.is_expanded(Path::new("/r/a")));
        assert!(!t.is_expanded(Path::new("/r/a/sub")));
        assert!(!t.tracks(Path::new("/r/a")) && !t.tracks(Path::new("/r/a/sub")));
        assert_eq!(selected(&mut t), ["/r/f1.txt"]);
        assert_eq!(cursor(&t).as_deref(), Some("/r/f1.txt"));
        assert_eq!(t.visible_dirs(), [p("/r")]);

        // If `a` comes back it starts collapsed.
        t.apply_listing(Path::new("/r"), Ok(vec![entry("/r/a", true), entry("/r/b", true)]));
        assert_eq!(view(&mut t), ["0:a", "0:b"]);
    }

    #[test]
    fn folder_replaced_by_file_is_forgotten() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/x.txt"));
        t.apply_listing(Path::new("/r"), Ok(vec![entry("/r/b", true), entry("/r/a", false)]));
        assert_eq!(view(&mut t), ["0:b", "0:a"]);
        assert!(!t.is_expanded(Path::new("/r/a")));
        // The cursor was inside `a`; it lands on what replaced it.
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));
        assert_eq!(selected(&mut t), ["/r/a"]);
    }

    #[test]
    fn cursor_moves_to_neighbour_when_its_row_is_deleted() {
        let mut t = sample();
        t.refresh();
        t.select_only(Path::new("/r/f1.txt"));
        t.apply_listing(Path::new("/r"), Ok(vec![entry("/r/a", true), entry("/r/b", true), entry("/r/f2.txt", false)]));
        assert_eq!(cursor(&t).as_deref(), Some("/r/f2.txt"));
        assert_eq!(selected(&mut t), ["/r/f2.txt"]);

        // Deleting the last row moves up.
        t.apply_listing(Path::new("/r"), Ok(vec![entry("/r/a", true), entry("/r/b", true)]));
        assert_eq!(cursor(&t).as_deref(), Some("/r/b"));

        // Deleting the only child selects the parent folder.
        t.expand(Path::new("/r/b"));
        t.apply_listing(Path::new("/r/b"), Ok(vec![entry("/r/b/only", false)]));
        t.refresh();
        t.select_only(Path::new("/r/b/only"));
        t.apply_listing(Path::new("/r/b"), Ok(vec![]));
        assert_eq!(cursor(&t).as_deref(), Some("/r/b"));
        assert_eq!(selected(&mut t), ["/r/b"]);

        // Everything gone from the root: nothing left to select.
        t.apply_listing(Path::new("/r"), Ok(vec![]));
        assert_eq!(cursor(&t), None);
        assert!(selected(&mut t).is_empty());
    }

    #[test]
    fn failed_listing_forgets_children() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.expand(Path::new("/r/a/sub"));
        load_sub(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/sub/deep.txt"));
        t.apply_listing(Path::new("/r/a"), Err("Permission denied".into()));
        assert_eq!(view(&mut t), ["0:a", "1:<error Permission denied>", "0:b", "0:f1.txt", "0:f2.txt"]);
        assert!(t.is_expanded(Path::new("/r/a")));
        assert!(!t.is_expanded(Path::new("/r/a/sub")));
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));

        // Root failure clears the lot.
        t.apply_listing(Path::new("/r"), Err("gone".into()));
        assert_eq!(view(&mut t), ["0:<error gone>"]);
        assert_eq!(cursor(&t), None);
        assert!(selected(&mut t).is_empty());
        assert_eq!(t.visible_dirs(), [p("/r")]);
    }

    #[test]
    fn filter_hides_and_prunes_selection() {
        let mut t = Tree::new(p("/r"));
        let mut hidden = entry("/r/.env", false);
        hidden.hidden = true;
        let mut ignored = entry("/r/target", true);
        ignored.ignored = true;
        t.apply_listing(Path::new("/r"), Ok(vec![ignored, entry("/r/src", true), hidden, entry("/r/main.rs", false)]));
        assert_eq!(view(&mut t), ["0:target", "0:src", "0:.env", "0:main.rs"]);
        t.select_only(Path::new("/r/.env"));

        t.set_filter(Filter { show_hidden: false, hide_ignored: false });
        assert_eq!(view(&mut t), ["0:target", "0:src", "0:main.rs"]);
        assert_eq!(cursor(&t), None);
        assert!(selected(&mut t).is_empty());

        t.set_filter(Filter { show_hidden: false, hide_ignored: true });
        assert_eq!(view(&mut t), ["0:src", "0:main.rs"]);
        // Hidden entries still count as existing names.
        let names: Vec<String> = t.child_names(Path::new("/r")).map(|n| n.into_owned()).collect();
        assert_eq!(names, ["target", "src", ".env", "main.rs"]);

        // A folder whose entries are all filtered out reads as empty.
        let mut t = Tree::new(p("/r"));
        let mut dot = entry("/r/.hidden", false);
        dot.hidden = true;
        t.apply_listing(Path::new("/r"), Ok(vec![dot]));
        t.set_filter(Filter { show_hidden: false, hide_ignored: false });
        assert_eq!(view(&mut t), ["0:<empty>"]);
    }

    #[test]
    fn click_selection() {
        let mut t = sample();
        t.refresh();
        t.select_only(Path::new("/r/b"));
        assert_eq!(selected(&mut t), ["/r/b"]);

        t.toggle_selected(Path::new("/r/f2.txt"));
        assert_eq!(selected(&mut t), ["/r/b", "/r/f2.txt"]);
        t.toggle_selected(Path::new("/r/b"));
        assert_eq!(selected(&mut t), ["/r/f2.txt"]);
        assert_eq!(cursor(&t).as_deref(), Some("/r/b"), "the cursor follows the click");

        t.select_only(Path::new("/r/a"));
        t.select_range_to(Path::new("/r/f1.txt"));
        assert_eq!(selected(&mut t), ["/r/a", "/r/b", "/r/f1.txt"]);
        // A second Shift-click pivots around the same anchor.
        t.select_range_to(Path::new("/r/b"));
        assert_eq!(selected(&mut t), ["/r/a", "/r/b"]);

        // Ranges work upwards too.
        t.select_only(Path::new("/r/f2.txt"));
        t.select_range_to(Path::new("/r/b"));
        assert_eq!(selected(&mut t), ["/r/b", "/r/f1.txt", "/r/f2.txt"]);
        assert_eq!(cursor(&t).as_deref(), Some("/r/b"));

        t.select_all();
        assert_eq!(t.selection_len(), 4);
        t.clear_selection();
        assert_eq!(t.selection_len(), 0);
        // Without an anchor a Shift-click selects just that row.
        t.select_range_to(Path::new("/r/f1.txt"));
        assert_eq!(selected(&mut t), ["/r/f1.txt"]);
    }

    #[test]
    fn range_selection_skips_placeholder_rows() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        t.apply_listing(Path::new("/r/a"), Ok(vec![]));
        assert_eq!(view(&mut t), ["0:a", "1:<empty>", "0:b", "0:f1.txt", "0:f2.txt"]);
        t.select_only(Path::new("/r/a"));
        t.select_range_to(Path::new("/r/b"));
        assert_eq!(selected(&mut t), ["/r/a", "/r/b"]);
    }

    #[test]
    fn arrow_navigation() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        t.apply_listing(Path::new("/r/a"), Ok(vec![]));
        // rows: a, <empty>, b, f1, f2
        assert!(t.move_cursor(1, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"), "Down with no cursor starts at the top");
        assert!(t.move_cursor(1, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/b"), "placeholder rows are skipped");
        assert!(t.move_cursor(-1, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));
        assert!(!t.move_cursor(-1, false), "stops at the top");
        assert_eq!(selected(&mut t), ["/r/a"]);

        assert!(t.move_cursor(100, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/f2.txt"), "big steps clamp to the end");
        assert!(!t.move_cursor(1, false));
        assert!(t.move_to_edge(true, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));
        assert!(!t.move_to_edge(true, false));
        assert!(t.move_to_edge(false, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/f2.txt"));

        // Up with no cursor starts at the bottom.
        t.clear_selection();
        assert!(t.move_cursor(-1, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/f2.txt"));
        assert!(!t.move_cursor(0, false));
    }

    #[test]
    fn shift_arrows_extend_from_the_anchor() {
        let mut t = sample();
        t.refresh();
        t.select_only(Path::new("/r/b"));
        t.move_cursor(1, true);
        t.move_cursor(1, true);
        assert_eq!(selected(&mut t), ["/r/b", "/r/f1.txt", "/r/f2.txt"]);
        t.move_cursor(-1, true);
        assert_eq!(selected(&mut t), ["/r/b", "/r/f1.txt"]);
        t.move_cursor(-2, true);
        assert_eq!(selected(&mut t), ["/r/a", "/r/b"]);
        // A plain move collapses the selection again.
        t.move_cursor(1, false);
        assert_eq!(selected(&mut t), ["/r/b"]);
        t.move_to_edge(false, true);
        assert_eq!(selected(&mut t), ["/r/b", "/r/f1.txt", "/r/f2.txt"]);
    }

    #[test]
    fn left_and_right_arrows() {
        let mut t = sample();
        t.refresh();
        assert!(!t.key_left() && !t.key_right(), "nothing happens without a cursor");

        t.select_only(Path::new("/r/a"));
        assert!(t.key_right(), "Right expands a collapsed folder");
        assert!(t.is_expanded(Path::new("/r/a")));
        assert!(!t.key_right(), "nothing to enter while it is still loading");
        load_a(&mut t);
        assert!(t.key_right(), "Right on an expanded folder enters it");
        assert_eq!(cursor(&t).as_deref(), Some("/r/a/sub"));
        t.move_cursor(1, false);
        assert_eq!(cursor(&t).as_deref(), Some("/r/a/x.txt"));
        assert!(!t.key_right(), "Right does nothing on a file");

        assert!(t.key_left(), "Left on a file goes to its folder");
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));
        assert!(t.key_left(), "Left on an expanded folder collapses it");
        assert!(!t.is_expanded(Path::new("/r/a")));
        assert!(!t.key_left(), "top-level rows have no parent row");

        // Right on an empty expanded folder stays put.
        t.select_only(Path::new("/r/b"));
        t.key_right();
        t.apply_listing(Path::new("/r/b"), Ok(vec![]));
        assert!(!t.key_right());
        assert_eq!(cursor(&t).as_deref(), Some("/r/b"));
    }

    #[test]
    fn collapsing_moves_inner_selection_to_the_folder() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/x.txt"));
        t.toggle_selected(Path::new("/r/a/y.txt"));
        t.collapse(Path::new("/r/a"));
        assert_eq!(selected(&mut t), ["/r/a"]);
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));

        // A selection elsewhere is untouched.
        t.expand(Path::new("/r/a"));
        t.refresh();
        t.select_only(Path::new("/r/f1.txt"));
        t.collapse(Path::new("/r/a"));
        assert_eq!(selected(&mut t), ["/r/f1.txt"]);
    }

    #[test]
    fn collapse_all_resets() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.expand(Path::new("/r/a/sub"));
        load_sub(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/sub/deep.txt"));
        t.collapse_all();
        assert_eq!(view(&mut t), ["0:a", "0:b", "0:f1.txt", "0:f2.txt"]);
        assert_eq!(selected(&mut t), ["/r/a"]);
        assert_eq!(cursor(&t).as_deref(), Some("/r/a"));
        assert!(!t.tracks(Path::new("/r/a")));
        assert_eq!(t.expanded_dirs().count(), 0);
    }

    #[test]
    fn type_ahead_cycles_and_wraps() {
        let mut t = Tree::new(p("/r"));
        t.apply_listing(
            Path::new("/r"),
            Ok(vec![
                entry("/r/src", true),
                entry("/r/Cargo.lock", false),
                entry("/r/Cargo.toml", false),
                entry("/r/config.yml", false),
                entry("/r/README.md", false),
                entry("/r/Über.txt", false),
            ]),
        );
        assert!(t.type_ahead("c", false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/Cargo.lock"));
        assert!(t.type_ahead("c", false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/Cargo.toml"));
        assert!(t.type_ahead("c", false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/config.yml"));
        assert!(t.type_ahead("c", false), "wraps around");
        assert_eq!(cursor(&t).as_deref(), Some("/r/Cargo.lock"));

        // A longer prefix keeps the current row while it still matches.
        assert!(t.type_ahead("ca", true));
        assert_eq!(cursor(&t).as_deref(), Some("/r/Cargo.lock"));
        assert!(t.type_ahead("cargo.t", true));
        assert_eq!(cursor(&t).as_deref(), Some("/r/Cargo.toml"));
        assert!(t.type_ahead("CO", true));
        assert_eq!(cursor(&t).as_deref(), Some("/r/config.yml"));

        assert!(t.type_ahead("ü", false), "case folding is Unicode aware");
        assert_eq!(cursor(&t).as_deref(), Some("/r/Über.txt"));
        assert!(!t.type_ahead("zzz", false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/Über.txt"), "no match leaves the cursor alone");
        assert!(!t.type_ahead("", false));
        assert_eq!(selected(&mut t), ["/r/Über.txt"]);
    }

    #[test]
    fn reveal_expands_ancestors_step_by_step() {
        let mut t = sample();
        t.take_stale_visible();
        let target = Path::new("/r/a/sub/deep.txt");

        assert_eq!(t.reveal(target), Reveal::Pending);
        assert!(t.is_expanded(Path::new("/r/a")));
        assert_eq!(t.take_stale_visible(), [p("/r/a")]);
        load_a(&mut t);

        assert_eq!(t.reveal(target), Reveal::Pending);
        assert_eq!(t.take_stale_visible(), [p("/r/a/sub")]);
        load_sub(&mut t);

        assert_eq!(t.reveal(target), Reveal::Done);
        assert_eq!(cursor(&t).as_deref(), Some("/r/a/sub/deep.txt"));
        assert_eq!(selected(&mut t), ["/r/a/sub/deep.txt"]);
        assert!(t.index_of(target).is_some());

        // Revealing a folder selects it without expanding it.
        assert_eq!(t.reveal(Path::new("/r/b")), Reveal::Done);
        assert!(!t.is_expanded(Path::new("/r/b")));
    }

    #[test]
    fn reveal_failures() {
        let mut t = sample();
        assert_eq!(t.reveal(Path::new("/elsewhere/x")), Reveal::NotFound);
        assert_eq!(t.reveal(Path::new("/r")), Reveal::NotFound, "the root has no row");
        assert_eq!(t.reveal(Path::new("/r/missing.txt")), Reveal::NotFound);
        assert_eq!(t.reveal(Path::new("/r/f1.txt/inside")), Reveal::NotFound, "a file is not a folder");

        t.expand(Path::new("/r/a"));
        t.apply_listing(Path::new("/r/a"), Err("Permission denied".into()));
        assert_eq!(t.reveal(Path::new("/r/a/x.txt")), Reveal::NotFound);

        // Filtered-out targets cannot be shown.
        let mut t = Tree::new(p("/r"));
        let mut dot = entry("/r/.env", false);
        dot.hidden = true;
        t.apply_listing(Path::new("/r"), Ok(vec![dot]));
        t.set_filter(Filter { show_hidden: false, hide_ignored: false });
        assert_eq!(t.reveal(Path::new("/r/.env")), Reveal::NotFound);

        // While the root itself is loading the answer is "not yet".
        let mut t = Tree::new(p("/r"));
        assert_eq!(t.reveal(Path::new("/r/x")), Reveal::Pending);
    }

    /// Windows accepts both separators, so a path joined by the tree
    /// (`C:\r\a`) and one from a listing or the user (`C:/r/a`) must match.
    #[cfg(windows)]
    #[test]
    fn mixed_separators_name_the_same_entry() {
        let mut t = Tree::new(p(r"C:\r"));
        t.apply_listing(Path::new(r"C:\r"), Ok(vec![entry("C:/r/a", true), entry(r"C:\r\f.txt", false)]));
        t.expand(Path::new(r"C:\r\a"));
        t.apply_listing(Path::new("C:/r/a"), Ok(vec![entry(r"C:\r\a\x", false)]));
        assert_eq!(t.reveal(Path::new("C:/r/a/x")), Reveal::Done);
        t.apply_listing(Path::new(r"C:\r"), Ok(vec![entry(r"C:\r\a", true), entry("C:/r/f.txt", false)]));
        t.refresh();
        assert!(t.is_expanded(Path::new("C:/r/a")));
        assert_eq!(t.selection_len(), 1);
        assert_eq!(cursor(&t).as_deref(), Some(r"C:\r\a\x"));
    }

    #[test]
    fn rename_carries_state_to_the_new_path() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        t.expand(Path::new("/r/a/sub"));
        load_sub(&mut t);
        t.refresh();
        t.select_only(Path::new("/r/a/sub/deep.txt"));
        t.take_stale_visible();

        t.rename_path(Path::new("/r/a"), Path::new("/r/z"));
        assert!(t.is_expanded(Path::new("/r/z")) && t.is_expanded(Path::new("/r/z/sub")));
        assert!(!t.is_expanded(Path::new("/r/a")) && !t.tracks(Path::new("/r/a")));
        // The old rows are gone, and so is the selection that was on them.
        assert!(selected(&mut t).is_empty());

        // The parent listing arrives with the new name; the folder is still
        // expanded and its contents are requested at the new location.
        t.apply_listing(
            Path::new("/r"),
            Ok(vec![entry("/r/b", true), entry("/r/z", true), entry("/r/f1.txt", false), entry("/r/f2.txt", false)]),
        );
        assert_eq!(t.take_stale_visible(), [p("/r/z")]);
        t.apply_listing(
            Path::new("/r/z"),
            Ok(vec![entry("/r/z/sub", true), entry("/r/z/x.txt", false), entry("/r/z/y.txt", false)]),
        );
        assert_eq!(t.take_stale_visible(), [p("/r/z/sub")]);
        t.apply_listing(Path::new("/r/z/sub"), Ok(vec![entry("/r/z/sub/deep.txt", false)]));
        assert_eq!(
            view(&mut t),
            ["0:b", "0:z", "1:sub", "2:deep.txt", "1:x.txt", "1:y.txt", "0:f1.txt", "0:f2.txt"]
        );
        assert_eq!(t.reveal(Path::new("/r/z/sub/deep.txt")), Reveal::Done);

        // A sibling whose name only shares a prefix is not touched.
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        t.expand(Path::new("/r/b"));
        t.rename_path(Path::new("/r/a"), Path::new("/r/ab"));
        assert!(t.is_expanded(Path::new("/r/b")) && t.is_expanded(Path::new("/r/ab")));
    }

    #[test]
    fn create_row_appears_first_in_its_folder() {
        let mut t = sample();
        t.set_creating(Some((Path::new("/r"), false)));
        assert_eq!(view(&mut t), ["0:<new file>", "0:a", "0:b", "0:f1.txt", "0:f2.txt"]);
        assert_eq!(t.create_row_index(), Some(0));

        // Creating inside a collapsed folder expands it, even before it loads.
        t.set_creating(Some((Path::new("/r/b"), true)));
        assert!(t.is_expanded(Path::new("/r/b")));
        assert_eq!(view(&mut t), ["0:a", "0:b", "1:<new dir>", "0:f1.txt", "0:f2.txt"]);
        t.apply_listing(Path::new("/r/b"), Ok(vec![]));
        assert_eq!(view(&mut t), ["0:a", "0:b", "1:<new dir>", "0:f1.txt", "0:f2.txt"], "no <empty> note next to it");
        assert_eq!(t.create_row_index(), Some(2));

        t.set_creating(None);
        assert_eq!(view(&mut t), ["0:a", "0:b", "1:<empty>", "0:f1.txt", "0:f2.txt"]);
        assert_eq!(t.create_row_index(), None);
    }

    #[test]
    fn stale_marks() {
        let mut t = sample();
        t.expand(Path::new("/r/a"));
        load_a(&mut t);
        assert_eq!(t.take_stale_visible(), [p("/r"), p("/r/a")]);
        t.mark_stale(Path::new("/r/a"));
        t.mark_stale(Path::new("/r/untracked"));
        assert_eq!(t.take_stale_visible(), [p("/r/a")]);
        t.mark_all_stale();
        assert_eq!(t.take_stale_visible(), [p("/r"), p("/r/a")]);
    }

    #[test]
    fn restore_expanded_ignores_foreign_paths() {
        let mut t = sample();
        t.restore_expanded(vec![p("/r/a"), p("/other/x"), p("/r")]);
        assert_eq!(t.expanded_dirs().collect::<Vec<_>>(), [Path::new("/r/a")]);
    }

    #[test]
    fn many_entries_stay_cheap() {
        let mut t = Tree::new(p("/r"));
        let entries: Vec<Entry> = (0..50_000).map(|i| entry(format!("/r/file{i}.txt"), false)).collect();
        t.apply_listing(Path::new("/r"), Ok(entries.clone()));
        t.refresh();
        assert_eq!(t.rows().len(), 50_000);
        t.select_all();
        assert_eq!(t.selection_len(), 50_000);
        // Re-listing with everything selected must not be quadratic.
        let started = std::time::Instant::now();
        t.apply_listing(Path::new("/r"), Ok(entries[..40_000].to_vec()));
        t.refresh();
        assert_eq!(t.selection_len(), 40_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(t.move_to_edge(false, false));
        assert_eq!(cursor(&t).as_deref(), Some("/r/file39999.txt"));
    }
}
