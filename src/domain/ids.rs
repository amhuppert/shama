//! Identifier and small enum types shared across the actor, stores, and UI.
//!
//! Signatures pinned by `ARCHITECTURE.md` ("domain/ids.rs"). These are imported
//! verbatim by downstream layers.

use serde::{Deserialize, Serialize};

/// Project identifier — matches `registry.toml` `[[project]].id` and the
/// `projects.id` SQLite column.
pub type ProjectId = String;

/// SQLite `sessions.id` rowid.
pub type SessionId = i64;

/// The four user-configurable global hotkeys (FR-G2.1). The full configurable
/// set is enumerated here; the persisted `app_meta.hotkeys_json` map always
/// carries an entry for every variant.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum HotkeyId {
    /// Start/stop normal recording (clipboard pipeline).
    RecordClipboard,
    /// Start/stop shell-command-mode recording (FR-G11).
    RecordShell,
    /// Open the correction window for the last session (FR-G7).
    CorrectLast,
    /// Open the history viewer (FR-G6).
    OpenHistory,
}

impl HotkeyId {
    /// All V1 hotkey ids, in stable enumeration order.
    pub const ALL: [HotkeyId; 4] = [
        HotkeyId::RecordClipboard,
        HotkeyId::RecordShell,
        HotkeyId::CorrectLast,
        HotkeyId::OpenHistory,
    ];

    /// Stable string key used in the `app_meta.hotkeys_json` binding map.
    pub fn as_key(self) -> &'static str {
        match self {
            HotkeyId::RecordClipboard => "record_clipboard",
            HotkeyId::RecordShell => "record_shell",
            HotkeyId::CorrectLast => "correct_last",
            HotkeyId::OpenHistory => "open_history",
        }
    }

    /// Parse a binding-map key back into a [`HotkeyId`].
    pub fn from_key(s: &str) -> Option<HotkeyId> {
        match s {
            "record_clipboard" => Some(HotkeyId::RecordClipboard),
            "record_shell" => Some(HotkeyId::RecordShell),
            "correct_last" => Some(HotkeyId::CorrectLast),
            "open_history" => Some(HotkeyId::OpenHistory),
            _ => None,
        }
    }
}

/// Opaque in-flight job identifier (a v4 UUID). Used to correlate pipeline
/// stages and cancellation tokens.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct JobId(pub uuid::Uuid);

impl JobId {
    /// Mint a fresh random job id.
    pub fn new() -> Self {
        JobId(uuid::Uuid::new_v4())
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for JobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Pipeline mode persisted in `sessions.mode`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Clipboard-output normal recording (hotkey or default).
    Clipboard,
    /// Shell-command-mode recording (FR-G11).
    Shell,
    /// HTTP-server-initiated recording (FR-G10).
    Serve,
}

/// What input source initiated a command. Lets the actor apply the right
/// "recording in progress" / "still processing" notification semantics.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotkeySource {
    Hotkey,
    Tray,
    Serve,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Clipboard => "clipboard",
            Mode::Shell => "shell",
            Mode::Serve => "serve",
        }
    }

    // Inherent `from_str` (not `std::str::FromStr`): it returns the crate's
    // `Result<Self>` (`crate::AppError::Sqlite`) so call sites can `?` on a column
    // decode without a separate `Err` associated type or a trait import.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> crate::Result<Self> {
        Ok(match s {
            "clipboard" => Mode::Clipboard,
            "shell" => Mode::Shell,
            "serve" => Mode::Serve,
            other => {
                return Err(crate::AppError::Sqlite(format!(
                    "invalid sessions.mode: {other:?}"
                )))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_key_roundtrips_for_all_ids() {
        for id in HotkeyId::ALL {
            assert_eq!(HotkeyId::from_key(id.as_key()), Some(id));
        }
    }

    #[test]
    fn unknown_hotkey_key_is_none() {
        assert_eq!(HotkeyId::from_key("project_switch"), None);
    }

    #[test]
    fn job_ids_are_unique() {
        assert_ne!(JobId::new(), JobId::new());
    }
}
