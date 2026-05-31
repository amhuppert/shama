//! In-flight job descriptors carried through the pipeline by the actor.
//!
//! Signatures pinned by `ARCHITECTURE.md` ("domain/job.rs"). These bundle the
//! per-job identity, cancellation token, and resolved inputs so a pipeline
//! stage has everything it needs without re-resolving config.

use tokio_util::sync::CancellationToken;

use super::ids::{JobId, Mode, ProjectId, SessionId};
use super::prompt::PersistedPromptInputs;
use super::snapshot::RecordingConfigSnapshot;

/// A normal (clipboard / shell / serve) recording job, from capture through
/// transcription and cleanup.
#[derive(Clone, Debug)]
pub struct RecordingJob {
    pub id: JobId,
    pub mode: Mode,
    /// Active project at job start, if any (FR-G4.7 allows `None`).
    pub project_id: Option<ProjectId>,
    /// The by-value config snapshot driving prompts (§ 4.0.4).
    pub config_snapshot: RecordingConfigSnapshot,
    /// Cancellation token; the indicator Cancel control and supervisor trip it.
    pub cancel: CancellationToken,
}

impl RecordingJob {
    /// Construct a recording job with a fresh cancellation token.
    pub fn new(mode: Mode, project_id: Option<ProjectId>, snapshot: RecordingConfigSnapshot) -> Self {
        RecordingJob {
            id: JobId::new(),
            mode,
            project_id,
            config_snapshot: snapshot,
            cancel: CancellationToken::new(),
        }
    }
}

/// A correction job (FR-G7): re-runs cleanup against the original raw transcript
/// with refinement instructions. The transcription endpoint is not called for
/// the original audio (FR-G7.4); it is only called to transcribe dictated
/// instructions.
#[derive(Clone, Debug)]
pub struct CorrectionJob {
    pub id: JobId,
    /// Base session being corrected (the global `last_session_id`, FR-G7.3).
    pub session_id: SessionId,
    /// Original session's raw transcript (cleanup re-runs against this).
    pub raw_transcript: String,
    /// Latest revision text shown for reference / used as `prior_clean`.
    pub prior_clean: String,
    /// Config snapshot loaded from the original session (FR-G7.4 / FR-G7.5.c).
    pub config_snapshot: RecordingConfigSnapshot,
    /// Original session's persisted prompt inputs, when available
    /// (FR-G7.5.a/b). `None` triggers explicit degrade paths.
    pub prompt_inputs: Option<PersistedPromptInputs>,
    pub cancel: CancellationToken,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_job_gets_unique_id_and_live_token() {
        let a = RecordingJob::new(Mode::Clipboard, None, RecordingConfigSnapshot::default());
        let b = RecordingJob::new(Mode::Shell, Some("p".into()), RecordingConfigSnapshot::default());
        assert_ne!(a.id, b.id);
        assert!(!a.cancel.is_cancelled());
        a.cancel.cancel();
        assert!(a.cancel.is_cancelled());
        // Tokens are independent per job.
        assert!(!b.cancel.is_cancelled());
    }
}
