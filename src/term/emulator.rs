//! Terminal emulation core: the alacritty event listener, state shared between
//! the PTY reader thread and the UI, and the reader loop that feeds PTY output
//! through the VT parser, the shell-integration scanner and the dev-server
//! detector.

use super::blocks::BlockTracker;
use super::colors::{lookup, Palette};
use super::links::DevServerDetector;
use super::pty::PtyWriter;
use crate::shell::{OscScanner, ShellEvent};
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::ClipboardType;
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// The terminal model used by the pane.
pub type Term = alacritty_terminal::Term<Listener>;

/// Grid size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Events that need the UI thread.
pub enum UiEvent {
    /// OSC 52 copy.
    ClipboardStore(String),
    Bell,
    /// A local dev-server URL appeared in the output.
    DevServer(String),
    /// Desktop notification (OSC 9 / OSC 777) from a program.
    Notify { title: Option<String>, body: String },
}

/// Minimum interval between repaint requests from the reader thread.
const REPAINT_INTERVAL: Duration = Duration::from_millis(8);

/// State shared between the reader thread, the terminal listener and the UI.
pub struct Shared {
    /// OSC 0/2 title (`None` = reset).
    pub title: Mutex<Option<String>>,
    /// Last OSC 7 working directory.
    pub osc_cwd: Mutex<Option<PathBuf>>,
    pub ui_events: Mutex<Vec<UiEvent>>,
    /// Requests answered by the reader thread right after parsing (they need
    /// the terminal, which is locked while the listener runs).
    deferred: Mutex<Vec<Event>>,
    /// Palette used to answer color queries (OSC 4/10/11/12).
    pub palette: RwLock<Palette>,
    /// Text area size used to answer CSI 14 t.
    pub window_size: Mutex<WindowSize>,
    /// Bumped whenever new output was processed.
    pub generation: AtomicU64,
    /// Exit status of finished command blocks, by block id.
    pub block_status: Mutex<HashMap<u32, Option<i32>>>,
    /// The pane is closing: the reader only drains output.
    pub closed: AtomicBool,
    /// The terminal requested exit.
    pub exit_requested: AtomicBool,
    /// Input channel of the PTY (replies to queries go here).
    pub writer: PtyWriter,
    last_repaint: Mutex<Option<Instant>>,
}

impl Shared {
    pub fn new(palette: Palette, writer: PtyWriter) -> Self {
        Shared {
            writer,
            title: Mutex::new(None),
            osc_cwd: Mutex::new(None),
            ui_events: Mutex::new(Vec::new()),
            deferred: Mutex::new(Vec::new()),
            palette: RwLock::new(palette),
            window_size: Mutex::new(WindowSize { num_lines: 24, num_cols: 80, cell_width: 8, cell_height: 16 }),
            generation: AtomicU64::new(0),
            block_status: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            exit_requested: AtomicBool::new(false),
            last_repaint: Mutex::new(None),
        }
    }

    /// Ask egui for a repaint, at most once per [`REPAINT_INTERVAL`].
    pub fn request_repaint(&self, ctx: &egui::Context) {
        let now = Instant::now();
        let mut last = self.last_repaint.lock();
        match *last {
            Some(t) if now.duration_since(t) < REPAINT_INTERVAL => {
                ctx.request_repaint_after(REPAINT_INTERVAL - now.duration_since(t));
            }
            _ => {
                *last = Some(now);
                ctx.request_repaint();
            }
        }
    }
}

/// alacritty event listener. Runs inside `Term` calls (usually on the reader
/// thread with the terminal locked), so it must never block or call egui.
pub struct Listener {
    shared: Arc<Shared>,
}

impl Listener {
    pub fn new(shared: Arc<Shared>) -> Self {
        Listener { shared }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => self.shared.writer.write(text.into_bytes()),
            Event::Title(title) => *self.shared.title.lock() = Some(title),
            Event::ResetTitle => *self.shared.title.lock() = None,
            Event::ClipboardStore(ClipboardType::Clipboard, text) => {
                self.shared.ui_events.lock().push(UiEvent::ClipboardStore(text));
            }
            // OSC 52 reads are refused: any program or remote host could
            // otherwise silently read the clipboard. Writes are still applied.
            // The primary selection has no portable equivalent; ignore it.
            Event::ClipboardLoad(..) | Event::ClipboardStore(ClipboardType::Selection, _) => {}
            Event::Bell => self.shared.ui_events.lock().push(UiEvent::Bell),
            ev @ (Event::ColorRequest(..) | Event::TextAreaSizeRequest(_)) => self.shared.deferred.lock().push(ev),
            Event::Exit | Event::ChildExit(_) => self.shared.exit_requested.store(true, Ordering::SeqCst),
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {}
        }
    }
}

/// Parser state owned by the reader thread (the UI only locks it briefly to
/// end an expired synchronized update). Lock order: `Engine`, then `Term`.
pub struct Engine {
    pub processor: Processor<StdSyncHandler>,
    scanner: OscScanner,
    blocks: BlockTracker,
    dev: DevServerDetector,
}

impl Default for Engine {
    fn default() -> Self {
        Engine {
            processor: Processor::new(),
            scanner: OscScanner::new(),
            blocks: BlockTracker::new(),
            dev: DevServerDetector::new(),
        }
    }
}

impl Engine {
    /// Parse one chunk of PTY output into `term`.
    ///
    /// The chunk is split after every OSC terminator (BEL / ESC \) so shell
    /// integration events are handled with the terminal in exactly the state
    /// it had when the sequence arrived (needed to mark prompt positions).
    pub fn process(&mut self, term: &mut Term, shared: &Shared, bytes: &[u8]) {
        let mut start = 0;
        for i in 0..bytes.len() {
            let b = bytes[i];
            let terminator = b == 0x07 || (b == b'\\' && i > 0 && bytes[i - 1] == 0x1b);
            if terminator {
                self.segment(term, shared, &bytes[start..=i]);
                start = i + 1;
            }
        }
        if start < bytes.len() {
            self.segment(term, shared, &bytes[start..]);
        }
        self.blocks.flush(term);
        answer_deferred(term, shared);
    }

    fn segment(&mut self, term: &mut Term, shared: &Shared, seg: &[u8]) {
        self.processor.advance(term, seg);
        for ev in self.scanner.feed(seg) {
            match &ev {
                ShellEvent::Cwd(p) => *shared.osc_cwd.lock() = Some(p.clone()),
                ShellEvent::Notify { title, body } => {
                    shared.ui_events.lock().push(UiEvent::Notify { title: title.clone(), body: body.clone() })
                }
                ShellEvent::CommandFinished { .. } => {
                    self.blocks.on_event(&ev, term);
                    self.sync_statuses(shared);
                }
                _ => self.blocks.on_event(&ev, term),
            }
        }
    }

    /// Mirror the tracker's statuses into the UI-visible map.
    fn sync_statuses(&self, shared: &Shared) {
        let mut map = shared.block_status.lock();
        if let Some((id, status)) = self.blocks.latest() {
            map.insert(id, status);
        }
        if map.len() > self.blocks.finished_count() {
            map.retain(|id, _| self.blocks.status(*id).is_some());
        }
    }

    /// Detect dev-server URLs in a chunk (no terminal lock needed).
    pub fn detect_dev_servers(&mut self, bytes: &[u8]) -> Vec<String> {
        self.dev.feed(bytes)
    }
}

/// Answer color / size queries collected by the listener during parsing.
fn answer_deferred(term: &Term, shared: &Shared) {
    let pending: Vec<Event> = std::mem::take(&mut *shared.deferred.lock());
    if pending.is_empty() {
        return;
    }
    for ev in pending {
        match ev {
            Event::ColorRequest(index, fmt) => {
                let rgb = lookup(index, term.colors(), &shared.palette.read());
                shared.writer.write(fmt(rgb).into_bytes());
            }
            Event::TextAreaSizeRequest(fmt) => {
                let size = *shared.window_size.lock();
                shared.writer.write(fmt(size).into_bytes());
            }
            _ => {}
        }
    }
}

/// Start the PTY reader thread. It holds only a weak reference to the
/// terminal, so a closed pane frees its grid even if the OS keeps the PTY
/// open; it keeps draining output until EOF so ConPTY never blocks on close.
pub fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    term: Weak<FairMutex<Term>>,
    engine: Arc<Mutex<Engine>>,
    shared: Arc<Shared>,
    egui_ctx: egui::Context,
) -> std::io::Result<()> {
    std::thread::Builder::new().name("psst-pty-read".into()).spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            if shared.closed.load(Ordering::Relaxed) {
                continue;
            }
            let Some(term) = term.upgrade() else { continue };
            let bytes = &buf[..n];
            let urls = {
                let mut eng = engine.lock();
                {
                    let mut t = term.lock();
                    eng.process(&mut t, &shared, bytes);
                }
                eng.detect_dev_servers(bytes)
            };
            drop(term);
            if !urls.is_empty() {
                shared.ui_events.lock().extend(urls.into_iter().map(UiEvent::DevServer));
            }
            shared.generation.fetch_add(1, Ordering::Relaxed);
            shared.request_repaint(&egui_ctx);
        }
        egui_ctx.request_repaint();
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::pty::PtyInput;
    use crate::theme::Theme;

    fn listener() -> (Listener, Arc<Shared>, crossbeam_channel::Receiver<PtyInput>) {
        let (writer, input) = PtyWriter::for_tests();
        let shared = Arc::new(Shared::new(Palette::from_theme(&Theme::oled()), writer));
        (Listener::new(shared.clone()), shared, input)
    }

    #[test]
    fn osc52_read_is_refused_without_reply() {
        let (listener, shared, input) = listener();
        let reply: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(|s: &str| format!("\x1b]52;c;{s}\x07"));
        listener.send_event(Event::ClipboardLoad(ClipboardType::Clipboard, reply));
        assert!(shared.ui_events.lock().is_empty(), "clipboard read must not reach the UI");
        assert!(input.try_recv().is_err(), "nothing may be written back to the program");
    }

    #[test]
    fn osc52_write_is_still_applied() {
        let (listener, shared, _input) = listener();
        listener.send_event(Event::ClipboardStore(ClipboardType::Clipboard, "hi".into()));
        let events = shared.ui_events.lock();
        assert!(matches!(events.as_slice(), [UiEvent::ClipboardStore(t)] if t == "hi"));
    }
}
