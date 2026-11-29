//! The state actor — the single source of truth for app phase and the owner of
//! the record → transcribe → clean → persist → clipboard pipeline (spec § 5.3,
//! § 5.4, § 5.6, § 9.1, § 9.4).
//!
//! # Architecture
//!
//! [`StateActor`] owns the canonical [`AppState`], a `watch::Sender<AppState>`
//! (latest-value state for the UI), and a `broadcast::Sender<UiEvent>` (cap 256,
//! discrete events). It consumes [`Command`]s from an `mpsc` channel — the *only*
//! way to drive a state change (UI viewports, hotkeys, the tray, and the HTTP
//! server all funnel through it, § 5.6). It holds every backend by `Arc<dyn …>`
//! and the [`HistoryStore`] by value (DI seam, § 16.1: tests inject fakes).
//!
//! # Concurrency model
//!
//! The actor is a single task running one [`run`](StateActor::run) loop. While a
//! pipeline stage is `await`ing a backend, the loop *also* listens for incoming
//! commands so a `Cancel`/`Quit` can be honored mid-flight: a `Cancel` trips the
//! in-flight job's [`CancellationToken`], which makes the awaiting backend return
//! [`AppError::Cancelled`]; the actor then runs the state-specific persistence
//! (spec § 5.3 "Durable attempt lifecycle"). This keeps everything in one task
//! with no shared-mutable state, so the §16.1 traces are deterministic.
//!
//! # Snapshot stability (§ 5.4)
//!
//! A [`RecordingJob`]'s [`RecordingConfigSnapshot`] is captured at `Recording`
//! entry. A mid-flight `SetActiveProject` updates only the *next* recording's
//! resolution input — the in-flight job carries its own immutable snapshot, so a
//! project switch cannot corrupt an in-progress transcription (§ 9.2 step 4).

pub mod pipeline;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::audio::capture::{AudioCapture, CaptureSession};
#[cfg(test)]
use crate::backends::PreparedCleanup;
use crate::backends::{
    AudioBytes, CleanupBackend, RawTranscript, TranscriptionBackend, TranscriptionContext,
};
use crate::config::AppConfig;
use crate::domain::commands::{
    Command, ServeError, ServeResult, ServeStatus, ServeTranscribe, ServeTranscribeResponse,
};
use crate::domain::events::{ErrorLevel, UiEvent, UI_EVENT_CHANNEL_CAPACITY};
use crate::domain::ids::{Mode, ProjectId};
use crate::domain::job::RecordingJob;
use crate::domain::snapshot::RecordingConfigSnapshot;
use crate::domain::state::{AppState, Phase};
use crate::error::{AppError, Result};
use crate::history::models::{AttemptSource, SessionStatus};
use crate::history::HistoryStore;
use crate::platform::{
    ClipboardBackend, FeedbackSoundBackend, FeedbackSoundEvent, NoticeLevel, NotificationBackend,
};

use pipeline::{
    assemble_correction_prompts, assemble_normal_prompts, cancelled_correction_attempt,
    correction_from_cleanup, diagnostic_session, session_from_cleanup, AssembledPrompts, PromptSet,
};

/// Resolves a [`RecordingConfigSnapshot`] for the currently-active project at
/// `Recording` entry (spec § 5.4). A DI seam so the actor never reaches into the
/// filesystem/registry directly and tests inject a deterministic snapshot.
///
/// The real implementation (L4/L5) layers global + project `voice.json` via
/// [`crate::projects::resolve::resolve_snapshot`]; for a `serve` request with a
/// `projectPath` it builds a one-off snapshot from that path (FR-G10.6).
pub trait SnapshotResolver: Send + Sync {
    /// Resolve the snapshot for the active project (or `None` for `(no project)`,
    /// FR-G4.7). `serve_project_path` is `Some` only for a `serve` request
    /// carrying a `projectPath` form field (FR-G10.6); the resolver may build a
    /// one-off snapshot from it. Returns the snapshot plus assembly diagnostics.
    fn resolve(
        &self,
        active_project: Option<&ProjectId>,
        serve_project_path: Option<&str>,
    ) -> (RecordingConfigSnapshot, Vec<String>);
}

/// The platform backends the actor drives, grouped so [`StateActor::new`] takes
/// one struct rather than a long argument list. Each is an `Arc<dyn …>` DI seam
/// (spec § 8); tests pass Noop/recording fakes.
#[derive(Clone)]
pub struct ActorBackends {
    pub transcription: Arc<dyn TranscriptionBackend>,
    pub cleanup: Arc<dyn CleanupBackend>,
    pub clipboard: Arc<dyn ClipboardBackend>,
    pub notification: Arc<dyn NotificationBackend>,
    pub feedback: Arc<dyn FeedbackSoundBackend>,
    pub snapshot_resolver: Arc<dyn SnapshotResolver>,
    pub audio_capture: Arc<dyn AudioCapture>,
}

/// Audio captured for a recording, already normalized + encoded to WAV by the
/// time it reaches the pipeline for native capture. The serve API can inject
/// other OpenAI-supported formats and carries their metadata alongside the
/// bytes. Capture tests use the same ring-buffer path through FakeCapture so the
/// §16.1 traces don't need a `cpal` device (spec § 16.4 "CI does not exercise
/// the cpal path").
#[derive(Clone, Debug)]
pub struct CapturedAudio {
    /// Encoded bytes for the transcription backend.
    pub bytes: Vec<u8>,
    /// Canonical filename/MIME for those bytes.
    pub format: crate::audio::UploadFormat,
    /// Normalized capture duration in ms (drives the FR-G5.9 sub-300 ms discard).
    pub duration_ms: u64,
    /// Diagnostics from normalization (e.g. saturation count) to persist.
    pub diagnostics: Vec<String>,
}

impl CapturedAudio {
    /// A trivially-usable clip (≥ 300 ms) for serve callers that already hold
    /// encoded audio bytes plus upload-derived metadata.
    pub fn from_upload(
        bytes: Vec<u8>,
        format: crate::audio::UploadFormat,
        duration_ms: u64,
    ) -> Self {
        CapturedAudio {
            bytes,
            format,
            duration_ms,
            diagnostics: Vec::new(),
        }
    }
}

/// Resources with the same capture lifetime live together; backend work remains
/// local to the awaited pipeline stage instead of a second mirrored state machine.
struct ActiveCapture {
    session: CaptureSession,
    samples: Vec<f32>,
    started: tokio::time::Instant,
    limit_ms: u64,
}
impl ActiveCapture {
    fn open(backend: &dyn AudioCapture, limit_ms: u64) -> Result<Self> {
        let mut session = backend.open()?;
        session.arm()?;
        Ok(Self {
            session,
            samples: Vec::new(),
            started: tokio::time::Instant::now(),
            limit_ms: limit_ms.max(1),
        })
    }
}

/// State carried while the correction window is open (`Correcting::*`). Holds
/// the by-value original-session context so the base session is never re-read
/// mid-flight and a removed project (FR-G7.5.c) stays correctable.
#[derive(Clone, Debug)]
struct CorrectionContext {
    /// Base session being corrected (the global `last_session_id`, FR-G7.3).
    session_id: i64,
    /// Original session mode → selects the prompt set for the cleanup re-run.
    mode: Mode,
    /// Original raw transcript (cleanup re-runs against this, FR-G7.4).
    raw_transcript: String,
    /// Latest revision (pre-fill + `prior_clean`, FR-G7.2.a).
    prior_clean: String,
    /// Original session snapshot (None ⇒ degraded no-context, FR-G7.5.b).
    snapshot: Option<RecordingConfigSnapshot>,
    /// Persisted transcription (vocabulary) prompt reused for dictated-instruction
    /// transcription (FR-G7.5.a). `None` ⇒ no vocabulary on dictation.
    transcription_prompt: Option<String>,
    /// The current instruction text (typed or transcribed-from-dictation).
    instructions: String,
    /// Whether the current instructions came from dictation (source mapping).
    dictated: bool,
    /// `started_at` stamped when the attempt began (dictation/transcribe/submit),
    /// so a cancelled/failed attempt row records the right start time.
    attempt_started_at: Option<i64>,
    /// An accidental first clip rolls back the attempt it opened. A later
    /// accidental clip leaves the previous instructions pending for review.
    clip_started_attempt: bool,
}

/// How often the run loop drains the audio capture ring while a session is
/// armed (spec § 5.7). The ring holds ~5 s, so any interval well under that
/// leaves ample headroom for consumer stalls; 100 ms gives ~50× margin.
const AUDIO_DRAIN_INTERVAL_MS: u64 = 100;

/// What the run-loop `select!` resolved to this iteration. Resolving the select
/// to a value first (then matching) keeps the `self` borrows from the two
/// branches' futures from overlapping the mutable borrow taken by the handlers.
enum RunEvent {
    Cmd(Option<Command>),
    Tick,
    Retention,
}

/// The single source of truth for app phase + the pipeline owner (spec § 5).
pub struct StateActor {
    state: AppState,
    state_tx: watch::Sender<AppState>,
    event_tx: broadcast::Sender<UiEvent>,
    cmd_rx: mpsc::Receiver<Command>,

    backends: ActorBackends,
    store: HistoryStore,
    config: AppConfig,

    /// The in-flight normal recording job's snapshot + cancel token (§ 5.4).
    /// `Some` from `Recording` entry until the pipeline ends.
    job: Option<RecordingJob>,
    capture: Option<ActiveCapture>,
    /// Correction context while a `Correcting::*` phase is active.
    correction: Option<CorrectionContext>,
    /// Cancellation token for the in-flight correction sub-stage (instruction
    /// transcription / correction cleanup). `Some` only while one is running.
    correction_cancel: Option<CancellationToken>,
    /// Reply channel for an in-flight `serve` request (FR-G10.3).
    serve_reply: Option<tokio::sync::oneshot::Sender<ServeResult>>,
    /// Set when a `QuitConfirmed` is consumed *mid-stage* by [`Self::await_stage`]
    /// (the command never reaches [`Self::handle`], so the run loop checks this
    /// flag to end after the stage finalizes its §5.3 durable persistence).
    quit_pending: bool,
    has_api_key: bool,
    dependencies_degraded: bool,
    hotkeys_available: bool,
    hotkey_conflicts: bool,
}

/// Handles returned by [`StateActor::new`] so callers (L5 / tests) can drive the
/// actor: send commands, watch state, and subscribe to events.
pub struct ActorHandles {
    pub command_tx: mpsc::Sender<Command>,
    pub state_rx: watch::Receiver<AppState>,
    pub event_tx: broadcast::Sender<UiEvent>,
}

impl StateActor {
    /// Construct the actor and its driving handles. The actor does not start
    /// until [`run`](Self::run) is awaited (spawn it on the Tokio runtime).
    pub fn new(
        backends: ActorBackends,
        store: HistoryStore,
        config: AppConfig,
        initial: AppState,
    ) -> (Self, ActorHandles) {
        let (state_tx, state_rx) = watch::channel(initial.clone());
        let (event_tx, _event_rx) = broadcast::channel(UI_EVENT_CHANNEL_CAPACITY);
        let (cmd_tx, cmd_rx) = mpsc::channel(64);

        let actor = StateActor {
            has_api_key: initial.health != crate::domain::Health::Setup,
            dependencies_degraded: initial.health == crate::domain::Health::Degraded,
            hotkeys_available: true,
            hotkey_conflicts: initial.health == crate::domain::Health::Conflict,
            state: initial,
            state_tx,
            event_tx: event_tx.clone(),
            cmd_rx,
            backends,
            store,
            config,
            job: None,
            capture: None,
            correction: None,
            correction_cancel: None,
            serve_reply: None,
            quit_pending: false,
        };
        let handles = ActorHandles {
            command_tx: cmd_tx,
            state_rx,
            event_tx,
        };
        (actor, handles)
    }

    // ---- state publication ------------------------------------------------

    /// Transition to `phase`, recompute `cancel_available`, and publish the new
    /// state to the `watch` channel (spec § 5.6). Centralizing this keeps the
    /// published state and `Phase` invariants (cancel availability, elapsed
    /// reset on `Idle`) in lockstep.
    fn set_phase(&mut self, phase: Phase) {
        self.state.set_phase(phase);
        self.publish();
    }

    /// Publish the current state to the watch channel.
    fn publish(&self) {
        // `send` only errors if there are no receivers; the actor still owns the
        // canonical state, so a dropped UI is non-fatal.
        let _ = self.state_tx.send(self.state.clone());
    }

    /// Broadcast a discrete UI event (best-effort; lag/no-receiver is benign,
    /// § 5.6: events are refresh hints, durable truth is SQLite + watch state).
    fn emit(&self, event: UiEvent) {
        let _ = self.event_tx.send(event);
    }

    /// Emit an error event AND post an OS notification (spec § 5.8: log + notify).
    fn error(&self, level: ErrorLevel, message: impl Into<String>) {
        let message = message.into();
        tracing::warn!(?level, %message, "actor error");
        self.backends
            .notification
            .notify(NoticeLevel::from(level), "Shama", &message);
        self.emit(UiEvent::Error { level, message });
    }

    /// Post the "ignored hotkey" notification for the current phase (§ 5.3).
    fn notify_ignored(&self) {
        if let Some(msg) = pipeline::ignored_hotkey_message(&self.state.phase) {
            self.backends
                .notification
                .notify(NoticeLevel::Info, "Shama", msg);
            self.emit(UiEvent::Error {
                level: ErrorLevel::Info,
                message: msg.to_string(),
            });
        }
    }

    /// Current wall-clock epoch milliseconds for `created_at` / `started_at`.
    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    // ---- the run loop -----------------------------------------------------

    /// Run the actor until the command channel closes or a `QuitConfirmed` is
    /// processed. Each command is fully handled before the next is taken; long
    /// pipeline stages internally listen for cancel/quit (see module docs).
    pub async fn run(mut self) {
        self.retain_history().await;
        let day = std::time::Duration::from_secs(86400);
        let mut retention = tokio::time::interval_at(tokio::time::Instant::now() + day, day);
        // Publish the initial state so late UI subscribers see it.
        self.publish();
        // Drive commands and — while a capture stream is armed — a periodic drain
        // of the audio ring into `recording_samples` (spec § 5.7: the ~5 s ring
        // must be emptied continuously, not only at stop). The drain branch is
        // disabled (zero overhead) whenever no session is armed.
        let mut drain =
            tokio::time::interval(std::time::Duration::from_millis(AUDIO_DRAIN_INTERVAL_MS));
        drain.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let event = tokio::select! {
                maybe = self.cmd_rx.recv() => RunEvent::Cmd(maybe),
                _ = drain.tick(), if self.capture.is_some() => RunEvent::Tick,
                _ = retention.tick(), if self.state.phase == Phase::Idle => RunEvent::Retention,
            };
            match event {
                RunEvent::Cmd(Some(cmd)) => {
                    if self.handle(cmd).await {
                        break; // QuitConfirmed
                    }
                }
                RunEvent::Cmd(None) => break, // all senders dropped
                RunEvent::Tick => self.recording_tick().await,
                RunEvent::Retention => self.retain_history().await,
            }
            // Both commands and capture-limit ticks can await a pipeline stage.
            // Honor a quit consumed there only after durable finalization.
            if self.quit_pending {
                break;
            }
        }
        // Channel closed (all senders dropped) or quit: best-effort shutdown.
        self.shutdown().await;
    }

    /// Periodic recording tick (fires every [`AUDIO_DRAIN_INTERVAL_MS`] while a
    /// recording/dictation sub-recording is active). Two jobs: (1) drain the
    /// capture ring into `recording_samples` so the ~5 s ring never overflows
    /// (spec § 5.7), and (2) advance the indicator's `elapsed_ms` from the
    /// monotonic start and republish so the pill timer counts up (FR-G3.2). The
    /// 100 ms cadence is 10 Hz, above the ≥5 Hz indicator requirement.
    async fn recording_tick(&mut self) {
        let Some(capture) = &mut self.capture else {
            return;
        };
        capture.session.consumer.drain_into(&mut capture.samples);
        self.state.elapsed_ms = capture.started.elapsed().as_millis() as u64;
        let failed =
            capture.session.consumer.stream_failed() || capture.session.consumer.overflowed();
        let full = self.state.elapsed_ms >= capture.limit_ms;
        self.publish();
        if failed || full {
            if self.state.phase == Phase::CorrectingRecordingInstr {
                self.on_stop_dictate().await;
            } else {
                self.on_stop_recording().await;
            }
        }
    }

    async fn handle_common(&mut self, cmd: Command) -> Option<Command> {
        match cmd {
            Command::SetActiveProject(id) => self.on_set_active_project(id).await,
            Command::CatalogChanged(ids) => {
                if self
                    .state
                    .active_project_id
                    .as_ref()
                    .is_some_and(|id| !ids.contains(id))
                {
                    self.on_set_active_project(None).await;
                } else {
                    self.emit(UiEvent::ActiveProjectChanged);
                }
            }
            Command::DependencyReadiness {
                has_api_key,
                degraded,
            } => {
                self.has_api_key = has_api_key;
                self.dependencies_degraded = degraded;
                self.publish_readiness();
            }
            Command::HotkeyReadiness {
                available,
                conflicts,
            } => {
                self.hotkeys_available = available;
                self.hotkey_conflicts = conflicts;
                self.publish_readiness();
            }
            Command::DeleteSession(id) => self.mutate_history(Some(id)).await,
            Command::ClearHistory => self.mutate_history(None).await,
            other => return Some(other),
        }
        None
    }

    fn publish_readiness(&mut self) {
        use crate::domain::Health;
        self.state.health = if !self.has_api_key {
            Health::Setup
        } else if !self.hotkeys_available || self.hotkey_conflicts {
            Health::Conflict
        } else if self.dependencies_degraded {
            Health::Degraded
        } else {
            Health::Ok
        };
        self.publish();
    }

    async fn mutate_history(&mut self, session_id: Option<i64>) {
        if self.state.phase != Phase::Idle {
            self.notify_ignored();
            return;
        }
        let result = match session_id {
            Some(id) => self.store.delete_session(id).await.map(|_| ()),
            None => self.store.clear_history().await,
        };
        match result {
            Ok(()) => {
                self.refresh_last_session().await;
                self.emit(UiEvent::HistoryChanged);
            }
            Err(e) => self.error(
                ErrorLevel::Error,
                format!("history could not be changed: {e}"),
            ),
        }
    }

    async fn refresh_last_session(&mut self) {
        match self.store.last_session_id().await {
            Ok(id) => {
                self.state.last_session_id = id;
                self.publish();
            }
            Err(e) => self.error(ErrorLevel::Error, format!("history could not be read: {e}")),
        }
    }

    async fn retain_history(&mut self) {
        match self
            .store
            .apply_retention(self.config.preferences.retention.clone(), Self::now_ms())
            .await
        {
            Ok(n) if n > 0 => {
                self.refresh_last_session().await;
                self.emit(UiEvent::HistoryChanged);
            }
            Ok(_) => {}
            Err(e) => self.error(ErrorLevel::Warn, format!("history retention failed: {e}")),
        }
    }

    /// Dispatch one command. Returns `true` when the actor should stop (quit).
    async fn handle(&mut self, cmd: Command) -> bool {
        let Some(cmd) = self.handle_common(cmd).await else {
            return false;
        };
        match cmd {
            Command::DeleteSession(_)
            | Command::ClearHistory
            | Command::CatalogChanged(_)
            | Command::DependencyReadiness { .. }
            | Command::HotkeyReadiness { .. }
            | Command::SetActiveProject(_) => unreachable!("handled by common dispatch"),
            Command::RecordToggle(mode) => match self.state.phase {
                Phase::Idle => self.on_start_recording(mode).await,
                Phase::Recording => self.on_stop_recording().await,
                Phase::CorrectingAwaitingInstructions => self.on_start_dictate().await,
                Phase::CorrectingRecordingInstr => self.on_stop_dictate().await,
                Phase::Transcribing
                | Phase::Cleaning
                | Phase::CorrectingTranscribingInstr
                | Phase::CorrectingCleaning => self.notify_ignored(),
            },
            Command::StartRecording(mode) => self.on_start_recording(mode).await,
            Command::StopRecording => self.on_stop_recording().await,
            Command::Cancel => self.on_cancel().await,
            Command::OpenHistory => self.on_open_history(),
            Command::CorrectLast => self.on_correct_last().await,
            Command::StartDictateInstructions => self.on_start_dictate().await,
            Command::StopDictateInstructions => self.on_stop_dictate().await,
            Command::SubmitCorrection { instructions } => {
                self.on_submit_correction(instructions).await
            }
            Command::ServeTranscribe(req) => self.on_serve_transcribe(req).await,
            Command::QuitConfirmed => {
                self.shutdown().await;
                return true;
            }
        }
        false
    }

    // =======================================================================
    // Normal recording pipeline (§ 9.1)
    // =======================================================================

    /// `Idle → Recording`: build the job snapshot, play the start sound, and arm
    /// capture. Hotkey-ignore semantics apply in any non-`Idle` phase (§ 5.3).
    async fn on_start_recording(&mut self, mode: Mode) {
        if self.state.health == crate::domain::Health::Setup {
            self.error(
                ErrorLevel::Warn,
                "Save an OpenAI API key in Setup before recording",
            );
            return;
        }
        if self.state.phase != Phase::Idle {
            self.notify_ignored();
            return;
        }
        let (snapshot, diagnostics) = self
            .backends
            .snapshot_resolver
            .resolve(self.state.active_project_id.as_ref(), None);
        for d in &diagnostics {
            tracing::debug!(diagnostic = %d, "snapshot resolution diagnostic");
        }
        let job = RecordingJob::new(mode, self.state.active_project_id.clone(), snapshot);
        self.backends.feedback.play(
            FeedbackSoundEvent::RecordingStarted,
            job.config_snapshot.beep_enabled,
        );

        let limit_ms = if mode == Mode::Shell {
            self.config.settings.recording.shell_max_duration_ms
        } else {
            job.config_snapshot.max_duration_ms
        };
        match ActiveCapture::open(self.backends.audio_capture.as_ref(), limit_ms) {
            Ok(capture) => self.capture = Some(capture),
            Err(e) => {
                self.error(ErrorLevel::Error, format!("microphone unavailable: {e}"));
                return;
            }
        }
        self.state.mode = mode;
        self.job = Some(job);
        self.set_phase(Phase::Recording);
    }

    /// `Recording → Transcribing → Cleaning → Idle` (stop-and-process, § 9.1).
    async fn on_stop_recording(&mut self) {
        if self.state.phase != Phase::Recording {
            // Not recording: ignore (e.g. spurious stop). No notification — the
            // record hotkey in non-Recording busy states is handled by ignore.
            self.notify_ignored();
            return;
        }
        let Some(job) = self.job.clone() else {
            // No job to process; recover to Idle.
            self.set_phase(Phase::Idle);
            return;
        };
        self.backends.feedback.play(
            FeedbackSoundEvent::RecordingStopped,
            job.config_snapshot.beep_enabled,
        );
        let Some(capture) = self.capture.take() else {
            self.finish_to_idle();
            return;
        };
        let audio = match Self::drain_and_encode(capture) {
            Ok(audio) => audio,
            Err(e) => {
                self.error(ErrorLevel::Error, format!("audio capture failed: {e}"));
                self.finish_to_idle();
                return;
            }
        };

        // FR-G5.9: sub-300 ms is accidental — discard with notification, no row.
        let min_ms = self.config.settings.recording.min_capture_ms;
        if crate::audio::is_below_min_capture(audio.duration_ms, min_ms) {
            self.backends.notification.notify(
                NoticeLevel::Info,
                "Shama",
                "recording too short — discarded",
            );
            self.finish_to_idle();
            return;
        }

        // Hotkey clipboard/shell recordings never carry serve `context`.
        self.run_normal_pipeline(job, audio, None).await;
    }

    /// Stop the stream, fully drain its ring, and normalize+encode the captured
    /// `f32` samples to a 16 kHz mono i16 WAV (spec § 5.7 drain→convert→encode).
    /// Pure given the session, so it is a free associated fn (no `&mut self`)
    /// keeping the borrow on `self.recording_session` short. Surfaces a ring
    /// overflow as an `audio_buffer_overflow` error (the actor notifies + returns
    /// to Idle, spec § 5.7 overflow policy).
    fn drain_and_encode(mut capture: ActiveCapture) -> Result<CapturedAudio> {
        let session = &mut capture.session;
        let mut samples = capture.samples;
        // Stop delivering, then drain whatever the producer committed since the
        // last periodic drain tick (`samples` already holds the bulk of a long
        // recording). The loop guards against a final block landing between drains.
        session.stop()?;
        loop {
            let n = session.consumer.drain_into(&mut samples);
            if n == 0 {
                break;
            }
        }
        if session.consumer.stream_failed() {
            return Err(crate::error::CaptureFailure::StreamFailed.into());
        }
        if session.consumer.overflowed() {
            return Err(crate::error::CaptureFailure::Overflow.into());
        }

        // Bound even a final callback block to the configured duration.
        let sample_cap = (capture.limit_ms as u128
            * session.format.sample_rate as u128
            * session.format.channels as u128
            / 1000)
            .min(usize::MAX as u128) as usize;
        samples.truncate(sample_cap);
        let src = session.sample_source(&samples);
        let norm = crate::audio::normalize_to_pcm16_16k_mono(src)?;
        let encoded = crate::audio::encode_wav_16k_mono(&norm.samples)?;
        let mut diagnostics = Vec::new();
        if let Some(d) = norm.saturation_diagnostic() {
            diagnostics.push(d);
        }
        Ok(CapturedAudio {
            bytes: encoded,
            format: crate::audio::UploadFormat::wav(),
            duration_ms: norm.duration_ms,
            diagnostics,
        })
    }

    /// Drive transcription → cleanup → persist → clipboard for a normal job,
    /// listening for cancel/quit at each `await` (§ 9.1, § 5.3 cancel rows).
    /// Serve vs. normal is distinguished by `self.serve_reply` (set in
    /// [`on_serve_transcribe`]), so this takes no extra discriminator.
    async fn run_normal_pipeline(
        &mut self,
        job: RecordingJob,
        audio: CapturedAudio,
        prior_output: Option<String>,
    ) {
        let mode = job.mode;
        let set = PromptSet::for_mode(mode);
        let snapshot = &job.config_snapshot;
        // `Some(non-empty)` only for a serve request with a `context` form field
        // (FR-G10.3): it switches cleanup to file mode for both the persisted row
        // and the prompt sent to Claude.
        let prior_output = prior_output.as_deref();

        // --- Transcribe (Recording → Transcribing) ---
        self.set_phase(Phase::Transcribing);
        // Build the vocabulary prompt now (assembled with empty transcript; the
        // cleanup body is rebuilt after we have the raw text).
        let pre = assemble_normal_prompts(
            snapshot,
            set,
            "",
            self.config.settings.prompt.transcription_cap_bytes,
            // Vocab-only pre-pass: the cleanup body is rebuilt post-transcription,
            // so file mode is irrelevant here.
            None,
        );
        let vocab = pre
            .transcription_prompt
            .clone()
            .unwrap_or_else(|| crate::prompts::TRANSCRIPTION_BASE.into());

        // Safe diagnostic (length + duration only, never the bytes) so future
        // audio issues — e.g. an empty WAV reaching OpenAI — are diagnosable.
        tracing::debug!(
            audio_bytes = audio.bytes.len(),
            audio_mime = audio.format.mime,
            duration_ms = audio.duration_ms,
            "submitting audio for transcription"
        );
        let transcript = {
            let backend = self.backends.transcription.clone();
            let ctx = TranscriptionContext {
                vocabulary_prompt: Some(&vocab),
                language_hint: None,
                audio_format: audio.format,
            };
            let fut = backend.transcribe(AudioBytes(audio.bytes), &ctx, job.cancel.clone());
            self.await_stage(fut, &job.cancel).await
        };

        let raw = match transcript {
            Ok(RawTranscript(t)) => t,
            Err(AppError::Cancelled) => {
                // Cancel during Transcribing → cancelled row (§ 5.3).
                self.persist_diagnostic_session(
                    &job,
                    SessionStatus::Cancelled,
                    None,
                    audio.duration_ms,
                    Some("cancelled during transcription".into()),
                )
                .await;
                self.fail_serve("cancelled");
                self.finish_to_idle();
                return;
            }
            Err(e) => {
                // Transcription failure → transcribe_failed row (§ 9.1 step 8).
                let msg = e.to_string();
                self.error(ErrorLevel::Error, format!("transcription failed: {msg}"));
                self.persist_diagnostic_session(
                    &job,
                    SessionStatus::TranscribeFailed,
                    None,
                    audio.duration_ms,
                    Some(msg.clone()),
                )
                .await;
                self.fail_serve(&msg);
                self.finish_to_idle();
                return;
            }
        };

        // --- Cleanup (Transcribing → Cleaning) ---
        self.set_phase(Phase::Cleaning);
        let prompts = assemble_normal_prompts(
            snapshot,
            set,
            &raw,
            self.config.settings.prompt.transcription_cap_bytes,
            prior_output,
        );

        let outcome = {
            let backend = self.backends.cleanup.clone();
            let fut = backend.clean(&prompts.cleanup, job.cancel.clone());
            self.await_stage(fut, &job.cancel).await
        };

        self.commit_normal_session(
            &job,
            raw,
            audio.duration_ms,
            &outcome,
            &prompts,
            &audio.diagnostics,
        )
        .await;
    }

    /// Persist the terminal normal-session row, set the clipboard, emit the
    /// committed event, play the fallback sound when applicable, and reply to a
    /// pending serve request (§ 9.1 step 7, FR-G10.3).
    async fn commit_normal_session(
        &mut self,
        job: &RecordingJob,
        raw: String,
        duration_ms: u64,
        outcome: &Result<String>,
        prompts: &AssembledPrompts,
        extra_diagnostics: &[String],
    ) {
        let new = session_from_cleanup(
            Self::now_ms(),
            job.project_id.clone(),
            job.mode,
            raw.clone(),
            duration_ms as i64,
            outcome,
            prompts,
            &job.config_snapshot,
            extra_diagnostics,
        );
        let clipboard_text = new.clean_text.clone().unwrap_or_else(|| raw.clone());
        let status = new.status;

        let copied = self.copy_result(&clipboard_text);
        if status == SessionStatus::CleanupFallback {
            self.backends.feedback.play(
                FeedbackSoundEvent::CleanupFallback,
                job.config_snapshot.beep_enabled,
            );
        }
        let session_id = match self.store.insert_session(new).await {
            Ok(id) => {
                self.state.last_session_id = Some(id);
                self.emit(UiEvent::SessionCommitted {
                    session_id: id,
                    status,
                    copied,
                });
                Some(id)
            }
            Err(e) => {
                self.error(
                    ErrorLevel::Error,
                    format!("text produced, but history could not be saved: {e}"),
                );
                self.emit(UiEvent::ResultUnsaved {
                    text: clipboard_text.clone(),
                    copied,
                });
                None
            }
        };
        self.reply_serve_ok(&raw, &clipboard_text, status, session_id);
        self.finish_to_idle();
    }

    fn copy_result(&self, text: &str) -> bool {
        match self.backends.clipboard.set_text(text) {
            Ok(()) => true,
            Err(e) => {
                self.error(ErrorLevel::Warn, format!("clipboard set failed: {e}"));
                false
            }
        }
    }

    /// Persist a `transcribe_failed` / `cancelled` diagnostic session row when
    /// enough metadata exists (§ 5.3 durable lifecycle). `last_session_id` is not
    /// bumped (the store enforces correction-eligibility).
    async fn persist_diagnostic_session(
        &mut self,
        job: &RecordingJob,
        status: SessionStatus,
        raw_text: Option<String>,
        duration_ms: u64,
        error_message: Option<String>,
    ) {
        let new = diagnostic_session(
            Self::now_ms(),
            job.project_id.clone(),
            job.mode,
            status,
            raw_text,
            duration_ms as i64,
            error_message,
            &job.config_snapshot,
        );
        if let Err(e) = self.store.insert_session(new).await {
            self.error(
                ErrorLevel::Error,
                format!("failed to persist diagnostic row: {e}"),
            );
        }
    }

    /// Clear in-flight job state and return to `Idle` (indicator auto-dismisses,
    /// FR-G3.4). Releases any armed capture stream so the mic is freed and
    /// nothing further is encoded (discard semantics, spec § 5.7 / FR-G3.6).
    fn finish_to_idle(&mut self) {
        self.discard_recording_session();
        self.job = None;
        self.serve_reply = None;
        self.set_phase(Phase::Idle);
    }

    /// Stop and drop any armed live-capture session, releasing the mic/stream
    /// (spec § 5.7). Called on every path that leaves `Recording` without
    /// encoding (cancel/quit/error). Return the duration of complete captured
    /// frames, including the final undrained block, for cancellation history.
    fn discard_recording_session(&mut self) -> u64 {
        let Some(mut capture) = self.capture.take() else {
            return 0;
        };
        let _ = capture.session.stop();
        let format = capture.session.format;
        let samples = capture.samples.len() + capture.session.consumer.len();
        let frames = samples / usize::from(format.channels.max(1));
        (frames as u64 * 1000 / u64::from(format.sample_rate.max(1))).min(capture.limit_ms)
    }

    // =======================================================================
    // Cancellation (§ 5.3 / § 9.x)
    // =======================================================================

    /// Cancel the in-flight job; semantics are state-specific (§ 5.3 table).
    /// For `Transcribing` / `Cleaning` / correction sub-states the cancel must
    /// reach the awaiting backend: we trip the token here and the persistence is
    /// finalized by [`run_normal_pipeline`] / [`run_correction_cleanup`] when the
    /// awaiting future returns [`AppError::Cancelled`]. For `Recording` (discard)
    /// and the editing-only correction states there is no awaiting future, so we
    /// finalize inline.
    async fn on_cancel(&mut self) {
        match self.state.phase {
            Phase::Recording => {
                let duration_ms = self.discard_recording_session();
                if let Some(job) = self.job.take() {
                    job.cancel.cancel();
                    if duration_ms >= self.config.settings.recording.min_capture_ms {
                        self.persist_diagnostic_session(
                            &job,
                            SessionStatus::Cancelled,
                            None,
                            duration_ms,
                            Some("recording discarded".into()),
                        )
                        .await;
                    }
                }
                self.finish_to_idle();
            }
            Phase::Transcribing | Phase::Cleaning => {
                // Trip the token; the awaiting pipeline finalizes persistence.
                if let Some(job) = &self.job {
                    job.cancel.cancel();
                }
            }
            Phase::CorrectingAwaitingInstructions => {
                self.cancel_dictation_attempt(AttemptSource::Dictated).await;
                self.correction = None;
                self.finish_to_idle();
            }
            Phase::CorrectingRecordingInstr => {
                // Discard refinement recording + write cancelled attempt, then
                // return to AwaitingInstructions (§ 5.3 row). Release the armed
                // capture stream too (§ 5.7) — the mic must not stay live (and
                // the drain tick must not keep accumulating) while the user
                // edits instructions.
                self.discard_recording_session();
                self.cancel_dictation_attempt(AttemptSource::DictatedAborted)
                    .await;
                self.set_phase(Phase::CorrectingAwaitingInstructions);
            }
            Phase::CorrectingTranscribingInstr | Phase::CorrectingCleaning => {
                // Trip the token; the awaiting correction pipeline finalizes the
                // cancelled attempt and returns to Idle (§ 5.3 rows).
                if let Some(tok) = &self.correction_cancel {
                    tok.cancel();
                }
            }
            Phase::Idle => {}
        }
    }

    // =======================================================================
    // Project switching (§ 9.2)
    // =======================================================================

    /// Set/clear the active project. A mid-flight recording is unaffected (its
    /// snapshot is immutable, § 5.4); the change applies to the next recording.
    async fn on_set_active_project(&mut self, id: Option<ProjectId>) {
        self.state.active_project_id = id.clone();
        // Display names are resolved from ProjectCatalog; the
        // actor stores the id and lets the tray/UI resolve the display name.
        if let Err(e) = self.store.set_last_active_project_id(id).await {
            self.error(
                ErrorLevel::Warn,
                format!("failed to persist active project: {e}"),
            );
        }
        self.publish();
        self.emit(UiEvent::ActiveProjectChanged);
    }

    // =======================================================================
    // History (§ 9.3)
    // =======================================================================

    /// Open the history viewer. History opens only from `Idle` in v1 (§ 5.3);
    /// the actual viewport spawn is an L4 concern driven by this command, so the
    /// actor only guards the state precondition + notifies when busy.
    fn on_open_history(&mut self) {
        if self.state.phase != Phase::Idle {
            self.notify_ignored();
        } else {
            self.emit(UiEvent::HistoryRequested);
        }
    }

    // =======================================================================
    // Correction (§ 9.4)
    // =======================================================================

    /// `Idle → Correcting::AwaitingInstructions` for the persisted
    /// `last_session_id` (§ 9.4 step 2). Loads the original session by value and
    /// evaluates correctability (FR-G7.5.b/d). Hotkey-ignore in busy states.
    async fn on_correct_last(&mut self) {
        if self.state.phase != Phase::Idle {
            self.notify_ignored();
            return;
        }
        let Some(session_id) = self.state.last_session_id else {
            self.backends
                .notification
                .notify(NoticeLevel::Info, "Shama", "no correctable session");
            return;
        };
        // Load the base session + latest revision by value (FR-G7.3/7.5.c).
        let session = match self.store.get_session(session_id).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                self.backends.notification.notify(
                    NoticeLevel::Info,
                    "Shama",
                    "no correctable session",
                );
                return;
            }
            Err(e) => {
                self.error(ErrorLevel::Error, format!("failed to load session: {e}"));
                return;
            }
        };
        let latest = match self.store.latest_clean_text(session_id).await {
            Ok(text) => text.flatten(),
            Err(e) => {
                self.error(
                    ErrorLevel::Error,
                    format!("could not load latest revision: {e}"),
                );
                return;
            }
        };

        let snapshot: Option<RecordingConfigSnapshot> = session
            .config_snapshot_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok());
        let transcription_prompt: Option<String> = session
            .prompt_inputs_json
            .as_deref()
            .and_then(|j| {
                serde_json::from_str::<crate::domain::prompt::PersistedPromptInputs>(j).ok()
            })
            .and_then(|p| p.transcription_prompt);

        match pipeline::evaluate_correctability(
            session.status,
            session.raw_text.as_deref(),
            latest.as_deref(),
            snapshot.is_some(),
        ) {
            pipeline::Correctability::Disabled { reason } => {
                self.backends.notification.notify(
                    NoticeLevel::Warn,
                    "Shama",
                    &format!("cannot correct: {reason}"),
                );
                return;
            }
            pipeline::Correctability::DegradedNoContext => {
                self.error(
                    ErrorLevel::Warn,
                    "original context was not retained; correcting with no project context (FR-G7.5.b)",
                );
            }
            pipeline::Correctability::Full => {}
        }

        let session_mode = session.mode;
        self.correction = Some(CorrectionContext {
            session_id,
            mode: session_mode,
            raw_transcript: session.raw_text.unwrap_or_default(),
            prior_clean: latest.unwrap_or_default(),
            snapshot,
            transcription_prompt,
            instructions: String::new(),
            dictated: false,
            attempt_started_at: None,
            clip_started_attempt: false,
        });
        self.correction_cancel = None;
        self.set_phase(Phase::CorrectingAwaitingInstructions);
    }

    /// `Correcting::AwaitingInstructions → RecordingCorrInstr` (§ 9.4 step 5).
    async fn on_start_dictate(&mut self) {
        if self.state.health == crate::domain::Health::Setup {
            self.error(
                ErrorLevel::Warn,
                "Save an OpenAI API key in Setup before recording",
            );
            return;
        }
        if self.state.phase != Phase::CorrectingAwaitingInstructions {
            self.notify_ignored();
            return;
        }
        match ActiveCapture::open(
            self.backends.audio_capture.as_ref(),
            self.config.settings.correction.instruction_max_duration_ms,
        ) {
            Ok(capture) => self.capture = Some(capture),
            Err(e) => {
                self.error(ErrorLevel::Error, format!("microphone unavailable: {e}"));
                return;
            }
        }
        // Additional clips extend the same instructions until submit or cancel.
        if let Some(c) = &mut self.correction {
            c.clip_started_attempt = c.attempt_started_at.is_none();
            c.attempt_started_at.get_or_insert_with(Self::now_ms);
        }
        // Reuse the recording-started sound (best effort).
        let beep = self
            .correction
            .as_ref()
            .and_then(|c| c.snapshot.as_ref())
            .map(|s| s.beep_enabled)
            .unwrap_or(true);
        self.backends
            .feedback
            .play(FeedbackSoundEvent::RecordingStarted, beep);
        self.set_phase(Phase::CorrectingRecordingInstr);
    }

    /// `Correcting::RecordingCorrInstr → TranscribingCorrInstr` then pre-fill the
    /// instruction field and return to `AwaitingInstructions` (§ 9.4 step 5).
    async fn on_stop_dictate(&mut self) {
        if self.state.phase != Phase::CorrectingRecordingInstr {
            self.notify_ignored();
            return;
        }
        let Some(ctx) = self.correction.clone() else {
            self.finish_to_idle();
            return;
        };
        let beep = ctx
            .snapshot
            .as_ref()
            .map(|s| s.beep_enabled)
            .unwrap_or(true);
        self.backends
            .feedback
            .play(FeedbackSoundEvent::RecordingStopped, beep);
        let Some(capture) = self.capture.take() else {
            self.stay_open_for_retry();
            return;
        };
        let audio = match Self::drain_and_encode(capture) {
            Ok(audio) => audio,
            Err(e) => {
                self.error(ErrorLevel::Error, format!("audio capture failed: {e}"));
                self.write_transcribe_failed_or_cancelled_correction(false, &e.to_string())
                    .await;
                self.stay_open_for_retry();
                return;
            }
        };
        if crate::audio::is_below_min_capture(
            audio.duration_ms,
            self.config.settings.recording.min_capture_ms,
        ) {
            self.error(
                ErrorLevel::Info,
                "instruction recording too short — discarded",
            );
            if ctx.clip_started_attempt {
                self.stay_open_for_retry();
            } else {
                self.set_phase(Phase::CorrectingAwaitingInstructions);
            }
            return;
        }
        let cancel = CancellationToken::new();
        self.correction_cancel = Some(cancel.clone());
        self.set_phase(Phase::CorrectingTranscribingInstr);

        // Transcribe the dictated instructions, reusing the original session's
        // vocabulary prompt (FR-G7.5.a).
        let transcript = {
            let backend = self.backends.transcription.clone();
            let ctx_t = TranscriptionContext {
                vocabulary_prompt: Some(
                    ctx.transcription_prompt
                        .as_deref()
                        .unwrap_or(crate::prompts::TRANSCRIPTION_BASE),
                ),
                language_hint: None,
                audio_format: audio.format,
            };
            let fut = backend.transcribe(AudioBytes(audio.bytes), &ctx_t, cancel.clone());
            self.await_stage(fut, &cancel).await
        };

        match transcript {
            Ok(RawTranscript(text)) => {
                if let Some(c) = &mut self.correction {
                    if c.instructions.trim().is_empty() {
                        c.instructions = text.clone();
                        c.dictated = true;
                    } else if !text.is_empty() {
                        c.instructions = format!("{} {}", c.instructions.trim(), text);
                    }
                }
                // FR-G7.5: surface the transcribed instruction so the correction
                // window prefills it for review/edit before Apply. Emitted right
                // before returning to AwaitingInstructions.
                self.emit(UiEvent::DictationTranscribed { text });
                // Pre-fill complete; the attempt is still "open" — returning to
                // AwaitingInstructions lets the user edit before submitting. The
                // started_at remains set so a later cancel writes the attempt.
                self.set_phase(Phase::CorrectingAwaitingInstructions);
            }
            Err(AppError::Cancelled) => {
                // §5.3 (Correcting::TranscribingCorrInstr cancel): write the
                // cancelled attempt but KEEP the correction window open — return
                // to AwaitingInstructions with a retry affordance (durable
                // lifecycle), not Idle. Mirrors the RecordingCorrInstr cancel +
                // commit_correction_failure stay-open pattern.
                self.write_transcribe_failed_or_cancelled_correction(
                    true,
                    "cancelled instruction transcription",
                )
                .await;
                self.stay_open_for_retry();
            }
            Err(e) => {
                // §5.3 (instruction transcription failure): the window stays open
                // with the failed instructions + a retry affordance; do not drop
                // the CorrectionContext or return to Idle.
                let msg = e.to_string();
                self.error(
                    ErrorLevel::Error,
                    format!("instruction transcription failed: {msg}"),
                );
                self.write_transcribe_failed_or_cancelled_correction(false, &msg)
                    .await;
                self.stay_open_for_retry();
            }
        }
        self.correction_cancel = None;
    }

    /// Keep the correction window open after a failed/cancelled instruction
    /// transcription (§5.3 / durable lifecycle): clear the open attempt's
    /// `started_at` (so a retry stamps fresh) while retaining the
    /// [`CorrectionContext`], drop any partial dictation audio, and return to
    /// `CorrectingAwaitingInstructions`. Mirrors [`commit_correction_failure`].
    fn stay_open_for_retry(&mut self) {
        if let Some(c) = &mut self.correction {
            c.attempt_started_at = None;
        }
        self.set_phase(Phase::CorrectingAwaitingInstructions);
    }

    /// `Correcting::* → Cleaning` on submit (§ 9.4 step 6). Uses the original raw
    /// transcript + snapshot + the latest revision as `prior_clean` (FR-G7.2.a /
    /// FR-G7.4). Multi-step refinement: `prior_clean` is always the latest
    /// revision because [`on_correct_last`] loads it via the latest-revision CTE.
    async fn on_submit_correction(&mut self, instructions: String) {
        // Submit is valid from AwaitingInstructions (typed or after dictation).
        if self.state.phase != Phase::CorrectingAwaitingInstructions {
            self.notify_ignored();
            return;
        }
        let Some(mut ctx) = self.correction.clone() else {
            self.finish_to_idle();
            return;
        };
        // Submitting typed instructions; if the field carried dictated text it
        // is overwritten by the explicit submit payload (the user edited it).
        let dictated = ctx.dictated && instructions == ctx.instructions;
        ctx.instructions = instructions;
        ctx.dictated = dictated;
        // The submit starts the attempt if a dictation didn't already.
        let started_at = ctx.attempt_started_at.unwrap_or_else(Self::now_ms);
        ctx.attempt_started_at = Some(started_at);
        self.correction = Some(ctx.clone());

        let cancel = CancellationToken::new();
        self.correction_cancel = Some(cancel.clone());
        self.set_phase(Phase::CorrectingCleaning);

        self.run_correction_cleanup(ctx, started_at, cancel).await;
        self.correction_cancel = None;
    }

    /// Run the correction cleanup pass and finalize the durable rows (§ 9.4
    /// steps 6–8, § 5.3). Listens for cancel via `cancel`.
    async fn run_correction_cleanup(
        &mut self,
        ctx: CorrectionContext,
        started_at: i64,
        cancel: CancellationToken,
    ) {
        let snapshot = ctx.snapshot.clone().unwrap_or_default();
        let set = PromptSet::for_mode(ctx.mode);
        let prompts = assemble_correction_prompts(
            &snapshot,
            set,
            &ctx.raw_transcript,
            &ctx.prior_clean,
            &ctx.instructions,
        );

        let outcome = {
            let backend = self.backends.cleanup.clone();
            let fut = backend.clean(&prompts.cleanup, cancel.clone());
            self.await_stage(fut, &cancel).await
        };

        let source = if ctx.dictated {
            AttemptSource::Dictated
        } else {
            AttemptSource::Typed
        };

        match outcome {
            Ok(text) => {
                let revised = text.clone();
                self.commit_correction(
                    ctx.session_id,
                    started_at,
                    ctx.instructions,
                    source,
                    &Ok(text),
                    prompts.cleanup.model.clone(),
                    &revised,
                )
                .await;
            }
            Err(AppError::Cancelled) => {
                // Cancel during correction Cleaning → cancelled attempt, never
                // mutate the base session (§ 5.3 / FR-G7.8).
                self.write_cancelled_correction_for(
                    ctx.session_id,
                    started_at,
                    source,
                    Some(ctx.instructions),
                )
                .await;
                self.return_correction_to_idle();
            }
            Err(e) => {
                let msg = e.to_string();
                self.error(
                    ErrorLevel::Error,
                    format!("correction cleanup failed: {msg}"),
                );
                self.commit_correction_failure(
                    ctx.session_id,
                    started_at,
                    ctx.instructions,
                    source,
                    &Err(e),
                )
                .await;
            }
        }
    }

    /// Persist a successful correction (attempt `ok` + `corrections` revision),
    /// update the clipboard, and emit the committed event (§ 9.4 step 7).
    /// `last_session_id` stays pointing at the **base** session id (store rule).
    #[allow(clippy::too_many_arguments)]
    async fn commit_correction(
        &mut self,
        session_id: i64,
        started_at: i64,
        instructions: String,
        source: AttemptSource,
        outcome: &Result<String>,
        cleanup_model: Option<String>,
        revised: &str,
    ) {
        let write = correction_from_cleanup(
            session_id,
            started_at,
            Self::now_ms(),
            instructions,
            source,
            outcome,
            cleanup_model,
        );
        let copied = self.copy_result(revised);
        match self
            .store
            .insert_correction_attempt(write.attempt, write.revision)
            .await
        {
            Ok((_attempt_id, Some(correction_id))) => {
                self.emit(UiEvent::CorrectionCommitted {
                    session_id,
                    correction_id,
                    copied,
                });
                // last_session_id remains the base id (FR-G7.9). Keep our cached
                // value coherent (the store set it to the base id).
                self.state.last_session_id = Some(session_id);
            }
            Ok((_attempt_id, None)) => {
                self.error(
                    ErrorLevel::Error,
                    "correction succeeded but no revision row was written",
                );
            }
            Err(e) => {
                self.error(
                    ErrorLevel::Error,
                    format!("text produced, but correction history could not be saved: {e}"),
                );
                self.emit(UiEvent::ResultUnsaved {
                    text: revised.into(),
                    copied,
                });
            }
        }
        self.return_correction_to_idle();
    }

    /// Persist a failed correction attempt (`cleanup_failed`); no revision, no
    /// clipboard change, base session + latest revision untouched (FR-G7.6).
    /// The correction window stays open with a retry affordance, so we return to
    /// `AwaitingInstructions` rather than `Idle` (§ 5.3 / § 9.4 step 8).
    async fn commit_correction_failure(
        &mut self,
        session_id: i64,
        started_at: i64,
        instructions: String,
        source: AttemptSource,
        outcome: &Result<String>,
    ) {
        let write = correction_from_cleanup(
            session_id,
            started_at,
            Self::now_ms(),
            instructions,
            source,
            outcome,
            None,
        );
        debug_assert!(write.revision.is_none());
        if let Err(e) = self
            .store
            .insert_correction_attempt(write.attempt, None)
            .await
        {
            self.error(
                ErrorLevel::Error,
                format!("failed to persist correction attempt: {e}"),
            );
        }
        let err = match outcome {
            Err(error) => error.to_string(),
            Ok(_) => String::new(),
        };
        self.error(ErrorLevel::Error, format!("correction failed: {err}"));
        self.emit(UiEvent::CorrectionAttemptFailed);
        // Stay open for retry (§ 9.4 step 8): reset the attempt start so a retry
        // stamps fresh, keep the instructions in the context.
        if let Some(c) = &mut self.correction {
            c.attempt_started_at = None;
        }
        self.set_phase(Phase::CorrectingAwaitingInstructions);
    }

    /// Close an open dictation once, keeping any text already transcribed.
    /// Opening the editor or returning after a finalized failure starts no attempt.
    async fn cancel_dictation_attempt(&mut self, source: AttemptSource) {
        let Some(c) = self.correction.as_mut() else {
            return;
        };
        let Some(started_at) = c.attempt_started_at.take() else {
            return;
        };
        let session_id = c.session_id;
        let instructions = (!c.instructions.is_empty()).then(|| c.instructions.clone());
        self.write_cancelled_correction_for(session_id, started_at, source, instructions)
            .await;
    }

    /// Write a cancelled `correction_attempts` row for an explicit session id.
    async fn write_cancelled_correction_for(
        &mut self,
        session_id: i64,
        started_at: i64,
        source: AttemptSource,
        instructions: Option<String>,
    ) {
        let attempt = cancelled_correction_attempt(session_id, started_at, source, instructions);
        if let Err(e) = self.store.insert_correction_attempt(attempt, None).await {
            self.error(
                ErrorLevel::Error,
                format!("failed to persist cancelled attempt: {e}"),
            );
        }
    }

    /// Write a transcribe-failed or cancelled correction attempt row for a
    /// dictated-instruction transcription that failed/was cancelled (§ 5.3).
    async fn write_transcribe_failed_or_cancelled_correction(
        &mut self,
        cancelled: bool,
        error: &str,
    ) {
        let Some(c) = self.correction.as_ref() else {
            return;
        };
        let started_at = c.attempt_started_at.unwrap_or_else(Self::now_ms);
        let mut attempt = if cancelled {
            cancelled_correction_attempt(
                c.session_id,
                started_at,
                AttemptSource::DictatedAborted,
                None,
            )
        } else {
            pipeline::transcribe_failed_correction_attempt(
                c.session_id,
                started_at,
                error.to_string(),
            )
        };
        attempt.instructions = (!c.instructions.is_empty()).then(|| c.instructions.clone());
        if let Err(e) = self.store.insert_correction_attempt(attempt, None).await {
            self.error(
                ErrorLevel::Error,
                format!("failed to persist instruction attempt: {e}"),
            );
        }
    }

    /// Clear the correction context + return to `Idle` (used after a terminal
    /// correction outcome that ends the flow).
    fn return_correction_to_idle(&mut self) {
        self.correction = None;
        self.correction_cancel = None;
        self.set_phase(Phase::Idle);
    }

    // =======================================================================
    // Serve (§ 9.1 via FR-G10)
    // =======================================================================

    /// Handle an HTTP `serve` transcription request (FR-G10.2/10.3). Rejected
    /// with a 409-style error reply when a pipeline is already active; otherwise
    /// it runs the normal clipboard pipeline and replies over the oneshot.
    async fn on_serve_transcribe(&mut self, req: ServeTranscribe) {
        if self.state.phase != Phase::Idle {
            // 409 Conflict (FR-G10.2): the handler maps this Err to the body.
            let _ = req
                .reply
                .send(Err(ServeError::Busy(self.state.phase.clone())));
            return;
        }
        if self.state.health == crate::domain::Health::Setup {
            let _ = req.reply.send(Err(ServeError::Unavailable(
                "Save an OpenAI API key in Setup".into(),
            )));
            return;
        }
        // Resolve a per-request snapshot (FR-G10.6) from the projectPath, if any.
        let (snapshot, _diag) = self
            .backends
            .snapshot_resolver
            .resolve(None, req.project_path.as_deref());
        let job = RecordingJob::new(Mode::Serve, None, snapshot);
        self.state.mode = Mode::Serve;
        self.job = Some(job.clone());
        self.serve_reply = Some(req.reply);

        // Serve audio arrives fully-formed. Sub-300 ms guard still applies, but
        // the duration is unknown here; serve clips are assumed valid (the
        // client recorded deliberately).
        let audio = CapturedAudio::from_upload(
            req.audio,
            req.audio_format,
            0, // Uploaded audio has no decoded duration.
        );
        self.set_phase(Phase::Recording); // brief; run_normal_pipeline advances it
                                          // The `context` form field (FR-G10.3) flows into file-mode cleanup.
        self.run_normal_pipeline(job, audio, req.context).await;
    }

    /// Reply OK to a pending serve request (FR-G10.3).
    fn reply_serve_ok(
        &mut self,
        raw: &str,
        clean: &str,
        status: SessionStatus,
        session_id: Option<i64>,
    ) {
        if let Some(reply) = self.serve_reply.take() {
            let serve_status = match status {
                SessionStatus::Ok => ServeStatus::Ok,
                SessionStatus::CleanupFallback => ServeStatus::CleanupFallback,
                // transcribe_failed / cancelled never reach here (handled by fail_serve).
                _ => ServeStatus::CleanupFallback,
            };
            let _ = reply.send(Ok(ServeTranscribeResponse {
                raw_text: raw.to_string(),
                clean_text: clean.to_string(),
                status: serve_status,
                session_id,
            }));
        }
    }

    /// Reply with an error to a pending serve request (FR-G10.3 5xx mapping).
    fn fail_serve(&mut self, error: &str) {
        if let Some(reply) = self.serve_reply.take() {
            let _ = reply.send(Err(ServeError::Transcription(error.into())));
        }
    }

    // =======================================================================
    // Shutdown (§ 5.3 Quit rows / § 9.4 / FR-G9.4)
    // =======================================================================

    /// Use the same attempt boundaries as Cancel before closing the actor.
    async fn shutdown(&mut self) {
        self.on_cancel().await;
        self.return_correction_to_idle();
    }

    // =======================================================================
    // Stage await helper
    // =======================================================================

    /// Await a backend while admitting shared commands and cancellation. A quit
    /// cancels the stage and waits for its stage-specific durable finalization.
    async fn await_stage<F, T>(&mut self, fut: F, cancel: &CancellationToken) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        tokio::pin!(fut);
        let mut commands_open = true;
        loop {
            tokio::select! {
                biased;
                res = &mut fut => return res,
                maybe_cmd = self.cmd_rx.recv(), if commands_open => {
                    let maybe_cmd = match maybe_cmd {
                        Some(cmd) => match self.handle_common(cmd).await { Some(cmd) => Some(cmd), None => continue },
                        None => None,
                    };
                    match maybe_cmd {
                        Some(Command::Cancel) => {
                            cancel.cancel();
                            // Keep awaiting; the backend honors the token and
                            // returns Cancelled, which the caller maps to the
                            // state-specific persistence.
                        }
                        Some(Command::QuitConfirmed) => {
                            // Trip + keep awaiting so the in-flight result is
                            // finalized with its §5.3 durable persistence, and
                            // flag the run loop to end after this stage (the
                            // command is consumed here and never reaches
                            // `handle`, so the flag carries the quit out).
                            self.quit_pending = true;
                            cancel.cancel();
                        }
                        Some(Command::ServeTranscribe(req)) => {
                            // A serve request that arrives while a pipeline is
                            // already running must be refused synchronously with
                            // 409 semantics (FR-G10.2). `await_stage` would
                            // otherwise drop the command (and its reply sender),
                            // closing the oneshot — so we reply with the same
                            // conflict encoding `on_serve_transcribe` uses.
                            let _ = req.reply.send(Err(ServeError::Busy(self.state.phase.clone())));
                        }
                        Some(other) => {
                            // Any other command during a busy stage is ignored
                            // with the busy notification (§ 5.3).
                            tracing::debug!(?other, "command ignored during busy stage");
                            self.notify_ignored();
                        }
                        None => {
                            // All command senders dropped: trip + finish.
                            commands_open = false;
                            self.quit_pending = true;
                            cancel.cancel();
                        }
                    }
                }
            }
        }
    }
}

// ===========================================================================
// State-actor unit tests (spec § 16.1) — the centerpiece of the project.
//
// Each test is a deterministic Command-in → (AppState, Vec<UiEvent>)-out trace.
// Backends are fakes (FakeTranscriber/FakeCleanup + recording platform fakes);
// the HistoryStore is a temp sqlite. We drive the actor by calling `handle()`
// directly so a trace is fully synchronous-controlled (no spawn races), and
// pre-queue mid-stage commands on the real `command_tx` so cancel-during-stage
// paths are exercised through `await_stage`.
// ===========================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::capture::test_support::FakeCapture;
    use crate::audio::capture::CaptureFormat;
    use crate::backends::{FakeCleanup, FakeTranscriber};
    use crate::config::AppConfig;
    use crate::domain::snapshot::{FileSource, ResolvedFileSnapshot};
    use crate::history::models::{AttemptStatus, SessionMode, SessionStatus};
    use crate::history::store::NoopWipeNotifier;
    use crate::platform::{
        ClipboardBackend, FeedbackSoundBackend, FeedbackSoundEvent, NoticeLevel,
        NotificationBackend,
    };
    use std::sync::Mutex;

    // ---- recording platform fakes ----

    #[derive(Default)]
    struct RecordingClipboard {
        last: Mutex<Option<String>>,
        sets: Mutex<Vec<String>>,
    }
    impl ClipboardBackend for RecordingClipboard {
        fn set_text(&self, s: &str) -> Result<()> {
            *self.last.lock().unwrap() = Some(s.to_string());
            self.sets.lock().unwrap().push(s.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingNotifier {
        messages: Mutex<Vec<(NoticeLevel, String)>>,
    }
    impl NotificationBackend for RecordingNotifier {
        fn notify(&self, level: NoticeLevel, _title: &str, body: &str) {
            self.messages
                .lock()
                .unwrap()
                .push((level, body.to_string()));
        }
    }

    #[derive(Default)]
    struct RecordingSound {
        events: Mutex<Vec<FeedbackSoundEvent>>,
    }
    impl FeedbackSoundBackend for RecordingSound {
        fn play(&self, event: FeedbackSoundEvent, _beep_enabled: bool) {
            self.events.lock().unwrap().push(event);
        }
    }

    // ---- configurable snapshot resolver ----

    struct FakeResolver {
        snapshot: RecordingConfigSnapshot,
    }
    impl SnapshotResolver for FakeResolver {
        fn resolve(
            &self,
            _active: Option<&ProjectId>,
            _serve_path: Option<&str>,
        ) -> (RecordingConfigSnapshot, Vec<String>) {
            (self.snapshot.clone(), Vec::new())
        }
    }

    /// A snapshot with one vocabulary term, so the persisted transcription
    /// prompt is non-None (exercises FR-G7.5.a reuse on correction).
    fn snapshot_with_vocab() -> RecordingConfigSnapshot {
        RecordingConfigSnapshot {
            vocabulary_files: vec![ResolvedFileSnapshot {
                path: "/v.txt".into(),
                source: FileSource::Local,
                contents: Some("Shama\negui".into()),
                content_truncated: false,
            }],
            claude_model: Some("claude-sonnet-4-5".into()),
            max_duration_ms: 300_000,
            beep_enabled: true,
            notification_enabled: true,
            ..Default::default()
        }
    }

    // ---- a cleanup fake that BLOCKS until its cancel token fires ----
    // Used for deterministic cancel-during-Cleaning traces: the stage stays in
    // Cleaning until a queued Cancel trips the token.
    struct BlockingCleanup;
    #[async_trait::async_trait]
    impl CleanupBackend for BlockingCleanup {
        async fn clean(
            &self,
            _input: &PreparedCleanup,
            cancel: CancellationToken,
        ) -> Result<String> {
            cancel.cancelled().await;
            Err(AppError::Cancelled)
        }
    }

    // ---- a transcriber that BLOCKS until cancelled ----
    struct BlockingTranscriber;
    #[async_trait::async_trait]
    impl TranscriptionBackend for BlockingTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioBytes,
            _ctx: &TranscriptionContext<'_>,
            cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            cancel.cancelled().await;
            Err(AppError::Cancelled)
        }
    }

    // ---- harness ----

    struct Harness {
        capture: Arc<FakeCapture>,
        actor: StateActor,
        handles: ActorHandles,
        clipboard: Arc<RecordingClipboard>,
        notifier: Arc<RecordingNotifier>,
        sound: Arc<RecordingSound>,
        store: HistoryStore,
        events: broadcast::Receiver<UiEvent>,
    }

    struct HarnessBuilder {
        transcription: Arc<dyn TranscriptionBackend>,
        cleanup: Arc<dyn CleanupBackend>,
        snapshot: RecordingConfigSnapshot,
        initial: AppState,
        audio_capture: Option<Arc<dyn AudioCapture>>,
    }

    impl HarnessBuilder {
        fn new() -> Self {
            HarnessBuilder {
                transcription: Arc::new(FakeTranscriber::returning("hello world")),
                cleanup: Arc::new(FakeCleanup::returning(Ok("Hello, world.".into()))),
                snapshot: snapshot_with_vocab(),
                initial: AppState::default(),
                // Default: a FakeCapture whose producer the test can feed.
                audio_capture: None,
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
        fn audio_capture(mut self, c: Arc<dyn AudioCapture>) -> Self {
            self.audio_capture = Some(c);
            self
        }
        async fn build(self) -> Harness {
            let dir = tempfile::tempdir().unwrap();
            let dir = Box::leak(Box::new(dir));
            let db = dir.path().join("history.sqlite");
            let wal = dir.path().join("history.sqlite-wal");
            let shm = dir.path().join("history.sqlite-shm");
            let store = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
                .await
                .unwrap()
                .0;

            let clipboard = Arc::new(RecordingClipboard::default());
            let notifier = Arc::new(RecordingNotifier::default());
            let sound = Arc::new(RecordingSound::default());

            let capture = Arc::new(FakeCapture::delivering(
                CaptureFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
                vec![],
            ));
            let backends = ActorBackends {
                transcription: self.transcription,
                cleanup: self.cleanup,
                clipboard: clipboard.clone(),
                notification: notifier.clone(),
                feedback: sound.clone(),
                snapshot_resolver: Arc::new(FakeResolver {
                    snapshot: self.snapshot,
                }),
                audio_capture: self.audio_capture.unwrap_or_else(|| capture.clone()),
            };
            let (actor, handles) =
                StateActor::new(backends, store.clone(), AppConfig::default(), self.initial);
            let events = handles.event_tx.subscribe();
            Harness {
                capture,
                actor,
                handles,
                clipboard,
                notifier,
                sound,
                store,
                events,
            }
        }
    }

    impl Harness {
        fn phase(&self) -> Phase {
            self.actor.state.phase.clone()
        }
        fn state(&self) -> &AppState {
            &self.actor.state
        }
        /// Drive a command directly (deterministic).
        async fn send(&mut self, cmd: Command) -> bool {
            self.actor.handle(cmd).await
        }
        /// Pre-queue a command on the real channel so an in-flight `await_stage`
        /// will pick it up (used for mid-stage Cancel).
        fn queue(&self, cmd: Command) {
            self.handles.command_tx.try_send(cmd).unwrap();
        }
        /// Supply captured audio for the in-flight recording (stands in for the
        /// drain stage; § 16.4 — no cpal device in CI).
        fn supply(&mut self, duration_ms: u64) {
            self.capture.push(&vec![0.1; duration_ms as usize * 16]);
        }
        async fn dictate_clip(&mut self, duration_ms: u64) {
            self.send(Command::StartDictateInstructions).await;
            self.supply(duration_ms);
            self.send(Command::StopDictateInstructions).await;
        }
        /// Drain all currently-available UiEvents.
        fn drain_events(&mut self) -> Vec<UiEvent> {
            let mut out = Vec::new();
            while let Ok(e) = self.events.try_recv() {
                out.push(e);
            }
            out
        }
        fn notifications(&self) -> Vec<(NoticeLevel, String)> {
            self.notifier.messages.lock().unwrap().clone()
        }
        fn clipboard_last(&self) -> Option<String> {
            self.clipboard.last.lock().unwrap().clone()
        }
        fn sounds(&self) -> Vec<FeedbackSoundEvent> {
            self.sound.events.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn record_toggle_uses_actor_phase_and_history_requires_admission() {
        let mut h = HarnessBuilder::new().build().await;
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Recording);
        h.send(Command::OpenHistory).await;
        assert!(!h.drain_events().contains(&UiEvent::HistoryRequested));
        h.supply(1000);
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Idle);
        h.send(Command::OpenHistory).await;
        assert!(h.drain_events().contains(&UiEvent::HistoryRequested));
    }

    #[tokio::test]
    async fn deletion_refreshes_correction_target_and_busy_clear_is_rejected() {
        let mut h = HarnessBuilder::new().build().await;
        let first = seed_ok_session(&h.store).await;
        let last = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(last);
        h.send(Command::DeleteSession(last)).await;
        assert_eq!(h.state().last_session_id, None);
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.send(Command::ClearHistory).await;
        assert!(h.store.get_session(first).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn saved_key_unlocks_actor_and_hotkey_conflict_stays_visible() {
        let mut b = HarnessBuilder::new();
        b.initial.health = crate::domain::Health::Setup;
        let mut h = b.build().await;
        h.send(Command::HotkeyReadiness {
            available: true,
            conflicts: true,
        })
        .await;
        h.send(Command::DependencyReadiness {
            has_api_key: true,
            degraded: false,
        })
        .await;
        assert_eq!(h.state().health, crate::domain::Health::Conflict);
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Recording);
    }

    #[tokio::test]
    async fn catalog_backed_recording_persists_without_manually_seeded_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = tmp.path().join("registry.toml");
        let root = tmp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("voice.json"), "{}").unwrap();
        std::fs::write(
            &registry,
            format!(
                "[[project]]\nid='p'\nname='Project One'\nproject_root='{}'\n",
                root.display()
            ),
        )
        .unwrap();
        let mut h = HarnessBuilder::new().build().await;
        let catalog = crate::projects::ProjectCatalog::default();
        catalog.refresh(&registry, &h.store).await.unwrap();
        h.actor.backends.snapshot_resolver =
            Arc::new(crate::bootstrap::RegistrySnapshotResolver::new(
                tmp.path().join("global.json"),
                AppConfig::default(),
                catalog,
            ));
        h.send(Command::SetActiveProject(Some("p".into()))).await;
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        let id = h
            .state()
            .last_session_id
            .expect("selected-project recording must save");
        let session = h.store.get_session(id).await.unwrap().unwrap();
        assert_eq!(session.project_id.as_deref(), Some("p"));
        assert_eq!(session.status, SessionStatus::Ok);
        assert_eq!(h.clipboard_last().as_deref(), Some("Hello, world."));
    }

    #[tokio::test]
    async fn correction_delivery_survives_history_failure_without_changing_target() {
        let mut h = HarnessBuilder::new().build().await;
        let target = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(target);
        h.store.conn().call(|c| {
            c.execute_batch("CREATE TRIGGER reject_revision BEFORE INSERT ON corrections BEGIN SELECT RAISE(FAIL, 'disk full'); END")?;
            Ok::<_, rusqlite::Error>(())
        }).await.unwrap();
        h.send(Command::CorrectLast).await;
        h.send(Command::SubmitCorrection {
            instructions: "shorten".into(),
        })
        .await;
        assert_eq!(h.clipboard_last().as_deref(), Some("Hello, world."));
        assert_eq!(h.state().last_session_id, Some(target));
        assert!(h
            .store
            .session_detail(target)
            .await
            .unwrap()
            .unwrap()
            .corrections
            .is_empty());
        assert!(h
            .drain_events()
            .iter()
            .any(|event| matches!(event, UiEvent::ResultUnsaved { copied: true, .. })));
    }

    #[tokio::test]
    async fn clipboard_failure_is_reported_for_sessions_and_corrections() {
        struct UnavailableClipboard;
        impl ClipboardBackend for UnavailableClipboard {
            fn set_text(&self, _: &str) -> Result<()> {
                Err(AppError::Platform("clipboard unavailable".into()))
            }
        }
        let mut h = HarnessBuilder::new().build().await;
        h.actor.backends.clipboard = Arc::new(UnavailableClipboard);
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        assert!(h
            .drain_events()
            .iter()
            .any(|event| matches!(event, UiEvent::SessionCommitted { copied: false, .. })));
        h.send(Command::CorrectLast).await;
        h.send(Command::SubmitCorrection {
            instructions: "shorten".into(),
        })
        .await;
        assert!(h
            .drain_events()
            .iter()
            .any(|event| matches!(event, UiEvent::CorrectionCommitted { copied: false, .. })));
    }

    #[tokio::test]
    async fn shell_and_instruction_capture_enforce_their_own_caps() {
        let mut h = HarnessBuilder::new().build().await;
        h.actor.config.settings.recording.shell_max_duration_ms = 500;
        h.actor
            .config
            .settings
            .correction
            .instruction_max_duration_ms = 500;
        h.send(Command::RecordToggle(Mode::Shell)).await;
        h.supply(1000);
        h.actor.capture.as_mut().unwrap().started =
            tokio::time::Instant::now() - std::time::Duration::from_secs(1);
        h.actor.recording_tick().await;
        assert_eq!(h.phase(), Phase::Idle);
        let session = h
            .store
            .get_session(h.state().last_session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.duration_ms, 500);
        h.send(Command::CorrectLast).await;
        h.send(Command::RecordToggle(Mode::Clipboard)).await;
        h.supply(1000);
        h.actor.capture.as_mut().unwrap().started =
            tokio::time::Instant::now() - std::time::Duration::from_secs(1);
        h.actor.recording_tick().await;
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        assert!(h
            .drain_events()
            .iter()
            .any(|event| matches!(event, UiEvent::DictationTranscribed { .. })));
    }

    #[tokio::test]
    async fn recording_cap_stops_and_processes_audio() {
        let mut builder = HarnessBuilder::new();
        builder.snapshot.max_duration_ms = 500;
        let mut h = builder.build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(500);
        h.actor.capture.as_mut().unwrap().started =
            tokio::time::Instant::now() - std::time::Duration::from_secs(1);
        h.actor.recording_tick().await;
        assert_eq!(
            h.phase(),
            Phase::Idle,
            "the configured cap must stop capture"
        );
        assert_eq!(h.clipboard_last().as_deref(), Some("Hello, world."));
    }

    #[tokio::test]
    async fn stream_failure_discards_samples_instead_of_transcribing() {
        let mut capture = FakeCapture::delivering(
            CaptureFormat {
                sample_rate: 16000,
                channels: 1,
            },
            vec![0.1; 16000],
        );
        capture.fail_after_samples = true;
        let mut h = HarnessBuilder::new()
            .audio_capture(Arc::new(capture))
            .build()
            .await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.send(Command::StopRecording).await;
        assert_eq!(
            h.clipboard_last(),
            None,
            "a failed stream must not yield a successful transcript"
        );
        assert_eq!(h.state().last_session_id, None);
    }

    #[tokio::test]
    async fn produced_text_survives_history_write_failure() {
        let mut h = HarnessBuilder::new().build().await;
        h.store.conn().call(|c| {
            c.execute_batch("CREATE TRIGGER reject_session BEFORE INSERT ON sessions BEGIN SELECT RAISE(FAIL, 'disk full'); END")?;
            Ok::<_, rusqlite::Error>(())
        }).await.unwrap();
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::StopRecording).await;
        assert_eq!(h.clipboard_last().as_deref(), Some("Hello, world."));
        assert_eq!(h.state().last_session_id, None);
    }

    #[tokio::test]
    async fn transcription_sends_base_prompt_without_vocabulary() {
        let transcriber = Arc::new(FakeTranscriber::returning("hello"));
        let mut builder = HarnessBuilder::new().transcription(transcriber.clone());
        builder.snapshot.vocabulary_files.clear();
        let mut h = builder.build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::StopRecording).await;
        assert_eq!(
            transcriber
                .last_vocabulary_prompt
                .lock()
                .unwrap()
                .as_deref(),
            Some(crate::prompts::TRANSCRIPTION_BASE)
        );
    }

    #[tokio::test]
    async fn project_switch_during_transcription_applies_to_next_recording() {
        let mut h = HarnessBuilder::new()
            .transcription(Arc::new(BlockingTranscriber))
            .build()
            .await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.queue(Command::SetActiveProject(Some("next".into())));
        h.queue(Command::Cancel);
        h.send(Command::StopRecording).await;
        assert_eq!(h.state().active_project_id.as_deref(), Some("next"));
    }

    #[tokio::test]
    async fn missing_api_key_blocks_recording() {
        let mut builder = HarnessBuilder::new();
        builder.initial.health = crate::domain::state::Health::Setup;
        let mut h = builder.build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Idle);
    }

    // =====================================================================
    // Indicator timer (FR-G3.2): the periodic tick advances `elapsed_ms`
    // =====================================================================

    #[tokio::test]
    async fn recording_tick_advances_elapsed_ms_from_start() {
        let mut h = HarnessBuilder::new().build().await;
        // Simulate a recording that began 1500 ms ago (the run loop sets
        // `recording_started` at `Recording` entry; the tick fires every 100 ms).
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.actor.capture.as_mut().unwrap().started =
            tokio::time::Instant::now() - std::time::Duration::from_millis(1500);
        assert_eq!(h.state().elapsed_ms, 0, "elapsed starts at zero");

        h.actor.recording_tick().await;

        assert!(
            h.state().elapsed_ms >= 1500,
            "tick must advance elapsed_ms from the monotonic start (got {})",
            h.state().elapsed_ms
        );
    }

    #[tokio::test]
    async fn recording_tick_is_noop_when_not_recording() {
        let mut h = HarnessBuilder::new().build().await;
        // No active recording → `recording_started` is None → elapsed unchanged.
        assert!(h.actor.capture.is_none());
        h.actor.recording_tick().await;
        assert_eq!(h.state().elapsed_ms, 0);
    }

    // =====================================================================
    // Happy path (§ 16.1 example)
    // =====================================================================

    #[tokio::test]
    async fn record_transcribe_clean_happy_path() {
        let mut h = HarnessBuilder::new().build().await;

        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Recording);
        assert!(h.state().phase.cancel_available());
        assert_eq!(h.state().mode, Mode::Clipboard);

        h.supply(1500);
        h.send(Command::StopRecording).await;

        // Returned to Idle.
        assert_eq!(h.phase(), Phase::Idle);
        assert!(!h.state().phase.cancel_available());

        // Session written ok with the cleaned text on the clipboard.
        let sid = h.state().last_session_id.expect("session committed");
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.status, SessionStatus::Ok);
        assert_eq!(session.clean_text.as_deref(), Some("Hello, world."));
        assert_eq!(session.raw_text.as_deref(), Some("hello world"));
        assert_eq!(session.mode, SessionMode::Clipboard);
        assert_eq!(h.clipboard_last().as_deref(), Some("Hello, world."));

        // SessionCommitted event emitted carrying the real status.
        let events = h.drain_events();
        assert!(events.iter().any(|e| matches!(
            e,
            UiEvent::SessionCommitted { session_id, status, .. }
                if *session_id == sid && *status == SessionStatus::Ok
        )));

        // Start + stop sounds played (no fallback sound).
        let sounds = h.sounds();
        assert!(sounds.contains(&FeedbackSoundEvent::RecordingStarted));
        assert!(sounds.contains(&FeedbackSoundEvent::RecordingStopped));
        assert!(!sounds.contains(&FeedbackSoundEvent::CleanupFallback));
    }

    // =====================================================================
    // Live capture wiring (spec § 5.7): the Some(audio_capture) arm drains the
    // ring → normalize → encode → a real WAV that flows through the pipeline.
    // (CI has no mic; FakeCapture delivers scripted samples — § 16.4.)
    // =====================================================================

    /// A transcriber that records the exact WAV bytes it received so the test
    /// can assert the actor handed it a real, decodable WAV (not an empty one).
    #[derive(Default)]
    struct CapturingTranscriber {
        received: Mutex<Option<Vec<u8>>>,
    }
    #[async_trait::async_trait]
    impl TranscriptionBackend for CapturingTranscriber {
        async fn transcribe(
            &self,
            audio: AudioBytes,
            _ctx: &TranscriptionContext<'_>,
            cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            *self.received.lock().unwrap() = Some(audio.0.clone());
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            Ok(RawTranscript("captured speech".into()))
        }
    }

    #[tokio::test]
    async fn live_capture_drains_normalizes_encodes_and_commits_real_wav() {
        // FakeCapture delivers 1 s of 16 kHz mono audio on arm; the actor must
        // drain+normalize+encode it into a valid WAV and commit an `ok` session.
        let scripted: Vec<f32> = (0..16_000)
            .map(|i| ((i % 160) as f32 / 160.0) * 0.4)
            .collect();
        let fake = Arc::new(FakeCapture::delivering(
            CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            scripted,
        ));
        let opens = fake.opens.clone();
        let transcriber = Arc::new(CapturingTranscriber::default());
        let mut h = HarnessBuilder::new()
            .transcription(transcriber.clone())
            .audio_capture(fake)
            .build()
            .await;

        h.send(Command::StartRecording(Mode::Clipboard)).await;
        // The Some(audio_capture) arm was taken: open() called, session armed.
        assert_eq!(opens.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(h.phase(), Phase::Recording);
        assert!(h.actor.capture.is_some());

        // The live drain stage must produce the encoded audio.
        h.send(Command::StopRecording).await;
        assert_eq!(h.phase(), Phase::Idle);
        // Session released after stop.
        assert!(h.actor.capture.is_none());

        // A valid WAV (16 kHz mono i16, ~1 s) reached the transcriber.
        let wav = transcriber
            .received
            .lock()
            .unwrap()
            .clone()
            .expect("transcriber received audio");
        let reader = hound::WavReader::new(std::io::Cursor::new(&wav)).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, 16_000);
        assert_eq!(spec.bits_per_sample, 16);
        let decoded = reader
            .into_samples::<i16>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(decoded.len(), 16_000); // ~1 s

        // The pipeline committed an `ok` session for the captured speech.
        let sid = h.state().last_session_id.expect("session committed");
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.status, SessionStatus::Ok);
        assert_eq!(session.raw_text.as_deref(), Some("captured speech"));
        // Plausible duration persisted (~1000 ms).
        assert!(session.duration_ms >= 900 && session.duration_ms <= 1100);
    }

    #[tokio::test]
    async fn live_capture_empty_stream_discards_as_too_short() {
        // A denied/silent mic drains to an empty clip → sub-300 ms discard, no
        // row, no empty WAV sent to OpenAI (the bug this wiring fixes).
        let fake = Arc::new(FakeCapture::delivering(
            CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            Vec::new(), // no samples delivered
        ));
        let mut h = HarnessBuilder::new().audio_capture(fake).build().await;

        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.send(Command::StopRecording).await;

        assert_eq!(h.phase(), Phase::Idle);
        assert!(h.state().last_session_id.is_none());
        assert!(h.store.list_history(None, 10, 0).await.unwrap().is_empty());
        assert!(h
            .notifications()
            .iter()
            .any(|(_, m)| m.contains("too short")));
        assert!(h.actor.capture.is_none());
    }

    #[tokio::test]
    async fn capture_open_failure_notifies_and_returns_to_idle_with_no_session() {
        // A failing open() (denied/absent mic) must surface a spec notice and
        // recover to Idle without entering a broken Recording or writing a row.
        let fake = Arc::new(FakeCapture::failing_open("no default input device"));
        let mut h = HarnessBuilder::new().audio_capture(fake).build().await;

        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Idle);
        assert!(h.actor.capture.is_none());
        assert!(h.state().last_session_id.is_none());
        assert!(h.store.list_history(None, 10, 0).await.unwrap().is_empty());
        assert!(h
            .notifications()
            .iter()
            .any(|(_, m)| m.contains("microphone unavailable")));
    }

    #[tokio::test]
    async fn cancel_during_recording_releases_live_capture_session() {
        // FR-G3.6 / § 5.7: cancelling a live recording must drop the session
        // (mic released) and encode nothing.
        let fake = Arc::new(FakeCapture::delivering(
            CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            vec![0.1; 8_000],
        ));
        let mut h = HarnessBuilder::new().audio_capture(fake).build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert!(h.actor.capture.is_some());
        h.send(Command::Cancel).await;
        assert_eq!(h.phase(), Phase::Idle);
        // Session released; nothing captured/committed.
        assert!(h.actor.capture.is_none());
        assert!(h.state().last_session_id.is_none());
    }

    #[tokio::test]
    async fn persisted_transcription_prompt_carries_vocabulary() {
        // FR-G7.5.a precondition: the original session persists its vocab prompt.
        let mut h = HarnessBuilder::new().build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::StopRecording).await;
        let sid = h.state().last_session_id.unwrap();
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        let pi: crate::domain::prompt::PersistedPromptInputs =
            serde_json::from_str(session.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert!(pi.transcription_prompt.unwrap().contains("Shama"));
        assert!(session.config_snapshot_json.is_some());
    }

    // =====================================================================
    // Sub-300ms discard (FR-G5.9) + cleanup fallback mapping
    // =====================================================================

    #[tokio::test]
    async fn sub_300ms_recording_is_discarded_with_no_row() {
        let mut h = HarnessBuilder::new().build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(150); // below the 300ms floor
        h.send(Command::StopRecording).await;
        assert_eq!(h.phase(), Phase::Idle);
        // No session written; last_session_id stays None.
        assert!(h.state().last_session_id.is_none());
        assert!(h.store.list_history(None, 10, 0).await.unwrap().is_empty());
        // A "too short" notification was posted.
        assert!(h
            .notifications()
            .iter()
            .any(|(_, m)| m.contains("too short")));
    }

    #[tokio::test]
    async fn cleanup_fallback_outcome_writes_fallback_row_and_copies_raw() {
        let mut h = HarnessBuilder::new()
            .cleanup(Arc::new(FakeCleanup::returning(Err(AppError::Cleanup(
                "claude exited 1".into(),
            )))))
            .build()
            .await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::StopRecording).await;

        let sid = h.state().last_session_id.unwrap();
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.status, SessionStatus::CleanupFallback);
        assert!(session.cleanup_fallback);
        // Clipboard gets the RAW text on fallback (§ 5.3).
        assert_eq!(session.clean_text.as_deref(), Some("hello world"));
        assert_eq!(h.clipboard_last().as_deref(), Some("hello world"));
        assert_eq!(
            session.error_message.as_deref(),
            Some("cleanup: claude exited 1")
        );
        // Fallback sound played.
        assert!(h.sounds().contains(&FeedbackSoundEvent::CleanupFallback));
    }

    // =====================================================================
    // Transcription failure → transcribe_failed, last_session_id preserved
    // =====================================================================

    #[tokio::test]
    async fn transcription_failure_writes_transcribe_failed_and_preserves_last_session() {
        let mut h = HarnessBuilder::new()
            .transcription(Arc::new(FakeTranscriber::failing("openai 500")))
            .build()
            .await;
        // Seed an existing correctable session so we can prove last_session_id
        // is preserved across the failure.
        let prior = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(prior);

        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.send(Command::StopRecording).await;

        assert_eq!(h.phase(), Phase::Idle);
        // last_session_id unchanged (still the prior ok session).
        assert_eq!(h.state().last_session_id, Some(prior));
        // A transcribe_failed diagnostic row exists.
        let rows = h.store.list_history(None, 10, 0).await.unwrap();
        assert!(rows
            .iter()
            .any(|r| r.session.status == SessionStatus::TranscribeFailed));
        // An error was surfaced.
        let events = h.drain_events();
        assert!(events
            .iter()
            .any(|e| matches!(e, UiEvent::Error { level, .. } if *level == ErrorLevel::Error)));
    }

    // =====================================================================
    // Cancel paths (§ 5.3 / FR-G3.6 / FR-G9.x)
    // =====================================================================

    #[tokio::test]
    async fn cancel_during_recording_discards_with_cancelled_row() {
        for dismiss in [Command::Cancel, Command::QuitConfirmed] {
            let mut h = HarnessBuilder::new().build().await;
            h.send(Command::StartRecording(Mode::Clipboard)).await;
            h.supply(250);
            h.actor.recording_tick().await;
            h.supply(50);
            h.send(dismiss).await;
            assert_eq!(h.phase(), Phase::Idle);
            assert!(h.state().last_session_id.is_none());
            let rows = h.store.list_history(None, 10, 0).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].session.status, SessionStatus::Cancelled);
            assert_eq!(rows[0].session.duration_ms, 300);
        }
    }

    #[tokio::test]
    async fn dismiss_accidental_recording_skips_history() {
        for dismiss in [Command::Cancel, Command::QuitConfirmed] {
            let mut h = HarnessBuilder::new().build().await;
            h.send(Command::StartRecording(Mode::Clipboard)).await;
            h.supply(299);
            h.send(dismiss).await;
            assert!(h.store.list_history(None, 10, 0).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn cancel_during_transcribing_writes_cancelled_row() {
        // Blocking transcriber keeps us in Transcribing until the queued Cancel
        // trips the token.
        let mut h = HarnessBuilder::new()
            .transcription(Arc::new(BlockingTranscriber))
            .build()
            .await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        // Pre-queue the Cancel so await_stage picks it up while transcribing.
        h.queue(Command::Cancel);
        h.send(Command::StopRecording).await; // runs transcribe → cancel → finalize

        assert_eq!(h.phase(), Phase::Idle);
        assert!(h.state().last_session_id.is_none());
        let rows = h.store.list_history(None, 10, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session.status, SessionStatus::Cancelled);
        assert!(rows[0].session.clean_text.is_none());
    }

    #[tokio::test]
    async fn cancel_during_cleaning_persists_cleanup_fallback_with_raw() {
        // FakeTranscriber returns instantly; BlockingCleanup holds in Cleaning
        // until the queued Cancel fires → cleanup_fallback with raw text.
        let mut h = HarnessBuilder::new()
            .cleanup(Arc::new(BlockingCleanup))
            .build()
            .await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        h.supply(1000);
        h.queue(Command::Cancel);
        h.send(Command::StopRecording).await;

        assert_eq!(h.phase(), Phase::Idle);
        let sid = h
            .state()
            .last_session_id
            .expect("fallback bumps last_session_id");
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        // Normal Cleaning cancel = cleanup_fallback, clean_text = raw,
        // clipboard = raw, last_session_id updated (§ 5.3 / FR-G9.2).
        assert_eq!(session.status, SessionStatus::CleanupFallback);
        assert!(session.cleanup_fallback);
        assert_eq!(session.clean_text.as_deref(), Some("hello world"));
        assert_eq!(h.clipboard_last().as_deref(), Some("hello world"));
    }

    // =====================================================================
    // Snapshot stability across mid-flight project switch (§ 5.4 / FR-G4)
    // =====================================================================

    #[tokio::test]
    async fn snapshot_is_stable_across_midflight_project_switch() {
        let mut h = HarnessBuilder::new().build().await;
        // Seed both project rows so the durable session FK holds and we can prove
        // the session is attributed to the JOB's project, not the live switch.
        h.store
            .upsert_project("p1".into(), "P1".into(), "/p1/voice.json".into(), 1, None)
            .await
            .unwrap();
        h.store
            .upsert_project("p2".into(), "P2".into(), "/p2/voice.json".into(), 1, None)
            .await
            .unwrap();
        // Start with project "p1" active.
        h.actor.state.active_project_id = Some("p1".into());
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        // The in-flight job captured project_id = p1.
        let job_project = h.actor.job.as_ref().unwrap().project_id.clone();
        assert_eq!(job_project.as_deref(), Some("p1"));

        // Switch project mid-flight.
        h.send(Command::SetActiveProject(Some("p2".into()))).await;
        // Live active project changed…
        assert_eq!(h.state().active_project_id.as_deref(), Some("p2"));
        // …but the in-flight job's snapshot/project is unchanged (§ 5.4).
        assert_eq!(
            h.actor.job.as_ref().unwrap().project_id.as_deref(),
            Some("p1")
        );

        // Finish: the persisted session is attributed to p1 (the job snapshot),
        // not the live-switched p2 — the mid-flight switch could not corrupt it.
        h.supply(1000);
        h.send(Command::StopRecording).await;
        let sid = h.state().last_session_id.unwrap();
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.project_id.as_deref(), Some("p1"));
        // ActiveProjectChanged event emitted.
        assert!(h
            .drain_events()
            .iter()
            .any(|e| matches!(e, UiEvent::ActiveProjectChanged)));
    }

    // =====================================================================
    // Correction flow (§ 9.4): open, typed submit, multi-step latest-revision
    // =====================================================================

    #[tokio::test]
    async fn correct_last_typed_submit_writes_correction_and_updates_clipboard() {
        let mut h = HarnessBuilder::new()
            .cleanup(Arc::new(FakeCleanup::returning(Ok("Revised text.".into()))))
            .build()
            .await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);

        h.send(Command::CorrectLast).await;
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        // Pill hidden in AwaitingInstructions (FR-G3.2).
        assert!(h.state().phase.indicator_label().is_none());

        h.send(Command::SubmitCorrection {
            instructions: "make it formal".into(),
        })
        .await;
        assert_eq!(h.phase(), Phase::Idle);

        // A corrections row exists and the clipboard holds the revision.
        let detail = h.store.session_detail(sid).await.unwrap().unwrap();
        assert_eq!(detail.corrections.len(), 1);
        assert_eq!(detail.corrections[0].revised_clean_text, "Revised text.");
        assert_eq!(h.clipboard_last().as_deref(), Some("Revised text."));
        // last_session_id still points at the BASE session (FR-G7.9).
        assert_eq!(h.state().last_session_id, Some(sid));
        // CorrectionCommitted event emitted.
        assert!(h.drain_events().iter().any(
            |e| matches!(e, UiEvent::CorrectionCommitted { session_id, .. } if *session_id == sid)
        ));
    }

    #[tokio::test]
    async fn multi_step_correction_uses_latest_revision_as_prior_clean() {
        // First correction yields "Rev one."; second targets that latest revision.
        let cleanup = Arc::new(ScriptedCleanup::new(vec![
            Ok("Rev one.".into()),
            Ok("Rev two.".into()),
        ]));
        let mut h = HarnessBuilder::new().cleanup(cleanup.clone()).build().await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);

        // Step 1.
        h.send(Command::CorrectLast).await;
        h.send(Command::SubmitCorrection {
            instructions: "first".into(),
        })
        .await;
        assert_eq!(h.clipboard_last().as_deref(), Some("Rev one."));

        // Step 2: re-open; prior_clean must be the latest revision "Rev one."
        h.send(Command::CorrectLast).await;
        // The correction context's prior_clean is the latest revision (FR-G7.2.a).
        assert_eq!(h.actor.correction.as_ref().unwrap().prior_clean, "Rev one.");
        h.send(Command::SubmitCorrection {
            instructions: "second".into(),
        })
        .await;
        assert_eq!(h.clipboard_last().as_deref(), Some("Rev two."));

        // The chain has two revisions, ascending.
        let detail = h.store.session_detail(sid).await.unwrap().unwrap();
        assert_eq!(detail.corrections.len(), 2);
        assert_eq!(detail.corrections[0].revised_clean_text, "Rev one.");
        assert_eq!(detail.corrections[1].revised_clean_text, "Rev two.");
        // The cleanup backend saw "Rev one." as prior_clean on the 2nd call.
        let priors = cleanup.priors.lock().unwrap();
        assert!(priors[1]
            .as_deref()
            .unwrap()
            .contains("<previous-output>\nRev one.\n</previous-output>"));
    }

    #[tokio::test]
    async fn correction_cleanup_failure_writes_attempt_only_and_stays_open() {
        let mut h = HarnessBuilder::new()
            .cleanup(Arc::new(FakeCleanup::returning(Err(AppError::Cleanup(
                "claude timeout".into(),
            )))))
            .build()
            .await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);

        h.send(Command::CorrectLast).await;
        h.send(Command::SubmitCorrection {
            instructions: "nope".into(),
        })
        .await;

        // Correction cleanup error → correction_attempts.status =
        // cleanup_failed, NO corrections row, clipboard unchanged, window stays
        // open (AwaitingInstructions), last_session_id unchanged (§ 5.3/FR-G7.6).
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        assert!(h.clipboard_last().is_none());
        let detail = h.store.session_detail(sid).await.unwrap().unwrap();
        assert!(detail.corrections.is_empty());
        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::CleanupFailed);
        assert_eq!(h.state().last_session_id, Some(sid));
    }

    async fn open_seeded_correction() -> (Harness, i64) {
        let mut h = HarnessBuilder::new().build().await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        (h, sid)
    }

    #[tokio::test]
    async fn dismiss_dictated_correction_preserves_open_attempt() {
        for dismiss in [Command::Cancel, Command::QuitConfirmed] {
            let (mut h, sid) = open_seeded_correction().await;
            h.dictate_clip(800).await;
            h.send(dismiss).await;

            assert_eq!(h.phase(), Phase::Idle);
            let attempts = h.store.list_correction_attempts(sid).await.unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].status, AttemptStatus::Cancelled);
            assert_eq!(attempts[0].instructions_source, AttemptSource::Dictated);
            assert_eq!(attempts[0].instructions.as_deref(), Some("hello world"));
            assert_eq!(h.state().last_session_id, Some(sid));
            assert!(h.clipboard_last().is_none());
        }
    }

    #[tokio::test]
    async fn repeated_dictation_completes_one_attempt() {
        let combined = "hello world and goodbye";
        for (finish, status) in [
            (Command::QuitConfirmed, AttemptStatus::Cancelled),
            (
                Command::SubmitCorrection {
                    instructions: combined.into(),
                },
                AttemptStatus::Ok,
            ),
        ] {
            let (mut h, sid) = open_seeded_correction().await;
            h.send(Command::StartDictateInstructions).await;
            let started_at = h
                .actor
                .correction
                .as_ref()
                .unwrap()
                .attempt_started_at
                .unwrap();
            h.supply(800);
            h.send(Command::StopDictateInstructions).await;
            h.actor.backends.transcription = Arc::new(FakeTranscriber::returning("and goodbye"));
            h.dictate_clip(800).await;
            h.send(finish).await;

            let attempts = h.store.list_correction_attempts(sid).await.unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].status, status);
            assert_eq!(attempts[0].started_at, started_at);
            assert_eq!(attempts[0].instructions_source, AttemptSource::Dictated);
            assert_eq!(attempts[0].instructions.as_deref(), Some(combined));
        }
    }

    #[tokio::test]
    async fn short_additional_dictation_keeps_the_pending_attempt() {
        let (mut h, sid) = open_seeded_correction().await;
        h.dictate_clip(800).await;
        let started_at = h
            .actor
            .correction
            .as_ref()
            .unwrap()
            .attempt_started_at
            .unwrap();
        h.dictate_clip(299).await;
        h.send(Command::Cancel).await;

        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::Cancelled);
        assert_eq!(attempts[0].started_at, started_at);
        assert_eq!(attempts[0].instructions.as_deref(), Some("hello world"));
    }

    #[tokio::test]
    async fn failed_additional_dictation_keeps_the_previous_text_in_history() {
        for expected in [AttemptStatus::TranscribeFailed, AttemptStatus::Cancelled] {
            let (mut h, sid) = open_seeded_correction().await;
            h.dictate_clip(800).await;
            h.send(Command::StartDictateInstructions).await;
            h.supply(800);
            if expected == AttemptStatus::Cancelled {
                h.actor.backends.transcription = Arc::new(BlockingTranscriber);
                h.queue(Command::Cancel);
            } else {
                h.actor.backends.transcription = Arc::new(FakeTranscriber::failing("offline"));
            }
            h.send(Command::StopDictateInstructions).await;
            h.send(Command::Cancel).await;

            let attempts = h.store.list_correction_attempts(sid).await.unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].status, expected);
            assert_eq!(attempts[0].instructions.as_deref(), Some("hello world"));
        }
    }

    #[tokio::test]
    async fn quit_while_recording_another_instruction_clip_cancels_once() {
        let (mut h, sid) = open_seeded_correction().await;
        h.dictate_clip(800).await;
        h.send(Command::StartDictateInstructions).await;
        h.send(Command::QuitConfirmed).await;
        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::Cancelled);
        assert_eq!(
            attempts[0].instructions_source,
            AttemptSource::DictatedAborted
        );
        assert_eq!(attempts[0].instructions.as_deref(), Some("hello world"));
    }

    #[tokio::test]
    async fn cancel_correction_pre_attempt_writes_no_row() {
        let mut h = HarnessBuilder::new().build().await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        // Cancel before any dictation/transcription/cleanup started.
        h.send(Command::Cancel).await;
        assert_eq!(h.phase(), Phase::Idle);
        // No attempt row, no correction row (FR-G7.8 pre-attempt).
        assert!(h
            .store
            .list_correction_attempts(sid)
            .await
            .unwrap()
            .is_empty());
        assert!(h
            .store
            .session_detail(sid)
            .await
            .unwrap()
            .unwrap()
            .corrections
            .is_empty());
    }

    #[tokio::test]
    async fn cancel_correction_cleaning_writes_cancelled_attempt_no_base_mutation() {
        let mut h = HarnessBuilder::new()
            .cleanup(Arc::new(BlockingCleanup))
            .build()
            .await;
        let sid = seed_ok_session(&h.store).await;
        let base = h.store.get_session(sid).await.unwrap().unwrap();
        h.actor.state.last_session_id = Some(sid);

        h.send(Command::CorrectLast).await;
        h.queue(Command::Cancel);
        h.send(Command::SubmitCorrection {
            instructions: "x".into(),
        })
        .await;

        // Correction Cleaning cancel = cancelled correction_attempt, base session
        // never mutated, no corrections row (§ 5.3 / FR-G7.8).
        assert_eq!(h.phase(), Phase::Idle);
        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::Cancelled);
        assert!(h
            .store
            .session_detail(sid)
            .await
            .unwrap()
            .unwrap()
            .corrections
            .is_empty());
        // Base session row unchanged.
        let after = h.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(after, base);
        // Clipboard untouched.
        assert!(h.clipboard_last().is_none());
    }

    #[tokio::test]
    async fn dictated_instruction_transcription_prefills_and_reuses_vocab() {
        // The instruction transcriber returns "spoken fix"; it must receive the
        // ORIGINAL session's vocabulary prompt (FR-G7.5.a).
        let instr_transcriber = Arc::new(FakeTranscriber::returning("spoken fix"));
        let mut h = HarnessBuilder::new()
            .transcription(instr_transcriber.clone())
            .cleanup(Arc::new(FakeCleanup::returning(Ok(
                "Dictated revision.".into()
            ))))
            .build()
            .await;
        // Seed a session that persisted a vocabulary prompt.
        let sid = seed_ok_session_with_vocab(&h.store).await;
        h.actor.state.last_session_id = Some(sid);

        h.send(Command::CorrectLast).await;
        h.send(Command::StartDictateInstructions).await;
        assert_eq!(h.phase(), Phase::CorrectingRecordingInstr);
        // pill label = Refining.
        assert_eq!(h.state().phase.indicator_label(), Some("Refining"));

        h.supply(800);
        h.send(Command::StopDictateInstructions).await;

        // Back to AwaitingInstructions with the transcript pre-filled.
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        assert_eq!(
            h.actor.correction.as_ref().unwrap().instructions,
            "spoken fix"
        );
        // FR-G7.5: a DictationTranscribed event surfaced the transcribed text so
        // the correction window can prefill it for review/edit before Apply.
        assert!(h
            .drain_events()
            .iter()
            .any(|e| matches!(e, UiEvent::DictationTranscribed { text } if text == "spoken fix")));
        // The instruction transcription reused the original vocab prompt.
        let seen = instr_transcriber
            .last_vocabulary_prompt
            .lock()
            .unwrap()
            .clone();
        assert!(seen.unwrap().contains("Shama"));

        // Submit the dictated instruction → dictated correction.
        h.send(Command::SubmitCorrection {
            instructions: "spoken fix".into(),
        })
        .await;
        let detail = h.store.session_detail(sid).await.unwrap().unwrap();
        assert_eq!(detail.corrections.len(), 1);
        assert_eq!(
            detail.corrections[0].instructions_source,
            crate::history::models::CorrectionSource::Dictated
        );
    }

    #[tokio::test]
    async fn cancel_dictation_recording_returns_to_awaiting_with_cancelled_attempt() {
        let mut h = HarnessBuilder::new().build().await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        h.send(Command::StartDictateInstructions).await;
        assert_eq!(h.phase(), Phase::CorrectingRecordingInstr);
        // Cancel the dictation recording → back to AwaitingInstructions, a
        // cancelled correction_attempts row written (§ 5.3 row).
        h.send(Command::Cancel).await;
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::Cancelled);
    }

    /// A transcriber that succeeds after a real (small) delay, so a pre-queued
    /// command is serviced by `await_stage` while the stage is in flight.
    #[tokio::test]
    async fn quit_during_auto_stopped_recording_finalizes_and_ends_the_actor() {
        let mut builder = HarnessBuilder::new()
            .transcription(Arc::new(BlockingTranscriber))
            .audio_capture(Arc::new(FakeCapture::delivering(
                CaptureFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
                vec![0.1; 16_000],
            )));
        builder.snapshot.max_duration_ms = 500;
        let h = builder.build().await;
        let tx = h.handles.command_tx.clone();
        let mut state = h.handles.state_rx.clone();
        let run = tokio::spawn(h.actor.run());
        tx.send(Command::StartRecording(Mode::Clipboard))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while state.borrow_and_update().phase != Phase::Transcribing {
                state.changed().await.unwrap();
            }
        })
        .await
        .expect("duration cap must start transcription");
        tx.send(Command::QuitConfirmed).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), run)
            .await
            .expect("a quit received during automatic stop must end the actor")
            .unwrap();
        let rows = h.store.list_history(None, 10, 0).await.unwrap();
        assert_eq!(rows[0].session.status, SessionStatus::Cancelled);
    }

    #[tokio::test]
    async fn quit_confirmed_mid_stage_finalizes_durably_and_stops_the_run_loop() {
        // §5.3 Quit column / FR-G9.4: a `QuitConfirmed` arriving while a
        // pipeline stage is awaiting must (1) trip the stage so the durable
        // cancelled row is written, and (2) terminate the actor's run loop —
        // not leave it running with the quit silently consumed.
        let fake = Arc::new(FakeCapture::delivering(
            CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            vec![0.1; 8_000],
        ));
        let h = HarnessBuilder::new()
            .transcription(Arc::new(BlockingTranscriber))
            .audio_capture(fake)
            .build()
            .await;
        let cmd_tx = h.handles.command_tx.clone();
        let store = h.store.clone();

        // Drive the real run loop: record → stop (pipeline blocks in the
        // transcriber) → QuitConfirmed mid-stage.
        cmd_tx
            .try_send(Command::StartRecording(Mode::Clipboard))
            .unwrap();
        cmd_tx.try_send(Command::StopRecording).unwrap();
        cmd_tx.try_send(Command::QuitConfirmed).unwrap();
        let run = tokio::spawn(h.actor.run());

        // The actor must stop on its own — `cmd_tx` stays alive, so this only
        // completes if the quit was honored (not via channel-close).
        tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("actor run loop did not stop after QuitConfirmed mid-stage")
            .unwrap();
        drop(cmd_tx);

        // The §5.3 durable row was persisted before the loop ended.
        let rows = store.list_history(None, 10, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session.status, SessionStatus::Cancelled);
    }

    #[tokio::test]
    async fn cancel_dictation_recording_releases_live_capture_session() {
        // § 5.7: cancelling the dictated-instruction sub-recording must release
        // the mic (drop the armed session) and stop the drain tick, exactly
        // like cancelling a normal recording — not leave the stream live for
        // the rest of the correction flow.
        let fake = Arc::new(FakeCapture::delivering(
            CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            vec![0.1; 8_000],
        ));
        let mut h = HarnessBuilder::new().audio_capture(fake).build().await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        h.send(Command::StartDictateInstructions).await;
        assert_eq!(h.phase(), Phase::CorrectingRecordingInstr);
        assert!(h.actor.capture.is_some());
        assert!(h.actor.capture.is_some());

        h.send(Command::Cancel).await;
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        // Mic released, drain tick disarmed, ring buffer cleared.
        assert!(h.actor.capture.is_none());
        assert!(h.actor.capture.is_none());
    }

    #[tokio::test]
    async fn cancel_during_instruction_transcription_stays_open_for_retry() {
        // §5.3 (Correcting::TranscribingCorrInstr cancel): a Cancel that trips
        // the instruction transcription must write a cancelled attempt AND keep
        // the correction window open (return to AwaitingInstructions), not Idle.
        let mut h = HarnessBuilder::new()
            .transcription(Arc::new(BlockingTranscriber))
            .build()
            .await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        h.send(Command::StartDictateInstructions).await;
        assert_eq!(h.phase(), Phase::CorrectingRecordingInstr);
        h.supply(800);
        // Pre-queue the Cancel so `await_stage` trips the blocking transcriber
        // while in CorrectingTranscribingInstr.
        h.queue(Command::Cancel);
        h.send(Command::StopDictateInstructions).await;

        // Window stays open with a retry affordance (NOT Idle).
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        // The CorrectionContext is retained (durable lifecycle).
        assert!(h.actor.correction.is_some());
        // Its open attempt was reset so a retry stamps fresh.
        assert!(h
            .actor
            .correction
            .as_ref()
            .unwrap()
            .attempt_started_at
            .is_none());
        // A cancelled correction_attempts row was written.
        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::Cancelled);
    }

    #[tokio::test]
    async fn failed_instruction_transcription_stays_open_with_retry() {
        // §5.3 (instruction transcription failure): a failing transcriber writes
        // a transcribe_failed attempt and the window stays open with a retry
        // affordance (AwaitingInstructions + CorrectionContext retained).
        let mut h = HarnessBuilder::new()
            .transcription(Arc::new(FakeTranscriber::failing("openai 500")))
            .build()
            .await;
        let sid = seed_ok_session(&h.store).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        h.send(Command::StartDictateInstructions).await;
        assert_eq!(h.phase(), Phase::CorrectingRecordingInstr);
        h.supply(800);
        h.send(Command::StopDictateInstructions).await;

        // Window stays open (NOT Idle) with the CorrectionContext retained.
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        assert!(h.actor.correction.is_some());
        assert!(h
            .actor
            .correction
            .as_ref()
            .unwrap()
            .attempt_started_at
            .is_none());
        // A transcribe_failed correction_attempts row was written.
        let attempts = h.store.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::TranscribeFailed);
        // The failure was surfaced to the UI.
        assert!(h
            .drain_events()
            .iter()
            .any(|e| matches!(e, UiEvent::Error { level, .. } if *level == ErrorLevel::Error)));
    }

    #[tokio::test]
    async fn correct_last_disabled_when_no_last_session() {
        let mut h = HarnessBuilder::new().build().await;
        // No last_session_id.
        h.send(Command::CorrectLast).await;
        // Stays Idle, notifies "no correctable session".
        assert_eq!(h.phase(), Phase::Idle);
        assert!(h
            .notifications()
            .iter()
            .any(|(_, m)| m.contains("no correctable session")));
    }

    #[tokio::test]
    async fn correct_last_disabled_for_transcribe_failed_session() {
        let mut h = HarnessBuilder::new().build().await;
        // Seed a transcribe_failed row and point last_session_id at it (which
        // normally wouldn't happen via the store, but tests the guard FR-G7.5.d).
        let sid = seed_status_session(&h.store, SessionStatus::TranscribeFailed, None, None).await;
        h.actor.state.last_session_id = Some(sid);
        h.send(Command::CorrectLast).await;
        assert_eq!(h.phase(), Phase::Idle);
        assert!(h
            .notifications()
            .iter()
            .any(|(_, m)| m.contains("cannot correct")));
    }

    #[tokio::test]
    async fn correction_degrades_without_snapshot_but_still_runs() {
        // Seed an ok session WITHOUT a config snapshot (legacy row, FR-G7.5.b).
        let mut h = HarnessBuilder::new()
            .cleanup(Arc::new(FakeCleanup::returning(Ok(
                "Degraded revision.".into()
            ))))
            .build()
            .await;
        let sid = seed_ok_session_no_snapshot(&h.store).await;
        h.actor.state.last_session_id = Some(sid);

        h.send(Command::CorrectLast).await;
        // Degrade warning surfaced, but the flow opens.
        assert_eq!(h.phase(), Phase::CorrectingAwaitingInstructions);
        assert!(h
            .drain_events()
            .iter()
            .any(|e| matches!(e, UiEvent::Error { level, message } if *level == ErrorLevel::Warn && message.contains("context"))));

        h.send(Command::SubmitCorrection {
            instructions: "fix".into(),
        })
        .await;
        let detail = h.store.session_detail(sid).await.unwrap().unwrap();
        assert_eq!(detail.corrections.len(), 1);
        assert_eq!(
            detail.corrections[0].revised_clean_text,
            "Degraded revision."
        );
    }

    // =====================================================================
    // Hotkey-ignore semantics during non-Idle states (§ 5.3 table)
    // =====================================================================

    #[tokio::test]
    async fn hotkeys_ignored_during_recording_with_notification() {
        let mut h = HarnessBuilder::new().build().await;
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Recording);
        // CorrectLast + OpenHistory are ignored during Recording.
        h.send(Command::CorrectLast).await;
        assert_eq!(h.phase(), Phase::Recording);
        h.send(Command::OpenHistory).await;
        assert_eq!(h.phase(), Phase::Recording);
        // A second StartRecording is also ignored.
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        assert_eq!(h.phase(), Phase::Recording);
        // "recording in progress" notification posted.
        assert!(h
            .notifications()
            .iter()
            .any(|(_, m)| m == "recording in progress"));
    }

    #[tokio::test]
    async fn open_history_ignored_when_busy_only() {
        let mut h = HarnessBuilder::new().build().await;
        // In Idle, OpenHistory is accepted (no notification).
        h.send(Command::OpenHistory).await;
        assert!(h.notifications().is_empty());
    }

    // =====================================================================
    // Shell-mode recording (FR-G11)
    // =====================================================================

    #[tokio::test]
    async fn shell_mode_recording_writes_shell_session() {
        let mut h = HarnessBuilder::new().build().await;
        h.send(Command::StartRecording(Mode::Shell)).await;
        assert_eq!(h.state().mode, Mode::Shell);
        h.supply(1000);
        h.send(Command::StopRecording).await;
        let sid = h.state().last_session_id.unwrap();
        let session = h.store.get_session(sid).await.unwrap().unwrap();
        assert_eq!(session.mode, SessionMode::Shell);
    }

    // =====================================================================
    // Serve (§ 9.1 via FR-G10): happy path + 409 conflict
    // =====================================================================

    #[tokio::test]
    async fn serve_transcribe_happy_path_returns_clean_text() {
        let mut h = HarnessBuilder::new().build().await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        h.send(Command::ServeTranscribe(ServeTranscribe {
            audio: vec![1, 2, 3, 4],
            audio_format: crate::audio::UploadFormat::wav(),
            project_path: None,
            context: None,
            reply: tx,
        }))
        .await;
        assert_eq!(h.phase(), Phase::Idle);
        let resp = rx.await.unwrap().unwrap();
        assert_eq!(resp.clean_text, "Hello, world.");
        assert_eq!(resp.raw_text, "hello world");
        assert_eq!(resp.status, ServeStatus::Ok);
        assert!(resp.session_id.unwrap() > 0);
        // Persisted with mode = serve.
        let session = h
            .store
            .get_session(resp.session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.mode, SessionMode::Serve);
    }

    #[tokio::test]
    async fn serve_transcribe_409_when_busy() {
        let mut h = HarnessBuilder::new().build().await;
        // Enter Recording so the actor is busy.
        h.send(Command::StartRecording(Mode::Clipboard)).await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        h.send(Command::ServeTranscribe(ServeTranscribe {
            audio: vec![1, 2, 3, 4],
            audio_format: crate::audio::UploadFormat::wav(),
            project_path: None,
            context: None,
            reply: tx,
        }))
        .await;
        // Still recording; the serve request was rejected with a conflict error
        // carrying the current state (FR-G10.2).
        assert_eq!(h.phase(), Phase::Recording);
        let err = rx.await.unwrap().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("already in progress"));
        assert!(msg.contains("recording"));
    }

    #[tokio::test]
    async fn serve_transcribe_context_drives_file_mode_cleanup() {
        // FR-G10.3 parity: a serve `context` switches cleanup to file mode. We
        // assert the persisted prompt inputs (which the backend re-derives the
        // same way) reflect the file-mode system prompt + <prior-output> block.
        let mut h = HarnessBuilder::new().build().await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        h.send(Command::ServeTranscribe(ServeTranscribe {
            audio: vec![1, 2, 3, 4],
            audio_format: crate::audio::UploadFormat::wav(),
            project_path: None,
            context: Some("# Doc\n\nEarlier paragraph.".to_string()),
            reply: tx,
        }))
        .await;
        let resp = rx.await.unwrap().unwrap();
        let session = h
            .store
            .get_session(resp.session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        let pi: crate::domain::prompt::PersistedPromptInputs =
            serde_json::from_str(session.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            pi.cleanup_system_prompt,
            crate::prompts::file_mode::FILE_MODE_CLEANUP_SYSTEM_PROMPT
        );
        assert!(pi.cleanup_prompt.contains(
            "Prior document content (continue from where this ends):\n<prior-output>\n# Doc\n\nEarlier paragraph.\n</prior-output>"
        ));
    }

    #[tokio::test]
    async fn serve_transcribe_without_context_stays_normal_cleanup() {
        // No `context` ⇒ the normal cleanup system prompt, no <prior-output>.
        let mut h = HarnessBuilder::new().build().await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        h.send(Command::ServeTranscribe(ServeTranscribe {
            audio: vec![1, 2, 3, 4],
            audio_format: crate::audio::UploadFormat::wav(),
            project_path: None,
            context: None,
            reply: tx,
        }))
        .await;
        let resp = rx.await.unwrap().unwrap();
        let session = h
            .store
            .get_session(resp.session_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        let pi: crate::domain::prompt::PersistedPromptInputs =
            serde_json::from_str(session.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            pi.cleanup_system_prompt,
            crate::prompts::CLEANUP_SYSTEM_PROMPT
        );
        assert!(!pi.cleanup_prompt.contains("<prior-output>"));
    }

    // =====================================================================
    // Active project persistence (§ 9.2)
    // =====================================================================

    #[tokio::test]
    async fn set_active_project_persists_and_emits_event() {
        let mut h = HarnessBuilder::new().build().await;
        h.send(Command::SetActiveProject(Some("proj-x".into())))
            .await;
        assert_eq!(h.state().active_project_id.as_deref(), Some("proj-x"));
        assert_eq!(
            h.store.last_active_project_id().await.unwrap().as_deref(),
            Some("proj-x")
        );
        assert!(h
            .drain_events()
            .iter()
            .any(|e| matches!(e, UiEvent::ActiveProjectChanged)));
        // Clearing it deletes the persisted value.
        h.send(Command::SetActiveProject(None)).await;
        assert!(h.state().active_project_id.is_none());
        assert!(h.store.last_active_project_id().await.unwrap().is_none());
    }

    // =====================================================================
    // Quit (§ 5.3 Quit column / FR-G9.4)
    // =====================================================================

    #[tokio::test]
    async fn quit_confirmed_from_idle_stops_actor() {
        let mut h = HarnessBuilder::new().build().await;
        let stop = h.send(Command::QuitConfirmed).await;
        assert!(stop, "QuitConfirmed must signal the run loop to stop");
        assert_eq!(h.phase(), Phase::Idle);
    }

    // ---- a scripted cleanup that returns a sequence of outcomes ----
    struct ScriptedCleanup {
        outcomes: Mutex<std::collections::VecDeque<Result<String>>>,
        priors: Mutex<Vec<Option<String>>>,
    }
    impl ScriptedCleanup {
        fn new(outcomes: Vec<Result<String>>) -> Self {
            ScriptedCleanup {
                outcomes: Mutex::new(outcomes.into_iter().collect()),
                priors: Mutex::new(Vec::new()),
            }
        }
    }
    #[async_trait::async_trait]
    impl CleanupBackend for ScriptedCleanup {
        async fn clean(
            &self,
            input: &PreparedCleanup,
            cancel: CancellationToken,
        ) -> Result<String> {
            self.priors
                .lock()
                .unwrap()
                .push(Some(input.user_prompt.clone()));
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            self.outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok("fallback".into()))
        }
    }

    // ---- seed helpers ----

    use crate::history::queries::NewSession;

    fn base_new_session(
        status: SessionStatus,
        raw: Option<&str>,
        clean: Option<&str>,
    ) -> NewSession {
        NewSession {
            created_at: 1000,
            project_id: None,
            status,
            raw_text: raw.map(str::to_string),
            clean_text: clean.map(str::to_string),
            duration_ms: 1000,
            transcription_model: "gpt-4o-transcribe".into(),
            cleanup_model: Some("claude-sonnet-4-5".into()),
            mode: SessionMode::Clipboard,
            cleanup_fallback: false,
            config_snapshot_json: serde_json::to_string(&snapshot_with_vocab()).ok(),
            prompt_inputs_json: None,
            error_message: None,
        }
    }

    async fn seed_ok_session(store: &HistoryStore) -> i64 {
        store
            .insert_session(base_new_session(
                SessionStatus::Ok,
                Some("original raw"),
                Some("Original clean."),
            ))
            .await
            .unwrap()
    }

    async fn seed_ok_session_with_vocab(store: &HistoryStore) -> i64 {
        let mut s = base_new_session(
            SessionStatus::Ok,
            Some("original raw"),
            Some("Original clean."),
        );
        // Persist prompt inputs carrying a vocabulary transcription prompt.
        let pi = crate::domain::prompt::PersistedPromptInputs {
            transcription_prompt: Some(
                "Accurately transcribe the spoken audio. Domain vocabulary: Shama, egui.".into(),
            ),
            cleanup_system_prompt: "sys".into(),
            cleanup_prompt: "clean".into(),
            config_snapshot_json: None,
            diagnostics: vec![],
        };
        s.prompt_inputs_json = serde_json::to_string(&pi).ok();
        store.insert_session(s).await.unwrap()
    }

    async fn seed_ok_session_no_snapshot(store: &HistoryStore) -> i64 {
        let mut s = base_new_session(
            SessionStatus::Ok,
            Some("original raw"),
            Some("Original clean."),
        );
        s.config_snapshot_json = None; // legacy row (FR-G7.5.b degrade)
        s.prompt_inputs_json = None;
        store.insert_session(s).await.unwrap()
    }

    async fn seed_status_session(
        store: &HistoryStore,
        status: SessionStatus,
        raw: Option<&str>,
        clean: Option<&str>,
    ) -> i64 {
        // transcribe_failed/cancelled won't bump last_session_id via the store,
        // so insert directly and return the rowid.
        store
            .insert_session(base_new_session(status, raw, clean))
            .await
            .unwrap()
    }
}
