//! Language Server Protocol client. OWNER: lsp agent.
//!
//! All positions in this API are 0-based line + 0-based *char* column
//! (Unicode scalar values); conversion to UTF-16 (or whatever the server
//! negotiated) happens inside this module.
//!
//! Layout:
//! - `manager`: [`LspManager`], the API the app and the editor use.
//! - `client`: one server process and its reader/writer/stderr threads.
//! - `transport`: `Content-Length` framing and JSON-RPC message shapes.
//! - `protocol`: capabilities, server requests, progress.
//! - `response`: server payloads → the public types below.
//! - `convert`: char column ↔ code unit conversion, language ids.
//! - `uri`: `file:` URI ↔ path.
//! - `env`: locating server executables.

mod client;
mod convert;
mod env;
mod manager;
mod protocol;
mod response;
mod transport;
mod types;
mod uri;

pub use convert::apply_text_edits;
pub use manager::LspManager;
pub use types::{CompletionItem, Diagnostic, LspResponse, Pos, Severity, TextEdit};
