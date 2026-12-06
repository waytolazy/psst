//! Shell detection, launch preparation (with shell integration), and an OSC
//! scanner that extracts cwd / command-block events from PTY output.
//! OWNER: shell agent. Contract below must stay source-compatible.
//!
//! * [`available_profiles`] / [`default_profile`]: which shells exist here.
//! * [`prepare_launch`]: how to start one in a PTY (program, arguments,
//!   environment, working directory), including the shell integration that
//!   makes it report its working directory and mark its prompts.
//! * [`OscScanner`]: turns those reports, found in the PTY output, into
//!   [`ShellEvent`]s.
//! * [`quote_path`]: quotes a path for typing into a given shell.

mod detect;
mod host;
mod integration;
mod osc;
mod quote;
mod wsl;

#[cfg(all(test, unix))]
mod pty_tests;

use std::path::PathBuf;

pub use detect::{available_profiles, default_profile};
pub use integration::prepare_launch;
pub use osc::OscScanner;
pub use quote::quote_path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
    Pwsh,
    PowerShell,
    Cmd,
    Nu,
    Sh,
    Wsl,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellProfile {
    /// Stable id persisted in settings, e.g. "zsh", "pwsh", "wsl:Ubuntu".
    pub id: String,
    /// Human name, e.g. "PowerShell 7", "WSL: Ubuntu".
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub kind: ShellKind,
}

/// Fully resolved command to spawn in a PTY.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Variables to set on top of the inherited environment. A variable with
    /// an empty value is meant to be empty (or absent) in the shell.
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// Text the terminal must write to the PTY right after spawning (e.g. an
    /// initial command + "\r" when the shell can't run it natively).
    pub pending_input: Option<String>,
}

/// Events parsed out of terminal output by [`OscScanner`].
///
/// Shells (and anything running in them) may repeat marks, e.g. redraw a
/// prompt or have a second integration installed, so consumers should treat
/// each event as "the shell is now in this state" rather than count them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    /// OSC 7 working directory (only directories on this machine; reports
    /// from a remote host over ssh are dropped).
    Cwd(PathBuf),
    /// OSC 133;A
    PromptStart,
    /// OSC 133;B
    CommandStart,
    /// OSC 133;C
    CommandExecuted,
    /// OSC 133;D[;exit]
    CommandFinished { exit_code: Option<i32> },
    /// A desktop notification from a program (coding agents use these when
    /// they need input): iTerm2 `OSC 9;<body>` or `OSC 777;notify;<title>;<body>`.
    Notify { title: Option<String>, body: String },
}
