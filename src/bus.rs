//! The contract between modules. Modules never call each other directly for
//! app-level actions; they push an [`AppCommand`] and the app dispatches it
//! after the frame.

use crate::lsp::LspManager;
use crate::settings::Settings;
use crate::theme::Theme;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SplitDir {
    /// Side by side (a vertical divider).
    Horizontal,
    /// Stacked (a horizontal divider).
    Vertical,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AppCommand {
    /// Open a file in an editor tab (focuses an existing tab if already open).
    OpenFile(PathBuf),
    /// Open a file and move the cursor to 0-based `line` / `col` (char column).
    OpenFileAt { path: PathBuf, line: u32, col: u32 },
    /// New terminal tab. `profile` = shell profile id, `None` = default.
    OpenTerminal { cwd: Option<PathBuf>, profile: Option<String> },
    /// New terminal tab that immediately runs `command`.
    RunInTerminal { cwd: Option<PathBuf>, command: String },
    /// Type text into the active (or most recent) terminal, without Enter.
    SendToTerminal(String),
    /// Split the active pane, the new pane being a terminal.
    SplitTerminal(SplitDir),
    /// Open a git diff view for `path` (staged = index vs HEAD, else worktree vs index).
    OpenDiff { path: PathBuf, staged: bool },
    OpenGitHistory,
    /// Open a web preview tab.
    OpenPreview(String),
    /// A terminal printed a local dev-server URL (app decides whether to offer a preview).
    DevServerDetected(String),
    OpenSettings,
    OpenCommandPalette,
    /// Change the workspace root (explorer, git, new terminals).
    SetWorkspaceRoot(PathBuf),
    RevealInExplorer(PathBuf),
    /// A path was renamed on disk by the app (editors update their path).
    PathRenamed { from: PathBuf, to: PathBuf },
    /// A path was deleted by the app (editors mark themselves orphaned).
    PathDeleted(PathBuf),
    /// Files changed on disk / git state changed: refresh git panel etc.
    RefreshGit,
    Notify { text: String, kind: NotifyKind },
    /// Open a URL or file in the OS default application.
    OpenExternal(String),
    CloseActivePane,
    /// Switch to `space` and focus pane `pane` there.
    FocusPane { space: usize, pane: u64 },
}

impl AppCommand {
    pub fn info(text: impl Into<String>) -> Self {
        AppCommand::Notify { text: text.into(), kind: NotifyKind::Info }
    }
    pub fn error(text: impl Into<String>) -> Self {
        AppCommand::Notify { text: text.into(), kind: NotifyKind::Error }
    }
}

/// egui drag-and-drop payload for dragging paths (explorer -> terminal/editor).
#[derive(Clone, Debug, PartialEq)]
pub struct DragPaths(pub Vec<PathBuf>);

/// Per-frame context handed to every module's `ui` function.
pub struct Ctx<'a> {
    pub theme: &'a Theme,
    pub settings: &'a Settings,
    /// Workspace root directory.
    pub root: &'a Path,
    pub cmds: &'a mut Vec<AppCommand>,
    pub lsp: &'a mut LspManager,
    /// Native window handle access (for the web preview child webview).
    /// `None` in tests/headless.
    pub window: Option<&'a dyn raw_window_handle::HasWindowHandle>,
}

impl Ctx<'_> {
    pub fn send(&mut self, cmd: AppCommand) {
        self.cmds.push(cmd);
    }
}

/// Serializable description of a pane, used to restore spaces across launches.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneState {
    Terminal { cwd: Option<PathBuf>, profile: Option<String> },
    Editor { path: PathBuf },
    Diff { path: PathBuf, staged: bool },
    GitHistory,
    Preview { url: String },
}

/// Everything that can live in a workspace pane implements this.
pub trait PaneView: std::any::Any {
    /// Short tab title.
    fn title(&self) -> String;
    /// A phosphor icon glyph for the tab (e.g. `egui_phosphor::regular::TERMINAL`).
    fn icon(&self) -> &'static str {
        ""
    }
    /// Draw the pane filling `ui.max_rect()`. `active` = this pane has focus.
    /// Return `true` if the user interacted with it (click/keyboard focus) so
    /// the workspace should make it the active pane.
    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, active: bool) -> bool;
    /// Unsaved changes (shows a dot and prompts before closing).
    fn is_dirty(&self) -> bool {
        false
    }
    /// A child process is running (terminal): prompts before closing.
    fn is_busy(&self) -> bool {
        false
    }
    /// Called on frames where the pane is not drawn (hidden tab).
    fn on_hidden(&mut self) {}
    /// Something happened while the user wasn't looking (bell, agent
    /// notification): the tab shows a dot until the pane is focused.
    fn needs_attention(&self) -> bool {
        false
    }
    /// Next notification text to show as a toast (agents waiting for input…).
    fn take_notification(&mut self) -> Option<String> {
        None
    }
    /// Called right before the pane is dropped.
    fn on_close(&mut self) {}
    fn on_path_renamed(&mut self, _from: &Path, _to: &Path) {}
    fn on_path_deleted(&mut self, _path: &Path) {}
    /// State to persist for space restore. `None` = don't restore.
    fn state(&self) -> Option<PaneState>;
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}
