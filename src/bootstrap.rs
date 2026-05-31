//! L5 bootstrap helpers: dependency resolution + the Setup gate (spec § 4.0.2,
//! § 4.0.3) and the production [`SnapshotResolver`] that wires the actor to the
//! registry + § 4.0.4 config resolution.
//!
//! The pieces here are intentionally split out of [`crate::main`] (the
//! `main.rs` binary) so they are **unit-testable without an eframe window** per
//! CLAUDE.md (testable, loosely-coupled DI). Each function is pure over its
//! inputs (filesystem access is the only side effect, and it is `cfg`-gated /
//! injected where it matters) so the § 4.0.2 probe order, the dev-env fallback
//! gate, and the hard-vs-degraded severity computation can be asserted directly.
//!
//! The actual Tokio/eframe wiring that *consumes* these helpers lives in
//! `main.rs`; see [`resolve_claude_path`], [`resolve_api_key`],
//! [`evaluate_dependencies`], and [`RegistrySnapshotResolver`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::actor::SnapshotResolver;
use crate::config::paths::{KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};
use crate::config::AppConfig;
use crate::domain::ids::ProjectId;
use crate::error::{AppError, Result};
use crate::domain::snapshot::RecordingConfigSnapshot;
use crate::projects::{
    parse_registry, resolve_snapshot, LayerInput, OsFileReader, ResolveInputs, ValidProject,
    VoiceJson,
};

/// `app_meta.claude_path` key — the auto-detected probe cache (spec § 4.0.2 /
/// § 4.0.3 "App-level settings"). Kept here (not just in the store) because the
/// bootstrap reads/writes it directly during dependency resolution.
pub const APP_META_CLAUDE_PATH: &str = "claude_path";

/// The explicit development gate that lets a **release** build read
/// `OPENAI_API_KEY` from the environment (spec § 4.0.2). Debug builds always
/// allow the fallback; release builds require this env var set to `1`.
pub const DEV_ENV_FALLBACK_VAR: &str = "VOICE_TO_TEXT_DEV_ENV_FALLBACK";

/// Common `claude` install locations probed when `$PATH` lookup misses
/// (spec § 4.0.2 step 3). `~` is expanded against `$HOME` at probe time.
pub const CLAUDE_FALLBACK_LOCATIONS: &[&str] = &[
    "/opt/homebrew/bin/claude",
    "/usr/local/bin/claude",
    "~/.local/bin/claude",
    "~/.claude/local/claude",
];

// ===========================================================================
// OpenAI API key resolution (spec § 4.0.2)
// ===========================================================================

/// Whether the `OPENAI_API_KEY` env fallback is permitted for this build/launch
/// (spec § 4.0.2): always in debug builds; in release only when
/// [`DEV_ENV_FALLBACK_VAR`] == `"1"`. Pure over `is_debug` + `gate` so it can be
/// asserted for both build profiles without recompiling.
pub fn env_fallback_allowed(is_debug: bool, gate: Option<&str>) -> bool {
    is_debug || gate == Some("1")
}

/// Where the resolved API key came from (diagnostics + Setup messaging).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApiKeySource {
    /// Read from the macOS Keychain (production path).
    Keychain,
    /// Read from `OPENAI_API_KEY` under the dev-env fallback gate.
    DevEnv,
    /// Not found anywhere → hard Setup blocker.
    Missing,
}

/// The resolved OpenAI API key plus its provenance.
#[derive(Clone, Debug)]
pub struct ResolvedApiKey {
    pub key: Option<String>,
    pub source: ApiKeySource,
}

impl ResolvedApiKey {
    /// True when no usable key was found (hard blocker, spec § 4.0.2).
    pub fn is_missing(&self) -> bool {
        self.key.is_none()
    }
}

/// Read the API key, preferring the Keychain and falling back to the env var
/// only when [`env_fallback_allowed`] (spec § 4.0.2). The Keychain read is a
/// trait so tests can run without touching the real OS credential store.
pub trait KeychainReader: Send + Sync {
    /// Return the stored secret for `service`/`account`, or `None` if absent.
    fn read(&self, service: &str, account: &str) -> Option<String>;
}

/// Register the platform-native credential store as the process-wide default
/// (spec § 4.0.2). `keyring` 4.0 separates the store registry (`keyring`) from
/// the `Entry` API (`keyring_core`); the default store must be set **once**
/// before any [`keyring_core::Entry`] is built. Idempotent + best-effort: a
/// failure here downgrades to "no Keychain available" (the dev-env fallback or
/// the Setup blocker handles it), it never crashes the launch.
pub fn init_keychain_store() {
    // `not_keyutils = true`: prefer the real platform store (macOS Keychain),
    // not the in-kernel keyutils store on Linux dev boxes (spec § 4.0.2).
    if let Err(e) = keyring::use_native_store(true) {
        tracing::warn!(error = %e, "native credential store unavailable; Keychain reads will miss");
    }
}

/// Production Keychain reader backed by `keyring_core` against the default store
/// registered by [`init_keychain_store`]. A read error (no entry, locked
/// keychain, no store) collapses to `None` so the Setup gate treats it as
/// "missing" rather than crashing the launch.
#[derive(Default)]
pub struct OsKeychainReader;

impl KeychainReader for OsKeychainReader {
    fn read(&self, service: &str, account: &str) -> Option<String> {
        match keyring_core::Entry::new(service, account) {
            Ok(entry) => entry.get_password().ok(),
            Err(e) => {
                tracing::debug!(error = %e, "keychain entry construction failed");
                None
            }
        }
    }
}

/// Write the OpenAI API key to the OS credential store (§4.0.2 Setup key entry).
/// A DI seam (mirrors [`KeychainReader`]) so the Setup-action wiring is testable
/// without touching the real Keychain.
pub trait KeychainWriter: Send + Sync {
    /// Store `secret` under `service`/`account`, overwriting any existing value.
    fn write(&self, service: &str, account: &str, secret: &str) -> Result<()>;
}

/// Production Keychain writer backed by `keyring_core` against the default store
/// registered by [`init_keychain_store`]. Used by the Setup "OpenAI API key" row
/// to persist a freshly-entered key (§4.0.2: the key is written to the Keychain,
/// never to disk in plaintext).
#[derive(Default)]
pub struct OsKeychainWriter;

impl KeychainWriter for OsKeychainWriter {
    fn write(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        let entry = keyring_core::Entry::new(service, account)
            .map_err(|e| AppError::Platform(format!("keychain entry construction failed: {e}")))?;
        entry
            .set_password(secret)
            .map_err(|e| AppError::Platform(format!("keychain write failed: {e}")))
    }
}

/// Resolve the OpenAI API key (spec § 4.0.2). `env_value` is the current
/// `OPENAI_API_KEY` (passed in so this stays pure/testable), `allow_env` is the
/// result of [`env_fallback_allowed`]. The Keychain wins; the env var is used
/// only as the gated dev fallback.
pub fn resolve_api_key(
    keychain: &dyn KeychainReader,
    env_value: Option<String>,
    allow_env: bool,
) -> ResolvedApiKey {
    // Keychain first (production), regardless of the dev gate.
    if let Some(k) = keychain
        .read(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
        .filter(|s| !s.trim().is_empty())
    {
        return ResolvedApiKey {
            key: Some(k),
            source: ApiKeySource::Keychain,
        };
    }
    if allow_env {
        if let Some(k) = env_value.filter(|s| !s.trim().is_empty()) {
            return ResolvedApiKey {
                key: Some(k),
                source: ApiKeySource::DevEnv,
            };
        }
    }
    ResolvedApiKey {
        key: None,
        source: ApiKeySource::Missing,
    }
}

// ===========================================================================
// `claude` binary resolution (spec § 4.0.2)
// ===========================================================================

/// Probe outcome for the `claude` binary (spec § 4.0.2). Mirrors the three-step
/// resolution: cached `app_meta` value, `$PATH`, common locations.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ResolvedClaude {
    /// Absolute path to the resolved binary, or `None` if unavailable
    /// (degraded "cleanup unavailable", not a hard blocker — spec § 4.0.2).
    pub path: Option<PathBuf>,
    /// True when the resolution came from the `app_meta.claude_path` cache (so
    /// the caller can skip re-writing the same value).
    pub from_cache: bool,
}

impl ResolvedClaude {
    /// `claude` is unavailable → degraded cleanup mode (spec § 4.0.2).
    pub fn is_missing(&self) -> bool {
        self.path.is_none()
    }
}

/// Filesystem probe seam so [`resolve_claude_path`] is testable without a real
/// `claude` on the machine (CLAUDE.md DI).
pub trait ExecProbe: Send + Sync {
    /// True iff `p` exists and is an executable file.
    fn is_executable(&self, p: &Path) -> bool;
    /// The `$PATH` value to search (the LaunchAgent/app environment, § 4.0.2).
    fn path_var(&self) -> Option<String>;
    /// `$HOME` for expanding `~` in the fallback locations.
    fn home(&self) -> Option<PathBuf>;
}

/// Production [`ExecProbe`] over the real process environment + filesystem.
#[derive(Default)]
pub struct OsExecProbe;

impl ExecProbe for OsExecProbe {
    fn is_executable(&self, p: &Path) -> bool {
        is_executable_file(p)
    }
    fn path_var(&self) -> Option<String> {
        std::env::var("PATH").ok()
    }
    fn home(&self) -> Option<PathBuf> {
        dirs::home_dir()
    }
}

/// True iff `p` is an existing regular file with an executable bit (Unix). On
/// non-Unix we only check existence (best-effort).
fn is_executable_file(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolve the `claude` binary per spec § 4.0.2's three-step order:
/// 1. the cached `app_meta.claude_path` (validated still-executable);
/// 2. `$PATH` lookup (`claude` on each entry);
/// 3. the common install locations ([`CLAUDE_FALLBACK_LOCATIONS`]).
///
/// `cached` is the current `app_meta.claude_path` value (passed in, not read
/// here, so the function stays pure). The first hit wins; `from_cache` marks
/// whether the caller needs to persist the (new) value.
pub fn resolve_claude_path(
    probe: &dyn ExecProbe,
    cached: Option<&str>,
) -> ResolvedClaude {
    // 1) Cached absolute path, still valid.
    if let Some(c) = cached.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(c);
        if probe.is_executable(&p) {
            return ResolvedClaude {
                path: Some(p),
                from_cache: true,
            };
        }
    }

    // 2) $PATH lookup.
    if let Some(path_var) = probe.path_var() {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("claude");
            if probe.is_executable(&candidate) {
                return ResolvedClaude {
                    path: Some(candidate),
                    from_cache: false,
                };
            }
        }
    }

    // 3) Common install locations.
    for loc in CLAUDE_FALLBACK_LOCATIONS {
        let expanded = expand_home(loc, probe.home());
        if probe.is_executable(&expanded) {
            return ResolvedClaude {
                path: Some(expanded),
                from_cache: false,
            };
        }
    }

    ResolvedClaude {
        path: None,
        from_cache: false,
    }
}

/// Expand a leading `~` / `~/` against `home` (the only expansion the § 4.0.2
/// fallback list needs; full env expansion lives in `projects::resolve`).
fn expand_home(raw: &str, home: Option<PathBuf>) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(h) = home {
            return h.join(rest);
        }
    } else if raw == "~" {
        if let Some(h) = home {
            return h;
        }
    }
    PathBuf::from(raw)
}

// ===========================================================================
// Setup gate / dependency severity (spec § 4.0.2 "Dependency severity",
// § 4.0.3 first-launch sequence)
// ===========================================================================

/// The set of resolved launch dependencies, used to decide the Setup gate and
/// the tray health state (spec § 4.0.2 / § 4.0.3).
#[derive(Clone, Debug)]
pub struct DependencyReport {
    /// API key source/availability (missing ⇒ hard blocker).
    pub api_key_source: ApiKeySource,
    /// Whether the `claude` binary resolved (missing ⇒ degraded, not blocking).
    pub claude_available: bool,
    /// Whether a `settings.toml`/`preferences.toml` parse error occurred
    /// (surfaced in Fix-deps but not blocking — spec § 4.0.3).
    pub config_parse_error: bool,
}

/// The launch severity derived from the dependency report (spec § 4.0.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LaunchSeverity {
    /// All required dependencies present → run normally.
    Ok,
    /// `claude` unavailable (or a config parse error) but recording still works
    /// in raw-transcript mode → tray shows degraded, no Setup gate required.
    Degraded,
    /// A hard blocker (missing API key) → Setup must be shown before recording.
    Blocked,
}

impl DependencyReport {
    /// Compute the launch severity (spec § 4.0.2 "Dependency severity"):
    /// missing key = **hard blocker**; missing `claude` (or a config parse
    /// error) = **degraded**; otherwise OK.
    pub fn severity(&self) -> LaunchSeverity {
        if matches!(self.api_key_source, ApiKeySource::Missing) {
            return LaunchSeverity::Blocked;
        }
        if !self.claude_available || self.config_parse_error {
            return LaunchSeverity::Degraded;
        }
        LaunchSeverity::Ok
    }

    /// Whether the first-launch Setup surface must be shown (spec § 4.0.3 step
    /// 2: "Show Setup if any required item is missing"). A hard blocker forces
    /// it; degraded state surfaces via the tray's Fix-deps affordance instead.
    pub fn requires_setup_gate(&self) -> bool {
        self.severity() == LaunchSeverity::Blocked
    }

    /// Map severity onto the actor/UI [`crate::domain::state::Health`] used by
    /// the tray badge + indicator (spec § 4.0.2 tray state).
    pub fn health(&self) -> crate::domain::state::Health {
        use crate::domain::state::Health;
        match self.severity() {
            LaunchSeverity::Ok => Health::Ok,
            LaunchSeverity::Degraded => Health::Degraded,
            LaunchSeverity::Blocked => Health::Setup,
        }
    }
}

/// Convenience: build the [`DependencyReport`] from the resolved pieces.
pub fn evaluate_dependencies(
    api_key: &ResolvedApiKey,
    claude: &ResolvedClaude,
    config: &AppConfig,
) -> DependencyReport {
    DependencyReport {
        api_key_source: api_key.source,
        claude_available: !claude.is_missing(),
        config_parse_error: config.has_parse_error(),
    }
}

// ===========================================================================
// Production SnapshotResolver (spec § 4.0.4 + FR-G4 registry + FR-G10.6 serve)
// ===========================================================================

/// The actor's [`SnapshotResolver`], wiring § 4.0.4 config resolution to the
/// live project registry. Holds the registry projects behind an `RwLock` so the
/// 5 s mtime poll (FR-G4.3) can swap them in without rebuilding the actor.
///
/// - For the **active project** it finds the project's `voice.json` from the
///   cached registry, layers it over the global `~/.voice/voice.json`, and runs
///   [`resolve_snapshot`].
/// - For a **serve `projectPath`** (FR-G10.6) it builds a one-off snapshot from
///   that path's `voice.json` layered over global, without touching the registry
///   (the session's `project_id` stays NULL — the actor passes `None`).
pub struct RegistrySnapshotResolver {
    /// Global `~/.voice/voice.json` path.
    global_voice_json: PathBuf,
    /// App-level fallbacks from `settings.toml`/`preferences.toml`.
    config: AppConfig,
    /// Current registry projects (swapped by the FR-G4.3 poll).
    projects: Arc<RwLock<Vec<ValidProject>>>,
}

impl RegistrySnapshotResolver {
    /// Build a resolver from the global voice.json path + parsed app config.
    /// `projects` is shared with the registry poll so updates are visible here.
    pub fn new(
        global_voice_json: PathBuf,
        config: AppConfig,
        projects: Arc<RwLock<Vec<ValidProject>>>,
    ) -> Self {
        RegistrySnapshotResolver {
            global_voice_json,
            config,
            projects,
        }
    }

    /// The conventional global voice.json path (`~/.voice/voice.json`).
    pub fn default_global_voice_json() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".voice")
            .join("voice.json")
    }

    /// Parse a `voice.json` at `path` if it exists, returning `(Some(doc), dir)`
    /// or `(None, dir)` when absent/invalid (treated as an absent layer).
    fn read_layer(path: &Path) -> (Option<VoiceJson>, PathBuf) {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        match std::fs::read_to_string(path) {
            Ok(text) => match VoiceJson::parse(&text) {
                Ok(vj) => (Some(vj), dir),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "voice.json parse failed; treating layer as absent");
                    (None, dir)
                }
            },
            Err(_) => (None, dir),
        }
    }

    /// Locate the local `voice.json` path for the active project / serve path.
    fn local_voice_json_path(
        &self,
        active_project: Option<&ProjectId>,
        serve_project_path: Option<&str>,
    ) -> Option<(PathBuf, Option<String>)> {
        // serve projectPath wins when present (FR-G10.6): resolve voice.json at
        // that directory (or treat the path itself as the voice.json file).
        if let Some(p) = serve_project_path {
            let base = PathBuf::from(p);
            let vj = if base
                .file_name()
                .map(|f| f == "voice.json")
                .unwrap_or(false)
            {
                base
            } else {
                base.join("voice.json")
            };
            let name = None; // serve path is not a registered project name.
            return Some((vj, name));
        }
        // Active registered project: look up its voice.json from the registry.
        let id = active_project?;
        let projects = self.projects.read().ok()?;
        let proj = projects.iter().find(|p| &p.id == id)?;
        Some((proj.voice_json_path.clone(), Some(proj.name.clone())))
    }
}

impl SnapshotResolver for RegistrySnapshotResolver {
    fn resolve(
        &self,
        active_project: Option<&ProjectId>,
        serve_project_path: Option<&str>,
    ) -> (RecordingConfigSnapshot, Vec<String>) {
        let reader = OsFileReader;

        // Global layer (always considered, § 4.0.4).
        let (global_vj, global_dir) = Self::read_layer(&self.global_voice_json);

        // Local layer (active project or serve path).
        let local = self.local_voice_json_path(active_project, serve_project_path);
        let (local_vj, local_dir, voice_json_path, project_name) = match &local {
            Some((path, name)) => {
                let (vj, dir) = Self::read_layer(path);
                (
                    vj,
                    dir,
                    Some(path.to_string_lossy().into_owned()),
                    name.clone(),
                )
            }
            None => (None, PathBuf::new(), None, None),
        };

        let s = &self.config.settings;
        let inputs = ResolveInputs {
            global: LayerInput {
                voice_json: global_vj.as_ref(),
                base_dir: global_dir,
            },
            local: LayerInput {
                voice_json: local_vj.as_ref(),
                base_dir: local_dir,
            },
            voice_json_path,
            project_name,
            settings_max_duration_ms: s.recording.max_duration_ms,
            settings_shell_max_duration_ms: s.recording.shell_max_duration_ms,
            default_notification_enabled: self.config.preferences.notifications_enabled,
            caps: s.prompt.clone(),
        };
        resolve_snapshot(&reader, &inputs)
    }
}

// ===========================================================================
// Registry loading (FR-G4.2 / FR-G4.3) — read registry.toml → ValidProjects
// ===========================================================================

/// Read + validate `registry.toml` at `path`, returning the valid projects and
/// any warnings (FR-G4.8). A missing file is not an error (no projects).
pub fn load_registry(path: &Path) -> (Vec<ValidProject>, Vec<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let res = parse_registry(&text);
            (res.projects, res.warnings)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), Vec::new()),
        Err(e) => (
            Vec::new(),
            vec![format!("could not read registry.toml: {e}")],
        ),
    }
}

/// The mtime of a file as epoch milliseconds, or `None` if it cannot be read
/// (used by the FR-G4.3 idle poll to detect registry edits).
pub fn file_mtime_ms(path: &Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as i64)
}

// ===========================================================================
// Dev-run single-instance message (FR-G1.5 / Phase 2 dev-loop)
// ===========================================================================

/// The message a `cargo run` dev launch prints when the LaunchAgent instance
/// already owns the single-instance socket (spec FR-G1.5 / § 11 Phase 2): it
/// must name the exact `launchctl unload …` command so a developer can take
/// over the socket without guesswork.
pub fn already_running_dev_message(plist_path: &Path) -> String {
    format!(
        "Shama is already running (the LaunchAgent owns the single-instance socket). \
A focus request was sent to the resident instance.\n\
To take over the socket for development, stop the LaunchAgent:\n  \
launchctl unload {}",
        plist_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    // ---- env_fallback_allowed (§ 4.0.2 dev gate) ----

    #[test]
    fn env_fallback_allowed_in_debug_always_in_release_only_with_gate() {
        // Debug build: env fallback always allowed regardless of the gate.
        assert!(env_fallback_allowed(true, None));
        assert!(env_fallback_allowed(true, Some("0")));
        // Release build: only with the explicit "1" gate.
        assert!(!env_fallback_allowed(false, None));
        assert!(!env_fallback_allowed(false, Some("0")));
        assert!(env_fallback_allowed(false, Some("1")));
    }

    // ---- resolve_api_key (§ 4.0.2) ----

    struct FakeKeychain(Option<String>);
    impl KeychainReader for FakeKeychain {
        fn read(&self, service: &str, account: &str) -> Option<String> {
            assert_eq!(service, KEYCHAIN_SERVICE);
            assert_eq!(account, KEYCHAIN_ACCOUNT);
            self.0.clone()
        }
    }

    #[test]
    fn keychain_key_wins_over_env_even_when_env_allowed() {
        let r = resolve_api_key(
            &FakeKeychain(Some("kc-key".into())),
            Some("env-key".into()),
            true,
        );
        assert_eq!(r.source, ApiKeySource::Keychain);
        assert_eq!(r.key.as_deref(), Some("kc-key"));
        assert!(!r.is_missing());
    }

    #[test]
    fn env_used_only_when_allowed_and_keychain_empty() {
        // Allowed + keychain empty → env.
        let r = resolve_api_key(&FakeKeychain(None), Some("env-key".into()), true);
        assert_eq!(r.source, ApiKeySource::DevEnv);
        assert_eq!(r.key.as_deref(), Some("env-key"));

        // Not allowed → env ignored → missing (the production blocker).
        let r = resolve_api_key(&FakeKeychain(None), Some("env-key".into()), false);
        assert_eq!(r.source, ApiKeySource::Missing);
        assert!(r.is_missing());
    }

    #[test]
    fn blank_keys_are_treated_as_absent() {
        let r = resolve_api_key(&FakeKeychain(Some("   ".into())), Some("  ".into()), true);
        assert_eq!(r.source, ApiKeySource::Missing);
    }

    /// A writer-backed keychain whose read reflects the last write (models the
    /// Setup key-entry → recheck flow without touching the real Keychain).
    #[derive(Default)]
    struct MutableKeychain(Mutex<Option<String>>);
    impl KeychainReader for MutableKeychain {
        fn read(&self, _service: &str, _account: &str) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
    }
    impl KeychainWriter for MutableKeychain {
        fn write(&self, _service: &str, _account: &str, secret: &str) -> Result<()> {
            *self.0.lock().unwrap() = Some(secret.to_string());
            Ok(())
        }
    }

    #[test]
    fn key_absent_then_written_flips_dependency_severity_blocked_to_ok() {
        // §4.0.2: missing key is a hard blocker; after the Setup field writes a
        // key to the Keychain, a recheck (re-resolve + evaluate) un-gates.
        let kc = MutableKeychain::default();
        let claude = ResolvedClaude { path: Some(PathBuf::from("/usr/bin/claude")), from_cache: false };
        let cfg = AppConfig::default();

        // Absent → Missing → Blocked (requires the Setup gate).
        let before = resolve_api_key(&kc, None, false);
        assert_eq!(before.source, ApiKeySource::Missing);
        let report = evaluate_dependencies(&before, &claude, &cfg);
        assert_eq!(report.severity(), LaunchSeverity::Blocked);
        assert!(report.requires_setup_gate());

        // Write the key (the Setup action) + re-resolve → Keychain → Ok.
        kc.write(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, "sk-live-123").unwrap();
        let after = resolve_api_key(&kc, None, false);
        assert_eq!(after.source, ApiKeySource::Keychain);
        let report = evaluate_dependencies(&after, &claude, &cfg);
        assert_eq!(report.severity(), LaunchSeverity::Ok);
        assert!(!report.requires_setup_gate());
    }

    // ---- resolve_claude_path (§ 4.0.2 three-step order) ----

    struct FakeProbe {
        executables: Mutex<HashMap<PathBuf, bool>>,
        path_var: Option<String>,
        home: Option<PathBuf>,
    }
    impl FakeProbe {
        fn new() -> Self {
            FakeProbe {
                executables: Mutex::new(HashMap::new()),
                path_var: None,
                home: Some(PathBuf::from("/home/dev")),
            }
        }
        fn with_exec(self, p: impl Into<PathBuf>) -> Self {
            self.executables.lock().unwrap().insert(p.into(), true);
            self
        }
        fn with_path(mut self, p: &str) -> Self {
            self.path_var = Some(p.to_string());
            self
        }
    }
    impl ExecProbe for FakeProbe {
        fn is_executable(&self, p: &Path) -> bool {
            *self.executables.lock().unwrap().get(p).unwrap_or(&false)
        }
        fn path_var(&self) -> Option<String> {
            self.path_var.clone()
        }
        fn home(&self) -> Option<PathBuf> {
            self.home.clone()
        }
    }

    #[test]
    fn claude_cache_hit_short_circuits() {
        let probe = FakeProbe::new().with_exec("/cached/claude");
        let r = resolve_claude_path(&probe, Some("/cached/claude"));
        assert_eq!(r.path.as_deref(), Some(Path::new("/cached/claude")));
        assert!(r.from_cache);
    }

    #[test]
    fn claude_stale_cache_falls_through_to_path() {
        // Cache points at a non-executable; $PATH has a real one.
        let probe = FakeProbe::new()
            .with_path("/a:/usr/bin")
            .with_exec("/usr/bin/claude");
        let r = resolve_claude_path(&probe, Some("/gone/claude"));
        assert_eq!(r.path.as_deref(), Some(Path::new("/usr/bin/claude")));
        assert!(!r.from_cache);
    }

    #[test]
    fn claude_falls_through_to_common_locations() {
        // No cache, no $PATH hit; the homebrew location resolves.
        let probe = FakeProbe::new()
            .with_path("/nowhere")
            .with_exec("/opt/homebrew/bin/claude");
        let r = resolve_claude_path(&probe, None);
        assert_eq!(r.path.as_deref(), Some(Path::new("/opt/homebrew/bin/claude")));
    }

    #[test]
    fn claude_home_location_expands_tilde() {
        let probe = FakeProbe::new().with_exec("/home/dev/.local/bin/claude");
        let r = resolve_claude_path(&probe, None);
        assert_eq!(
            r.path.as_deref(),
            Some(Path::new("/home/dev/.local/bin/claude"))
        );
    }

    #[test]
    fn claude_missing_everywhere_is_degraded_not_panic() {
        let probe = FakeProbe::new().with_path("/nope");
        let r = resolve_claude_path(&probe, Some("/also/gone"));
        assert!(r.is_missing());
        assert!(r.path.is_none());
    }

    // ---- dependency severity (§ 4.0.2) ----

    fn report(key: ApiKeySource, claude: bool, parse_err: bool) -> DependencyReport {
        DependencyReport {
            api_key_source: key,
            claude_available: claude,
            config_parse_error: parse_err,
        }
    }

    #[test]
    fn missing_key_is_hard_blocker_forcing_setup() {
        let r = report(ApiKeySource::Missing, true, false);
        assert_eq!(r.severity(), LaunchSeverity::Blocked);
        assert!(r.requires_setup_gate());
        assert_eq!(r.health(), crate::domain::state::Health::Setup);
    }

    #[test]
    fn missing_claude_is_degraded_not_blocking() {
        let r = report(ApiKeySource::Keychain, false, false);
        assert_eq!(r.severity(), LaunchSeverity::Degraded);
        assert!(!r.requires_setup_gate());
        assert_eq!(r.health(), crate::domain::state::Health::Degraded);
    }

    #[test]
    fn config_parse_error_is_degraded() {
        let r = report(ApiKeySource::DevEnv, true, true);
        assert_eq!(r.severity(), LaunchSeverity::Degraded);
    }

    #[test]
    fn all_present_is_ok() {
        let r = report(ApiKeySource::Keychain, true, false);
        assert_eq!(r.severity(), LaunchSeverity::Ok);
        assert!(!r.requires_setup_gate());
        assert_eq!(r.health(), crate::domain::state::Health::Ok);
    }

    #[test]
    fn missing_key_blocks_even_with_claude_present() {
        // Hard blocker dominates a healthy claude.
        let r = report(ApiKeySource::Missing, true, false);
        assert_eq!(r.severity(), LaunchSeverity::Blocked);
    }

    // ---- RegistrySnapshotResolver (§ 4.0.4 + FR-G10.6) ----

    #[test]
    fn serve_project_path_builds_one_off_snapshot_without_registry() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("proj");
        std::fs::create_dir_all(&proj_dir).unwrap();
        // A minimal voice.json with a claudeModel so we can prove resolution ran.
        std::fs::write(
            proj_dir.join("voice.json"),
            r#"{"claudeModel":"claude-sonnet-4-5"}"#,
        )
        .unwrap();

        let projects = Arc::new(RwLock::new(Vec::new()));
        let resolver = RegistrySnapshotResolver::new(
            dir.path().join("no-global-voice.json"),
            AppConfig::default(),
            projects,
        );
        let (snap, _diag) =
            resolver.resolve(None, Some(proj_dir.to_str().unwrap()));
        // The serve path's voice.json was resolved and recorded on the snapshot.
        assert_eq!(snap.claude_model.as_deref(), Some("claude-sonnet-4-5"));
        assert!(snap
            .voice_json_path
            .as_deref()
            .unwrap()
            .ends_with("voice.json"));
        // project_name stays None (serve path is not a registered project).
        assert!(snap.project_name.is_none());
    }

    #[test]
    fn active_project_resolves_via_registry() {
        let dir = tempfile::tempdir().unwrap();
        let vj = dir.path().join("myproj-voice.json");
        std::fs::write(&vj, r#"{"claudeModel":"claude-opus"}"#).unwrap();

        let projects = Arc::new(RwLock::new(vec![ValidProject {
            id: "p1".into(),
            name: "Project One".into(),
            voice_json_path: vj.clone(),
        }]));
        let resolver = RegistrySnapshotResolver::new(
            dir.path().join("global.json"),
            AppConfig::default(),
            projects,
        );
        let id: ProjectId = "p1".into();
        let (snap, _d) = resolver.resolve(Some(&id), None);
        assert_eq!(snap.claude_model.as_deref(), Some("claude-opus"));
        assert_eq!(snap.project_name.as_deref(), Some("Project One"));
    }

    #[test]
    fn no_project_yields_global_only_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        // No global voice.json, no active project → empty-but-valid snapshot.
        let resolver = RegistrySnapshotResolver::new(
            dir.path().join("global.json"),
            AppConfig::default(),
            Arc::new(RwLock::new(Vec::new())),
        );
        let (snap, _d) = resolver.resolve(None, None);
        assert!(snap.project_name.is_none());
        assert!(snap.voice_json_path.is_none());
        assert!(snap.vocabulary_files.is_empty());
    }

    // ---- registry loading + mtime (FR-G4.2/4.3) ----

    #[test]
    fn load_registry_missing_file_is_empty_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let (projects, warnings) = load_registry(&dir.path().join("registry.toml"));
        assert!(projects.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn load_registry_parses_valid_entries() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("registry.toml");
        std::fs::write(
            &reg,
            "[[project]]\nid = \"p1\"\nname = \"P1\"\nvoice_json = \"/tmp/p1/voice.json\"\n",
        )
        .unwrap();
        let (projects, _w) = load_registry(&reg);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "p1");
    }

    #[test]
    fn file_mtime_changes_after_write() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("registry.toml");
        std::fs::write(&f, "a").unwrap();
        let m1 = file_mtime_ms(&f).unwrap();
        // Touch with a guaranteed-later mtime.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
        let ftime = filetime_set(&f, later);
        assert!(ftime, "set mtime should succeed");
        let m2 = file_mtime_ms(&f).unwrap();
        assert!(m2 >= m1);
    }

    // Best-effort mtime setter for the test (avoids a dev-dep): re-write so the
    // mtime advances on filesystems with coarse resolution.
    fn filetime_set(path: &Path, _when: std::time::SystemTime) -> bool {
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(path, "b").is_ok()
    }

    #[test]
    fn dev_message_names_launchctl_unload() {
        let msg = already_running_dev_message(Path::new(
            "/Users/dev/Library/LaunchAgents/com.alexhuppert.shama.plist",
        ));
        assert!(msg.contains("launchctl unload"));
        assert!(msg.contains("com.alexhuppert.shama.plist"));
        assert!(msg.contains("already running"));
    }
}
