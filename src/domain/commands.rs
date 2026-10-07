//! Commands accepted by the state actor (the only way to drive state changes).
//!
//! Shape pinned by `ARCHITECTURE.md` ("commands.rs"). UI viewports, hotkeys, the
//! tray, and the HTTP server all funnel through this single enum (spec § 5.6),
//! making the actor the single source of truth.

use tokio::sync::oneshot;

use super::ids::{Mode, ProjectId};
use crate::audio::UploadFormat;
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("recording or transcription already in progress")]
    Busy(super::state::Phase),
    #[error("{0}")]
    Transcription(String),
    #[error("{0}")]
    Unavailable(String),
}
pub type ServeResult = std::result::Result<ServeTranscribeResponse, ServeError>;

/// The `200 application/json` body returned by `POST /transcribe` (FR-G10.3).
/// Intentionally omits the legacy TS `text` field.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ServeTranscribeResponse {
    pub raw_text: String,
    pub clean_text: String,
    /// `"ok"` or `"cleanup_fallback"`.
    pub status: ServeStatus,
    pub session_id: Option<i64>,
}

/// Success status reported on the serve happy path (FR-G10.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ServeStatus {
    Ok,
    CleanupFallback,
}

/// Payload for a server-initiated transcription request (FR-G10).
///
/// The oneshot returns produced text with an optional durable session id, or a
/// typed failure. The server maps that result to the HTTP contract.
#[derive(Debug)]
pub struct ServeTranscribe {
    /// The payload from the multipart `audio` field.
    pub audio: Vec<u8>,
    /// Canonical filename/MIME derived from the uploaded filename/content type.
    pub audio_format: UploadFormat,
    /// Optional `projectPath` form field (FR-G10.6). When set and unregistered,
    /// a one-off snapshot is built and the registry is not mutated.
    pub project_path: Option<String>,
    /// Optional `context` form field (FR-G10.3 TS-`serve` parity): caller-supplied
    /// prior document content. `Some(non-empty)` switches the cleanup step to
    /// **file mode** (continue from the prior content). `None` when absent or
    /// blank — the handler normalizes whitespace-only values to `None` while
    /// preserving the original (untrimmed) text, matching the TS server.
    pub context: Option<String>,
    /// Reply channel for the pipeline result.
    pub reply: oneshot::Sender<ServeResult>,
}

/// All commands the actor accepts.
#[derive(Debug)]
pub enum Command {
    RecordToggle(Mode),
    DeleteSession(i64),
    ClearHistory,
    CatalogChanged(Vec<String>),
    DependencyReadiness {
        has_api_key: bool,
        degraded: bool,
    },
    HotkeyReadiness {
        available: bool,
        conflicts: bool,
    },
    /// Start a recording in the given mode (clipboard/shell/serve).
    StartRecording(Mode),
    /// Stop-and-process the current normal recording (record hotkey / Stop).
    StopRecording,
    /// Cancel the current job; semantics are state-specific (FR-G3.6/FR-G9.2).
    Cancel,

    /// Set (or clear with `None`) the active project (FR-G4.5).
    SetActiveProject(Option<ProjectId>),

    /// Open the history viewer (FR-G6.2).
    OpenHistory,
    /// Open the correction window for the persisted `last_session_id` (FR-G7.1).
    CorrectLast,

    /// Submit typed/dictated refinement instructions and re-run cleanup
    /// (FR-G7.6).
    SubmitCorrection {
        instructions: String,
    },
    /// Begin dictating refinement instructions (nested sub-recording, FR-G7.5).
    StartDictateInstructions,
    /// Stop the instruction sub-recording and transcribe it (FR-G7.5).
    StopDictateInstructions,

    /// Confirmed quit (user accepted the discard/cancel-in-flight prompt).
    QuitConfirmed,

    /// HTTP-server transcription request (FR-G10).
    ServeTranscribe(ServeTranscribe),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_transcribe_reply_channel_works() {
        let (tx, rx) = oneshot::channel();
        let cmd = Command::ServeTranscribe(ServeTranscribe {
            audio: vec![1, 2, 3],
            audio_format: UploadFormat::wav(),
            project_path: None,
            context: None,
            reply: tx,
        });
        // Drive the reply from the "actor" side.
        if let Command::ServeTranscribe(st) = cmd {
            assert_eq!(st.audio, vec![1, 2, 3]);
            assert_eq!(st.audio_format, UploadFormat::wav());
            st.reply
                .send(Ok(ServeTranscribeResponse {
                    raw_text: "r".into(),
                    clean_text: "c".into(),
                    status: ServeStatus::Ok,
                    session_id: Some(1),
                }))
                .unwrap();
        } else {
            panic!("wrong variant");
        }
        let got = rx.blocking_recv().unwrap().unwrap();
        assert_eq!(got.clean_text, "c");
        assert_eq!(got.status, ServeStatus::Ok);
    }
}
