//! psst...: terminal-first dev workspace, 100% Rust.

/// The app's display name: window title, dock, about screen, empty state.
pub const APP_NAME: &str = "psst...";

pub mod agents;
pub mod app;
pub mod bus;
pub mod editor;
pub mod explorer;
pub mod fonts;
pub mod git;
pub mod lsp;
pub mod palette;
pub mod preview;
pub mod settings;
pub mod settings_ui;
pub mod shell;
pub mod spaces;
pub mod term;
pub mod theme;
pub mod titlebar;
pub mod util;
pub mod workspace;
