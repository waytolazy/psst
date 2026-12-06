//! Source control (sidebar panel, diff pane, history pane). OWNER: git agent.
//! Uses the `git` CLI.

use crate::bus::{Ctx, PaneState, PaneView};
use std::path::{Path, PathBuf};

/// Sidebar source-control panel.
#[derive(Default)]
pub struct GitPanel {}

impl GitPanel {
    pub fn new() -> Self {
        Self::default()
    }
    /// Re-read status (non-blocking: work happens on a background thread).
    pub fn refresh(&mut self, root: &Path) {
        let _ = root;
    }
    /// Branch label for the status bar, e.g. "main" or "HEAD@1a2b3c4".
    pub fn branch_label(&self) -> Option<String> {
        None
    }
    /// Count of changed files for the sidebar badge.
    pub fn change_count(&self) -> usize {
        0
    }
    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx) {
        let _ = ctx;
        ui.label("Source control (stub)");
    }
}

/// Pane showing a file diff with per-hunk stage/unstage/discard.
pub struct GitDiffView {
    path: PathBuf,
    staged: bool,
}

impl GitDiffView {
    pub fn new(root: &Path, path: &Path, staged: bool) -> Self {
        let _ = root;
        Self { path: path.to_path_buf(), staged }
    }
}

impl PaneView for GitDiffView {
    fn title(&self) -> String {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        format!("{name} (diff)")
    }
    fn icon(&self) -> &'static str {
        egui_phosphor::regular::GIT_DIFF
    }
    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &mut Ctx, _active: bool) -> bool {
        ui.label("diff (stub)");
        false
    }
    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Diff { path: self.path.clone(), staged: self.staged })
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Pane with commit history + graph.
pub struct GitHistoryView {}

impl GitHistoryView {
    pub fn new(root: &Path) -> Self {
        let _ = root;
        Self {}
    }
}

impl PaneView for GitHistoryView {
    fn title(&self) -> String {
        "History".into()
    }
    fn icon(&self) -> &'static str {
        egui_phosphor::regular::GIT_COMMIT
    }
    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &mut Ctx, _active: bool) -> bool {
        ui.label("history (stub)");
        false
    }
    fn state(&self) -> Option<PaneState> {
        Some(PaneState::GitHistory)
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
