//! End-to-end tests of `LspManager` against a real child process.
//!
//! The language server is this very test binary: started with
//! `--fake-lsp-server` it speaks just enough LSP over stdio to exercise the
//! client (see [`fake_server`]). That needs no extra binary and works on
//! every OS, but it means this test cannot use the standard harness (the
//! harness would write to the stdout the protocol runs on), hence
//! `harness = false` in `Cargo.toml` and the small runner in `main`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use benchlab::lsp::{apply_text_edits, CompletionItem, LspManager, LspResponse, Pos, Severity};
use benchlab::settings::{LspServerConfig, LspSettings};

const SERVER_FLAG: &str = "--fake-lsp-server";
/// Generous: CI machines can be slow, and a missing server may first make
/// the client ask the login shell for its PATH.
const TIMEOUT: Duration = Duration::from_secs(60);

type Scenario = (&'static str, fn());

const SCENARIOS: &[Scenario] = &[
    ("full_session_utf16", full_session_utf16),
    ("full_session_utf8", full_session_utf8),
    ("crash_then_restart", crash_then_restart),
    ("server_that_dies_at_startup", server_that_dies_at_startup),
    ("missing_server", missing_server),
    (
        "stubborn_server_is_killed_on_shutdown",
        stubborn_server_is_killed_on_shutdown,
    ),
    (
        "dropping_the_manager_kills_servers",
        dropping_the_manager_kills_servers,
    ),
    (
        "server_behind_a_wrapper_script",
        server_behind_a_wrapper_script,
    ),
    (
        "stubborn_server_behind_a_wrapper_is_killed",
        stubborn_server_behind_a_wrapper_is_killed,
    ),
    (REAL_SERVER_SCENARIO, real_rust_analyzer),
];

/// Needs `rust-analyzer` and a Rust toolchain, so it only runs on request:
/// `BENCHLAB_E2E_RUST_ANALYZER=1 cargo test --test lsp_e2e real`
const REAL_SERVER_SCENARIO: &str = "real_rust_analyzer";
const REAL_SERVER_ENV: &str = "BENCHLAB_E2E_RUST_ANALYZER";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(SERVER_FLAG) {
        fake_server::run(&args[1..]);
        return;
    }
    if args.iter().any(|a| a == "--list") {
        for (name, _) in SCENARIOS {
            println!("{name}: test");
        }
        return;
    }
    // Like the standard harness: bare arguments filter by substring.
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let (ignored, selected): (Vec<&Scenario>, Vec<&Scenario>) = SCENARIOS
        .iter()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())))
        .partition(|(name, _)| {
            *name == REAL_SERVER_SCENARIO && std::env::var_os(REAL_SERVER_ENV).is_none()
        });

    println!("\nrunning {} tests", selected.len() + ignored.len());
    // The scenarios are independent, and mostly wait: run them side by side.
    let results: Vec<(&str, bool)> = std::thread::scope(|scope| {
        let running: Vec<_> = selected
            .iter()
            .map(|(name, scenario)| {
                (
                    *name,
                    std::thread::Builder::new()
                        .name(name.to_string())
                        .spawn_scoped(scope, scenario),
                )
            })
            .collect();
        running
            .into_iter()
            .map(|(name, handle)| (name, handle.is_ok_and(|h| h.join().is_ok())))
            .collect()
    });
    for (name, passed) in &results {
        println!("test {name} ... {}", if *passed { "ok" } else { "FAILED" });
    }
    for (name, _) in &ignored {
        println!("test {name} ... ignored, set {REAL_SERVER_ENV}=1 to run it");
    }
    let failed = results.iter().filter(|(_, passed)| !passed).count();
    println!(
        "\ntest result: {}. {} passed; {failed} failed; {} ignored\n",
        if failed == 0 { "ok" } else { "FAILED" },
        results.len() - failed,
        ignored.len()
    );
    if failed > 0 {
        std::process::exit(1);
    }
}

// --------------------------------------------------------------- test rig

/// A workspace in a temp dir, a manager, and a fake server configuration.
struct Rig {
    lsp: LspManager,
    settings: LspSettings,
    dir: tempfile::TempDir,
    wakes: Arc<AtomicUsize>,
}

fn this_exe() -> String {
    std::env::current_exe()
        .expect("the test binary has a path")
        .to_string_lossy()
        .into_owned()
}

/// The name the status bar shows for a server started from `command`.
fn display_name(command: &str) -> String {
    let file = Path::new(command)
        .file_name()
        .expect("a file name")
        .to_string_lossy()
        .into_owned();
    file.strip_suffix(".exe").unwrap_or(&file).to_string()
}

fn check_mark(name: &str) -> String {
    format!("{name} {}", egui_phosphor::regular::CHECK)
}

impl Rig {
    /// A rig whose server is this binary in server mode with `server_args`.
    fn new(server_args: &[&str]) -> Rig {
        let mut rig = Rig::with_command(&this_exe(), &[]);
        let log = rig.log_path().to_string_lossy().into_owned();
        let mut args = vec![SERVER_FLAG.to_string(), "--log".into(), log];
        args.extend(server_args.iter().map(|a| a.to_string()));
        rig.settings.servers[0].args = args;
        rig
    }

    fn with_command(command: &str, args: &[&str]) -> Rig {
        let dir = tempfile::tempdir().expect("a temp dir");
        fs::create_dir_all(dir.path().join("src")).expect("create src");
        let settings = LspSettings {
            enabled: true,
            servers: vec![LspServerConfig {
                language: "rust".into(),
                extensions: vec!["rs".into()],
                command: command.into(),
                args: args.iter().map(|a| a.to_string()).collect(),
                enabled: true,
            }],
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let mut lsp = LspManager::new();
        let counter = Arc::clone(&wakes);
        lsp.set_waker(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        Rig {
            lsp,
            settings,
            dir,
            wakes,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn configure(&mut self) {
        self.lsp.configure(&self.settings, self.dir.path());
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root().join("src").join(name)
    }

    fn log_path(&self) -> PathBuf {
        self.root().join("server.log")
    }

    fn heartbeat_path(&self) -> PathBuf {
        self.root().join("heartbeat")
    }

    /// What the server has logged so far, one entry per line.
    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Call `poll` like the app does every frame until `done` holds.
    fn wait_until(&mut self, what: &str, mut done: impl FnMut(&mut Rig) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.lsp.poll();
            if done(self) {
                return;
            }
            if Instant::now() > deadline {
                panic!(
                    "timed out waiting for {what}\nstatus: {:?}\nserver log: {:#?}",
                    self.lsp.status(),
                    self.log()
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait for exactly one response for `path`.
    fn response(&mut self, path: &Path) -> LspResponse {
        let mut got = Vec::new();
        self.wait_until("a response", |rig| {
            got.extend(rig.lsp.take_responses(path));
            !got.is_empty()
        });
        assert_eq!(got.len(), 1, "expected one response, got {got:?}");
        got.remove(0)
    }

    fn wait_for_log(&mut self, entry: &str) {
        self.wait_until(&format!("`{entry}` in the server log"), |rig| {
            rig.log().iter().any(|l| l.starts_with(entry))
        });
    }

    /// Wait until the heartbeat file of a `--stubborn` server stops growing,
    /// i.e. the process is dead. Returns how long that took.
    fn wait_for_death(&self) -> Duration {
        let started = Instant::now();
        let size = || {
            fs::metadata(self.heartbeat_path())
                .map(|m| m.len())
                .unwrap_or(0)
        };
        let mut last = (size(), Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(20));
            let now = size();
            if now != last.0 {
                last = (now, Instant::now());
            } else if last.1.elapsed() > Duration::from_millis(1000) {
                return last.1.duration_since(started);
            }
            assert!(
                started.elapsed() < TIMEOUT,
                "the server process is still alive"
            );
        }
    }
}

fn pos(line: u32, col: u32) -> Pos {
    Pos { line, col }
}

const SOURCE: &str = "fn main() {\r\n    let 😀 = BUG;\r\n}\r\n";
/// `BUG` in [`SOURCE`]: line 1, char column 12. On the wire that is offset
/// 13 in UTF-16 (the emoji is two units) and 15 in UTF-8 (four bytes).
const BUG: Pos = Pos { line: 1, col: 12 };

// -------------------------------------------------------------- scenarios

fn full_session_utf16() {
    full_session(&["--messy"], 13);
}

fn full_session_utf8() {
    full_session(&["--encoding", "utf-8"], 15);
}

/// Initialize, open, diagnostics, every request kind, change, save with
/// progress, server-initiated requests, graceful shutdown.
fn full_session(server_args: &[&str], bug_wire_column: u32) {
    let mut rig = Rig::new(server_args);
    let name = display_name(&this_exe());
    let path = rig.file("main.rs");
    let other = rig.file("other.rs");
    fs::write(&other, "😀 TARGET\n").expect("write other.rs");

    rig.configure();
    assert!(
        rig.lsp.status().is_empty(),
        "nothing runs before a document is opened"
    );
    rig.lsp.did_open(&path, SOURCE);
    assert_eq!(rig.lsp.status(), [format!("{name}: starting…")]);
    assert!(!rig.lsp.is_active_for(&path));
    rig.wait_until("the server to be ready", |rig| rig.lsp.is_active_for(&path));
    assert_eq!(rig.lsp.status(), [check_mark(&name)]);

    // Diagnostics: the server reports every "BUG", in its own encoding.
    rig.wait_until("diagnostics", |rig| !rig.lsp.diagnostics(&path).is_empty());
    let diagnostics = rig.lsp.diagnostics(&path).to_vec();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        (diagnostics[0].start, diagnostics[0].end),
        (BUG, pos(1, 15))
    );
    assert_eq!(diagnostics[0].severity, Severity::Error);
    assert_eq!(diagnostics[0].message, "found BUG");
    assert_eq!(diagnostics[0].source.as_deref(), Some("fake(E1)"));

    // Completion: the server echoes the position it was asked about.
    rig.lsp.request_completion(&path, BUG);
    assert_eq!(
        rig.response(&path),
        LspResponse::Completion(vec![
            CompletionItem {
                label: "zeta".into(),
                detail: Some("snippet".into()),
                insert_text: "zeta()".into(),
                replace: None
            },
            CompletionItem {
                label: format!("at 1:{bug_wire_column}"),
                detail: None,
                insert_text: "FIXED".into(),
                replace: Some((BUG, pos(1, 15))),
            },
        ])
    );

    rig.lsp.request_hover(&path, BUG);
    assert_eq!(
        rig.response(&path),
        LspResponse::Hover(format!("**hover** at 1:{bug_wire_column}"))
    );

    // Definition: one target in the open document, one in a file on disk
    // whose line has to be read to turn the server's offset into a column.
    rig.lsp.request_definition(&path, pos(0, 3));
    assert_eq!(
        rig.response(&path),
        LspResponse::Definition(vec![(path.clone(), BUG), (other.clone(), pos(0, 2))])
    );

    rig.lsp.request_formatting(&path, 4, true);
    let LspResponse::Formatting(edits) = rig.response(&path) else {
        panic!("expected formatting edits")
    };
    let formatted = apply_text_edits(SOURCE, &edits);
    assert_eq!(
        formatted,
        "// formatted\nfn main() {\r\n    let 😀 = FIXED;\r\n}\r\n"
    );

    // Change: the diagnostics follow the new text.
    rig.lsp.did_change(&path, &formatted);
    rig.wait_until("diagnostics to clear", |rig| {
        rig.lsp.diagnostics(&path).is_empty()
    });
    rig.lsp.did_change(&path, "BUG BUG\n");
    rig.wait_until("new diagnostics", |rig| {
        rig.lsp.diagnostics(&path).len() == 2
    });
    assert_eq!(rig.lsp.diagnostics(&path)[1].start, pos(0, 4));

    // Save: the fake server starts a progress report on the first save and
    // ends it on the second.
    rig.lsp.did_save(&path);
    rig.wait_until("progress", |rig| {
        rig.lsp.status() == [format!("{name}: Indexing 45%")]
    });
    rig.lsp.did_save(&path);
    rig.wait_until("progress to end", |rig| {
        rig.lsp.status() == [check_mark(&name)]
    });

    // A second document, then closing it.
    let second = rig.file("second.rs");
    rig.lsp.did_open(&second, "BUG");
    rig.wait_until("diagnostics for the second file", |rig| {
        rig.lsp.diagnostics(&second).len() == 1
    });
    rig.lsp.did_close(&second);
    assert!(rig.lsp.diagnostics(&second).is_empty());
    rig.wait_for_log("recv textDocument/didClose");

    // Turning LSP off shuts the server down politely.
    rig.settings.enabled = false;
    rig.configure();
    assert!(rig.lsp.status().is_empty());
    assert!(!rig.lsp.is_active_for(&path));
    assert!(rig.lsp.diagnostics(&path).is_empty());
    rig.wait_for_log("exit");

    let log = rig.log();
    let index = |entry: &str| {
        log.iter()
            .position(|l| l.starts_with(entry))
            .unwrap_or_else(|| panic!("no `{entry}` in {log:#?}"))
    };
    let order = [
        "recv initialize",
        "recv initialized",
        "recv textDocument/didOpen rust v1",
        "recv textDocument/completion",
        "recv textDocument/hover",
        "recv textDocument/definition",
        "recv textDocument/formatting",
        "recv textDocument/didChange v2",
        "recv textDocument/didChange v3",
        "recv textDocument/didSave",
        "recv textDocument/didClose",
        "recv shutdown",
        "recv exit",
        "exit 0",
    ];
    for pair in order.windows(2) {
        assert!(
            index(pair[0]) < index(pair[1]),
            "`{}` should come before `{}` in {log:#?}",
            pair[0],
            pair[1]
        );
    }
    // Our answers to the server's own requests.
    assert!(
        log.contains(&"recv response \"cfg\" [null,null]".to_string()),
        "{log:#?}"
    );
    assert!(
        log.contains(&"recv response \"progress\" null".to_string()),
        "{log:#?}"
    );
    assert!(
        log.contains(&"recv error \"unknown\" -32601".to_string()),
        "{log:#?}"
    );
    assert_eq!(
        log.iter()
            .filter(|l| l.starts_with("recv initialize "))
            .count(),
        1
    );
    assert!(
        rig.wakes.load(Ordering::SeqCst) > 0,
        "the waker was never called"
    );
}

/// The server dies after the first `didOpen`; the client notices, reports
/// it, and restarts the server once the document is used again.
fn crash_then_restart() {
    let mut rig = Rig::new(&[]);
    let marker = rig.root().join("crashed-once");
    let marker_arg = marker.to_string_lossy().into_owned();
    rig.settings.servers[0]
        .args
        .extend(["--crash-once".to_string(), marker_arg]);
    let name = display_name(&this_exe());
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.lsp.request_hover(&path, BUG);
    rig.wait_until("the crash to be noticed", |rig| {
        rig.lsp.status().iter().any(|s| s.contains("crashed"))
    });
    // The reason is the last thing the server printed to stderr (the line
    // may be cut short for the status bar).
    let status = rig.lsp.status();
    assert!(
        status.len() == 1 && status[0].starts_with(&format!("{name}: crashed (fake server: crash")),
        "{status:?}"
    );
    assert!(marker.exists());
    assert!(!rig.lsp.is_active_for(&path));
    assert!(rig.lsp.diagnostics(&path).is_empty());

    // The editor keeps polling the document it shows; after the back-off
    // that restarts the server, which then gets the document again.
    let crashed_at = Instant::now();
    let mut responses = Vec::new();
    rig.wait_until("the restart", |rig| {
        responses.extend(rig.lsp.take_responses(&path));
        rig.lsp.is_active_for(&path)
    });
    assert!(
        crashed_at.elapsed() >= Duration::from_millis(900),
        "restarted without back-off"
    );
    // The hover asked before the crash was answered with "nothing" at most once.
    assert!(
        responses.len() <= 1
            && responses
                .iter()
                .all(|r| *r == LspResponse::Hover(String::new())),
        "{responses:?}"
    );
    rig.wait_until("diagnostics after the restart", |rig| {
        rig.lsp.diagnostics(&path).len() == 1
    });
    assert_eq!(rig.lsp.status(), [check_mark(&name)]);
    assert_eq!(
        rig.log()
            .iter()
            .filter(|l| l.starts_with("recv initialize "))
            .count(),
        2
    );
}

/// Like a `rustup` proxy for a component that is not installed: the
/// executable exists, prints an error and exits.
fn server_that_dies_at_startup() {
    let mut rig = Rig::new(&["--exit-immediately"]);
    let name = display_name(&this_exe());
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the failure to be noticed", |rig| {
        rig.lsp.status() != [format!("{name}: starting…")]
    });
    let status = rig.lsp.status();
    assert!(
        status.len() == 1 && status[0].starts_with(&format!("{name}: crashed (error: fake server")),
        "{status:?}"
    );
    assert!(!rig.lsp.is_active_for(&path));
    rig.lsp.request_completion(&path, BUG);
    assert_eq!(
        rig.lsp.take_responses(&path),
        vec![LspResponse::Completion(vec![])]
    );
}

fn missing_server() {
    let command = "benchlab-no-such-language-server-4e1c";
    let mut rig = Rig::with_command(command, &["--stdio"]);
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the missing server to be noticed", |rig| {
        rig.lsp.status() != [format!("{command}: starting…")]
    });
    assert_eq!(rig.lsp.status(), [format!("{command}: not installed")]);
    assert!(!rig.lsp.is_active_for(&path));
    // Using the document does not change that (or spam the launcher).
    rig.lsp.did_change(&path, "fn main() {}");
    rig.lsp.did_save(&path);
    for _ in 0..50 {
        rig.lsp.poll();
        assert!(rig.lsp.take_responses(&path).is_empty());
    }
    assert_eq!(rig.lsp.status(), [format!("{command}: not installed")]);
    rig.lsp.did_close(&path);
    assert!(rig.lsp.status().is_empty());
}

/// A server that ignores `shutdown` and `exit` is killed after the grace
/// period, without the UI thread ever waiting for it.
fn stubborn_server_is_killed_on_shutdown() {
    let mut rig = Rig::new(&["--stubborn"]);
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the server to be ready", |rig| rig.lsp.is_active_for(&path));

    let started = Instant::now();
    rig.settings.servers[0].enabled = false;
    rig.configure();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "configure blocked for {:?}",
        started.elapsed()
    );
    assert!(rig.lsp.status().is_empty());
    let lived = started.elapsed() + rig.wait_for_death();
    assert!(
        lived >= Duration::from_millis(1500),
        "killed before the grace period was over ({lived:?})"
    );
    assert!(lived < Duration::from_secs(20), "took {lived:?} to die");
    let log = rig.log();
    assert!(
        log.iter().any(|l| l == "recv shutdown") && log.iter().any(|l| l == "recv exit"),
        "{log:#?}"
    );
    assert!(
        !log.iter().any(|l| l.starts_with("exit ")),
        "the server was supposed to be killed: {log:#?}"
    );
}

/// Dropping the manager (app exit) leaves no process behind, quickly.
fn dropping_the_manager_kills_servers() {
    let mut rig = Rig::new(&["--stubborn"]);
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the server to be ready", |rig| rig.lsp.is_active_for(&path));

    let started = Instant::now();
    let lsp = std::mem::take(&mut rig.lsp);
    drop(lsp);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "drop took {:?}",
        started.elapsed()
    );
    // Dead by the time `drop` returned: the heartbeat never moves again.
    assert!(rig.wait_for_death() < Duration::from_millis(500));

    // A well-behaved server is asked to leave and does.
    let mut rig = Rig::new(&[]);
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the server to be ready", |rig| rig.lsp.is_active_for(&path));
    drop(std::mem::take(&mut rig.lsp));
    rig.wait_for_log("exit 0");
    assert!(rig.log().iter().any(|l| l == "recv shutdown"));
}

/// Write a wrapper script `bin/fake-server` (`.cmd` on Windows, the way npm
/// installs servers) that runs this binary in server mode.
fn write_wrapper(root: &Path) {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("create bin");
    #[cfg(windows)]
    fs::write(
        bin.join("fake-server.cmd"),
        format!("@echo off\r\n\"{}\" {SERVER_FLAG} %*\r\n", this_exe()),
    )
    .expect("write the wrapper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = bin.join("fake-server");
        // Deliberately no `exec`: the server is a grandchild, as it is
        // behind `cmd.exe` on Windows.
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n'{}' {SERVER_FLAG} \"$@\"\nexit $?\n",
                this_exe()
            ),
        )
        .expect("write the wrapper");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod the wrapper");
    }
}

/// A rig whose server is started through the wrapper script, by a command
/// that is relative to the workspace root and has no extension.
fn wrapper_rig(server_args: &[&str]) -> Rig {
    let mut rig = Rig::with_command("bin/fake-server", &[]);
    write_wrapper(rig.root());
    let log = rig.log_path().to_string_lossy().into_owned();
    let mut args = vec!["--log".to_string(), log];
    args.extend(server_args.iter().map(|a| a.to_string()));
    rig.settings.servers[0].args = args;
    rig
}

fn server_behind_a_wrapper_script() {
    let mut rig = wrapper_rig(&[]);
    let path = rig.file("main with space.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the server to be ready", |rig| rig.lsp.is_active_for(&path));
    assert_eq!(rig.lsp.status(), [check_mark("fake-server")]);
    rig.wait_until("diagnostics", |rig| rig.lsp.diagnostics(&path).len() == 1);
    assert_eq!(rig.lsp.diagnostics(&path)[0].start, BUG);
    // The server runs in the workspace root.
    let cwd = rig
        .log()
        .iter()
        .find_map(|l| l.strip_prefix("cwd ").map(PathBuf::from))
        .expect("the server logs its cwd");
    assert_eq!(cwd.canonicalize().ok(), rig.root().canonicalize().ok());

    // A new root shuts it down.
    let elsewhere = tempfile::tempdir().expect("a temp dir");
    rig.lsp.configure(&rig.settings, elsewhere.path());
    assert!(!rig.lsp.is_active_for(&path));
    rig.wait_for_log("exit 0");
}

fn stubborn_server_behind_a_wrapper_is_killed() {
    let mut rig = wrapper_rig(&["--stubborn"]);
    let path = rig.file("main.rs");
    rig.configure();
    rig.lsp.did_open(&path, SOURCE);
    rig.wait_until("the server to be ready", |rig| rig.lsp.is_active_for(&path));
    // Killing the wrapper alone would leave the real server running.
    drop(std::mem::take(&mut rig.lsp));
    assert!(rig.wait_for_death() < Duration::from_millis(500));
}

/// Sanity run against the real thing (see [`REAL_SERVER_SCENARIO`]).
fn real_rust_analyzer() {
    let mut rig = Rig::with_command("rust-analyzer", &[]);
    // rust-analyzer reports canonical paths; use one from the start.
    let root = rig.root().canonicalize().expect("canonical temp dir");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    let text = "fn greet() -> &'static str {\n    \"😀\"\n}\n\nfn main() {\n    let _s = \"😀\"; greet();\n    let _x = ;\n}\n";
    let path = root.join("src").join("main.rs");
    fs::write(&path, text).expect("write main.rs");

    rig.lsp.configure(&rig.settings, &root);
    rig.lsp.did_open(&path, text);
    rig.wait_until("rust-analyzer to be ready", |rig| {
        rig.lsp.is_active_for(&path)
    });
    rig.wait_until("a syntax error", |rig| {
        rig.lsp
            .diagnostics(&path)
            .iter()
            .any(|d| d.severity == Severity::Error)
    });
    let error = rig
        .lsp
        .diagnostics(&path)
        .iter()
        .find(|d| d.severity == Severity::Error)
        .cloned()
        .expect("an error");
    assert_eq!(error.start.line, 6, "{error:?}");

    // The call of `greet` in line 5 starts at char column 18, after an
    // emoji. The answers only become meaningful once the workspace is
    // loaded: ask until then.
    let call = pos(5, 19);
    let mut hover = String::new();
    rig.wait_until("hover", |rig| {
        rig.lsp.request_hover(&path, call);
        std::thread::sleep(Duration::from_millis(200));
        rig.lsp.poll();
        for response in rig.lsp.take_responses(&path) {
            if let LspResponse::Hover(text) = response {
                hover = text;
            }
        }
        hover.contains("fn greet()")
    });
    rig.lsp.request_definition(&path, call);
    assert_eq!(
        rig.response(&path),
        LspResponse::Definition(vec![(path.clone(), pos(0, 3))])
    );
    rig.lsp.request_formatting(&path, 4, true);
    assert!(matches!(rig.response(&path), LspResponse::Formatting(_)));

    let started = Instant::now();
    rig.settings.enabled = false;
    rig.lsp.configure(&rig.settings, &root);
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(rig.lsp.status().is_empty());
}

// ------------------------------------------------------------ fake server

/// A miniature language server, driven by command line flags:
///
/// - `--log FILE`: append one line per received message (and `exit N`).
/// - `--encoding utf-8|utf-16|utf-32`: the position encoding to announce.
/// - `--messy`: write output in tiny flushed pieces, with junk in between.
/// - `--crash-once FILE`: die on the first `didOpen` unless FILE exists.
/// - `--exit-immediately`: print an error and exit before reading anything.
/// - `--stubborn`: ignore `shutdown`, `exit` and a closed stdin; append to
///   `heartbeat` (next to the log) for as long as the process lives.
mod fake_server {
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::fs::OpenOptions;
    use std::io::{BufRead, Write};
    use std::path::PathBuf;

    #[derive(Default)]
    struct Options {
        log: Option<PathBuf>,
        encoding: String,
        messy: bool,
        crash_once: Option<PathBuf>,
        exit_immediately: bool,
        stubborn: bool,
    }

    fn parse(args: &[String]) -> Options {
        let mut options = Options {
            encoding: "utf-16".into(),
            ..Options::default()
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--log" => options.log = args.next().map(PathBuf::from),
                "--encoding" => options.encoding = args.next().cloned().unwrap_or_default(),
                "--messy" => options.messy = true,
                "--crash-once" => options.crash_once = args.next().map(PathBuf::from),
                "--exit-immediately" => options.exit_immediately = true,
                "--stubborn" => options.stubborn = true,
                other => panic!("fake server: unknown argument {other}"),
            }
        }
        options
    }

    struct Server {
        options: Options,
        documents: HashMap<String, String>,
        saves: usize,
    }

    pub fn run(args: &[String]) {
        let options = parse(args);
        if options.exit_immediately {
            eprintln!("error: fake server refuses to start");
            std::process::exit(1);
        }
        let mut server = Server {
            options,
            documents: HashMap::new(),
            saves: 0,
        };
        server.log(&format!(
            "cwd {}",
            std::env::current_dir().unwrap_or_default().display()
        ));
        if server.options.stubborn {
            if let Some(heartbeat) = server
                .options
                .log
                .as_ref()
                .map(|log| log.with_file_name("heartbeat"))
            {
                std::thread::spawn(move || loop {
                    if let Ok(mut file) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&heartbeat)
                    {
                        let _ = file.write_all(b".");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                });
            }
        }
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        while let Some(message) = read_message(&mut input) {
            server.handle(&message);
        }
        if server.options.stubborn {
            // Not even a closed stdin makes this one leave.
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        server.exit(1);
    }

    fn read_message(input: &mut impl BufRead) -> Option<Value> {
        let mut length = None;
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let line = line.trim();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("Content-Length:") {
                length = value.trim().parse::<usize>().ok();
            }
        }
        let mut body = vec![0u8; length?];
        input.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    impl Server {
        fn log(&self, entry: &str) {
            let Some(path) = &self.options.log else {
                return;
            };
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{entry}");
            }
        }

        fn exit(&self, code: i32) -> ! {
            self.log(&format!("exit {code}"));
            std::process::exit(code);
        }

        fn write(&self, bytes: &[u8]) {
            let mut out = std::io::stdout().lock();
            if self.options.messy {
                // Split headers and bodies at awkward places.
                for piece in bytes.chunks(7) {
                    let _ = out.write_all(piece);
                    let _ = out.flush();
                }
            } else {
                let _ = out.write_all(bytes);
                let _ = out.flush();
            }
        }

        fn send(&self, message: Value) {
            let body = message.to_string();
            if self.options.messy {
                // An extra header, and one in lower case.
                self.write(
                    format!("Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{body}", body.len())
                        .as_bytes(),
                );
            } else {
                self.write(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        }

        fn respond(&self, request: &Value, result: Value) {
            self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
        }

        fn notify(&self, method: &str, params: Value) {
            self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
        }

        /// Offset of byte index `index` in `line`, in the announced encoding.
        fn column(&self, line: &str, index: usize) -> usize {
            match self.options.encoding.as_str() {
                "utf-8" => index,
                "utf-32" => line[..index].chars().count(),
                _ => line[..index].encode_utf16().count(),
            }
        }

        /// The range of every "BUG" in `text`.
        fn bugs(&self, text: &str) -> Vec<Value> {
            let mut ranges = Vec::new();
            for (number, line) in text.split('\n').enumerate() {
                for (index, _) in line.match_indices("BUG") {
                    ranges.push(json!({
                        "start": {"line": number, "character": self.column(line, index)},
                        "end": {"line": number, "character": self.column(line, index + 3)},
                    }));
                }
            }
            ranges
        }

        fn publish(&self, uri: &str) {
            let text = self.documents.get(uri).map(String::as_str).unwrap_or("");
            let diagnostics: Vec<Value> = self
                .bugs(text)
                .into_iter()
                .map(|range| json!({"range": range, "severity": 1, "source": "fake", "code": "E1", "message": "found BUG"}))
                .collect();
            self.notify(
                "textDocument/publishDiagnostics",
                json!({"uri": uri, "diagnostics": diagnostics}),
            );
        }

        fn handle(&mut self, message: &Value) {
            let params = &message["params"];
            let uri = params["textDocument"]["uri"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let Some(method) = message["method"].as_str() else {
                // A response to one of our requests.
                match message.get("error") {
                    Some(error) => {
                        self.log(&format!("recv error {} {}", message["id"], error["code"]))
                    }
                    None => self.log(&format!(
                        "recv response {} {}",
                        message["id"], message["result"]
                    )),
                }
                return;
            };
            match method {
                "textDocument/didOpen" => {
                    let document = &params["textDocument"];
                    self.log(&format!(
                        "recv {method} {} v{}",
                        document["languageId"].as_str().unwrap_or("?"),
                        document["version"]
                    ));
                }
                "textDocument/didChange" => self.log(&format!(
                    "recv {method} v{}",
                    params["textDocument"]["version"]
                )),
                "initialize" => self.log(&format!(
                    "recv {method} {}",
                    params["capabilities"]["general"]["positionEncodings"]
                )),
                _ => self.log(&format!("recv {method}")),
            }
            let position = format!(
                "{}:{}",
                params["position"]["line"], params["position"]["character"]
            );
            match method {
                "initialize" => self.respond(
                    message,
                    json!({
                        "capabilities": {
                            "positionEncoding": self.options.encoding,
                            "textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": false}},
                            "completionProvider": {},
                            "hoverProvider": true,
                            "definitionProvider": true,
                            "documentFormattingProvider": true,
                        },
                        "serverInfo": {"name": "fake-lsp-server"},
                    }),
                ),
                "initialized" => {
                    if self.options.messy {
                        // Things a client has to shrug off: a line of log
                        // output on stdout, a header block without a
                        // length, a body that is not JSON, a JSON-RPC batch.
                        self.write(b"fake server: ready\n");
                        self.write(b"X-Nothing: here\r\n\r\n");
                        self.write(b"Content-Length: 9\r\n\r\n{not json");
                        self.write(b"Content-Length: 2\r\n\r\n[]");
                    }
                    self.send(json!({"jsonrpc": "2.0", "id": "cfg", "method": "workspace/configuration",
                        "params": {"items": [{"section": "fake"}, {"section": "other"}]}}));
                    self.send(json!({"jsonrpc": "2.0", "id": "unknown", "method": "fake/unknownRequest", "params": {}}));
                    self.notify("window/logMessage", json!({"type": 3, "message": "fake server initialised"}));
                }
                "textDocument/didOpen" => {
                    if let Some(marker) = &self.options.crash_once {
                        if !marker.exists() {
                            let _ = std::fs::write(marker, "");
                            eprintln!("some earlier output");
                            eprintln!("fake server: crashing on purpose");
                            std::process::exit(3);
                        }
                    }
                    self.documents.insert(uri.clone(), params["textDocument"]["text"].as_str().unwrap_or_default().to_string());
                    self.publish(&uri);
                }
                "textDocument/didChange" => {
                    let text = params["contentChanges"][0]["text"].as_str().unwrap_or_default().to_string();
                    self.documents.insert(uri.clone(), text);
                    self.publish(&uri);
                }
                "textDocument/didClose" => {
                    self.documents.remove(&uri);
                }
                "textDocument/didSave" => {
                    self.saves += 1;
                    if self.saves % 2 == 1 {
                        self.send(json!({"jsonrpc": "2.0", "id": "progress", "method": "window/workDoneProgress/create",
                            "params": {"token": "indexing"}}));
                        self.notify("$/progress", json!({"token": "indexing", "value": {"kind": "begin", "title": "Indexing", "percentage": 0}}));
                        self.notify("$/progress", json!({"token": "indexing", "value": {"kind": "report", "message": "9/20", "percentage": 45}}));
                    } else {
                        self.notify("$/progress", json!({"token": "indexing", "value": {"kind": "end"}}));
                    }
                }
                "textDocument/completion" => {
                    let text = self.documents.get(&uri).cloned().unwrap_or_default();
                    let bug = self.bugs(&text).into_iter().next();
                    self.respond(
                        message,
                        json!({"isIncomplete": false, "items": [
                            {"label": format!("at {position}"), "sortText": "1", "textEdit": {"range": bug, "newText": "FIXED"}},
                            {"label": "zeta", "sortText": "0", "detail": "snippet", "insertText": "zeta($1)$0", "insertTextFormat": 2},
                        ]}),
                    );
                }
                "textDocument/hover" => {
                    self.respond(message, json!({"contents": {"kind": "markdown", "value": format!("**hover** at {position}")}}));
                }
                "textDocument/definition" => {
                    let text = self.documents.get(&uri).cloned().unwrap_or_default();
                    let mut locations: Vec<Value> =
                        self.bugs(&text).into_iter().take(1).map(|range| json!({"uri": uri, "range": range})).collect();
                    // `TARGET` in "😀 TARGET", a file the client has not open.
                    let line = "😀 TARGET";
                    let (start, end) = (self.column(line, 5), self.column(line, 11));
                    locations.push(json!({
                        "uri": uri.replace("main.rs", "other.rs"),
                        "range": {"start": {"line": 0, "character": start}, "end": {"line": 0, "character": end}},
                    }));
                    self.respond(message, json!(locations));
                }
                "textDocument/formatting" => {
                    let text = self.documents.get(&uri).cloned().unwrap_or_default();
                    let mut edits = vec![json!({
                        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                        "newText": "// formatted\n",
                    })];
                    edits.extend(self.bugs(&text).into_iter().map(|range| json!({"range": range, "newText": "FIXED"})));
                    self.respond(message, json!(edits));
                }
                "shutdown" if !self.options.stubborn => self.respond(message, Value::Null),
                "exit" if !self.options.stubborn => self.exit(0),
                _ => {}
            }
        }
    }
}
