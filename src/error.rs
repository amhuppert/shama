//! Crate-wide error type and `Result` alias.
//!
//! Signatures are pinned by `ARCHITECTURE.md` ("error.rs"). Downstream layers
//! import [`AppError`] and [`Result`] verbatim, so the variant set must not
//! change shape without a contract update.

/// Crate-wide result alias used by every fallible function in Shama.
pub type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug, thiserror::Error)]
pub enum CaptureFailure {
    #[error("microphone unavailable: {0}")]
    Unavailable(String),
    #[error("audio device incompatible: {0}")]
    Incompatible(String),
    #[error("audio stream failed; recording discarded")]
    StreamFailed,
    #[error("audio_buffer_overflow: recording discarded")]
    Overflow,
}

/// All recoverable failure modes in the app.
///
/// Expected failures flow as `Err(AppError)` through the state actor (spec
/// § 5.8); the actor logs and recovers rather than panicking. Only an
/// unrecovered panic is fatal.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite: {0}")]
    Sqlite(String),
    #[error("transcription: {0}")]
    Transcription(String),
    #[error("cleanup: {0}")]
    Cleanup(String),
    #[error("config: {0}")]
    Config(String),
    #[error(transparent)]
    Capture(#[from] CaptureFailure),
    #[error("audio: {0}")]
    Audio(String),
    #[error("platform: {0}")]
    Platform(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_error_converts_via_from() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "nope");
        let app: AppError = io.into();
        assert!(matches!(app, AppError::Io(_)));
        assert_eq!(app.to_string(), "io: nope");
    }

    #[test]
    fn display_strings_match_contract() {
        assert_eq!(AppError::Cancelled.to_string(), "cancelled");
        assert_eq!(AppError::Sqlite("boom".into()).to_string(), "sqlite: boom");
        assert_eq!(AppError::Other("x".into()).to_string(), "x");
    }
}
