//! The protocol vocabulary that is independent of any one server process:
//! what we announce in `initialize`, what we read out of the server's
//! answer, how we reply to server-initiated requests, and progress events.

use super::convert::Encoding;
use super::transport::{RpcError, METHOD_NOT_FOUND};
use lsp_types as lsp;
use serde_json::{json, Value};

/// Name announced to servers.
const CLIENT_NAME: &str = "BenchLab";

/// What this client supports. Built from the typed `lsp-types` structs so a
/// misspelt capability cannot slip through.
fn client_capabilities() -> lsp::ClientCapabilities {
    let markup = vec![lsp::MarkupKind::Markdown, lsp::MarkupKind::PlainText];
    lsp::ClientCapabilities {
        workspace: Some(lsp::WorkspaceClientCapabilities {
            workspace_folders: Some(true),
            configuration: Some(true),
            ..Default::default()
        }),
        text_document: Some(lsp::TextDocumentClientCapabilities {
            synchronization: Some(lsp::TextDocumentSyncClientCapabilities {
                dynamic_registration: Some(false),
                will_save: Some(false),
                will_save_wait_until: Some(false),
                did_save: Some(true),
            }),
            publish_diagnostics: Some(lsp::PublishDiagnosticsClientCapabilities {
                related_information: Some(false),
                version_support: Some(false),
                ..Default::default()
            }),
            completion: Some(lsp::CompletionClientCapabilities {
                dynamic_registration: Some(false),
                completion_item: Some(lsp::CompletionItemCapability {
                    snippet_support: Some(false),
                    documentation_format: Some(markup.clone()),
                    insert_replace_support: Some(true),
                    label_details_support: Some(true),
                    ..Default::default()
                }),
                context_support: Some(false),
                ..Default::default()
            }),
            hover: Some(lsp::HoverClientCapabilities {
                dynamic_registration: Some(false),
                content_format: Some(markup),
            }),
            definition: Some(lsp::GotoCapability {
                dynamic_registration: Some(false),
                link_support: Some(false),
            }),
            formatting: Some(lsp::DocumentFormattingClientCapabilities {
                dynamic_registration: Some(false),
            }),
            ..Default::default()
        }),
        window: Some(lsp::WindowClientCapabilities {
            work_done_progress: Some(true),
            ..Default::default()
        }),
        general: Some(lsp::GeneralClientCapabilities {
            // UTF-16 is all we ask for; whatever the server announces in its
            // reply is honoured regardless (see `ServerCapabilities`).
            position_encodings: Some(vec![lsp::PositionEncodingKind::UTF16]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The workspace folder list sent in `initialize` and in answers to
/// `workspace/workspaceFolders`.
pub(crate) fn workspace_folders(root_uri: Option<&str>, root_name: &str) -> Value {
    match root_uri {
        Some(uri) => json!([{ "uri": uri, "name": root_name }]),
        None => Value::Null,
    }
}

/// Parameters of the `initialize` request.
pub(crate) fn initialize_params(
    root_uri: Option<&str>,
    root_path: Option<&str>,
    root_name: &str,
) -> Value {
    // A capability struct of plain options and strings always serialises.
    let capabilities = serde_json::to_value(client_capabilities()).unwrap_or_else(|_| json!({}));
    json!({
        "processId": std::process::id(),
        "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
        "rootPath": root_path,
        "rootUri": root_uri,
        "workspaceFolders": workspace_folders(root_uri, root_name),
        "capabilities": capabilities,
    })
}

/// The parts of a server's `initialize` result this client acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerCapabilities {
    pub(crate) encoding: Encoding,
    pub(crate) completion: bool,
    pub(crate) hover: bool,
    pub(crate) definition: bool,
    pub(crate) formatting: bool,
    /// The server wants `didOpen`/`didClose`.
    pub(crate) open_close: bool,
    /// The server wants `didChange`.
    pub(crate) change: bool,
    /// The server wants `didSave`; `Some(true)` if it wants the text with it.
    pub(crate) save: Option<bool>,
}

impl Default for ServerCapabilities {
    /// What is assumed of a server before it has answered: nothing but the
    /// protocol's default encoding.
    fn default() -> Self {
        Self {
            encoding: Encoding::Utf16,
            completion: false,
            hover: false,
            definition: false,
            formatting: false,
            open_close: false,
            change: false,
            save: None,
        }
    }
}

impl ServerCapabilities {
    /// Read an `InitializeResult`.
    pub(crate) fn parse(result: &Value) -> Self {
        let caps = result.get("capabilities").unwrap_or(&Value::Null);
        // A provider is on if it is `true` or an options object.
        let provides = |name: &str| {
            caps.get(name)
                .is_some_and(|v| v.as_bool().unwrap_or(v.is_object()))
        };
        // Mirrors how VS Code resolves `textDocumentSync`. A server that says
        // nothing at all is assumed to want plain full-text sync: one that
        // truly wanted no documents would be of no use to an editor.
        let (open_close, change, save) = match caps.get("textDocumentSync") {
            Some(Value::Number(kind)) => {
                let on = kind.as_u64().is_some_and(|k| k != 0);
                (on, on, on.then_some(false))
            }
            Some(Value::Object(sync)) => (
                sync.get("openClose")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                sync.get("change")
                    .and_then(Value::as_u64)
                    .is_some_and(|k| k != 0),
                match sync.get("save") {
                    Some(Value::Bool(true)) => Some(false),
                    Some(Value::Object(save)) => Some(
                        save.get("includeText")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    ),
                    _ => None,
                },
            ),
            _ => (true, true, None),
        };
        Self {
            encoding: Encoding::from_lsp(caps.get("positionEncoding").and_then(Value::as_str)),
            completion: provides("completionProvider"),
            hover: provides("hoverProvider"),
            definition: provides("definitionProvider"),
            formatting: provides("documentFormattingProvider"),
            open_close,
            change,
            save,
        }
    }
}

/// Answer a request the server sent to us.
pub(crate) fn answer_server_request(
    method: &str,
    params: &Value,
    folders: &Value,
) -> Result<Value, RpcError> {
    match method {
        // One (null) settings object per requested item: "use your defaults".
        "workspace/configuration" => {
            let count = params
                .get("items")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Ok(Value::Array(vec![Value::Null; count]))
        }
        "workspace/workspaceFolders" => Ok(folders.clone()),
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create"
        | "window/showMessageRequest" => Ok(Value::Null),
        _ => Err(RpcError {
            code: METHOD_NOT_FOUND,
            message: format!("unsupported request: {method}"),
        }),
    }
}

/// A `$/progress` notification carrying work-done progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProgressEvent {
    Begin {
        title: String,
        message: Option<String>,
        percentage: Option<u32>,
    },
    Report {
        message: Option<String>,
        percentage: Option<u32>,
    },
    End,
}

impl ProgressEvent {
    /// Parse `$/progress` params into the token (as text) and the event.
    pub(crate) fn parse(params: &Value) -> Option<(String, ProgressEvent)> {
        let token = match params.get("token")? {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        let value = params.get("value")?;
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string);
        let percentage = value
            .get("percentage")
            .and_then(Value::as_f64)
            .map(|p| p.clamp(0.0, 100.0).round() as u32);
        let event = match value.get("kind")?.as_str()? {
            "begin" => ProgressEvent::Begin {
                title: value
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                message,
                percentage,
            },
            "report" => ProgressEvent::Report {
                message,
                percentage,
            },
            "end" => ProgressEvent::End,
            _ => return None,
        };
        Some((token, event))
    }
}

/// `MessageType.Error` of `window/showMessage` and `window/logMessage`.
pub(crate) const MESSAGE_TYPE_ERROR: u64 = 1;

/// Type and text of a `window/showMessage` / `window/logMessage` notification.
pub(crate) fn server_message(params: &Value) -> Option<(u64, &str)> {
    Some((
        params.get("type")?.as_u64()?,
        params.get("message")?.as_str()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_params_are_well_formed() {
        let params = initialize_params(Some("file:///work/proj"), Some("/work/proj"), "proj");
        // The typed struct accepts what we send.
        let typed: lsp::InitializeParams = serde_json::from_value(params.clone()).unwrap();
        assert_eq!(typed.process_id, Some(std::process::id()));
        assert_eq!(typed.client_info.unwrap().name, "BenchLab");
        let folders = typed.workspace_folders.unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].uri.as_str(), "file:///work/proj");
        assert_eq!(folders[0].name, "proj");
        assert_eq!(params["rootUri"], "file:///work/proj");
        assert_eq!(params["rootPath"], "/work/proj");

        let caps = &params["capabilities"];
        assert_eq!(caps["general"]["positionEncodings"], json!(["utf-16"]));
        assert_eq!(caps["window"]["workDoneProgress"], true);
        assert_eq!(caps["workspace"]["configuration"], true);
        assert_eq!(caps["workspace"]["workspaceFolders"], true);
        let td = &caps["textDocument"];
        assert_eq!(td["synchronization"]["didSave"], true);
        assert_eq!(td["synchronization"]["dynamicRegistration"], false);
        assert_eq!(td["completion"]["completionItem"]["snippetSupport"], false);
        assert_eq!(
            td["completion"]["completionItem"]["insertReplaceSupport"],
            true
        );
        assert_eq!(
            td["hover"]["contentFormat"],
            json!(["markdown", "plaintext"])
        );
        assert_eq!(td["definition"]["linkSupport"], false);
        assert_eq!(td["formatting"]["dynamicRegistration"], false);
        assert!(td["publishDiagnostics"].is_object());
        // Nothing we do not implement is announced.
        for absent in [
            "codeAction",
            "rename",
            "references",
            "semanticTokens",
            "signatureHelp",
        ] {
            assert!(td.get(absent).is_none(), "{absent}");
        }
    }

    #[test]
    fn initialize_params_without_a_root() {
        let params = initialize_params(None, None, "");
        assert!(params["rootUri"].is_null());
        assert!(params["workspaceFolders"].is_null());
        assert!(serde_json::from_value::<lsp::InitializeParams>(params).is_ok());
    }

    #[test]
    fn server_capabilities_full() {
        let caps = ServerCapabilities::parse(&json!({
            "capabilities": {
                "positionEncoding": "utf-8",
                "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": true}},
                "completionProvider": {"triggerCharacters": ["."]},
                "hoverProvider": true,
                "definitionProvider": {"workDoneProgress": true},
                "documentFormattingProvider": false,
            },
            "serverInfo": {"name": "x"}
        }));
        assert_eq!(
            caps,
            ServerCapabilities {
                encoding: Encoding::Utf8,
                completion: true,
                hover: true,
                definition: true,
                formatting: false,
                open_close: true,
                change: true,
                save: Some(true),
            }
        );
    }

    #[test]
    fn server_capabilities_sync_variants() {
        let sync = |v: Value| {
            let c = ServerCapabilities::parse(&json!({"capabilities": {"textDocumentSync": v}}));
            (c.open_close, c.change, c.save)
        };
        assert_eq!(sync(json!(1)), (true, true, Some(false)));
        assert_eq!(sync(json!(2)), (true, true, Some(false)));
        assert_eq!(sync(json!(0)), (false, false, None));
        assert_eq!(
            sync(json!({"openClose": true, "change": 1})),
            (true, true, None)
        );
        assert_eq!(
            sync(json!({"openClose": true, "change": 0, "save": true})),
            (true, false, Some(false))
        );
        assert_eq!(sync(json!({"save": false})), (false, false, None));
        assert_eq!(
            sync(json!({"openClose": true, "save": {}})),
            (true, false, Some(false))
        );

        // Nothing said: assume full sync, default encoding, no providers.
        for result in [json!({}), json!({"capabilities": {}}), Value::Null] {
            let caps = ServerCapabilities::parse(&result);
            assert_eq!(
                (caps.open_close, caps.change, caps.save),
                (true, true, None)
            );
            assert_eq!(caps.encoding, Encoding::Utf16);
            assert!(!caps.completion && !caps.hover && !caps.definition && !caps.formatting);
        }
    }

    #[test]
    fn answers_to_server_requests() {
        let folders = workspace_folders(Some("file:///r"), "r");
        let answer = |method: &str, params: Value| answer_server_request(method, &params, &folders);
        assert_eq!(
            answer(
                "workspace/configuration",
                json!({"items": [{"section": "a"}, {}, {"section": "c"}]})
            ),
            Ok(json!([null, null, null]))
        );
        assert_eq!(answer("workspace/configuration", json!({})), Ok(json!([])));
        assert_eq!(
            answer("workspace/workspaceFolders", Value::Null),
            Ok(json!([{"uri": "file:///r", "name": "r"}]))
        );
        for method in [
            "client/registerCapability",
            "client/unregisterCapability",
            "window/workDoneProgress/create",
            "window/showMessageRequest",
        ] {
            assert_eq!(
                answer(method, json!({"anything": 1})),
                Ok(Value::Null),
                "{method}"
            );
        }
        let err = answer("workspace/applyEdit", json!({})).unwrap_err();
        assert_eq!(err.code, -32601);
        assert!(err.message.contains("workspace/applyEdit"));
    }

    #[test]
    fn progress_events() {
        let parse = |v: Value| ProgressEvent::parse(&v);
        assert_eq!(
            parse(
                json!({"token": "rustAnalyzer/Indexing", "value": {"kind": "begin", "title": "Indexing", "percentage": 0}})
            ),
            Some((
                "rustAnalyzer/Indexing".into(),
                ProgressEvent::Begin {
                    title: "Indexing".into(),
                    message: None,
                    percentage: Some(0)
                }
            ))
        );
        assert_eq!(
            parse(
                json!({"token": 7, "value": {"kind": "report", "message": "3/9 (core)", "percentage": 44.6}})
            ),
            Some((
                "7".into(),
                ProgressEvent::Report {
                    message: Some("3/9 (core)".into()),
                    percentage: Some(45)
                }
            ))
        );
        assert_eq!(
            parse(json!({"token": 7, "value": {"kind": "report", "percentage": 250}})),
            Some((
                "7".into(),
                ProgressEvent::Report {
                    message: None,
                    percentage: Some(100)
                }
            ))
        );
        assert_eq!(
            parse(json!({"token": "t", "value": {"kind": "end"}})),
            Some(("t".into(), ProgressEvent::End))
        );
        // Partial-result progress and malformed events are ignored.
        assert_eq!(parse(json!({"token": "t", "value": [1, 2]})), None);
        assert_eq!(
            parse(json!({"token": "t", "value": {"kind": "other"}})),
            None
        );
        assert_eq!(
            parse(json!({"token": null, "value": {"kind": "end"}})),
            None
        );
        assert_eq!(parse(json!({"value": {"kind": "end"}})), None);
    }

    #[test]
    fn server_messages() {
        assert_eq!(
            server_message(&json!({"type": 1, "message": "boom"})),
            Some((MESSAGE_TYPE_ERROR, "boom"))
        );
        assert_eq!(
            server_message(&json!({"type": 3, "message": "fyi"})),
            Some((3, "fyi"))
        );
        assert_eq!(server_message(&json!({"message": "untyped"})), None);
        assert_eq!(server_message(&Value::Null), None);
    }
}
