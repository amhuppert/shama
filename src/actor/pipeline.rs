//! Pipeline composition for the state actor: prompt assembly from a snapshot,
//! cleanup-outcome → durable-row mapping, indicator-state derivation, and the
//! correction-eligibility/degrade logic (spec § 9.1, § 9.4, § 5.3 "Durable
//! attempt lifecycle").
//!
//! Everything here is **pure** (no I/O, no `await`): it turns a
//! [`RecordingConfigSnapshot`] + a backend [`CleanupOutcome`] into the exact
//! [`NewSession`] / [`NewCorrection`] / [`NewCorrectionAttempt`] rows the store
//! persists, and into the [`IndicatorState`] the overlay renders. Keeping it
//! pure is what lets the actor's §16.1 traces assert byte-exact persistence and
//! prompt reuse without a live backend.
//!
//! The async orchestration (calling the backends, racing cancellation, writing
//! rows) lives in [`super::StateActor`]; this module is the decision table it
//! consults so the rules are unit-testable in isolation.

use crate::backends::CleanupOutcome;
use crate::config::Settings;
use crate::domain::ids::Mode;
use crate::domain::prompt::PersistedPromptInputs;
use crate::domain::snapshot::{RecordingConfigSnapshot, ResolvedFileSnapshot};
use crate::domain::state::Phase;
use crate::history::models::{
    AttemptSource, AttemptStatus, CorrectionSource, SessionMode, SessionStatus,
};
use crate::history::queries::{NewCorrection, NewCorrectionAttempt, NewSession};
use crate::platform::IndicatorState;
use crate::prompts::correction::{build_correction_prompt, CorrectionPromptInputs};
use crate::prompts::file_mode::{
    build_file_mode_cleanup_prompt, FileModeCleanupPromptInputs, FILE_MODE_CLEANUP_SYSTEM_PROMPT,
};
use crate::prompts::{
    build_cleanup_prompt, build_transcription_prompt, cap_transcription_prompt, CleanupPromptInputs,
    CLEANUP_SYSTEM_PROMPT,
};
use crate::prompts::correction::CORRECTION_SYSTEM_PROMPT;

/// The transcription model id persisted on every session (FR-G5.2). Mirrors
/// [`crate::backends::openai::MODEL`]; duplicated here as a `&str` so the pure
/// layer does not pull in the reqwest-backed backend module.
pub const TRANSCRIPTION_MODEL: &str = "gpt-4o-transcribe";

/// Which file-set of a [`RecordingConfigSnapshot`] a pipeline pass reads.
///
/// Normal/serve recordings use the clipboard file set; shell-mode recordings use
/// the `shell_*` set (FR-G11.1). Selecting via this enum (rather than passing
/// six slices around) keeps the mode → file-set mapping in one place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptSet {
    /// `context_files` / `vocabulary_files` / `instructions_files` + `claude_model`.
    Clipboard,
    /// `shell_*` files + `shell_claude_model` (FR-G11.1).
    Shell,
}

impl PromptSet {
    /// The prompt set a [`Mode`] selects. `Serve` reuses the clipboard set
    /// (FR-G10.9: serve produces clipboard-pipeline output only).
    pub fn for_mode(mode: Mode) -> Self {
        match mode {
            Mode::Clipboard | Mode::Serve => PromptSet::Clipboard,
            Mode::Shell => PromptSet::Shell,
        }
    }

    fn context_files(self, snap: &RecordingConfigSnapshot) -> &[ResolvedFileSnapshot] {
        match self {
            PromptSet::Clipboard => &snap.context_files,
            PromptSet::Shell => &snap.shell_context_files,
        }
    }
    fn vocabulary_files(self, snap: &RecordingConfigSnapshot) -> &[ResolvedFileSnapshot] {
        match self {
            PromptSet::Clipboard => &snap.vocabulary_files,
            PromptSet::Shell => &snap.shell_vocabulary_files,
        }
    }
    fn instructions_files(self, snap: &RecordingConfigSnapshot) -> &[ResolvedFileSnapshot] {
        match self {
            PromptSet::Clipboard => &snap.instructions_files,
            PromptSet::Shell => &snap.shell_instructions_files,
        }
    }
    fn claude_model(self, snap: &RecordingConfigSnapshot) -> Option<&str> {
        match self {
            PromptSet::Clipboard => snap.claude_model.as_deref(),
            PromptSet::Shell => snap.shell_claude_model.as_deref(),
        }
    }
}

/// The fully-assembled prompt set for one recording, derived from the snapshot
/// once at job construction so transcription and cleanup share identical inputs
/// and the exact strings are persisted for reproducible corrections (FR-G7.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembledPrompts {
    /// Capped vocabulary prompt for OpenAI, or `None` when no terms resolved
    /// (the FR-G7.5.a degrade signal — `None` means "no vocabulary").
    pub transcription_prompt: Option<String>,
    /// Claude `--system-prompt` body (the verbatim cleanup system prompt).
    pub cleanup_system_prompt: String,
    /// The cleanup `-p` body assembled from the snapshot's file sections.
    pub cleanup_prompt: String,
    /// Resolved Claude model for `--model`, if configured.
    pub claude_model: Option<String>,
    /// Diagnostics accumulated during assembly (e.g. transcription cap notes).
    pub diagnostics: Vec<String>,
}

impl AssembledPrompts {
    /// Build the persisted-prompt-inputs record stored in
    /// `sessions.prompt_inputs_json` (spec § 6 / § 7).
    pub fn to_persisted(
        &self,
        snapshot: &RecordingConfigSnapshot,
        extra_diagnostics: &[String],
    ) -> PersistedPromptInputs {
        let mut diagnostics = self.diagnostics.clone();
        diagnostics.extend_from_slice(extra_diagnostics);
        PersistedPromptInputs {
            transcription_prompt: self.transcription_prompt.clone(),
            cleanup_system_prompt: self.cleanup_system_prompt.clone(),
            cleanup_prompt: self.cleanup_prompt.clone(),
            config_snapshot_json: serde_json::to_value(snapshot).ok(),
            diagnostics,
        }
    }
}

/// Assemble the transcription + cleanup prompts for a **normal** recording from
/// its snapshot (spec § 9.1 step 5). `raw_transcript` is the OpenAI output that
/// the cleanup `-p` body wraps; for the *transcription* prompt it is unused
/// (vocabulary only), so callers building the transcription prompt before
/// transcription pass an empty `raw_transcript` and re-assemble cleanup after.
///
/// `transcription_cap_bytes` is the FR-G5.12 hard cap applied to the vocabulary
/// prompt; the returned `diagnostics` carry the truncation note when it fires.
///
/// `prior_output` is `Some(non-empty)` only for a `serve` request carrying a
/// `context` form field (FR-G10.3): it switches the cleanup system + user prompt
/// to **file mode** so the persisted row matches what the backend actually sends
/// to Claude. `None` for every other flow (file mode is otherwise deferred).
pub fn assemble_normal_prompts(
    snapshot: &RecordingConfigSnapshot,
    set: PromptSet,
    raw_transcript: &str,
    transcription_cap_bytes: usize,
    prior_output: Option<&str>,
) -> AssembledPrompts {
    let mut diagnostics = Vec::new();

    let raw_vocab_prompt = build_transcription_prompt(set.vocabulary_files(snapshot));
    let capped = cap_transcription_prompt(raw_vocab_prompt, transcription_cap_bytes);
    if let Some(d) = capped.diagnostic {
        diagnostics.push(d);
    }
    // `None` ⇔ no vocabulary terms resolved (FR-G7.5.a degrade signal). The
    // base sentence alone is the "no domain vocabulary" prompt; we still send it
    // to OpenAI but persist `None` so a later correction knows there were no
    // terms. We detect "no terms" by comparing against the base sentence.
    let transcription_prompt = if capped.prompt == crate::prompts::TRANSCRIPTION_BASE {
        None
    } else {
        Some(capped.prompt)
    };

    // File mode (serve `context`) selects a distinct system + user prompt; the
    // normal clipboard/shell path is unchanged. Mirrors the backend's
    // `ClaudeCliCleanup::assemble` selection so the persisted row is truthful.
    let (cleanup_system_prompt, cleanup_prompt) = match prior_output.filter(|p| !p.is_empty()) {
        Some(prior) => (
            FILE_MODE_CLEANUP_SYSTEM_PROMPT.to_string(),
            build_file_mode_cleanup_prompt(&FileModeCleanupPromptInputs {
                context_files: set.context_files(snapshot),
                vocabulary_files: set.vocabulary_files(snapshot),
                instructions_files: set.instructions_files(snapshot),
                transcription: raw_transcript,
                prior_output: prior,
            }),
        ),
        None => (
            CLEANUP_SYSTEM_PROMPT.to_string(),
            build_cleanup_prompt(&CleanupPromptInputs {
                context_files: set.context_files(snapshot),
                vocabulary_files: set.vocabulary_files(snapshot),
                instructions_files: set.instructions_files(snapshot),
                transcription: raw_transcript,
            }),
        ),
    };

    AssembledPrompts {
        transcription_prompt,
        cleanup_system_prompt,
        cleanup_prompt,
        claude_model: set.claude_model(snapshot).map(str::to_owned),
        diagnostics,
    }
}

/// Assemble the cleanup prompt for a **correction** pass (spec § 9.4 step 6).
/// Uses the *original* session's snapshot + the correction system prompt, and
/// embeds the prior clean text + refinement instructions (FR-G7.2.a/FR-G7.4).
pub fn assemble_correction_prompts(
    snapshot: &RecordingConfigSnapshot,
    set: PromptSet,
    raw_transcript: &str,
    prior_clean: &str,
    refinement_instructions: &str,
) -> AssembledPrompts {
    let cleanup_prompt = build_correction_prompt(&CorrectionPromptInputs {
        context_files: set.context_files(snapshot),
        vocabulary_files: set.vocabulary_files(snapshot),
        instructions_files: set.instructions_files(snapshot),
        raw_transcript,
        prior_clean,
        refinement_instructions,
    });
    AssembledPrompts {
        transcription_prompt: None,
        cleanup_system_prompt: CORRECTION_SYSTEM_PROMPT.to_string(),
        cleanup_prompt,
        claude_model: set.claude_model(snapshot).map(str::to_owned),
        diagnostics: Vec::new(),
    }
}

/// Build the `NewSession` row for a **successful or fallback** normal recording
/// from the cleanup outcome (spec § 9.1 step 7, § 5.3 durable lifecycle).
///
/// - [`CleanupOutcome::Ok`] → `status = 'ok'`, `clean_text = <cleaned>`.
/// - [`CleanupOutcome::Fallback`] → `status = 'cleanup_fallback'`,
///   `clean_text = raw_text`, `cleanup_fallback = 1`, error persisted.
/// - [`CleanupOutcome::Failed`] is *not valid for a normal recording* (the
///   backend returns `Fallback` there); it is mapped defensively to a fallback
///   row carrying the error so the actor never loses raw text.
// A `sessions` row has many columns by schema (§ 7); a builder taking them all
// is clearer than a partially-defaulted struct that could silently drop a field.
#[allow(clippy::too_many_arguments)]
pub fn session_from_cleanup(
    created_at: i64,
    project_id: Option<String>,
    mode: Mode,
    raw_text: String,
    duration_ms: i64,
    outcome: &CleanupOutcome,
    prompts: &AssembledPrompts,
    snapshot: &RecordingConfigSnapshot,
    extra_diagnostics: &[String],
) -> NewSession {
    let prompt_inputs = prompts.to_persisted(snapshot, extra_diagnostics);
    let (status, clean_text, cleanup_fallback, error_message) = match outcome {
        CleanupOutcome::Ok { text } => {
            (SessionStatus::Ok, Some(text.clone()), false, None)
        }
        CleanupOutcome::Fallback { text: _, error } => (
            SessionStatus::CleanupFallback,
            Some(raw_text.clone()),
            true,
            Some(error.clone()),
        ),
        CleanupOutcome::Failed { error } => (
            // Defensive: normal recordings never lose raw text (§ 5.3).
            SessionStatus::CleanupFallback,
            Some(raw_text.clone()),
            true,
            Some(error.clone()),
        ),
    };

    NewSession {
        created_at,
        project_id,
        status,
        raw_text: Some(raw_text),
        clean_text,
        duration_ms,
        transcription_model: TRANSCRIPTION_MODEL.to_string(),
        cleanup_model: prompts.claude_model.clone(),
        mode: SessionMode::from(mode),
        cleanup_fallback,
        config_snapshot_json: serde_json::to_string(snapshot).ok(),
        prompt_inputs_json: serde_json::to_string(&prompt_inputs).ok(),
        error_message,
    }
}

/// Build a diagnostic `NewSession` row for a recording that **failed
/// transcription or was cancelled** before usable clean text existed
/// (spec § 9.1 step 8, § 5.3). `last_session_id` is *not* bumped for these
/// statuses (the store enforces that via `SessionStatus::is_correctable`).
///
/// `raw_text` may be `Some` for a cancellation that captured a partial
/// transcript, but a `transcribe_failed` row is never correctable (FR-G7.5.d).
#[allow(clippy::too_many_arguments)]
pub fn diagnostic_session(
    created_at: i64,
    project_id: Option<String>,
    mode: Mode,
    status: SessionStatus,
    raw_text: Option<String>,
    duration_ms: i64,
    error_message: Option<String>,
    snapshot: &RecordingConfigSnapshot,
) -> NewSession {
    debug_assert!(
        matches!(status, SessionStatus::TranscribeFailed | SessionStatus::Cancelled),
        "diagnostic_session is only for transcribe_failed / cancelled"
    );
    NewSession {
        created_at,
        project_id,
        status,
        raw_text,
        clean_text: None,
        duration_ms,
        transcription_model: TRANSCRIPTION_MODEL.to_string(),
        cleanup_model: None,
        mode: SessionMode::from(mode),
        cleanup_fallback: false,
        config_snapshot_json: serde_json::to_string(snapshot).ok(),
        prompt_inputs_json: None,
        error_message,
    }
}

/// The terminal record produced by a **correction** attempt (spec § 9.4 steps
/// 7–8, § 5.3 durable lifecycle). A successful pass carries both the durable
/// `correction_attempts` row (`status = ok`) and the `corrections` revision;
/// every other outcome carries only the diagnostic attempt row and never
/// mutates the base session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorrectionWrite {
    pub attempt: NewCorrectionAttempt,
    /// `Some` only when the attempt succeeded (`AttemptStatus::Ok`).
    pub revision: Option<NewCorrection>,
}

/// Map a correction-cleanup [`CleanupOutcome`] to the durable rows
/// (spec § 9.4 / § 5.3). The correction source ([`AttemptSource::Typed`] /
/// [`AttemptSource::Dictated`]) is decided by whether the instructions were
/// dictated; an aborted dictation uses [`AttemptSource::DictatedAborted`] via
/// [`cancelled_correction_attempt`] instead.
///
/// - [`CleanupOutcome::Ok`] → attempt `ok` + a `corrections` revision; clipboard
///   is updated by the caller.
/// - [`CleanupOutcome::Failed`] (and the defensive `Fallback`) → attempt
///   `cleanup_failed`, **no** revision, clipboard/last_session_id/latest revision
///   untouched (FR-G7.6).
pub fn correction_from_cleanup(
    session_id: i64,
    started_at: i64,
    created_at: i64,
    instructions: String,
    source: AttemptSource,
    outcome: &CleanupOutcome,
    cleanup_model: Option<String>,
) -> CorrectionWrite {
    match outcome {
        CleanupOutcome::Ok { text } => {
            let correction_source = match source {
                AttemptSource::Dictated | AttemptSource::DictatedAborted => CorrectionSource::Dictated,
                AttemptSource::Typed => CorrectionSource::Typed,
            };
            CorrectionWrite {
                attempt: NewCorrectionAttempt {
                    session_id,
                    started_at,
                    status: AttemptStatus::Ok,
                    instructions_source: source,
                    instructions: Some(instructions.clone()),
                    error_message: None,
                },
                revision: Some(NewCorrection {
                    session_id,
                    correction_attempt_id: 0, // assigned in the store txn
                    created_at,
                    instructions,
                    instructions_source: correction_source,
                    revised_clean_text: text.clone(),
                    cleanup_model,
                }),
            }
        }
        CleanupOutcome::Failed { error } | CleanupOutcome::Fallback { error, .. } => CorrectionWrite {
            attempt: NewCorrectionAttempt {
                session_id,
                started_at,
                status: AttemptStatus::CleanupFailed,
                instructions_source: source,
                instructions: Some(instructions),
                error_message: Some(error.clone()),
            },
            revision: None,
        },
    }
}

/// A cancelled-correction attempt row (spec § 5.3 / FR-G7.8): written when a
/// dictated-instruction recording, instruction transcription, or correction
/// cleanup is cancelled *after* the attempt started. Never mutates the base
/// session. `source` is [`AttemptSource::DictatedAborted`] when a dictation was
/// in flight, else the source of the in-flight instructions.
pub fn cancelled_correction_attempt(
    session_id: i64,
    started_at: i64,
    source: AttemptSource,
    instructions: Option<String>,
) -> NewCorrectionAttempt {
    NewCorrectionAttempt {
        session_id,
        started_at,
        status: AttemptStatus::Cancelled,
        instructions_source: source,
        instructions,
        error_message: Some("cancelled".to_string()),
    }
}

/// A transcribe-failed correction attempt row (spec § 5.3): the dictated
/// instruction transcription failed. No revision; base session untouched.
pub fn transcribe_failed_correction_attempt(
    session_id: i64,
    started_at: i64,
    error: String,
) -> NewCorrectionAttempt {
    NewCorrectionAttempt {
        session_id,
        started_at,
        status: AttemptStatus::TranscribeFailed,
        instructions_source: AttemptSource::DictatedAborted,
        instructions: None,
        error_message: Some(error),
    }
}

/// Why a session cannot be corrected (FR-G7.5.b/d). Returned by
/// [`evaluate_correctability`] so the actor can emit the right warning and
/// either disable or degrade the correction flow.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Correctability {
    /// Correctable with full original context (snapshot + prompt inputs present).
    Full,
    /// Correctable, but the original snapshot/prompt-inputs were not retained;
    /// run with no project context after warning the user (FR-G7.5.b).
    DegradedNoContext,
    /// Not correctable: missing raw text, non-correctable status, or no latest
    /// clean text (FR-G7.5.b/d).
    Disabled { reason: String },
}

/// Decide whether a session can be corrected and at what fidelity (FR-G7.5.b/d).
///
/// - `status` must be `ok` / `cleanup_fallback` (FR-G7.5.d).
/// - `raw_text` must be present (FR-G7.5.b: absent raw ⇒ disabled).
/// - `latest_clean` must be present (FR-G7.5.d: a latest clean text is required).
/// - When `has_snapshot` is false the flow degrades to no-context (FR-G7.5.b).
pub fn evaluate_correctability(
    status: SessionStatus,
    raw_text: Option<&str>,
    latest_clean: Option<&str>,
    has_snapshot: bool,
) -> Correctability {
    if !status.is_correctable() {
        return Correctability::Disabled {
            reason: format!(
                "session status '{}' is not correctable (FR-G7.5.d)",
                status.as_str()
            ),
        };
    }
    if raw_text.map(str::is_empty).unwrap_or(true) {
        return Correctability::Disabled {
            reason: "original raw transcription is missing (FR-G7.5.b)".to_string(),
        };
    }
    if latest_clean.map(str::is_empty).unwrap_or(true) {
        return Correctability::Disabled {
            reason: "session has no latest clean text (FR-G7.5.d)".to_string(),
        };
    }
    if has_snapshot {
        Correctability::Full
    } else {
        Correctability::DegradedNoContext
    }
}

/// Format elapsed milliseconds as `mm:ss` for the indicator (FR-G3.2).
pub fn format_elapsed(elapsed_ms: u64) -> String {
    let total_secs = elapsed_ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Derive the [`IndicatorState`] pushed to the overlay for a phase (FR-G3.2 /
/// FR-G3.6 / FR-G11.2). Returns `None` for phases where the pill is hidden
/// (`Idle`, `Error`, `Correcting::AwaitingInstructions`).
pub fn indicator_state(
    phase: &Phase,
    elapsed_ms: u64,
    project_name: Option<&str>,
    mode: Mode,
    cancel_available: bool,
) -> Option<IndicatorState> {
    let phase_label = phase.indicator_label()?;
    Some(IndicatorState {
        phase_label: phase_label.to_string(),
        elapsed: format_elapsed(elapsed_ms),
        project_name: project_name.unwrap_or("").to_string(),
        shell_badge: mode == Mode::Shell,
        cancel_available,
    })
}

/// The notification message for a hotkey that is ignored in the current phase
/// (spec § 5.3 hotkey table, FR-G2.3/2.4/2.5). `None` means the hotkey is *not*
/// ignored in this phase (the actor acts on it instead).
pub fn ignored_hotkey_message(phase: &Phase) -> Option<&'static str> {
    match phase {
        Phase::Recording => Some("recording in progress"),
        Phase::Transcribing | Phase::Cleaning => Some("still processing"),
        Phase::CorrectingAwaitingInstructions => Some("correction in progress"),
        Phase::CorrectingRecordingInstr => Some("refinement recording in progress"),
        Phase::CorrectingTranscribingInstr | Phase::CorrectingCleaning => Some("still processing"),
        Phase::Idle | Phase::Error => None,
    }
}

/// Resolve the effective in-memory WAV spill threshold (§ 5.7).
pub fn in_memory_threshold(settings: &Settings) -> usize {
    settings.recording.in_memory_threshold_bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::snapshot::FileSource;

    fn snap_with_vocab(terms: &str) -> RecordingConfigSnapshot {
        RecordingConfigSnapshot {
            vocabulary_files: vec![ResolvedFileSnapshot {
                path: "/v.txt".into(),
                source: FileSource::Local,
                contents: Some(terms.into()),
                content_truncated: false,
            }],
            claude_model: Some("claude-sonnet-4-5".into()),
            max_duration_ms: 300_000,
            beep_enabled: true,
            notification_enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn prompt_set_maps_modes() {
        assert_eq!(PromptSet::for_mode(Mode::Clipboard), PromptSet::Clipboard);
        assert_eq!(PromptSet::for_mode(Mode::Serve), PromptSet::Clipboard);
        assert_eq!(PromptSet::for_mode(Mode::Shell), PromptSet::Shell);
    }

    #[test]
    fn assemble_normal_prompts_carries_vocab_and_model() {
        let snap = snap_with_vocab("egui\nShama");
        let p = assemble_normal_prompts(&snap, PromptSet::Clipboard, "hello world", 8 * 1024, None);
        assert_eq!(
            p.transcription_prompt.as_deref(),
            Some("Accurately transcribe the spoken audio. Domain vocabulary: egui, Shama.")
        );
        assert_eq!(p.claude_model.as_deref(), Some("claude-sonnet-4-5"));
        assert!(p.cleanup_system_prompt.starts_with("You are a transcription editor."));
        assert!(p.cleanup_prompt.contains("hello world"));
    }

    #[test]
    fn assemble_normal_prompts_none_vocab_when_no_terms() {
        // No vocabulary files at all ⇒ transcription_prompt None (FR-G7.5.a).
        let snap = RecordingConfigSnapshot {
            max_duration_ms: 1000,
            beep_enabled: true,
            notification_enabled: true,
            ..Default::default()
        };
        let p = assemble_normal_prompts(&snap, PromptSet::Clipboard, "x", 8 * 1024, None);
        assert!(p.transcription_prompt.is_none());
    }

    #[test]
    fn assemble_normal_prompts_shell_set_uses_shell_files() {
        let snap = RecordingConfigSnapshot {
            shell_vocabulary_files: vec![ResolvedFileSnapshot {
                path: "/sv.txt".into(),
                source: FileSource::Local,
                contents: Some("shellterm".into()),
                content_truncated: false,
            }],
            shell_claude_model: Some("shell-model".into()),
            max_duration_ms: 1000,
            beep_enabled: true,
            notification_enabled: true,
            ..Default::default()
        };
        let p = assemble_normal_prompts(&snap, PromptSet::Shell, "raw", 8 * 1024, None);
        assert!(p.transcription_prompt.as_deref().unwrap().contains("shellterm"));
        assert_eq!(p.claude_model.as_deref(), Some("shell-model"));
    }

    #[test]
    fn transcription_cap_emits_diagnostic() {
        let mut snap = snap_with_vocab("egui\nShama");
        // Force a long vocabulary that exceeds a tiny cap.
        snap.vocabulary_files[0].contents = Some("a".repeat(100));
        let p = assemble_normal_prompts(&snap, PromptSet::Clipboard, "x", 16, None);
        assert!(p.diagnostics.iter().any(|d| d.contains("truncated")));
    }

    #[test]
    fn assemble_normal_prompts_file_mode_uses_prior_output_when_present() {
        // Serve `context` (prior_output) switches the persisted cleanup prompt to
        // file mode so the durable row matches what the backend sends to Claude.
        let snap = snap_with_vocab("egui");
        let p = assemble_normal_prompts(
            &snap,
            PromptSet::Clipboard,
            "keep going",
            8 * 1024,
            Some("# Draft\n\nFirst paragraph."),
        );
        assert!(p
            .cleanup_system_prompt
            .contains("The cleaned text will be appended to an existing document."));
        assert!(p.cleanup_prompt.contains(
            "Prior document content (continue from where this ends):\n<prior-output>\n# Draft\n\nFirst paragraph.\n</prior-output>"
        ));
        assert!(p.cleanup_prompt.contains("<transcription>\nkeep going\n</transcription>"));
        // Empty prior_output stays normal mode (TS `!!priorOutput`).
        let n = assemble_normal_prompts(&snap, PromptSet::Clipboard, "keep going", 8 * 1024, Some(""));
        assert!(n.cleanup_system_prompt.starts_with("You are a transcription editor. Your ONLY job"));
        assert!(!n.cleanup_prompt.contains("<prior-output>"));
    }

    #[test]
    fn session_from_ok_outcome_is_status_ok_with_clean_text() {
        let snap = snap_with_vocab("egui");
        let prompts = assemble_normal_prompts(&snap, PromptSet::Clipboard, "raw words", 8 * 1024, None);
        let s = session_from_cleanup(
            100,
            Some("p1".into()),
            Mode::Clipboard,
            "raw words".into(),
            1234,
            &CleanupOutcome::Ok { text: "Clean words.".into() },
            &prompts,
            &snap,
            &[],
        );
        assert_eq!(s.status, SessionStatus::Ok);
        assert_eq!(s.clean_text.as_deref(), Some("Clean words."));
        assert_eq!(s.raw_text.as_deref(), Some("raw words"));
        assert!(!s.cleanup_fallback);
        assert_eq!(s.cleanup_model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(s.transcription_model, "gpt-4o-transcribe");
        assert_eq!(s.mode, SessionMode::Clipboard);
        assert!(s.config_snapshot_json.is_some());
        assert!(s.prompt_inputs_json.is_some());
        // The persisted prompt inputs round-trip and carry the vocab prompt.
        let pi: PersistedPromptInputs =
            serde_json::from_str(s.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert!(pi.transcription_prompt.unwrap().contains("egui"));
    }

    #[test]
    fn session_from_fallback_outcome_uses_raw_as_clean_and_persists_error() {
        let snap = snap_with_vocab("egui");
        let prompts = assemble_normal_prompts(&snap, PromptSet::Clipboard, "raw", 8 * 1024, None);
        let s = session_from_cleanup(
            100,
            None,
            Mode::Serve,
            "raw".into(),
            500,
            &CleanupOutcome::Fallback {
                text: "ignored".into(),
                error: "claude exited 1".into(),
            },
            &prompts,
            &snap,
            &[],
        );
        assert_eq!(s.status, SessionStatus::CleanupFallback);
        assert_eq!(s.clean_text.as_deref(), Some("raw")); // raw is the fallback
        assert!(s.cleanup_fallback);
        assert_eq!(s.error_message.as_deref(), Some("claude exited 1"));
        assert_eq!(s.mode, SessionMode::Serve);
    }

    #[test]
    fn diagnostic_session_for_transcribe_failed_has_no_clean_text() {
        let snap = RecordingConfigSnapshot::default();
        let s = diagnostic_session(
            100,
            None,
            Mode::Clipboard,
            SessionStatus::TranscribeFailed,
            None,
            0,
            Some("openai 500".into()),
            &snap,
        );
        assert_eq!(s.status, SessionStatus::TranscribeFailed);
        assert!(s.clean_text.is_none());
        assert!(s.prompt_inputs_json.is_none());
        assert_eq!(s.error_message.as_deref(), Some("openai 500"));
    }

    #[test]
    fn correction_ok_produces_attempt_and_revision() {
        let w = correction_from_cleanup(
            7,
            150,
            150,
            "make it formal".into(),
            AttemptSource::Typed,
            &CleanupOutcome::Ok { text: "Formal text.".into() },
            Some("claude-sonnet-4-5".into()),
        );
        assert_eq!(w.attempt.status, AttemptStatus::Ok);
        assert_eq!(w.attempt.instructions_source, AttemptSource::Typed);
        let rev = w.revision.expect("ok ⇒ revision");
        assert_eq!(rev.revised_clean_text, "Formal text.");
        assert_eq!(rev.instructions_source, CorrectionSource::Typed);
        assert_eq!(rev.session_id, 7);
    }

    #[test]
    fn correction_dictated_ok_maps_source_to_dictated() {
        let w = correction_from_cleanup(
            7,
            150,
            150,
            "spoken".into(),
            AttemptSource::Dictated,
            &CleanupOutcome::Ok { text: "Revised.".into() },
            None,
        );
        assert_eq!(w.revision.unwrap().instructions_source, CorrectionSource::Dictated);
    }

    #[test]
    fn correction_failed_produces_attempt_only_no_revision() {
        let w = correction_from_cleanup(
            7,
            150,
            150,
            "nope".into(),
            AttemptSource::Typed,
            &CleanupOutcome::Failed { error: "claude timeout".into() },
            None,
        );
        assert_eq!(w.attempt.status, AttemptStatus::CleanupFailed);
        assert_eq!(w.attempt.error_message.as_deref(), Some("claude timeout"));
        assert!(w.revision.is_none());
    }

    #[test]
    fn cancelled_attempt_never_carries_revision() {
        let a = cancelled_correction_attempt(7, 100, AttemptSource::DictatedAborted, None);
        assert_eq!(a.status, AttemptStatus::Cancelled);
        assert_eq!(a.instructions_source, AttemptSource::DictatedAborted);
    }

    #[test]
    fn correctability_rules() {
        // Full: ok + raw + latest + snapshot.
        assert_eq!(
            evaluate_correctability(SessionStatus::Ok, Some("raw"), Some("clean"), true),
            Correctability::Full
        );
        // Degraded: no snapshot.
        assert_eq!(
            evaluate_correctability(SessionStatus::CleanupFallback, Some("raw"), Some("clean"), false),
            Correctability::DegradedNoContext
        );
        // Disabled: transcribe_failed (FR-G7.5.d).
        assert!(matches!(
            evaluate_correctability(SessionStatus::TranscribeFailed, Some("raw"), Some("clean"), true),
            Correctability::Disabled { .. }
        ));
        // Disabled: missing raw.
        assert!(matches!(
            evaluate_correctability(SessionStatus::Ok, None, Some("clean"), true),
            Correctability::Disabled { .. }
        ));
        // Disabled: missing latest clean.
        assert!(matches!(
            evaluate_correctability(SessionStatus::Ok, Some("raw"), None, true),
            Correctability::Disabled { .. }
        ));
    }

    #[test]
    fn format_elapsed_pads_mm_ss() {
        assert_eq!(format_elapsed(0), "00:00");
        assert_eq!(format_elapsed(5_000), "00:05");
        assert_eq!(format_elapsed(65_000), "01:05");
        assert_eq!(format_elapsed(600_000), "10:00");
    }

    #[test]
    fn indicator_state_hidden_for_idle_and_awaiting() {
        assert!(indicator_state(&Phase::Idle, 0, Some("P"), Mode::Clipboard, false).is_none());
        assert!(indicator_state(
            &Phase::CorrectingAwaitingInstructions,
            0,
            Some("P"),
            Mode::Clipboard,
            false
        )
        .is_none());
    }

    #[test]
    fn indicator_state_shell_badge_and_labels() {
        let s = indicator_state(&Phase::Recording, 65_000, Some("Proj"), Mode::Shell, true).unwrap();
        assert_eq!(s.phase_label, "Recording");
        assert_eq!(s.elapsed, "01:05");
        assert_eq!(s.project_name, "Proj");
        assert!(s.shell_badge);
        assert!(s.cancel_available);

        let refining =
            indicator_state(&Phase::CorrectingCleaning, 0, None, Mode::Clipboard, true).unwrap();
        assert_eq!(refining.phase_label, "Refining");
        assert_eq!(refining.project_name, "");
        assert!(!refining.shell_badge);
    }

    #[test]
    fn ignored_hotkey_messages_match_state_table() {
        assert_eq!(ignored_hotkey_message(&Phase::Recording), Some("recording in progress"));
        assert_eq!(ignored_hotkey_message(&Phase::Transcribing), Some("still processing"));
        assert_eq!(ignored_hotkey_message(&Phase::Cleaning), Some("still processing"));
        assert_eq!(
            ignored_hotkey_message(&Phase::CorrectingAwaitingInstructions),
            Some("correction in progress")
        );
        assert_eq!(
            ignored_hotkey_message(&Phase::CorrectingRecordingInstr),
            Some("refinement recording in progress")
        );
        assert_eq!(ignored_hotkey_message(&Phase::Idle), None);
        assert_eq!(ignored_hotkey_message(&Phase::Error), None);
    }
}
