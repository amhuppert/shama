//! By-value config snapshots captured at recording time.
//!
//! A [`RecordingConfigSnapshot`] is serialized into `sessions.config_snapshot_json`
//! (spec § 7) so corrections (FR-G7.4) reproduce the exact prompt inputs even if
//! `voice.json` is later edited. Signatures pinned by `ARCHITECTURE.md`
//! ("domain/snapshot.rs").

use serde::{Deserialize, Serialize};

/// Where a resolved `voice.json` file entry came from.
///
/// Per spec § 4.0.4 the resident GUI reduces the TS CLI's four-variant source
/// set to just `Global | Local`; per-recording overrides (`Specified` / `Cli`)
/// are not present. A new variant would be added only when a future feature
/// needs per-recording overrides.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileSource {
    /// `~/.voice/voice.json`.
    Global,
    /// The active project's `voice.json`.
    Local,
}

/// A single resolved context/vocabulary/instructions file, captured by value.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ResolvedFileSnapshot {
    /// Expanded, canonicalized-when-present absolute path.
    pub path: String,
    /// Whether the entry came from the global or local layer.
    pub source: FileSource,
    /// File contents captured by value (§ 4.0.4), subject to the § 5.4 /
    /// FR-G5.12 size caps. `None` if the file did not exist at capture time.
    pub contents: Option<String>,
    /// Set when `contents` was truncated by a size cap (FR-G5.12).
    #[serde(default)]
    pub content_truncated: bool,
}

/// The audio format a recording was captured/normalized to.
///
/// V1 always normalizes to OpenAI's required 16 kHz / mono / 16-bit PCM WAV
/// (FR-G5.1), but the snapshot records it explicitly for diagnostics and so a
/// future format change is auditable in history.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
}

impl AudioFormat {
    /// The locked OpenAI transcription target format (FR-G5.1).
    pub const OPENAI_PCM16_16K_MONO: AudioFormat = AudioFormat {
        sample_rate_hz: 16_000,
        channels: 1,
        bits_per_sample: 16,
    };
}

impl Default for AudioFormat {
    fn default() -> Self {
        AudioFormat::OPENAI_PCM16_16K_MONO
    }
}

/// The fully-resolved per-recording configuration, captured by value.
///
/// This is the output of the § 4.0.4 resolution algorithm (implemented in L1
/// `projects/resolve.rs`) and the input to both transcription and cleanup
/// backends. Serializing it lets corrections reproduce the original prompt set.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize, Default)]
pub struct RecordingConfigSnapshot {
    /// Resolved `voice.json` path used to build this snapshot, if any. Set even
    /// for one-off `serve` `projectPath` requests that do not match a
    /// registered project (FR-G10.6).
    #[serde(default)]
    pub voice_json_path: Option<String>,
    /// Display name for history detail (project name or serve-path hint).
    #[serde(default)]
    pub project_name: Option<String>,

    // --- Normal (clipboard) prompt set ---
    #[serde(default)]
    pub context_files: Vec<ResolvedFileSnapshot>,
    #[serde(default)]
    pub vocabulary_files: Vec<ResolvedFileSnapshot>,
    #[serde(default)]
    pub instructions_files: Vec<ResolvedFileSnapshot>,

    // --- Shell-mode prompt set (FR-G11.1) ---
    #[serde(default)]
    pub shell_context_files: Vec<ResolvedFileSnapshot>,
    #[serde(default)]
    pub shell_vocabulary_files: Vec<ResolvedFileSnapshot>,
    #[serde(default)]
    pub shell_instructions_files: Vec<ResolvedFileSnapshot>,

    // --- Resolved scalars (local-wins-over-global, § 4.0.4) ---
    #[serde(default)]
    pub claude_model: Option<String>,
    #[serde(default)]
    pub shell_claude_model: Option<String>,
    /// Effective max recording duration in ms after the § 4.0.3 precedence
    /// chain (`voice.json` → global → `settings.toml` → coded default).
    pub max_duration_ms: u64,
    /// Resolved per-recording feedback-sound flag (default `true`, matches the
    /// TS CLI). Passed to `FeedbackSoundBackend::play`.
    pub beep_enabled: bool,
    /// Resolved per-recording notification flag (subject to OS permission).
    pub notification_enabled: bool,

    /// Audio capture/normalization target.
    #[serde(default)]
    pub audio_format: AudioFormat,

    /// Set when any captured file was truncated, or total snapshot size hit the
    /// 4 MiB cap (FR-G5.12).
    #[serde(default)]
    pub content_truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_source_serializes_lowercase() {
        assert_eq!(
            serde_json::to_string(&FileSource::Global).unwrap(),
            "\"global\""
        );
        assert_eq!(
            serde_json::to_string(&FileSource::Local).unwrap(),
            "\"local\""
        );
    }

    #[test]
    fn snapshot_roundtrips_through_json() {
        let snap = RecordingConfigSnapshot {
            voice_json_path: Some("/x/voice.json".into()),
            claude_model: Some("claude-sonnet-4-5".into()),
            max_duration_ms: 300_000,
            beep_enabled: true,
            notification_enabled: true,
            vocabulary_files: vec![ResolvedFileSnapshot {
                path: "/x/vocab.txt".into(),
                source: FileSource::Local,
                contents: Some("Shama, egui".into()),
                content_truncated: false,
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&snap).unwrap();
        let back: RecordingConfigSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(snap, back);
    }

    #[test]
    fn openai_format_is_16k_mono_pcm16() {
        let f = AudioFormat::default();
        assert_eq!(f.sample_rate_hz, 16_000);
        assert_eq!(f.channels, 1);
        assert_eq!(f.bits_per_sample, 16);
    }

    #[test]
    fn missing_optional_keys_default_on_parse() {
        // A legacy/minimal snapshot with only the required scalars present.
        let json = r#"{"max_duration_ms":300000,"beep_enabled":true,"notification_enabled":false}"#;
        let snap: RecordingConfigSnapshot = serde_json::from_str(json).unwrap();
        assert!(snap.vocabulary_files.is_empty());
        assert_eq!(snap.audio_format, AudioFormat::default());
        assert!(!snap.content_truncated);
    }
}
