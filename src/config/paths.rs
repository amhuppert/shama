//! Every filesystem path the app uses, Shama-branded and platform-aware.
//!
//! Naming is **locked** by `ARCHITECTURE.md`: App Support
//! `~/Library/Application Support/Shama/`, Logs `~/Library/Logs/Shama/`,
//! bundle id / LaunchAgent label `com.alexhuppert.shama`, SQLite
//! `…/Shama/history.sqlite`. The spec body still shows the legacy
//! `voice-to-text` strings; the build contract supersedes them.
//!
//! macOS uses `~/Library/...`; Linux uses XDG base dirs (spec §§ 4.0.3, 7, 5.8).

use std::path::PathBuf;

/// Locked application brand directory name.
pub const APP_DIR_NAME: &str = "Shama";
/// XDG (Linux) directory name — same brand, lowercase per XDG convention.
#[cfg(not(target_os = "macos"))]
pub const XDG_DIR_NAME: &str = "shama";
/// Locked bundle identifier / LaunchAgent label.
pub const BUNDLE_ID: &str = "com.alexhuppert.shama";
/// Locked Keychain service name.
pub const KEYCHAIN_SERVICE: &str = "shama";
/// Locked Keychain account name.
pub const KEYCHAIN_ACCOUNT: &str = "openai";

/// Resolved Shama paths. Constructed once at startup and threaded via DI
/// (no global singletons, per CLAUDE.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    /// Per-user data/config root (App Support on macOS, XDG_CONFIG on Linux).
    pub config_dir: PathBuf,
    /// Per-user data root for the SQLite db (App Support on macOS,
    /// XDG_DATA on Linux).
    pub data_dir: PathBuf,
    /// Log directory.
    pub logs_dir: PathBuf,
    /// Short-path runtime directory for the single-instance socket.
    pub runtime_dir: PathBuf,
}

impl AppPaths {
    /// Resolve all paths for the current platform from `$HOME` / XDG / `$TMPDIR`.
    ///
    /// Never fails: falls back to `.` if no home directory can be determined,
    /// so the rest of the app can surface the error rather than panic at init.
    pub fn resolve() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::macos()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::xdg()
        }
    }

    #[cfg(target_os = "macos")]
    fn macos() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let app_support = home.join("Library/Application Support").join(APP_DIR_NAME);
        let logs = home.join("Library/Logs").join(APP_DIR_NAME);
        // Short runtime path: macOS `sockaddr_un.sun_path` is short, so the UDS
        // lives under $TMPDIR/<bundle id>/ rather than App Support (FR-G1.5).
        let runtime = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(BUNDLE_ID);
        AppPaths {
            config_dir: app_support.clone(),
            data_dir: app_support,
            logs_dir: logs,
            runtime_dir: runtime,
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn xdg() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let config = dirs::config_dir()
            .unwrap_or_else(|| home.join(".config"))
            .join(XDG_DIR_NAME);
        let data = dirs::data_dir()
            .unwrap_or_else(|| home.join(".local/share"))
            .join(XDG_DIR_NAME);
        // $XDG_STATE_HOME/shama/logs (spec § 5.8; Shama branding supersedes the
        // spec's legacy `voice-to-text` strings — see module docs).
        let logs = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"))
            .join(XDG_DIR_NAME)
            .join("logs");
        // $XDG_RUNTIME_DIR/shama (FR-G1.5).
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir())
            .join(XDG_DIR_NAME);
        AppPaths {
            config_dir: config,
            data_dir: data,
            logs_dir: logs,
            runtime_dir: runtime,
        }
    }

    /// Create the directories the app writes into (config / data / logs),
    /// idempotently. SQLite, the TOML stores, and the rotating log writer can
    /// each create their *file* but not the *parent directory*, so on a fresh
    /// machine these must exist before the store opens or config is read. Called
    /// once at startup. The runtime dir (UDS) is created by the single-instance
    /// guard. On Unix the config/data dirs are tightened to owner-only (`0700`)
    /// where the platform permits (spec § 7 file permissions; data holds
    /// plaintext transcripts).
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        // config_dir == data_dir on macOS; create_dir_all is idempotent.
        for dir in [&self.config_dir, &self.data_dir, &self.logs_dir] {
            std::fs::create_dir_all(dir)?;
        }
        // The feedback-cue drop folder (under config_dir). Created so the user
        // has a stable place to put recording-start.mp3 / recording-stop.mp3.
        std::fs::create_dir_all(self.sounds_dir())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [&self.config_dir, &self.data_dir] {
                if let Ok(meta) = std::fs::metadata(dir) {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o700);
                    let _ = std::fs::set_permissions(dir, perms);
                }
            }
        }
        Ok(())
    }

    /// `…/registry.toml` — app-level project registry (FR-G4.2).
    pub fn registry_toml(&self) -> PathBuf {
        self.config_dir.join("registry.toml")
    }

    /// `…/preferences.toml` — user-facing preferences (§ 4.0.3).
    pub fn preferences_toml(&self) -> PathBuf {
        self.config_dir.join("preferences.toml")
    }

    /// `…/settings.toml` — operational tunables (§ 4.0.3).
    pub fn settings_toml(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    /// `…/sounds/` — user-supplied feedback-cue `.mp3` files (the macOS
    /// `FeedbackSoundBackend` plays `recording-start.mp3` / `recording-stop.mp3`
    /// from here; § 6 sound map). Created by [`ensure_dirs`](Self::ensure_dirs)
    /// so the user has a stable place to drop the files into.
    pub fn sounds_dir(&self) -> PathBuf {
        self.config_dir.join("sounds")
    }

    /// `…/history.sqlite` — SQLite history db (spec § 7).
    pub fn history_sqlite(&self) -> PathBuf {
        self.data_dir.join("history.sqlite")
    }

    /// The WAL sidecar path for `history.sqlite`.
    pub fn history_sqlite_wal(&self) -> PathBuf {
        self.data_dir.join("history.sqlite-wal")
    }

    /// The SHM sidecar path for `history.sqlite`.
    pub fn history_sqlite_shm(&self) -> PathBuf {
        self.data_dir.join("history.sqlite-shm")
    }

    /// Single-instance Unix-domain socket path (FR-G1.5).
    pub fn instance_socket(&self) -> PathBuf {
        self.runtime_dir.join("instance.sock")
    }

    /// LaunchAgent plist path (`~/Library/LaunchAgents/<bundle>.plist`, FR-G1.2).
    /// macOS-only conceptually; Linux callers should not use this.
    pub fn launch_agent_plist(&self) -> PathBuf {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/LaunchAgents")
            .join(format!("{BUNDLE_ID}.plist"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_names_are_shama_branded() {
        assert_eq!(APP_DIR_NAME, "Shama");
        assert_eq!(BUNDLE_ID, "com.alexhuppert.shama");
        assert_eq!(KEYCHAIN_SERVICE, "shama");
        assert_eq!(KEYCHAIN_ACCOUNT, "openai");
    }

    #[test]
    fn derived_paths_hang_off_the_right_roots() {
        let p = AppPaths {
            config_dir: PathBuf::from("/cfg"),
            data_dir: PathBuf::from("/data"),
            logs_dir: PathBuf::from("/logs"),
            runtime_dir: PathBuf::from("/run/shama"),
        };
        assert_eq!(p.registry_toml(), PathBuf::from("/cfg/registry.toml"));
        assert_eq!(p.sounds_dir(), PathBuf::from("/cfg/sounds"));
        assert_eq!(p.settings_toml(), PathBuf::from("/cfg/settings.toml"));
        assert_eq!(p.preferences_toml(), PathBuf::from("/cfg/preferences.toml"));
        assert_eq!(p.history_sqlite(), PathBuf::from("/data/history.sqlite"));
        assert_eq!(
            p.history_sqlite_wal(),
            PathBuf::from("/data/history.sqlite-wal")
        );
        assert_eq!(
            p.history_sqlite_shm(),
            PathBuf::from("/data/history.sqlite-shm")
        );
        assert_eq!(
            p.instance_socket(),
            PathBuf::from("/run/shama/instance.sock")
        );
    }

    #[test]
    fn ensure_dirs_creates_missing_dirs_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let p = AppPaths {
            config_dir: root.join("nested/cfg"),
            data_dir: root.join("nested/data"),
            logs_dir: root.join("nested/logs"),
            runtime_dir: root.join("run"),
        };
        // None exist yet (this is the fresh-machine case that broke startup).
        assert!(!p.data_dir.exists());
        p.ensure_dirs().expect("first ensure_dirs");
        assert!(p.config_dir.is_dir());
        assert!(p.data_dir.is_dir());
        assert!(p.logs_dir.is_dir());
        assert!(
            p.sounds_dir().is_dir(),
            "sounds drop folder should be created"
        );
        // Idempotent: a second call on existing dirs succeeds.
        p.ensure_dirs().expect("second ensure_dirs is a no-op");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p.data_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o700,
                "data dir should be owner-only (plaintext transcripts)"
            );
        }
    }

    #[test]
    fn resolve_does_not_panic_and_socket_is_short_ish() {
        let p = AppPaths::resolve();
        // The socket must live under a short runtime dir, not App Support.
        let s = p.instance_socket();
        assert!(s.ends_with("instance.sock"));
        assert!(!s.starts_with(&p.config_dir) || cfg!(not(target_os = "macos")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_uses_library_and_tmpdir() {
        let p = AppPaths::resolve();
        assert!(p
            .config_dir
            .to_string_lossy()
            .contains("Application Support/Shama"));
        assert!(p.logs_dir.to_string_lossy().contains("Library/Logs/Shama"));
        assert!(p
            .instance_socket()
            .to_string_lossy()
            .contains("com.alexhuppert.shama"));
        assert!(p
            .launch_agent_plist()
            .to_string_lossy()
            .ends_with("com.alexhuppert.shama.plist"));
    }
}
