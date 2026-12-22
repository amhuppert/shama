//! Commands accepted by the state actor (the only way to drive state changes).
//!
//! Shape pinned by `ARCHITECTURE.md` ("commands.rs"). UI viewports, hotkeys, the
//! tray all funnel through this single enum (spec § 5.6), making the actor the
//! single source of truth. HTTP dictation runs beside the actor, not through it
//! (see [`crate::dictation`]).

use super::ids::{Mode, ProjectId};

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
    /// Start a recording in the given mode (clipboard/shell).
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
}
