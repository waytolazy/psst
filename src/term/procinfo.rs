//! Background process inspection via sysinfo: the shell's working directory
//! and whether it has child processes. One shared worker thread serves every
//! terminal and refreshes about once a second, so queries from the UI are
//! just cache reads.

use parking_lot::{Condvar, Mutex};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const REFRESH_EVERY: Duration = Duration::from_secs(1);

struct Entry {
    pid: u32,
    /// Also track whether the process has children (needs a full process scan).
    track_children: bool,
    cwd: Mutex<Option<PathBuf>>,
    has_children: AtomicBool,
}

struct Worker {
    entries: Mutex<Vec<Weak<Entry>>>,
    wake: Condvar,
}

fn worker() -> Option<&'static Worker> {
    static WORKER: OnceLock<Option<&'static Worker>> = OnceLock::new();
    *WORKER.get_or_init(|| {
        let w: &'static Worker =
            Box::leak(Box::new(Worker { entries: Mutex::new(Vec::new()), wake: Condvar::new() }));
        match std::thread::Builder::new().name("benchlab-procinfo".into()).spawn(move || run(w)) {
            Ok(_) => Some(w),
            Err(e) => {
                log::warn!("procinfo worker unavailable: {e}");
                None
            }
        }
    })
}

fn run(w: &'static Worker) {
    let mut sys = System::new();
    loop {
        let live: Vec<Arc<Entry>> = {
            let mut list = w.entries.lock();
            list.retain(|e| e.strong_count() > 0);
            if list.is_empty() {
                w.wake.wait(&mut list);
                continue;
            }
            list.iter().filter_map(Weak::upgrade).collect()
        };
        refresh(&mut sys, &live);
        drop(live);
        let mut list = w.entries.lock();
        w.wake.wait_for(&mut list, REFRESH_EVERY);
    }
}

fn refresh(sys: &mut System, entries: &[Arc<Entry>]) {
    let pids: Vec<Pid> = entries.iter().map(|e| Pid::from_u32(e.pid)).collect();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );
    for e in entries {
        let cwd = sys
            .process(Pid::from_u32(e.pid))
            .and_then(|p| p.cwd())
            .filter(|c| !c.as_os_str().is_empty())
            .map(|c| c.to_path_buf());
        *e.cwd.lock() = cwd;
    }
    if entries.iter().any(|e| e.track_children) {
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        let parents: std::collections::HashSet<Pid> = sys.processes().values().filter_map(|p| p.parent()).collect();
        for e in entries.iter().filter(|e| e.track_children) {
            e.has_children.store(parents.contains(&Pid::from_u32(e.pid)), Ordering::Relaxed);
        }
    }
}

/// Registration of one process with the shared worker. Dropping it stops
/// tracking.
pub struct ProcWatch {
    entry: Arc<Entry>,
}

impl ProcWatch {
    /// Start tracking `pid`. `track_children` enables [`Self::has_children`].
    pub fn new(pid: u32, track_children: bool) -> Self {
        let entry = Arc::new(Entry {
            pid,
            track_children,
            cwd: Mutex::new(None),
            has_children: AtomicBool::new(false),
        });
        if let Some(w) = worker() {
            w.entries.lock().push(Arc::downgrade(&entry));
            w.wake.notify_all();
        }
        ProcWatch { entry }
    }

    /// Last known working directory of the process.
    pub fn cwd(&self) -> Option<PathBuf> {
        self.entry.cwd.lock().clone()
    }

    /// Last known "has child processes" state.
    pub fn has_children(&self) -> bool {
        self.entry.has_children.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn tracks_own_process_cwd() {
        let watch = ProcWatch::new(std::process::id(), true);
        let start = Instant::now();
        while watch.cwd().is_none() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let want = std::env::current_dir().unwrap();
        let got = watch.cwd().expect("cwd of own process");
        assert_eq!(got.canonicalize().unwrap(), want.canonicalize().unwrap());
    }
}
