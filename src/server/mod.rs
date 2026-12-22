//! In-process HTTP server (FR-G10): dictation for other local apps.
//!
//! The server runs on the same Tokio runtime as the
//! [`StateActor`](crate::actor::StateActor); there is no second process
//! (FR-G10.1). Requests go to [`FieldDictation`], not through the actor, so
//! several may run at once and none of them block the hotkeys (FR-G10.2).
//!
//! # Endpoints (FR-G10.3)
//! - `POST /transcribe` — multipart: `audio` (required), `projectPath`, and
//!   `request` (JSON [`FieldContext`]). Returns `{ rawText, cleanText, status,
//!   sessionId, historySaved }`. A client that sends `Accept:
//!   application/x-ndjson` gets the transcript as its own line before cleanup
//!   starts. Errors: `400` (bad form), `503` (no API key), `500` (transcription
//!   failed → `{ error, status }`).
//! - `GET /health` — `200 { status, version, apiVersion, ready, reason, activeJob }`.
//! - `OPTIONS *` — CORS preflight (`204`, headers per FR-G10.3).
//!
//! Closing the connection abandons the request: axum drops the handler, and with
//! it the OpenAI request or the Claude process.
//!
//! # CORS / security (FR-G10.4 / FR-G10.4.a)
//! Loopback bind by default; wildcard CORS by default (or `serve.cors_allow_origin`);
//! no auth, no rate limiting — a deliberate v1 trade-off for local clients.
//!
//! # Payload ownership
//! Bounded upload bytes move directly into the pipeline; no spool file is created.
//!
//! # Bind failure (FR-G10.8)
//! A bind failure does not crash the app and does not stop the hotkeys; it is
//! surfaced as a [`BindDiagnostic`]. When the *default* port is busy the server
//! probes `GET /health` on it and, if the response is the **legacy TS** shape
//! (`{ status, version }` with no `activeJob`), reports
//! [`BindDiagnostic::LegacyTsServe`] so the Fix-dependencies panel can offer to
//! stop the legacy process rather than show a generic error.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{multipart::MultipartRejection, Multipart, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures_util::{stream, StreamExt};
use serde_json::json;
use tokio::sync::watch;

use crate::audio::UploadFormat;
use crate::config::ServeSettings;
use crate::dictation::{Dictation, DictationRequest, DictationStatus, FieldDictation};
use crate::domain::field::FieldContext;
use crate::domain::state::{AppState, Health};
use crate::error::AppError;

/// The crate version reported by `GET /health` (`version` field). Sourced from
/// the build-time `CARGO_PKG_VERSION` so it tracks `Cargo.toml`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The HTTP contract's version, reported as `apiVersion`. Clients compare this
/// instead of the crate version to learn whether `request` is understood.
pub const API_VERSION: u32 = 2;

/// Shown to the person whose dictation cannot start.
const NEEDS_API_KEY: &str = "Shama needs an OpenAI API key. Add one in its Setup window.";

const NDJSON: &str = "application/x-ndjson";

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

/// Largest accepted `request` field. Everything in it is read by Claude before
/// the first word comes back, so a client that sends more has a bug.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Router state (DI seam) — cloned per request by axum.
// ---------------------------------------------------------------------------

/// Shared state injected into every handler.
#[derive(Clone)]
pub struct ServerState {
    dictation: FieldDictation,
    /// Latest published [`AppState`], for readiness and `activeJob`.
    state_rx: watch::Receiver<AppState>,
    /// `Access-Control-Allow-Origin` value (wildcard or configured).
    cors_origin: Arc<str>,
    /// `serve.verbose_logging`: when on, the request/response tracing layer logs
    /// method/path/status + byte/char counts only (never bodies, § 6 redaction).
    verbose_logging: bool,
}

impl ServerState {
    pub fn new(
        dictation: FieldDictation,
        state_rx: watch::Receiver<AppState>,
        serve: &ServeSettings,
    ) -> Self {
        ServerState {
            dictation,
            state_rx,
            cors_origin: Arc::from(serve.cors_allow_origin.as_str()),
            verbose_logging: serve.verbose_logging,
        }
    }

    /// Why a dictation would fail before it starts, if it would.
    fn not_ready(&self) -> Option<&'static str> {
        (self.state_rx.borrow().health == Health::Setup).then_some(NEEDS_API_KEY)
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

/// `GET /health` (FR-G10.3 / §16.4.1/1). `ready` says whether a dictation could
/// succeed and `reason` says why not. `activeJob` is the hotkey pipeline's busy
/// phase, or `null`; it does not affect readiness.
async fn handle_health(State(st): State<ServerState>) -> Response {
    let phase = st.state_rx.borrow().phase.clone();
    let reason = st.not_ready();
    Json(json!({
        "status": "ok",
        "version": SERVER_VERSION,
        "apiVersion": API_VERSION,
        "ready": reason.is_none(),
        "reason": reason,
        "activeJob": phase.is_busy().then(|| display_state(&phase)),
    }))
    .into_response()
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

/// `POST /transcribe` — the full FR-G10.3 surface.
async fn handle_transcribe(
    State(st): State<ServerState>,
    headers: HeaderMap,
    multipart: Result<Multipart, MultipartRejection>,
) -> Response {
    let form = match multipart {
        Ok(multipart) => read_form(multipart).await,
        Err(e) => return error_response(e.status(), &e.body_text(), None),
    };
    let request = match form {
        Ok(request) => request,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message, None),
    };
    if let Some(reason) = st.not_ready() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            reason,
            Some("transcribe_failed"),
        );
    }

    let streaming = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains(NDJSON));

    let dictation = st.dictation;
    let transcript = match dictation.listen(request).await {
        Ok(Some(transcript)) => transcript,
        Ok(None) if streaming => return ndjson(stream::iter([no_speech_body()])),
        Ok(None) => return Json(no_speech_body()).into_response(),
        Err(error) => {
            let message = match error {
                AppError::Transcription(message) => message,
                other => other.to_string(),
            };
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &message,
                Some("transcribe_failed"),
            );
        }
    };

    if !streaming {
        return Json(result_body(dictation.write(transcript).await)).into_response();
    }
    let heard = json!({ "type": "transcript", "rawText": transcript.raw_text() });
    ndjson(stream::iter([heard]).chain(stream::once(async move {
        result_body(dictation.write(transcript).await)
    })))
}

/// Read the multipart form, or say what is wrong with it.
async fn read_form(mut multipart: Multipart) -> Result<DictationRequest, String> {
    let mut audio: Option<(Vec<u8>, UploadFormat)> = None;
    let mut project_path = None;
    let mut field = None;

    while let Some(part) = multipart
        .next_field()
        .await
        .map_err(|e| format!("malformed multipart body: {e}"))?
    {
        let name = part.name().unwrap_or_default().to_owned();
        match name.as_str() {
            "audio" => {
                let format = UploadFormat::from_upload(part.file_name(), part.content_type());
                let bytes = part
                    .bytes()
                    .await
                    .map_err(|e| format!("invalid audio field: {e}"))?;
                audio = Some((bytes.to_vec(), format));
            }
            "projectPath" => {
                let path = part
                    .text()
                    .await
                    .map_err(|e| format!("invalid projectPath field: {e}"))?;
                project_path = Some(path.trim().to_owned()).filter(|p| !p.is_empty());
            }
            "request" => {
                let json = part
                    .text()
                    .await
                    .map_err(|e| format!("invalid request field: {e}"))?;
                if json.len() > MAX_REQUEST_BYTES {
                    return Err(format!(
                        "invalid request field: {} bytes, the limit is {MAX_REQUEST_BYTES}",
                        json.len()
                    ));
                }
                field = Some(
                    FieldContext::from_json(&json)
                        .map_err(|e| format!("invalid request field: {e}"))?,
                );
            }
            _ => {} // Dropping an unread part skips it.
        }
    }

    // §16.4.1/3: missing audio → 400, no session row written.
    let (audio, audio_format) = audio.ok_or("Missing audio file")?;
    Ok(DictationRequest {
        audio,
        audio_format,
        project_path,
        field,
    })
}

// ---------------------------------------------------------------------------
// Response mapping.
// ---------------------------------------------------------------------------

/// The finished text (FR-G10.3 success shape).
/// Intentionally omits the legacy `text` field (§16.4.1/4).
fn result_body(done: Dictation) -> serde_json::Value {
    json!({
        "type": "result",
        "rawText": done.raw_text,
        "cleanText": done.clean_text,
        "status": match done.status {
            DictationStatus::Ok => "ok",
            DictationStatus::CleanupFallback => "cleanup_fallback",
        },
        "sessionId": done.session_id,
        "historySaved": done.session_id.is_some(),
    })
}

/// The clip held no speech, so there is nothing to insert and nothing to record.
fn no_speech_body() -> serde_json::Value {
    json!({
        "type": "result",
        "rawText": "",
        "cleanText": "",
        "status": "no_speech",
        "sessionId": null,
        "historySaved": false,
    })
}

/// Send each value as its own line, as soon as it is ready.
fn ndjson(lines: impl stream::Stream<Item = serde_json::Value> + Send + 'static) -> Response {
    let body = Body::from_stream(
        lines.map(|line| Ok::<Bytes, Infallible>(Bytes::from(format!("{line}\n")))),
    );
    ([(header::CONTENT_TYPE, NDJSON)], body).into_response()
}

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

/// Display form of a busy phase for `health.activeJob` (spec shows
/// `"Transcribing"`). Idle/awaiting collapse to `"Idle"` defensively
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
    }
}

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
    let addr = match serve.tcp_bind_addr() {
        Ok(a) => a,
        Err(e) => {
            return BindOutcome::Failed(BindDiagnostic::Generic {
                addr: default_socket_addr(serve),
                error: format!("invalid bind address {:?}: {e}", serve.bind_address),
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
// §16.4.1 `serve` HTTP API tests.
//
// The in-process server runs the PRODUCTION FieldDictation with MOCKED
// TranscriptionBackend + CleanupBackend (Fake*), so HTTP-layer behavior is
// decoupled from real OpenAI/Claude. We bind an ephemeral
// loopback port, drive real HTTP via reqwest, and assert the durable rows in the
// shared HistoryStore.
// ===========================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::{
        AudioBytes, CleanupBackend, FakeCleanup, FakeTranscriber, PreparedCleanup, RawTranscript,
        TranscriptionBackend, TranscriptionContext,
    };
    use crate::config::AppConfig;
    use crate::dictation::test_support::{service, temp_store, SpyResolver};
    use crate::domain::snapshot::RecordingConfigSnapshot;
    use crate::error::Result;
    use crate::history::models::{SessionMode, SessionStatus};
    use crate::history::HistoryStore;
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    // Extra imports for the live-resolver context cases (below): the production
    // RegistrySnapshotResolver + on-disk voice.json fixtures, so the §4.0.4
    // layering is exercised end-to-end over real HTTP (not the SpyResolver).
    use crate::bootstrap::RegistrySnapshotResolver;
    use crate::domain::snapshot::{FileSource, ResolvedFileSnapshot};
    use crate::projects::ValidProject;
    use std::path::{Path, PathBuf};

    /// Signals when a stage starts, and again when its future is dropped before
    /// finishing, which is how both real backends learn to stop.
    #[derive(Default)]
    struct Stalled {
        entered: Notify,
        abandoned: Arc<Notify>,
    }
    impl Stalled {
        async fn stall(&self) {
            struct OnDrop(Arc<Notify>);
            impl Drop for OnDrop {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _guard = OnDrop(self.abandoned.clone());
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
    }
    #[async_trait::async_trait]
    impl TranscriptionBackend for Stalled {
        async fn transcribe(
            &self,
            _a: AudioBytes,
            _c: &TranscriptionContext<'_>,
            _cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            self.stall().await;
            unreachable!()
        }
    }
    #[async_trait::async_trait]
    impl CleanupBackend for Stalled {
        async fn clean(&self, _: &PreparedCleanup, _cancel: CancellationToken) -> Result<String> {
            self.stall().await;
            unreachable!()
        }
    }

    async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(3), future)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }

    #[derive(Default)]
    struct CapturingFormatTranscriber {
        seen: Mutex<Vec<UploadFormat>>,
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

    struct Server {
        base: String,
        store: HistoryStore,
        resolver: Arc<SpyResolver>,
        _tmp: tempfile::TempDir,
        _state_tx: watch::Sender<AppState>,
    }

    struct ServerBuilder {
        transcription: Arc<dyn TranscriptionBackend>,
        cleanup: Arc<dyn CleanupBackend>,
        state: AppState,
    }

    /// Serve on an ephemeral loopback port and return the base URL.
    async fn start_http(dictation: FieldDictation, state_rx: watch::Receiver<AppState>) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0u16))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let st = ServerState::new(dictation, state_rx, &ServeSettings::default());
        tokio::spawn(super::serve(listener, st));
        format!("http://{addr}")
    }

    impl ServerBuilder {
        fn new() -> Self {
            ServerBuilder {
                transcription: Arc::new(FakeTranscriber::returning("hello world")),
                cleanup: Arc::new(FakeCleanup::returning(Ok("Hello, world.".into()))),
                state: AppState::default(),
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
        fn health(mut self, health: Health) -> Self {
            self.state.health = health;
            self
        }

        async fn start(self) -> Server {
            let (store, tmp) = temp_store().await;
            let resolver = Arc::new(SpyResolver::default());
            let mut dictation = service(self.transcription, self.cleanup, store.clone());
            dictation.snapshot_resolver = resolver.clone();
            let (state_tx, state_rx) = watch::channel(self.state);
            Server {
                base: start_http(dictation, state_rx).await,
                store,
                resolver,
                _tmp: tmp,
                _state_tx: state_tx,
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
        async fn post(&self, form: reqwest::multipart::Form) -> reqwest::Response {
            Self::client()
                .post(format!("{}/transcribe", self.base))
                .multipart(form)
                .send()
                .await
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
            vec![UploadFormat::from_upload(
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
        assert_eq!(body["apiVersion"], API_VERSION);
        assert_eq!(body["ready"], true);
        assert!(body["reason"].is_null());
        assert!(body["activeJob"].is_null());
        // It is NOT the legacy shape (has activeJob).
        assert!(!is_legacy_health_shape(&body));
    }

    #[tokio::test]
    async fn missing_api_key_is_reported_before_and_after_recording() {
        let srv = ServerBuilder::new().health(Health::Setup).start().await;
        let health: serde_json::Value = Server::client()
            .get(format!("{}/health", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["ready"], false);
        assert_eq!(health["reason"], NEEDS_API_KEY);

        let resp = srv.post(Server::audio_form(None)).await;
        assert_eq!(resp.status(), 503);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["error"], NEEDS_API_KEY);
        assert_eq!(srv.session_count().await, 0);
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
        assert_eq!(
            h.get("access-control-allow-headers").unwrap(),
            "Content-Type"
        );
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

    #[tokio::test]
    async fn missing_multipart_boundary_returns_json_error() {
        let srv = ServerBuilder::new().start().await;
        let response = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .header("content-type", "multipart/form-data")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        let body: serde_json::Value = response.json().await.unwrap();
        assert!(body["error"].as_str().is_some_and(|s| !s.is_empty()));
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
    // FR-G10.3: the `request` form field describes the text field.
    // =====================================================================
    const TITLE_REQUEST: &str = r#"{
        "field": {"label": "Session name", "format": "title"},
        "before": "Fix ",
        "surroundings": [{"label": "Last message", "text": "The retry loop is fixed."}],
        "terms": ["auth-refresh"]
    }"#;

    #[tokio::test]
    async fn request_field_reaches_both_models_in_the_right_places() {
        let transcriber = Arc::new(FakeTranscriber::returning("auth token refresh"));
        let srv = ServerBuilder::new()
            .transcription(transcriber.clone())
            .start()
            .await;
        let resp = srv
            .post(Server::audio_form(None).text("request", TITLE_REQUEST))
            .await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();

        assert_eq!(*transcriber.last_keywords.lock().unwrap(), ["auth-refresh"]);
        let session = srv
            .store
            .get_session(body["sessionId"].as_i64().unwrap())
            .await
            .unwrap()
            .unwrap();
        let inputs: crate::domain::prompt::PersistedPromptInputs =
            serde_json::from_str(session.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert!(inputs.cleanup_prompt.contains("The retry loop is fixed."));
        assert!(!inputs
            .transcription_prompt
            .unwrap()
            .contains("The retry loop"));
    }

    #[tokio::test]
    async fn bad_request_fields_are_refused_before_spending_anything() {
        let transcriber = Arc::new(FakeTranscriber::returning("unused"));
        let srv = ServerBuilder::new()
            .transcription(transcriber.clone())
            .start()
            .await;
        let oversized = format!(
            r#"{{"field":{{"label":"Name","format":"title"}},"before":"{}"}}"#,
            "x".repeat(MAX_REQUEST_BYTES)
        );
        for bad in ["not json", r#"{"field":{"label":"Name"}}"#, &oversized] {
            let resp = srv
                .post(Server::audio_form(None).text("request", bad.to_string()))
                .await;
            assert_eq!(resp.status(), 400);
            let body: serde_json::Value = resp.json().await.unwrap();
            assert!(body["error"]
                .as_str()
                .unwrap()
                .starts_with("invalid request field"));
        }
        assert_eq!(*transcriber.last_prompt.lock().unwrap(), None);
        assert_eq!(srv.session_count().await, 0);
    }

    #[tokio::test]
    async fn silence_returns_no_speech_in_both_response_forms() {
        let srv = ServerBuilder::new()
            .transcription(Arc::new(FakeTranscriber::returning("[typing]")))
            .start()
            .await;
        for accept in ["application/json", NDJSON] {
            let resp = Server::client()
                .post(format!("{}/transcribe", srv.base))
                .header("accept", accept)
                .multipart(Server::audio_form(None))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            let body: serde_json::Value =
                serde_json::from_str(&resp.text().await.unwrap()).unwrap();
            assert_eq!(body["status"], "no_speech");
            assert_eq!(body["cleanText"], "");
            assert!(body["sessionId"].is_null());
        }
        assert_eq!(srv.session_count().await, 0);
    }

    // =====================================================================
    // FR-G10.3: NDJSON delivers the transcript while cleanup is still running.
    // =====================================================================
    async fn open_stream(srv: &Server) -> reqwest::Response {
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .header("accept", NDJSON)
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["content-type"], NDJSON);
        resp
    }

    #[tokio::test]
    async fn stream_sends_the_transcript_then_the_result() {
        let srv = ServerBuilder::new().start().await;
        let text = open_stream(&srv).await.text().await.unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            json!({ "type": "transcript", "rawText": "hello world" })
        );
        assert_eq!(lines[1]["type"], "result");
        assert_eq!(lines[1]["cleanText"], "Hello, world.");
        assert_eq!(lines[1]["historySaved"], true);
    }

    #[tokio::test]
    async fn stream_transcript_does_not_wait_for_cleanup_and_hanging_up_stops_it() {
        let cleanup = Arc::new(Stalled::default());
        let srv = ServerBuilder::new().cleanup(cleanup.clone()).start().await;
        let mut resp = open_stream(&srv).await;
        let first = within("the transcript line", resp.chunk())
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&first).contains("hello world"));
        within("cleanup to start", cleanup.entered.notified()).await;

        drop(resp);
        within("cleanup to stop", cleanup.abandoned.notified()).await;
        assert_eq!(srv.session_count().await, 0);
    }

    #[tokio::test]
    async fn stream_reports_a_failed_transcription_as_an_http_error() {
        let srv = ServerBuilder::new()
            .transcription(Arc::new(FakeTranscriber::failing("openai 500")))
            .start()
            .await;
        let resp = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .header("accept", NDJSON)
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 500);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["error"], "openai 500");
    }

    // =====================================================================
    // Case 5: cleanup-fallback → 200 status:"cleanup_fallback"; fallback row.
    // =====================================================================
    #[tokio::test]
    async fn case05_cleanup_fallback() {
        let srv = ServerBuilder::new()
            .cleanup(Arc::new(FakeCleanup::returning(Err(AppError::Cleanup(
                "claude exited 1".into(),
            )))))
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
    // Case 7: clips are independent — one slow request blocks nothing.
    // =====================================================================
    struct SlowFirst {
        stalled: Arc<Stalled>,
        first: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl TranscriptionBackend for SlowFirst {
        async fn transcribe(
            &self,
            _a: AudioBytes,
            _c: &TranscriptionContext<'_>,
            _cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.stalled.stall().await;
            }
            Ok(RawTranscript("second clip".into()))
        }
    }

    #[tokio::test]
    async fn case07_a_second_clip_does_not_wait_for_the_first() {
        let stalled = Arc::new(Stalled::default());
        let srv = ServerBuilder::new()
            .transcription(Arc::new(SlowFirst {
                stalled: stalled.clone(),
                first: true.into(),
            }))
            .start()
            .await;
        let first = tokio::spawn(
            Server::client()
                .post(format!("{}/transcribe", srv.base))
                .multipart(Server::audio_form(None))
                .send(),
        );
        within("the first clip to start", stalled.entered.notified()).await;

        let resp = srv.post(Server::audio_form(None)).await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["rawText"], "second clip");
        first.abort();
    }

    // =====================================================================
    // Case 8: a caller that hangs up stops the work it asked for.
    // =====================================================================
    #[tokio::test]
    async fn case08_hanging_up_stops_transcription_and_leaves_no_history() {
        let stalled = Arc::new(Stalled::default());
        let srv = ServerBuilder::new()
            .transcription(stalled.clone())
            .start()
            .await;
        let request = tokio::spawn(
            Server::client()
                .post(format!("{}/transcribe", srv.base))
                .multipart(Server::audio_form(None))
                .send(),
        );
        within("transcription to start", stalled.entered.notified()).await;
        request.abort();
        within("transcription to stop", stalled.abandoned.notified()).await;
        assert_eq!(srv.session_count().await, 0);
    }

    #[tokio::test]
    async fn produced_text_returns_200_when_history_cannot_be_saved() {
        let srv = ServerBuilder::new().start().await;
        srv.store.conn().call(|c| {
            c.execute_batch("CREATE TRIGGER reject_session BEFORE INSERT ON sessions BEGIN SELECT RAISE(FAIL, 'disk full'); END")?;
            Ok::<_, rusqlite::Error>(())
        }).await.unwrap();
        let response = Server::client()
            .post(format!("{}/transcribe", srv.base))
            .multipart(Server::audio_form(None))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["cleanText"], "Hello, world.");
        assert_eq!(body["historySaved"], false);
        assert!(body["sessionId"].is_null());
        assert_eq!(srv.session_count().await, 0);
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
        let seen = srv.resolver.seen.lock().unwrap().clone();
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
            other => panic!(
                "expected Disabled, got a bound/other outcome: {:?}",
                matches!(other, BindOutcome::Bound(_))
            ),
        }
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
            get(|| async { Json(json!({ "status": "ok", "version": "1.0.0" })) }),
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

    #[tokio::test]
    async fn binds_configured_tcp_loopback_addresses() {
        for host in ["::1", "localhost", "[::1]", "127.0.0.1"] {
            let settings = ServeSettings {
                bind_address: host.into(),
                bind_port: 0,
                ..Default::default()
            };
            match bind(&settings).await {
                BindOutcome::Bound(listener) => {
                    let addr = listener.local_addr().unwrap();
                    assert!(addr.ip().is_loopback());
                    if host.contains(':') {
                        assert!(addr.is_ipv6());
                    }
                    assert!(loopback_warning(&settings).is_none());
                }
                BindOutcome::Failed(error) => panic!("bind({host}): {}", error.message()),
            }
        }
    }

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
    // `config_snapshot_json` the server persisted — i.e. the exact resolved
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
        /// Stand up a server with the production resolver (global layer at
        /// `fixtures.global_voice_json()`, registry = `fixtures.projects()`).
        async fn start(fixtures: Fixtures) -> Self {
            let (store, tmp) = temp_store().await;
            let mut dictation = service(
                Arc::new(FakeTranscriber::returning("hello world")),
                Arc::new(FakeCleanup::returning(Ok("Hello, world.".into()))),
                store.clone(),
            );
            dictation.snapshot_resolver = Arc::new(RegistrySnapshotResolver::new(
                fixtures.global_voice_json(),
                AppConfig::default(),
                crate::projects::ProjectCatalog::from_projects(fixtures.projects()),
            ));
            let (_state_tx, state_rx) = watch::channel(AppState::default());
            LiveServer {
                base: start_http(dictation, state_rx).await,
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
        /// the resolved context actually fed to the pipeline.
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
        assert_eq!(
            snap.vocabulary_files.len(),
            1,
            "duplicate abs path must dedup"
        );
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
        assert!(
            session.project_id.is_none(),
            "serve project_id must be NULL"
        );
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
        assert_eq!(
            layered(&snap.vocabulary_files),
            vec![(FileSource::Global, Some("sharedterm"))]
        );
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
        assert_eq!(
            layered(&snap.vocabulary_files),
            vec![(FileSource::Global, Some("sharedterm"))]
        );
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
        assert!(
            a1 != b && b != a2 && a1 != a2,
            "each request is a new session"
        );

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
        assert_eq!(
            layered(&snap.vocabulary_files),
            vec![(FileSource::Global, Some("sharedterm"))]
        );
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
