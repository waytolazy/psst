//! Shell detection, launch preparation (with shell integration), and an OSC
//! scanner that extracts cwd / command-block events from PTY output.
//! OWNER: shell agent. Contract below must stay source-compatible.

use std::path::{Path, PathBuf};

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
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// Text the terminal must write to the PTY right after spawning (e.g. an
    /// initial command + "\r" when the shell can't run it natively).
    pub pending_input: Option<String>,
}

/// Events parsed out of terminal output by [`OscScanner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    /// OSC 7 working directory.
    Cwd(PathBuf),
    /// OSC 133;A
    PromptStart,
    /// OSC 133;B
    CommandStart,
    /// OSC 133;C
    CommandExecuted,
    /// OSC 133;D[;exit]
    CommandFinished { exit_code: Option<i32> },
}

/// All shells available on this machine (default first).
pub fn available_profiles() -> Vec<ShellProfile> {
    vec![default_profile(None)]
}

/// The profile with `id`, else the platform default.
pub fn default_profile(id: Option<&str>) -> ShellProfile {
    let _ = id;
    let program = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }));
    ShellProfile {
        id: "default".into(),
        name: "Shell".into(),
        program,
        args: vec![],
        kind: ShellKind::Other,
    }
}

/// Build the launch spec for `profile`, optionally injecting shell integration
/// (OSC 7 cwd + OSC 133 prompt marks) and an initial command to run.
pub fn prepare_launch(
    profile: &ShellProfile,
    cwd: Option<&Path>,
    integration: bool,
    initial_command: Option<&str>,
) -> anyhow::Result<LaunchSpec> {
    let _ = integration;
    Ok(LaunchSpec {
        program: profile.program.clone(),
        args: profile.args.clone(),
        env: vec![("TERM".into(), "xterm-256color".into())],
        cwd: cwd.map(Path::to_path_buf),
        pending_input: initial_command.map(|c| format!("{c}\r")),
    })
}

/// Quote a path so it can be pasted into `kind`'s command line safely.
pub fn quote_path(path: &Path, kind: ShellKind) -> String {
    let _ = kind;
    format!("'{}'", path.display())
}

/// Incremental scanner over raw PTY output bytes. Must handle sequences split
/// across `feed` calls. Does not modify the stream.
#[derive(Default, Debug)]
pub struct OscScanner {}

impl OscScanner {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<ShellEvent> {
        let _ = bytes;
        Vec::new()
    }
}
