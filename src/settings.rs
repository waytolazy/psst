//! Persistent user settings, stored as TOML in the OS config directory:
//! - macOS:   ~/Library/Application Support/benchlab/settings.toml
//! - Windows: %APPDATA%\benchlab\settings.toml
//! - Linux:   ~/.config/benchlab/settings.toml

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const APP_DIR: &str = "benchlab";

/// Directory for config files (settings, themes, spaces).
pub fn config_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("BENCHLAB_CONFIG_DIR") {
        return PathBuf::from(p);
    }
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(APP_DIR)
}

/// Write a file atomically (write to temp + rename) so a crash never leaves a
/// half-written config behind.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TerminalSettings {
    pub font_size: f32,
    /// Extra line height multiplier (1.0 = font's natural height).
    pub line_height: f32,
    /// Shell profile id (see `shell::available_profiles`). `None` = auto-detect.
    pub shell: Option<String>,
    /// Inject OSC 7 / OSC 133 shell integration (cwd tracking, command blocks).
    pub shell_integration: bool,
    pub scrollback_lines: usize,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub copy_on_select: bool,
    /// Show the editor-like command input panel under the terminal.
    pub input_bar: bool,
    /// Ask before closing a terminal that is running a child process.
    pub confirm_close_running: bool,
    /// Treat Option (macOS) as Meta/Alt.
    pub option_as_meta: bool,
    /// Let programs read the clipboard via OSC 52 (writing is always allowed).
    pub allow_clipboard_read: bool,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            line_height: 1.0,
            shell: None,
            shell_integration: true,
            scrollback_lines: 10_000,
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            copy_on_select: false,
            input_bar: false,
            confirm_close_running: true,
            option_as_meta: true,
            allow_clipboard_read: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EditorSettings {
    pub font_size: f32,
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub word_wrap: bool,
    pub line_numbers: bool,
    pub vim_mode: bool,
    pub format_on_save: bool,
    /// Syntax theme name (see `editor` module for the list).
    pub syntax_theme: String,
    pub autosave: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            tab_size: 4,
            insert_spaces: true,
            word_wrap: false,
            line_numbers: true,
            vim_mode: false,
            format_on_save: false,
            syntax_theme: "OLED".into(),
            autosave: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LspServerConfig {
    /// LSP language id, e.g. "rust".
    pub language: String,
    /// File extensions without dot, e.g. ["rs"].
    pub extensions: Vec<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LspSettings {
    /// Language servers are opt-in.
    pub enabled: bool,
    pub servers: Vec<LspServerConfig>,
}

impl Default for LspSettings {
    fn default() -> Self {
        let s = |language: &str, ext: &[&str], cmd: &str, args: &[&str]| LspServerConfig {
            language: language.into(),
            extensions: ext.iter().map(|e| e.to_string()).collect(),
            command: cmd.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            enabled: true,
        };
        Self {
            enabled: false,
            servers: vec![
                s("rust", &["rs"], "rust-analyzer", &[]),
                s(
                    "typescript",
                    &["ts", "tsx", "js", "jsx", "mjs", "cjs"],
                    "typescript-language-server",
                    &["--stdio"],
                ),
                s("python", &["py"], "pyright-langserver", &["--stdio"]),
                s("go", &["go"], "gopls", &[]),
                s("c", &["c", "h", "cpp", "hpp", "cc", "cxx"], "clangd", &[]),
            ],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ExplorerSettings {
    pub show_hidden: bool,
    pub respect_gitignore: bool,
}

impl Default for ExplorerSettings {
    fn default() -> Self {
        Self {
            show_hidden: true,
            respect_gitignore: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Active app theme name (looked up in presets + user themes).
    pub theme: String,
    pub ui_scale: f32,
    pub ui_font_size: f32,
    /// Optional path to a custom monospace font (TTF/OTF).
    pub mono_font: Option<PathBuf>,
    /// Restore spaces (tabs, splits, cwds) on launch.
    pub restore_spaces: bool,
    /// Auto-detect local dev servers in terminal output and offer a preview.
    pub detect_dev_servers: bool,
    pub terminal: TerminalSettings,
    pub editor: EditorSettings,
    pub lsp: LspSettings,
    pub explorer: ExplorerSettings,
    /// Agent launcher start commands that differ from the defaults, by agent
    /// id ("claude", "pi", ...).
    pub agent_commands: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "OLED".into(),
            ui_scale: 1.0,
            ui_font_size: 13.0,
            mono_font: None,
            restore_spaces: true,
            detect_dev_servers: true,
            terminal: TerminalSettings::default(),
            editor: EditorSettings::default(),
            lsp: LspSettings::default(),
            explorer: ExplorerSettings::default(),
            agent_commands: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        config_dir().join("settings.toml")
    }

    /// Load settings; missing or invalid files fall back to defaults (an invalid
    /// file is backed up so the user's edits are never silently destroyed).
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(s) => match toml::from_str::<Settings>(&s) {
                Ok(v) => v.sanitized(),
                Err(e) => {
                    log::warn!("invalid settings at {}: {e}", path.display());
                    let _ = std::fs::copy(path, path.with_extension("toml.bak"));
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        let s = toml::to_string_pretty(self)?;
        write_atomic(path, s.as_bytes())?;
        Ok(())
    }

    /// Clamp values into sane ranges.
    pub fn sanitized(mut self) -> Self {
        self.ui_scale = clamp_or(self.ui_scale, 0.5, 3.0, 1.0);
        self.ui_font_size = clamp_or(self.ui_font_size, 8.0, 32.0, 13.0);
        self.terminal.font_size = clamp_or(self.terminal.font_size, 6.0, 72.0, 14.0);
        self.terminal.line_height = clamp_or(self.terminal.line_height, 0.8, 2.5, 1.0);
        self.terminal.scrollback_lines = self.terminal.scrollback_lines.min(1_000_000);
        self.editor.font_size = clamp_or(self.editor.font_size, 6.0, 72.0, 14.0);
        self.editor.tab_size = self.editor.tab_size.clamp(1, 16);
        self
    }
}

fn clamp_or(v: f32, lo: f32, hi: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        default
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_partial() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.toml");
        let mut s = Settings::default();
        s.terminal.font_size = 18.0;
        s.save_to(&p).unwrap();
        assert_eq!(Settings::load_from(&p), s);

        std::fs::write(&p, "theme = \"X\"\n[terminal]\nfont_size = 1000\n").unwrap();
        let s = Settings::load_from(&p);
        assert_eq!(s.theme, "X");
        assert_eq!(s.terminal.font_size, 72.0);
        assert_eq!(s.editor, EditorSettings::default());
    }

    #[test]
    fn invalid_file_is_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.toml");
        std::fs::write(&p, "this is = = not toml").unwrap();
        assert_eq!(Settings::load_from(&p), Settings::default());
        assert!(p.with_extension("toml.bak").exists());
    }
}
