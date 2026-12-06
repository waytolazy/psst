//! Language Server Protocol client manager. OWNER: lsp agent.
//! All positions in this API are 0-based line + 0-based *char* column
//! (Unicode scalar values); conversion to UTF-16 happens inside this module.

use crate::settings::LspSettings;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub start: Pos,
    pub end: Pos,
    pub severity: Severity,
    pub message: String,
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: Option<String>,
    /// Text to insert (falls back to label).
    pub insert_text: String,
    /// Range to replace, if the server provided one.
    pub replace: Option<(Pos, Pos)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    pub start: Pos,
    pub end: Pos,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LspResponse {
    Completion(Vec<CompletionItem>),
    Hover(String),
    Definition(Vec<(PathBuf, Pos)>),
    Formatting(Vec<TextEdit>),
}

#[derive(Default)]
pub struct LspManager {}

impl LspManager {
    pub fn new() -> Self {
        Self::default()
    }
    /// Apply settings (start/stop servers as needed).
    pub fn configure(&mut self, settings: &LspSettings, root: &Path) {
        let _ = (settings, root);
    }
    /// Process incoming messages; call once per frame.
    pub fn poll(&mut self) {}
    /// Human-readable status per running server, for the status bar.
    pub fn status(&self) -> Vec<String> {
        Vec::new()
    }
    pub fn did_open(&mut self, path: &Path, text: &str) {
        let _ = (path, text);
    }
    /// Full-text sync.
    pub fn did_change(&mut self, path: &Path, text: &str) {
        let _ = (path, text);
    }
    pub fn did_save(&mut self, path: &Path) {
        let _ = path;
    }
    pub fn did_close(&mut self, path: &Path) {
        let _ = path;
    }
    pub fn diagnostics(&self, path: &Path) -> &[Diagnostic] {
        let _ = path;
        &[]
    }
    pub fn request_completion(&mut self, path: &Path, pos: Pos) {
        let _ = (path, pos);
    }
    pub fn request_hover(&mut self, path: &Path, pos: Pos) {
        let _ = (path, pos);
    }
    pub fn request_definition(&mut self, path: &Path, pos: Pos) {
        let _ = (path, pos);
    }
    pub fn request_formatting(&mut self, path: &Path, tab_size: u32, insert_spaces: bool) {
        let _ = (path, tab_size, insert_spaces);
    }
    /// Drain responses that arrived for `path`.
    pub fn take_responses(&mut self, path: &Path) -> Vec<LspResponse> {
        let _ = path;
        Vec::new()
    }
    /// Whether a server is handling `path`.
    pub fn is_active_for(&self, path: &Path) -> bool {
        let _ = path;
        false
    }
}
