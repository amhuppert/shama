//! Dictation into another app's text field (FR-G10).
//!
//! The caller owns the microphone and the field; Shama turns the clip into text
//! and hands it back. Nothing here touches Shama's own recording state, so field
//! dictation runs beside the [`StateActor`](crate::actor::StateActor) rather than
//! through it: several clips may be in progress, the hotkeys stay available, and
//! the clipboard is left alone.
//!
//! The work is split where the caller has something to show. [`listen`] ends with
//! the raw transcript and [`write`] ends with the cleaned text. Dropping either
//! future abandons the clip: the HTTP request is closed, Claude is killed, and no
//! history row is written.
//!
//! [`listen`]: FieldDictation::listen
//! [`write`]: FieldDictation::write

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::actor::pipeline::{
    assemble_field_prompts, assemble_normal_prompts, diagnostic_session, field_keywords,
    normal_keywords, session_from_cleanup, AssembledPrompts, PromptSet,
};
use crate::actor::SnapshotResolver;
use crate::audio::UploadFormat;
use crate::backends::{AudioBytes, CleanupBackend, TranscriptionBackend, TranscriptionContext};
use crate::domain::events::UiEvent;
use crate::domain::field::FieldContext;
use crate::domain::ids::Mode;
use crate::domain::snapshot::RecordingConfigSnapshot;
use crate::domain::speech::heard_speech;
use crate::error::Result;
use crate::history::models::SessionStatus;
use crate::history::queries::NewSession;
use crate::history::HistoryStore;

/// One clip to turn into text.
pub struct DictationRequest {
    pub audio: Vec<u8>,
    pub audio_format: UploadFormat,
    /// Directory whose `voice.json` applies (FR-G10.6).
    pub project_path: Option<String>,
    /// The field being dictated into. Without it the text is cleaned the way a
    /// clipboard recording is.
    pub field: Option<FieldContext>,
}

/// What was said, ready to be cleaned by [`FieldDictation::write`].
pub struct Transcript {
    raw_text: String,
    field: Option<FieldContext>,
    snapshot: RecordingConfigSnapshot,
    prompts: AssembledPrompts,
}

impl Transcript {
    pub fn raw_text(&self) -> &str {
        &self.raw_text
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DictationStatus {
    Ok,
    /// Claude failed, so `clean_text` is the transcript as heard.
    CleanupFallback,
}

/// The finished text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dictation {
    pub raw_text: String,
    pub clean_text: String,
    pub status: DictationStatus,
    /// `None` when the text was produced but history could not be saved.
    pub session_id: Option<i64>,
}

#[derive(Clone)]
pub struct FieldDictation {
    pub transcription: Arc<dyn TranscriptionBackend>,
    pub cleanup: Arc<dyn CleanupBackend>,
    pub snapshot_resolver: Arc<dyn SnapshotResolver>,
    pub store: HistoryStore,
    pub events: broadcast::Sender<UiEvent>,
    /// FR-G5.12 cap on the keywords sent to OpenAI.
    pub transcription_cap_bytes: usize,
}

impl FieldDictation {
    /// Transcribe the clip. `None` means nobody spoke, which leaves no history.
    pub async fn listen(&self, request: DictationRequest) -> Result<Option<Transcript>> {
        let (snapshot, notes) = self
            .snapshot_resolver
            .resolve(None, request.project_path.as_deref());
        for note in &notes {
            tracing::debug!(diagnostic = %note, "snapshot resolution diagnostic");
        }

        let field = request.field;
        let assemble = |raw: &str| match &field {
            Some(context) => assemble_field_prompts(
                &snapshot,
                context,
                raw,
                field_keywords(&snapshot, context, self.transcription_cap_bytes),
            ),
            None => assemble_normal_prompts(
                &snapshot,
                PromptSet::Clipboard,
                raw,
                normal_keywords(
                    &snapshot,
                    PromptSet::Clipboard,
                    self.transcription_cap_bytes,
                ),
            ),
        };

        let before_speech = assemble("");
        tracing::debug!(
            audio_bytes = request.audio.len(),
            audio_mime = request.audio_format.mime,
            keywords = before_speech.transcription_keywords.len(),
            "submitting field dictation for transcription"
        );
        let heard = self
            .transcription
            .transcribe(
                AudioBytes(request.audio),
                &TranscriptionContext {
                    prompt: before_speech.transcription_prompt.as_deref(),
                    keywords: &before_speech.transcription_keywords,
                    audio_format: request.audio_format,
                },
                CancellationToken::new(),
            )
            .await;

        let raw_text = match heard {
            Ok(transcript) => transcript.0.trim().to_string(),
            Err(error) => {
                self.save(diagnostic_session(
                    now_ms(),
                    None,
                    Mode::Serve,
                    SessionStatus::TranscribeFailed,
                    None,
                    UNKNOWN_DURATION_MS,
                    Some(error.to_string()),
                    &snapshot,
                ))
                .await;
                return Err(error);
            }
        };
        if !heard_speech(&raw_text) {
            return Ok(None);
        }
        let prompts = assemble(&raw_text);
        Ok(Some(Transcript {
            raw_text,
            field,
            snapshot,
            prompts,
        }))
    }

    /// Clean the transcript, fit it to the field, and record it. Always returns
    /// text: when Claude fails, that text is the transcript.
    pub async fn write(&self, transcript: Transcript) -> Dictation {
        let Transcript {
            raw_text,
            field,
            snapshot,
            mut prompts,
        } = transcript;
        let format = field.map(|context| context.field.format);

        let outcome = match format {
            Some(format) if !format.needs_cleanup() => {
                prompts.cleanup.system_prompt.clear();
                prompts.cleanup.user_prompt.clear();
                prompts.cleanup.model = None;
                Ok(format.fit_transcript(&raw_text))
            }
            _ => self
                .cleanup
                .clean(&prompts.cleanup, CancellationToken::new())
                .await
                .map(|text| match format {
                    Some(format) => format.fit_cleaned(&text),
                    None => text,
                }),
        };
        if outcome.is_err() {
            // The reason is saved with the session; Claude's words stay out of the log.
            tracing::warn!("cleanup failed; returning the transcript as heard");
        }

        let mut session = session_from_cleanup(
            now_ms(),
            None,
            Mode::Serve,
            raw_text.clone(),
            UNKNOWN_DURATION_MS,
            &outcome,
            &prompts,
            &snapshot,
            &[],
        );
        let (clean_text, status) = match outcome {
            Ok(text) => (text, DictationStatus::Ok),
            Err(_) => (
                format.map_or_else(|| raw_text.clone(), |f| f.fit_transcript(&raw_text)),
                DictationStatus::CleanupFallback,
            ),
        };
        session.clean_text = Some(clean_text.clone());
        Dictation {
            raw_text,
            clean_text,
            status,
            session_id: self.save(session).await,
        }
    }

    /// Record the clip. The caller still gets its text if history is unavailable.
    async fn save(&self, session: NewSession) -> Option<i64> {
        match self.store.insert_session(session).await {
            Ok(id) => {
                let _ = self.events.send(UiEvent::HistoryChanged);
                Some(id)
            }
            Err(error) => {
                tracing::error!(%error, "field dictation could not be saved to history");
                None
            }
        }
    }
}

/// Uploaded clips are not decoded, so their length is not known.
const UNKNOWN_DURATION_MS: i64 = 0;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::domain::ids::ProjectId;
    use crate::history::store::NoopWipeNotifier;
    use std::sync::Mutex;

    /// Records the `projectPath` it was asked about and echoes it back in the
    /// snapshot, the way the production resolver does.
    #[derive(Default)]
    pub struct SpyResolver {
        pub seen: Mutex<Option<Option<String>>>,
    }

    impl SnapshotResolver for SpyResolver {
        fn resolve(
            &self,
            _active: Option<&ProjectId>,
            path: Option<&str>,
        ) -> (RecordingConfigSnapshot, Vec<String>) {
            *self.seen.lock().unwrap() = Some(path.map(str::to_string));
            let snapshot = RecordingConfigSnapshot {
                voice_json_path: path.map(|p| format!("{p}/voice.json")),
                claude_model: Some("sonnet".into()),
                ..Default::default()
            };
            (snapshot, Vec::new())
        }
    }

    pub async fn temp_store() -> (HistoryStore, tempfile::TempDir) {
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
        (store, tmp)
    }

    pub fn service(
        transcription: Arc<dyn TranscriptionBackend>,
        cleanup: Arc<dyn CleanupBackend>,
        store: HistoryStore,
    ) -> FieldDictation {
        FieldDictation {
            transcription,
            cleanup,
            snapshot_resolver: Arc::new(SpyResolver::default()),
            store,
            events: broadcast::channel(16).0,
            transcription_cap_bytes: 8 * 1024,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::backends::{FakeCleanup, FakeTranscriber};
    use crate::domain::field::{Field, FieldFormat, Surrounding};
    use crate::domain::prompt::PersistedPromptInputs;
    use crate::error::AppError;
    use crate::history::models::SessionMode;

    fn field(format: FieldFormat) -> FieldContext {
        FieldContext {
            field: Field {
                label: "Session name".into(),
                format,
            },
            before: String::new(),
            after: String::new(),
            surroundings: vec![Surrounding {
                label: "Last message".into(),
                text: "The retry loop is fixed.".into(),
            }],
            terms: vec!["auth-refresh".into()],
        }
    }

    fn clip(field: Option<FieldContext>) -> DictationRequest {
        DictationRequest {
            audio: vec![1, 2, 3],
            audio_format: UploadFormat::wav(),
            project_path: None,
            field,
        }
    }

    fn cleaned(text: &str) -> Arc<FakeCleanup> {
        Arc::new(FakeCleanup::returning(Ok(text.into())))
    }

    #[tokio::test]
    async fn a_field_dictation_is_cleaned_fitted_and_recorded() {
        let (store, _tmp) = temp_store().await;
        let transcriber = Arc::new(FakeTranscriber::returning(" call it auth token refresh. "));
        let service = service(
            transcriber.clone(),
            cleaned("Auth token\nrefresh"),
            store.clone(),
        );
        let mut events = service.events.subscribe();

        let transcript = service
            .listen(clip(Some(field(FieldFormat::Title))))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(transcript.raw_text(), "call it auth token refresh.");
        assert_eq!(*transcriber.last_keywords.lock().unwrap(), ["auth-refresh"]);
        let prompt = transcriber.last_prompt.lock().unwrap().clone().unwrap();
        assert!(prompt.contains("Session name") && !prompt.contains("retry loop"));

        let done = service.write(transcript).await;
        assert_eq!(done.clean_text, "Auth token refresh");
        assert_eq!(done.status, DictationStatus::Ok);
        assert_eq!(events.try_recv().unwrap(), UiEvent::HistoryChanged);

        let saved = store
            .get_session(done.session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.mode, SessionMode::Serve);
        assert_eq!(saved.clean_text.as_deref(), Some("Auth token refresh"));
        let inputs: PersistedPromptInputs =
            serde_json::from_str(saved.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert_eq!(inputs.transcription_keywords, ["auth-refresh"]);
        assert!(inputs.cleanup_prompt.contains("The retry loop is fixed."));
        assert_eq!(
            store.last_session_id().await.unwrap(),
            None,
            "correct-last keeps following recordings made in Shama"
        );
    }

    #[tokio::test]
    async fn silence_is_reported_without_asking_claude_or_leaving_history() {
        for quiet in ["", "[typing]"] {
            let (store, _tmp) = temp_store().await;
            let service = service(
                Arc::new(FakeTranscriber::returning(quiet)),
                cleaned("I don't see a transcription to clean up."),
                store.clone(),
            );
            let heard = service
                .listen(clip(Some(field(FieldFormat::Line))))
                .await
                .unwrap();
            assert!(heard.is_none());
            assert!(store.list_history(None, 10, 0).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn search_fields_return_the_transcript_without_cleanup() {
        let (store, _tmp) = temp_store().await;
        let service = service(
            Arc::new(FakeTranscriber::returning("Voice settings.")),
            Arc::new(FakeCleanup::returning(Err(AppError::Cleanup(
                "must not run".into(),
            )))),
            store.clone(),
        );
        let transcript = service
            .listen(clip(Some(field(FieldFormat::Search))))
            .await
            .unwrap()
            .unwrap();
        let done = service.write(transcript).await;
        assert_eq!(done.clean_text, "Voice settings");
        assert_eq!(done.status, DictationStatus::Ok);
        let saved = store
            .get_session(done.session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.cleanup_model, None);
    }

    #[tokio::test]
    async fn failed_cleanup_returns_the_transcript_fitted_to_the_field() {
        let (store, _tmp) = temp_store().await;
        let service = service(
            Arc::new(FakeTranscriber::returning("Auth token refresh.")),
            Arc::new(FakeCleanup::returning(Err(AppError::Cleanup(
                "claude exited".into(),
            )))),
            store.clone(),
        );
        let transcript = service
            .listen(clip(Some(field(FieldFormat::Title))))
            .await
            .unwrap()
            .unwrap();
        let done = service.write(transcript).await;
        assert_eq!(done.status, DictationStatus::CleanupFallback);
        assert_eq!(done.clean_text, "Auth token refresh");
        assert_eq!(done.raw_text, "Auth token refresh.");
        let saved = store
            .get_session(done.session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, SessionStatus::CleanupFallback);
        assert_eq!(saved.clean_text.as_deref(), Some("Auth token refresh"));
    }

    #[tokio::test]
    async fn failed_transcription_is_recorded_and_returned() {
        let (store, _tmp) = temp_store().await;
        let service = service(
            Arc::new(FakeTranscriber::failing("openai 500")),
            cleaned("unused"),
            store.clone(),
        );
        let failed = service.listen(clip(None)).await;
        assert!(matches!(failed, Err(AppError::Transcription(m)) if m == "openai 500"));
        let rows = store.list_history(None, 10, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session.status, SessionStatus::TranscribeFailed);
    }

    #[tokio::test]
    async fn text_survives_a_history_failure() {
        let (store, _tmp) = temp_store().await;
        let service = service(
            Arc::new(FakeTranscriber::returning("hello world")),
            cleaned("Hello, world."),
            store.clone(),
        );
        let transcript = service.listen(clip(None)).await.unwrap().unwrap();
        store
            .conn
            .call(|c| c.execute_batch("DROP TABLE sessions"))
            .await
            .unwrap();
        let done = service.write(transcript).await;
        assert_eq!(done.clean_text, "Hello, world.");
        assert_eq!(done.session_id, None);
    }
}
