//! Command palette (commands) and quick open (files), with fuzzy matching.

use crate::theme::Theme;
use egui::{Key, RichText};
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// App-level actions reachable from the palette / shortcuts.
#[derive(Clone, Debug, PartialEq)]
pub enum AppAction {
    NewTerminal,
    NewTerminalWith(String),
    SplitRight,
    SplitDown,
    ClosePane,
    ToggleZoom,
    NextTab,
    PrevTab,
    ToggleSidebar,
    ShowExplorer,
    ShowGit,
    GitHistory,
    OpenFolder,
    QuickOpen,
    OpenSettings,
    OpenPreview,
    NewSpace,
    SwitchSpace(usize),
    RenameSpace,
    CloseSpace,
    SetTheme(String),
    LaunchAgents,
    NewBlocksTerminal,
    NewPrivateTerminal,
    NewFile,
    Quit,
}

#[derive(Clone, Debug)]
pub struct PaletteItem {
    pub label: String,
    pub hint: String,
    pub action: AppAction,
}

impl PaletteItem {
    pub fn new(label: impl Into<String>, hint: impl Into<String>, action: AppAction) -> Self {
        Self { label: label.into(), hint: hint.into(), action }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Commands,
    Files,
}

pub enum PaletteResult {
    Action(AppAction),
    File(PathBuf),
}

const MAX_FILES: usize = 100_000;
const MAX_RESULTS: usize = 200;

#[derive(Default)]
struct FileIndex {
    root: PathBuf,
    files: Vec<String>,
    building: bool,
    built_at: Option<Instant>,
}

pub struct Palette {
    pub open: bool,
    mode: Mode,
    query: String,
    selected: usize,
    focus_pending: bool,
    index: Arc<Mutex<FileIndex>>,
    matcher: SkimMatcherV2,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            open: false,
            mode: Mode::Commands,
            query: String::new(),
            selected: 0,
            focus_pending: false,
            index: Arc::default(),
            matcher: SkimMatcherV2::default().ignore_case(),
        }
    }
}

impl Palette {
    pub fn show(&mut self, mode: Mode, root: &Path, egui_ctx: &egui::Context) {
        self.open = true;
        self.mode = mode;
        self.query.clear();
        self.selected = 0;
        self.focus_pending = true;
        if mode == Mode::Files {
            self.ensure_index(root, egui_ctx);
        }
    }

    fn ensure_index(&self, root: &Path, egui_ctx: &egui::Context) {
        let mut idx = self.index.lock();
        let fresh = idx.root == root
            && idx.built_at.is_some_and(|t| t.elapsed() < Duration::from_secs(15));
        if idx.building || fresh {
            return;
        }
        idx.building = true;
        if idx.root != root {
            idx.files.clear();
        }
        idx.root = root.to_path_buf();
        let index = self.index.clone();
        let root = root.to_path_buf();
        let ctx = egui_ctx.clone();
        std::thread::spawn(move || {
            let files = walk_files(&root);
            let mut idx = index.lock();
            if idx.root == root {
                idx.files = files;
                idx.built_at = Some(Instant::now());
            }
            idx.building = false;
            ctx.request_repaint();
        });
    }

    /// Draw the palette if open. `items` = available commands.
    pub fn ui(&mut self, ctx: &egui::Context, theme: &Theme, items: &[PaletteItem]) -> Option<PaletteResult> {
        if !self.open {
            return None;
        }
        let mut result = None;
        let mut close = false;

        // Build the filtered list first.
        let entries: Vec<(String, String, usize)> = match self.mode {
            Mode::Commands => {
                let mut v: Vec<(i64, usize)> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, it)| {
                        if self.query.is_empty() {
                            Some((0, i))
                        } else {
                            self.matcher.fuzzy_match(&it.label, &self.query).map(|s| (s, i))
                        }
                    })
                    .collect();
                v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                v.into_iter()
                    .take(MAX_RESULTS)
                    .map(|(_, i)| (items[i].label.clone(), items[i].hint.clone(), i))
                    .collect()
            }
            Mode::Files => {
                let idx = self.index.lock();
                let mut v: Vec<(i64, usize)> = if self.query.is_empty() {
                    (0..idx.files.len().min(MAX_RESULTS)).map(|i| (0, i)).collect()
                } else {
                    let q = self.query.replace('\\', "/");
                    idx.files
                        .iter()
                        .enumerate()
                        .filter_map(|(i, f)| self.matcher.fuzzy_match(f, &q).map(|s| (s, i)))
                        .collect()
                };
                v.sort_by(|a, b| b.0.cmp(&a.0).then(idx.files[a.1].len().cmp(&idx.files[b.1].len())));
                v.into_iter()
                    .take(MAX_RESULTS)
                    .map(|(_, i)| {
                        let f = &idx.files[i];
                        let (dir, name) = match f.rfind('/') {
                            Some(p) => (f[..p].to_string(), f[p + 1..].to_string()),
                            None => (String::new(), f.clone()),
                        };
                        (name, dir, i)
                    })
                    .collect()
            }
        };
        if self.selected >= entries.len() {
            self.selected = entries.len().saturating_sub(1);
        }

        let (up, down, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            )
        });
        if up {
            self.selected = self.selected.saturating_sub(1);
        }
        if down && self.selected + 1 < entries.len() {
            self.selected += 1;
        }
        let mut pick = if enter { entries.get(self.selected).map(|e| e.2) } else { None };
        if esc {
            close = true;
        }

        let screen = ctx.content_rect();
        let width = (screen.width() - 40.0).clamp(240.0, 620.0);
        let modal = egui::Modal::new(egui::Id::unique("palette"))
            .frame(
                egui::Frame::new()
                    .fill(theme.panel.0)
                    .stroke(egui::Stroke::new(1.0, theme.border.0))
                    .corner_radius(8)
                    .inner_margin(8),
            )
            .backdrop_color(egui::Color32::from_black_alpha(160))
            .show(ctx, |ui| {
                ui.set_width(width);
                let hint = match self.mode {
                    Mode::Commands => "Type a command…",
                    Mode::Files => "Search files by name…",
                };
                let te = egui::TextEdit::singleline(&mut self.query)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY)
                    .frame(egui::Frame::NONE)
                    .font(egui::TextStyle::Body);
                let r = ui.add(te);
                if self.focus_pending {
                    r.request_focus();
                    self.focus_pending = false;
                }
                if r.changed() {
                    self.selected = 0;
                }
                ui.separator();
                if self.mode == Mode::Files {
                    let idx = self.index.lock();
                    if idx.building && idx.files.is_empty() {
                        ui.label(RichText::new("Indexing…").color(theme.text_dim.0));
                    }
                }
                if entries.is_empty() {
                    ui.label(RichText::new("No matches").color(theme.text_faint.0));
                }
                crate::theme::scroll(ui, egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]), |ui| {
                    for (row, (label, hint, i)) in entries.iter().enumerate() {
                        let selected = row == self.selected;
                        let resp = ui
                            .horizontal(|ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(label).color(if selected { theme.accent.0 } else { theme.text.0 }));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(hint).small().color(theme.text_faint.0)).truncate());
                                });
                            })
                            .response;
                        let resp = ui.interact(resp.rect, ui.scope_id().with(("row", row)), egui::Sense::click());
                        if selected {
                            ui.painter().rect_filled(resp.rect.expand(2.0), 4.0, theme.surface_active.0.gamma_multiply(0.6));
                            if up || down {
                                resp.scroll_to_me(None);
                            }
                        }
                        if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            self.selected = row;
                        }
                        if resp.clicked() {
                            pick = Some(*i);
                        }
                    }
                });
            });
        if modal.should_close() {
            close = true;
        }

        if let Some(i) = pick {
            result = match self.mode {
                Mode::Commands => items.get(i).map(|it| PaletteResult::Action(it.action.clone())),
                Mode::Files => {
                    let idx = self.index.lock();
                    idx.files.get(i).map(|f| PaletteResult::File(idx.root.join(f)))
                }
            };
            close = true;
        }
        if close {
            self.open = false;
        }
        result
    }
}

/// Relative paths ('/'-separated) of files under `root`, respecting .gitignore.
pub fn walk_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .parents(true)
        .filter_entry(|e| e.file_name() != ".git" && e.file_name() != "node_modules" && e.file_name() != "target")
        .build();
    for e in walker.flatten() {
        if e.file_type().is_some_and(|t| t.is_file()) {
            if let Ok(rel) = e.path().strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
                if out.len() >= MAX_FILES {
                    break;
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_respects_gitignore() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".git")).unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::create_dir_all(d.path().join("target")).unwrap();
        std::fs::write(d.path().join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(d.path().join("src/main.rs"), "").unwrap();
        std::fs::write(d.path().join("a.log"), "").unwrap();
        std::fs::write(d.path().join("target/x"), "").unwrap();
        let f = walk_files(d.path());
        assert_eq!(f, vec![".gitignore".to_string(), "src/main.rs".to_string()]);
    }
}
