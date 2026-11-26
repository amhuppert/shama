//! Single-instance enforcement via a Unix-domain socket (spec FR-G1.5).
//!
//! On startup the app attempts to `bind()` the socket at
//! `$TMPDIR/com.alexhuppert.shama/instance.sock` (a short runtime path so macOS
//! `sockaddr_un.sun_path` never overflows). The three documented outcomes:
//!
//! - **bind succeeds** → this process is the resident instance; it owns a
//!   [`SingleInstanceGuard`] that runs an `accept()` loop, parsing newline-
//!   terminated [`FocusRequest`] JSON from second launches, and `unlink()`s the
//!   socket on drop (graceful shutdown).
//! - **bind fails with `EADDRINUSE`** → `connect()` to verify a live listener.
//!   On connect success we send a `FocusRequest` and report
//!   [`SingleInstanceOutcome::AlreadyRunning`] so the caller exits 0 without
//!   starting a second resident process.
//! - **connect fails** (stale socket from a crashed run) → `unlink()` and retry
//!   `bind()` once.
//!
//! The wire framing ([`FocusRequest`] serde + [`frame_line`]/[`parse_line`]) is
//! pure and unit-tested; the socket dance is integration-tested behind a real
//! short tempdir path.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

type FocusWaker = Arc<dyn Fn() + Send + Sync>;
type FocusWakerSlot = Arc<Mutex<Option<FocusWaker>>>;

/// The single-instance focus message (FR-G1.5 wire format):
/// `{"type":"focus_request","reason":"second_launch","pid":12345}`.
///
/// `type` is a fixed tag; unknown fields are ignored on parse (serde default),
/// invalid JSON is dropped by the caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusRequest {
    #[serde(rename = "type")]
    pub kind: FocusRequestKind,
    pub reason: String,
    pub pid: u32,
}

/// The `type` tag value. Modeled as an enum so the tag is type-safe rather than
/// a free string (CLAUDE.md: no stringly-typed where an enum fits).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FocusRequestKind {
    #[serde(rename = "focus_request")]
    FocusRequest,
}

impl FocusRequest {
    /// Build a `second_launch` focus request for the current process.
    pub fn second_launch() -> Self {
        FocusRequest {
            kind: FocusRequestKind::FocusRequest,
            reason: "second_launch".to_string(),
            pid: std::process::id(),
        }
    }
}

/// Serialize a [`FocusRequest`] to its newline-terminated wire line.
pub fn frame_line(req: &FocusRequest) -> String {
    // serde_json never fails for this plain struct; fall back to a literal that
    // still parses, so framing is infallible at the call site.
    let body = serde_json::to_string(req).unwrap_or_else(|_| {
        r#"{"type":"focus_request","reason":"second_launch","pid":0}"#.to_string()
    });
    format!("{body}\n")
}

/// Parse one wire line into a [`FocusRequest`]. Returns `None` for blank or
/// invalid JSON (the caller logs-and-drops, FR-G1.5).
pub fn parse_line(line: &str) -> Option<FocusRequest> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<FocusRequest>(trimmed).ok()
}

/// Outcome of [`SingleInstance::acquire`].
pub enum SingleInstanceOutcome {
    /// We bound the socket; hold this guard for the process lifetime. Dropping
    /// it stops the accept loop and unlinks the socket (graceful shutdown).
    Owner(SingleInstanceGuard),
    /// Another live instance owns the socket; we sent it a [`FocusRequest`] and
    /// the caller should exit 0.
    AlreadyRunning,
}

/// RAII guard for the resident instance. Unlinks the socket on drop.
pub struct SingleInstanceGuard {
    socket_path: PathBuf,
    /// Signals the accept loop to stop. Dropping the guard drops the sender,
    /// which the loop observes via a disconnected channel.
    _stop: Arc<()>,
    rx: mpsc::Receiver<FocusRequest>,
    /// Optional UI-loop wake callback, installed after eframe creates its
    /// context. The accept thread invokes it after queueing a focus request so a
    /// hidden resident window does not wait for an unrelated repaint.
    focus_waker: FocusWakerSlot,
    /// Set by the accept thread when it exits (see [`Self::accept_loop_stopped`]).
    accept_done: Arc<AtomicBool>,
}

impl SingleInstanceGuard {
    /// The bound socket path (for logging / dev-loop messages).
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Non-blocking poll for an incoming focus request from a second launch.
    /// The actor pumps this on its tick and brings the Setup window forward.
    pub fn try_recv(&self) -> Option<FocusRequest> {
        self.rx.try_recv().ok()
    }

    /// Install a callback that wakes the application's event loop whenever a
    /// second launch delivers a focus request.
    pub fn set_focus_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.focus_waker.lock() {
            *slot = Some(Arc::new(waker));
        }
    }

    /// A flag the accept thread sets when it exits. Clone before dropping the
    /// guard to observe that the loop wound down (it polls, so expect it within
    /// ~one poll interval of the drop).
    pub fn accept_loop_stopped(&self) -> Arc<AtomicBool> {
        self.accept_done.clone()
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        // Graceful shutdown: remove the socket file so the next launch binds
        // cleanly without a stale-unlink round-trip.
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Single-instance acquisition entry point.
pub struct SingleInstance;

impl SingleInstance {
    /// Attempt to become the resident instance at `socket_path`.
    ///
    /// Creates the parent runtime directory `0700` when possible (FR-G1.5).
    pub fn acquire(socket_path: &Path) -> Result<SingleInstanceOutcome> {
        if let Some(parent) = socket_path.parent() {
            create_runtime_dir_0700(parent)?;
        }

        match UnixListener::bind(socket_path) {
            Ok(listener) => Ok(SingleInstanceOutcome::Owner(spawn_owner(
                listener,
                socket_path.to_path_buf(),
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                // Someone bound it — is it alive?
                match UnixStream::connect(socket_path) {
                    Ok(mut stream) => {
                        // Live listener: send a focus request, then defer to it.
                        let line = frame_line(&FocusRequest::second_launch());
                        let _ = stream.write_all(line.as_bytes());
                        let _ = stream.flush();
                        Ok(SingleInstanceOutcome::AlreadyRunning)
                    }
                    Err(_) => {
                        // Stale socket from a crashed run: unlink and retry once.
                        let _ = std::fs::remove_file(socket_path);
                        match UnixListener::bind(socket_path) {
                            Ok(listener) => Ok(SingleInstanceOutcome::Owner(spawn_owner(
                                listener,
                                socket_path.to_path_buf(),
                            ))),
                            Err(e2) => Err(AppError::Platform(format!(
                                "single-instance bind retry after stale unlink failed: {e2}"
                            ))),
                        }
                    }
                }
            }
            Err(e) => Err(AppError::Io(e)),
        }
    }
}

/// Create the runtime dir with `0700` perms when possible (FR-G1.5).
fn create_runtime_dir_0700(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.exists() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(AppError::Io)
}

/// How often the accept loop wakes to check for shutdown when idle. Guard drop
/// is observed within about one interval.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Spawn the resident accept loop and return the owning guard.
fn spawn_owner(listener: UnixListener, socket_path: PathBuf) -> SingleInstanceGuard {
    let (tx, rx) = mpsc::channel::<FocusRequest>();
    let stop = Arc::new(());
    let stop_weak = Arc::downgrade(&stop);
    let accept_done = Arc::new(AtomicBool::new(false));
    let done = accept_done.clone();
    let focus_waker = Arc::new(Mutex::new(None::<FocusWaker>));
    let accept_focus_waker = focus_waker.clone();

    std::thread::Builder::new()
        .name("shama-single-instance".into())
        .spawn(move || {
            // Nonblocking accept + poll: a blocking `accept()` could pin this
            // thread past guard drop until the next connection arrived, so we
            // wake every interval to notice the guard being dropped
            // (stop_weak upgraded == None) and exit promptly.
            let _ = listener.set_nonblocking(true);
            loop {
                if stop_weak.upgrade().is_none() {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        // The accepted stream inherits nonblocking; restore
                        // blocking reads (read_focus_request sets its own
                        // short read timeout).
                        let _ = stream.set_nonblocking(false);
                        if let Some(req) = read_focus_request(stream) {
                            // If the receiver is gone, the guard was dropped; stop.
                            if tx.send(req).is_err() {
                                break;
                            }
                            let waker =
                                accept_focus_waker.lock().ok().and_then(|slot| slot.clone());
                            if let Some(waker) = waker {
                                waker();
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Idle: nothing to accept.
                        std::thread::sleep(ACCEPT_POLL_INTERVAL);
                    }
                    Err(_) => {
                        // Transient accept error: brief backoff, then re-check
                        // the stop signal at the top of the loop.
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            done.store(true, Ordering::SeqCst);
        })
        .expect("spawn single-instance accept loop");

    SingleInstanceGuard {
        socket_path,
        _stop: stop,
        rx,
        focus_waker,
        accept_done,
    }
}

/// Read a single newline-terminated focus request from a connection.
/// Reads at most a small cap to avoid unbounded buffering from a misbehaving
/// peer (the framing is one short JSON line).
fn read_focus_request(mut stream: UnixStream) -> Option<FocusRequest> {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.contains(&b'\n') || buf.len() >= 4096 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let s = String::from_utf8_lossy(&buf);
    let first_line = s.split('\n').next().unwrap_or("");
    parse_line(first_line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_request_round_trips_exact_wire_format() {
        let req = FocusRequest {
            kind: FocusRequestKind::FocusRequest,
            reason: "second_launch".into(),
            pid: 12345,
        };
        let line = frame_line(&req);
        assert_eq!(
            line.trim_end(),
            r#"{"type":"focus_request","reason":"second_launch","pid":12345}"#
        );
        assert!(line.ends_with('\n'));
        let parsed = parse_line(&line).unwrap();
        assert_eq!(parsed, req);
    }

    #[test]
    fn parse_ignores_unknown_fields() {
        let line = r#"{"type":"focus_request","reason":"x","pid":7,"extra":true}"#;
        let parsed = parse_line(line).unwrap();
        assert_eq!(parsed.pid, 7);
        assert_eq!(parsed.kind, FocusRequestKind::FocusRequest);
    }

    #[test]
    fn parse_rejects_invalid_json_and_blank() {
        assert!(parse_line("not json").is_none());
        assert!(parse_line("").is_none());
        assert!(parse_line("   \n").is_none());
        // Wrong tag value fails the enum rename.
        assert!(parse_line(r#"{"type":"nope","reason":"x","pid":1}"#).is_none());
    }

    #[test]
    fn second_launch_uses_current_pid_and_reason() {
        let r = FocusRequest::second_launch();
        assert_eq!(r.reason, "second_launch");
        assert_eq!(r.pid, std::process::id());
    }

    #[test]
    fn first_acquire_owns_second_reports_already_running_and_delivers_focus() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("instance.sock");

        let first = SingleInstance::acquire(&sock).unwrap();
        let guard = match first {
            SingleInstanceOutcome::Owner(g) => g,
            SingleInstanceOutcome::AlreadyRunning => panic!("first acquire should own"),
        };
        assert_eq!(guard.socket_path(), sock.as_path());

        // Second acquire should connect, send a focus request, and report it.
        let second = SingleInstance::acquire(&sock).unwrap();
        assert!(matches!(second, SingleInstanceOutcome::AlreadyRunning));

        // The owner should observe the focus request shortly.
        let mut got = None;
        for _ in 0..50 {
            if let Some(req) = guard.try_recv() {
                got = Some(req);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let req = got.expect("owner should receive a focus request from the second launch");
        assert_eq!(req.reason, "second_launch");
        assert_eq!(req.kind, FocusRequestKind::FocusRequest);
    }

    #[test]
    fn stale_socket_file_is_unlinked_and_rebound() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("instance.sock");
        // Create a stale socket file with no live listener by binding then
        // dropping the listener WITHOUT removing the file.
        {
            let listener = UnixListener::bind(&sock).unwrap();
            // Leak the file: forget to unlink by dropping only the listener.
            drop(listener);
        }
        // On macOS/Linux, dropping a UnixListener may or may not remove the
        // file; force a stale file to exist to exercise the unlink path.
        if !sock.exists() {
            std::fs::write(&sock, b"").unwrap();
        }
        // Acquire must unlink the stale file (connect fails) and bind fresh.
        let outcome = SingleInstance::acquire(&sock).unwrap();
        assert!(matches!(outcome, SingleInstanceOutcome::Owner(_)));
    }

    #[test]
    fn accept_thread_exits_promptly_after_guard_drop() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("instance.sock");
        let guard = match SingleInstance::acquire(&sock).unwrap() {
            SingleInstanceOutcome::Owner(g) => g,
            SingleInstanceOutcome::AlreadyRunning => panic!("first acquire should own"),
        };
        let stopped = guard.accept_loop_stopped();
        drop(guard);
        // The loop polls; expect exit within a few intervals (generous bound).
        for _ in 0..100 {
            if stopped.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("accept thread still running 1s after guard drop");
    }

    #[test]
    fn guard_unlinks_socket_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("instance.sock");
        {
            let outcome = SingleInstance::acquire(&sock).unwrap();
            assert!(matches!(outcome, SingleInstanceOutcome::Owner(_)));
            assert!(sock.exists());
        } // guard dropped here
          // Give the OS a beat; drop unlinks synchronously though.
        assert!(
            !sock.exists(),
            "socket file should be unlinked on guard drop"
        );
    }
}
