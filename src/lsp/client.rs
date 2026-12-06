//! One language server process and the threads that talk to it.
//!
//! [`Connection::spawn`] returns immediately. A launcher thread resolves and
//! starts the executable, then becomes the writer; a reader thread parses
//! stdout into [`Event`]s; a third drains stderr into the log. The UI thread
//! only ever touches two channels, so it can neither block on a full pipe
//! nor on a slow process start.

use super::env;
use super::transport::{self, FrameParser, Incoming};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TryRecvError, TrySendError};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a server gets to exit after `shutdown`/`exit` before it is killed.
pub(crate) const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Messages buffered between the reader thread and the UI. When the UI is
/// not polling (window hidden) the reader blocks, and with it the server:
/// back-pressure instead of unbounded memory.
const EVENT_QUEUE: usize = 256;
/// Longest stderr line kept or logged in one piece.
const MAX_STDERR_LINE: u64 = 16 * 1024;
/// How long the reader waits for the stderr thread to hand over the last
/// line after stdout closed.
const STDERR_TAIL_WAIT: Duration = Duration::from_millis(250);

/// Callback that makes the UI run another frame (and so call `poll`).
#[derive(Clone, Default)]
pub(crate) struct Waker(Arc<RwLock<Option<Box<WakeFn>>>>);

type WakeFn = dyn Fn() + Send + Sync;

impl Waker {
    pub(crate) fn set(&self, wake: impl Fn() + Send + Sync + 'static) {
        *self.0.write() = Some(Box::new(wake));
    }

    pub(crate) fn wake(&self) {
        if let Some(wake) = self.0.read().as_ref() {
            wake();
        }
    }
}

/// What to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LaunchSpec {
    /// Display name, for logs and thread names.
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    /// Workspace root: working directory of the server.
    pub(crate) root: PathBuf,
}

/// Why a server could not be started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpawnError {
    /// The command is not on any search path.
    NotFound,
    /// The OS refused to start it.
    Io(String),
}

/// What the background threads report to the UI thread.
#[derive(Debug)]
pub(crate) enum Event {
    Message(Incoming),
    /// The process never started. Nothing follows.
    SpawnFailed(SpawnError),
    /// The server closed its stdout: it exited or crashed. Nothing follows.
    /// `stderr` is the last thing it printed there, if anything.
    Closed {
        stderr: Option<String>,
    },
}

/// A message for the server.
#[derive(Debug)]
pub(crate) enum Outgoing {
    /// A complete JSON-RPC message.
    Message(Value),
    /// `textDocument/didChange` with the full text. Kept apart so the text
    /// is shared rather than copied, serialised off the UI thread, and so a
    /// change still waiting in the queue can be replaced by a newer one.
    DidChange {
        uri: Arc<str>,
        version: i32,
        text: Arc<str>,
    },
}

#[derive(Serialize)]
struct DidChangeNotification<'a> {
    jsonrpc: &'static str,
    method: &'static str,
    params: DidChangeParams<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DidChangeParams<'a> {
    text_document: VersionedDocument<'a>,
    content_changes: [ContentChange<'a>; 1],
}

#[derive(Serialize)]
struct VersionedDocument<'a> {
    uri: &'a str,
    version: i32,
}

#[derive(Serialize)]
struct ContentChange<'a> {
    text: &'a str,
}

impl Outgoing {
    /// The JSON body to put on the wire.
    pub(crate) fn to_json(&self) -> serde_json::Result<Vec<u8>> {
        match self {
            Outgoing::Message(value) => serde_json::to_vec(value),
            Outgoing::DidChange { uri, version, text } => {
                serde_json::to_vec(&DidChangeNotification {
                    jsonrpc: "2.0",
                    method: "textDocument/didChange",
                    params: DidChangeParams {
                        text_document: VersionedDocument {
                            uri,
                            version: *version,
                        },
                        content_changes: [ContentChange { text }],
                    },
                })
            }
        }
    }
}

/// Handle on the server's OS process, shared by everyone who may need to end
/// it: the UI thread, the launcher and the shutdown thread.
pub(crate) struct Process {
    state: Mutex<ProcessState>,
}

enum ProcessState {
    /// The launcher has not started the process yet.
    Launching,
    Running(Child),
    /// Exited, killed, or never started.
    Finished,
}

impl Process {
    fn new(state: ProcessState) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
        })
    }

    /// Hand over the started child. If the process was killed while still
    /// launching, the child is killed right away and `false` is returned.
    fn adopt(&self, child: Child) -> bool {
        let mut state = self.state.lock();
        if matches!(*state, ProcessState::Launching) {
            *state = ProcessState::Running(child);
            true
        } else {
            drop(state);
            kill_tree(child);
            false
        }
    }

    /// Whether the process is gone (or will never exist).
    pub(crate) fn has_exited(&self) -> bool {
        let mut state = self.state.lock();
        match &mut *state {
            ProcessState::Launching => false,
            ProcessState::Finished => true,
            ProcessState::Running(child) => {
                // An error means the process cannot be waited for: gone.
                let exited = !matches!(child.try_wait(), Ok(None));
                if exited {
                    *state = ProcessState::Finished;
                }
                exited
            }
        }
    }

    /// Whether a started process is still running (so: worth waiting for).
    pub(crate) fn is_running(&self) -> bool {
        !self.has_exited() && matches!(*self.state.lock(), ProcessState::Running(_))
    }

    /// Kill the process now (if it is still launching: as soon as it starts).
    pub(crate) fn kill(&self) {
        let state = std::mem::replace(&mut *self.state.lock(), ProcessState::Finished);
        if let ProcessState::Running(child) = state {
            kill_tree(child);
        }
    }
}

/// Kill and reap `child` together with everything it started. A server is
/// often not the process we spawned but a child of it: npm installs servers
/// behind `.cmd` shims, others hide behind wrapper scripts, and servers
/// start helpers of their own.
fn kill_tree(mut child: Child) {
    if matches!(child.try_wait(), Ok(None)) {
        let pid = child.id().to_string();
        // Windows: `taskkill /T` walks the process tree. Unix: the server
        // leads its own process group (see `launch`), which is signalled as
        // a whole by negating its id.
        #[cfg(windows)]
        let (program, args) = (
            "taskkill",
            ["/T".to_string(), "/F".into(), "/PID".into(), pid],
        );
        #[cfg(not(windows))]
        let (program, args) = (
            "kill",
            ["-KILL".to_string(), "--".into(), format!("-{pid}")],
        );
        let _ = crate::util::command(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The UI thread's end of a server: a queue in, a queue out.
pub(crate) struct Connection {
    outgoing: Sender<Outgoing>,
    events: Receiver<Event>,
    process: Arc<Process>,
}

impl Connection {
    /// Start the server described by `spec` in the background. Messages may
    /// be queued immediately; they are written once the process is up.
    pub(crate) fn spawn(spec: LaunchSpec, waker: Waker) -> Connection {
        let (outgoing, outgoing_rx) = unbounded();
        let (events_tx, events) = bounded(EVENT_QUEUE);
        let process = Process::new(ProcessState::Launching);
        let launcher = {
            let process = Arc::clone(&process);
            let events_tx = events_tx.clone();
            let waker = waker.clone();
            move || launch(spec, &process, outgoing_rx, events_tx, waker)
        };
        if let Err(e) = std::thread::Builder::new()
            .name("lsp-writer".into())
            .spawn(launcher)
        {
            process.kill();
            // The queue is empty, so this cannot block.
            let _ = events_tx.send(Event::SpawnFailed(SpawnError::Io(e.to_string())));
            waker.wake();
        }
        Connection {
            outgoing,
            events,
            process,
        }
    }

    /// Queue a message. Never blocks; messages for a dead server are dropped.
    pub(crate) fn send(&self, message: Outgoing) {
        let _ = self.outgoing.send(message);
    }

    /// The next event, if one is waiting. Should the background threads
    /// ever vanish without a final event, that is reported as the server
    /// having closed the connection.
    pub(crate) fn try_recv(&self) -> Option<Event> {
        match self.events.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Event::Closed { stderr: None }),
        }
    }

    /// End the session in the background: `shutdown` (if `shutdown_id` is
    /// given, i.e. the server is initialised), then `exit`, then a kill if
    /// the process is still around after [`SHUTDOWN_GRACE`]. The returned
    /// handle lets the caller kill it sooner.
    pub(crate) fn close(self, shutdown_id: Option<i64>) -> Arc<Process> {
        let Connection {
            outgoing,
            events,
            process,
        } = self;
        if process.has_exited() {
            return process;
        }
        let closer = {
            let process = Arc::clone(&process);
            move || {
                let deadline = Instant::now() + SHUTDOWN_GRACE;
                if let Some(id) = shutdown_id {
                    send_shutdown(&outgoing, id);
                    await_response(&events, id, deadline);
                }
                send_exit(&outgoing);
                // Closing the queues ends the writer (after it has written
                // what is queued; that closes the server's stdin) and the
                // reader.
                drop((outgoing, events));
                while process.is_running() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                process.kill();
            }
        };
        if std::thread::Builder::new()
            .name("lsp-shutdown".into())
            .spawn(closer)
            .is_err()
        {
            process.kill();
        }
        process
    }

    /// Like [`Connection::close`], but only queues the farewell messages and
    /// leaves waiting and killing to the caller.
    pub(crate) fn close_now(self, shutdown_id: Option<i64>) -> Arc<Process> {
        if let Some(id) = shutdown_id {
            send_shutdown(&self.outgoing, id);
        }
        send_exit(&self.outgoing);
        self.process
    }
}

fn send_shutdown(outgoing: &Sender<Outgoing>, id: i64) {
    let _ = outgoing.send(Outgoing::Message(transport::request(
        id,
        "shutdown",
        Value::Null,
    )));
}

fn send_exit(outgoing: &Sender<Outgoing>) {
    let _ = outgoing.send(Outgoing::Message(transport::notification(
        "exit",
        Value::Null,
    )));
}

/// Wait until the response to request `id` arrives, the connection ends, or
/// `deadline` passes.
fn await_response(events: &Receiver<Event>, id: i64, deadline: Instant) {
    loop {
        match events.recv_deadline(deadline) {
            Ok(Event::Message(Incoming::Response { id: answered, .. })) if answered == id => return,
            Ok(Event::Message(_)) => {}
            Ok(Event::SpawnFailed(_) | Event::Closed { .. }) | Err(_) => return,
        }
    }
}

/// Body of the launcher thread: start the process, then serve as its writer.
fn launch(
    spec: LaunchSpec,
    process: &Arc<Process>,
    outgoing: Receiver<Outgoing>,
    events: Sender<Event>,
    waker: Waker,
) {
    let fail = |error: SpawnError| {
        process.kill();
        let _ = events.send(Event::SpawnFailed(error));
        waker.wake();
    };
    let Some(resolved) = env::resolve(&spec.command, &spec.root) else {
        return fail(SpawnError::NotFound);
    };
    // Note for Windows: when the resolved program is a `.cmd`/`.bat` script
    // (every npm-installed server is one), the standard library itself runs
    // it as `cmd.exe /d /c "<script> <args>"` with the quoting cmd expects.
    // That only works with the full path including the extension, which is
    // what `resolve` returns.
    let mut command = crate::util::command(&resolved.program);
    command
        .args(&spec.args)
        .env("PATH", &resolved.search_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if spec.root.is_dir() {
        command.current_dir(working_dir(&spec.root));
    }
    #[cfg(unix)]
    {
        // Its own process group, so that the whole group can be killed.
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return fail(SpawnError::Io(e.to_string())),
    };
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_tree(child);
        return fail(SpawnError::Io(
            "the server's stdio could not be captured".into(),
        ));
    };
    if !process.adopt(child) {
        return;
    }
    log::info!(
        "started language server {} ({})",
        spec.name,
        resolved.program.display()
    );

    let (tail_tx, tail_rx) = bounded(1);
    let name = spec.name.clone();
    let stderr_thread = std::thread::Builder::new()
        .name("lsp-stderr".into())
        .spawn(move || {
            let _ = tail_tx.send(drain_stderr(&name, stderr));
        });
    let reader = {
        let process = Arc::clone(process);
        move || {
            if read_messages(stdout, &events, &waker) {
                // Give stderr a moment to deliver the server's last words.
                let stderr = match stderr_thread {
                    Ok(_) => tail_rx.recv_timeout(STDERR_TAIL_WAIT).ok().flatten(),
                    Err(_) => None,
                };
                // Reap the process if it is already gone.
                let _reaped = process.has_exited();
                let _ = events.send(Event::Closed { stderr });
                waker.wake();
            }
        }
    };
    if std::thread::Builder::new()
        .name("lsp-reader".into())
        .spawn(reader)
        .is_err()
    {
        // Without a reader the server is useless. Nobody holds the event
        // sender any more, which the UI sees as a closed connection.
        process.kill();
        return;
    }
    write_messages(stdin, &outgoing);
}

/// `cmd.exe` refuses a verbatim (`\\?\C:\…`) working directory, which is the
/// form `canonicalize` produces; hand it the plain spelling.
#[cfg(windows)]
fn working_dir(root: &std::path::Path) -> PathBuf {
    match root.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => PathBuf::from(plain),
        _ => root.to_path_buf(),
    }
}

#[cfg(not(windows))]
fn working_dir(root: &std::path::Path) -> PathBuf {
    root.to_path_buf()
}

/// Parse the server's stdout into events until it closes. Returns `false`
/// if the receiving side went away first (then nobody wants a final event).
fn read_messages(mut stdout: impl Read, events: &Sender<Event>, waker: &Waker) -> bool {
    let mut parser = FrameParser::default();
    let mut frames = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match stdout.read(&mut chunk) {
            Ok(0) => return true,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
        };
        parser.push(&chunk[..n], &mut frames);
        let mut delivered = false;
        for frame in frames.drain(..) {
            let body = match frame {
                Ok(body) => body,
                Err(e) => {
                    log::warn!("language server sent a malformed message: {e}");
                    continue;
                }
            };
            let message = match serde_json::from_slice::<Value>(&body) {
                Ok(value) => Incoming::from_value(value),
                Err(e) => {
                    log::warn!("language server sent invalid JSON: {e}");
                    continue;
                }
            };
            let Some(message) = message else {
                log::debug!("ignoring a message that is not JSON-RPC");
                continue;
            };
            let event = match events.try_send(Event::Message(message)) {
                Ok(()) => None,
                Err(TrySendError::Full(event)) => Some(event),
                Err(TrySendError::Disconnected(_)) => return false,
            };
            if let Some(event) = event {
                // The UI is behind: make sure it runs, then wait for room.
                waker.wake();
                if events.send(event).is_err() {
                    return false;
                }
            }
            delivered = true;
        }
        if delivered {
            waker.wake();
        }
    }
}

/// Log everything the server prints to stderr; returns its last line.
fn drain_stderr(name: &str, stderr: impl Read) -> Option<String> {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    let mut last = None;
    loop {
        line.clear();
        // Bounded, so a server that never prints a newline cannot eat memory.
        match reader
            .by_ref()
            .take(MAX_STDERR_LINE)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => return last,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if !text.is_empty() {
                    log::debug!("[{name}] {text}");
                    last = Some(text.to_string());
                }
            }
        }
    }
}

/// Write queued messages to the server's stdin until the queue is closed or
/// the pipe breaks. Dropping `stdin` on return tells the server we are gone.
fn write_messages(stdin: impl Write, outgoing: &Receiver<Outgoing>) {
    let mut writer = BufWriter::with_capacity(64 * 1024, stdin);
    let mut queue: VecDeque<Outgoing> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match outgoing.recv() {
                Ok(message) => queue.push_back(message),
                Err(_) => break,
            }
        }
        for message in outgoing.try_iter() {
            enqueue(&mut queue, message);
        }
        let Some(message) = queue.pop_front() else {
            continue;
        };
        let written = match message.to_json() {
            Ok(body) => transport::write_frame(&mut writer, &body),
            Err(e) => {
                log::warn!("could not serialise a message for the language server: {e}");
                Ok(())
            }
        };
        // Flush once nothing else is waiting to go out.
        let flushed = if queue.is_empty() && outgoing.is_empty() {
            writer.flush()
        } else {
            Ok(())
        };
        if written.and(flushed).is_err() {
            return;
        }
    }
    let _ = writer.flush();
}

/// Append `message`; a full-text change directly behind a not yet written
/// change of the same document replaces it (the older text is moot).
fn enqueue(queue: &mut VecDeque<Outgoing>, message: Outgoing) {
    if let (Some(Outgoing::DidChange { uri: queued, .. }), Outgoing::DidChange { uri, .. }) =
        (queue.back(), &message)
    {
        if queued == uri {
            queue.pop_back();
        }
    }
    queue.push_back(message);
}

/// The server's end of an in-memory [`Connection`], for tests.
#[cfg(test)]
pub(crate) struct Peer {
    /// What the client sent.
    pub(crate) outgoing: Receiver<Outgoing>,
    /// Feed events to the client.
    pub(crate) events: Sender<Event>,
}

#[cfg(test)]
impl Connection {
    /// A connection without a process: the test plays the server.
    pub(crate) fn in_memory() -> (Connection, Peer) {
        let (outgoing, outgoing_rx) = unbounded();
        let (events_tx, events) = bounded(EVENT_QUEUE);
        let connection = Connection {
            outgoing,
            events,
            process: Process::new(ProcessState::Finished),
        };
        (
            connection,
            Peer {
                outgoing: outgoing_rx,
                events: events_tx,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn change(uri: &str, version: i32, text: &str) -> Outgoing {
        Outgoing::DidChange {
            uri: uri.into(),
            version,
            text: text.into(),
        }
    }

    /// Split a written stream back into JSON messages.
    fn decode(stream: &[u8]) -> Vec<Value> {
        let mut frames = Vec::new();
        FrameParser::default().push(stream, &mut frames);
        frames
            .into_iter()
            .map(|f| serde_json::from_slice(&f.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn did_change_serialises_like_the_protocol_says() {
        let body = change("file:///a.rs", 7, "fn main() {}\n\"😀\"")
            .to_json()
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            value,
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": "file:///a.rs", "version": 7},
                    "contentChanges": [{"text": "fn main() {}\n\"😀\""}],
                }
            })
        );
        // And the typed protocol struct agrees.
        let typed: lsp_types::DidChangeTextDocumentParams =
            serde_json::from_value(value["params"].clone()).unwrap();
        assert_eq!(typed.text_document.version, 7);
        assert!(typed.content_changes[0].range.is_none());
    }

    #[test]
    fn writer_frames_messages_and_coalesces_adjacent_changes() {
        let (tx, rx) = unbounded();
        for message in [
            change("file:///a", 1, "one"),
            change("file:///a", 2, "two"),
            change("file:///b", 1, "other"),
            change("file:///a", 3, "three"),
            Outgoing::Message(json!({"jsonrpc": "2.0", "id": 1, "method": "x"})),
            change("file:///a", 4, "four"),
            change("file:///a", 5, "five"),
        ] {
            tx.send(message).unwrap();
        }
        drop(tx);
        let mut written = Vec::new();
        write_messages(&mut written, &rx);
        let summary: Vec<String> = decode(&written)
            .iter()
            .map(
                |m| match m["params"]["contentChanges"][0]["text"].as_str() {
                    Some(text) => format!(
                        "{} v{} {text}",
                        m["params"]["textDocument"]["uri"], m["params"]["textDocument"]["version"]
                    ),
                    None => m["method"].to_string(),
                },
            )
            .collect();
        assert_eq!(
            summary,
            [
                "\"file:///a\" v2 two",
                "\"file:///b\" v1 other",
                "\"file:///a\" v3 three",
                "\"x\"",
                "\"file:///a\" v5 five",
            ]
        );
    }

    #[test]
    fn writer_stops_on_a_broken_pipe() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (tx, rx) = unbounded();
        tx.send(change("file:///a", 1, "x")).unwrap();
        // Returns although the sender is still alive.
        write_messages(Broken, &rx);
        drop(tx);
    }

    #[test]
    fn reader_skips_bad_messages_and_reports_the_rest() {
        let mut stream = Vec::new();
        stream.extend(transport::encode_frame(
            br#"{"jsonrpc":"2.0","method":"a"}"#,
        ));
        stream.extend(transport::encode_frame(b"{ this is not json"));
        stream.extend(b"Content-Type: nothing\r\n\r\n");
        stream.extend(transport::encode_frame(b"[1, 2, 3]"));
        stream.extend(transport::encode_frame(
            br#"{"jsonrpc":"2.0","id":5,"result":true}"#,
        ));
        let (tx, rx) = bounded(EVENT_QUEUE);
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let waker = Waker::default();
        let counter = Arc::clone(&woken);
        waker.set(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        assert!(read_messages(&stream[..], &tx, &waker));
        let got: Vec<Incoming> = rx
            .try_iter()
            .map(|e| match e {
                Event::Message(m) => m,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            got,
            vec![
                Incoming::Notification {
                    method: "a".into(),
                    params: Value::Null
                },
                Incoming::Response {
                    id: 5,
                    result: Ok(json!(true))
                },
            ]
        );
        assert!(woken.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    }

    #[test]
    fn reader_applies_back_pressure_and_stops_when_unwanted() {
        let mut stream = Vec::new();
        for i in 0..EVENT_QUEUE + 10 {
            stream.extend(transport::encode_frame(
                format!(r#"{{"jsonrpc":"2.0","method":"n{i}"}}"#).as_bytes(),
            ));
        }
        let (tx, rx) = bounded(EVENT_QUEUE);
        let reader = std::thread::spawn(move || read_messages(&stream[..], &tx, &Waker::default()));
        // The reader fills the queue and blocks; draining lets it finish.
        let mut seen = 0;
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(10)) {
            assert!(matches!(
                event,
                Event::Message(Incoming::Notification { .. })
            ));
            seen += 1;
        }
        assert_eq!(seen, EVENT_QUEUE + 10);
        assert!(reader.join().unwrap());

        // A dropped receiver ends the reader early.
        let (tx, rx) = bounded(1);
        drop(rx);
        let stream = transport::encode_frame(br#"{"jsonrpc":"2.0","method":"a"}"#);
        assert!(!read_messages(&stream[..], &tx, &Waker::default()));
    }

    #[test]
    fn stderr_is_drained_and_the_last_line_kept() {
        assert_eq!(
            drain_stderr("t", &b"first\n\n  second line  \r\n\n"[..]),
            Some("second line".into())
        );
        assert_eq!(
            drain_stderr("t", &b"no newline"[..]),
            Some("no newline".into())
        );
        assert_eq!(
            drain_stderr("t", &b"bad \xFF utf8\n"[..]),
            Some("bad \u{FFFD} utf8".into())
        );
        assert_eq!(drain_stderr("t", &b""[..]), None);
        // An endless line is cut into pieces instead of buffered whole.
        let long = vec![b'x'; MAX_STDERR_LINE as usize * 2 + 5];
        assert_eq!(drain_stderr("t", &long[..]), Some("xxxxx".into()));
    }

    #[test]
    fn in_memory_connection_closes_gracefully() {
        let (connection, peer) = Connection::in_memory();
        connection.send(Outgoing::Message(json!({"hello": 1})));
        assert!(matches!(peer.outgoing.try_recv(), Ok(Outgoing::Message(_))));
        peer.events.send(Event::Closed { stderr: None }).unwrap();
        assert!(matches!(connection.try_recv(), Some(Event::Closed { .. })));
        assert!(connection.try_recv().is_none());
        // A vanished peer counts as a closed connection.
        drop(peer);
        assert!(matches!(
            connection.try_recv(),
            Some(Event::Closed { stderr: None })
        ));
        // No process behind it: closing is immediate.
        assert!(connection.close(Some(9)).has_exited());
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_working_dirs_are_simplified() {
        use std::path::Path;
        assert_eq!(
            working_dir(Path::new(r"\\?\C:\work\proj")),
            PathBuf::from(r"C:\work\proj")
        );
        assert_eq!(
            working_dir(Path::new(r"C:\work\proj")),
            PathBuf::from(r"C:\work\proj")
        );
        assert_eq!(
            working_dir(Path::new(r"\\?\UNC\srv\share")),
            PathBuf::from(r"\\?\UNC\srv\share")
        );
    }
}
