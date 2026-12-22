//! Headless trace of field dictation running beside the state actor (FR-G10.2).
//!
//! Boots the production [`StateActor`] and [`FieldDictation`] the way `main.rs`
//! wires them: one [`HistoryStore`], one event channel, shared backends. The
//! backends are fakes and there is no eframe window. The trace proves that a
//! dictation lands in history while everything the hotkeys own (phase,
//! clipboard, microphone, correction target) stays as it was.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use shama::actor::{ActorBackends, SnapshotResolver, StateActor};
use shama::audio::UploadFormat;
use shama::backends::{
    AudioBytes, CleanupBackend, PreparedCleanup, RawTranscript, TranscriptionBackend,
    TranscriptionContext,
};
use shama::config::AppConfig;
use shama::dictation::{DictationRequest, DictationStatus, FieldDictation};
use shama::domain::events::UiEvent;
use shama::domain::field::FieldContext;
use shama::domain::ids::ProjectId;
use shama::domain::snapshot::RecordingConfigSnapshot;
use shama::domain::state::{AppState, Phase};
use shama::history::models::{SessionMode, SessionStatus};
use shama::history::store::{HistoryStore, NoopWipeNotifier};
use shama::platform::{
    ClipboardBackend, FeedbackSoundBackend, FeedbackSoundEvent, NoticeLevel, NotificationBackend,
};
use shama::Result;

// ---------------------------------------------------------------------------
// Fakes (integration tests can't see the crate's `#[cfg(test)]` fakes).
// ---------------------------------------------------------------------------

struct FakeTranscriber {
    text: String,
}
#[async_trait::async_trait]
impl TranscriptionBackend for FakeTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioBytes,
        _ctx: &TranscriptionContext<'_>,
        _cancel: CancellationToken,
    ) -> Result<RawTranscript> {
        Ok(RawTranscript(self.text.clone()))
    }
}

struct FakeCleanup {
    outcome: String,
}
#[async_trait::async_trait]
impl CleanupBackend for FakeCleanup {
    async fn clean(&self, _input: &PreparedCleanup, _cancel: CancellationToken) -> Result<String> {
        Ok(self.outcome.clone())
    }
}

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
struct NoopNotifier;
impl NotificationBackend for NoopNotifier {
    fn notify(&self, _level: NoticeLevel, _title: &str, _body: &str) {}
}

#[derive(Default)]
struct NoopSound;
impl FeedbackSoundBackend for NoopSound {
    fn play(&self, _event: FeedbackSoundEvent, _beep_enabled: bool) {}
}

/// A fixed-snapshot resolver (the headless trace doesn't exercise § 4.0.4).
struct FixedResolver(RecordingConfigSnapshot);
impl SnapshotResolver for FixedResolver {
    fn resolve(
        &self,
        _active: Option<&ProjectId>,
        _serve_path: Option<&str>,
    ) -> (RecordingConfigSnapshot, Vec<String>) {
        (self.0.clone(), Vec::new())
    }
}

// ---------------------------------------------------------------------------
// The trace.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn field_dictation_runs_beside_the_actor_without_disturbing_it() {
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
    let clipboard = Arc::new(RecordingClipboard::default());
    let backends = ActorBackends {
        transcription: Arc::new(FakeTranscriber {
            text: "hello world".into(),
        }),
        cleanup: Arc::new(FakeCleanup {
            outcome: "Hello, world.".into(),
        }),
        clipboard: clipboard.clone(),
        notification: Arc::new(NoopNotifier),
        feedback: Arc::new(NoopSound),
        snapshot_resolver: Arc::new(FixedResolver(RecordingConfigSnapshot::default())),
        audio_capture: Arc::new(NoMicrophone),
    };
    let dictation = FieldDictation {
        transcription: backends.transcription.clone(),
        cleanup: backends.cleanup.clone(),
        snapshot_resolver: backends.snapshot_resolver.clone(),
        store: store.clone(),
        events: tokio::sync::broadcast::channel(1).0,
        transcription_cap_bytes: 8 * 1024,
    };
    let (actor, handles) = StateActor::new(
        backends,
        store.clone(),
        AppConfig::default(),
        AppState::default(),
    );
    let dictation = FieldDictation {
        events: handles.event_tx.clone(),
        ..dictation
    };
    let mut events = handles.event_tx.subscribe();
    tokio::spawn(actor.run());

    let request = DictationRequest {
        audio: b"webm bytes".to_vec(),
        audio_format: UploadFormat::from_upload(Some("recording.webm"), None),
        project_path: None,
        field: Some(
            FieldContext::from_json(r#"{"field":{"label":"Comment","format":"markdown"}}"#)
                .unwrap(),
        ),
    };
    let transcript = dictation
        .listen(request)
        .await
        .unwrap()
        .expect("speech was heard");
    let done = dictation.write(transcript).await;
    assert_eq!(done.raw_text, "hello world");
    assert_eq!(done.clean_text, "Hello, world.");
    assert_eq!(done.status, DictationStatus::Ok);

    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("no event arrived")
        .unwrap();
    assert_eq!(
        event,
        UiEvent::HistoryChanged,
        "history refreshes, no toast"
    );

    let session = store
        .get_session(done.session_id.unwrap())
        .await
        .unwrap()
        .expect("session row");
    assert_eq!(session.mode, SessionMode::Serve);
    assert_eq!(session.status, SessionStatus::Ok);

    let state = handles.state_rx.borrow().clone();
    assert_eq!(state.phase, Phase::Idle);
    assert_eq!(state.last_session_id, None);
    assert_eq!(*clipboard.last.lock().unwrap(), None);
}

struct NoMicrophone;
impl shama::audio::capture::AudioCapture for NoMicrophone {
    fn open(&self) -> shama::Result<shama::audio::capture::CaptureSession> {
        panic!("field dictation must not open the microphone")
    }
}
