//! In-process HTTP server (FR-G10) — the TS `serve` API replacement.
//!
//! The server runs on the **same** Tokio runtime as the [`StateActor`] and the
//! global hotkeys; there is no second process and no daemon/UI IPC (FR-G10.1).
//! Every request funnels through the actor's `mpsc::Sender<Command>` exactly
//! like a hotkey press, so **exactly one audio pipeline runs at a time** across
//! hotkey / shell / serve inputs (FR-G10.2): a request that arrives while a
//! pipeline is active is rejected with `409 Conflict`.
//!
//! # Endpoints (FR-G10.3)
//! - `POST /transcribe` — multipart (`audio` required; `projectPath`
//!   optional). On success returns the **GUI** shape `{ rawText, cleanText,
//!   status, sessionId }` — intentionally *not* the legacy `{ text }`. Errors:
//!   `400` (missing/invalid audio), `409` (concurrent attempt), `5xx`
//!   (pipeline failure → `{ error, status }`).
//! - `GET /health` — `200 { status, version, activeJob }` (additive-compatible
//!   with the TS `{ status, version }`).
//! - `OPTIONS *` — CORS preflight (`204`, headers per FR-G10.3).
//!
//! # CORS / security (FR-G10.4 / FR-G10.4.a)
//! Loopback bind by default; wildcard CORS by default (or `serve.cors_allow_origin`);
//! no auth, no rate limiting — a deliberate v1 compatibility trade-off so existing
//! local `serve` clients keep working.
//!
//! # Temp files (NFR-G8)
//! The multipart `audio` payload is spooled to a temp file so the request body is
//! not held wholly in memory longer than necessary, then read back into the
//! in-memory [`ServeTranscribe`] payload. The temp file is removed on **every**
//! path (success, error, panic) via a [`TempUpload`] drop guard.
//!
//! # Bind failure (FR-G10.8)
//! A bind failure does not crash the app and does not stop the hotkeys; it is
//! surfaced as a [`BindDiagnostic`]. When the *default* port is busy the server
//! probes `GET /health` on it and, if the response is the **legacy TS** shape
//! (`{ status, version }` with no `activeJob`), reports
//! [`BindDiagnostic::LegacyTsServe`] so the Fix-dependencies panel can offer to
//! stop the legacy process rather than show a generic error.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Multipart, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};

use crate::audio::AudioFormat;
use crate::config::ServeSettings;
use crate::domain::commands::{Command, ServeStatus, ServeTranscribe, ServeTranscribeResponse};
use crate::domain::state::AppState;
use crate::error::AppError;

/// The crate version reported by `GET /health` (`version` field). Sourced from
/// the build-time `CARGO_PKG_VERSION` so it tracks `Cargo.toml`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Maximum accepted `POST /transcribe` request-body size (64 MiB).
///
/// axum applies a **2 MiB** default request-body limit to every route, and the
/// `Multipart` extractor enforces it. A recorded clip easily exceeds that — a
/// few minutes of WebM/Opus is several MiB — so the default silently rejected
/// longer dictations: the oversized body is refused and the connection reset
/// mid-upload, which a client `fetch` surfaces as an opaque `TypeError: fetch
/// failed` (no HTTP status, no history row written). We raise the cap well above
/// any realistic dictation (~an hour of Opus); OpenAI's own 25 MB file limit is
/// the effective downstream ceiling and produces a proper `transcribe_failed`
/// row for anything larger. The bound is retained (not disabled) as basic
/// OOM/DoS protection for the unauthenticated loopback API (NFR-G8).
pub const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Router state (DI seam) — cloned per request by axum.
// ---------------------------------------------------------------------------

/// Shared state injected into every handler. Holds the actor command sender
/// (the single funnel, FR-G10.2), a `watch` receiver for the live phase
/// (`/health.activeJob`), and the resolved CORS origin + a tempdir for spooled
/// uploads.
#[derive(Clone)]
pub struct ServerState {
    /// The only way to drive the pipeline — same channel hotkeys use.
    command_tx: mpsc::Sender<Command>,
    /// Latest published [`AppState`] (for `activeJob` reporting).
    state_rx: watch::Receiver<AppState>,
    /// `Access-Control-Allow-Origin` value (wildcard or configured).
    cors_origin: Arc<str>,
    /// Directory for spooled upload temp files (NFR-G8). Defaults to the OS
    /// tempdir; tests point it at an isolated dir to assert cleanup.
    temp_dir: Arc<std::path::Path>,
    /// `serve.verbose_logging`: when on, the request/response tracing layer logs
    /// method/path/status + byte/char counts only (never bodies, § 6 redaction).
    verbose_logging: bool,
}

impl ServerState {
    /// Build the router state from the actor's command sender + state receiver
    /// and the `[serve]` config. The temp dir defaults to [`std::env::temp_dir`].
    pub fn new(
        command_tx: mpsc::Sender<Command>,
        state_rx: watch::Receiver<AppState>,
        serve: &ServeSettings,
    ) -> Self {
        ServerState {
            command_tx,
            state_rx,
            cors_origin: Arc::from(serve.cors_allow_origin.as_str()),
            temp_dir: Arc::from(std::env::temp_dir().as_path()),
            verbose_logging: serve.verbose_logging,
        }
    }

    /// Override the temp directory (tests assert no temp uploads leak, §16.4.1/9).
    pub fn with_temp_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.temp_dir = Arc::from(dir.into().as_path());
        self
    }
}

// ---------------------------------------------------------------------------
// Router construction.
// ---------------------------------------------------------------------------

/// Build the axum [`Router`] with all FR-G10.3 routes. A single `from_fn`
/// middleware applies CORS to **every** response and short-circuits `OPTIONS *`
/// preflights to `204` (FR-G10.3) — this is why the per-method routes don't need
/// their own `OPTIONS` handlers (a `POST`-only route would otherwise `405` an
/// `OPTIONS`). The fallback handles unknown *non-OPTIONS* paths with `404`.
pub fn router(state: ServerState) -> Router {
    let cors_origin = state.cors_origin.clone();
    let verbose = state.verbose_logging;
    Router::new()
        .route("/transcribe", post(handle_transcribe))
        .route("/health", get(handle_health))
        .fallback(any(handle_fallback))
        // Raise axum's 2 MiB default body cap so larger clips aren't rejected
        // (and the connection reset) before the handler runs (see
        // [`MAX_UPLOAD_BYTES`]). Applies to every route; only `/transcribe`
        // carries a body.
        .layer(axum::extract::DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .layer(axum::middleware::from_fn(move |req, next| {
            let origin = cors_origin.clone();
            cors_layer(origin, verbose, req, next)
        }))
        .with_state(state)
}

/// CORS-and-preflight middleware (applied to every route). `OPTIONS` short-
/// circuits to `204` with the preflight headers; all other responses get the
/// three CORS headers appended (FR-G10.3).
///
/// When `verbose` (`serve.verbose_logging`) is on, this also emits a per-request
/// tracing line with **method, path, status, request byte count, and response
/// byte count** — never request/response bodies (§ 6 char-count redaction).
async fn cors_layer(
    origin: Arc<str>,
    verbose: bool,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req.method() == Method::OPTIONS {
        if verbose {
            tracing::debug!(
                method = "OPTIONS",
                path = %req.uri().path(),
                status = StatusCode::NO_CONTENT.as_u16(),
                "serve request (preflight)"
            );
        }
        return apply_cors(StatusCode::NO_CONTENT.into_response(), &origin);
    }
    // Capture redaction-safe request metadata BEFORE consuming the request.
    let (method, path, req_bytes) = if verbose {
        (
            req.method().to_string(),
            req.uri().path().to_string(),
            content_length(req.headers()),
        )
    } else {
        (String::new(), String::new(), None)
    };
    let resp = next.run(req).await;
    if verbose {
        // Response byte count from Content-Length when present (bodies are never
        // logged; we only ever count bytes — § 6).
        let resp_bytes = content_length(resp.headers());
        tracing::debug!(
            method = %method,
            path = %path,
            status = resp.status().as_u16(),
            request_bytes = req_bytes,
            response_bytes = resp_bytes,
            "serve request"
        );
    }
    apply_cors(resp, &origin)
}

/// Parse the `Content-Length` header into a byte count, if present and valid.
/// Used only for redaction-safe verbose logging (never reads the body).
fn content_length(headers: &axum::http::HeaderMap) -> Option<u64> {
    headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

// ---------------------------------------------------------------------------
// CORS helpers (FR-G10.3): exactly the three TS-compatible headers.
// ---------------------------------------------------------------------------

/// Append the three CORS headers (`Allow-Origin` / `Allow-Methods` /
/// `Allow-Headers`) to a response. Applied to *every* response so errors and
/// preflights carry them too (matches the TS `jsonResponse`/OPTIONS behavior).
fn apply_cors(mut resp: Response, origin: &str) -> Response {
    let headers = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(origin) {
        headers.insert("access-control-allow-origin", v);
    }
    headers.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("POST, GET, OPTIONS"),
    );
    headers.insert(
        "access-control-allow-headers",
        HeaderValue::from_static("Content-Type"),
    );
    resp
}

// ---------------------------------------------------------------------------
// GET /health
// ---------------------------------------------------------------------------

/// `GET /health` → `200 { status, version, activeJob }` (FR-G10.3 / §16.4.1/1).
/// `activeJob` is the current busy phase's display name, or `null` when idle.
async fn handle_health(State(st): State<ServerState>) -> Response {
    let phase = st.state_rx.borrow().phase.clone();
    let active_job = if phase.is_busy() {
        serde_json::Value::String(display_state(&phase).to_string())
    } else {
        serde_json::Value::Null
    };
    let body = json!({
        "status": "ok",
        "version": SERVER_VERSION,
        "activeJob": active_job,
    });
    // CORS headers are added by the `cors_layer` middleware for every response.
    (StatusCode::OK, Json(body)).into_response()
}

// ---------------------------------------------------------------------------
// OPTIONS * (and unknown-route fallback)
// ---------------------------------------------------------------------------

/// Catch-all for unknown *non-OPTIONS* paths → `404 { error }` (TS parity).
/// `OPTIONS` is intercepted earlier by [`cors_layer`], so it never reaches here.
async fn handle_fallback() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response()
}

// ---------------------------------------------------------------------------
// POST /transcribe
// ---------------------------------------------------------------------------

/// `POST /transcribe` — the full FR-G10.3 surface. Parses the multipart form,
/// spools `audio` to a temp file (cleaned on all paths), funnels a
/// [`Command::ServeTranscribe`] through the actor, and maps the durable result
/// (or 409 conflict / 5xx failure) to the HTTP response.
async fn handle_transcribe(State(st): State<ServerState>, mut multipart: Multipart) -> Response {
    // --- Parse multipart: `audio` (required) + `projectPath` + `context`. ---
    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut audio_format = AudioFormat::wav();
    let mut project_path: Option<String> = None;
    let mut context: Option<String> = None;

    loop {
        match multipart.next_field().await {
            Ok(Some(field)) => {
                let name = field.name().map(str::to_owned);
                match name.as_deref() {
                    Some("audio") => {
                        let filename = field.file_name().map(str::to_owned);
                        let content_type = field.content_type().map(str::to_owned);
                        let format =
                            AudioFormat::from_upload(filename.as_deref(), content_type.as_deref());
                        match field.bytes().await {
                            Ok(b) => {
                                audio_bytes = Some(b.to_vec());
                                audio_format = format;
                            }
                            Err(e) => {
                                return error_response(
                                    StatusCode::BAD_REQUEST,
                                    &format!("invalid audio field: {e}"),
                                    None,
                                );
                            }
                        }
                    }
                    Some("projectPath") => {
                        if let Ok(t) = field.text().await {
                            let t = t.trim().to_string();
                            if !t.is_empty() {
                                project_path = Some(t);
                            }
                        }
                    }
                    Some("context") => {
                        // FR-G10.3 TS-`serve` parity: a blank/whitespace-only
                        // `context` is treated as absent (TS `context.trim() ?
                        // context : undefined`); otherwise the ORIGINAL untrimmed
                        // value is preserved as the file-mode prior document.
                        if let Ok(t) = field.text().await {
                            if !t.trim().is_empty() {
                                context = Some(t);
                            }
                        }
                    }
                    // Other unknown fields are ignored — the body must still be
                    // drained, which `next_field` does.
                    _ => {
                        let _ = field.bytes().await;
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("malformed multipart body: {e}"),
                    None,
                );
            }
        }
    }

    // FR-G10.3 / §16.4.1/3: missing audio → 400, no session row written.
    let Some(audio) = audio_bytes else {
        return error_response(StatusCode::BAD_REQUEST, "Missing audio file", None);
    };

    // NFR-G8: spool to a temp file cleaned on every return path. The actor takes
    // in-memory bytes, so we read it straight back — the temp file exists only
    // to mirror the TS lifecycle and to bound on-disk residue to one guarded
    // file (proves the §16.4.1/9 cleanup assertion).
    let temp = match TempUpload::write(&st.temp_dir, &audio, audio_format) {
        Ok(t) => t,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("failed to spool audio: {e}"),
                Some("transcribe_failed"),
            );
        }
    };
    let spooled_audio = match temp.read() {
        Ok(b) => b,
        Err(e) => {
            // `temp` drops here → file removed.
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("failed to read spooled audio: {e}"),
                Some("transcribe_failed"),
            );
        }
    };

    // --- Funnel through the actor (single pipeline, FR-G10.2). ---
    let (reply_tx, reply_rx) = oneshot::channel();
    let cmd = Command::ServeTranscribe(ServeTranscribe {
        audio: spooled_audio,
        audio_format,
        project_path,
        context,
        reply: reply_tx,
    });
    if st.command_tx.send(cmd).await.is_err() {
        // Actor gone (shutting down) — temp cleaned by guard on return.
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "server shutting down",
            Some("transcribe_failed"),
        );
    }

    let resp = match reply_rx.await {
        Ok(Ok(ok)) => success_response(ok),
        Ok(Err(err)) => map_actor_error(err),
        Err(_) => {
            // The actor dropped the reply without sending (e.g. shutdown
            // mid-flight). Treat as a pipeline failure.
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "pipeline ended without a result",
                Some("transcribe_failed"),
            )
        }
    };
    // `temp` drops at end of scope → the spooled upload is removed on every path
    // (success, 409, 5xx, cancellation).
    drop(temp);
    resp
}

// ---------------------------------------------------------------------------
// Response mapping.
// ---------------------------------------------------------------------------

/// `200 { rawText, cleanText, status, sessionId }` (FR-G10.3 success shape).
/// Intentionally omits the legacy `text` field (§16.4.1/4).
fn success_response(ok: ServeTranscribeResponse) -> Response {
    let status = match ok.status {
        ServeStatus::Ok => "ok",
        ServeStatus::CleanupFallback => "cleanup_fallback",
    };
    let body = json!({
        "rawText": ok.raw_text,
        "cleanText": ok.clean_text,
        "status": status,
        "sessionId": ok.session_id,
    });
    (StatusCode::OK, Json(body)).into_response()
}

/// Map the actor's pipe-encoded error reply to the right HTTP response.
///
/// The actor encodes two error shapes in [`AppError::Other`]:
/// - 409 conflict: `"recording or transcription already in progress|<state>"`
///   → `409 { error, state }` (FR-G10.2), where `<state>` is the lowercase
///   phase token mapped to its display form (`Transcribing`, …).
/// - pipeline failure: `"<message>|<kind>"` where `kind ∈ {transcribe_failed,
///   cleanup_failed}` → `5xx { error, status: kind }` (FR-G10.3).
fn map_actor_error(err: AppError) -> Response {
    let raw = err.to_string();
    let (message, tail) = split_tail(&raw);

    if message == CONFLICT_MESSAGE {
        // 409 with the current state (FR-G10.2 / §16.4.1/7).
        let state = display_state_from_token(tail);
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": CONFLICT_MESSAGE, "state": state })),
        )
            .into_response();
    }

    // Pipeline failure: the tail is the `status` kind.
    let kind = match tail {
        "cleanup_failed" => "cleanup_failed",
        // transcribe_failed (or any unknown tail) defaults to transcribe_failed.
        _ => "transcribe_failed",
    };
    error_response(StatusCode::INTERNAL_SERVER_ERROR, message, Some(kind))
}

/// The 409 conflict body message, pinned by FR-G10.2 (must match the actor).
const CONFLICT_MESSAGE: &str = "recording or transcription already in progress";

/// Build an error response. `status_kind` is `Some` for `POST /transcribe`
/// pipeline failures (`{ error, status }`, FR-G10.3) and `None` for plain
/// `{ error }` bodies (400 / TS-parity 404).
fn error_response(code: StatusCode, message: &str, status_kind: Option<&str>) -> Response {
    let body = match status_kind {
        Some(kind) => json!({ "error": message, "status": kind }),
        None => json!({ "error": message }),
    };
    (code, Json(body)).into_response()
}

/// Split a pipe-encoded actor error into `(message, tail)` on the **last** `|`.
/// If there is no `|`, the whole string is the message and the tail is empty.
fn split_tail(s: &str) -> (&str, &str) {
    match s.rsplit_once('|') {
        Some((head, tail)) => (head, tail),
        None => (s, ""),
    }
}

// ---------------------------------------------------------------------------
// Phase ↔ display-state mapping (FR-G10.2 `state` / `/health.activeJob`).
// ---------------------------------------------------------------------------

/// Display form of a busy phase for the `409 state` / `health.activeJob` fields
/// (spec shows `"Transcribing"`). Idle/awaiting collapse to `"Idle"` defensively
/// (the server never reports those as an active job).
fn display_state(phase: &crate::domain::state::Phase) -> &'static str {
    use crate::domain::state::Phase;
    match phase {
        Phase::Idle => "Idle",
        Phase::Recording => "Recording",
        Phase::Transcribing => "Transcribing",
        Phase::Cleaning => "Cleaning",
        Phase::CorrectingAwaitingInstructions => "Idle",
        Phase::CorrectingRecordingInstr => "Recording",
        Phase::CorrectingTranscribingInstr => "Transcribing",
        Phase::CorrectingCleaning => "Cleaning",
        Phase::Error => "Error",
    }
}

/// Map the actor's lowercase phase token (from its 409 encoding) to the display
/// form used in the HTTP `state` field. Unknown tokens pass through capitalized.
fn display_state_from_token(token: &str) -> String {
    match token {
        "idle" => "Idle".into(),
        "recording" | "correcting_recording_instr" => "Recording".into(),
        "transcribing" | "correcting_transcribing_instr" => "Transcribing".into(),
        "cleaning" | "correcting_cleaning" => "Cleaning".into(),
        "correcting_awaiting_instructions" => "Idle".into(),
        "error" => "Error".into(),
        other => {
            // Capitalize the first char as a best-effort fallback.
            let mut c = other.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Temp-upload spool guard (NFR-G8): removed on Drop on every path.
// ---------------------------------------------------------------------------

/// A spooled upload temp file that deletes itself on drop. Bounds on-disk
/// residue to one guarded file regardless of the request outcome (§16.4.1/9).
struct TempUpload {
    path: std::path::PathBuf,
}

impl TempUpload {
    /// Write `bytes` to a uniquely-named `shama-serve-*.<format>` in `dir`. On
    /// unix the file is created owner-only (mode `0o600`) **before** any bytes
    /// are written so the spooled audio is never briefly world-readable (NFR-G8
    /// / the FR-G10.4.a no-trust-on-disk stance).
    fn write(
        dir: &std::path::Path,
        bytes: &[u8],
        format: AudioFormat,
    ) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let name = format!(
            "shama-serve-{}-{}.{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple(),
            format.extension
        );
        let path = dir.join(name);

        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            // create_new + mode(0o600): the file is owner-only from creation,
            // and a pre-existing path (uuid collision) is an error rather than a
            // clobber.
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            f.write_all(bytes)?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&path, bytes)?;
        }
        Ok(TempUpload { path })
    }

    /// Read the spooled bytes back (for the in-memory actor payload).
    fn read(&self) -> std::io::Result<Vec<u8>> {
        std::fs::read(&self.path)
    }
}

impl Drop for TempUpload {
    fn drop(&mut self) {
        // Best-effort: a NotFound (already gone) is fine.
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Binding + bind-failure diagnostics (FR-G10.8).
// ---------------------------------------------------------------------------

/// Outcome of attempting to bind the server (FR-G10.8). On success the caller
/// gets the bound [`tokio::net::TcpListener`] (to hand to [`serve`]); on failure
/// it gets a [`BindDiagnostic`] for the Fix-dependencies panel / tray badge.
pub enum BindOutcome {
    /// Bound successfully; serve on this listener.
    Bound(tokio::net::TcpListener),
    /// Bind failed; show this diagnostic (the app keeps running, hotkeys work).
    Failed(BindDiagnostic),
}

/// A bind-failure diagnostic surfaced to the Fix-dependencies panel (FR-G10.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindDiagnostic {
    /// `serve.enabled = false` — the server was not started by request
    /// (§16.4.1/11). Not an error; included so the UI can say "disabled".
    Disabled,
    /// The default port is in use *and* a legacy TS `serve` answered `/health`
    /// with the legacy shape (§16.4.1/12). The panel offers to stop it or keep
    /// the GUI server disabled.
    LegacyTsServe { addr: SocketAddr },
    /// Any other bind failure (port in use by a non-legacy process, permission
    /// denied for a low port, …). Generic diagnostic path (FR-G10.8).
    Generic { addr: SocketAddr, error: String },
    /// The bind **succeeded** on a non-loopback address (`serve.bind_address`
    /// is not `127.0.0.1` / `::1` / a UDS path). Not a failure — the bind is
    /// kept (FR-G10.4.a does not reject) — but a **persistent** Fix-dependencies
    /// entry + tray badge ("HTTP server exposed beyond loopback") is surfaced so
    /// the user knows the API has no auth and is reachable off-host (FR-G10.4.a).
    ExposedBeyondLoopback { addr: String },
}

impl BindDiagnostic {
    /// Human-readable summary for the Fix-dependencies panel.
    pub fn message(&self) -> String {
        match self {
            BindDiagnostic::Disabled => "HTTP server disabled (serve.enabled = false)".into(),
            BindDiagnostic::LegacyTsServe { addr } => {
                format!("legacy TS serve is already running on this port ({addr})")
            }
            BindDiagnostic::Generic { addr, error } => {
                format!("could not bind HTTP server on {addr}: {error}")
            }
            BindDiagnostic::ExposedBeyondLoopback { addr } => {
                format!(
                    "HTTP server exposed beyond loopback ({addr}): anyone on your \
                     network can use this API to transcribe audio with your OpenAI key"
                )
            }
        }
    }
}

/// The startup-notification body for the FR-G10.4.a non-loopback warning. Pinned
/// to the spec wording so the wiring layer posts exactly this text.
pub const EXPOSED_BEYOND_LOOPBACK_NOTICE: &str =
    "anyone on your network can use this API to transcribe audio with your OpenAI key";

/// FR-G10.4.a non-loopback check (pure, unit-testable seam). Returns the
/// persistent [`BindDiagnostic::ExposedBeyondLoopback`] when `serve` is enabled
/// **and** its bind address is not loopback/UDS; otherwise `None`. The wiring
/// layer ([`crate::main`]'s `spawn_server`) calls this **after** a successful
/// bind to (1) `tracing::warn!` naming the address, (2) post the startup notice,
/// and (3) surface the diagnostic — it never rejects the bind (FR-G10.4.a).
pub fn loopback_warning(serve: &ServeSettings) -> Option<BindDiagnostic> {
    if serve.enabled && !serve.is_loopback_bind() {
        Some(BindDiagnostic::ExposedBeyondLoopback {
            addr: serve.bind_address.clone(),
        })
    } else {
        None
    }
}

/// Attempt to bind the server per `[serve]` config (FR-G10.4 / FR-G10.8).
///
/// Returns [`BindOutcome::Failed`] with [`BindDiagnostic::Disabled`] when
/// `serve.enabled = false` (the server simply does not bind, §16.4.1/11).
/// On a bind error against the **default** port, probes `GET /health` on that
/// port: a legacy-TS shape yields [`BindDiagnostic::LegacyTsServe`], anything
/// else yields [`BindDiagnostic::Generic`] (FR-G10.8 / §16.4.1/12).
pub async fn bind(serve: &ServeSettings) -> BindOutcome {
    if !serve.enabled {
        return BindOutcome::Failed(BindDiagnostic::Disabled);
    }
    let addr_str = format!("{}:{}", serve.bind_address, serve.bind_port);
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => {
            return BindOutcome::Failed(BindDiagnostic::Generic {
                addr: default_socket_addr(serve),
                error: format!("invalid bind address {addr_str:?}: {e}"),
            })
        }
    };
    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => BindOutcome::Bound(listener),
        Err(e) => {
            let is_default_port = serve.bind_port == ServeSettings::default().bind_port;
            if is_default_port && probe_legacy_ts_serve(addr).await {
                BindOutcome::Failed(BindDiagnostic::LegacyTsServe { addr })
            } else {
                BindOutcome::Failed(BindDiagnostic::Generic {
                    addr,
                    error: e.to_string(),
                })
            }
        }
    }
}

/// Best-effort `SocketAddr` for diagnostics when the configured string fails to
/// parse (falls back to loopback + the configured port).
fn default_socket_addr(serve: &ServeSettings) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], serve.bind_port))
}

/// Probe `GET http://<addr>/health`; return `true` iff the response is the
/// **legacy TS** shape — `{ "status": ..., "version": ... }` *without* the
/// GUI-only `activeJob` field (FR-G10.8 / §16.4.1/12).
async fn probe_legacy_ts_serve(addr: SocketAddr) -> bool {
    let url = format!("http://{addr}/health");
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(1500))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let Ok(resp) = client.get(&url).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(body) = resp.json::<serde_json::Value>().await else {
        return false;
    };
    is_legacy_health_shape(&body)
}

/// True iff a `/health` JSON body matches the legacy TS shape: has `status` and
/// `version` but **lacks** the GUI-only `activeJob` field (FR-G10.8).
fn is_legacy_health_shape(body: &serde_json::Value) -> bool {
    let obj = match body.as_object() {
        Some(o) => o,
        None => return false,
    };
    obj.contains_key("status") && obj.contains_key("version") && !obj.contains_key("activeJob")
}

/// Serve the router on an already-bound listener until the process exits. Spawn
/// this on the Tokio runtime (L5 wiring); it shares the runtime with the actor.
pub async fn serve(listener: tokio::net::TcpListener, state: ServerState) -> std::io::Result<()> {
    let app = router(state);
    axum::serve(listener, app).await
}

// ===========================================================================
// §16.4.1 `serve` HTTP API compatibility tests (all 12 cases).
//
// The in-process server runs against the PRODUCTION StateActor (spawned on the
// Tokio runtime) with MOCKED TranscriptionBackend + CleanupBackend (Fake*), so
// HTTP-layer behavior is decoupled from real OpenAI/Claude. We bind an ephemeral
// loopback port, drive real HTTP via reqwest, and assert the durable rows in the
// shared HistoryStore.
// ===========================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::{ActorBackends, ActorHandles, SnapshotResolver, StateActor};
    use crate::audio::AudioFormat;
    use crate::backends::{
        AudioBytes, CleanupBackend, CleanupOutcome, FakeCleanup, FakeTranscriber, RawTranscript,
        TranscriptionBackend, TranscriptionContext,
    };
    use crate::config::AppConfig;
    use crate::domain::commands::Command;
    use crate::domain::ids::{Mode, ProjectId};
    use crate::domain::snapshot::RecordingConfigSnapshot;
    use crate::domain::state::{AppState, Phase};
    use crate::error::{AppError, Result};
    use crate::history::models::{SessionMode, SessionStatus};
    use crate::history::store::NoopWipeNotifier;
    use crate::history::HistoryStore;
    use crate::platform::{
        ClipboardBackend, FeedbackSoundBackend, FeedbackSoundEvent, NoticeLevel,
        NotificationBackend,
    };
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    // Extra imports for the live-resolver context cases (below): the production
    // RegistrySnapshotResolver + on-disk voice.json fixtures, so the §4.0.4
    // layering is exercised end-to-end over real HTTP (not the SpyResolver).
    use crate::bootstrap::RegistrySnapshotResolver;
    use crate::domain::snapshot::{FileSource, ResolvedFileSnapshot};
    use crate::projects::ValidProject;
    use std::path::{Path, PathBuf};

    // ---- platform fakes (mirror the actor's, kept local to this module) ----

    #[derive(Default)]
    struct RecordingClipboard {
        last: Mutex<Option<String>>,
    }
    impl ClipboardBackend for RecordingClipboard {
        fn set_text(&self, s: &str) -> Result<()> {
            *self.last.lock().unwrap() = Some(s.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingNotifier {
        messages: Mutex<Vec<(NoticeLevel, String)>>,
    }
    impl NotificationBackend for RecordingNotifier {
        fn notify(&self, level: NoticeLevel, _t: &str, body: &str) {
            self.messages.lock().unwrap().push((level, body.to_string()));
        }
    }

    #[derive(Default)]
    struct NoopSound;
    impl FeedbackSoundBackend for NoopSound {
        fn play(&self, _e: FeedbackSoundEvent, _beep: bool) {}
    }

    /// A resolver that records the `serve_project_path` it was asked to resolve,
    /// and returns a snapshot tagged with that path (so §16.4.1/10 can assert
    /// per-request resolution + project_id NULL for an unregistered path).
    #[derive(Default)]
    struct SpyResolver {
        seen_serve_path: Mutex<Option<Option<String>>>,
    }
    impl SnapshotResolver for SpyResolver {
        fn resolve(
            &self,
            _active: Option<&ProjectId>,
            serve_path: Option<&str>,
        ) -> (RecordingConfigSnapshot, Vec<String>) {
            *self.seen_serve_path.lock().unwrap() = Some(serve_path.map(str::to_string));
            let snap = RecordingConfigSnapshot {
                voice_json_path: serve_path.map(|p| format!("{p}/voice.json")),
                ..Default::default()
            };
            (snap, Vec::new())
        }
    }

    /// A transcriber that blocks until its cancel token fires — keeps the actor
    /// in `Transcribing` so the 409 / hotkey-busy cases (7, 8) are deterministic.
    struct BlockingTranscriber {
        entered: Arc<tokio::sync::Notify>,
    }
    #[async_trait::async_trait]
    impl TranscriptionBackend for BlockingTranscriber {
        async fn transcribe(
            &self,
            _a: AudioBytes,
            _c: &TranscriptionContext<'_>,
            cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            self.entered.notify_one();
            cancel.cancelled().await;
            Err(AppError::Cancelled)
        }
    }

    #[derive(Default)]
    struct CapturingFormatTranscriber {
        seen: Mutex<Vec<AudioFormat>>,
    }
    #[async_trait::async_trait]
    impl TranscriptionBackend for CapturingFormatTranscriber {
        async fn transcribe(
            &self,
            _a: AudioBytes,
            c: &TranscriptionContext<'_>,
            _cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            self.seen.lock().unwrap().push(c.audio_format);
            Ok(RawTranscript("hello world".into()))
        }
    }

    // ---- a running-actor harness (server tests need the spawned run loop) ----

    struct Server {
        base: String,
        store: HistoryStore,
        command_tx: mpsc::Sender<Command>,
        notifier: Arc<RecordingNotifier>,
        resolver: Arc<SpyResolver>,
        /// Owns the tempdir for the spawned actor/server task lifetime.
        _tmp: tempfile::TempDir,
        _state_rx: watch::Receiver<AppState>,
    }

    struct ServerBuilder {
        transcription: Arc<dyn TranscriptionBackend>,
        cleanup: Arc<dyn CleanupBackend>,
    }

    impl ServerBuilder {
        fn new() -> Self {
            ServerBuilder {
                transcription: Arc::new(FakeTranscriber::returning("hello world")),
                cleanup: Arc::new(FakeCleanup::returning(CleanupOutcome::Ok {
                    text: "Hello, world.".into(),
                })),
            }
        }
        fn transcription(mut self, t: Arc<dyn TranscriptionBackend>) -> Self {
            self.transcription = t;
            self
        }
        fn cleanup(mut self, c: Arc<dyn CleanupBackend>) -> Self {
            self.cleanup = c;
            self
        }

        async fn start(self) -> Server {
            // Real store on a tempdir.
            let tmp = tempfile::tempdir().unwrap();
            let db = tmp.path().join("history.sqlite");
            let wal = tmp.path().join("history.sqlite-wal");
            let shm = tmp.path().join("history.sqlite-shm");
            let store = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
                .await
                .unwrap()
                .0;

            let notifier = Arc::new(RecordingNotifier::default());
            let resolver = Arc::new(SpyResolver::default());
            let backends = ActorBackends {
                transcription: self.transcription,
                cleanup: self.cleanup,
                clipboard: Arc::new(RecordingClipboard::default()),
                notification: notifier.clone(),
                feedback: Arc::new(NoopSound),
                snapshot_resolver: resolver.clone(),
                audio_capture: None, // serve supplies pre-formed encoded audio
            };
            let (actor, handles): (StateActor, ActorHandles) = StateActor::new(
                backends,
                store.clone(),
                AppConfig::default(),
                AppState::default(),
            );
            let command_tx = handles.command_tx.clone();
            let state_rx = handles.state_rx.clone();
            // Spawn the real run loop on the Tokio runtime.
            tokio::spawn(actor.run());

            // Build the server state, isolating temp uploads in the tempdir so the
            // cleanup assertion (case 9) is scoped.
            // The running-server harness binds an ephemeral port directly (the
            // `serve.enabled = false` short-circuit is covered separately in
            // case 11 via `bind`), so this config is always enabled.
            let serve_dir = tmp.path().join("serve-tmp");
            let serve_cfg = ServeSettings::default();
            let st = ServerState::new(command_tx.clone(), state_rx.clone(), &serve_cfg)
                .with_temp_dir(&serve_dir);

            // Bind an ephemeral loopback port and serve.
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0u16))
                .await
                .unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(super::serve(listener, st));

            Server {
                base: format!("http://{addr}"),
                store,
                command_tx,
                notifier,
                resolver,
                _tmp: tmp,
                _state_rx: state_rx,
            }
        }
    }

    impl Server {
        fn client() -> reqwest::Client {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap()
        }
        /// Count sessions persisted (newest-first list, generous limit).
        async fn session_count(&self) -> usize {
            self.store.list_history(None, 1000, 0).await.unwrap().len()
        }
        /// Build a multipart form with an `audio` part (+ optional projectPath).
        fn audio_form(project_path: Option<&str>) -> reqwest::multipart::Form {
            let mut form =
                Self::audio_form_with("clip.wav", "audio/wav", b"RIFFfake-wav-bytes".to_vec());
            if let Some(p) = project_path {
                form = form.text("projectPath", p.to_string());
            }
            form
        }

        fn audio_form_with(
            filename: &'static str,
            mime: &'static str,
            bytes: Vec<u8>,
        ) -> reqwest::multipart::Form {
            let part = reqwest::multipart::Part::bytes(bytes)
                .file_name(filename)
                .mime_str(mime)
                .unwrap();
            reqwest::multipart::Form::new().part("audio", part)
        }
    }

    // A clip larger than axum's 2 MiB default body limit must still be accepted
    // (regression: longer dictations were rejected with a connection reset that
    // a client `fetch` reported as an opaque "fetch failed", losing the audio
    // with no history row). The body is well over 2 MiB but under
    // [`MAX_UPLOAD_BYTES`]; the fake transcriber ignores the bytes.
    #[tokio::test]
    async fn post_transcribe_accepts_clip_larger_than_axum_default_limit() {
        let srv = ServerBuilder::new().start().await;
        let big = vec![0u8; 3 * 1024 * 1024]; // 3 MiB > axum's 2 MiB default
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form_with("clip.webm", "audio/webm", big))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], "ok");
        // A durable session row was written (proves it reached the pipeline).
        assert_eq!(srv.session_count().await, 1);
    }

    #[tokio::test]
    async fn post_transcribe_preserves_webm_upload_format() {
        let transcriber = Arc::new(CapturingFormatTranscriber::default());
        let srv = ServerBuilder::new()
            .transcription(transcriber.clone())
            .start()
            .await;

        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form_with(
                "recording.webm",
                "audio/webm",
                vec![0x1a, 0x45, 0xdf, 0xa3],
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);

        let seen = transcriber.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![AudioFormat::from_upload(
                Some("recording.webm"),
                Some("audio/webm")
            )]
        );
    }

    // =====================================================================
    // Case 1: GET /health → 200 { status:"ok", version, activeJob:null } idle.
    // =====================================================================
    #[tokio::test]
    async fn case01_health_idle() {
        let srv = ServerBuilder::new().start().await;
        let resp = Server::client()
            .get(format!("{}/health", srv.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        // CORS header present on health too.
        assert_eq!(
            resp.headers().get("access-control-allow-origin").unwrap(),
            "*"
        );
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["version"], SERVER_VERSION);
        assert!(body["activeJob"].is_null());
        // It is NOT the legacy shape (has activeJob).
        assert!(!is_legacy_health_shape(&body));
    }

    // =====================================================================
    // Case 2: OPTIONS /transcribe → preflight headers (FR-G10.3).
    // =====================================================================
    #[tokio::test]
    async fn case02_options_preflight_headers() {
        let srv = ServerBuilder::new().start().await;
        let resp = Server::client()
            .request(reqwest::Method::OPTIONS, format!("{}/transcribe", srv.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 204);
        let h = resp.headers();
        assert_eq!(h.get("access-control-allow-origin").unwrap(), "*");
        assert_eq!(
            h.get("access-control-allow-methods").unwrap(),
            "POST, GET, OPTIONS"
        );
        assert_eq!(h.get("access-control-allow-headers").unwrap(), "Content-Type");
    }

    // =====================================================================
    // Case 3: POST /transcribe missing audio → 400 { error }, no row.
    // =====================================================================
    #[tokio::test]
    async fn case03_missing_audio_400_no_row() {
        let srv = ServerBuilder::new().start().await;
        // A multipart body with only a stray field, no `audio`.
        let form = reqwest::multipart::Form::new().text("projectPath", "/tmp/x");
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(form)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body.get("error").is_some());
        // No legacy `text`, and no session row written.
        assert_eq!(srv.session_count().await, 0);
    }

    // =====================================================================
    // Case 4: POST /transcribe happy path → 200 GUI shape; mode=serve ok row.
    // =====================================================================
    #[tokio::test]
    async fn case04_happy_path_gui_shape() {
        let srv = ServerBuilder::new().start().await;
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["rawText"], "hello world");
        assert_eq!(body["cleanText"], "Hello, world.");
        assert_eq!(body["status"], "ok");
        let sid = body["sessionId"].as_i64().unwrap();
        assert!(sid > 0);
        // Intentionally NOT the legacy `{ text }` shape.
        assert!(body.get("text").is_none());

        // Session persisted with mode='serve', status='ok'.
        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.mode, SessionMode::Serve);
        assert_eq!(session.status, SessionStatus::Ok);
        assert_eq!(session.clean_text.as_deref(), Some("Hello, world."));
    }

    // =====================================================================
    // FR-G10.3 TS-`serve` parity: the `context` form field drives file-mode
    // cleanup; a blank/whitespace-only value normalizes to absent (normal mode).
    // Asserted on the durable `prompt_inputs_json` (the backend re-derives the
    // same selection), so it holds even with the mocked cleanup backend.
    // =====================================================================
    async fn persisted_prompt_inputs(
        srv: &Server,
        sid: i64,
    ) -> crate::domain::prompt::PersistedPromptInputs {
        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        serde_json::from_str(session.prompt_inputs_json.as_deref().unwrap()).unwrap()
    }

    async fn post_with_context(srv: &Server, context: &str) -> i64 {
        let part = reqwest::multipart::Part::bytes(b"RIFFfake-wav-bytes".to_vec())
            .file_name("clip.wav")
            .mime_str("audio/wav")
            .unwrap();
        let form = reqwest::multipart::Form::new()
            .part("audio", part)
            .text("context", context.to_string());
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(form)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        body["sessionId"].as_i64().unwrap()
    }

    #[tokio::test]
    async fn context_form_field_triggers_file_mode_cleanup() {
        let srv = ServerBuilder::new().start().await;
        let sid = post_with_context(&srv, "# Spec\n\nThe earlier section.").await;
        let pi = persisted_prompt_inputs(&srv, sid).await;
        assert_eq!(
            pi.cleanup_system_prompt,
            crate::prompts::file_mode::FILE_MODE_CLEANUP_SYSTEM_PROMPT
        );
        assert!(pi.cleanup_prompt.contains(
            "Prior document content (continue from where this ends):\n<prior-output>\n# Spec\n\nThe earlier section.\n</prior-output>"
        ));
    }

    #[tokio::test]
    async fn blank_context_form_field_stays_normal_cleanup() {
        let srv = ServerBuilder::new().start().await;
        // Whitespace-only `context` ⇒ treated as absent (TS `context.trim()`).
        let sid = post_with_context(&srv, "   \n\t  ").await;
        let pi = persisted_prompt_inputs(&srv, sid).await;
        assert_eq!(pi.cleanup_system_prompt, crate::prompts::CLEANUP_SYSTEM_PROMPT);
        assert!(!pi.cleanup_prompt.contains("<prior-output>"));
    }

    // =====================================================================
    // Case 5: cleanup-fallback → 200 status:"cleanup_fallback"; fallback row.
    // =====================================================================
    #[tokio::test]
    async fn case05_cleanup_fallback() {
        let srv = ServerBuilder::new()
            .cleanup(Arc::new(FakeCleanup::returning(CleanupOutcome::Fallback {
                text: "ignored".into(),
                error: "claude exited 1".into(),
            })))
            .start()
            .await;
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], "cleanup_fallback");
        // On fallback, cleanText carries the raw transcript (§5.3).
        assert_eq!(body["cleanText"], "hello world");
        let sid = body["sessionId"].as_i64().unwrap();
        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.status, SessionStatus::CleanupFallback);
    }

    // =====================================================================
    // Case 6: transcription failure → 5xx { error, status:"transcribe_failed" }.
    // =====================================================================
    #[tokio::test]
    async fn case06_transcription_failure_5xx() {
        let srv = ServerBuilder::new()
            .transcription(Arc::new(FakeTranscriber::failing("openai 500")))
            .start()
            .await;
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_server_error(), "expected 5xx");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["error"].as_str().unwrap().contains("openai 500"));
        assert_eq!(body["status"], "transcribe_failed");
        // A transcribe_failed diagnostic row exists.
        let rows = srv.store.list_history(None, 10, 0).await.unwrap();
        assert!(rows
            .iter()
            .any(|r| r.session.status == SessionStatus::TranscribeFailed));
    }

    // =====================================================================
    // Case 7: POST while pipeline active → 409 { error, state:"Transcribing" }.
    // =====================================================================
    #[tokio::test]
    async fn case07_conflict_409_while_busy() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let srv = ServerBuilder::new()
            .transcription(Arc::new(BlockingTranscriber {
                entered: entered.clone(),
            }))
            .start()
            .await;

        // Drive the actor into Transcribing via a hotkey-style recording on a
        // SEPARATE channel (the command sender), with injected audio. We cannot
        // inject audio over the channel, so we use a serve request to occupy the
        // pipeline (it blocks in BlockingTranscriber), then fire a 2nd request.
        let occupy = {
            let base = srv.base.clone();
            tokio::spawn(async move {
                let _ = Server::client()
                    .post(format!("{base}/transcribe"))
                    .multipart(Server::audio_form(None))
                    .send()
                    .await;
            })
        };
        // Wait until the transcriber is actually in-flight (Transcribing).
        entered.notified().await;

        // Second concurrent request must be refused with 409 + state.
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 409);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["error"], CONFLICT_MESSAGE);
        assert_eq!(body["state"], "Transcribing");

        // Only the first (still-running) pipeline exists; no 2nd session yet.
        // Cancel the occupying pipeline so the test ends cleanly.
        let _ = srv.command_tx.send(Command::Cancel).await;
        let _ = occupy.await;
        // The cancelled first pipeline writes at most one (cancelled) row; the
        // refused second request wrote none.
        assert!(srv.session_count().await <= 1);
    }

    // =====================================================================
    // Case 8: hotkey rejected while serve pipeline active (§5.3 notification).
    // =====================================================================
    #[tokio::test]
    async fn case08_hotkey_rejected_while_serve_active() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let srv = ServerBuilder::new()
            .transcription(Arc::new(BlockingTranscriber {
                entered: entered.clone(),
            }))
            .start()
            .await;
        let occupy = {
            let base = srv.base.clone();
            tokio::spawn(async move {
                let _ = Server::client()
                    .post(format!("{base}/transcribe"))
                    .multipart(Server::audio_form(None))
                    .send()
                    .await;
            })
        };
        entered.notified().await;

        // Simulate a hotkey press (StartRecording) while the serve pipeline runs.
        srv.command_tx
            .send(Command::StartRecording(Mode::Clipboard))
            .await
            .unwrap();
        // The occupying pipeline is in `Transcribing`, so per the §5.3 table the
        // ignored-hotkey notice is "still processing" (FR-G10.2 cites both
        // "recording in progress"/"still processing" depending on the phase).
        let busy_notice = |m: &str| m == "still processing" || m == "recording in progress";
        let mut posted = false;
        for _ in 0..100 {
            if srv
                .notifier
                .messages
                .lock()
                .unwrap()
                .iter()
                .any(|(_, m)| busy_notice(m))
            {
                posted = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            posted,
            "hotkey during serve pipeline must post the §5.3 busy notification"
        );

        let _ = srv.command_tx.send(Command::Cancel).await;
        let _ = occupy.await;
    }

    // =====================================================================
    // Case 9: temp-file cleanup after success, error, and cancellation.
    // =====================================================================
    #[tokio::test]
    async fn case09_temp_files_cleaned_on_all_paths() {
        // We assert against the server's isolated spool dir. Recreate the server
        // builder inline so we know the serve-tmp path.
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("history.sqlite");
        let wal = tmp.path().join("history.sqlite-wal");
        let shm = tmp.path().join("history.sqlite-shm");
        let store = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap()
            .0;

        // Scripted: first request succeeds, second fails transcription.
        struct ToggleTranscriber {
            fail: std::sync::atomic::AtomicBool,
        }
        #[async_trait::async_trait]
        impl TranscriptionBackend for ToggleTranscriber {
            async fn transcribe(
                &self,
                _a: AudioBytes,
                _c: &TranscriptionContext<'_>,
                _cancel: CancellationToken,
            ) -> Result<RawTranscript> {
                if self.fail.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    Err(AppError::Transcription("boom".into()))
                } else {
                    Ok(RawTranscript("ok".into()))
                }
            }
        }

        let backends = ActorBackends {
            transcription: Arc::new(ToggleTranscriber {
                fail: std::sync::atomic::AtomicBool::new(false),
            }),
            cleanup: Arc::new(FakeCleanup::returning(CleanupOutcome::Ok {
                text: "Clean.".into(),
            })),
            clipboard: Arc::new(RecordingClipboard::default()),
            notification: Arc::new(RecordingNotifier::default()),
            feedback: Arc::new(NoopSound),
            snapshot_resolver: Arc::new(SpyResolver::default()),
            audio_capture: None, // serve supplies pre-formed encoded audio
        };
        let (actor, handles): (StateActor, ActorHandles) = StateActor::new(
            backends,
            store.clone(),
            AppConfig::default(),
            AppState::default(),
        );
        tokio::spawn(actor.run());

        let serve_dir = tmp.path().join("serve-tmp");
        let st = ServerState::new(
            handles.command_tx.clone(),
            handles.state_rx.clone(),
            &ServeSettings::default(),
        )
        .with_temp_dir(&serve_dir);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0u16))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(super::serve(listener, st));
        let base = format!("http://{addr}");

        let client = Server::client();
        // Success path.
        let r1 = client
            .post(format!("{base}/transcribe"))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), 200);
        // Error path.
        let r2 = client
            .post(format!("{base}/transcribe"))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert!(r2.status().is_server_error());

        // After both paths, the spool dir holds no temp uploads (drop guard).
        let residue = std::fs::read_dir(&serve_dir)
            .map(|rd| rd.filter_map(|e| e.ok()).count())
            .unwrap_or(0);
        assert_eq!(residue, 0, "spooled temp uploads must be cleaned on all paths");
    }

    // =====================================================================
    // Case 10: projectPath resolution — registered vs unregistered.
    // =====================================================================
    #[tokio::test]
    async fn case10_project_path_resolution() {
        let srv = ServerBuilder::new().start().await;

        // Unregistered path: the resolver builds a per-request snapshot from the
        // path (it carries voice_json_path), the registry is NOT mutated, and
        // the session row has project_id = NULL (FR-G10.6).
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form(Some("/some/unregistered/project")))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let sid = resp.json::<serde_json::Value>().await.unwrap()["sessionId"]
            .as_i64()
            .unwrap();

        // The resolver was asked to resolve the supplied serve path (not the
        // active project).
        let seen = srv.resolver.seen_serve_path.lock().unwrap().clone();
        assert_eq!(seen, Some(Some("/some/unregistered/project".to_string())));

        // The persisted session has project_id = NULL but the snapshot carries
        // the voice.json path for the history "serve path" hint (FR-G10.6/10.7).
        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        assert!(session.project_id.is_none());
        let snap: RecordingConfigSnapshot =
            serde_json::from_str(session.config_snapshot_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            snap.voice_json_path.as_deref(),
            Some("/some/unregistered/project/voice.json")
        );
    }

    // =====================================================================
    // Case 11: serve.enabled = false → no bind; /health connection-refused.
    // =====================================================================
    #[tokio::test]
    async fn case11_disabled_does_not_bind() {
        // `bind` with enabled=false returns the Disabled diagnostic and never
        // produces a listener — nothing to connect to. An ephemeral port (0)
        // ensures no collision even if a bind were attempted; the point is that
        // `bind` short-circuits before binding.
        let cfg = ServeSettings {
            enabled: false,
            bind_port: 0,
            ..Default::default()
        };
        match bind(&cfg).await {
            BindOutcome::Failed(BindDiagnostic::Disabled) => {}
            other => panic!("expected Disabled, got a bound/other outcome: {:?}", matches!(other, BindOutcome::Bound(_))),
        }

        // And hotkeys still work: build the actor WITHOUT a server and drive a
        // command through it (proves the server being off doesn't gate the actor).
        let tmp = tempfile::tempdir().unwrap();
        let store = HistoryStore::open_at(
            tmp.path().join("h.sqlite"),
            tmp.path().join("h.sqlite-wal"),
            tmp.path().join("h.sqlite-shm"),
            Arc::new(NoopWipeNotifier),
        )
        .await
        .unwrap()
        .0;
        let backends = ActorBackends {
            transcription: Arc::new(FakeTranscriber::returning("x")),
            cleanup: Arc::new(FakeCleanup::returning(CleanupOutcome::Ok { text: "X.".into() })),
            clipboard: Arc::new(RecordingClipboard::default()),
            notification: Arc::new(RecordingNotifier::default()),
            feedback: Arc::new(NoopSound),
            snapshot_resolver: Arc::new(SpyResolver::default()),
            audio_capture: None, // serve supplies pre-formed encoded audio
        };
        let (actor, handles): (StateActor, ActorHandles) =
            StateActor::new(backends, store, AppConfig::default(), AppState::default());
        let tx = handles.command_tx.clone();
        let mut rx = handles.state_rx.clone();
        tokio::spawn(actor.run());
        tx.send(Command::StartRecording(Mode::Clipboard))
            .await
            .unwrap();
        // The actor processed the hotkey (phase advanced to Recording).
        let mut became_recording = false;
        for _ in 0..100 {
            if rx.borrow_and_update().phase == Phase::Recording {
                became_recording = true;
                break;
            }
            let _ = tokio::time::timeout(std::time::Duration::from_millis(20), rx.changed()).await;
        }
        assert!(became_recording, "hotkeys must work with the server disabled");
    }

    // =====================================================================
    // Case 12: default-port collision with legacy TS serve → specific message.
    // =====================================================================
    #[tokio::test]
    async fn case12_legacy_ts_serve_collision_diagnostic() {
        // Stand up a fake "legacy TS serve" on the DEFAULT port that answers
        // /health with the legacy shape ({status,version}, NO activeJob). If the
        // default port is unavailable on this machine we skip (CI hygiene).
        let default_port = ServeSettings::default().bind_port;
        let legacy = Router::new().route(
            "/health",
            get(|| async {
                Json(json!({ "status": "ok", "version": "1.0.0" }))
            }),
        );
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", default_port)).await {
            Ok(l) => l,
            Err(_) => {
                eprintln!("default port {default_port} unavailable; skipping case12");
                return;
            }
        };
        tokio::spawn(async move {
            let _ = axum::serve(listener, legacy).await;
        });

        // Now our bind() against the default port must fail AND detect legacy TS.
        let cfg = ServeSettings::default(); // default port, enabled
        match bind(&cfg).await {
            BindOutcome::Failed(BindDiagnostic::LegacyTsServe { .. }) => {}
            BindOutcome::Failed(BindDiagnostic::Generic { error, .. }) => {
                panic!("expected LegacyTsServe diagnostic, got generic: {error}")
            }
            BindOutcome::Failed(BindDiagnostic::Disabled) => panic!("unexpected Disabled"),
            BindOutcome::Failed(BindDiagnostic::ExposedBeyondLoopback { .. }) => {
                // `bind` never emits this — it is produced only by
                // `loopback_warning` after a successful bind (FR-G10.4.a).
                panic!("bind must not emit ExposedBeyondLoopback")
            }
            BindOutcome::Bound(_) => {
                // The legacy server somehow wasn't holding the port; inconclusive.
                eprintln!("bind unexpectedly succeeded; skipping case12 assertion");
            }
        }
    }

    // ---- extra unit coverage for the pure mapping helpers ----

    #[test]
    fn legacy_health_shape_detection() {
        assert!(is_legacy_health_shape(
            &json!({ "status": "ok", "version": "1.0.0" })
        ));
        // GUI shape has activeJob → not legacy.
        assert!(!is_legacy_health_shape(
            &json!({ "status": "ok", "version": "x", "activeJob": null })
        ));
        assert!(!is_legacy_health_shape(&json!({ "status": "ok" })));
        assert!(!is_legacy_health_shape(&json!("not an object")));
    }

    #[test]
    fn conflict_error_maps_to_409_with_capitalized_state() {
        let err = AppError::Other(format!("{CONFLICT_MESSAGE}|transcribing"));
        let resp = map_actor_error(err);
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn split_tail_splits_on_last_pipe() {
        assert_eq!(split_tail("a|b|c"), ("a|b", "c"));
        assert_eq!(split_tail("nopipe"), ("nopipe", ""));
    }

    #[test]
    fn display_state_token_capitalizes() {
        assert_eq!(display_state_from_token("transcribing"), "Transcribing");
        assert_eq!(display_state_from_token("recording"), "Recording");
        assert_eq!(display_state_from_token("cleaning"), "Cleaning");
        assert_eq!(
            display_state_from_token("correcting_transcribing_instr"),
            "Transcribing"
        );
    }

    #[test]
    fn bind_diagnostic_messages_are_human_readable() {
        let d = BindDiagnostic::LegacyTsServe {
            addr: "127.0.0.1:7880".parse().unwrap(),
        };
        assert!(d.message().contains("legacy TS serve"));
        let g = BindDiagnostic::Generic {
            addr: "127.0.0.1:7880".parse().unwrap(),
            error: "address in use".into(),
        };
        assert!(g.message().contains("could not bind"));
        // FR-G10.4.a: the exposed-beyond-loopback message names the addr and
        // carries the network-exposure wording.
        let e = BindDiagnostic::ExposedBeyondLoopback {
            addr: "0.0.0.0".into(),
        };
        assert!(e.message().contains("exposed beyond loopback"));
        assert!(e.message().contains("0.0.0.0"));
        assert!(e.message().contains(EXPOSED_BEYOND_LOOPBACK_NOTICE));
    }

    // =====================================================================
    // FR-G10.4.a: non-loopback bind → ExposedBeyondLoopback diagnostic;
    // loopback / UDS / disabled → none. (The bind is never rejected; this is
    // the pure seam the wiring layer uses to warn + notify + surface.)
    // =====================================================================
    #[test]
    fn non_loopback_bind_yields_exposed_diagnostic() {
        let serve = ServeSettings {
            bind_address: "0.0.0.0".into(),
            ..Default::default()
        };
        match loopback_warning(&serve) {
            Some(BindDiagnostic::ExposedBeyondLoopback { addr }) => assert_eq!(addr, "0.0.0.0"),
            other => panic!("expected ExposedBeyondLoopback, got {other:?}"),
        }
    }

    #[test]
    fn loopback_and_uds_and_disabled_yield_no_warning() {
        // Default loopback 127.0.0.1 → none.
        assert!(loopback_warning(&ServeSettings::default()).is_none());
        // ::1 → none.
        assert!(loopback_warning(&ServeSettings {
            bind_address: "::1".into(),
            ..Default::default()
        })
        .is_none());
        // UDS path → none.
        assert!(loopback_warning(&ServeSettings {
            bind_address: "/tmp/shama.sock".into(),
            ..Default::default()
        })
        .is_none());
        // Disabled server never warns, even on a non-loopback address.
        assert!(loopback_warning(&ServeSettings {
            enabled: false,
            bind_address: "0.0.0.0".into(),
            ..Default::default()
        })
        .is_none());
    }

    // =====================================================================
    // Live context-resolution cases (FR-G10.6 / § 4.0.4).
    //
    // The §16.4.1 cases above inject a `SpyResolver`, which short-circuits the
    // real § 4.0.4 layering. These cases instead wire the PRODUCTION
    // `RegistrySnapshotResolver` (exactly as `main::build_services` does) over a
    // real loopback port, with on-disk global + per-project `voice.json`
    // fixtures, and drive real HTTP. They assert the durable
    // `config_snapshot_json` the actor persisted — i.e. the exact resolved
    // context a `serve` client's request produced — proving: global inheritance,
    // global→local accumulation + ordering, dedup by resolved absolute path,
    // scalar local-wins / global-fallback, per-request project isolation, and
    // the `project_id = NULL` / per-request-snapshot rule (FR-G10.6).
    //
    // Transcription + cleanup are faked (no OpenAI/Claude) — everything else is
    // production wiring.
    // =====================================================================

    /// On-disk `voice.json` fixture tree for the live-resolver cases.
    ///
    /// ```text
    /// <root>/global/voice.json      contextFile=global-ctx.md, vocabularyFile=<shared>, claudeModel=global-model
    /// <root>/global/global-ctx.md   "GLOBAL CONTEXT"
    /// <root>/shared/shared-vocab.txt "sharedterm"   (referenced by global AND alpha → dedup)
    /// <root>/alpha/voice.json       contextFile=alpha-ctx.md, vocabularyFile=<shared>, claudeModel=alpha-model
    /// <root>/alpha/alpha-ctx.md     "ALPHA CONTEXT"
    /// <root>/beta/voice.json        contextFile=beta-ctx.md   (no vocab / no model → inherit global)
    /// <root>/beta/beta-ctx.md       "BETA CONTEXT"
    /// ```
    struct Fixtures {
        dir: tempfile::TempDir,
    }

    impl Fixtures {
        fn create() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();

            let shared_vocab = root.join("shared/shared-vocab.txt");
            write_file(&shared_vocab, "sharedterm");
            write_file(&root.join("global/global-ctx.md"), "GLOBAL CONTEXT");
            write_file(&root.join("alpha/alpha-ctx.md"), "ALPHA CONTEXT");
            write_file(&root.join("beta/beta-ctx.md"), "BETA CONTEXT");

            // Both global and alpha point vocabularyFile at the SAME absolute file
            // so the resolver dedupes them to one entry (global wins, first).
            let shared_abs = shared_vocab.to_string_lossy().into_owned();
            write_file(
                &root.join("global/voice.json"),
                &serde_json::json!({
                    "contextFile": "global-ctx.md",
                    "vocabularyFile": shared_abs.as_str(),
                    "claudeModel": "global-model",
                })
                .to_string(),
            );
            write_file(
                &root.join("alpha/voice.json"),
                &serde_json::json!({
                    "contextFile": "alpha-ctx.md",
                    "vocabularyFile": shared_abs.as_str(),
                    "claudeModel": "alpha-model",
                })
                .to_string(),
            );
            // beta omits vocabularyFile + claudeModel → must inherit from global.
            write_file(
                &root.join("beta/voice.json"),
                &serde_json::json!({ "contextFile": "beta-ctx.md" }).to_string(),
            );

            Fixtures { dir }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }
        fn global_voice_json(&self) -> PathBuf {
            self.root().join("global/voice.json")
        }
        fn alpha_dir(&self) -> String {
            self.root().join("alpha").to_string_lossy().into_owned()
        }
        fn beta_dir(&self) -> String {
            self.root().join("beta").to_string_lossy().into_owned()
        }
        /// Registered projects (mirrors a populated registry). `serve` never
        /// consults these — it reads `<projectPath>/voice.json` directly — so
        /// their presence is exactly why a serve session's `project_id` stays
        /// NULL despite the projects being registered (FR-G10.6).
        fn projects(&self) -> Vec<ValidProject> {
            vec![
                ValidProject {
                    id: "alpha".into(),
                    name: "Alpha".into(),
                    voice_json_path: self.root().join("alpha/voice.json"),
                },
                ValidProject {
                    id: "beta".into(),
                    name: "Beta".into(),
                    voice_json_path: self.root().join("beta/voice.json"),
                },
            ]
        }
    }

    fn write_file(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// A live server backed by the production resolver. Holds the store (for
    /// durable assertions) and the tempdir guards for the server + fixtures.
    struct LiveServer {
        base: String,
        store: HistoryStore,
        _tmp: tempfile::TempDir,
        _fixtures: Fixtures,
    }

    impl LiveServer {
        /// Stand up server + actor + `RegistrySnapshotResolver` (global layer at
        /// `fixtures.global_voice_json()`, registry = `fixtures.projects()`).
        async fn start(fixtures: Fixtures) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let store = HistoryStore::open_at(
                tmp.path().join("history.sqlite"),
                tmp.path().join("history.sqlite-wal"),
                tmp.path().join("history.sqlite-shm"),
                Arc::new(NoopWipeNotifier),
            )
            .await
            .unwrap()
            .0;

            // The PRODUCTION resolver — same type main.rs wires (bootstrap.rs).
            let resolver = Arc::new(RegistrySnapshotResolver::new(
                fixtures.global_voice_json(),
                AppConfig::default(),
                Arc::new(std::sync::RwLock::new(fixtures.projects())),
            ));

            let backends = ActorBackends {
                transcription: Arc::new(FakeTranscriber::returning("hello world")),
                cleanup: Arc::new(FakeCleanup::returning(CleanupOutcome::Ok {
                    text: "Hello, world.".into(),
                })),
                clipboard: Arc::new(RecordingClipboard::default()),
                notification: Arc::new(RecordingNotifier::default()),
                feedback: Arc::new(NoopSound),
                snapshot_resolver: resolver,
                audio_capture: None,
            };
            let (actor, handles): (StateActor, ActorHandles) = StateActor::new(
                backends,
                store.clone(),
                AppConfig::default(),
                AppState::default(),
            );
            let command_tx = handles.command_tx.clone();
            let state_rx = handles.state_rx.clone();
            tokio::spawn(actor.run());

            let serve_dir = tmp.path().join("serve-tmp");
            let st = ServerState::new(command_tx, state_rx, &ServeSettings::default())
                .with_temp_dir(&serve_dir);
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0u16))
                .await
                .unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(super::serve(listener, st));

            LiveServer {
                base: format!("http://{addr}"),
                store,
                _tmp: tmp,
                _fixtures: fixtures,
            }
        }

        /// POST `/transcribe` (optionally with `projectPath`) and return the
        /// persisted session id (asserting a 200 GUI-shape response).
        async fn transcribe(&self, project_path: Option<&str>) -> i64 {
            let resp = Server::client()
                .post(format!("{}/transcribe", self.base))
                .multipart(Server::audio_form(project_path))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200, "serve transcribe should succeed");
            resp.json::<serde_json::Value>().await.unwrap()["sessionId"]
                .as_i64()
                .unwrap()
        }

        /// Load + deserialize the durable `config_snapshot_json` for a session —
        /// the resolved context the actor actually fed to the pipeline.
        async fn snapshot(&self, session_id: i64) -> RecordingConfigSnapshot {
            let session = self.store.get_session(session_id).await.unwrap().unwrap();
            serde_json::from_str(session.config_snapshot_json.as_deref().unwrap()).unwrap()
        }
    }

    /// Project a file list to `(source, contents)` pairs for order-sensitive
    /// assertions (paths are canonicalized to /private/… on macOS, so we assert
    /// on the layer + contents, which are unambiguous).
    fn layered(files: &[ResolvedFileSnapshot]) -> Vec<(FileSource, Option<&str>)> {
        files
            .iter()
            .map(|f| (f.source, f.contents.as_deref()))
            .collect()
    }

    // ---------------------------------------------------------------------
    // Live-A: projectPath=alpha — global inherited + local appended (ordered),
    // vocab deduped by absolute path (global wins), scalar local-wins.
    // ---------------------------------------------------------------------
    #[tokio::test]
    async fn live_alpha_inherits_global_appends_local_dedups_and_overrides_scalar() {
        let srv = LiveServer::start(Fixtures::create()).await;
        let alpha = srv._fixtures.alpha_dir();
        let sid = srv.transcribe(Some(alpha.as_str())).await;
        let snap = srv.snapshot(sid).await;

        // contextFile: global layer first, local appended (§ 4.0.4 order).
        assert_eq!(
            layered(&snap.context_files),
            vec![
                (FileSource::Global, Some("GLOBAL CONTEXT")),
                (FileSource::Local, Some("ALPHA CONTEXT")),
            ],
            "global context must be inherited and local appended after it"
        );
        // vocabularyFile: same absolute file in both layers → ONE entry, global
        // wins (dedup by resolved absolute path).
        assert_eq!(snap.vocabulary_files.len(), 1, "duplicate abs path must dedup");
        assert_eq!(snap.vocabulary_files[0].source, FileSource::Global);
        assert_eq!(
            snap.vocabulary_files[0].contents.as_deref(),
            Some("sharedterm")
        );
        // claudeModel: local wins over global.
        assert_eq!(snap.claude_model.as_deref(), Some("alpha-model"));
        // The serve path is recorded on the snapshot…
        assert!(snap
            .voice_json_path
            .as_deref()
            .unwrap()
            .ends_with("alpha/voice.json"));
        // …but it is NOT a registered project for serve: project_id stays NULL.
        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        assert!(session.project_id.is_none(), "serve project_id must be NULL");
        assert_eq!(session.mode, SessionMode::Serve);
        assert_eq!(session.status, SessionStatus::Ok);
    }

    // ---------------------------------------------------------------------
    // Live-B: projectPath=beta — beta omits vocab + claudeModel, so BOTH must be
    // inherited from the global layer (inheritance when the local key is unset).
    // ---------------------------------------------------------------------
    #[tokio::test]
    async fn live_beta_inherits_global_vocab_and_scalar_when_local_omits_them() {
        let srv = LiveServer::start(Fixtures::create()).await;
        let beta = srv._fixtures.beta_dir();
        let sid = srv.transcribe(Some(beta.as_str())).await;
        let snap = srv.snapshot(sid).await;

        assert_eq!(
            layered(&snap.context_files),
            vec![
                (FileSource::Global, Some("GLOBAL CONTEXT")),
                (FileSource::Local, Some("BETA CONTEXT")),
            ]
        );
        // beta has no vocabularyFile → inherits the global one (still source=global).
        assert_eq!(layered(&snap.vocabulary_files), vec![(FileSource::Global, Some("sharedterm"))]);
        // beta has no claudeModel → falls back to the global scalar.
        assert_eq!(snap.claude_model.as_deref(), Some("global-model"));
    }

    // ---------------------------------------------------------------------
    // Live-C: no projectPath — only the global layer applies (no local layer);
    // voice_json_path is None; project_id NULL; mode serve.
    // ---------------------------------------------------------------------
    #[tokio::test]
    async fn live_without_project_path_uses_global_layer_only() {
        let srv = LiveServer::start(Fixtures::create()).await;
        let sid = srv.transcribe(None).await;
        let snap = srv.snapshot(sid).await;

        assert_eq!(
            layered(&snap.context_files),
            vec![(FileSource::Global, Some("GLOBAL CONTEXT"))],
            "with no projectPath only the global layer applies"
        );
        assert_eq!(layered(&snap.vocabulary_files), vec![(FileSource::Global, Some("sharedterm"))]);
        assert_eq!(snap.claude_model.as_deref(), Some("global-model"));
        assert!(snap.voice_json_path.is_none(), "no local voice.json path");

        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        assert!(session.project_id.is_none());
        assert_eq!(session.mode, SessionMode::Serve);
    }

    // ---------------------------------------------------------------------
    // Live-D: per-request isolation — alpha, then beta, then alpha again over the
    // SAME server each resolve their own context (no stale/shared snapshot).
    // ---------------------------------------------------------------------
    #[tokio::test]
    async fn live_per_request_resolution_keeps_projects_isolated() {
        let srv = LiveServer::start(Fixtures::create()).await;
        let alpha = srv._fixtures.alpha_dir();
        let beta = srv._fixtures.beta_dir();

        let a1 = srv.transcribe(Some(alpha.as_str())).await;
        let b = srv.transcribe(Some(beta.as_str())).await;
        let a2 = srv.transcribe(Some(alpha.as_str())).await;
        assert!(a1 != b && b != a2 && a1 != a2, "each request is a new session");

        // Each session's LOCAL context is its own project's, never the other's.
        let local_ctx = |snap: &RecordingConfigSnapshot| -> Option<String> {
            snap.context_files
                .iter()
                .find(|f| f.source == FileSource::Local)
                .and_then(|f| f.contents.clone())
        };
        let s_a1 = srv.snapshot(a1).await;
        let s_b = srv.snapshot(b).await;
        let s_a2 = srv.snapshot(a2).await;
        assert_eq!(local_ctx(&s_a1).as_deref(), Some("ALPHA CONTEXT"));
        assert_eq!(local_ctx(&s_b).as_deref(), Some("BETA CONTEXT"));
        // The re-issued alpha request resolves alpha again — no leakage from beta.
        assert_eq!(local_ctx(&s_a2).as_deref(), Some("ALPHA CONTEXT"));
        assert_eq!(s_a2.claude_model.as_deref(), Some("alpha-model"));
    }

    // ---------------------------------------------------------------------
    // Live-E: unregistered / non-existent projectPath — the local layer is
    // absent, so only global applies, but the (absent) voice.json path is still
    // recorded on the snapshot (FR-G10.6) and project_id stays NULL.
    // ---------------------------------------------------------------------
    #[tokio::test]
    async fn live_unregistered_missing_path_resolves_global_and_records_path() {
        let srv = LiveServer::start(Fixtures::create()).await;
        let missing = srv
            ._fixtures
            .root()
            .join("does-not-exist")
            .to_string_lossy()
            .into_owned();
        let sid = srv.transcribe(Some(missing.as_str())).await;
        let snap = srv.snapshot(sid).await;

        // No local voice.json on disk → only the global layer's files.
        assert_eq!(
            layered(&snap.context_files),
            vec![(FileSource::Global, Some("GLOBAL CONTEXT"))]
        );
        assert_eq!(layered(&snap.vocabulary_files), vec![(FileSource::Global, Some("sharedterm"))]);
        // The path is recorded even though it does not exist (FR-G10.6).
        assert!(snap
            .voice_json_path
            .as_deref()
            .unwrap()
            .ends_with("does-not-exist/voice.json"));

        let session = srv.store.get_session(sid).await.unwrap().unwrap();
        assert!(session.project_id.is_none());
        assert_eq!(session.mode, SessionMode::Serve);
        assert_eq!(session.status, SessionStatus::Ok);
    }
}
