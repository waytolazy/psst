//! Reachability probe: is something listening on the previewed host:port?
//!
//! The TCP connect (and DNS lookup) can take seconds, so it runs on a worker
//! thread. The UI asks for a check every [`INTERVAL`] while the pane is
//! visible; the worker exits when the [`Probe`] is dropped.

use crossbeam_channel::{unbounded, Receiver, Sender};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// How often a visible pane re-checks its server.
pub const INTERVAL: Duration = Duration::from_secs(2);
/// Per-address connect timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
/// `localhost` usually resolves to two addresses (IPv6 + IPv4); never try more than this.
const MAX_ADDRESSES: usize = 4;

/// Host and port a preview is served from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Host name or IP literal (IPv6 without brackets).
    pub host: String,
    pub port: u16,
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

/// Result of the latest check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Not checked yet (or the URL has no TCP endpoint).
    Unknown,
    Up,
    Down,
}

/// Blocking check: does a TCP connection to `target` succeed within `timeout`
/// (per resolved address)? An empty host is never reachable: Windows would
/// otherwise resolve it to the local machine.
pub fn tcp_reachable(target: &Target, timeout: Duration) -> bool {
    if target.host.is_empty() {
        return false;
    }
    let Ok(addrs) = (target.host.as_str(), target.port).to_socket_addrs() else {
        return false;
    };
    addrs.take(MAX_ADDRESSES).any(|addr| TcpStream::connect_timeout(&addr, timeout).is_ok())
}

struct Worker {
    requests: Sender<(u64, Target)>,
    results: Receiver<(u64, bool)>,
}

impl Worker {
    fn spawn(ctx: &egui::Context) -> std::io::Result<Self> {
        let (requests, request_rx) = unbounded::<(u64, Target)>();
        let (result_tx, results) = unbounded();
        let ctx = ctx.clone();
        std::thread::Builder::new().name("preview-probe".into()).spawn(move || {
            // Ends when the `Probe` (the only sender) is dropped.
            while let Ok(first) = request_rx.recv() {
                // Only the newest request matters.
                let (generation, target) = request_rx.try_iter().last().unwrap_or(first);
                let up = tcp_reachable(&target, CONNECT_TIMEOUT);
                if result_tx.send((generation, up)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        })?;
        Ok(Self { requests, results })
    }
}

/// Periodic, non-blocking reachability checks for one target.
pub struct Probe {
    target: Option<Target>,
    status: Reach,
    /// Bumped whenever older in-flight results must be ignored.
    generation: u64,
    in_flight: bool,
    last_request: Option<Instant>,
    worker: Option<Worker>,
    /// The worker thread could not be started; don't retry every frame.
    unavailable: bool,
}

impl Probe {
    pub fn new(target: Option<Target>) -> Self {
        Self {
            target,
            status: Reach::Unknown,
            generation: 0,
            in_flight: false,
            last_request: None,
            worker: None,
            unavailable: false,
        }
    }

    pub fn status(&self) -> Reach {
        self.status
    }

    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    /// Change what is probed. A different target resets the status to
    /// [`Reach::Unknown`] and is checked on the next [`Probe::poll`].
    pub fn set_target(&mut self, target: Option<Target>) {
        if self.target != target {
            self.target = target;
            self.status = Reach::Unknown;
            self.invalidate();
        }
    }

    /// Check again as soon as possible, ignoring any check already running
    /// (its answer may predate whatever prompted the re-check).
    pub fn recheck(&mut self) {
        self.invalidate();
    }

    fn invalidate(&mut self) {
        self.generation += 1;
        self.in_flight = false;
        self.last_request = None;
    }

    /// Call every frame the pane is visible: collects a finished check, starts
    /// the next one when due and schedules a repaint for it. Returns the
    /// verdict when a check for the current target completed this frame.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Reach> {
        self.target.as_ref()?;
        if self.worker.is_none() && !self.unavailable {
            match Worker::spawn(ctx) {
                Ok(w) => self.worker = Some(w),
                Err(e) => {
                    log::warn!("preview: cannot start the reachability probe: {e}");
                    self.unavailable = true;
                }
            }
        }
        let worker = self.worker.as_ref()?;

        let mut verdict = None;
        for (generation, up) in worker.results.try_iter() {
            if generation == self.generation {
                self.in_flight = false;
                self.status = if up { Reach::Up } else { Reach::Down };
                verdict = Some(self.status);
            }
        }

        let due = self.last_request.is_none_or(|t| t.elapsed() >= INTERVAL);
        if due && !self.in_flight {
            if let Some(target) = self.target.clone() {
                if worker.requests.send((self.generation, target)).is_ok() {
                    self.in_flight = true;
                    self.last_request = Some(Instant::now());
                }
            }
        }
        let wait = self.last_request.map_or(Duration::ZERO, |t| INTERVAL.saturating_sub(t.elapsed()));
        ctx.request_repaint_after(wait.max(Duration::from_millis(50)));
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn local(port: u16) -> Target {
        Target { host: "127.0.0.1".into(), port }
    }

    /// A port held by a bound but *not listening* socket: connections to it
    /// are refused, and (unlike a merely freed port) no test running in
    /// parallel can grab it while the guard lives.
    struct ClosedPort {
        _socket: socket2::Socket,
        port: u16,
    }

    fn try_reserve(port: u16) -> Option<ClosedPort> {
        use socket2::{Domain, Socket, Type};
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None).ok()?;
        socket.set_reuse_address(true).ok()?;
        let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
        socket.bind(&addr.into()).ok()?;
        let port = socket.local_addr().ok()?.as_socket()?.port();
        Some(ClosedPort { _socket: socket, port })
    }

    fn reserve(port: u16) -> ClosedPort {
        try_reserve(port).expect("reserve a local port")
    }

    fn closed_port() -> ClosedPort {
        reserve(0)
    }

    fn wait_for_verdict(probe: &mut Probe, ctx: &egui::Context) -> Reach {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(v) = probe.poll(ctx) {
                return v;
            }
            assert!(Instant::now() < deadline, "probe never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn target_display() {
        assert_eq!(local(3000).to_string(), "127.0.0.1:3000");
        assert_eq!(Target { host: "::1".into(), port: 80 }.to_string(), "[::1]:80");
        assert_eq!(Target { host: "localhost".into(), port: 8080 }.to_string(), "localhost:8080");
    }

    #[test]
    fn tcp_reachable_sees_a_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(tcp_reachable(&local(port), Duration::from_secs(2)));
        drop(listener);
        let closed = closed_port();
        assert!(!tcp_reachable(&local(closed.port), Duration::from_millis(300)));
    }

    #[test]
    fn tcp_reachable_is_false_for_unresolvable_hosts() {
        let t = Target { host: "definitely-not-a-host.invalid".into(), port: 80 };
        assert!(!tcp_reachable(&t, Duration::from_millis(200)));
        let t = Target { host: String::new(), port: 80 };
        assert!(!tcp_reachable(&t, Duration::from_millis(200)));
    }

    #[test]
    fn probe_without_target_stays_unknown_and_idle() {
        let ctx = egui::Context::default();
        let mut p = Probe::new(None);
        assert_eq!(p.poll(&ctx), None);
        assert_eq!(p.status(), Reach::Unknown);
        assert!(p.worker.is_none(), "no thread without a target");
    }

    #[test]
    fn probe_reports_up_then_down_after_target_change() {
        let ctx = egui::Context::default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut p = Probe::new(Some(local(port)));
        assert_eq!(p.status(), Reach::Unknown);
        assert_eq!(wait_for_verdict(&mut p, &ctx), Reach::Up);
        assert_eq!(p.status(), Reach::Up);

        // No new request before the interval elapsed.
        assert!(!p.in_flight);
        assert_eq!(p.poll(&ctx), None);
        assert!(!p.in_flight);

        let closed = closed_port();
        p.set_target(Some(local(closed.port)));
        assert_eq!(p.status(), Reach::Unknown, "a new target is unknown until checked");
        assert_eq!(wait_for_verdict(&mut p, &ctx), Reach::Down);

        // Setting the same target again changes nothing.
        let generation = p.generation;
        p.set_target(p.target().cloned());
        assert_eq!(p.generation, generation);
        assert_eq!(p.status(), Reach::Down);
    }

    #[test]
    fn recheck_keeps_status_but_ignores_stale_answers() {
        let ctx = egui::Context::default();
        for _ in 0..20 {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let mut p = Probe::new(Some(local(port)));
            assert_eq!(wait_for_verdict(&mut p, &ctx), Reach::Up);

            drop(listener);
            // Hold the freed port so a parallel test can't start listening on
            // it. If it can't be re-bound (already taken, or still held by the
            // kernel), the setup is inconclusive: try again with a new port.
            let Some(_closed) = try_reserve(port) else { continue };
            p.recheck();
            assert_eq!(p.status(), Reach::Up, "status is kept until the new answer arrives");
            assert_eq!(wait_for_verdict(&mut p, &ctx), Reach::Down);
            return;
        }
        panic!("could not reserve a freed port in 20 attempts");
    }

    #[test]
    fn worker_stops_when_probe_is_dropped() {
        let ctx = egui::Context::default();
        let closed = closed_port();
        let mut p = Probe::new(Some(local(closed.port)));
        wait_for_verdict(&mut p, &ctx);
        let results = p.worker.as_ref().unwrap().results.clone();
        drop(p);
        // The worker's sender disappears once its loop ends.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match results.try_recv() {
                Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                _ => {
                    assert!(Instant::now() < deadline, "worker thread did not exit");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}
