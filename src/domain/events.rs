//! Discrete events the actor broadcasts to UI viewports.
//!
//! Shape pinned by spec § 5.6 and `ARCHITECTURE.md` ("events.rs"). Delivered on
//! a bounded `broadcast::Sender<UiEvent>` with capacity **256**. Events are
//! refresh *hints*; durable truth is SQLite + the `watch` state (§ 5.6).

use crate::history::models::SessionStatus;

/// Severity for [`UiEvent::Error`] and the notification surface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorLevel {
    Info,
    Warn,
    Error,
}

/// Discrete actor-to-UI events.
#[derive(Clone, PartialEq, Debug)]
pub enum UiEvent {
    /// A normal session was committed to history. `status` is the durable
    /// session status so the toast picks success vs cleanup-fallback styling
    /// from the real outcome (not a Health heuristic).
    SessionCommitted {
        session_id: i64,
        status: SessionStatus,
        copied: bool,
    },
    /// A correction revision was committed.
    CorrectionCommitted {
        session_id: i64,
        correction_id: i64,
        copied: bool,
    },
    ResultUnsaved {
        text: String,
        copied: bool,
    },
    CorrectionAttemptFailed,
    HistoryRequested,
    HistoryChanged,
    /// A dictated refinement instruction finished transcribing (FR-G7.5). The
    /// `text` is the transcribed instruction; the UI injects it into the
    /// correction field for review/edit before Apply.
    DictationTranscribed {
        text: String,
    },
    /// The active project changed (tray radio or persistence hydrate).
    ActiveProjectChanged,
    /// An error/warning to surface (toast/notification + log).
    Error {
        level: ErrorLevel,
        message: String,
    },
}

/// Capacity of the `broadcast::Sender<UiEvent>` channel (spec § 5.6).
pub const UI_EVENT_CHANNEL_CAPACITY: usize = 256;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_capacity_is_256() {
        assert_eq!(UI_EVENT_CHANNEL_CAPACITY, 256);
    }

    #[test]
    fn events_are_clonable_and_comparable() {
        let a = UiEvent::SessionCommitted {
            session_id: 7,
            status: SessionStatus::Ok,
            copied: true,
        };
        assert_eq!(a.clone(), a);
        let e = UiEvent::Error {
            level: ErrorLevel::Warn,
            message: "x".into(),
        };
        assert_ne!(e, a);
    }
}
