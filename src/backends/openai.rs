//! `OpenAiTranscription` — the v1 [`TranscriptionBackend`] (spec § 6, FR-G5.2,
//! FR-G5.11).
//!
//! POSTs audio to `…/v1/audio/transcriptions` with
//! `model=gpt-transcribe` and `response_format=json`. The model takes two kinds
//! of help: `prompt` describes the recording, and `keywords[]` lists literal
//! terms it may contain. Native capture is normalized WAV; field dictation
//! uploads keep the filename/MIME of the browser's recording.
//!
//! ## DI seam (testability, CLAUDE.md)
//!
//! The reqwest call is hidden behind [`HttpExecutor`] and the backoff sleep
//! behind [`Sleeper`]. The **retry / timeout / cancel policy** (FR-G5.11) lives
//! in [`OpenAiTranscription::transcribe`] and is exercised end-to-end against a
//! scripted [`FakeExecutor`] in unit tests — no real network, no real waiting.
//! The thin [`ReqwestExecutor`] (the only reqwest-touching code) builds the
//! multipart body and applies the connect/total timeouts; it is constructed via
//! [`OpenAiTranscription::new`] for production and bypassed in tests.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::backends::{AudioBytes, RawTranscript, TranscriptionBackend, TranscriptionContext};
use crate::error::{AppError, Result};

/// Default OpenAI transcription endpoint (overridable for tests / proxies).
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1/audio/transcriptions";
/// The transcription model (FR-G5.2). OpenAI shuts down its predecessor,
/// `gpt-4o-transcribe`, on 2027-02-26.
pub const MODEL: &str = "gpt-transcribe";
/// Default multipart filename used for normalized native WAV capture.
pub const AUDIO_FILENAME: &str = "audio.wav";
/// Default MIME for normalized native WAV capture.
pub const AUDIO_MIME: &str = "audio/wav";

/// Tunable transcription request policy (spec FR-G5.11; `transcription.*` in
/// `settings.toml`). Defaults match the spec exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranscriptionPolicy {
    /// `transcription.connect_timeout_ms` — TCP + TLS handshake (default 10 s).
    pub connect_timeout: Duration,
    /// `transcription.total_timeout_ms` — upload + transcription (default 120 s).
    pub total_timeout: Duration,
    /// `transcription.retry_attempts` — extra attempts after the first
    /// (default 1, i.e. up to 2 total attempts).
    pub retry_attempts: u32,
    /// `transcription.retry_backoff_ms` — jittered base backoff (default 500 ms).
    pub retry_backoff: Duration,
}

impl Default for TranscriptionPolicy {
    fn default() -> Self {
        TranscriptionPolicy {
            connect_timeout: Duration::from_secs(10),
            total_timeout: Duration::from_secs(120),
            retry_attempts: 1,
            retry_backoff: Duration::from_millis(500),
        }
    }
}

/// A fully-described transcription HTTP request, independent of the transport.
///
/// Built once by [`OpenAiTranscription::transcribe`] and handed to the executor
/// for each attempt. Keeping it transport-agnostic lets unit tests assert the
/// request fields (model / response_format / prompt) without reqwest.
#[derive(Clone)]
pub struct TranscriptionRequest {
    pub url: String,
    pub api_key: String,
    pub model: &'static str,
    pub response_format: &'static str,
    pub filename: &'static str,
    pub mime: &'static str,
    /// What the recording is about. Omitted from the form when absent.
    pub prompt: Option<String>,
    /// Literal terms the audio may contain, sent as repeated `keywords[]`.
    pub keywords: Vec<String>,
    pub audio: bytes::Bytes,
}

// Hand-impl `Debug` (do NOT derive while holding `api_key`): the bearer key is
// redacted and the audio + prompt are shown by length/char-count only, never
// their contents (§6 char-count redaction). Mirrors the `OpenAiTranscription` /
// `ReqwestExecutor` redacting-Debug precedent.
impl std::fmt::Debug for TranscriptionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptionRequest")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("response_format", &self.response_format)
            .field("filename", &self.filename)
            .field("mime", &self.mime)
            .field(
                "prompt_chars",
                &self.prompt.as_ref().map(|p| p.chars().count()),
            )
            .field("keyword_count", &self.keywords.len())
            .field("audio_bytes", &self.audio.len())
            .finish()
    }
}

/// A transport-agnostic HTTP response for the retry policy to classify.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Parsed `Retry-After` delay, if the header was present and understood
    /// (FR-G5.11: honored on `429`).
    pub retry_after: Option<Duration>,
    /// Response body. For `2xx` this is the JSON transcript; for errors it is
    /// the error body (used in the diagnostic message).
    pub body: String,
}

impl HttpResponse {
    /// FR-G5.11 retry predicate: `5xx`, `408`, or `429` are retryable; other
    /// `4xx` are caller-side and not retried.
    fn is_retryable(&self) -> bool {
        self.status >= 500 || self.status == 408 || self.status == 429
    }
    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// The transport seam. Implementors perform exactly one HTTP attempt and either
/// return a classified [`HttpResponse`] or a transport-level error (timeout,
/// connection failure). Cancellation is observed cooperatively.
#[async_trait]
pub trait HttpExecutor: Send + Sync {
    async fn execute(
        &self,
        req: &TranscriptionRequest,
        cancel: &CancellationToken,
    ) -> Result<HttpResponse>;
}

/// Backoff sleeper seam so tests don't actually wait (CLAUDE.md testability).
#[async_trait]
pub trait Sleeper: Send + Sync {
    async fn sleep(&self, dur: Duration);
}

/// Production sleeper backed by `tokio::time::sleep`.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, dur: Duration) {
        tokio::time::sleep(dur).await;
    }
}

/// The OpenAI transcription backend.
pub struct OpenAiTranscription {
    base_url: String,
    api_key: String,
    keychain: Option<Arc<dyn crate::bootstrap::KeychainReader>>,
    env_fallback: Option<String>,
    policy: TranscriptionPolicy,
    executor: Arc<dyn HttpExecutor>,
    sleeper: Arc<dyn Sleeper>,
}

impl std::fmt::Debug for OpenAiTranscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiTranscription")
            .field("base_url", &self.base_url)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl OpenAiTranscription {
    /// Construct the production backend: a reqwest-backed executor with the
    /// policy's connect/total timeouts and a real sleeper.
    pub fn new(api_key: String, policy: TranscriptionPolicy) -> Result<Self> {
        let executor = ReqwestExecutor::new(policy)?;
        Ok(Self::with_parts(
            DEFAULT_BASE_URL.to_string(),
            api_key,
            policy,
            Arc::new(executor),
            Arc::new(TokioSleeper),
        ))
    }

    /// Construct from injected parts (tests substitute a fake executor/sleeper
    /// and a mock base URL; production proxies override `base_url`).
    pub fn with_parts(
        base_url: String,
        api_key: String,
        policy: TranscriptionPolicy,
        executor: Arc<dyn HttpExecutor>,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        OpenAiTranscription {
            base_url,
            api_key,
            keychain: None,
            env_fallback: None,
            policy,
            executor,
            sleeper,
        }
    }

    pub fn with_keychain(
        mut self,
        reader: Arc<dyn crate::bootstrap::KeychainReader>,
        env_fallback: Option<String>,
    ) -> Self {
        self.keychain = Some(reader);
        self.env_fallback = env_fallback;
        self
    }

    /// The key to use now. A keychain read blocks its thread for as long as the
    /// operating system waits for an answer to its access question, so it runs
    /// where that holds up nothing else and gives way to a cancellation.
    async fn current_api_key(&self, cancel: &CancellationToken) -> Result<String> {
        let Some(reader) = self.keychain.clone() else {
            return Ok(self.api_key.clone());
        };
        let env_fallback = self.env_fallback.clone();
        let read = tokio::task::spawn_blocking(move || {
            let has_fallback = env_fallback.is_some();
            crate::bootstrap::resolve_api_key(reader.as_ref(), env_fallback, has_fallback).key
        });
        let key = tokio::select! {
            () = cancel.cancelled() => return Err(AppError::Cancelled),
            read = read => read
                .map_err(|error| AppError::Transcription(format!("reading the API key: {error}")))?,
        };
        key.ok_or_else(|| {
            AppError::Transcription("OpenAI API key is missing; save one in Setup".into())
        })
    }

    /// Build the transport-agnostic request for the given audio + context.
    fn build_request(
        &self,
        api_key: String,
        audio: AudioBytes,
        ctx: &TranscriptionContext<'_>,
    ) -> TranscriptionRequest {
        let prompt = ctx.prompt.filter(|s| !s.is_empty()).map(str::to_string);
        TranscriptionRequest {
            url: self.base_url.clone(),
            api_key,
            model: MODEL,
            response_format: "json",
            filename: ctx.audio_format.filename,
            mime: ctx.audio_format.mime,
            prompt,
            keywords: ctx.keywords.to_vec(),
            audio: audio.0.into(),
        }
    }

    /// Compute the backoff before a retry (FR-G5.11): if the failed response
    /// carried a `Retry-After` (only honored on 429), wait that — capped so it
    /// never exceeds the remaining total-timeout budget; otherwise wait the
    /// configured base backoff plus up to that-much jitter (≈ "500 ms jittered").
    fn backoff_for(&self, resp: &HttpResponse) -> Duration {
        if resp.status == 429 {
            if let Some(ra) = resp.retry_after {
                return ra.min(self.policy.total_timeout);
            }
        }
        self.jittered_base_backoff()
    }

    /// The configured base backoff plus jitter in [0, base), shared by the
    /// HTTP-error and transport-error retry paths so two clients don't retry
    /// in lockstep.
    fn jittered_base_backoff(&self) -> Duration {
        let base = self.policy.retry_backoff;
        let jitter_ms = if base.is_zero() {
            0
        } else {
            rand::random_range(0..base.as_millis().max(1) as u64)
        };
        base + Duration::from_millis(jitter_ms)
    }
}

#[async_trait]
impl TranscriptionBackend for OpenAiTranscription {
    async fn transcribe(
        &self,
        audio: AudioBytes,
        ctx: &TranscriptionContext<'_>,
        cancel: CancellationToken,
    ) -> Result<RawTranscript> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let api_key = self.current_api_key(&cancel).await?;
        let req = self.build_request(api_key, audio, ctx);
        let max_attempts = self.policy.retry_attempts.saturating_add(1);

        let mut last_err: Option<AppError> = None;
        for attempt in 0..max_attempts {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            match self.executor.execute(&req, &cancel).await {
                Ok(resp) if resp.is_success() => {
                    return parse_transcript(&resp.body);
                }
                Ok(resp) => {
                    let msg = format!(
                        "OpenAI transcription HTTP {} ({})",
                        resp.status,
                        truncate_for_log(&resp.body)
                    );
                    tracing::warn!(
                        status = resp.status,
                        attempt,
                        "transcription error response"
                    );
                    let is_last = attempt + 1 >= max_attempts;
                    if resp.is_retryable() && !is_last {
                        let wait = self.backoff_for(&resp);
                        tracing::info!(?wait, "retrying transcription after backoff");
                        // Race the backoff against cancellation so Cancel is
                        // responsive even while waiting to retry.
                        tokio::select! {
                            _ = self.sleeper.sleep(wait) => {}
                            _ = cancel.cancelled() => return Err(AppError::Cancelled),
                        }
                        last_err = Some(AppError::Transcription(msg));
                        continue;
                    }
                    return Err(AppError::Transcription(msg));
                }
                Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                Err(e) => {
                    // Transport error (timeout / connection). Treat like a
                    // retryable failure: retry once if budget remains.
                    tracing::warn!(error = %e, attempt, "transcription transport error");
                    let is_last = attempt + 1 >= max_attempts;
                    if !is_last {
                        let wait = self.jittered_base_backoff();
                        tokio::select! {
                            _ = self.sleeper.sleep(wait) => {}
                            _ = cancel.cancelled() => return Err(AppError::Cancelled),
                        }
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err
            .unwrap_or_else(|| AppError::Transcription("no transcription attempt ran".into())))
    }
}

/// The part of the JSON transcript Shama uses.
#[derive(serde::Deserialize)]
struct TranscriptBody {
    text: String,
}

/// Read the transcript out of a `2xx` body. The body itself never reaches the
/// error message, because it may hold what the user said.
fn parse_transcript(body: &str) -> Result<RawTranscript> {
    serde_json::from_str::<TranscriptBody>(body)
        .map(|b| RawTranscript(b.text))
        .map_err(|e| {
            AppError::Transcription(format!(
                "OpenAI returned an unreadable transcript ({:?} at line {}, column {})",
                e.classify(),
                e.line(),
                e.column()
            ))
        })
}

/// Truncate a body to a short prefix for error messages / logs (FR-G5: redact
/// large payloads; we keep only a small head for diagnostics).
fn truncate_for_log(s: &str) -> String {
    const MAX: usize = 200;
    if s.len() <= MAX {
        s.to_string()
    } else {
        let mut end = MAX;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    }
}

// ---------------------------------------------------------------------------
// Production transport: the only reqwest-touching code.
// ---------------------------------------------------------------------------

/// reqwest-backed [`HttpExecutor`]. Builds the multipart form per attempt and
/// applies the connect/total timeouts from the policy. Cancellation drops the
/// in-flight request future (closing the connection) via `tokio::select!`.
pub struct ReqwestExecutor {
    client: reqwest::Client,
}

impl std::fmt::Debug for ReqwestExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReqwestExecutor").finish_non_exhaustive()
    }
}

impl ReqwestExecutor {
    /// Build the reqwest client with the policy's timeouts (FR-G5.11).
    pub fn new(policy: TranscriptionPolicy) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(policy.connect_timeout)
            .timeout(policy.total_timeout)
            .build()
            .map_err(|e| AppError::Transcription(format!("http client build failed: {e}")))?;
        Ok(ReqwestExecutor { client })
    }
}

#[async_trait]
impl HttpExecutor for ReqwestExecutor {
    async fn execute(
        &self,
        req: &TranscriptionRequest,
        cancel: &CancellationToken,
    ) -> Result<HttpResponse> {
        let mut form = reqwest::multipart::Form::new()
            .text("model", req.model)
            .text("response_format", req.response_format);
        if let Some(prompt) = &req.prompt {
            form = form.text("prompt", prompt.clone());
        }
        for keyword in &req.keywords {
            form = form.text("keywords[]", keyword.clone());
        }
        let part = reqwest::multipart::Part::stream(req.audio.clone())
            .file_name(req.filename)
            .mime_str(req.mime)
            .map_err(|e| AppError::Transcription(format!("multipart mime: {e}")))?;
        form = form.part("file", part);

        let send = self
            .client
            .post(&req.url)
            .bearer_auth(&req.api_key)
            .multipart(form)
            .send();

        // Cancellation drops the request future (FR-G5.11 cancel semantics).
        let resp = tokio::select! {
            r = send => r,
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
        };
        let resp = resp.map_err(|e| AppError::Transcription(format!("request failed: {e}")))?;

        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let body = tokio::select! {
            b = resp.text() => b.map_err(|e| AppError::Transcription(format!("read body: {e}")))?,
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
        };
        Ok(HttpResponse {
            status,
            retry_after,
            body,
        })
    }
}

/// Parse a `Retry-After` header value. v1 supports the delta-seconds form
/// (`"3"`); an HTTP-date form is ignored (returns `None`) so we fall back to the
/// jittered base backoff rather than misparse a date (FR-G5.11).
fn parse_retry_after(v: &str) -> Option<Duration> {
    v.trim().parse::<u64>().ok().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Scripted executor: returns queued responses/errors in order and records
    /// each request it saw (for request-construction assertions).
    struct FakeExecutor {
        script: Mutex<std::collections::VecDeque<Result<HttpResponse>>>,
        seen: Mutex<Vec<TranscriptionRequest>>,
    }
    impl FakeExecutor {
        fn new(script: Vec<Result<HttpResponse>>) -> Arc<Self> {
            Arc::new(FakeExecutor {
                script: Mutex::new(script.into_iter().collect()),
                seen: Mutex::new(Vec::new()),
            })
        }
        fn calls(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }
    #[async_trait]
    impl HttpExecutor for FakeExecutor {
        async fn execute(
            &self,
            req: &TranscriptionRequest,
            _cancel: &CancellationToken,
        ) -> Result<HttpResponse> {
            self.seen.lock().unwrap().push(req.clone());
            self.script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(AppError::Transcription("script exhausted".into())))
        }
    }

    /// Records every backoff duration it was asked to sleep, and returns
    /// instantly (no real waiting).
    #[derive(Default)]
    struct RecordingSleeper {
        waits: Mutex<Vec<Duration>>,
    }
    #[async_trait]
    impl Sleeper for RecordingSleeper {
        async fn sleep(&self, dur: Duration) {
            self.waits.lock().unwrap().push(dur);
        }
    }

    fn ok_resp(body: &str) -> Result<HttpResponse> {
        Ok(HttpResponse {
            status: 200,
            retry_after: None,
            body: serde_json::json!({ "text": body, "languages": ["en"] }).to_string(),
        })
    }
    fn err_resp(status: u16, retry_after: Option<Duration>) -> Result<HttpResponse> {
        Ok(HttpResponse {
            status,
            retry_after,
            body: format!("error {status}"),
        })
    }

    fn backend(
        script: Vec<Result<HttpResponse>>,
        policy: TranscriptionPolicy,
    ) -> (
        OpenAiTranscription,
        Arc<FakeExecutor>,
        Arc<RecordingSleeper>,
    ) {
        let exec = FakeExecutor::new(script);
        let sleeper = Arc::new(RecordingSleeper::default());
        let b = OpenAiTranscription::with_parts(
            "http://mock.local/v1/audio/transcriptions".into(),
            "sk-test".into(),
            policy,
            exec.clone(),
            sleeper.clone(),
        );
        (b, exec, sleeper)
    }

    fn ctx_with_prompt(v: Option<&str>) -> TranscriptionContext<'_> {
        TranscriptionContext {
            prompt: v,
            keywords: &[],
            audio_format: crate::audio::UploadFormat::wav(),
        }
    }

    #[tokio::test]
    async fn saved_key_is_used_by_the_same_backend_instance() {
        struct MutableKey(Mutex<Option<String>>);
        impl crate::bootstrap::KeychainReader for MutableKey {
            fn read(&self, _: &str, _: &str) -> Option<String> {
                self.0.lock().unwrap().clone()
            }
        }
        let key = Arc::new(MutableKey(Mutex::new(None)));
        let (backend, executor, _) =
            backend(vec![ok_resp("ready")], TranscriptionPolicy::default());
        let backend = backend.with_keychain(key.clone(), None);
        *key.0.lock().unwrap() = Some("saved-during-this-launch".into());
        backend
            .transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            executor.seen.lock().unwrap()[0].api_key,
            "saved-during-this-launch"
        );
    }

    /// macOS asks before it lets a newly built Shama read the saved key, and the
    /// read does not return until someone answers.
    #[tokio::test]
    async fn an_unanswered_keychain_question_holds_up_nothing_else() {
        struct Unanswered(Mutex<std::sync::mpsc::Receiver<()>>);
        impl crate::bootstrap::KeychainReader for Unanswered {
            fn read(&self, _: &str, _: &str) -> Option<String> {
                let _ = self.0.lock().unwrap().recv_timeout(Duration::from_secs(5));
                None
            }
        }
        let (answer, question) = std::sync::mpsc::channel();
        let (backend, _, _) = backend(vec![], TranscriptionPolicy::default());
        let backend = backend.with_keychain(Arc::new(Unanswered(Mutex::new(question))), None);
        let cancel = CancellationToken::new();
        let context = ctx_with_prompt(None);
        let started = std::time::Instant::now();
        let (outcome, ()) = tokio::join!(
            backend.transcribe(AudioBytes(vec![]), &context, cancel.clone()),
            async { cancel.cancel() },
        );
        let waited = started.elapsed();
        drop(answer);
        assert!(matches!(outcome, Err(AppError::Cancelled)), "{outcome:?}");
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test]
    async fn builds_request_with_model_format_prompt_keywords_and_audio() {
        let (b, exec, _) = backend(vec![ok_resp("hi")], TranscriptionPolicy::default());
        let keywords = vec!["Shama".to_string(), "auth token".to_string()];
        let ctx = TranscriptionContext {
            prompt: Some("Dictation into a field named \"Session name\"."),
            keywords: &keywords,
            audio_format: crate::audio::UploadFormat::wav(),
        };
        let out = b
            .transcribe(AudioBytes(vec![1, 2, 3]), &ctx, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, RawTranscript("hi".into()));
        let seen = &exec.seen.lock().unwrap()[0];
        assert_eq!(seen.url, "http://mock.local/v1/audio/transcriptions");
        assert_eq!(seen.api_key, "sk-test");
        assert_eq!(seen.model, "gpt-transcribe");
        assert_eq!(seen.response_format, "json");
        assert_eq!(seen.filename, "audio.wav");
        assert_eq!(seen.mime, "audio/wav");
        assert_eq!(seen.audio, vec![1, 2, 3]);
        assert_eq!(
            seen.prompt.as_deref(),
            Some("Dictation into a field named \"Session name\".")
        );
        assert_eq!(seen.keywords, keywords);
    }

    #[tokio::test]
    async fn unreadable_success_body_fails_without_quoting_it() {
        let (b, _, _) = backend(
            vec![Ok(HttpResponse {
                status: 200,
                retry_after: None,
                body: "private words that are not JSON".into(),
            })],
            TranscriptionPolicy::default(),
        );
        let err = b
            .transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("unreadable transcript"), "{err}");
        assert!(!err.contains("private words"), "{err}");
    }

    #[tokio::test]
    async fn builds_request_with_supplied_audio_format() {
        let (b, exec, _) = backend(vec![ok_resp("hi")], TranscriptionPolicy::default());
        let mut ctx = ctx_with_prompt(None);
        ctx.audio_format =
            crate::audio::UploadFormat::from_upload(Some("recording.webm"), Some("audio/webm"));

        b.transcribe(
            AudioBytes(vec![0x1a, 0x45, 0xdf, 0xa3]),
            &ctx,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let seen = &exec.seen.lock().unwrap()[0];
        assert_eq!(seen.filename, "audio.webm");
        assert_eq!(seen.mime, "audio/webm");
        assert_eq!(seen.audio, vec![0x1a, 0x45, 0xdf, 0xa3]);
    }

    #[tokio::test]
    async fn empty_or_absent_prompt_is_omitted() {
        // No prompt supplied.
        let (b, exec, _) = backend(vec![ok_resp("x")], TranscriptionPolicy::default());
        b.transcribe(
            AudioBytes(vec![]),
            &ctx_with_prompt(None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(exec.seen.lock().unwrap()[0].prompt.is_none());

        // An empty prompt counts as absent.
        let (b2, exec2, _) = backend(vec![ok_resp("x")], TranscriptionPolicy::default());
        b2.transcribe(
            AudioBytes(vec![]),
            &ctx_with_prompt(Some("")),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(exec2.seen.lock().unwrap()[0].prompt.is_none());
    }

    #[tokio::test]
    async fn retries_once_on_500_then_succeeds() {
        let (b, exec, sleeper) = backend(
            vec![err_resp(500, None), ok_resp("recovered")],
            TranscriptionPolicy::default(),
        );
        let out = b
            .transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, RawTranscript("recovered".into()));
        assert_eq!(exec.calls(), 2, "should retry exactly once");
        // Backed off once with ~500ms (+ jitter < 500).
        let waits = sleeper.waits.lock().unwrap();
        assert_eq!(waits.len(), 1);
        assert!(waits[0] >= Duration::from_millis(500) && waits[0] < Duration::from_millis(1000));
    }

    #[tokio::test]
    async fn does_not_retry_more_than_policy_allows() {
        // Two 503s with retry_attempts=1 → 2 calls total, then Err.
        let (b, exec, _) = backend(
            vec![err_resp(503, None), err_resp(503, None)],
            TranscriptionPolicy::default(),
        );
        let err = b
            .transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(err, Err(AppError::Transcription(_))));
        assert_eq!(exec.calls(), 2);
    }

    #[tokio::test]
    async fn does_not_retry_on_400() {
        // A non-408/429 4xx is caller-side: no retry (FR-G5.11).
        let (b, exec, sleeper) = backend(
            vec![err_resp(400, None), ok_resp("never")],
            TranscriptionPolicy::default(),
        );
        let err = b
            .transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(err, Err(AppError::Transcription(_))));
        assert_eq!(exec.calls(), 1, "400 must not be retried");
        assert!(sleeper.waits.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn retries_on_408_and_429() {
        for status in [408u16, 429] {
            let (b, exec, _) = backend(
                vec![err_resp(status, None), ok_resp("ok")],
                TranscriptionPolicy::default(),
            );
            let out = b
                .transcribe(
                    AudioBytes(vec![]),
                    &ctx_with_prompt(None),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(out, RawTranscript("ok".into()));
            assert_eq!(exec.calls(), 2, "status {status} should retry");
        }
    }

    #[tokio::test]
    async fn honors_retry_after_on_429_capped_to_total_timeout() {
        let policy = TranscriptionPolicy {
            total_timeout: Duration::from_secs(5),
            ..Default::default()
        };
        // Retry-After of 3s is honored verbatim (< total timeout).
        let (b, _exec, sleeper) = backend(
            vec![err_resp(429, Some(Duration::from_secs(3))), ok_resp("ok")],
            policy,
        );
        b.transcribe(
            AudioBytes(vec![]),
            &ctx_with_prompt(None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(sleeper.waits.lock().unwrap()[0], Duration::from_secs(3));

        // Retry-After larger than the total timeout is capped to it.
        let (b2, _e2, sleeper2) = backend(
            vec![err_resp(429, Some(Duration::from_secs(99))), ok_resp("ok")],
            policy,
        );
        b2.transcribe(
            AudioBytes(vec![]),
            &ctx_with_prompt(None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(sleeper2.waits.lock().unwrap()[0], Duration::from_secs(5));
    }

    #[tokio::test]
    async fn retries_on_transport_error_then_succeeds() {
        let (b, exec, _) = backend(
            vec![
                Err(AppError::Transcription("timeout".into())),
                ok_resp("late"),
            ],
            TranscriptionPolicy::default(),
        );
        let out = b
            .transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, RawTranscript("late".into()));
        assert_eq!(exec.calls(), 2);
    }

    #[tokio::test]
    async fn transport_error_backoff_is_jittered_like_http_backoff() {
        // The transport-error retry path must use the same jittered backoff as
        // the HTTP-error path (FR-G5.11 "500 ms jittered"), so concurrent
        // clients don't retry in lockstep. Jitter is in [0, base): every wait
        // lands in [base, 2*base), and across many draws they are not all equal.
        let mut waits = Vec::new();
        for _ in 0..16 {
            let (b, _, sleeper) = backend(
                vec![
                    Err(AppError::Transcription("timeout".into())),
                    ok_resp("late"),
                ],
                TranscriptionPolicy::default(),
            );
            b.transcribe(
                AudioBytes(vec![]),
                &ctx_with_prompt(None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            waits.extend(sleeper.waits.lock().unwrap().iter().copied());
        }
        assert_eq!(waits.len(), 16);
        for w in &waits {
            assert!(
                *w >= Duration::from_millis(500) && *w < Duration::from_millis(1000),
                "wait {w:?} outside jittered [base, 2*base)"
            );
        }
        assert!(
            waits.iter().any(|w| *w != waits[0]),
            "16 identical backoffs — transport path is not jittered"
        );
    }

    #[tokio::test]
    async fn precancelled_token_returns_cancelled_without_calling_executor() {
        let (b, exec, _) = backend(vec![ok_resp("never")], TranscriptionPolicy::default());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = b
            .transcribe(AudioBytes(vec![]), &ctx_with_prompt(None), cancel)
            .await;
        assert!(matches!(err, Err(AppError::Cancelled)));
        assert_eq!(exec.calls(), 0);
    }

    #[tokio::test]
    async fn cancellation_during_backoff_aborts_retry() {
        // First call fails retryably; cancel fires; the select! must pick the
        // cancel branch instead of sleeping/retrying.
        let cancel = CancellationToken::new();
        let exec = FakeExecutor::new(vec![err_resp(500, None), ok_resp("unreached")]);
        // A sleeper that cancels the token the moment a backoff is requested.
        struct CancelOnSleep(CancellationToken);
        #[async_trait]
        impl Sleeper for CancelOnSleep {
            async fn sleep(&self, _dur: Duration) {
                self.0.cancel();
                // Never resolve, forcing the select to take the cancel branch.
                std::future::pending::<()>().await;
            }
        }
        let b = OpenAiTranscription::with_parts(
            "http://mock.local".into(),
            "sk".into(),
            TranscriptionPolicy::default(),
            exec.clone(),
            Arc::new(CancelOnSleep(cancel.clone())),
        );
        let err = b
            .transcribe(AudioBytes(vec![]), &ctx_with_prompt(None), cancel)
            .await;
        assert!(matches!(err, Err(AppError::Cancelled)));
        // Only the first attempt ran; the retry was aborted by cancellation.
        assert_eq!(exec.calls(), 1);
    }

    #[test]
    fn parse_retry_after_seconds_only() {
        assert_eq!(parse_retry_after("3"), Some(Duration::from_secs(3)));
        assert_eq!(parse_retry_after("  10 "), Some(Duration::from_secs(10)));
        // HTTP-date form is intentionally unsupported in v1.
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
    }

    #[test]
    fn reqwest_executor_builds_with_policy_timeouts() {
        // Construction must not fail with the default policy.
        let exec = ReqwestExecutor::new(TranscriptionPolicy::default());
        assert!(exec.is_ok());
    }

    #[test]
    fn debug_redacts_api_key_and_audio_and_prompt() {
        // The hand-impl Debug must never leak the bearer key or payload bytes
        // (it shows audio by len + prompt by char-count only, §6 redaction).
        let req = TranscriptionRequest {
            url: "http://mock.local/v1/audio/transcriptions".into(),
            api_key: "sk-super-secret-key".into(),
            model: MODEL,
            response_format: "json",
            filename: "audio.wav",
            mime: "audio/wav",
            prompt: Some("Dictation about Shama.".into()),
            keywords: vec!["secret-project".into()],
            audio: vec![0xAA, 0xBB, 0xCC, 0xDD].into(),
        };
        let dbg = format!("{req:?}");
        assert!(
            !dbg.contains("sk-super-secret-key"),
            "api_key must be redacted: {dbg}"
        );
        assert!(dbg.contains("<redacted>"));
        // Audio shown by length, not contents.
        assert!(dbg.contains("audio_bytes: 4"));
        assert!(!dbg.contains("AA") && !dbg.contains("170"));
        // Prompt shown by char count, not its text.
        assert!(dbg.contains("prompt_chars"));
        assert!(!dbg.contains("Shama"), "prompt text must not leak: {dbg}");
        assert!(dbg.contains("keyword_count: 1"));
        assert!(!dbg.contains("secret-project"), "keywords leaked: {dbg}");
    }
}
