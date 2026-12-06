//! Terminal emulator pane: PTY + alacritty_terminal grid + egui renderer.
//! OWNER: terminal agent. Contract below must stay source-compatible.

use crate::bus::{Ctx, PaneState, PaneView};
use crate::settings::Settings;
use crate::shell::ShellProfile;
use std::path::{Path, PathBuf};

pub struct TerminalPane {
    profile: ShellProfile,
    cwd: Option<PathBuf>,
}

impl TerminalPane {
    /// Spawn `profile` in a new PTY. `initial_command` is typed + executed once
    /// the shell starts. The reader thread must call `egui_ctx.request_repaint()`
    /// when new output arrives.
    pub fn spawn(
        profile: &ShellProfile,
        cwd: Option<&Path>,
        initial_command: Option<&str>,
        settings: &Settings,
        egui_ctx: &egui::Context,
    ) -> anyhow::Result<Self> {
        let _ = (initial_command, settings, egui_ctx);
        Ok(Self { profile: profile.clone(), cwd: cwd.map(Path::to_path_buf) })
    }

    /// Paste text into the shell (bracketed paste when the app enabled it).
    pub fn send_text(&mut self, text: &str) {
        let _ = text;
    }

    /// Current working directory of the shell (OSC 7, else OS query).
    pub fn cwd(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    pub fn profile(&self) -> &ShellProfile {
        &self.profile
    }

    pub fn is_exited(&self) -> bool {
        false
    }
}

impl PaneView for TerminalPane {
    fn title(&self) -> String {
        self.profile.name.clone()
    }
    fn icon(&self) -> &'static str {
        egui_phosphor::regular::TERMINAL_WINDOW
    }
    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &mut Ctx, _active: bool) -> bool {
        ui.label("terminal (stub)");
        false
    }
    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Terminal { cwd: self.cwd(), profile: Some(self.profile.id.clone()) })
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
