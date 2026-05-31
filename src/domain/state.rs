//! The single source of truth for the app's recording/processing phase.
//!
//! Signatures pinned by `ARCHITECTURE.md` ("domain/state.rs"). The actor owns
//! one [`AppState`] and broadcasts it via `watch::Sender<AppState>`.

use super::ids::{Mode, ProjectId, SessionId};

/// The full phase state machine (spec § 5.3). The three `Correcting*` variants
/// expand the high-level "Correcting" state into its sub-states so the
/// indicator label mapping (FR-G3.2) and Cancel semantics (FR-G3.6) are exact.
#[derive(Clone, PartialEq, Debug)]
pub enum Phase {
    Idle,
    Recording,
    Transcribing,
    Cleaning,
    /// Correction window is open and interactive; the indicator pill is hidden
    /// here (FR-G3.2) because no work is in progress.
    CorrectingAwaitingInstructions,
    /// Dictating refinement instructions (nested sub-recording).
    CorrectingRecordingInstr,
    /// Transcribing the dictated refinement instructions.
    CorrectingTranscribingInstr,
    /// Re-running cleanup against the original raw transcript.
    CorrectingCleaning,
    /// A terminal-ish error display state; recoverable back to `Idle`.
    Error,
}

impl Phase {
    /// Indicator phase label per FR-G3.2. Returns `None` for phases where the
    /// indicator pill is not shown (`Idle`, `Error`, and
    /// `CorrectingAwaitingInstructions`).
    pub fn indicator_label(&self) -> Option<&'static str> {
        match self {
            Phase::Recording => Some("Recording"),
            Phase::Transcribing => Some("Transcribing"),
            Phase::Cleaning => Some("Cleaning"),
            Phase::CorrectingRecordingInstr
            | Phase::CorrectingTranscribingInstr
            | Phase::CorrectingCleaning => Some("Refining"),
            Phase::Idle | Phase::Error | Phase::CorrectingAwaitingInstructions => None,
        }
    }

    /// Whether any audio pipeline / processing job is in progress. While this
    /// is true the actor rejects hotkey-driven state changes (FR-G2.4) and the
    /// HTTP server returns `409 Conflict` (FR-G10.2).
    pub fn is_busy(&self) -> bool {
        !matches!(
            self,
            Phase::Idle | Phase::Error | Phase::CorrectingAwaitingInstructions
        )
    }

    /// Whether a user-visible Cancel control is offered in this phase
    /// (FR-G3.6 / FR-G9.1).
    pub fn cancel_available(&self) -> bool {
        matches!(
            self,
            Phase::Recording
                | Phase::Transcribing
                | Phase::Cleaning
                | Phase::CorrectingRecordingInstr
                | Phase::CorrectingTranscribingInstr
                | Phase::CorrectingCleaning
        )
    }
}

/// Coarse app health used to drive the tray badge and Fix-dependencies surface.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Health {
    Ok,
    Degraded,
    Conflict,
    Setup,
}

/// Latest-value snapshot of app state published to all viewports.
#[derive(Clone, Debug)]
pub struct AppState {
    pub phase: Phase,
    pub active_project_id: Option<ProjectId>,
    pub active_project_name: Option<String>,
    pub last_session_id: Option<SessionId>,
    /// Current pipeline mode.
    pub mode: Mode,
    pub elapsed_ms: u64,
    pub cancel_available: bool,
    pub health: Health,
}

impl Default for AppState {
    fn default() -> Self {
        AppState {
            phase: Phase::Idle,
            active_project_id: None,
            active_project_name: None,
            last_session_id: None,
            mode: Mode::Clipboard,
            elapsed_ms: 0,
            cancel_available: false,
            health: Health::Ok,
        }
    }
}

impl AppState {
    /// Transition into a new phase, keeping `cancel_available` consistent with
    /// the phase per FR-G3.6. Returns `self` for chaining in tests.
    pub fn with_phase(mut self, phase: Phase) -> Self {
        self.cancel_available = phase.cancel_available();
        if phase == Phase::Idle {
            self.elapsed_ms = 0;
        }
        self.phase = phase;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indicator_label_matches_frg3_2() {
        assert_eq!(Phase::Recording.indicator_label(), Some("Recording"));
        assert_eq!(Phase::Transcribing.indicator_label(), Some("Transcribing"));
        assert_eq!(Phase::Cleaning.indicator_label(), Some("Cleaning"));
        assert_eq!(
            Phase::CorrectingRecordingInstr.indicator_label(),
            Some("Refining")
        );
        assert_eq!(
            Phase::CorrectingTranscribingInstr.indicator_label(),
            Some("Refining")
        );
        assert_eq!(Phase::CorrectingCleaning.indicator_label(), Some("Refining"));
    }

    #[test]
    fn pill_hidden_in_awaiting_instructions_and_idle() {
        // FR-G3.2: not shown during AwaitingInstructions.
        assert_eq!(
            Phase::CorrectingAwaitingInstructions.indicator_label(),
            None
        );
        assert_eq!(Phase::Idle.indicator_label(), None);
        assert_eq!(Phase::Error.indicator_label(), None);
    }

    #[test]
    fn busy_excludes_idle_error_and_awaiting() {
        assert!(!Phase::Idle.is_busy());
        assert!(!Phase::Error.is_busy());
        assert!(!Phase::CorrectingAwaitingInstructions.is_busy());
        assert!(Phase::Recording.is_busy());
        assert!(Phase::CorrectingCleaning.is_busy());
    }

    #[test]
    fn cancel_available_tracks_phase() {
        let s = AppState::default().with_phase(Phase::Recording);
        assert!(s.cancel_available);
        let s = s.with_phase(Phase::Idle);
        assert!(!s.cancel_available);
        assert_eq!(s.elapsed_ms, 0);
        // AwaitingInstructions is interactive: no Cancel control.
        let s = AppState::default().with_phase(Phase::CorrectingAwaitingInstructions);
        assert!(!s.cancel_available);
    }
}
