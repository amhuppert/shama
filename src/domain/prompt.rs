//! Prompt inputs persisted with each session.
//!
//! Serialized into `sessions.prompt_inputs_json` (spec § 7). Shape pinned by
//! spec § 6 ("Prompt inputs persisted with each session"). Correction
//! (FR-G7.5.a) re-reads the persisted transcription inputs so dictated refinement
//! instructions reuse the original session's vocabulary.

use serde::{Deserialize, Serialize};

/// The exact prompt strings handed to the backends for one recording, captured
/// by value for reproducibility and diagnostics.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize, Default)]
pub struct PersistedPromptInputs {
    /// The sentence describing the recording, if one was sent. Rows written
    /// before keywords existed carry their vocabulary here instead.
    #[serde(default)]
    pub transcription_prompt: Option<String>,
    /// Literal terms sent as `keywords[]` (FR-G7.5.a).
    #[serde(default)]
    pub transcription_keywords: Vec<String>,
    /// `--system-prompt` body handed to the Claude CLI.
    #[serde(default)]
    pub cleanup_system_prompt: String,
    /// `-p` prompt body handed to the Claude CLI.
    #[serde(default)]
    pub cleanup_prompt: String,
    /// Serialized `RecordingConfigSnapshot` echo, when retained.
    #[serde(default)]
    pub config_snapshot_json: Option<serde_json::Value>,
    /// Free-form diagnostic strings (e.g. saturation counts, truncation notes).
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_through_json() {
        let p = PersistedPromptInputs {
            transcription_prompt: Some("Someone dictating a title.".into()),
            transcription_keywords: vec!["Shama".into()],
            cleanup_system_prompt: "sys".into(),
            cleanup_prompt: "clean this".into(),
            config_snapshot_json: Some(serde_json::json!({"k": 1})),
            diagnostics: vec!["saturated:3".into()],
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: PersistedPromptInputs = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }

    #[test]
    fn legacy_row_without_transcription_prompt_parses() {
        // FR-G7.5.a: legacy rows may lack a vocabulary prompt.
        let json = r#"{"cleanup_system_prompt":"s","cleanup_prompt":"c"}"#;
        let p: PersistedPromptInputs = serde_json::from_str(json).unwrap();
        assert!(p.transcription_prompt.is_none());
        assert!(p.transcription_keywords.is_empty());
        assert!(p.diagnostics.is_empty());
    }
}
