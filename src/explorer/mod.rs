//! File explorer sidebar. OWNER: explorer agent.

use crate::bus::Ctx;
use std::path::{Path, PathBuf};

pub struct Explorer {
    root: PathBuf,
}

impl Explorer {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn set_root(&mut self, root: PathBuf) {
        self.root = root;
    }
    /// Expand parents and scroll to `path`.
    pub fn reveal(&mut self, path: &Path) {
        let _ = path;
    }
    /// Focus the fuzzy search box.
    pub fn focus_search(&mut self) {}
    /// Draw inside the sidebar `ui`.
    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx) {
        let _ = ctx;
        ui.label(self.root.display().to_string());
    }
}
