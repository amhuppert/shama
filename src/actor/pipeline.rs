//! Pipeline composition for the state actor: prompt assembly from a snapshot,
//! cleanup-outcome → durable-row mapping, indicator-state derivation, and the
//! correction-eligibility/degrade logic (spec § 9.1, § 9.4, § 5.3 "Durable
//! attempt lifecycle").
//!
//! Everything here is **pure** (no I/O, no `await`): it turns a
//! [`RecordingConfigSnapshot`] + a backend result into the exact
//! [`NewSession`] / [`NewCorrection`] / [`NewCorrectionAttempt`] rows the store
//! persists, and into the [`IndicatorState`] the overlay renders. Keeping it
//! pure is what lets the actor's §16.1 traces assert byte-exact persistence and
//! prompt reuse without a live backend.
//!
//! The async orchestration (calling the backends, racing cancellation, writing
//! rows) lives in [`super::StateActor`]; this module is the decision table it
//! consults so the rules are unit-testable in isolation.

use crate::backends::{CleanupOperation, PreparedCleanup};
use crate::domain::field::FieldContext;
use crate::domain::ids::Mode;
use crate::domain::prompt::PersistedPromptInputs;
use crate::domain::snapshot::{RecordingConfigSnapshot, ResolvedFileSnapshot};
use crate::domain::state::Phase;
use crate::error::Result;
use crate::history::models::{AttemptSource, AttemptStatus, CorrectionSource, SessionStatus};
use crate::history::queries::{NewCorrection, NewCorrectionAttempt, NewSession};
use crate::prompts::correction::CORRECTION_SYSTEM_PROMPT;
use crate::prompts::correction::{build_correction_prompt, CorrectionPromptInputs};
use crate::prompts::field;
use crate::prompts::keywords::{build_keywords, Keywords};
use crate::prompts::{build_cleanup_prompt, CleanupPromptInputs, CLEANUP_SYSTEM_PROMPT};

/// The transcription model id persisted on every session (FR-G5.2). Mirrors
/// [`crate::backends::openai::MODEL`]; duplicated here as a `&str` so the pure
/// layer does not pull in the reqwest-backed backend module.
pub use crate::backends::openai::MODEL as TRANSCRIPTION_MODEL;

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
    /// What the recording is about, when the caller said.
    pub transcription_prompt: Option<String>,
    /// Literal terms for OpenAI, within the FR-G5.12 cap.
    pub transcription_keywords: Vec<String>,
    pub cleanup: PreparedCleanup,
    /// Diagnostics accumulated during assembly (e.g. keywords left out).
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
            transcription_keywords: self.transcription_keywords.clone(),
            cleanup_system_prompt: self.cleanup.system_prompt.clone(),
            cleanup_prompt: self.cleanup.user_prompt.clone(),
            config_snapshot_json: serde_json::to_value(snapshot).ok(),
            diagnostics,
        }
    }
}

/// The vocabulary keywords for a **normal** recording. They depend only on the
/// snapshot, so they are ready before there is a transcript to clean.
pub fn normal_keywords(
    snapshot: &RecordingConfigSnapshot,
    set: PromptSet,
    cap_bytes: usize,
) -> Keywords {
    build_keywords(&[], set.vocabulary_files(snapshot), cap_bytes)
}

/// Assemble the prompts for a **normal** recording from its snapshot (spec § 9.1
/// step 5). `raw_transcript` is the OpenAI output that the cleanup `-p` body
/// wraps; `keywords` are the ones that produced it.
pub fn assemble_normal_prompts(
    snapshot: &RecordingConfigSnapshot,
    set: PromptSet,
    raw_transcript: &str,
    keywords: Keywords,
) -> AssembledPrompts {
    AssembledPrompts {
        transcription_prompt: None,
        transcription_keywords: keywords.terms,
        cleanup: PreparedCleanup {
            system_prompt: CLEANUP_SYSTEM_PROMPT.to_string(),
            user_prompt: build_cleanup_prompt(&CleanupPromptInputs {
                context_files: set.context_files(snapshot),
                vocabulary_files: set.vocabulary_files(snapshot),
                instructions_files: set.instructions_files(snapshot),
                transcription: raw_transcript,
            }),
            model: set.claude_model(snapshot).map(str::to_owned),
            operation: CleanupOperation::Normal,
        },
        diagnostics: keywords.diagnostic.into_iter().collect(),
    }
}

/// The keywords for dictating into `context`'s field: its own terms, then the
/// project vocabulary.
pub fn field_keywords(
    snapshot: &RecordingConfigSnapshot,
    context: &FieldContext,
    cap_bytes: usize,
) -> Keywords {
    let set = PromptSet::Clipboard;
    build_keywords(&context.terms, set.vocabulary_files(snapshot), cap_bytes)
}

/// Assemble the prompts for dictating into a text field (FR-G10.3).
pub fn assemble_field_prompts(
    snapshot: &RecordingConfigSnapshot,
    context: &FieldContext,
    raw_transcript: &str,
    keywords: Keywords,
) -> AssembledPrompts {
    let set = PromptSet::Clipboard;
    AssembledPrompts {
        transcription_prompt: Some(field::build_transcription_prompt(&context.field)),
        transcription_keywords: keywords.terms,
        cleanup: PreparedCleanup {
            system_prompt: field::build_system_prompt(context.field.format),
            user_prompt: field::build_cleanup_prompt(&field::FieldCleanupInputs {
                context,
                context_files: set.context_files(snapshot),
                vocabulary_files: set.vocabulary_files(snapshot),
                instructions_files: set.instructions_files(snapshot),
                transcription: raw_transcript,
            }),
            model: set.claude_model(snapshot).map(str::to_owned),
            operation: CleanupOperation::Field,
        },
        diagnostics: keywords.diagnostic.into_iter().collect(),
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
        transcription_keywords: Vec::new(),
        cleanup: PreparedCleanup {
            system_prompt: CORRECTION_SYSTEM_PROMPT.to_string(),
            user_prompt: cleanup_prompt,
            model: set.claude_model(snapshot).map(str::to_owned),
            operation: CleanupOperation::Correction,
        },
        diagnostics: Vec::new(),
    }
}

/// Build the `NewSession` row for a **successful or fallback** normal recording
/// from the cleanup outcome (spec § 9.1 step 7, § 5.3 durable lifecycle).
///
/// Success stores the cleaned text. Any cleanup error (including cancellation)
/// stores raw text with `cleanup_fallback` and the diagnostic.
// A `sessions` row has many columns by schema (§ 7); a builder taking them all
// is clearer than a partially-defaulted struct that could silently drop a field.
#[allow(clippy::too_many_arguments)]
pub fn session_from_cleanup(
    created_at: i64,
    project_id: Option<String>,
    mode: Mode,
    raw_text: String,
    duration_ms: i64,
    outcome: &Result<String>,
    prompts: &AssembledPrompts,
    snapshot: &RecordingConfigSnapshot,
    extra_diagnostics: &[String],
) -> NewSession {
    let prompt_inputs = prompts.to_persisted(snapshot, extra_diagnostics);
    let (status, clean_text, cleanup_fallback, error_message) = match outcome {
        Ok(text) => (SessionStatus::Ok, Some(text.clone()), false, None),
        Err(error) => (
            SessionStatus::CleanupFallback,
            Some(raw_text.clone()),
            true,
            Some(error.to_string()),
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
        cleanup_model: prompts.cleanup.model.clone(),
        mode,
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
        matches!(
            status,
            SessionStatus::TranscribeFailed | SessionStatus::Cancelled
        ),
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
        mode,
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

/// Map a correction-cleanup result to the durable rows
/// (spec § 9.4 / § 5.3). The correction source ([`AttemptSource::Typed`] /
/// [`AttemptSource::Dictated`]) is decided by whether the instructions were
/// dictated; an aborted dictation uses [`AttemptSource::DictatedAborted`] via
/// [`cancelled_correction_attempt`] instead.
///
/// - `Ok(text)` → attempt `ok` + a `corrections` revision; clipboard
///   is updated by the caller.
/// - `Err(error)` → attempt
///   `cleanup_failed`, **no** revision, clipboard/last_session_id/latest revision
///   untouched (FR-G7.6).
pub fn correction_from_cleanup(
    session_id: i64,
    started_at: i64,
    created_at: i64,
    instructions: String,
    source: AttemptSource,
    outcome: &Result<String>,
    cleanup_model: Option<String>,
) -> CorrectionWrite {
    match outcome {
        Ok(text) => {
            let correction_source = match source {
                AttemptSource::Dictated | AttemptSource::DictatedAborted => {
                    CorrectionSource::Dictated
                }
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
        Err(error) => CorrectionWrite {
            attempt: NewCorrectionAttempt {
                session_id,
                started_at,
                status: AttemptStatus::CleanupFailed,
                instructions_source: source,
                instructions: Some(instructions),
                error_message: Some(error.to_string()),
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

/// ignored in this phase (the actor acts on it instead).
pub fn ignored_hotkey_message(phase: &Phase) -> Option<&'static str> {
    match phase {
        Phase::Recording => Some("recording in progress"),
        Phase::Transcribing | Phase::Cleaning => Some("still processing"),
        Phase::CorrectingAwaitingInstructions => Some("correction in progress"),
        Phase::CorrectingRecordingInstr => Some("refinement recording in progress"),
        Phase::CorrectingTranscribingInstr | Phase::CorrectingCleaning => Some("still processing"),
        Phase::Idle => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::snapshot::FileSource;
    use crate::history::models::SessionMode;
    use crate::AppError;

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

    fn normal(snap: &RecordingConfigSnapshot, set: PromptSet, raw: &str) -> AssembledPrompts {
        assemble_normal_prompts(snap, set, raw, normal_keywords(snap, set, 8 * 1024))
    }

    #[test]
    fn assemble_normal_prompts_carries_vocab_and_model() {
        let snap = snap_with_vocab("egui\nShama");
        let p = normal(&snap, PromptSet::Clipboard, "hello world");
        assert_eq!(p.transcription_keywords, ["egui", "Shama"]);
        assert_eq!(p.transcription_prompt, None);
        assert_eq!(p.cleanup.model.as_deref(), Some("claude-sonnet-4-5"));
        assert!(p
            .cleanup
            .system_prompt
            .starts_with("You are a transcription editor."));
        assert!(p.cleanup.user_prompt.contains("hello world"));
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
        let p = normal(&snap, PromptSet::Shell, "raw");
        assert_eq!(p.transcription_keywords, ["shellterm"]);
        assert_eq!(p.cleanup.model.as_deref(), Some("shell-model"));
    }

    #[test]
    fn keywords_left_out_are_reported_with_the_session() {
        let mut snap = snap_with_vocab("egui");
        snap.vocabulary_files[0].contents = Some("a".repeat(100));
        let set = PromptSet::Clipboard;
        let p = assemble_normal_prompts(&snap, set, "x", normal_keywords(&snap, set, 16));
        assert!(p.transcription_keywords.is_empty());
        assert!(p.diagnostics.iter().any(|d| d.contains("left out")));
    }

    #[test]
    fn field_prompts_put_on_screen_text_in_front_of_claude_only() {
        let snap = snap_with_vocab("egui");
        let context = FieldContext {
            field: crate::domain::field::Field {
                label: "Session name".into(),
                format: crate::domain::field::FieldFormat::Title,
            },
            before: "typed already".into(),
            after: String::new(),
            surroundings: vec![crate::domain::field::Surrounding {
                label: "Last message".into(),
                text: "private excerpt".into(),
            }],
            terms: vec!["auth-refresh".into()],
        };
        let p = assemble_field_prompts(
            &snap,
            &context,
            "raw words",
            field_keywords(&snap, &context, 8 * 1024),
        );
        assert_eq!(p.transcription_keywords, ["auth-refresh", "egui"]);
        let sent_to_openai = p.transcription_prompt.unwrap();
        assert!(sent_to_openai.contains("Session name"));
        for private in ["private excerpt", "typed already"] {
            assert!(!sent_to_openai.contains(private));
            assert!(p.cleanup.user_prompt.contains(private));
        }
        assert_eq!(p.cleanup.operation, CleanupOperation::Field);
        assert_eq!(p.cleanup.model.as_deref(), Some("claude-sonnet-4-5"));
    }

    #[test]
    fn session_from_ok_outcome_is_status_ok_with_clean_text() {
        let snap = snap_with_vocab("egui");
        let prompts = normal(&snap, PromptSet::Clipboard, "raw words");
        let s = session_from_cleanup(
            100,
            Some("p1".into()),
            Mode::Clipboard,
            "raw words".into(),
            1234,
            &Ok("Clean words.".into()),
            &prompts,
            &snap,
            &[],
        );
        assert_eq!(s.status, SessionStatus::Ok);
        assert_eq!(s.clean_text.as_deref(), Some("Clean words."));
        assert_eq!(s.raw_text.as_deref(), Some("raw words"));
        assert!(!s.cleanup_fallback);
        assert_eq!(s.cleanup_model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(s.transcription_model, "gpt-transcribe");
        assert_eq!(s.mode, SessionMode::Clipboard);
        assert!(s.config_snapshot_json.is_some());
        assert!(s.prompt_inputs_json.is_some());
        // The persisted prompt inputs round-trip and carry the vocabulary.
        let pi: PersistedPromptInputs =
            serde_json::from_str(s.prompt_inputs_json.as_deref().unwrap()).unwrap();
        assert_eq!(pi.transcription_keywords, ["egui"]);
    }

    #[test]
    fn session_from_fallback_outcome_uses_raw_as_clean_and_persists_error() {
        let snap = snap_with_vocab("egui");
        let prompts = normal(&snap, PromptSet::Clipboard, "raw");
        let s = session_from_cleanup(
            100,
            None,
            Mode::Serve,
            "raw".into(),
            500,
            &Err(AppError::Cleanup("claude exited 1".into())),
            &prompts,
            &snap,
            &[],
        );
        assert_eq!(s.status, SessionStatus::CleanupFallback);
        assert_eq!(s.clean_text.as_deref(), Some("raw")); // raw is the fallback
        assert!(s.cleanup_fallback);
        assert_eq!(s.error_message.as_deref(), Some("cleanup: claude exited 1"));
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
            &Ok("Formal text.".into()),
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
            &Ok("Revised.".into()),
            None,
        );
        assert_eq!(
            w.revision.unwrap().instructions_source,
            CorrectionSource::Dictated
        );
    }

    #[test]
    fn correction_failed_produces_attempt_only_no_revision() {
        let w = correction_from_cleanup(
            7,
            150,
            150,
            "nope".into(),
            AttemptSource::Typed,
            &Err(AppError::Cleanup("claude timeout".into())),
            None,
        );
        assert_eq!(w.attempt.status, AttemptStatus::CleanupFailed);
        assert_eq!(
            w.attempt.error_message.as_deref(),
            Some("cleanup: claude timeout")
        );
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
            evaluate_correctability(
                SessionStatus::CleanupFallback,
                Some("raw"),
                Some("clean"),
                false
            ),
            Correctability::DegradedNoContext
        );
        // Disabled: transcribe_failed (FR-G7.5.d).
        assert!(matches!(
            evaluate_correctability(
                SessionStatus::TranscribeFailed,
                Some("raw"),
                Some("clean"),
                true
            ),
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
    fn ignored_hotkey_messages_match_state_table() {
        assert_eq!(
            ignored_hotkey_message(&Phase::Recording),
            Some("recording in progress")
        );
        assert_eq!(
            ignored_hotkey_message(&Phase::Transcribing),
            Some("still processing")
        );
        assert_eq!(
            ignored_hotkey_message(&Phase::Cleaning),
            Some("still processing")
        );
        assert_eq!(
            ignored_hotkey_message(&Phase::CorrectingAwaitingInstructions),
            Some("correction in progress")
        );
        assert_eq!(
            ignored_hotkey_message(&Phase::CorrectingRecordingInstr),
            Some("refinement recording in progress")
        );
        assert_eq!(ignored_hotkey_message(&Phase::Idle), None);
    }
}
