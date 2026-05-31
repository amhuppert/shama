//! Domain model: identifiers, phase state, commands, events, and by-value
//! snapshots/jobs shared across every layer.
//!
//! Module layout pinned by `ARCHITECTURE.md`. Submodules colocate their own
//! unit tests; this file only re-exports.

pub mod commands;
pub mod events;
pub mod ids;
pub mod job;
pub mod prompt;
pub mod snapshot;
pub mod state;

pub use commands::{Command, ServeStatus, ServeTranscribe, ServeTranscribeResponse};
pub use events::{ErrorLevel, UiEvent, UI_EVENT_CHANNEL_CAPACITY};
pub use ids::{HotkeyId, HotkeySource, JobId, Mode, ProjectId, SessionId};
pub use job::{CorrectionJob, RecordingJob};
pub use prompt::PersistedPromptInputs;
pub use snapshot::{AudioFormat, FileSource, RecordingConfigSnapshot, ResolvedFileSnapshot};
pub use state::{AppState, Health, Phase};
