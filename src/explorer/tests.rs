//! End-to-end tests: a real `Explorer` with its background threads, drawn
//! into a headless egui context and driven with synthetic input.

use super::dialogs::Dialog;
use super::tree::{DirState, RowKind};
use super::Explorer;
use crate::bus::{AppCommand, Ctx};
use crate::lsp::LspManager;
use crate::settings::Settings;
use crate::theme::Theme;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PANEL: Rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(260.0, 600.0));

struct Harness {
    egui: egui::Context,
    explorer: Explorer,
    settings: Settings,
    theme: Theme,
    lsp: LspManager,
    cmds: Vec<AppCommand>,
    root: PathBuf,
    /// Width of what the explorer drew last frame.
    drawn_width: f32,
    _tmp: tempfile::TempDir,
}

impl Harness {
    /// An explorer on a fresh folder containing `files` (a trailing `/`
    /// makes a folder), with the root listing already loaded.
    fn new(files: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // The spelling the explorer itself uses: on Windows `canonicalize`
        // gives a verbatim `\\?\C:\..` path, which `Path` equality treats as
        // different from the plain `C:\..` the explorer keys its tree by.
        let root = super::fs_ops::normalize(tmp.path());
        for f in files {
            let path = root.join(f);
            if f.ends_with('/') {
                fs::create_dir_all(&path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "").unwrap();
            }
        }
        let mut h = Harness {
            egui: egui::Context::default(),
            explorer: Explorer::new(root.clone()),
            settings: Settings::default(),
            theme: Theme::oled(),
            lsp: LspManager::new(),
            cmds: Vec::new(),
            root,
            drawn_width: 0.0,
            _tmp: tmp,
        };
        h.wait("root listing", |h| h.explorer.tree.dir_state(&h.root) == Some(&DirState::Loaded));
        h
    }

    /// Draw one frame with the given input events.
    fn frame_with(&mut self, events: Vec<Event>, modifiers: Modifiers) {
        let mut all = vec![Event::ModifiersChanged(modifiers)];
        all.extend(events);
        let input = RawInput { screen_rect: Some(PANEL), events: all, ..Default::default() };
        let mut width = 0.0;
        let output = self.egui.run_ui(input, |ui| {
            let mut ctx = Ctx {
                theme: &self.theme,
                settings: &self.settings,
                root: &self.root,
                cmds: &mut self.cmds,
                lsp: &mut self.lsp,
                window: None,
            };
            self.explorer.ui(ui, &mut ctx);
            width = ui.min_rect().width();
        });
        // Nothing is rendered here, so the texture updates go unused.
        output.drop_without_applying_deltas();
        self.drawn_width = width;
    }

    fn frame(&mut self) {
        self.frame_with(Vec::new(), Modifiers::NONE);
    }

    /// Draw frames until `done` holds; fail after ten seconds.
    fn wait(&mut self, what: &str, done: impl Fn(&Harness) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.frame();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}; rows: {:?}", self.rows());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        self.frame_with(vec![event(true)], modifiers);
        self.frame_with(vec![event(false)], Modifiers::NONE);
    }

    fn key(&mut self, key: Key) {
        self.press(key, Modifiers::NONE);
    }

    fn type_text(&mut self, text: &str) {
        self.frame_with(vec![Event::Text(text.to_string())], Modifiers::NONE);
        self.frame();
    }

    fn click(&mut self, pos: Pos2, button: PointerButton) {
        let event = |pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
        self.frame_with(vec![Event::PointerMoved(pos)], Modifiers::NONE);
        self.frame_with(vec![event(true)], Modifiers::NONE);
        self.frame_with(vec![event(false)], Modifiers::NONE);
        self.frame();
    }

    /// Give the tree keyboard focus.
    fn focus_tree(&mut self) {
        self.explorer.focus_tree = true;
        self.frame();
        self.frame();
    }

    /// Visible rows as indented names.
    fn rows(&self) -> Vec<String> {
        let rows = self.explorer.tree.rows().iter().map(|r| {
            let indent = "  ".repeat(usize::from(r.depth));
            match &r.kind {
                RowKind::Entry(e) => format!("{indent}{}", e.name()),
                RowKind::Note { note, .. } => format!("{indent}<{note:?}>"),
                RowKind::Create { .. } => format!("{indent}<new>"),
            }
        });
        rows.collect()
    }

    fn cursor(&self) -> Option<String> {
        let cursor = self.explorer.tree.cursor()?;
        Some(cursor.strip_prefix(&self.root).unwrap_or(cursor).to_string_lossy().replace('\\', "/"))
    }

    fn sent(&self, wanted: &AppCommand) -> bool {
        self.cmds.contains(wanted)
    }

    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.root.clone(), |p, part| p.join(part))
    }
}

#[test]
fn loads_sorted_root_and_stays_within_the_panel() {
    let h = Harness::new(&["src/main.rs", "docs/", "b.txt", "A.txt", "file10", "file2", ".git/HEAD"]);
    assert_eq!(h.rows(), ["docs", "src", "A.txt", "b.txt", "file2", "file10"]);
    assert!(h.drawn_width <= PANEL.width() + 0.5, "content is {} wide", h.drawn_width);
    // Reading the root asks git to refresh at most once, not continuously.
    let refreshes = h.cmds.iter().filter(|c| **c == AppCommand::RefreshGit).count();
    assert!(refreshes <= 1, "{refreshes} refreshes");
}

#[test]
fn keyboard_navigation_expands_and_opens() {
    let mut h = Harness::new(&["src/main.rs", "src/lib.rs", "README.md"]);
    h.focus_tree();
    h.key(Key::ArrowDown);
    assert_eq!(h.cursor().as_deref(), Some("src"));

    h.key(Key::ArrowRight);
    h.wait("src listing", |h| h.rows().len() == 4);
    assert_eq!(h.rows(), ["src", "  lib.rs", "  main.rs", "README.md"]);
    h.key(Key::ArrowRight);
    assert_eq!(h.cursor().as_deref(), Some("src/lib.rs"));
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    assert!(h.sent(&AppCommand::OpenFile(h.path("src/main.rs"))));

    // Left goes to the parent, then collapses it.
    h.key(Key::ArrowLeft);
    assert_eq!(h.cursor().as_deref(), Some("src"));
    h.key(Key::ArrowLeft);
    h.frame();
    assert_eq!(h.rows(), ["src", "README.md"]);

    // Enter on a folder toggles it.
    h.key(Key::Enter);
    h.wait("src expanded again", |h| h.rows().len() == 4);

    // Typing jumps to the next entry with that prefix.
    h.type_text("r");
    assert_eq!(h.cursor().as_deref(), Some("README.md"));
    h.key(Key::Home);
    assert_eq!(h.cursor().as_deref(), Some("src"));
    h.key(Key::End);
    assert_eq!(h.cursor().as_deref(), Some("README.md"));
    h.press(Key::ArrowUp, Modifiers::SHIFT);
    assert_eq!(h.explorer.tree.selection_len(), 2);
    h.key(Key::Escape);
    assert_eq!(h.explorer.tree.selection_len(), 0);
}

#[test]
fn keys_do_nothing_without_focus() {
    let mut h = Harness::new(&["a.txt", "b.txt"]);
    h.key(Key::ArrowDown);
    h.key(Key::Delete);
    h.type_text("b");
    assert_eq!(h.cursor(), None);
    assert!(h.explorer.dialog.is_none());
}

#[test]
fn rename_with_f2() {
    let mut h = Harness::new(&["notes.txt", "taken.txt"]);
    h.focus_tree();
    h.key(Key::ArrowDown);
    h.key(Key::F2);
    h.wait("the editor", |h| h.explorer.edit.as_ref().is_some_and(|e| e.frames >= 2));
    assert_eq!(h.explorer.edit.as_ref().map(|e| e.text.as_str()), Some("notes.txt"));

    // The stem is pre-selected, so typing replaces it and keeps ".txt".
    h.type_text("taken");
    assert_eq!(h.explorer.edit.as_ref().map(|e| e.text.as_str()), Some("taken.txt"));
    assert!(h.explorer.edit.as_ref().is_some_and(|e| e.error.is_some()), "the clash is flagged while typing");

    // Enter with an invalid name keeps the editor open and changes nothing.
    h.key(Key::Enter);
    h.frame();
    assert!(h.explorer.edit.is_some());
    assert!(h.path("notes.txt").exists());

    h.press(Key::A, Modifiers::COMMAND);
    h.type_text("journal.md");
    assert!(h.explorer.edit.as_ref().is_some_and(|e| e.error.is_none()));
    h.key(Key::Enter);
    h.wait("the rename", |h| h.rows() == ["journal.md", "taken.txt"]);
    assert!(h.explorer.edit.is_none());
    assert!(h.sent(&AppCommand::PathRenamed { from: h.path("notes.txt"), to: h.path("journal.md") }));
    assert!(h.sent(&AppCommand::RefreshGit));
    h.wait("the renamed row to be selected", |h| h.cursor().as_deref() == Some("journal.md"));
    assert!(h.path("journal.md").exists() && !h.path("notes.txt").exists());
}

#[test]
fn escape_cancels_a_rename() {
    let mut h = Harness::new(&["notes.txt"]);
    h.focus_tree();
    h.key(Key::ArrowDown);
    h.key(Key::F2);
    h.wait("the editor", |h| h.explorer.edit.as_ref().is_some_and(|e| e.frames >= 2));
    h.type_text("other");
    h.key(Key::Escape);
    h.frame();
    assert!(h.explorer.edit.is_none());
    assert!(h.path("notes.txt").exists() && !h.path("other.txt").exists());
    assert!(!h.cmds.iter().any(|c| matches!(c, AppCommand::PathRenamed { .. })));
}

#[test]
fn create_file_and_folder_inline() {
    let mut h = Harness::new(&["src/lib.rs"]);
    let src = h.path("src");
    h.explorer.start_create(&src, false);
    h.wait("the editor", |h| h.explorer.edit.as_ref().is_some_and(|e| e.frames >= 2));
    assert!(h.rows().iter().any(|r| r == "  <new>"), "{:?}", h.rows());
    h.type_text("new.rs");
    h.key(Key::Enter);
    h.wait("the new file", |h| h.rows() == ["src", "  lib.rs", "  new.rs"]);
    assert!(h.path("src/new.rs").is_file());
    assert!(h.sent(&AppCommand::OpenFile(h.path("src/new.rs"))), "a new file is opened");
    h.wait("the new file to be selected", |h| h.cursor().as_deref() == Some("src/new.rs"));

    let root = h.root.clone();
    h.explorer.start_create(&root, true);
    h.wait("the editor", |h| h.explorer.edit.as_ref().is_some_and(|e| e.frames >= 2));
    h.type_text("assets");
    h.key(Key::Enter);
    h.wait("the new folder", |h| h.rows().first().map(String::as_str) == Some("assets"));
    assert!(h.path("assets").is_dir());

    // An empty name just closes the editor.
    h.explorer.start_create(&root, false);
    h.wait("the editor", |h| h.explorer.edit.as_ref().is_some_and(|e| e.frames >= 2));
    h.key(Key::Enter);
    h.frame();
    assert!(h.explorer.edit.is_none());
    assert!(!h.rows().iter().any(|r| r.contains("<new>")));
}

#[test]
fn delete_asks_first_and_escape_backs_out() {
    let mut h = Harness::new(&["keep.txt"]);
    h.focus_tree();
    h.key(Key::ArrowDown);
    h.key(Key::Delete);
    assert_eq!(h.explorer.dialog, Some(Dialog::Trash { paths: vec![h.path("keep.txt")] }));
    h.frame();
    h.key(Key::Escape);
    assert!(h.explorer.dialog.is_none());
    h.frame();
    assert!(h.path("keep.txt").exists());
    assert!(!h.cmds.iter().any(|c| matches!(c, AppCommand::PathDeleted(_))));
}

#[test]
fn permanent_delete_needs_an_explicit_click() {
    let mut h = Harness::new(&["precious.txt"]);
    let paths = vec![h.path("precious.txt")];
    h.explorer.dialog = Some(Dialog::DeleteForever { paths: paths.clone(), reason: "no trash".into() });
    h.frame();
    // Enter must not confirm something irreversible.
    h.key(Key::Enter);
    h.frame();
    assert!(h.explorer.dialog.is_some());
    assert!(h.path("precious.txt").exists());

    // Confirming runs the delete and tells the app.
    let dialog = h.explorer.dialog.take().unwrap();
    assert_eq!(dialog, Dialog::DeleteForever { paths, reason: "no trash".into() });
    h.explorer.spawn(super::jobs::Job::Delete { paths: vec![h.path("precious.txt")] }, &mut Vec::new());
    h.wait("the delete", |h| h.sent(&AppCommand::PathDeleted(h.path("precious.txt"))));
    assert!(!h.path("precious.txt").exists());
    h.wait("the row to go", |h| h.rows() == ["<Empty>"]);
}

#[test]
fn search_finds_opens_and_clears() {
    let mut h = Harness::new(&["src/nested/deep.rs", "src/main.rs", "README.md", ".git/config"]);
    h.explorer.focus_search();
    h.frame();
    h.frame();
    h.type_text("deep");
    h.wait("results", |h| !h.explorer.search.results.hits.is_empty() && h.explorer.search.results.query == "deep");
    let hits: Vec<&str> = h.explorer.search.results.hits.iter().map(|x| x.rel.as_str()).collect();
    assert_eq!(hits, ["src/nested/deep.rs"]);
    assert!(h.drawn_width <= PANEL.width() + 0.5, "content is {} wide", h.drawn_width);

    h.key(Key::Enter);
    assert!(h.sent(&AppCommand::OpenFile(h.path("src/nested/deep.rs"))));

    // Escape clears the query and the tree comes back.
    h.key(Key::Escape);
    assert_eq!(h.explorer.search.query, "");
    h.frame();
    assert_eq!(h.rows(), ["src", "README.md"]);

    // A query without matches says so instead of showing stale hits.
    h.type_text("zzzz");
    h.wait("empty results", |h| h.explorer.search.results.query == "zzzz" && !h.explorer.search.results.indexing);
    assert!(h.explorer.search.results.hits.is_empty());
}

#[test]
fn search_selection_follows_arrow_keys() {
    let mut h = Harness::new(&["a/mod.rs", "b/mod.rs", "c/mod.rs"]);
    h.explorer.focus_search();
    h.frame();
    h.frame();
    h.type_text("mod");
    h.wait("results", |h| h.explorer.search.results.hits.len() == 3);
    h.key(Key::ArrowDown);
    h.key(Key::ArrowDown);
    h.key(Key::ArrowDown);
    assert_eq!(h.explorer.search.selected, 2, "stops at the last hit");
    h.key(Key::ArrowUp);
    h.key(Key::Enter);
    assert!(h.sent(&AppCommand::OpenFile(h.path("b/mod.rs"))));
}

#[test]
fn reveal_expands_ancestors_and_selects() {
    let mut h = Harness::new(&["a/b/c/target.txt", "a/b/other.txt", "z.txt"]);
    let target = h.path("a/b/c/target.txt");
    h.explorer.reveal(&target);
    h.wait("the reveal", |h| h.cursor().as_deref() == Some("a/b/c/target.txt"));
    assert_eq!(h.rows(), ["a", "  b", "    c", "      target.txt", "    other.txt", "z.txt"]);
    assert!(h.explorer.reveal.is_none());

    // Unknown and foreign paths are dropped without getting stuck.
    h.explorer.reveal(&h.path("a/missing.txt"));
    h.wait("the reveal to give up", |h| h.explorer.reveal.is_none());
    h.explorer.reveal(Path::new("/definitely/not/in/this/workspace"));
    assert!(h.explorer.reveal.is_none());
    assert_eq!(h.cursor().as_deref(), Some("a/b/c/target.txt"));
}

#[test]
fn picks_up_changes_made_outside() {
    let mut h = Harness::new(&["src/a.rs"]);
    let src = h.path("src");
    h.explorer.tree.expand(&src);
    h.wait("src listing", |h| h.rows() == ["src", "  a.rs"]);
    // Let the watcher settle on the expanded folders.
    for _ in 0..20 {
        h.frame();
        std::thread::sleep(Duration::from_millis(10));
    }
    h.cmds.clear();

    fs::write(h.path("src/b.rs"), "").unwrap();
    fs::write(h.path("top.txt"), "").unwrap();
    h.wait("the new files", |h| h.rows() == ["src", "  a.rs", "  b.rs", "top.txt"]);
    assert!(h.explorer.tree.is_expanded(&src), "expansion survives a refresh");
    h.wait("a git refresh", |h| h.sent(&AppCommand::RefreshGit));

    fs::remove_dir_all(&src).unwrap();
    h.wait("the folder to go", |h| h.rows() == ["top.txt"]);
}

#[test]
fn survives_the_root_disappearing() {
    let mut h = Harness::new(&["a.txt"]);
    let parked = h.root.with_extension("parked");
    fs::rename(&h.root, &parked).unwrap();
    h.wait("the error row", |h| h.rows().first().is_some_and(|r| r.contains("Error")));
    assert_eq!(h.rows().len(), 1);

    // When the folder comes back the tree recovers on its own.
    fs::rename(&parked, &h.root).unwrap();
    fs::write(h.path("b.txt"), "").unwrap();
    h.wait("the root to come back", |h| h.rows() == ["a.txt", "b.txt"]);
}

#[test]
fn switching_roots_resets_and_remembers_expansion() {
    let mut h = Harness::new(&["one/inner.txt", "two/x.txt"]);
    let one = h.path("one");
    h.explorer.tree.expand(&one);
    h.wait("one listing", |h| h.rows() == ["one", "  inner.txt", "two"]);
    h.explorer.tree.select_only(&h.path("two"));
    let first = h.root.clone();

    let second = h.path("two");
    h.root = second.clone();
    h.frame();
    assert_eq!(h.explorer.root(), second);
    h.wait("the second root", |h| h.rows() == ["x.txt"]);
    assert_eq!(h.cursor(), None, "selection does not leak between roots");

    h.root = first.clone();
    h.wait("the first root with its expansion", |h| h.rows() == ["one", "  inner.txt", "two"]);

    // Setting the same root again is a no-op.
    let generation = h.explorer.generation;
    h.explorer.set_root(first);
    assert_eq!(h.explorer.generation, generation);
}

#[test]
fn settings_filter_hidden_and_ignored_entries() {
    let mut h = Harness::new(&[".git/HEAD", ".env", "target/out", "src/main.rs", "build.log"]);
    fs::write(h.path(".gitignore"), "target/\n*.log\n").unwrap();
    h.wait("gitignore to apply", |h| h.explorer.tree.entry(&h.path("target")).is_some_and(|e| e.ignored));
    assert_eq!(h.rows(), ["src", "target", ".env", ".gitignore", "build.log"]);

    h.settings.explorer.show_hidden = false;
    h.frame();
    assert_eq!(h.rows(), ["src", "target", "build.log"]);
    h.settings.explorer.respect_gitignore = true;
    h.frame();
    assert_eq!(h.rows(), ["src"]);
}

#[test]
fn drop_targets() {
    let mut h = Harness::new(&["dir/inner/deep.txt", "dir/file.txt", "other/", "top.txt"]);
    for d in ["dir", "dir/inner"] {
        let p = h.path(d);
        h.explorer.tree.expand(&p);
    }
    h.wait("listings", |h| h.rows().len() == 6);
    assert_eq!(h.rows(), ["dir", "  inner", "    deep.txt", "  file.txt", "other", "top.txt"]);
    let target = |h: &Harness, row: f32, src: &str| h.explorer.drop_target(row, &[h.path(src)]);

    assert_eq!(target(&h, 4.0, "top.txt"), Some(h.path("other")), "onto a folder row");
    assert_eq!(target(&h, 3.0, "top.txt"), Some(h.path("dir")), "onto a file: its folder");
    assert_eq!(target(&h, 2.0, "top.txt"), Some(h.path("dir/inner")));
    assert_eq!(target(&h, 99.0, "dir/file.txt"), Some(h.root.clone()), "empty space: the root");
    assert_eq!(target(&h, 5.0, "dir/file.txt"), Some(h.root.clone()));

    assert_eq!(target(&h, 99.0, "top.txt"), None, "already in the root");
    assert_eq!(target(&h, 3.0, "dir/file.txt"), None, "already in that folder");
    assert_eq!(target(&h, 0.0, "dir"), None, "a folder onto itself");
    assert_eq!(target(&h, 1.0, "dir"), None, "a folder into its own subfolder");
    assert_eq!(target(&h, 2.0, "dir"), None);
    assert_eq!(target(&h, 4.0, "dir"), Some(h.path("other")));
    // With several sources one movable source is enough.
    assert_eq!(h.explorer.drop_target(1.0, &[h.path("dir"), h.path("top.txt")]), Some(h.path("dir/inner")));
}

#[test]
fn move_job_updates_tree_and_reports_conflicts() {
    let mut h = Harness::new(&["dest/b.txt", "a.txt", "b.txt"]);
    let dest = h.path("dest");
    let job = super::jobs::Job::Move { sources: vec![h.path("a.txt"), h.path("b.txt")], dest: dest.clone(), overwrite: false };
    h.explorer.spawn(job, &mut Vec::new());
    h.wait("the move", |h| h.sent(&AppCommand::PathRenamed { from: h.path("a.txt"), to: h.path("dest/a.txt") }));
    // The destination opens to show what arrived; the conflict is asked about.
    h.wait("the moved file to be revealed", |h| h.cursor().as_deref() == Some("dest/a.txt"));
    assert_eq!(h.rows(), ["dest", "  a.txt", "  b.txt", "b.txt"]);
    assert_eq!(h.explorer.dialog, Some(Dialog::Replace { sources: vec![h.path("b.txt")], dest }));
    h.frame();
    h.key(Key::Escape);
    assert!(h.explorer.dialog.is_none());
    assert!(h.path("b.txt").exists());
}

#[test]
fn clicking_rows_selects_toggles_and_opens_menus() {
    let mut h = Harness::new(&["dir/x.txt", "file.txt"]);
    // Rows start below the header and the search box; find them by probing.
    let row_y = |h: &mut Harness, name: &str| -> f32 {
        let wanted = h.path(name);
        for y in (40..400).step_by(4) {
            let pos = Pos2::new(120.0, y as f32);
            h.frame_with(vec![Event::PointerMoved(pos)], Modifiers::NONE);
            h.frame_with(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::COMMAND }], Modifiers::COMMAND);
            h.frame_with(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::COMMAND }], Modifiers::COMMAND);
            h.frame();
            let hit = h.explorer.tree.is_selected(&wanted);
            h.explorer.tree.clear_selection();
            if hit {
                return y as f32 + 2.0;
            }
        }
        panic!("row {name} not found");
    };
    let file_y = row_y(&mut h, "file.txt");
    let dir_y = row_y(&mut h, "dir");
    assert!(dir_y < file_y);

    // A plain click selects a file without opening it.
    h.click(Pos2::new(120.0, file_y), PointerButton::Primary);
    assert_eq!(h.cursor().as_deref(), Some("file.txt"));
    assert!(!h.cmds.iter().any(|c| matches!(c, AppCommand::OpenFile(_))));

    // A click on a folder toggles it.
    h.click(Pos2::new(120.0, dir_y), PointerButton::Primary);
    h.wait("dir listing", |h| h.rows() == ["dir", "  x.txt", "file.txt"]);
    assert_eq!(h.cursor().as_deref(), Some("dir"));

    // A right click selects the row and remembers it for the context menu.
    let x_y = dir_y + 22.0;
    h.click(Pos2::new(120.0, x_y), PointerButton::Secondary);
    assert_eq!(h.cursor().as_deref(), Some("dir/x.txt"));
    assert!(matches!(&h.explorer.menu, super::MenuTarget::Entry(e) if *e.path == *h.path("dir/x.txt")));
}

#[test]
fn fifty_thousand_entries_stay_responsive() {
    let names: Vec<String> = (0..50_000).map(|i| format!("file{i}.txt")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut h = Harness::new(&refs);
    assert_eq!(h.rows().len(), 50_000);
    assert_eq!(h.rows()[..3], ["file0.txt", "file1.txt", "file2.txt"]);
    h.focus_tree();
    h.press(Key::A, Modifiers::COMMAND);
    assert_eq!(h.explorer.tree.selection_len(), 50_000);

    // Only the visible rows are drawn, so a frame costs the same as with a
    // handful of files (microseconds in release builds). The bound is very
    // loose to hold on slow debug builds and busy machines.
    let frames = 100;
    let started = Instant::now();
    for _ in 0..frames {
        h.frame();
    }
    let per_frame = started.elapsed() / frames;
    assert!(per_frame < Duration::from_millis(30), "a frame takes {per_frame:?}");

    h.key(Key::End);
    assert_eq!(h.cursor().as_deref(), Some("file49999.txt"));
    fs::write(h.path("file50000.txt"), "").unwrap();
    h.wait("the new file", |h| h.rows().len() == 50_001);
}
