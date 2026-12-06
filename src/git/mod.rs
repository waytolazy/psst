//! Source control (sidebar panel, diff pane, history pane). OWNER: git agent.
//! Uses the `git` CLI.

mod diff_view;
mod history_view;
mod panel;
mod widgets;

pub mod cli;
pub mod diff;
pub mod graph;
pub mod log;
pub mod ops;
pub mod patch;
pub mod remote;
pub mod status;
pub mod task;

pub use diff_view::GitDiffView;
pub use history_view::GitHistoryView;
pub use panel::GitPanel;
