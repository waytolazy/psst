//! Minimal background-job helper: run a closure on a worker thread and poll
//! for its result from the UI thread without ever blocking.

use crossbeam_channel::{Receiver, TryRecvError};

/// Result of polling a [`Task`].
#[derive(Debug, PartialEq, Eq)]
pub enum Poll<T> {
    /// The job finished with this value.
    Ready(T),
    /// Still running.
    Pending,
    /// The worker died without producing a value (it panicked).
    Lost,
}

/// Handle to a job running on a background thread.
pub struct Task<T> {
    rx: Receiver<T>,
}

impl<T: Send + 'static> Task<T> {
    /// Run `job` on a new thread. When it finishes, `repaint` (if any) is asked
    /// to repaint so the UI picks up the result promptly.
    pub fn spawn(
        name: &str,
        repaint: Option<egui::Context>,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new().name(format!("git-{name}")).spawn(move || {
            let value = job();
            // The receiver may be gone (view closed); that's fine.
            let _ = tx.send(value);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
        if let Err(e) = spawned {
            // Dropping the closure drops `tx`, so `poll` reports `Lost`.
            log::error!("cannot spawn git worker thread: {e}");
        }
        Task { rx }
    }

    /// Non-blocking check for the result.
    pub fn poll(&self) -> Poll<T> {
        match self.rx.try_recv() {
            Ok(v) => Poll::Ready(v),
            Err(TryRecvError::Empty) => Poll::Pending,
            Err(TryRecvError::Disconnected) => Poll::Lost,
        }
    }

    /// Block until the result is available (tests only).
    #[cfg(test)]
    pub fn wait(self) -> Option<T> {
        self.rx.recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_and_lost() {
        let t = Task::spawn("t", None, || 41 + 1);
        assert_eq!(t.wait(), Some(42));

        let t: Task<u32> = Task::spawn("p", None, || panic!("boom"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match t.poll() {
                Poll::Lost => break,
                Poll::Pending if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}
