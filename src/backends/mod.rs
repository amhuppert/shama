//! Pluggable pipeline backends (the actor's DI seam).
//!
//! The actor holds `Arc<dyn TranscriptionBackend>` and `Arc<dyn CleanupBackend>`
//! so tests can substitute fakes (spec § 16.1). Trait + type signatures are
//! pinned by `ARCHITECTURE.md` ("backends/mod.rs") and spec § 6. Where § 6 names
//! `CleanedText`/`CleanupError`, the build contract uses `String`; we follow the
//! build contract (it is the authoritative import surface).

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::audio::UploadFormat;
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
    /// A sentence about the recording, such as which field it is dictated into.
    pub prompt: Option<&'a str>,
    /// Literal terms the audio may contain: `voice.json` vocabulary, then any
    /// terms the caller supplied. Must already satisfy
    /// [`crate::prompts::keywords::is_valid_keyword`], because OpenAI rejects the
    /// whole request over one bad keyword.
    pub keywords: &'a [String],
    /// Canonical filename/MIME for the audio bytes. Native capture is WAV;
    /// field dictation keeps the browser's format.
    pub audio_format: UploadFormat,
}

/// Exact cleanup request assembled once by the pipeline and also persisted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedCleanup {
    pub system_prompt: String,
    pub user_prompt: String,
    pub model: Option<String>,
    pub operation: CleanupOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupOperation {
    Normal,
    Field,
    Correction,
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
    async fn clean(&self, input: &PreparedCleanup, cancel: CancellationToken) -> Result<String>;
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
    /// prompt and keywords seen, and honors a pre-cancelled token.
    #[derive(Default)]
    pub struct FakeTranscriber {
        pub response: Option<RawTranscript>,
        pub error: Option<String>,
        pub last_prompt: Mutex<Option<String>>,
        pub last_keywords: Mutex<Vec<String>>,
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
            *self.last_prompt.lock().unwrap() = ctx.prompt.map(str::to_string);
            *self.last_keywords.lock().unwrap() = ctx.keywords.to_vec();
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
        pub outcome: std::result::Result<String, String>,
        pub last_refinement: Mutex<Option<String>>,
    }

    impl FakeCleanup {
        /// A fake whose `clean` always returns the given outcome.
        pub fn returning(outcome: Result<String>) -> Self {
            FakeCleanup {
                outcome: outcome.map_err(|e| match e {
                    AppError::Cleanup(message) => message,
                    other => other.to_string(),
                }),
                last_refinement: Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl CleanupBackend for FakeCleanup {
        async fn clean(
            &self,
            input: &PreparedCleanup,
            cancel: CancellationToken,
        ) -> Result<String> {
            *self.last_refinement.lock().unwrap() = (input.operation
                == CleanupOperation::Correction)
                .then(|| input.user_prompt.clone());
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            self.outcome.clone().map_err(AppError::Cleanup)
        }
    }
}
