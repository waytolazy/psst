//! `LspManager` driven against in-memory connections: the test plays the
//! language server, so every exchange is deterministic and process-free.
//! (Real processes are covered by `tests/lsp_e2e.rs`.)

use super::*;
use crate::lsp::apply_text_edits;
use crate::lsp::client::Peer;
use crate::lsp::types::{CompletionItem, Severity, TextEdit};
use crossbeam_channel::TryRecvError;
use parking_lot::Mutex;

const TIMEOUT: Duration = Duration::from_secs(10);

/// The test's end of a launched "server".
struct FakeServer {
    spec: LaunchSpec,
    peer: Peer,
}

impl FakeServer {
    /// The next message the client sent.
    fn next(&self) -> Value {
        let message = self
            .peer
            .outgoing
            .recv_timeout(TIMEOUT)
            .expect("the client sent nothing");
        serde_json::from_slice(&message.to_json().unwrap()).unwrap()
    }

    /// The next message, which must be a call of `method`.
    fn expect(&self, method: &str) -> Value {
        let message = self.next();
        assert_eq!(message["method"], method, "unexpected message {message}");
        message
    }

    fn expect_silence(&self) {
        if let Ok(message) = self.peer.outgoing.try_recv() {
            panic!(
                "unexpected message {}",
                String::from_utf8_lossy(&message.to_json().unwrap())
            );
        }
    }

    fn send(&self, message: Value) {
        let incoming = Incoming::from_value(message).expect("a JSON-RPC message");
        self.peer
            .events
            .send(Event::Message(incoming))
            .expect("the client hung up");
    }

    fn respond(&self, request: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
    }

    fn respond_error(&self, request: &Value, message: &str) {
        self.send(json!({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32603, "message": message}}));
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn crash(&self, stderr: Option<&str>) {
        self.peer
            .events
            .send(Event::Closed {
                stderr: stderr.map(str::to_string),
            })
            .unwrap();
    }

    /// Whether the client has dropped the connection (pending output is discarded).
    fn is_disconnected(&self) -> bool {
        loop {
            match self.peer.outgoing.try_recv() {
                Ok(_) => {}
                Err(TryRecvError::Disconnected) => return true,
                Err(TryRecvError::Empty) => return false,
            }
        }
    }
}

struct Harness {
    lsp: LspManager,
    launched: Arc<Mutex<VecDeque<FakeServer>>>,
    settings: LspSettings,
    root: PathBuf,
}

fn full_capabilities() -> Value {
    json!({
        "capabilities": {
            "textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": false}},
            "completionProvider": {"triggerCharacters": ["."]},
            "hoverProvider": true,
            "definitionProvider": true,
            "documentFormattingProvider": true,
        },
        "serverInfo": {"name": "fake"},
    })
}

fn pos(line: u32, col: u32) -> Pos {
    Pos { line, col }
}

fn range(l1: u32, c1: u32, l2: u32, c2: u32) -> Value {
    json!({"start": {"line": l1, "character": c1}, "end": {"line": l2, "character": c2}})
}

fn uri_of(path: &Path) -> String {
    path_to_uri(path).unwrap()
}

impl Harness {
    /// LSP enabled with the default servers; nothing running yet.
    fn new() -> Self {
        let mut harness = Self::disabled();
        harness.settings.enabled = true;
        harness.configure();
        harness
    }

    fn disabled() -> Self {
        let launched: Arc<Mutex<VecDeque<FakeServer>>> = Arc::default();
        let sink = Arc::clone(&launched);
        let lsp = LspManager::with_launcher(Box::new(move |spec, _waker| {
            let (connection, peer) = Connection::in_memory();
            sink.lock().push_back(FakeServer { spec, peer });
            connection
        }));
        let root = std::env::temp_dir().join("benchlab-lsp-unit").join("proj");
        let mut harness = Self {
            lsp,
            launched,
            settings: LspSettings::default(),
            root,
        };
        harness.configure();
        harness
    }

    fn configure(&mut self) {
        self.lsp.configure(&self.settings, &self.root);
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.join("src").join(name)
    }

    /// The server launched by the last action.
    fn launched(&self) -> FakeServer {
        let mut launched = self.launched.lock();
        assert_eq!(launched.len(), 1, "expected exactly one launch");
        launched.pop_front().unwrap()
    }

    fn assert_no_launch(&self) {
        assert!(
            self.launched.lock().is_empty(),
            "a server was launched unexpectedly"
        );
    }

    /// Answer `initialize` with `capabilities` and consume `initialized`.
    fn handshake(&mut self, server: &FakeServer, capabilities: Value) {
        let initialize = server.expect("initialize");
        server.respond(&initialize, capabilities);
        self.lsp.poll();
        server.expect("initialized");
    }

    /// Open `name` with `text` and bring its server up with `capabilities`.
    fn start_with(&mut self, name: &str, text: &str, capabilities: Value) -> (PathBuf, FakeServer) {
        let path = self.file(name);
        self.lsp.did_open(&path, text);
        let server = self.launched();
        self.handshake(&server, capabilities);
        let opened = server.expect("textDocument/didOpen");
        assert_eq!(opened["params"]["textDocument"]["text"], text);
        (path, server)
    }

    fn start(&mut self, name: &str, text: &str) -> (PathBuf, FakeServer) {
        self.start_with(name, text, full_capabilities())
    }

    fn advance(&mut self, by: Duration) {
        self.lsp.clock_skew += by;
    }

    fn check_mark(name: &str) -> String {
        format!("{name} {}", egui_phosphor::regular::CHECK)
    }
}

#[test]
fn disabled_lsp_starts_nothing_until_enabled() {
    let mut h = Harness::disabled();
    let path = h.file("main.rs");
    h.lsp.did_open(&path, "fn main() {}");
    h.lsp.did_change(&path, "fn main() { }");
    h.lsp.did_save(&path);
    h.lsp.poll();
    h.assert_no_launch();
    assert!(h.lsp.status().is_empty());
    assert!(!h.lsp.is_active_for(&path));
    assert!(h.lsp.diagnostics(&path).is_empty());
    // A request is answered right away with "nothing".
    h.lsp.request_hover(&path, pos(0, 3));
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![LspResponse::Hover(String::new())]
    );

    // Turning LSP on picks up the document that is already open.
    h.settings.enabled = true;
    h.configure();
    let server = h.launched();
    h.handshake(&server, full_capabilities());
    let opened = server.expect("textDocument/didOpen");
    assert_eq!(opened["params"]["textDocument"]["text"], "fn main() { }");
    assert_eq!(opened["params"]["textDocument"]["version"], 2);
    assert!(h.lsp.is_active_for(&path));
}

#[test]
fn servers_start_lazily_and_documents_are_flushed_after_initialize() {
    let mut h = Harness::new();
    h.assert_no_launch();
    assert!(h.lsp.status().is_empty());

    let a = h.file("a.rs");
    let b = h.file("b.rs");
    let c = h.file("c.rs");
    h.lsp.did_open(&a, "one");
    let server = h.launched();
    assert_eq!(server.spec.name, "rust-analyzer");
    assert_eq!(server.spec.command, "rust-analyzer");
    assert!(server.spec.args.is_empty());
    assert_eq!(server.spec.root, h.root);
    assert_eq!(h.lsp.status(), ["rust-analyzer: starting…"]);

    let initialize = server.expect("initialize");
    let params = &initialize["params"];
    assert_eq!(params["rootUri"], uri_of(&h.root));
    assert_eq!(
        params["workspaceFolders"],
        json!([{"uri": uri_of(&h.root), "name": "proj"}])
    );
    assert_eq!(params["processId"], std::process::id());
    assert_eq!(params["clientInfo"]["name"], "BenchLab");

    // Everything that happens before the server is ready is held back.
    h.lsp.did_open(&b, "bee");
    h.lsp.did_change(&a, "two");
    h.lsp.did_change(&a, "three");
    h.lsp.did_save(&a);
    h.lsp.did_open(&c, "gone before the server was up");
    h.lsp.did_close(&c);
    h.lsp.poll();
    server.expect_silence();
    h.assert_no_launch();
    assert!(!h.lsp.is_active_for(&a));

    server.respond(&initialize, full_capabilities());
    h.lsp.poll();
    server.expect("initialized");
    let opened = server.expect("textDocument/didOpen");
    assert_eq!(
        opened["params"]["textDocument"],
        json!({"uri": uri_of(&a), "languageId": "rust", "version": 3, "text": "three"})
    );
    let saved = server.expect("textDocument/didSave");
    assert_eq!(
        saved["params"],
        json!({"textDocument": {"uri": uri_of(&a)}})
    );
    let opened = server.expect("textDocument/didOpen");
    assert_eq!(opened["params"]["textDocument"]["uri"], uri_of(&b));
    assert_eq!(opened["params"]["textDocument"]["version"], 1);
    server.expect_silence();
    assert!(h.lsp.is_active_for(&a) && h.lsp.is_active_for(&b));
    assert!(!h.lsp.is_active_for(&c));
    assert_eq!(h.lsp.status(), [Harness::check_mark("rust-analyzer")]);

    // A second language gets its own server; the first one is reused.
    let tsx = h.file("App.TSX");
    h.lsp.did_open(&tsx, "export {}");
    let ts_server = h.launched();
    assert_eq!(ts_server.spec.command, "typescript-language-server");
    assert_eq!(ts_server.spec.args, ["--stdio"]);
    h.handshake(&ts_server, full_capabilities());
    assert_eq!(
        ts_server.expect("textDocument/didOpen")["params"]["textDocument"]["languageId"],
        "typescriptreact"
    );
    h.lsp.did_open(&h.file("util.mjs"), "");
    assert_eq!(
        ts_server.expect("textDocument/didOpen")["params"]["textDocument"]["languageId"],
        "javascript"
    );
    h.assert_no_launch();
    assert_eq!(
        h.lsp.status(),
        [
            Harness::check_mark("rust-analyzer"),
            Harness::check_mark("typescript-language-server")
        ]
    );

    // Files nobody handles are ignored entirely.
    for name in ["notes.txt", "Makefile", ".gitignore"] {
        let other = h.file(name);
        h.lsp.did_open(&other, "text");
        h.lsp.did_change(&other, "more text");
        h.lsp.request_hover(&other, pos(0, 0));
        assert!(h.lsp.take_responses(&other).is_empty());
        assert!(!h.lsp.is_active_for(&other));
    }
    h.assert_no_launch();
    server.expect_silence();
}

#[test]
fn changes_are_versioned_and_unchanged_text_is_skipped() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "v1");

    h.lsp.did_change(&path, "v1");
    h.lsp.did_open(&path, "v1");
    server.expect_silence();

    h.lsp.did_change(&path, "v2 😀");
    let change = server.expect("textDocument/didChange");
    assert_eq!(
        change["params"],
        json!({"textDocument": {"uri": uri_of(&path), "version": 2}, "contentChanges": [{"text": "v2 😀"}]})
    );
    h.lsp.did_change(&path, "v2 😀");
    server.expect_silence();
    // Opening an already open document again only syncs its text.
    h.lsp.did_open(&path, "v3");
    assert_eq!(
        server.expect("textDocument/didChange")["params"]["textDocument"]["version"],
        3
    );

    h.lsp.did_save(&path);
    assert_eq!(
        server.expect("textDocument/didSave")["params"],
        json!({"textDocument": {"uri": uri_of(&path)}})
    );

    h.lsp.did_close(&path);
    assert_eq!(
        server.expect("textDocument/didClose")["params"],
        json!({"textDocument": {"uri": uri_of(&path)}})
    );
    assert!(!h.lsp.is_active_for(&path));
    h.lsp.did_close(&path);
    h.lsp.did_save(&path);
    server.expect_silence();

    // A change to a document we do not know opens it.
    h.lsp.did_change(&path, "back");
    let opened = server.expect("textDocument/didOpen");
    assert_eq!(opened["params"]["textDocument"]["version"], 1);
    assert_eq!(opened["params"]["textDocument"]["text"], "back");
    assert!(h.lsp.is_active_for(&path));
    h.assert_no_launch();
}

#[test]
fn renames_move_documents() {
    let mut h = Harness::new();
    let (main, server) = h.start("main.rs", "fn main() {}");
    let nested = h.root.join("src").join("util").join("mod.rs");
    h.lsp.did_open(&nested, "// util");
    server.expect("textDocument/didOpen");
    h.lsp.did_change(&nested, "// util v2");
    server.expect("textDocument/didChange");

    // A single file.
    let renamed = h.file("app.rs");
    h.lsp.did_rename(&main, &renamed);
    assert_eq!(
        server.expect("textDocument/didClose")["params"]["textDocument"]["uri"],
        uri_of(&main)
    );
    let opened = server.expect("textDocument/didOpen");
    assert_eq!(opened["params"]["textDocument"]["uri"], uri_of(&renamed));
    assert_eq!(opened["params"]["textDocument"]["text"], "fn main() {}");
    assert!(h.lsp.is_active_for(&renamed) && !h.lsp.is_active_for(&main));

    // A directory: everything below it moves along.
    let lib = h.root.join("lib");
    h.lsp.did_rename(&h.root.join("src"), &lib);
    let mut moved = Vec::new();
    for _ in 0..2 {
        server.expect("textDocument/didClose");
        let opened = server.expect("textDocument/didOpen");
        moved.push((
            opened["params"]["textDocument"]["uri"].clone(),
            opened["params"]["textDocument"]["text"].clone(),
        ));
    }
    moved.sort_by_key(|(uri, _)| uri.to_string());
    assert_eq!(
        moved,
        [
            (json!(uri_of(&lib.join("app.rs"))), json!("fn main() {}")),
            (
                json!(uri_of(&lib.join("util").join("mod.rs"))),
                json!("// util v2")
            ),
        ]
    );
    assert!(h.lsp.is_active_for(&lib.join("util").join("mod.rs")) && !h.lsp.is_active_for(&nested));

    // Renaming something that is not open does nothing; a new extension
    // nobody handles just closes the document.
    h.lsp.did_rename(&h.file("unknown.rs"), &h.file("other.rs"));
    server.expect_silence();
    h.lsp.did_rename(&lib.join("app.rs"), &lib.join("app.txt"));
    server.expect("textDocument/didClose");
    server.expect_silence();
    assert!(!h.lsp.is_active_for(&lib.join("app.txt")));
}

#[test]
fn sync_notifications_follow_the_server_capabilities() {
    // Save with text included.
    let mut h = Harness::new();
    let caps = json!({"capabilities": {"textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": true}}}});
    let (path, server) = h.start_with("main.rs", "text", caps);
    h.lsp.did_save(&path);
    assert_eq!(
        server.expect("textDocument/didSave")["params"],
        json!({"textDocument": {"uri": uri_of(&path)}, "text": "text"})
    );

    // A server that wants no documents gets none.
    let mut h = Harness::new();
    let path = h.file("main.rs");
    h.lsp.did_open(&path, "text");
    let server = h.launched();
    h.handshake(
        &server,
        json!({"capabilities": {"textDocumentSync": 0, "hoverProvider": true}}),
    );
    h.lsp.did_change(&path, "more");
    h.lsp.did_save(&path);
    server.expect_silence();
    // It still counts as active and can be asked things.
    assert!(h.lsp.is_active_for(&path));
    h.lsp.request_hover(&path, pos(0, 1));
    server.expect("textDocument/hover");
    h.lsp.did_close(&path);
    server.expect("$/cancelRequest");
    server.expect_silence();
}

#[test]
fn diagnostics_are_converted_stored_and_cleared() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "let 😀x = 1;\nsecond");
    let publish = |uri: &str, diagnostics: Value| {
        server.notify(
            "textDocument/publishDiagnostics",
            json!({"uri": uri, "version": 1, "diagnostics": diagnostics}),
        );
    };

    publish(
        &uri_of(&path),
        json!([
            {"range": range(1, 0, 1, 6), "severity": 2, "message": "unused", "source": "rustc"},
            {"range": range(0, 6, 0, 7), "severity": 1, "message": "bad x"},
        ]),
    );
    h.lsp.poll();
    let got = h.lsp.diagnostics(&path);
    assert_eq!(got.len(), 2);
    // Sorted, and the column after the emoji is a char column.
    assert_eq!(
        (got[0].start, got[0].end, got[0].severity),
        (pos(0, 5), pos(0, 6), Severity::Error)
    );
    assert_eq!(
        (got[1].start, got[1].severity, got[1].source.as_deref()),
        (pos(1, 0), Severity::Warning, Some("rustc"))
    );

    // A server may spell the URI differently.
    let respelled = uri_of(&path).replacen("file://", "file://localhost", 1);
    publish(
        &respelled,
        json!([{"range": range(0, 0, 0, 3), "message": "respelled"}]),
    );
    h.lsp.poll();
    assert_eq!(h.lsp.diagnostics(&path).len(), 1);
    assert_eq!(h.lsp.diagnostics(&path)[0].message, "respelled");

    publish(&uri_of(&path), json!([]));
    h.lsp.poll();
    assert!(h.lsp.diagnostics(&path).is_empty());

    // Junk does no harm.
    publish(
        "untitled:Untitled-1",
        json!([{"range": range(0, 0, 0, 1), "message": "x"}]),
    );
    server.notify(
        "textDocument/publishDiagnostics",
        json!({"diagnostics": []}),
    );
    server.notify("textDocument/publishDiagnostics", Value::Null);
    publish(&uri_of(&path), json!("not an array"));
    h.lsp.poll();
    assert!(h.lsp.diagnostics(&path).is_empty());
    assert!(h.lsp.diagnostics(&h.file("never-opened.rs")).is_empty());
}

#[test]
fn diagnostics_for_unopened_files_are_kept_for_later() {
    let mut h = Harness::new();
    let (_main, server) = h.start("main.rs", "fn main() {}");
    let other = h.file("other.rs");
    let publish = |diagnostics: Value| {
        server.notify(
            "textDocument/publishDiagnostics",
            json!({"uri": uri_of(&other), "diagnostics": diagnostics}),
        );
    };

    // E.g. the result of a compiler run over the whole workspace.
    publish(json!([{"range": range(0, 5, 0, 6), "severity": 1, "message": "from cargo"}]));
    h.lsp.poll();
    assert!(h.lsp.diagnostics(&other).is_empty());

    h.lsp.did_open(&other, "let 😀 = 1;");
    server.expect("textDocument/didOpen");
    let got = h.lsp.diagnostics(&other);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].start, got[0].message.as_str()),
        (pos(0, 4), "from cargo")
    );

    // Closing and reopening does not lose them...
    h.lsp.did_close(&other);
    assert!(h.lsp.diagnostics(&other).is_empty());
    h.lsp.did_open(&other, "let 😀 = 1;");
    assert_eq!(h.lsp.diagnostics(&other).len(), 1);
    // ...unless the server withdraws them in the meantime.
    h.lsp.did_close(&other);
    publish(json!([]));
    h.lsp.poll();
    h.lsp.did_open(&other, "let 😀 = 1;");
    assert!(h.lsp.diagnostics(&other).is_empty());
}

fn completion_items(labels: &[&str]) -> Vec<CompletionItem> {
    labels
        .iter()
        .map(|label| CompletionItem {
            label: label.to_string(),
            detail: None,
            insert_text: label.to_string(),
            replace: None,
        })
        .collect()
}

#[test]
fn completion_round_trip() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "let 😀x = foo.");
    h.lsp.request_completion(&path, pos(0, 13));
    let request = server.expect("textDocument/completion");
    // Char column 13 is UTF-16 offset 14.
    assert_eq!(
        request["params"],
        json!({"textDocument": {"uri": uri_of(&path)}, "position": {"line": 0, "character": 14}})
    );
    assert!(h.lsp.take_responses(&path).is_empty());
    server.respond(
        &request,
        json!({"isIncomplete": false, "items": [
            {"label": "len", "detail": "fn len()", "textEdit": {"range": range(0, 14, 0, 14), "newText": "len()"}},
            {"label": "bar"},
        ]}),
    );
    h.lsp.poll();
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![LspResponse::Completion(vec![
            completion_items(&["bar"]).remove(0),
            CompletionItem {
                label: "len".into(),
                detail: Some("fn len()".into()),
                insert_text: "len()".into(),
                replace: Some((pos(0, 13), pos(0, 13))),
            },
        ])]
    );
    assert!(h.lsp.take_responses(&path).is_empty());
}

#[test]
fn stale_and_superseded_responses_are_dropped() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "foo.");

    // The document changes while completion and hover are on their way.
    h.lsp.request_completion(&path, pos(0, 4));
    let completion = server.expect("textDocument/completion");
    h.lsp.request_hover(&path, pos(0, 1));
    let hover = server.expect("textDocument/hover");
    h.lsp.did_change(&path, "foo.b");
    assert_eq!(
        server.expect("$/cancelRequest")["params"],
        json!({"id": completion["id"]})
    );
    assert_eq!(
        server.expect("$/cancelRequest")["params"],
        json!({"id": hover["id"]})
    );
    server.expect("textDocument/didChange");
    server.respond(&completion, json!([{"label": "stale"}]));
    server.respond(&hover, json!({"contents": "stale"}));
    h.lsp.poll();
    assert!(h.lsp.take_responses(&path).is_empty());

    // A newer request of the same kind supersedes the older one.
    h.lsp.request_completion(&path, pos(0, 5));
    let first = server.expect("textDocument/completion");
    h.lsp.request_completion(&path, pos(0, 5));
    assert_eq!(
        server.expect("$/cancelRequest")["params"],
        json!({"id": first["id"]})
    );
    let second = server.expect("textDocument/completion");
    assert_ne!(first["id"], second["id"]);
    // Other kinds are unaffected by that.
    h.lsp.request_hover(&path, pos(0, 1));
    let hover = server.expect("textDocument/hover");
    server.respond(&first, json!([{"label": "superseded"}]));
    server.respond(
        &hover,
        json!({"contents": {"kind": "markdown", "value": "**foo**"}}),
    );
    server.respond(&second, json!([{"label": "fresh"}]));
    // Responses nobody asked for are ignored too.
    server.send(json!({"jsonrpc": "2.0", "id": 9999, "result": [{"label": "unknown"}]}));
    server.respond(&second, json!([{"label": "answered twice"}]));
    h.lsp.poll();
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![
            LspResponse::Hover("**foo**".into()),
            LspResponse::Completion(completion_items(&["fresh"]))
        ]
    );

    // A definition survives an edit: jumping there is still right.
    h.lsp.request_definition(&path, pos(0, 1));
    let definition = server.expect("textDocument/definition");
    h.lsp.did_change(&path, "foo.ba");
    server.expect("textDocument/didChange");
    server.respond(
        &definition,
        json!({"uri": uri_of(&path), "range": range(0, 0, 0, 3)}),
    );
    h.lsp.poll();
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![LspResponse::Definition(vec![(path.clone(), pos(0, 0))])]
    );
    server.expect_silence();
}

#[test]
fn failed_and_empty_results_are_answered_with_nothing() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "foo");
    h.lsp.request_completion(&path, pos(0, 3));
    server.respond_error(
        &server.expect("textDocument/completion"),
        "content modified",
    );
    h.lsp.request_hover(&path, pos(0, 1));
    server.respond(&server.expect("textDocument/hover"), Value::Null);
    h.lsp.request_definition(&path, pos(0, 1));
    server.respond(&server.expect("textDocument/definition"), Value::Null);
    h.lsp.request_formatting(&path, 4, true);
    server.respond_error(&server.expect("textDocument/formatting"), "syntax error");
    h.lsp.poll();
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![
            LspResponse::Completion(vec![]),
            LspResponse::Hover(String::new()),
            LspResponse::Definition(vec![]),
            LspResponse::Formatting(vec![]),
        ]
    );
}

#[test]
fn formatting_edits_never_reach_changed_text() {
    let mut h = Harness::new();
    let text = "fn main(){\n  let 漢 = 1;\n}\n";
    let (path, server) = h.start("main.rs", text);

    h.lsp.request_formatting(&path, 2, false);
    let request = server.expect("textDocument/formatting");
    assert_eq!(
        request["params"],
        json!({"textDocument": {"uri": uri_of(&path)}, "options": {"tabSize": 2, "insertSpaces": false}})
    );
    server.respond(
        &request,
        json!([
            {"range": range(1, 0, 1, 2), "newText": "    "},
            {"range": range(0, 9, 0, 9), "newText": " "},
        ]),
    );
    h.lsp.poll();
    let responses = h.lsp.take_responses(&path);
    let [LspResponse::Formatting(edits)] = responses.as_slice() else {
        panic!("unexpected {responses:?}")
    };
    assert_eq!(
        edits,
        &[
            TextEdit {
                start: pos(0, 9),
                end: pos(0, 9),
                new_text: " ".into()
            },
            TextEdit {
                start: pos(1, 0),
                end: pos(1, 2),
                new_text: "    ".into()
            },
        ]
    );
    assert_eq!(
        apply_text_edits(text, edits),
        "fn main() {\n    let 漢 = 1;\n}\n"
    );

    // The user types before the server answers: whoever waits (format on
    // save) is released with "no edits", and the late answer is ignored.
    h.lsp.request_formatting(&path, 4, true);
    let request = server.expect("textDocument/formatting");
    h.lsp.did_change(&path, "fn main(){}\n");
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![LspResponse::Formatting(vec![])]
    );
    assert_eq!(
        server.expect("$/cancelRequest")["params"],
        json!({"id": request["id"]})
    );
    server.respond(
        &request,
        json!([{"range": range(1, 0, 1, 2), "newText": "    "}]),
    );
    h.lsp.poll();
    assert!(h.lsp.take_responses(&path).is_empty());
}

#[test]
fn requests_nobody_can_serve_are_answered_immediately() {
    let mut h = Harness::new();
    let path = h.file("main.rs");
    h.lsp.did_open(&path, "foo");
    let server = h.launched();
    let initialize = server.expect("initialize");

    // Still starting.
    h.lsp.request_completion(&path, pos(0, 3));
    h.lsp.request_formatting(&path, 4, true);
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![
            LspResponse::Completion(vec![]),
            LspResponse::Formatting(vec![])
        ]
    );

    // Running, but without the capability.
    server.respond(
        &initialize,
        json!({"capabilities": {"textDocumentSync": 1, "hoverProvider": true}}),
    );
    h.lsp.poll();
    server.expect("initialized");
    server.expect("textDocument/didOpen");
    h.lsp.request_completion(&path, pos(0, 3));
    h.lsp.request_definition(&path, pos(0, 1));
    h.lsp.request_formatting(&path, 4, true);
    h.lsp.request_hover(&path, pos(0, 1));
    server.expect("textDocument/hover");
    server.expect_silence();
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![
            LspResponse::Completion(vec![]),
            LspResponse::Definition(vec![]),
            LspResponse::Formatting(vec![]),
        ]
    );

    // Uncollected responses do not pile up without bound.
    for _ in 0..MAX_QUEUED_RESPONSES * 3 {
        h.lsp.request_completion(&path, pos(0, 0));
    }
    assert_eq!(h.lsp.take_responses(&path).len(), MAX_QUEUED_RESPONSES);

    // Requests for documents that are not open vanish.
    let unknown = h.file("unknown.rs");
    h.lsp.request_hover(&unknown, pos(0, 0));
    assert!(h.lsp.take_responses(&unknown).is_empty());
}

/// Poll until `path` has responses (definitions may resolve on a thread).
fn await_responses(h: &mut Harness, path: &Path) -> Vec<LspResponse> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        h.lsp.poll();
        let responses = h.lsp.take_responses(path);
        if !responses.is_empty() {
            return responses;
        }
        assert!(Instant::now() < deadline, "no response arrived");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn definition_targets_are_resolved_to_char_positions() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "let 😀x = 1;\nx");
    let ask = |h: &mut Harness| {
        h.lsp.request_definition(&path, pos(1, 0));
        let request = server.expect("textDocument/definition");
        assert_eq!(
            request["params"]["position"],
            json!({"line": 1, "character": 0})
        );
        request
    };

    // In an open document: converted with the text we hold.
    let request = ask(&mut h);
    server.respond(
        &request,
        json!({"uri": uri_of(&path), "range": range(0, 6, 0, 7)}),
    );
    h.lsp.poll();
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![LspResponse::Definition(vec![(path.clone(), pos(0, 5))])]
    );

    // In files on disk: the line is read to convert the column.
    let dir = tempfile::tempdir().unwrap();
    let on_disk = dir.path().join("lib file.rs");
    std::fs::write(
        &on_disk,
        "// header\r\nconst 漢字: &str = \"😀\"; fn target() {}\r\n",
    )
    .unwrap();
    let missing = dir.path().join("missing.rs");
    let request = ask(&mut h);
    server.respond(
        &request,
        json!([
            {"targetUri": uri_of(&on_disk), "targetRange": range(1, 0, 1, 40),
             "targetSelectionRange": range(1, 26, 1, 32), "originSelectionRange": range(1, 0, 1, 1)},
            {"targetUri": uri_of(&on_disk), "targetRange": range(0, 0, 0, 9), "targetSelectionRange": range(0, 0, 0, 2)},
            {"targetUri": uri_of(&missing), "targetRange": range(7, 9, 7, 9), "targetSelectionRange": range(7, 9, 7, 9)},
            {"targetUri": "https://example.com/not-a-file.rs", "targetRange": range(0, 0, 0, 0)},
        ]),
    );
    assert_eq!(
        await_responses(&mut h, &path),
        vec![LspResponse::Definition(vec![
            // `target` starts at UTF-16 offset 26 = char column 25: the
            // emoji before it is two units but one char.
            (on_disk.clone(), pos(1, 25)),
            (on_disk.clone(), pos(0, 0)),
            // Unreadable: the raw offset is the best we have.
            (missing, pos(7, 9)),
        ])]
    );

    // A newer request wins over an older one that is still being resolved.
    let slow = ask(&mut h);
    server.respond(
        &slow,
        json!({"uri": uri_of(&on_disk), "range": range(1, 26, 1, 32)}),
    );
    h.lsp.poll();
    let quick = ask(&mut h);
    server.respond(
        &quick,
        json!({"uri": uri_of(&on_disk), "range": range(0, 0, 0, 2)}),
    );
    assert_eq!(
        await_responses(&mut h, &path),
        vec![LspResponse::Definition(vec![(on_disk, pos(0, 0))])]
    );
    std::thread::sleep(Duration::from_millis(50));
    h.lsp.poll();
    assert!(h.lsp.take_responses(&path).is_empty());
}

#[test]
fn negotiated_position_encoding_is_honoured() {
    // 'x' is char column 6. Before it: "let " (4 units in every encoding),
    // '😀' (4 / 2 / 1 units) and '漢' (3 / 1 / 1 units).
    for (encoding, wire_column) in [("utf-8", 11), ("utf-16", 7), ("utf-32", 6)] {
        let mut h = Harness::new();
        let mut caps = full_capabilities();
        caps["capabilities"]["positionEncoding"] = json!(encoding);
        let (path, server) = h.start_with("main.rs", "let 😀漢x = 1;", caps);
        h.lsp.request_hover(&path, pos(0, 6));
        let request = server.expect("textDocument/hover");
        assert_eq!(
            request["params"]["position"],
            json!({"line": 0, "character": wire_column}),
            "{encoding}"
        );

        server.notify(
            "textDocument/publishDiagnostics",
            json!({"uri": uri_of(&path), "diagnostics": [{"range": range(0, wire_column, 0, wire_column + 1), "message": "x"}]}),
        );
        h.lsp.poll();
        let got = h.lsp.diagnostics(&path);
        assert_eq!(
            (got[0].start, got[0].end),
            (pos(0, 6), pos(0, 7)),
            "{encoding}"
        );
    }
}

#[test]
fn server_requests_are_answered() {
    let mut h = Harness::new();
    let (_path, server) = h.start("main.rs", "");
    let ask = |h: &mut Harness, id: Value, method: &str, params: Value| {
        server.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        h.lsp.poll();
        let answer = server.next();
        assert_eq!(answer["id"], id);
        assert_eq!(answer["jsonrpc"], "2.0");
        answer
    };
    let answer = ask(
        &mut h,
        json!("cfg-1"),
        "workspace/configuration",
        json!({"items": [{"section": "a"}, {"section": "b"}]}),
    );
    assert_eq!(answer["result"], json!([null, null]));
    for method in [
        "client/registerCapability",
        "client/unregisterCapability",
        "window/workDoneProgress/create",
        "window/showMessageRequest",
    ] {
        let answer = ask(&mut h, json!(17), method, json!({}));
        assert!(
            answer["result"].is_null() && answer.get("error").is_none(),
            "{method}: {answer}"
        );
        assert!(
            answer.as_object().unwrap().contains_key("result"),
            "{method}: {answer}"
        );
    }
    let answer = ask(&mut h, json!(18), "workspace/workspaceFolders", Value::Null);
    assert_eq!(
        answer["result"],
        json!([{"uri": uri_of(&h.root), "name": "proj"}])
    );
    let answer = ask(
        &mut h,
        json!(19),
        "workspace/applyEdit",
        json!({"edit": {}}),
    );
    assert_eq!(answer["error"]["code"], -32601);
    assert!(answer.get("result").is_none());
    // Unknown notifications are simply ignored.
    server.notify("telemetry/event", json!({"x": 1}));
    server.notify("$/somethingNew", Value::Null);
    h.lsp.poll();
    server.expect_silence();
}

#[test]
fn status_shows_progress_and_errors() {
    let mut h = Harness::new();
    let (_path, server) = h.start("main.rs", "");
    let ready = Harness::check_mark("rust-analyzer");
    let progress = |h: &mut Harness, token: Value, value: Value| {
        server.notify("$/progress", json!({"token": token, "value": value}));
        h.lsp.poll();
        h.lsp.status()
    };
    assert_eq!(h.lsp.status(), std::slice::from_ref(&ready));
    assert_eq!(
        progress(
            &mut h,
            json!("index"),
            json!({"kind": "begin", "title": "Indexing", "percentage": 0})
        ),
        ["rust-analyzer: Indexing 0%"]
    );
    assert_eq!(
        progress(
            &mut h,
            json!("index"),
            json!({"kind": "report", "message": "3/7 (core)", "percentage": 45})
        ),
        ["rust-analyzer: Indexing 45%"]
    );
    // The most recently started task is shown; without a percentage, its message.
    assert_eq!(
        progress(
            &mut h,
            json!(2),
            json!({"kind": "begin", "title": "Building", "message": "proc-macros"})
        ),
        ["rust-analyzer: Building proc-macros"]
    );
    assert_eq!(
        progress(
            &mut h,
            json!(2),
            json!({"kind": "report", "message": "std"})
        ),
        ["rust-analyzer: Building std"]
    );
    assert_eq!(
        progress(&mut h, json!(2), json!({"kind": "end"})),
        ["rust-analyzer: Indexing 45%"]
    );
    assert_eq!(
        progress(
            &mut h,
            json!("unknown"),
            json!({"kind": "report", "percentage": 5})
        ),
        ["rust-analyzer: Indexing 45%"]
    );
    assert_eq!(
        progress(
            &mut h,
            json!("index"),
            json!({"kind": "end", "message": "done"})
        ),
        std::slice::from_ref(&ready)
    );
    assert_eq!(
        progress(
            &mut h,
            json!(3),
            json!({"kind": "begin", "title": "Loading"})
        ),
        ["rust-analyzer: Loading"]
    );
    assert_eq!(
        progress(&mut h, json!(3), json!({"kind": "end"})),
        std::slice::from_ref(&ready)
    );

    // An error the server wants shown takes over for a while.
    server.notify(
        "window/logMessage",
        json!({"type": 1, "message": "only logged"}),
    );
    server.notify(
        "window/showMessage",
        json!({"type": 3, "message": "just info"}),
    );
    h.lsp.poll();
    assert_eq!(h.lsp.status(), std::slice::from_ref(&ready));
    server.notify("window/showMessage", json!({"type": 1, "message": "Failed to load workspace: no Cargo.toml found in any of the directories that were searched\nsecond line"}));
    h.lsp.poll();
    let status = h.lsp.status();
    assert!(
        status[0].starts_with("rust-analyzer: Failed to load workspace"),
        "{status:?}"
    );
    assert!(
        status[0].ends_with('…') && status[0].chars().count() == MAX_STATUS_CHARS,
        "{status:?}"
    );
    h.advance(NOTICE_TTL + Duration::from_secs(1));
    assert_eq!(h.lsp.status(), [ready]);

    // A server that never ends its tasks cannot grow the list forever.
    for i in 0..MAX_PROGRESS * 3 {
        server.notify(
            "$/progress",
            json!({"token": i, "value": {"kind": "begin", "title": format!("task {i}")}}),
        );
        h.lsp.poll();
    }
    assert_eq!(h.lsp.servers[0].progress.len(), MAX_PROGRESS);
}

#[test]
fn a_missing_server_is_reported_and_retried_sparingly() {
    let mut h = Harness::new();
    let path = h.file("main.rs");
    h.lsp.did_open(&path, "fn main() {}");
    let server = h.launched();
    server
        .peer
        .events
        .send(Event::SpawnFailed(SpawnError::NotFound))
        .unwrap();
    h.lsp.poll();
    assert_eq!(h.lsp.status(), ["rust-analyzer: not installed"]);
    assert!(!h.lsp.is_active_for(&path));
    assert!(server.is_disconnected());

    // Using the document does not hammer the launcher...
    h.lsp.did_change(&path, "fn main() { }");
    h.lsp.did_save(&path);
    h.lsp.request_hover(&path, pos(0, 0));
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![LspResponse::Hover(String::new())]
    );
    h.lsp.did_open(&h.file("lib.rs"), "");
    h.lsp.poll();
    h.assert_no_launch();
    // ...not even after a while,
    h.advance(RETRY_MISSING_AFTER + Duration::from_secs(1));
    h.lsp.did_change(&path, "fn main() {  }");
    assert!(h.lsp.take_responses(&path).is_empty());
    h.assert_no_launch();
    // but opening a file then looks again (the user may have installed it).
    h.lsp.did_open(&h.file("new.rs"), "");
    let server = h.launched();
    assert_eq!(h.lsp.status(), ["rust-analyzer: starting…"]);
    server
        .peer
        .events
        .send(Event::SpawnFailed(SpawnError::Io(
            "permission denied".into(),
        )))
        .unwrap();
    h.lsp.poll();
    assert_eq!(
        h.lsp.status(),
        ["rust-analyzer: failed to start (permission denied)"]
    );
    assert_eq!(h.lsp.reported_missing.len(), 1);

    // Once no document needs the server any more, it is not mentioned.
    for name in ["main.rs", "lib.rs", "new.rs"] {
        h.lsp.did_close(&h.file(name));
    }
    assert!(h.lsp.status().is_empty());
}

#[test]
fn a_crash_detaches_documents_and_restarts_are_limited() {
    let mut h = Harness::new();
    let (path, server) = h.start("main.rs", "fn main() {}");
    let other = h.file("other.rs");
    h.lsp.did_open(&other, "");
    server.expect("textDocument/didOpen");
    server.notify(
        "textDocument/publishDiagnostics",
        json!({"uri": uri_of(&path), "diagnostics": [{"range": range(0, 0, 0, 2), "message": "m"}]}),
    );
    h.lsp.request_hover(&path, pos(0, 0));
    h.lsp.request_formatting(&path, 4, true);
    h.lsp.poll();
    assert_eq!(h.lsp.diagnostics(&path).len(), 1);

    server.crash(Some("thread 'main' panicked at src/main.rs:1:1"));
    h.lsp.poll();
    assert_eq!(
        h.lsp.status(),
        ["rust-analyzer: crashed (thread 'main' panicked at src/main.rs:1:1)"]
    );
    assert!(!h.lsp.is_active_for(&path) && !h.lsp.is_active_for(&other));
    assert!(h.lsp.diagnostics(&path).is_empty());
    assert!(server.is_disconnected());
    // Whoever waited for an answer is released; no restart right away.
    assert_eq!(
        h.lsp.take_responses(&path),
        vec![
            LspResponse::Hover(String::new()),
            LspResponse::Formatting(vec![])
        ]
    );
    h.assert_no_launch();

    // After a pause, using a document brings the server back...
    h.advance(RESTART_DELAY + Duration::from_millis(100));
    h.lsp.take_responses(&path);
    let server = h.launched();
    h.handshake(&server, full_capabilities());
    let opened = server.expect("textDocument/didOpen");
    assert_eq!(opened["params"]["textDocument"]["uri"], uri_of(&path));
    assert_eq!(h.lsp.status(), [Harness::check_mark("rust-analyzer")]);
    // ...for the other document as well, once it is used.
    assert!(!h.lsp.is_active_for(&other));
    h.lsp.did_change(&other, "x");
    assert_eq!(
        server.expect("textDocument/didOpen")["params"]["textDocument"]["text"],
        "x"
    );
    assert!(h.lsp.is_active_for(&other));

    // Each further restart waits longer, and the third is the last.
    server.crash(None);
    h.lsp.poll();
    assert_eq!(h.lsp.status(), ["rust-analyzer: crashed"]);
    h.advance(RESTART_DELAY * 2);
    h.lsp.take_responses(&path);
    h.assert_no_launch();
    h.advance(RESTART_DELAY * 3);
    h.lsp.take_responses(&path);
    let server = h.launched();
    // Dying during initialize is a crash like any other.
    let initialize = server.expect("initialize");
    server.respond_error(&initialize, "unsupported client");
    h.lsp.poll();
    assert_eq!(
        h.lsp.status(),
        ["rust-analyzer: crashed (initialize failed: unsupported client)"]
    );
    h.advance(RESTART_DELAY * 20);
    h.lsp.take_responses(&path);
    let server = h.launched();
    // The connection vanishing without a word counts too.
    drop(server);
    h.lsp.poll();
    assert_eq!(h.lsp.status(), ["rust-analyzer: crashed"]);
    h.advance(Duration::from_secs(120));
    h.lsp.take_responses(&path);
    h.lsp.did_open(&path, "fn main() {}");
    h.lsp.did_open(&h.file("third.rs"), "");
    h.assert_no_launch();

    // The limit is per time window.
    h.advance(RESTART_WINDOW);
    h.lsp.take_responses(&path);
    let server = h.launched();
    h.handshake(&server, full_capabilities());
    assert!(h.lsp.is_active_for(&path));
}

#[test]
fn restart_policy_limits_and_spaces_restarts() {
    let t0 = Instant::now();
    let at = |secs: u64| t0 + Duration::from_secs(secs);
    let mut policy = RestartPolicy::default();
    // Too soon after the crash.
    assert!(!policy.try_restart(at(100), at(100)));
    assert!(policy.try_restart(at(100), at(101)));
    // Second restart: 4 s pause.
    assert!(!policy.try_restart(at(110), at(113)));
    assert!(policy.try_restart(at(110), at(114)));
    // Third: 16 s.
    assert!(!policy.try_restart(at(120), at(135)));
    assert!(policy.try_restart(at(120), at(136)));
    // Fourth within five minutes of the first: refused, however long ago the crash.
    assert!(!policy.try_restart(at(140), at(300)));
    assert!(!policy.try_restart(at(140), at(400)));
    // The first restart (t=101) leaves the window at t=401.
    assert!(policy.try_restart(at(140), at(401)));
    assert!(!policy.try_restart(at(402), at(410)));
    // A clock that seems to run backwards is not a reason to panic.
    assert!(!RestartPolicy::default().try_restart(at(50), at(10)));
}

#[test]
fn reconfiguring_retires_only_the_affected_servers() {
    let mut h = Harness::new();
    let (rs, rust) = h.start("main.rs", "fn main() {}");
    let (ts, typescript) = h.start("app.ts", "export {}");
    rust.notify(
        "textDocument/publishDiagnostics",
        json!({"uri": uri_of(&rs), "diagnostics": [{"range": range(0, 0, 0, 2), "message": "m"}]}),
    );
    h.lsp.poll();

    // Same settings again: nothing happens.
    h.configure();
    h.assert_no_launch();
    rust.expect_silence();
    typescript.expect_silence();

    // Editing one server's entry restarts that server only.
    h.settings.servers[1].args = vec!["--stdio".into(), "--log-level=4".into()];
    h.configure();
    assert!(typescript.is_disconnected());
    assert!(!h.lsp.is_active_for(&ts));
    let typescript = h.launched();
    assert_eq!(typescript.spec.args, ["--stdio", "--log-level=4"]);
    h.handshake(&typescript, full_capabilities());
    assert_eq!(
        typescript.expect("textDocument/didOpen")["params"]["textDocument"]["uri"],
        uri_of(&ts)
    );
    assert!(h.lsp.is_active_for(&ts));
    rust.expect_silence();
    assert!(h.lsp.is_active_for(&rs));
    assert_eq!(h.lsp.diagnostics(&rs).len(), 1);

    // Disabling an entry stops its server and clears what it reported.
    h.lsp.request_hover(&rs, pos(0, 0));
    h.settings.servers[0].enabled = false;
    h.configure();
    assert!(rust.is_disconnected());
    assert!(!h.lsp.is_active_for(&rs));
    assert!(h.lsp.diagnostics(&rs).is_empty());
    assert_eq!(
        h.lsp.take_responses(&rs),
        vec![LspResponse::Hover(String::new())]
    );
    assert_eq!(
        h.lsp.status(),
        [Harness::check_mark("typescript-language-server")]
    );
    h.lsp.did_change(&rs, "fn main() { }");
    h.assert_no_launch();

    // Enabling it again brings the open document back.
    h.settings.servers[0].enabled = true;
    h.configure();
    let rust = h.launched();
    h.handshake(&rust, full_capabilities());
    assert_eq!(
        rust.expect("textDocument/didOpen")["params"]["textDocument"]["text"],
        "fn main() { }"
    );

    // Turning LSP off stops everything.
    h.settings.enabled = false;
    h.configure();
    assert!(rust.is_disconnected() && typescript.is_disconnected());
    assert!(h.lsp.status().is_empty());
    assert!(!h.lsp.is_active_for(&rs) && !h.lsp.is_active_for(&ts));
    h.lsp.did_open(&h.file("more.rs"), "");
    h.lsp.take_responses(&rs);
    h.assert_no_launch();
}

#[test]
fn a_server_entry_with_a_different_extension_spelling_or_no_command() {
    let mut h = Harness::disabled();
    h.settings.enabled = true;
    h.settings.servers = vec![
        LspServerConfig {
            language: "zig".into(),
            extensions: vec![" .ZIG ".into()],
            command: r"C:\tools\zls.EXE".into(),
            args: vec![],
            enabled: true,
        },
        LspServerConfig {
            language: "nix".into(),
            extensions: vec!["nix".into()],
            command: "  ".into(),
            args: vec![],
            enabled: true,
        },
    ];
    h.configure();
    h.lsp.did_open(&h.file("build.zig"), "");
    let server = h.launched();
    assert_eq!(server.spec.name, "zls");
    assert_eq!(h.lsp.status(), ["zls: starting…"]);
    h.handshake(&server, full_capabilities());
    assert_eq!(
        server.expect("textDocument/didOpen")["params"]["textDocument"]["languageId"],
        "zig"
    );
    // An entry without a command cannot be started.
    h.lsp.did_open(&h.file("flake.nix"), "");
    h.assert_no_launch();
}

#[test]
fn display_names() {
    let name = |command: &str| {
        display_name(&LspServerConfig {
            language: "lang".into(),
            extensions: vec![],
            command: command.into(),
            args: vec![],
            enabled: true,
        })
    };
    assert_eq!(name("rust-analyzer"), "rust-analyzer");
    assert_eq!(name("/usr/local/bin/clangd-17"), "clangd-17");
    assert_eq!(
        name(r"C:\Users\me\AppData\Roaming\npm\pyright-langserver.cmd"),
        "pyright-langserver"
    );
    assert_eq!(
        name("./node_modules/.bin/typescript-language-server"),
        "typescript-language-server"
    );
    assert_eq!(name("  gopls.exe "), "gopls");
    assert_eq!(name("serveur-é.BAT"), "serveur-é");
    assert_eq!(name(""), "lang");
    assert_eq!(name(".exe"), "lang");
}

#[test]
fn status_lines_are_truncated_on_char_boundaries() {
    assert_eq!(truncate("short", 10), "short");
    assert_eq!(truncate("  first line \nsecond", 20), "first line");
    assert_eq!(truncate("ééééééé", 4), "ééé…");
    assert_eq!(truncate("exactly10!", 10), "exactly10!");
    assert_eq!(truncate("", 5), "");
    assert_eq!(truncate("abc", 0), "…");
}

#[test]
fn changing_the_root_moves_servers_with_their_documents() {
    let mut h = Harness::new();
    let root_a = h.root.clone();
    let root_b = std::env::temp_dir().join("benchlab-lsp-unit").join("other");
    let (a, server_a) = h.start("a.rs", "// a");

    // Another workspace: the old server goes, and nothing starts for
    // documents that belong to the old one.
    h.root = root_b.clone();
    h.configure();
    assert!(server_a.is_disconnected());
    assert!(!h.lsp.is_active_for(&a));
    assert!(h.lsp.status().is_empty());
    h.lsp.poll();
    h.assert_no_launch();

    let b = root_b.join("b.rs");
    h.lsp.did_open(&b, "// b");
    let server_b = h.launched();
    assert_eq!(server_b.spec.root, root_b);
    let initialize = server_b.expect("initialize");
    assert_eq!(initialize["params"]["rootUri"], uri_of(&root_b));
    server_b.respond(&initialize, full_capabilities());
    h.lsp.poll();
    server_b.expect("initialized");
    assert_eq!(
        server_b.expect("textDocument/didOpen")["params"]["textDocument"]["uri"],
        uri_of(&b)
    );
    server_b.expect_silence();

    // Back to the first workspace: its document gets a server again
    // without being reopened, the other one is left alone.
    h.root = root_a.clone();
    h.configure();
    assert!(server_b.is_disconnected());
    let server_a = h.launched();
    assert_eq!(server_a.spec.root, root_a);
    h.handshake(&server_a, full_capabilities());
    assert_eq!(
        server_a.expect("textDocument/didOpen")["params"]["textDocument"]["uri"],
        uri_of(&a)
    );
    server_a.expect_silence();
    assert!(h.lsp.is_active_for(&a) && !h.lsp.is_active_for(&b));

    // A document that is being shown in this workspace after all joins it.
    assert!(h.lsp.take_responses(&b).is_empty());
    assert_eq!(
        server_a.expect("textDocument/didOpen")["params"]["textDocument"]["uri"],
        uri_of(&b)
    );
    assert!(h.lsp.is_active_for(&b));
    h.assert_no_launch();
}

#[test]
fn a_flood_of_messages_is_spread_over_several_polls() {
    let mut h = Harness::new();
    let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    h.lsp.set_waker(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    // Three servers, each with a full queue of diagnostics for its document.
    let started: Vec<(PathBuf, FakeServer)> = ["main.rs", "app.ts", "tool.py"]
        .map(|name| h.start(name, "x"))
        .into();
    let mut flooded = Vec::new();
    for (path, server) in started {
        let mut sent = 0;
        loop {
            let message = json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": uri_of(&path), "diagnostics": [{"range": range(0, 0, 0, 1), "message": format!("#{sent}")}]},
            });
            let event = Event::Message(Incoming::from_value(message).unwrap());
            if server.peer.events.try_send(event).is_err() {
                break;
            }
            sent += 1;
        }
        flooded.push((path, server, format!("#{}", sent - 1)));
    }
    let queued: usize = flooded
        .iter()
        .map(|(_, server, _)| server.peer.events.len())
        .sum();
    assert!(
        queued > MAX_EVENTS_PER_POLL,
        "the test needs more than one poll's worth of events"
    );
    let caught_up = |h: &Harness| {
        flooded
            .iter()
            .filter(|(path, _, last)| {
                h.lsp
                    .diagnostics(path)
                    .first()
                    .is_some_and(|d| d.message == *last)
            })
            .count()
    };

    // One poll handles its budget and asks for another frame...
    h.lsp.poll();
    assert!(caught_up(&h) < flooded.len());
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1);
    // ...and the next one finishes the job.
    h.lsp.poll();
    assert_eq!(caught_up(&h), flooded.len());
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn dropping_the_manager_does_not_hang() {
    let started = Instant::now();
    let mut h = Harness::new();
    let (_rs, rust) = h.start("main.rs", "");
    let (_ts, _typescript) = h.start("app.ts", "");
    drop(h);
    assert!(rust.is_disconnected());
    assert!(started.elapsed() < Duration::from_secs(5));
    // Dropping one that never did anything is fine too.
    drop(LspManager::new());
    drop(LspManager::default());
}
