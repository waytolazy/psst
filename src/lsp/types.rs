//! Public data types of the LSP module.
//!
//! Every position is a 0-based line plus a 0-based *char* column (Unicode
//! scalar values). Lines are separated by `\n`; a `\r` directly before the
//! `\n` belongs to the line terminator and is never part of a column.

use std::path::PathBuf;

/// How serious a [`Diagnostic`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// A position in a document: 0-based line and 0-based char column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

/// A problem reported by a language server for the range `start..end`.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub start: Pos,
    pub end: Pos,
    pub severity: Severity,
    pub message: String,
    /// Who reported it, e.g. "rustc" or "clippy".
    pub source: Option<String>,
}

/// One completion proposal.
#[derive(Clone, Debug, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: Option<String>,
    /// Text to insert (falls back to label).
    pub insert_text: String,
    /// Range to replace, if the server provided one.
    pub replace: Option<(Pos, Pos)>,
}

/// Replace `start..end` with `new_text`.
#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    pub start: Pos,
    pub end: Pos,
    pub new_text: String,
}

/// A converted answer to one of the `LspManager::request_*` calls.
#[derive(Clone, Debug, PartialEq)]
pub enum LspResponse {
    /// Proposals in the server's preferred order. Empty = nothing to offer.
    Completion(Vec<CompletionItem>),
    /// Markdown. Empty = nothing to show.
    Hover(String),
    /// Target file and position. Empty = no definition found.
    Definition(Vec<(PathBuf, Pos)>),
    /// Edits that all refer to the text the request was made for, sorted by
    /// start position and non-overlapping when the server is well-behaved.
    /// Apply them back to front, or use [`crate::lsp::apply_text_edits`].
    Formatting(Vec<TextEdit>),
}
