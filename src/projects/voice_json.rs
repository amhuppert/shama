//! `voice.json` schema — parses **every** key in spec § 4.0.1.
//!
//! Per § 4.0.1, all current TS config keys are valid input to the Rust parser;
//! **unknown future keys are preserved** in [`VoiceJson::unknown`] for
//! diagnostics and ignored with a `tracing` warning. Parsing must never reject
//! a file for unknown keys (forward-compat), and never panics — a malformed
//! file surfaces as [`AppError::Config`] for the caller to log and skip
//! (FR-G4.8 "Missing or invalid `voice.json` marks the project unavailable").
//!
//! Several keys are parsed purely for compatibility and ignored by the resident
//! GUI (`hotkey`, `fileHotkey`, `shellHotkey`, `outputFile`, `autoInsert`,
//! `terminalOutputEnabled`); see [`VoiceJson::ignored_compat_keys`]. The schema
//! deliberately keeps the **camelCase** TS field names so existing `voice.json`
//! files parse unchanged (FR-G4.1: "No schema changes.").

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// A parsed `voice.json`. Field names mirror the TS `ConfigSchema` exactly
/// (camelCase) so existing files parse without migration (FR-G4.1).
///
/// All keys are optional here (unlike the TS schema, which applies defaults at
/// parse time): the resident GUI applies scalar defaults during *resolution*
/// (§ 4.0.4 / § 4.0.3 precedence chain), not at file-parse time, so it can tell
/// "unset" from "set to the default value" when layering global over local.
// NOTE: no `Eq` — `maxRecordingDuration` is an `f64` (TS schema uses a JSON
// number), and `f64` is not `Eq`. `PartialEq` is sufficient for tests/dedupe.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceJson {
    // --- Ignored-with-warning in the resident GUI (§ 4.0.1) ---
    /// Parsed; ignored (global OS hotkeys are app-level, not project-local).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    /// Parsed; ignored (file mode deferred).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_hotkey: Option<String>,
    /// Parsed; ignored (shell hotkeys are app-level).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_hotkey: Option<String>,
    /// Parsed; ignored (file mode deferred).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    /// Parsed; ignored (auto-insert deferred).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_insert: Option<bool>,
    /// Parsed; ignored in resident GUI mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_output_enabled: Option<bool>,

    // --- Supported file-list keys (accumulate across layers, § 4.0.4) ---
    /// Cleanup prompt context file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_file: Option<String>,
    /// Transcription + cleanup vocabulary file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary_file: Option<String>,
    /// Cleanup additional-instructions file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_file: Option<String>,
    /// Shell-mode cleanup context file (FR-G11.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_context_file: Option<String>,
    /// Shell-mode transcription + cleanup vocabulary file (FR-G11.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_vocabulary_file: Option<String>,
    /// Shell-mode cleanup additional-instructions file (FR-G11.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_instructions_file: Option<String>,

    // --- Supported scalar keys (local-wins-over-global, § 4.0.4) ---
    /// Cleanup model for normal dictation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_model: Option<String>,
    /// Cleanup model for shell mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_claude_model: Option<String>,
    /// Per-project feedback-sound flag (default true at resolution).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beep_enabled: Option<bool>,
    /// Per-project notification flag (subject to OS permission).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_enabled: Option<bool>,
    /// Per-project max recording duration in **seconds** (TS unit). Converted to
    /// ms during resolution (§ 4.0.3 precedence chain).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_recording_duration: Option<f64>,

    /// Any keys not recognized above, preserved verbatim for diagnostics and
    /// ignored with a warning (§ 4.0.1 "Unknown future keys are preserved …").
    /// `BTreeMap` keeps a stable order for reproducible diagnostics.
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

impl VoiceJson {
    /// Parse a `voice.json` document. Returns [`AppError::Config`] on invalid
    /// JSON (e.g. a key with the wrong type) so the caller can mark the project
    /// unavailable without crashing (FR-G4.8). Unknown keys never error.
    pub fn parse(text: &str) -> Result<VoiceJson> {
        serde_json::from_str(text).map_err(|e| AppError::Config(format!("invalid voice.json: {e}")))
    }

    /// The recognized-but-ignored compatibility keys present in this document
    /// (§ 4.0.1). The resolver logs a `tracing` warning naming each so a user
    /// who set, e.g., a project-local `hotkey` learns it has no effect.
    pub fn ignored_compat_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.hotkey.is_some() {
            keys.push("hotkey");
        }
        if self.file_hotkey.is_some() {
            keys.push("fileHotkey");
        }
        if self.shell_hotkey.is_some() {
            keys.push("shellHotkey");
        }
        if self.output_file.is_some() {
            keys.push("outputFile");
        }
        if self.auto_insert.is_some() {
            keys.push("autoInsert");
        }
        if self.terminal_output_enabled.is_some() {
            keys.push("terminalOutputEnabled");
        }
        keys
    }

    /// The unknown (future) keys present, for the § 4.0.1 ignore-with-warning
    /// diagnostic.
    pub fn unknown_keys(&self) -> Vec<&str> {
        self.unknown.keys().map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_documented_key_set() {
        let json = r#"{
            "hotkey": "F9",
            "fileHotkey": "F10",
            "shellHotkey": "F8",
            "contextFile": "ctx.md",
            "vocabularyFile": "vocab.txt",
            "instructionsFile": "instr.md",
            "shellContextFile": "sctx.md",
            "shellVocabularyFile": "svocab.txt",
            "shellInstructionsFile": "sinstr.md",
            "outputFile": "out.md",
            "claudeModel": "claude-sonnet-4-5",
            "shellClaudeModel": "claude-opus-4",
            "autoInsert": false,
            "beepEnabled": false,
            "notificationEnabled": true,
            "terminalOutputEnabled": false,
            "maxRecordingDuration": 120
        }"#;
        let v = VoiceJson::parse(json).unwrap();
        assert_eq!(v.hotkey.as_deref(), Some("F9"));
        assert_eq!(v.context_file.as_deref(), Some("ctx.md"));
        assert_eq!(v.vocabulary_file.as_deref(), Some("vocab.txt"));
        assert_eq!(v.shell_vocabulary_file.as_deref(), Some("svocab.txt"));
        assert_eq!(v.claude_model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(v.shell_claude_model.as_deref(), Some("claude-opus-4"));
        assert_eq!(v.beep_enabled, Some(false));
        assert_eq!(v.notification_enabled, Some(true));
        assert_eq!(v.max_recording_duration, Some(120.0));
        assert!(v.unknown.is_empty());
    }

    #[test]
    fn unknown_keys_are_preserved_not_rejected() {
        let json = r#"{"contextFile":"c.md","futureFeature":{"nested":1},"anotherNew":"x"}"#;
        let v = VoiceJson::parse(json).unwrap();
        assert_eq!(v.context_file.as_deref(), Some("c.md"));
        // Forward-compat: unknown keys captured, parse still succeeds.
        let mut keys = v.unknown_keys();
        keys.sort();
        assert_eq!(keys, vec!["anotherNew", "futureFeature"]);
        assert_eq!(v.unknown["anotherNew"], serde_json::json!("x"));
    }

    #[test]
    fn empty_document_is_all_none() {
        let v = VoiceJson::parse("{}").unwrap();
        assert_eq!(v, VoiceJson::default());
        assert!(v.ignored_compat_keys().is_empty());
        assert!(v.unknown_keys().is_empty());
    }

    #[test]
    fn ignored_compat_keys_lists_only_present_ones() {
        let json = r#"{"hotkey":"F9","outputFile":"o.md","autoInsert":true}"#;
        let v = VoiceJson::parse(json).unwrap();
        let mut keys = v.ignored_compat_keys();
        keys.sort();
        assert_eq!(keys, vec!["autoInsert", "hotkey", "outputFile"]);
    }

    #[test]
    fn invalid_json_is_config_error_not_panic() {
        let err = VoiceJson::parse("{ not json ]").unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn wrong_typed_known_key_is_config_error() {
        // contextFile must be a string; a number is a typed validation error.
        let err = VoiceJson::parse(r#"{"contextFile": 12345}"#).unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn roundtrips_omitting_none_fields() {
        let json = r#"{"contextFile":"c.md","claudeModel":"m"}"#;
        let v = VoiceJson::parse(json).unwrap();
        let out = serde_json::to_string(&v).unwrap();
        let back = VoiceJson::parse(&out).unwrap();
        assert_eq!(v, back);
        // None fields are not serialized, so no `"hotkey":null` noise.
        assert!(!out.contains("null"));
        assert!(!out.contains("hotkey"));
    }
}
