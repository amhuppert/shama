//! Headless end-to-end integration trace (build-layer **L5**).
//!
//! Boots the production [`StateActor`] on a real Tokio runtime with a real
//! (temp) [`HistoryStore`] and **fake** transcription/cleanup/platform backends,
//! then drives a full record → transcribe → clean → *session-committed* pipeline
//! **without any eframe window** (spec § 16.1 deterministic actor trace, § 9.1
//! pipeline). This is the L5 wiring smoke test: it proves the DI seams compose,
//! the actor's run loop services commands, the watch/broadcast channels publish,
//! and a durable `ok` session lands in SQLite — the same flow `main.rs` wires.
//!
//! The end-to-end audio is carried via the `serve` command path
//! ([`Command::ServeTranscribe`]) because it threads encoded bytes straight through
//! the running actor's pipeline and returns the durable result over a oneshot —
//! a true headless trace that needs no `cpal` device and no `supply_audio` hook
//! (which is only reachable on the actor's own task). The hotkey/clipboard path
//! is covered by the colocated `#[cfg(test)]` actor unit tests in
//! `src/actor/mod.rs`; here we exercise the *spawned* run loop the binary uses.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use shama::actor::{ActorBackends, SnapshotResolver, StateActor};
use shama::backends::{
    AudioBytes, CleanupBackend, CleanupInput, CleanupOutcome, RawTranscript, TranscriptionBackend,
    TranscriptionContext,
};
use shama::config::AppConfig;
use shama::domain::commands::{Command, ServeStatus, ServeTranscribe};
use shama::domain::ids::{Mode, ProjectId};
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
    fail: Option<String>,
}
#[async_trait::async_trait]
impl TranscriptionBackend for FakeTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioBytes,
        _ctx: &TranscriptionContext<'_>,
        _cancel: CancellationToken,
    ) -> Result<RawTranscript> {
        match &self.fail {
            Some(msg) => Err(shama::AppError::Transcription(msg.clone())),
            None => Ok(RawTranscript(self.text.clone())),
        }
    }
}

struct FakeCleanup {
    outcome: CleanupOutcome,
}
#[async_trait::async_trait]
impl CleanupBackend for FakeCleanup {
    async fn clean(
        &self,
        _input: CleanupInput<'_>,
        _cancel: CancellationToken,
    ) -> Result<CleanupOutcome> {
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
// Harness: build the production actor + a temp store, spawn the run loop.
// ---------------------------------------------------------------------------

struct Harness {
    command_tx: tokio::sync::mpsc::Sender<Command>,
    state_rx: tokio::sync::watch::Receiver<AppState>,
    event_rx: tokio::sync::broadcast::Receiver<shama::domain::events::UiEvent>,
    store: HistoryStore,
    clipboard: Arc<RecordingClipboard>,
    _tmp: tempfile::TempDir,
}

async fn boot(
    transcriber: Arc<dyn TranscriptionBackend>,
    cleanup: Arc<dyn CleanupBackend>,
) -> Harness {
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
        transcription: transcriber,
        cleanup,
        clipboard: clipboard.clone(),
        notification: Arc::new(NoopNotifier),
        feedback: Arc::new(NoopSound),
        snapshot_resolver: Arc::new(FixedResolver(RecordingConfigSnapshot::default())),
        audio_capture: None, // injected via supply_audio in this headless test
    };

    let (actor, handles) =
        StateActor::new(backends, store.clone(), AppConfig::default(), AppState::default());
    let command_tx = handles.command_tx.clone();
    let state_rx = handles.state_rx.clone();
    let event_rx = handles.event_tx.subscribe();
    // Spawn the production run loop (the same one main.rs spawns).
    tokio::spawn(actor.run());

    Harness {
        command_tx,
        state_rx,
        event_rx,
        store,
        clipboard,
        _tmp: tmp,
    }
}

/// Wait (bounded) until `pred` over the latest published state holds.
async fn wait_state<F: Fn(&AppState) -> bool>(
    rx: &mut tokio::sync::watch::Receiver<AppState>,
    pred: F,
) -> AppState {
    for _ in 0..200 {
        if pred(&rx.borrow()) {
            return rx.borrow().clone();
        }
        let _ = tokio::time::timeout(Duration::from_millis(25), rx.changed()).await;
    }
    panic!("state predicate never satisfied; last = {:?}", rx.borrow());
}

// ---------------------------------------------------------------------------
// The end-to-end trace.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn record_transcribe_clean_commits_session_end_to_end() {
    let mut h = boot(
        Arc::new(FakeTranscriber {
            text: "hello world".into(),
            fail: None,
        }),
        Arc::new(FakeCleanup {
            outcome: CleanupOutcome::Ok {
                text: "Hello, world.".into(),
            },
        }),
    )
    .await;

    // Sanity: the spawned run loop services commands — a StartRecording from the
    // command funnel advances the published phase to Recording (the hotkey path).
    h.command_tx
        .send(Command::StartRecording(Mode::Clipboard))
        .await
        .unwrap();
    wait_state(&mut h.state_rx, |s| s.phase == Phase::Recording).await;
    // Cancel it (discard) so the pipeline is free for the serve trace.
    h.command_tx.send(Command::Cancel).await.unwrap();
    wait_state(&mut h.state_rx, |s| s.phase == Phase::Idle).await;

    // Full record→transcribe→clean→commit via the serve path (carries encoded audio
    // straight through the running actor and replies with the durable result).
    let (reply_tx, reply_rx) = oneshot::channel();
    h.command_tx
        .send(Command::ServeTranscribe(ServeTranscribe {
            audio: b"RIFF....headless-wav".to_vec(),
            audio_format: shama::audio::AudioFormat::wav(),
            project_path: None,
            context: None,
            reply: reply_tx,
        }))
        .await
        .unwrap();

    let resp = tokio::time::timeout(Duration::from_secs(5), reply_rx)
        .await
        .expect("pipeline timed out")
        .expect("actor dropped the reply")
        .expect("serve transcription failed");

    // The durable result is an `ok` session with the cleaned text.
    assert_eq!(resp.status, ServeStatus::Ok);
    assert_eq!(resp.raw_text, "hello world");
    assert_eq!(resp.clean_text, "Hello, world.");
    assert!(resp.session_id > 0);

    // Back to Idle after commit.
    wait_state(&mut h.state_rx, |s| s.phase == Phase::Idle).await;

    // SessionCommitted event was broadcast for this session.
    let mut saw_commit = false;
    while let Ok(ev) = h.event_rx.try_recv() {
        if matches!(
            ev,
            shama::domain::events::UiEvent::SessionCommitted { session_id, .. }
                if session_id == resp.session_id
        ) {
            saw_commit = true;
        }
    }
    assert!(saw_commit, "expected a SessionCommitted event");

    // The durable SQLite row matches (mode=serve, status=ok, cleaned text).
    let session = h
        .store
        .get_session(resp.session_id)
        .await
        .unwrap()
        .expect("session row");
    assert_eq!(session.mode, SessionMode::Serve);
    assert_eq!(session.status, SessionStatus::Ok);
    assert_eq!(session.clean_text.as_deref(), Some("Hello, world."));
    assert_eq!(session.raw_text.as_deref(), Some("hello world"));

    // The clipboard received the cleaned text (§ 9.1 step 7).
    assert_eq!(h.clipboard.last.lock().unwrap().as_deref(), Some("Hello, world."));

    // last_session_id now points at the committed session (correction-eligible).
    let final_state = h.state_rx.borrow().clone();
    assert_eq!(final_state.last_session_id, Some(resp.session_id));
}

/// A transcription failure produces a `transcribe_failed` durable row and a
/// 5xx-style serve error, without committing an `ok` session (§ 9.1 step 8).
#[tokio::test]
async fn transcription_failure_writes_failed_row_and_errs() {
    let mut h = boot(
        Arc::new(FakeTranscriber {
            text: String::new(),
            fail: Some("openai 500".into()),
        }),
        Arc::new(FakeCleanup {
            outcome: CleanupOutcome::Ok {
                text: "unused".into(),
            },
        }),
    )
    .await;

    let (reply_tx, reply_rx) = oneshot::channel();
    h.command_tx
        .send(Command::ServeTranscribe(ServeTranscribe {
            audio: b"RIFF....bad".to_vec(),
            audio_format: shama::audio::AudioFormat::wav(),
            project_path: None,
            context: None,
            reply: reply_tx,
        }))
        .await
        .unwrap();

    let result = tokio::time::timeout(Duration::from_secs(5), reply_rx)
        .await
        .expect("timed out")
        .expect("actor dropped reply");
    assert!(result.is_err(), "expected a pipeline error");

    wait_state(&mut h.state_rx, |s| s.phase == Phase::Idle).await;

    // A transcribe_failed diagnostic row exists; no ok session was committed.
    let rows = h.store.list_history(None, 10, 0).await.unwrap();
    assert!(rows
        .iter()
        .any(|r| r.session.status == SessionStatus::TranscribeFailed));
    assert!(!rows.iter().any(|r| r.session.status == SessionStatus::Ok));
}
