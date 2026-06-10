//! App-level configuration: `settings.toml` (operational tunables) and
//! `preferences.toml` (user-facing preferences), each with compiled-in defaults
//! for **every** tunable named in §§ 4.0.3, 5.5, 6, FR-G5.7, FR-G5.11, FR-G5.12,
//! FR-G7.5, FR-G10, and § 5.8.
//!
//! Load policy (§ 4.0.3): both files are read **once at startup**. On parse
//! failure the app falls back to compiled-in defaults and never panics; missing
//! keys are equivalent to absent (per-key defaults live here in code). The
//! parse error is reported to the caller so it can surface in the
//! Fix-dependencies panel.

pub mod paths;

pub use paths::{AppPaths, APP_DIR_NAME, BUNDLE_ID, KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};

use serde::{Deserialize, Serialize};
use std::path::Path;

// ===========================================================================
// settings.toml — operational tunables (never UI-mutable, § 4.0.3)
// ===========================================================================

/// `[recording]` — capture duration caps (FR-G5.7 / FR-G11.7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingSettings {
    /// Default normal-recording max duration (FR-G5.7). 300 s.
    pub max_duration_ms: u64,
    /// Shell-mode max duration (FR-G11.7). Defaults to the same value.
    pub shell_max_duration_ms: u64,
    /// In-memory WAV buffer threshold before spilling to a tempfile (§ 5.7).
    /// 16 MiB ≈ 8 min of 16 kHz mono i16.
    pub in_memory_threshold_bytes: usize,
    /// Sub-recording discard floor in captured ms (FR-G5.9). 300 ms.
    pub min_capture_ms: u64,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        RecordingSettings {
            max_duration_ms: 300_000,
            shell_max_duration_ms: 300_000,
            in_memory_threshold_bytes: 16 * 1024 * 1024,
            min_capture_ms: 300,
        }
    }
}

/// `[transcription]` — OpenAI request timeouts & retry policy (FR-G5.11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptionSettings {
    /// TCP + TLS connect timeout. 10 s.
    pub connect_timeout_ms: u64,
    /// Total request timeout (upload + transcription). 120 s.
    pub total_timeout_ms: u64,
    /// Retry count on 5xx/408/429. Default 1.
    pub retry_attempts: u32,
    /// Jittered backoff before a retry. 500 ms.
    pub retry_backoff_ms: u64,
}

impl Default for TranscriptionSettings {
    fn default() -> Self {
        TranscriptionSettings {
            connect_timeout_ms: 10_000,
            total_timeout_ms: 120_000,
            retry_attempts: 1,
            retry_backoff_ms: 500,
        }
    }
}

/// `[cleanup]` — Claude CLI subprocess policy (§ 6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupSettings {
    /// Cleanup subprocess timeout. 180 s (raised from historical 60 s, § 6).
    pub timeout_ms: u64,
    /// Grace period after SIGTERM before SIGKILL to the process group. 2 s.
    pub sigkill_after_ms: u64,
}

impl Default for CleanupSettings {
    fn default() -> Self {
        CleanupSettings {
            timeout_ms: 180_000,
            sigkill_after_ms: 2_000,
        }
    }
}

/// `[correction]` — dictated-instruction recording cap (FR-G7.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorrectionSettings {
    /// Max duration of a dictated refinement-instruction recording. 60 s.
    pub instruction_max_duration_ms: u64,
}

impl Default for CorrectionSettings {
    fn default() -> Self {
        CorrectionSettings {
            instruction_max_duration_ms: 60_000,
        }
    }
}

/// `[prompt]` — prompt-size budgets (FR-G5.12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptSettings {
    /// Transcription prompt hard cap after vocabulary assembly. 8 KiB.
    pub transcription_cap_bytes: usize,
    /// Cleanup prompt soft cap for argv transport (§ 6). 256 KiB.
    pub cleanup_argv_cap_bytes: usize,
    /// Per-file capture cap. 256 KiB.
    pub file_capture_cap_bytes: usize,
    /// Total per-snapshot capture cap. 4 MiB.
    pub snapshot_total_cap_bytes: usize,
}

impl Default for PromptSettings {
    fn default() -> Self {
        PromptSettings {
            transcription_cap_bytes: 8 * 1024,
            cleanup_argv_cap_bytes: 256 * 1024,
            file_capture_cap_bytes: 256 * 1024,
            snapshot_total_cap_bytes: 4 * 1024 * 1024,
        }
    }
}

/// `[serve]` — HTTP server config (FR-G10). Loopback-only by default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServeSettings {
    /// Server enabled by default (FR-G10.5) so it replaces TS `serve`.
    pub enabled: bool,
    /// Bind address. Default loopback `127.0.0.1` (FR-G10.4/FR-G10.4.a).
    pub bind_address: String,
    /// Bind port. Mirrors the TS CLI default `7880` (FR-G10.4).
    pub bind_port: u16,
    /// CORS allow-origin. Wildcard by default (FR-G10.3).
    pub cors_allow_origin: String,
    /// Verbose request/response tracing (redacted bodies). Off by default.
    pub verbose_logging: bool,
}

impl Default for ServeSettings {
    fn default() -> Self {
        ServeSettings {
            enabled: true,
            bind_address: "127.0.0.1".to_string(),
            bind_port: 7880,
            cors_allow_origin: "*".to_string(),
            verbose_logging: false,
        }
    }
}

impl ServeSettings {
    /// Whether the configured bind address is loopback / UDS (FR-G10.4.a).
    /// A non-loopback address triggers the "exposed beyond loopback" warning.
    pub fn is_loopback_bind(&self) -> bool {
        let a = self.bind_address.trim();
        a == "127.0.0.1" || a == "::1" || a == "localhost" || a.starts_with('/')
    }
}

/// `[main_thread_proxy]` — main-thread call deadlines (§ 5.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MainThreadProxySettings {
    /// Emit a `tracing` warning if a main-thread call exceeds this. 500 ms.
    pub warn_after_ms: u64,
    /// Hard timeout returning `MainThreadTimeout`. 2 s.
    pub hard_timeout_ms: u64,
}

impl Default for MainThreadProxySettings {
    fn default() -> Self {
        MainThreadProxySettings {
            warn_after_ms: 500,
            hard_timeout_ms: 2_000,
        }
    }
}

/// `[registry]` — project registry polling (FR-G4.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegistrySettings {
    /// mtime poll interval while idle. 5 s.
    pub poll_interval_ms: u64,
}

impl Default for RegistrySettings {
    fn default() -> Self {
        RegistrySettings {
            poll_interval_ms: 5_000,
        }
    }
}

/// `[logging]` — file-log rotation & redaction (§ 5.8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingSettings {
    /// Retained rolling log files. 7.
    pub max_files: usize,
    /// Log full prompt/transcript bodies instead of char counts. Off (§ 6).
    pub full_sensitive_payloads: bool,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        LoggingSettings {
            max_files: 7,
            full_sensitive_payloads: false,
        }
    }
}

/// The fully-parsed `settings.toml` with compiled-in defaults for every key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub recording: RecordingSettings,
    pub transcription: TranscriptionSettings,
    pub cleanup: CleanupSettings,
    pub correction: CorrectionSettings,
    pub prompt: PromptSettings,
    pub serve: ServeSettings,
    pub main_thread_proxy: MainThreadProxySettings,
    pub registry: RegistrySettings,
    pub logging: LoggingSettings,
}

// ===========================================================================
// preferences.toml — user-facing preferences (§ 4.0.3)
// ===========================================================================

/// Retention policy mode (`preferences.toml` `[retention] mode`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RetentionMode {
    /// Keep all history (default).
    #[default]
    Forever,
    /// Delete sessions older than `max_age_days`.
    Age,
    /// Keep only the most recent `max_sessions`.
    Count,
}

/// `[retention]` — history retention policy (§ 7 "History retention").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionPreferences {
    pub mode: RetentionMode,
    /// Used when `mode = age`.
    pub max_age_days: Option<u32>,
    /// Used when `mode = count`.
    pub max_sessions: Option<u64>,
}

impl Default for RetentionPreferences {
    fn default() -> Self {
        RetentionPreferences {
            mode: RetentionMode::Forever,
            max_age_days: None,
            max_sessions: None,
        }
    }
}

/// The fully-parsed `preferences.toml` with compiled-in defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub retention: RetentionPreferences,
    /// Default active project id used when no `last_active_project_id` is set.
    pub default_project_id: Option<String>,
    /// User notification preference (subject to OS permission). Default true.
    pub notifications_enabled: bool,
    /// Whether the plaintext-history disclosure has been acknowledged (§ 7).
    pub plaintext_disclosure_acknowledged: bool,
}

// `Default` is implemented by hand (not derived) because `#[serde(default)]`
// fills keys missing from a partial `preferences.toml` via `Default::default()`
// — a derived impl would set `notifications_enabled = false`, silently turning
// notifications off for any user-edited partial file.
impl Default for Preferences {
    fn default() -> Self {
        Self::defaults()
    }
}

impl Preferences {
    /// Compiled-in default preferences (notifications on, retention forever).
    pub fn defaults() -> Self {
        Preferences {
            retention: RetentionPreferences::default(),
            default_project_id: None,
            notifications_enabled: true,
            plaintext_disclosure_acknowledged: false,
        }
    }
}

// ===========================================================================
// AppConfig — bundles parsed Settings + Preferences and the load diagnostics
// ===========================================================================

/// Outcome of loading a single TOML config file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadStatus {
    /// File parsed cleanly.
    Loaded,
    /// File absent → coded defaults used (not an error, § 4.0.3).
    Missing,
    /// Parse failure → coded defaults used; message surfaced to Fix-deps.
    ParseError(String),
}

/// The merged app configuration plus per-file load diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppConfig {
    pub settings: Settings,
    pub preferences: Preferences,
    /// Load status for `settings.toml`.
    pub settings_status: LoadStatus,
    /// Load status for `preferences.toml`.
    pub preferences_status: LoadStatus,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            settings: Settings::default(),
            preferences: Preferences::defaults(),
            settings_status: LoadStatus::Missing,
            preferences_status: LoadStatus::Missing,
        }
    }
}

impl AppConfig {
    /// Load both TOML files from the given paths, applying compiled-in defaults
    /// for missing files/keys and falling back to defaults (never panicking) on
    /// parse error (§ 4.0.3).
    pub fn load(paths: &AppPaths) -> Self {
        let (settings, settings_status) =
            load_toml::<Settings>(&paths.settings_toml(), Settings::default());
        let (preferences, preferences_status) =
            load_toml::<Preferences>(&paths.preferences_toml(), Preferences::defaults());
        AppConfig {
            settings,
            preferences,
            settings_status,
            preferences_status,
        }
    }

    /// True if either file failed to parse (drives a Fix-deps entry).
    pub fn has_parse_error(&self) -> bool {
        matches!(self.settings_status, LoadStatus::ParseError(_))
            || matches!(self.preferences_status, LoadStatus::ParseError(_))
    }
}

/// Read+parse one TOML file. Absent → `(default, Missing)`; parse failure →
/// `(default, ParseError)`; success → `(parsed, Loaded)`. Never panics.
fn load_toml<T>(path: &Path, default: T) -> (T, LoadStatus)
where
    T: serde::de::DeserializeOwned,
{
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<T>(&text) {
            Ok(parsed) => (parsed, LoadStatus::Loaded),
            Err(e) => (default, LoadStatus::ParseError(e.to_string())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (default, LoadStatus::Missing),
        Err(e) => (default, LoadStatus::ParseError(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn paths_in(dir: &Path) -> AppPaths {
        AppPaths {
            config_dir: dir.to_path_buf(),
            data_dir: dir.to_path_buf(),
            logs_dir: dir.to_path_buf(),
            runtime_dir: PathBuf::from("/tmp/shama-test"),
        }
    }

    #[test]
    fn defaults_match_spec_tunables() {
        let s = Settings::default();
        // FR-G5.7 / FR-G11.7
        assert_eq!(s.recording.max_duration_ms, 300_000);
        assert_eq!(s.recording.shell_max_duration_ms, 300_000);
        // FR-G5.9
        assert_eq!(s.recording.min_capture_ms, 300);
        // FR-G5.11
        assert_eq!(s.transcription.connect_timeout_ms, 10_000);
        assert_eq!(s.transcription.total_timeout_ms, 120_000);
        assert_eq!(s.transcription.retry_attempts, 1);
        assert_eq!(s.transcription.retry_backoff_ms, 500);
        // § 6
        assert_eq!(s.cleanup.timeout_ms, 180_000);
        assert_eq!(s.cleanup.sigkill_after_ms, 2_000);
        // FR-G7.5
        assert_eq!(s.correction.instruction_max_duration_ms, 60_000);
        // FR-G5.12
        assert_eq!(s.prompt.transcription_cap_bytes, 8 * 1024);
        assert_eq!(s.prompt.cleanup_argv_cap_bytes, 256 * 1024);
        assert_eq!(s.prompt.file_capture_cap_bytes, 256 * 1024);
        assert_eq!(s.prompt.snapshot_total_cap_bytes, 4 * 1024 * 1024);
        // § 5.5
        assert_eq!(s.main_thread_proxy.warn_after_ms, 500);
        assert_eq!(s.main_thread_proxy.hard_timeout_ms, 2_000);
        // FR-G4.3
        assert_eq!(s.registry.poll_interval_ms, 5_000);
        // § 5.8
        assert_eq!(s.logging.max_files, 7);
        assert!(!s.logging.full_sensitive_payloads);
        // FR-G10
        assert!(s.serve.enabled);
        assert_eq!(s.serve.bind_address, "127.0.0.1");
        assert_eq!(s.serve.bind_port, 7880);
        assert_eq!(s.serve.cors_allow_origin, "*");
        assert!(s.serve.is_loopback_bind());
    }

    #[test]
    fn preference_defaults_are_user_friendly() {
        let p = Preferences::defaults();
        assert_eq!(p.retention.mode, RetentionMode::Forever);
        assert!(p.notifications_enabled);
        assert!(!p.plaintext_disclosure_acknowledged);
        assert!(p.default_project_id.is_none());
    }

    #[test]
    fn missing_files_yield_defaults_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = AppConfig::load(&paths_in(dir.path()));
        assert_eq!(cfg.settings_status, LoadStatus::Missing);
        assert_eq!(cfg.preferences_status, LoadStatus::Missing);
        assert_eq!(cfg.settings, Settings::default());
        assert!(!cfg.has_parse_error());
    }

    #[test]
    fn partial_toml_keeps_other_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.toml"),
            "[serve]\nbind_port = 9000\nenabled = false\n",
        )
        .unwrap();
        let cfg = AppConfig::load(&paths_in(dir.path()));
        assert_eq!(cfg.settings_status, LoadStatus::Loaded);
        assert_eq!(cfg.settings.serve.bind_port, 9000);
        assert!(!cfg.settings.serve.enabled);
        // A key not present keeps its coded default.
        assert_eq!(cfg.settings.cleanup.timeout_ms, 180_000);
        assert_eq!(cfg.settings.serve.bind_address, "127.0.0.1");
    }

    #[test]
    fn partial_preferences_toml_keeps_notifications_enabled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("preferences.toml"),
            "[retention]\nmode = \"forever\"\n",
        )
        .unwrap();
        let cfg = AppConfig::load(&paths_in(dir.path()));
        assert_eq!(cfg.preferences_status, LoadStatus::Loaded);
        // Keys absent from a partial file must keep the *spec* defaults
        // (`Preferences::defaults()`), not the derived zero-values.
        assert!(cfg.preferences.notifications_enabled);
        assert!(!cfg.preferences.plaintext_disclosure_acknowledged);
    }

    #[test]
    fn parse_failure_falls_back_to_defaults_without_panic() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.toml"), "this is = = not toml ][").unwrap();
        let cfg = AppConfig::load(&paths_in(dir.path()));
        assert!(matches!(cfg.settings_status, LoadStatus::ParseError(_)));
        assert!(cfg.has_parse_error());
        // Despite the error, settings equal the coded defaults.
        assert_eq!(cfg.settings, Settings::default());
    }

    #[test]
    fn non_loopback_bind_detected() {
        let s = ServeSettings {
            bind_address: "0.0.0.0".into(),
            ..Default::default()
        };
        assert!(!s.is_loopback_bind());
        let uds = ServeSettings {
            bind_address: "/tmp/shama.sock".into(),
            ..Default::default()
        };
        assert!(uds.is_loopback_bind());
    }

    #[test]
    fn retention_mode_parses_lowercase() {
        let p: Preferences =
            toml::from_str("[retention]\nmode = \"count\"\nmax_sessions = 50\n").unwrap();
        assert_eq!(p.retention.mode, RetentionMode::Count);
        assert_eq!(p.retention.max_sessions, Some(50));
    }
}
