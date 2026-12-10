//! PTY process management: spawning via portable-pty, a writer thread (so the
//! UI never blocks on a full PTY input buffer), a waiter thread for exit
//! detection, and non-blocking shutdown.

use crate::shell::LaunchSpec;
use anyhow::Context as _;
use crossbeam_channel::{Receiver, Sender};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Messages for the writer thread.
#[derive(Debug)]
pub enum PtyInput {
    Data(Vec<u8>),
    /// Stop writing and close the PTY input.
    Close,
}

/// Cloneable, non-blocking handle for writing to the PTY.
#[derive(Clone, Debug)]
pub struct PtyWriter(Sender<PtyInput>);

impl PtyWriter {
    /// Queue bytes for the PTY. Never blocks; silently dropped after exit.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            let _ = self.0.send(PtyInput::Data(bytes));
        }
    }
}

#[cfg(test)]
impl PtyWriter {
    /// A writer whose bytes can be read from the returned receiver.
    pub(crate) fn for_tests() -> (Self, Receiver<PtyInput>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        (PtyWriter(tx), rx)
    }
}

/// A running child process attached to a PTY.
pub struct PtyProcess {
    master: Option<Box<dyn MasterPty + Send>>,
    writer: PtyWriter,
    killer: Option<Box<dyn ChildKiller + Send + Sync>>,
    pid: Option<u32>,
    exited: Arc<AtomicBool>,
}

/// Size helper.
pub fn pty_size(cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) -> PtySize {
    PtySize { rows: rows.max(1), cols: cols.max(2), pixel_width, pixel_height }
}

/// Build the portable-pty command for a launch spec.
pub fn command_for(spec: &LaunchSpec) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    // Advertise capabilities unless the shell module already decided.
    let has = |key: &str| spec.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(key));
    if !has("TERM") {
        cmd.env("TERM", "xterm-256color");
    }
    if !has("COLORTERM") {
        cmd.env("COLORTERM", "truecolor");
    }
    if !has("TERM_PROGRAM") {
        cmd.env("TERM_PROGRAM", "psst");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    }
    let cwd = spec
        .cwd
        .clone()
        .filter(|c| c.is_dir())
        .or_else(dirs::home_dir)
        .filter(|c| c.is_dir());
    if let Some(cwd) = cwd {
        cmd.cwd(cwd);
    }
    cmd
}

impl PtyProcess {
    /// Spawn `spec` in a new PTY. Returns the process handle and the PTY
    /// output reader (to be drained on a dedicated thread). `on_exit` runs on
    /// the waiter thread once the child exited.
    pub fn spawn(
        spec: &LaunchSpec,
        size: PtySize,
        on_exit: impl FnOnce() + Send + 'static,
    ) -> anyhow::Result<(Self, Box<dyn Read + Send>)> {
        let system = portable_pty::native_pty_system();
        let pair = system.openpty(size).context("opening a pseudo terminal")?;
        let cmd = command_for(spec);
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("spawning {}", spec.program.display()))?;
        // The slave end must be closed in this process, otherwise the reader
        // never sees EOF when the child exits.
        drop(pair.slave);
        let pid = child.process_id();
        let killer = child.clone_killer();
        let reader = pair.master.try_clone_reader().context("cloning the PTY reader")?;
        let raw_writer = pair.master.take_writer().context("taking the PTY writer")?;

        let (tx, rx) = crossbeam_channel::unbounded();
        std::thread::Builder::new()
            .name("psst-pty-writer".into())
            .spawn(move || writer_loop(raw_writer, rx))
            .context("starting the PTY writer thread")?;

        let exited = Arc::new(AtomicBool::new(false));
        let exited2 = exited.clone();
        let waiter = std::thread::Builder::new().name("psst-pty-wait".into()).spawn(move || {
            let status = child.wait();
            log::debug!("terminal child exited: {status:?}");
            exited2.store(true, Ordering::SeqCst);
            on_exit();
        });
        let mut proc = PtyProcess {
            master: Some(pair.master),
            writer: PtyWriter(tx),
            killer: Some(killer),
            pid,
            exited,
        };
        if let Err(e) = waiter {
            proc.shutdown();
            return Err(anyhow::Error::new(e).context("starting the PTY waiter thread"));
        }
        Ok((proc, reader))
    }

    pub fn writer(&self) -> PtyWriter {
        self.writer.clone()
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn is_exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    /// Resize the PTY (cheap ioctl / ResizePseudoConsole).
    pub fn resize(&self, size: PtySize) {
        if let Some(m) = &self.master {
            if let Err(e) = m.resize(size) {
                log::debug!("pty resize failed: {e}");
            }
        }
    }

    /// Unix: is a foreground job (other than the shell) running on the PTY?
    /// `None` when it can't be determined (Windows, or after shutdown).
    pub fn foreground_job_running(&self) -> Option<bool> {
        #[cfg(unix)]
        {
            let leader = self.master.as_ref()?.process_group_leader()?;
            let pid = self.pid?;
            Some(leader as i64 != pid as i64)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Terminate the child and release the PTY without blocking the caller.
    /// Idempotent.
    pub fn shutdown(&mut self) {
        let _ = self.writer.0.send(PtyInput::Close);
        let killer = self.killer.take();
        let master = self.master.take();
        if killer.is_none() && master.is_none() {
            return;
        }
        let exited = self.exited.clone();
        let pid = self.pid;
        let spawned = std::thread::Builder::new().name("psst-pty-close".into()).spawn(move || {
            close_child(killer, master, &exited, pid);
        });
        if let Err(e) = spawned {
            log::warn!("could not start PTY close thread: {e}");
        }
    }
}

impl Drop for PtyProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Runs on a background thread: kill the child, close the PTY (ConPTY's
/// ClosePseudoConsole may block until output is drained) and, on Unix, escalate
/// to SIGKILL if the shell ignored SIGHUP.
fn close_child(
    killer: Option<Box<dyn ChildKiller + Send + Sync>>,
    master: Option<Box<dyn MasterPty + Send>>,
    exited: &AtomicBool,
    pid: Option<u32>,
) {
    if !exited.load(Ordering::SeqCst) {
        if let Some(mut k) = killer {
            if let Err(e) = k.kill() {
                log::debug!("killing terminal child: {e}");
            }
        }
    }
    drop(master);
    #[cfg(unix)]
    escalate_kill(exited, pid);
    #[cfg(not(unix))]
    let _ = pid;
}

/// Unix: SIGKILL the shell if it is still alive ~2s after SIGHUP.
#[cfg(unix)]
fn escalate_kill(exited: &AtomicBool, pid: Option<u32>) {
    use sysinfo::{Pid, ProcessesToUpdate, Signal, System};
    for _ in 0..40 {
        if exited.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let Some(pid) = pid else { return };
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    if let Some(p) = sys.process(pid) {
        if !exited.load(Ordering::SeqCst) {
            log::debug!("terminal child ignored SIGHUP, sending SIGKILL");
            let _ = p.kill_with(Signal::Kill);
        }
    }
}

fn writer_loop(mut w: Box<dyn Write + Send>, rx: Receiver<PtyInput>) {
    while let Ok(msg) = rx.recv() {
        match msg {
            PtyInput::Data(bytes) => {
                if w.write_all(&bytes).and_then(|_| w.flush()).is_err() {
                    break;
                }
            }
            PtyInput::Close => break,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn spawn_echo_and_exit() {
        let spec = LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "printf 'hello-pty'; exit 3".into()],
            ..Default::default()
        };
        let (proc, mut reader) = PtyProcess::spawn(&spec, pty_size(80, 24, 0, 0), || {}).unwrap();
        assert!(proc.pid().is_some());
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        assert!(String::from_utf8_lossy(&out).contains("hello-pty"));
        let start = Instant::now();
        while !proc.is_exited() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(proc.is_exited());
    }

    #[test]
    fn shutdown_kills_a_running_shell() {
        let spec = LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "trap '' HUP; sleep 5".into()],
            ..Default::default()
        };
        let (mut proc, mut reader) = PtyProcess::spawn(&spec, pty_size(80, 24, 0, 0), || {}).unwrap();
        // Drain output like the app's reader thread does: on macOS a child
        // can't finish exiting while unread output sits in the PTY.
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
        });
        std::thread::sleep(Duration::from_millis(200));
        let start = Instant::now();
        proc.shutdown();
        // Shutdown itself never blocks.
        assert!(start.elapsed() < Duration::from_millis(500));
        while !proc.is_exited() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(proc.is_exited(), "child survived shutdown");
    }

    #[test]
    fn env_and_missing_cwd() {
        let spec = LaunchSpec {
            program: "/bin/sh".into(),
            cwd: Some("/definitely/not/here".into()),
            env: vec![("TERM".into(), "dumb".into())],
            ..Default::default()
        };
        let cmd = command_for(&spec);
        assert_eq!(cmd.get_env("TERM").and_then(|v| v.to_str()), Some("dumb"));
        assert_eq!(cmd.get_env("COLORTERM").and_then(|v| v.to_str()), Some("truecolor"));
        assert_ne!(cmd.get_cwd().map(|c| c.to_string_lossy().into_owned()).as_deref(), Some("/definitely/not/here"));
    }
}
