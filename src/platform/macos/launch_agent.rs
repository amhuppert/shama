//! launchd LaunchAgent backend (spec § 8 `LaunchAgentBackend`; FR-G1.2/G1.4).
//!
//! Writes/removes the user LaunchAgent plist at
//! `~/Library/LaunchAgents/com.alexhuppert.shama.plist`. The plist sets
//! `RunAtLoad = true` (start at login) and
//! `KeepAlive = { Crashed = true; SuccessfulExit = false }` so a fatal exit
//! triggers an automatic launchd restart while a clean quit stays down
//! (spec § 5.8 "Launchd restart").
//!
//! `status()` is a cheap, non-failing probe (file present? `Disabled` key?) so
//! the Setup surface can render install state without shelling out to
//! `launchctl` on every poll. `install`/`uninstall` write/remove the file; the
//! caller (Setup flow) is responsible for any `launchctl load/unload` the user
//! triggers explicitly (dev-loop docs, § 11 Phase 2).

use std::path::{Path, PathBuf};

use crate::config::paths::{AppPaths, BUNDLE_ID};
use crate::error::{AppError, Result};
use crate::platform::{LaunchAgentBackend, LaunchStatus};

/// macOS LaunchAgent backend.
pub struct MacosLaunchAgentBackend {
    /// Target plist path (`~/Library/LaunchAgents/<label>.plist`).
    plist_path: PathBuf,
    /// launchd `Label` (locked bundle id).
    label: String,
    /// Optional explicit executable path; when `None`, resolved from
    /// [`std::env::current_exe`] at install time so the agent always points at
    /// the running bundle.
    program: Option<PathBuf>,
}

impl MacosLaunchAgentBackend {
    /// Build from resolved [`AppPaths`], using the locked bundle id as the label.
    pub fn for_paths(paths: &AppPaths) -> Self {
        MacosLaunchAgentBackend {
            plist_path: paths.launch_agent_plist(),
            label: BUNDLE_ID.to_string(),
            program: None,
        }
    }

    /// Test/override constructor with an explicit plist path + program path.
    pub fn with(plist_path: PathBuf, label: impl Into<String>, program: PathBuf) -> Self {
        MacosLaunchAgentBackend {
            plist_path,
            label: label.into(),
            program: Some(program),
        }
    }

    fn resolve_program(&self) -> Result<PathBuf> {
        match &self.program {
            Some(p) => Ok(p.clone()),
            None => std::env::current_exe()
                .map_err(|e| AppError::Platform(format!("cannot resolve current_exe: {e}"))),
        }
    }
}

impl LaunchAgentBackend for MacosLaunchAgentBackend {
    fn install(&self) -> Result<()> {
        let program = self.resolve_program()?;
        let xml = render_plist(&self.label, &program);
        if let Some(parent) = self.plist_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.plist_path, xml)?;
        Ok(())
    }

    fn uninstall(&self) -> Result<()> {
        match std::fs::remove_file(&self.plist_path) {
            Ok(()) => Ok(()),
            // Idempotent: already gone is success.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AppError::Io(e)),
        }
    }

    fn status(&self) -> LaunchStatus {
        status_for_path(&self.plist_path)
    }
}

/// Pure status probe over a plist path (no `self`), so it is unit-tested.
fn status_for_path(plist_path: &Path) -> LaunchStatus {
    match std::fs::read_to_string(plist_path) {
        Ok(body) => {
            if plist_is_disabled(&body) {
                LaunchStatus::Disabled
            } else {
                LaunchStatus::Installed
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => LaunchStatus::NotInstalled,
        // Present but unreadable (perms, partial write): can't determine.
        Err(_) => LaunchStatus::Unknown,
    }
}

/// True if the plist carries a `<key>Disabled</key><true/>` pair (whitespace
/// tolerant). A `<false/>` (or absent key) means enabled.
fn plist_is_disabled(body: &str) -> bool {
    // Find the Disabled key then look at the next boolean tag.
    if let Some(idx) = body.find("<key>Disabled</key>") {
        let rest = &body[idx + "<key>Disabled</key>".len()..];
        // First non-whitespace tag after the key.
        let rest = rest.trim_start();
        return rest.starts_with("<true/>") || rest.starts_with("<true />");
    }
    false
}

/// Render the LaunchAgent plist XML. **Pure** — fully determined by `label` and
/// `program`, so the byte shape is unit-tested (KeepAlive policy is a hard
/// requirement, spec § 5.8).
///
/// `ProgramArguments` is a single-element array (the executable path); launchd
/// requires at least one argv entry. `<&>`/`<<>` in the path are XML-escaped
/// defensively, though app-bundle paths never contain them.
pub fn render_plist(label: &str, program: &Path) -> String {
    let program_str = xml_escape(&program.to_string_lossy());
    let label = xml_escape(label);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program_str}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>Crashed</key>
		<true/>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#
    )
}

/// Minimal XML text-escape for plist string nodes.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_has_locked_label_and_keepalive_policy() {
        let xml = render_plist(
            BUNDLE_ID,
            Path::new("/Applications/Shama.app/Contents/MacOS/shama"),
        );
        assert!(xml.contains("<key>Label</key>"));
        assert!(xml.contains("<string>com.alexhuppert.shama</string>"));
        // KeepAlive = { Crashed = true; SuccessfulExit = false } (spec § 5.8).
        assert!(xml.contains("<key>KeepAlive</key>"));
        assert!(xml.contains("<key>Crashed</key>"));
        assert!(xml.contains("<key>SuccessfulExit</key>"));
        // RunAtLoad must be present and true (starts at login, FR-G1.2).
        assert!(xml.contains("<key>RunAtLoad</key>"));
        // The program path is the single ProgramArguments entry.
        assert!(xml.contains("<string>/Applications/Shama.app/Contents/MacOS/shama</string>"));
    }

    #[test]
    fn keepalive_crashed_true_successfulexit_false_ordering() {
        let xml = render_plist(BUNDLE_ID, Path::new("/bin/shama"));
        let ka = xml.find("<key>KeepAlive</key>").unwrap();
        let crashed = xml[ka..].find("<key>Crashed</key>").unwrap();
        let succ = xml[ka..].find("<key>SuccessfulExit</key>").unwrap();
        // Crashed -> <true/>, SuccessfulExit -> <false/>.
        let after_crashed = &xml[ka + crashed..];
        assert!(after_crashed
            .trim_start_matches("<key>Crashed</key>")
            .trim_start()
            .starts_with("<true/>"));
        let after_succ = &xml[ka + succ..];
        assert!(after_succ
            .trim_start_matches("<key>SuccessfulExit</key>")
            .trim_start()
            .starts_with("<false/>"));
    }

    #[test]
    fn xml_escapes_special_chars_in_path() {
        let xml = render_plist("a&b", Path::new("/tmp/x<y>z"));
        assert!(xml.contains("a&amp;b"));
        assert!(xml.contains("/tmp/x&lt;y&gt;z"));
    }

    #[test]
    fn status_reports_not_installed_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("nope.plist");
        assert_eq!(status_for_path(&p), LaunchStatus::NotInstalled);
    }

    #[test]
    fn status_reports_installed_after_write_and_not_installed_after_remove() {
        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("agent.plist");
        let be = MacosLaunchAgentBackend::with(
            plist.clone(),
            BUNDLE_ID,
            PathBuf::from("/usr/local/bin/shama"),
        );
        assert_eq!(be.status(), LaunchStatus::NotInstalled);
        be.install().unwrap();
        assert_eq!(be.status(), LaunchStatus::Installed);
        // Content sanity: real plist on disk carries the program path.
        let body = std::fs::read_to_string(&plist).unwrap();
        assert!(body.contains("/usr/local/bin/shama"));
        be.uninstall().unwrap();
        assert_eq!(be.status(), LaunchStatus::NotInstalled);
        // Uninstall is idempotent.
        be.uninstall().unwrap();
    }

    #[test]
    fn status_reports_disabled_when_disabled_key_true() {
        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("disabled.plist");
        let body = r#"<?xml version="1.0"?>
<plist version="1.0"><dict>
<key>Label</key><string>x</string>
<key>Disabled</key>
<true/>
</dict></plist>"#;
        std::fs::write(&plist, body).unwrap();
        assert_eq!(status_for_path(&plist), LaunchStatus::Disabled);
    }

    #[test]
    fn disabled_false_is_installed_not_disabled() {
        assert!(!plist_is_disabled("<key>Disabled</key>\n<false/>"));
        assert!(plist_is_disabled("<key>Disabled</key><true/>"));
        assert!(!plist_is_disabled("<dict></dict>"));
    }
}
