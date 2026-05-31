//! Row structs and column enums for the history schema (spec § 7).
//!
//! Enums carry `as_str` / `from_str` so the store maps the exact `CHECK`
//! constraint values to/from typed Rust. Keeping them as enums (not bare
//! strings) satisfies the CLAUDE.md "no stringly-typed where an enum fits"
//! rule and lets the actor exhaustively match on durable status.

use crate::error::{AppError, Result};

/// `sessions.status` (spec § 7). Note this set differs from
/// [`AttemptStatus`]: sessions use `cleanup_fallback`, attempts use
/// `cleanup_failed`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionStatus {
    Ok,
    CleanupFallback,
    TranscribeFailed,
    Cancelled,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Ok => "ok",
            SessionStatus::CleanupFallback => "cleanup_fallback",
            SessionStatus::TranscribeFailed => "transcribe_failed",
            SessionStatus::Cancelled => "cancelled",
        }
    }

    // Inherent `from_str` (not `std::str::FromStr`): it returns the crate's
    // `Result<Self>` (`AppError::Sqlite`) so call sites can `?` on a column
    // decode without a separate `Err` associated type or a trait import.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "ok" => SessionStatus::Ok,
            "cleanup_fallback" => SessionStatus::CleanupFallback,
            "transcribe_failed" => SessionStatus::TranscribeFailed,
            "cancelled" => SessionStatus::Cancelled,
            other => {
                return Err(AppError::Sqlite(format!(
                    "invalid sessions.status: {other:?}"
                )))
            }
        })
    }

    /// FR-G7.5.d: only `ok` / `cleanup_fallback` sessions are correctable.
    pub fn is_correctable(self) -> bool {
        matches!(self, SessionStatus::Ok | SessionStatus::CleanupFallback)
    }
}

/// `sessions.mode` (spec § 7).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionMode {
    Clipboard,
    Shell,
    Serve,
}

impl SessionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionMode::Clipboard => "clipboard",
            SessionMode::Shell => "shell",
            SessionMode::Serve => "serve",
        }
    }

    // Inherent `from_str` (not `std::str::FromStr`): it returns the crate's
    // `Result<Self>` (`AppError::Sqlite`) so call sites can `?` on a column
    // decode without a separate `Err` associated type or a trait import.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "clipboard" => SessionMode::Clipboard,
            "shell" => SessionMode::Shell,
            "serve" => SessionMode::Serve,
            other => {
                return Err(AppError::Sqlite(format!("invalid sessions.mode: {other:?}")))
            }
        })
    }
}

impl From<crate::domain::ids::Mode> for SessionMode {
    fn from(m: crate::domain::ids::Mode) -> Self {
        match m {
            crate::domain::ids::Mode::Clipboard => SessionMode::Clipboard,
            crate::domain::ids::Mode::Shell => SessionMode::Shell,
            crate::domain::ids::Mode::Serve => SessionMode::Serve,
        }
    }
}

/// `correction_attempts.status` (spec § 7).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AttemptStatus {
    Ok,
    TranscribeFailed,
    CleanupFailed,
    Cancelled,
}

impl AttemptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptStatus::Ok => "ok",
            AttemptStatus::TranscribeFailed => "transcribe_failed",
            AttemptStatus::CleanupFailed => "cleanup_failed",
            AttemptStatus::Cancelled => "cancelled",
        }
    }

    // Inherent `from_str` (not `std::str::FromStr`): it returns the crate's
    // `Result<Self>` (`AppError::Sqlite`) so call sites can `?` on a column
    // decode without a separate `Err` associated type or a trait import.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "ok" => AttemptStatus::Ok,
            "transcribe_failed" => AttemptStatus::TranscribeFailed,
            "cleanup_failed" => AttemptStatus::CleanupFailed,
            "cancelled" => AttemptStatus::Cancelled,
            other => {
                return Err(AppError::Sqlite(format!(
                    "invalid correction_attempts.status: {other:?}"
                )))
            }
        })
    }
}

/// `correction_attempts.instructions_source` (spec § 7). Includes the
/// attempt-only `DictatedAborted` value (successful `corrections` rows can only
/// be typed or dictated).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AttemptSource {
    Typed,
    Dictated,
    DictatedAborted,
}

impl AttemptSource {
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptSource::Typed => "typed",
            AttemptSource::Dictated => "dictated",
            AttemptSource::DictatedAborted => "dictated_aborted",
        }
    }

    // Inherent `from_str` (not `std::str::FromStr`): it returns the crate's
    // `Result<Self>` (`AppError::Sqlite`) so call sites can `?` on a column
    // decode without a separate `Err` associated type or a trait import.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "typed" => AttemptSource::Typed,
            "dictated" => AttemptSource::Dictated,
            "dictated_aborted" => AttemptSource::DictatedAborted,
            other => {
                return Err(AppError::Sqlite(format!(
                    "invalid correction_attempts.instructions_source: {other:?}"
                )))
            }
        })
    }
}

/// `corrections.instructions_source` (spec § 7). Narrower than
/// [`AttemptSource`]: a successful revision is only typed or dictated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CorrectionSource {
    Typed,
    Dictated,
}

impl CorrectionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            CorrectionSource::Typed => "typed",
            CorrectionSource::Dictated => "dictated",
        }
    }

    // Inherent `from_str` (not `std::str::FromStr`): it returns the crate's
    // `Result<Self>` (`AppError::Sqlite`) so call sites can `?` on a column
    // decode without a separate `Err` associated type or a trait import.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "typed" => CorrectionSource::Typed,
            "dictated" => CorrectionSource::Dictated,
            other => {
                return Err(AppError::Sqlite(format!(
                    "invalid corrections.instructions_source: {other:?}"
                )))
            }
        })
    }
}

/// A row of the `sessions` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: i64,
    pub created_at: i64,
    pub project_id: Option<String>,
    pub status: SessionStatus,
    pub raw_text: Option<String>,
    pub clean_text: Option<String>,
    pub duration_ms: i64,
    pub transcription_model: String,
    pub cleanup_model: Option<String>,
    pub mode: SessionMode,
    pub cleanup_fallback: bool,
    pub config_snapshot_json: Option<String>,
    pub prompt_inputs_json: Option<String>,
    pub error_message: Option<String>,
}

/// A row of the `correction_attempts` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorrectionAttempt {
    pub id: i64,
    pub session_id: i64,
    pub started_at: i64,
    pub status: AttemptStatus,
    pub instructions_source: AttemptSource,
    pub instructions: Option<String>,
    pub error_message: Option<String>,
}

/// A row of the `corrections` table (successful revisions only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Correction {
    pub id: i64,
    pub session_id: i64,
    pub correction_attempt_id: i64,
    pub created_at: i64,
    pub instructions: String,
    pub instructions_source: CorrectionSource,
    pub revised_clean_text: String,
    pub cleanup_model: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_status_roundtrips_and_matches_check() {
        for st in [
            SessionStatus::Ok,
            SessionStatus::CleanupFallback,
            SessionStatus::TranscribeFailed,
            SessionStatus::Cancelled,
        ] {
            assert_eq!(SessionStatus::from_str(st.as_str()).unwrap(), st);
        }
        assert!(SessionStatus::from_str("cleanup_failed").is_err()); // that's an attempt status
    }

    #[test]
    fn attempt_status_distinct_from_session_status() {
        // attempts have cleanup_failed; sessions have cleanup_fallback.
        assert_eq!(AttemptStatus::from_str("cleanup_failed").unwrap(), AttemptStatus::CleanupFailed);
        assert!(AttemptStatus::from_str("cleanup_fallback").is_err());
    }

    #[test]
    fn mode_roundtrips() {
        for m in [SessionMode::Clipboard, SessionMode::Shell, SessionMode::Serve] {
            assert_eq!(SessionMode::from_str(m.as_str()).unwrap(), m);
        }
        assert!(SessionMode::from_str("file").is_err());
    }

    #[test]
    fn attempt_source_has_dictated_aborted_but_correction_source_does_not() {
        assert_eq!(
            AttemptSource::from_str("dictated_aborted").unwrap(),
            AttemptSource::DictatedAborted
        );
        assert!(CorrectionSource::from_str("dictated_aborted").is_err());
        for s in [CorrectionSource::Typed, CorrectionSource::Dictated] {
            assert_eq!(CorrectionSource::from_str(s.as_str()).unwrap(), s);
        }
    }

    #[test]
    fn correctable_only_ok_or_fallback() {
        assert!(SessionStatus::Ok.is_correctable());
        assert!(SessionStatus::CleanupFallback.is_correctable());
        assert!(!SessionStatus::TranscribeFailed.is_correctable());
        assert!(!SessionStatus::Cancelled.is_correctable());
    }

    #[test]
    fn domain_mode_maps_to_session_mode() {
        assert_eq!(SessionMode::from(crate::domain::ids::Mode::Serve), SessionMode::Serve);
    }
}
