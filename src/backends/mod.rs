//! Pluggable pipeline backends (the actor's DI seam).
//!
//! The actor holds `Arc<dyn TranscriptionBackend>` and `Arc<dyn CleanupBackend>`
//! so tests can substitute fakes (spec § 16.1). Trait + type signatures are
//! pinned by `ARCHITECTURE.md` ("backends/mod.rs") and spec § 6. Where § 6 names
//! `CleanedText`/`CleanupError`, the build contract uses `String`; we follow the
//! build contract (it is the authoritative import surface).

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::audio::AudioFormat;
use crate::domain::prompt::PersistedPromptInputs;
use crate::domain::snapshot::RecordingConfigSnapshot;
use crate::error::Result;

pub mod claude_cli;
pub mod openai;

/// Raw audio bytes handed to a transcription backend.
#[derive(Clone, Debug)]
pub struct AudioBytes(pub Vec<u8>);

/// Raw (un-cleaned) transcript returned by a transcription backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTranscript(pub String);

/// Inputs to OpenAI transcription beyond the audio itself (spec § 6).
pub struct TranscriptionContext<'a> {
    /// Vocabulary prompt built from `voice.json` `vocabularyFile` entries.
    pub vocabulary_prompt: Option<&'a str>,
    /// Optional language hint (unused by the gpt-4o-transcribe default path).
    pub language_hint: Option<&'a str>,
    /// Canonical filename/MIME for the audio bytes. Native capture is WAV;
    /// `serve` uploads preserve the legacy client format.
    pub audio_format: AudioFormat,
}

/// Inputs to a cleanup backend (spec § 6).
///
/// `prior_clean` and `refinement_instructions` are `Some` only in the
/// correction flow (FR-G7); for a normal recording both are `None`.
///
/// `prior_output` is `Some(non-empty)` only for a `serve` request carrying a
/// `context` form field (FR-G10.3): caller-supplied prior document content that
/// switches a *normal* cleanup to **file mode** (the TS `serve` parity
/// behavior). It is mutually exclusive with the correction flow in practice
/// (corrections never originate over HTTP); when both are set the correction
/// flow wins. File mode is otherwise deferred (spec § 1.3).
pub struct CleanupInput<'a> {
    pub raw_transcript: &'a str,
    pub config_snapshot: &'a RecordingConfigSnapshot,
    pub prompt_inputs: Option<&'a PersistedPromptInputs>,
    pub prior_clean: Option<&'a str>,
    pub refinement_instructions: Option<&'a str>,
    pub prior_output: Option<&'a str>,
}

/// Result of a cleanup attempt (spec § 6). The actor — not the backend —
/// decides the durable row shape from this outcome and the active flow:
///
/// - normal cleanup failure → backend returns [`CleanupOutcome::Fallback`],
///   actor writes `status = 'cleanup_fallback'`;
/// - correction cleanup failure → backend returns [`CleanupOutcome::Failed`],
///   actor writes `correction_attempts.status = 'cleanup_failed'`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupOutcome {
    /// Cleanup succeeded.
    Ok { text: String },
    /// Cleanup failed for a *normal* recording; raw transcript is the fallback.
    Fallback { text: String, error: String },
    /// Cleanup failed for a *correction*; no usable revision produced.
    Failed { error: String },
}

/// Speech-to-text backend (default v1: `OpenAiTranscription`).
#[async_trait]
pub trait TranscriptionBackend: Send + Sync {
    async fn transcribe(
        &self,
        audio: AudioBytes,
        ctx: &TranscriptionContext<'_>,
        cancel: CancellationToken,
    ) -> Result<RawTranscript>;
}

/// Transcript-cleanup backend (default v1: `ClaudeCliCleanup`).
#[async_trait]
pub trait CleanupBackend: Send + Sync {
    async fn clean(
        &self,
        input: CleanupInput<'_>,
        cancel: CancellationToken,
    ) -> Result<CleanupOutcome>;
}

// ---------------------------------------------------------------------------
// Test doubles (spec § 16.1). Available to the actor's tests in later layers.
// ---------------------------------------------------------------------------

#[cfg(test)]
pub use fakes::{FakeCleanup, FakeTranscriber};

#[cfg(test)]
mod fakes {
    use super::*;
    use crate::error::AppError;
    use std::sync::Mutex;

    /// Scriptable fake transcription backend for actor tests.
    ///
    /// Responds with a canned [`RawTranscript`] or error, records the last
    /// vocabulary prompt seen, and honors a pre-cancelled token.
    #[derive(Default)]
    pub struct FakeTranscriber {
        pub response: Option<RawTranscript>,
        pub error: Option<String>,
        pub last_vocabulary_prompt: Mutex<Option<String>>,
    }

    impl FakeTranscriber {
        /// A fake that always returns the given transcript text.
        pub fn returning(text: &str) -> Self {
            FakeTranscriber {
                response: Some(RawTranscript(text.to_string())),
                ..Default::default()
            }
        }

        /// A fake that always fails with the given message.
        pub fn failing(msg: &str) -> Self {
            FakeTranscriber {
                error: Some(msg.to_string()),
                ..Default::default()
            }
        }
    }

    #[async_trait]
    impl TranscriptionBackend for FakeTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioBytes,
            ctx: &TranscriptionContext<'_>,
            cancel: CancellationToken,
        ) -> Result<RawTranscript> {
            *self.last_vocabulary_prompt.lock().unwrap() =
                ctx.vocabulary_prompt.map(|s| s.to_string());
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            if let Some(e) = &self.error {
                return Err(AppError::Transcription(e.clone()));
            }
            Ok(self
                .response
                .clone()
                .unwrap_or_else(|| RawTranscript(String::new())))
        }
    }

    /// Scriptable fake cleanup backend for actor tests.
    pub struct FakeCleanup {
        pub outcome: CleanupOutcome,
        pub last_refinement: Mutex<Option<String>>,
    }

    impl FakeCleanup {
        /// A fake whose `clean` always returns the given outcome.
        pub fn returning(outcome: CleanupOutcome) -> Self {
            FakeCleanup {
                outcome,
                last_refinement: Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl CleanupBackend for FakeCleanup {
        async fn clean(
            &self,
            input: CleanupInput<'_>,
            cancel: CancellationToken,
        ) -> Result<CleanupOutcome> {
            *self.last_refinement.lock().unwrap() =
                input.refinement_instructions.map(|s| s.to_string());
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            Ok(self.outcome.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_transcriber_returns_canned_text_and_captures_vocab() {
        let t = FakeTranscriber::returning("hello world");
        let ctx = TranscriptionContext {
            vocabulary_prompt: Some("Domain vocabulary: Shama."),
            language_hint: None,
            audio_format: AudioFormat::wav(),
        };
        let out = t
            .transcribe(AudioBytes(vec![]), &ctx, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, RawTranscript("hello world".into()));
        assert_eq!(
            t.last_vocabulary_prompt.lock().unwrap().as_deref(),
            Some("Domain vocabulary: Shama.")
        );
    }

    #[tokio::test]
    async fn fake_transcriber_honors_precancelled_token() {
        let t = FakeTranscriber::returning("x");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let ctx = TranscriptionContext {
            vocabulary_prompt: None,
            language_hint: None,
            audio_format: AudioFormat::wav(),
        };
        let err = t.transcribe(AudioBytes(vec![]), &ctx, cancel).await;
        assert!(matches!(err, Err(crate::error::AppError::Cancelled)));
    }

    #[tokio::test]
    async fn fake_cleanup_returns_outcome_and_captures_refinement() {
        let c = FakeCleanup::returning(CleanupOutcome::Ok { text: "clean".into() });
        let snap = RecordingConfigSnapshot::default();
        let input = CleanupInput {
            raw_transcript: "raw",
            config_snapshot: &snap,
            prompt_inputs: None,
            prior_clean: Some("old"),
            refinement_instructions: Some("keep the ums"),
            prior_output: None,
        };
        let out = c.clean(input, CancellationToken::new()).await.unwrap();
        assert_eq!(out, CleanupOutcome::Ok { text: "clean".into() });
        assert_eq!(
            c.last_refinement.lock().unwrap().as_deref(),
            Some("keep the ums")
        );
    }
}
