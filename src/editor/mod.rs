//! Code editor / file viewer pane. OWNER: editor agent.

use crate::bus::{Ctx, PaneState, PaneView};
use std::path::{Path, PathBuf};

/// Names of the available syntax themes (first = default "OLED").
pub fn syntax_theme_names() -> Vec<String> {
    vec!["OLED".into()]
}

pub struct EditorPane {
    path: PathBuf,
}

impl EditorPane {
    /// Open `path`: text files get the editor, images an image viewer,
    /// markdown an editor with rendered preview toggle.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Ok(Self { path: path.to_path_buf() })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Move cursor to 0-based line / char column and scroll it into view.
    pub fn goto(&mut self, line: u32, col: u32) {
        let _ = (line, col);
    }
    pub fn save(&mut self, ctx: &mut Ctx) -> anyhow::Result<()> {
        let _ = ctx;
        Ok(())
    }
}

impl PaneView for EditorPane {
    fn title(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
    fn icon(&self) -> &'static str {
        egui_phosphor::regular::FILE_CODE
    }
    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &mut Ctx, _active: bool) -> bool {
        ui.label(self.path.display().to_string());
        false
    }
    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Editor { path: self.path.clone() })
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
