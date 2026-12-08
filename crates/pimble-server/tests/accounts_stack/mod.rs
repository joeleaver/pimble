//! The real accounts service's processes, for the tests that run it
//! (`real_accounts_service.rs`): `rhypedb-server` and `pimble-cloud` as
//! children of the test, and the edge proxy in front of `pimble-cloud`.
//!
//! A helper is ready when it says so: each prints a line after it has bound
//! its ports (`rhypedb HTTP listening on`, then `rhypedb binary TCP listening
//! on`; `pimble-cloud listening on`), and nothing else counts. A helper that
//! exits first fails the test with everything it printed.
//!
//! Neither binary can be told to bind port 0 and report the port it got (both
//! print the address they were given), so the test picks the ports. Until
//! 2026-12-08 it picked them by binding port 0 and letting go, then waited
//! 15 s for `/health`: a TOCTOU race, since every in-process server in the
//! same test binary binds port 0 too and the kernel may hand any of them the
//! port just let go. The helper then failed to bind and exited, or another
//! server answered `/health` with an error, and the test waited out its 15 s
//! (PR #21's first run). Startup itself takes 34-304 ms (measured
//! 2026-12-08). The ports picked now lie below the kernel's ephemeral range,
//! which port 0 and outgoing connections never draw from, and come from one
//! counter per test process, so two picks in one process never meet. A port
//! something else on the machine holds is skipped by a probe; if another
//! process takes one in the instant before the helper binds it, the helper
//! says so ("Address already in use") and is started again on fresh ports.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Kills the wrapped child on drop, so a failing assertion never leaves a
/// helper running after the test ends.
pub struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How long a helper may take to say it is listening. Startup takes well
/// under a second; this only turns a hung helper into a failure that shows
/// what it printed, instead of a test that never ends.
const STARTUP_LIMIT: Duration = Duration::from_secs(120);

/// How many times a helper is started again after another process took one
/// of its ports between the probe and its bind. Each start uses fresh ports.
const MAX_PORT_CONFLICTS: u32 = 8;

/// The lowest port handed out: above the well-known and most registered
/// service ports.
const LOWEST_PORT: u32 = 10_000;

/// The first port of the kernel's ephemeral range, which port 0 and outgoing
/// connections draw from. Linux says it in `ip_local_port_range`; elsewhere
/// the range starts at 49152 (macOS, Windows), and 32768 is below both.
fn ephemeral_start() -> u32 {
    std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|range| range.split_whitespace().next()?.parse().ok())
        .unwrap_or(32_768)
}

/// A port for a helper to bind: below the ephemeral range, never the same
/// twice in one test process, and free when this returns. Test processes
/// start at different places in the range (by process id), so two running
/// at once rarely probe the same ports.
pub fn helper_port() -> u16 {
    static NEXT: OnceLock<AtomicU32> = OnceLock::new();
    let top = ephemeral_start().min(u32::from(u16::MAX));
    assert!(top > LOWEST_PORT + 1_000, "the ephemeral range starts at {top}, leaving no ports below it for test helpers");
    let span = top - LOWEST_PORT;
    let next = NEXT.get_or_init(|| AtomicU32::new(std::process::id().wrapping_mul(7_919) % span));
    for _ in 0..span {
        let port = (LOWEST_PORT + next.fetch_add(1, Ordering::Relaxed) % span) as u16;
        // `pimble-cloud` binds 0.0.0.0, so the probe does too: it fails for a
        // port held on any address.
        if std::net::TcpListener::bind(("0.0.0.0", port)).is_ok() {
            return port;
        }
    }
    panic!("every port from {LOWEST_PORT} to {top} is in use");
}

/// What a helper printed, as it prints it.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<String>>);

impl Output {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }

    /// Appends everything `pipe` yields, on a thread of its own.
    fn drain(&self, mut pipe: impl std::io::Read + Send + 'static) {
        let into = self.0.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                into.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
    }
}

/// Why a helper never said it was listening.
enum NotReady {
    /// Another process took one of its ports first.
    PortTaken(String),
    Exited(ExitStatus, String),
}

/// Waits until `printed` (what the helper printed so far) shows it is
/// listening, or the helper exits.
async fn wait_ready(child: &mut Child, name: &str, printed: impl Fn() -> String, ready: impl Fn(&str) -> bool) -> Result<(), NotReady> {
    let deadline = tokio::time::Instant::now() + STARTUP_LIMIT;
    loop {
        if ready(&printed()) {
            return Ok(());
        }
        if let Some(status) = child.try_wait().expect("the helper's status can be read") {
            // Its last words may still be in the pipe.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let text = printed();
            let taken = text.contains("Address already in use") || text.contains("os error 10048");
            return Err(if taken { NotReady::PortTaken(text) } else { NotReady::Exited(status, text) });
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{name} did not say it was listening within {STARTUP_LIMIT:?}; it printed:\n{}",
            printed()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Starts a helper until it is listening, on fresh ports after each port
/// conflict. `start` spawns it on the ports it picks and answers the child,
/// a reader of what it has printed, and its readiness test.
async fn start_helper<T>(
    name: &str,
    mut start: impl FnMut() -> (Child, Box<dyn Fn() -> String>, Box<dyn Fn(&str) -> bool>, T),
) -> (ChildGuard, T) {
    let mut conflicts = Vec::new();
    while conflicts.len() <= MAX_PORT_CONFLICTS as usize {
        let (mut child, printed, ready, started) = start();
        match wait_ready(&mut child, name, printed, ready).await {
            Ok(()) => return (ChildGuard(child), started),
            Err(NotReady::PortTaken(text)) => {
                let _ = child.wait();
                conflicts.push(text);
            }
            Err(NotReady::Exited(status, text)) => panic!("{name} exited with {status} before it was listening; it printed:\n{text}"),
        }
    }
    panic!("{name} found its ports taken {} times in a row; the last time it printed:\n{}", conflicts.len(), conflicts.last().unwrap());
}

/// A running `rhypedb-server` with the accounts service's schema and a data
/// directory of its own.
pub struct RhypeDb {
    /// The binary protocol's port, the one the accounts service talks to
    /// (`RHYPEDB_ADDR`); its HTTP port is nobody's business here.
    pub tcp_port: u16,
    _child: ChildGuard,
    _data_dir: tempfile::TempDir,
}

impl RhypeDb {
    pub async fn start(binary: &Path) -> RhypeDb {
        let schema = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("pimble-cloud").join("schema.rhype");
        let (child, (tcp_port, data_dir)) = start_helper("rhypedb-server", || {
            let data_dir = tempfile::tempdir().unwrap();
            let (http_port, tcp_port) = (helper_port(), helper_port());
            let mut child = Command::new(binary)
                .arg("--schema")
                .arg(&schema)
                .arg("--data-dir")
                .arg(data_dir.path())
                .args(["--listen", &format!("127.0.0.1:{http_port}"), "--tcp-listen", &format!("127.0.0.1:{tcp_port}")])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("rhypedb-server spawns");
            let output = Output::default();
            output.drain(child.stdout.take().unwrap());
            output.drain(child.stderr.take().unwrap());
            // Printed after both listeners are bound (rhypedb-server's `run`).
            let ready = format!("rhypedb binary TCP listening on 127.0.0.1:{tcp_port}");
            (child, Box::new(move || output.text()), Box::new(move |text: &str| text.contains(&ready)), (tcp_port, data_dir))
        })
        .await;
        RhypeDb { tcp_port, _child: child, _data_dir: data_dir }
    }
}

/// A running `pimble-cloud`, its stdout and stderr in `log` (where the tests
/// read the verification links its `LogMailer` writes).
pub struct Cloud {
    pub port: u16,
    _child: ChildGuard,
}

impl Cloud {
    /// `configure` sets everything but `PORT`, `RUST_LOG` and the output.
    pub async fn start(binary: &Path, log: &Path, configure: impl Fn(&mut Command)) -> Cloud {
        let (child, port) = start_helper("pimble-cloud", || {
            let port = helper_port();
            let log_file = std::fs::File::create(log).unwrap();
            let mut command = Command::new(binary);
            configure(&mut command);
            let child = command
                .env("PORT", port.to_string())
                .env("RUST_LOG", "pimble_cloud=info")
                .stdout(Stdio::from(log_file.try_clone().unwrap()))
                .stderr(Stdio::from(log_file))
                .spawn()
                .expect("pimble-cloud spawns");
            let log = log.to_path_buf();
            // Logged after it has bound the port (`pimble-cloud`'s `main`).
            let ready = format!("pimble-cloud listening on 0.0.0.0:{port}");
            (
                child,
                Box::new(move || std::fs::read_to_string(&log).unwrap_or_default()),
                Box::new(move |text: &str| text.contains(&ready)),
                port,
            )
        })
        .await;
        Cloud { port, _child: child }
    }
}

/// The minimal stand-in for jkbase's edge: one public origin whose `/rpc*`
/// goes to the hosted Pimble server (a WebSocket upgrade, for the vault RPCs)
/// and everything else to `pimble-cloud`, routed by peeking each
/// connection's request line and then spliced byte for byte.
///
/// Bound on port 0 first, since the hosted server and `pimble-cloud` are
/// configured with its URL, and served once their ports are known.
/// Connections made in between wait in the listen backlog.
pub struct EdgeProxy {
    listener: std::net::TcpListener,
    pub port: u16,
}

impl EdgeProxy {
    pub fn bind() -> EdgeProxy {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("proxy binds");
        let port = listener.local_addr().unwrap().port();
        EdgeProxy { listener, port }
    }

    pub fn serve(self, cloud_port: u16, h_port: u16) {
        self.listener.set_nonblocking(true).expect("proxy listener is non-blocking");
        let listener = tokio::net::TcpListener::from_std(self.listener).expect("proxy listener joins the runtime");
        tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else { continue };
                tokio::spawn(async move {
                    let mut peek_buf = [0u8; 4096];
                    let n = match inbound.peek(&mut peek_buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let head = String::from_utf8_lossy(&peek_buf[..n]);
                    let is_rpc = head.starts_with("GET /rpc") || head.starts_with("POST /rpc");
                    let target_port = if is_rpc { h_port } else { cloud_port };
                    let Ok(mut outbound) = tokio::net::TcpStream::connect(("127.0.0.1", target_port)).await else { return };
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
            }
        });
    }
}
