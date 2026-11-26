//! L5 view-model projections: map the durable store rows + live dependency
//! report into the **pure** view-model structs the viewports draw
//! ([`history::HistoryRowVm`], [`correction::CorrectionTarget`],
//! [`setup::DepRow`]/[`setup::HotkeyRow`]). Kept out of `main.rs` so the
//! projection logic (timestamp formatting, revision-chain assembly, dependency
//! → row mapping) is colocated with `#[cfg(test)]` tests per CLAUDE.md, without
//! an eframe window.
//!
//! These functions are the seam between L3's typed rows (`history::queries`) and
//! L4's render structs: the viewports never see a `Session`/`Correction`, only
//! the projected `*Vm`. They are deliberately free of `egui`/platform calls.

use crate::bootstrap::{ApiKeySource, DependencyReport};
use crate::domain::ids::HotkeyId;
use crate::history::models::{CorrectionSource, Session, SessionMode};
use crate::history::queries::{HistoryRow, SessionDetail};
use crate::platform::Accelerator;
use crate::projects::ProjectCatalog;
#[cfg(test)]
use crate::projects::ValidProject;

use super::correction::CorrectionTarget;
use super::history::{HistoryRowVm, RevisionVm};
use super::setup::{DepId, DepRow, DepState, HotkeyRow};

// ===========================================================================
// Timestamp formatting (epoch-ms → "May 30, 2:48 PM"); dependency-free.
// ===========================================================================

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Convert a Unix epoch (whole days since 1970-01-01) to a civil `(year, month,
/// day)` using Howard Hinnant's `civil_from_days` algorithm (public domain).
/// Pure integer math — no `chrono`/`time` dependency, unit-tested.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

/// Format epoch milliseconds in the local timezone, including its DST offset.
pub fn format_timestamp(epoch_ms: i64) -> String {
    let offset = local_utc_offset(epoch_ms.div_euclid(1000));
    format_timestamp_at_offset(epoch_ms, offset)
}
#[cfg(unix)]
fn local_utc_offset(seconds: i64) -> i64 {
    let seconds = seconds as libc::time_t;
    let mut output = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: output is a writable tm and localtime_r initializes it on success.
    if unsafe { libc::localtime_r(&seconds, output.as_mut_ptr()) }.is_null() {
        return 0;
    }
    unsafe { output.assume_init() }.tm_gmtoff
}
#[cfg(not(unix))]
fn local_utc_offset(_: i64) -> i64 {
    0
}
fn format_timestamp_at_offset(epoch_ms: i64, offset: i64) -> String {
    let epoch_ms = epoch_ms.saturating_add(offset.saturating_mul(1000));
    let secs = epoch_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400); // seconds into the day
    let (_, month, day) = civil_from_days(days);
    let hour24 = (tod / 3600) as u32;
    let minute = ((tod % 3600) / 60) as u32;
    let (hour12, ampm) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };
    let mon = MONTHS[(month as usize).saturating_sub(1).min(11)];
    format!("{mon} {day}, {hour12}:{minute:02} {ampm}")
}

/// Format a millisecond duration as `m:ss` (e.g. `0:11`), matching the History
/// `duration_label` style. Pure → unit-tested.
pub fn format_duration(duration_ms: i64) -> String {
    let total = (duration_ms.max(0)) / 1000;
    format!("{}:{:02}", total / 60, total % 60)
}

// ===========================================================================
// Project-name resolution (registry → display name + removed flag).
// ===========================================================================

/// Resolve a `project_id` against the registry: `(Some(name), removed)` where
/// `removed = true` when the id is set but no longer present in the registry
/// (FR-G4.7 "· removed" chip), `(None, false)` for a no-project session.
pub fn resolve_project(
    project_id: Option<&str>,
    projects: &ProjectCatalog,
) -> (Option<String>, bool) {
    match project_id {
        None => (None, false),
        Some(id) => match projects.lookup(id) {
            Some(p) => (Some(p.project.name), p.removed),
            None => (Some(id.to_string()), true), // id retained but no longer registered
        },
    }
}

/// Resolve the active-project label through the catalog; removed ids are not selectable.
pub fn indicator_project_name(
    active_id: Option<&str>,
    projects: &ProjectCatalog,
) -> Option<String> {
    let id = active_id?;
    projects
        .lookup(id)
        .filter(|p| !p.removed)
        .map(|p| p.project.name)
}

// ===========================================================================
// History row projection.
// ===========================================================================

/// The display source word for a successful correction revision.
fn correction_source_word(src: CorrectionSource) -> &'static str {
    match src {
        CorrectionSource::Typed => "typed",
        CorrectionSource::Dictated => "dictated",
    }
}

/// Project a store [`HistoryRow`] (collapsed list row) into a [`HistoryRowVm`].
/// The revision chain is left empty until the row is expanded and a
/// [`SessionDetail`] is loaded (then [`attach_detail`] fills it in).
pub fn history_row_vm(row: &HistoryRow, projects: &ProjectCatalog) -> HistoryRowVm {
    let s = &row.session;
    let (project_name, project_removed) = resolve_project(s.project_id.as_deref(), projects);
    // Serve sessions record their projectPath in the snapshot; surface it as the
    // folder chip when present.
    let serve_path = if s.mode == SessionMode::Serve {
        row.serve_path.clone().or_else(|| {
            s.config_snapshot_json
                .as_deref()
                .and_then(serve_path_from_snapshot)
        })
    } else {
        None
    };
    HistoryRowVm {
        session_id: s.id,
        timestamp: format_timestamp(s.created_at),
        project_id: s.project_id.clone(),
        project_name,
        project_removed,
        mode: s.mode,
        status: s.status,
        serve_path,
        latest_text: row.latest_clean_text.clone(),
        clean_text: s.clean_text.clone(),
        raw_text: s.raw_text.clone(),
        error_message: s.error_message.clone(),
        duration_label: if s.mode == SessionMode::Serve && s.duration_ms == 0 {
            "unknown".into()
        } else {
            format_duration(s.duration_ms)
        },
        revisions: Vec::new(),
    }
}

/// Build the History filter-popover project list: every registered project,
/// plus any project id still referenced by the loaded rows but no longer in
/// the registry (flagged `removed`, matching the rows' "· removed" chip), so
/// sessions from removed projects stay filterable.
pub fn filter_projects(
    rows: &[HistoryRowVm],
    projects: &ProjectCatalog,
) -> Vec<super::history::FilterProject> {
    let mut out: Vec<super::history::FilterProject> = projects
        .all()
        .into_iter()
        .map(|p| super::history::FilterProject {
            id: p.project.id,
            name: p.project.name,
            removed: p.removed,
        })
        .collect();
    for row in rows {
        if let (true, Some(id), Some(name)) =
            (row.project_removed, &row.project_id, &row.project_name)
        {
            if !out.iter().any(|f| &f.id == id) {
                out.push(super::history::FilterProject {
                    id: id.clone(),
                    name: name.clone(),
                    removed: true,
                });
            }
        }
    }
    out
}

/// Pull a serve `projectPath` out of a session's config-snapshot JSON, if any.
/// Best-effort: an absent/!string field yields `None`.
fn serve_path_from_snapshot(json: &str) -> Option<String> {
    serde_json::from_str::<crate::domain::RecordingConfigSnapshot>(json)
        .ok()?
        .voice_json_path
}

/// Build the full revision chain for an expanded row from a [`SessionDetail`]:
/// the original (clean text, no instructions) followed by each correction in
/// ascending order. Returns the chain to assign to `HistoryRowVm::revisions`.
pub fn revision_chain(detail: &SessionDetail) -> Vec<RevisionVm> {
    let mut out = Vec::with_capacity(detail.corrections.len() + 1);
    if let Some(clean) = &detail.session.clean_text {
        out.push(RevisionVm {
            source: "original",
            timestamp: format_timestamp(detail.session.created_at),
            instructions: String::new(),
            text: clean.clone(),
        });
    }
    for c in &detail.corrections {
        out.push(RevisionVm {
            source: correction_source_word(c.instructions_source),
            timestamp: format_timestamp(c.created_at),
            instructions: c.instructions.clone(),
            text: c.revised_clean_text.clone(),
        });
    }
    out
}

// ===========================================================================
// Correction target projection.
// ===========================================================================

/// Project the base session (+ its latest revision text + revision count) into a
/// [`CorrectionTarget`] for the Correction window (FR-G7.3).
pub fn correction_target(
    session: &Session,
    latest_text: &str,
    revision_count: usize,
    projects: &ProjectCatalog,
) -> CorrectionTarget {
    let (project_name, project_removed) = resolve_project(session.project_id.as_deref(), projects);
    CorrectionTarget {
        timestamp: format_timestamp(session.created_at),
        project_name,
        project_removed,
        mode: session.mode,
        latest_text: latest_text.to_string(),
        revision_count,
    }
}

// ===========================================================================
// Setup dependency + hotkey row projection.
// ===========================================================================

/// Project the live [`DependencyReport`] into the Setup window's dependency rows
/// (handoff §12). Only the dependencies the launch probe actually resolves are
/// modeled with live state. OS permission/session rows are informational because
/// v1 does not probe macOS TCC or Linux audio-session state. Launch-at-login is
/// exposed only on macOS, where the LaunchAgent backend is implemented.
pub fn dependency_rows(deps: &DependencyReport, launch_installed: bool) -> Vec<DepRow> {
    let api_state = if matches!(deps.api_key_source, ApiKeySource::Missing) {
        DepState::Blocker
    } else {
        DepState::Ok
    };
    let api_desc = match deps.api_key_source {
        ApiKeySource::Keychain => credential_store_description().to_string(),
        ApiKeySource::DevEnv => "Read from OPENAI_API_KEY (dev)".to_string(),
        ApiKeySource::Missing => "Add a key to enable transcription".to_string(),
    };
    let claude_state = if deps.claude_available {
        DepState::Ok
    } else {
        DepState::Degraded
    };

    let mut rows = vec![
        microphone_dependency_row(),
        global_hotkey_dependency_row(),
        DepRow {
            id: DepId::OpenAiKey,
            state: api_state,
            name: "OpenAI API key".into(),
            description: api_desc,
            status_word: match api_state {
                DepState::Ok => "Configured".into(),
                _ => "Required".into(),
            },
            action_label: if api_state == DepState::Ok {
                None
            } else {
                Some("Add key…".into())
            },
        },
        DepRow {
            id: DepId::ClaudeCli,
            state: claude_state,
            name: "claude CLI".into(),
            description: if deps.claude_available {
                "Cleanup enabled".into()
            } else {
                "Install claude in PATH and relaunch; raw transcript only until then".into()
            },
            status_word: if deps.claude_available {
                "Found".into()
            } else {
                "Not found".into()
            },
            action_label: None,
        },
        DepRow {
            id: DepId::Notifications,
            state: DepState::Ok,
            name: "Notifications".into(),
            description: "Optional status notifications".into(),
            status_word: "Optional".into(),
            action_label: None,
        },
    ];
    if let Some(launch_row) = launch_at_login_row(launch_installed) {
        rows.push(launch_row);
    }
    rows
}

#[cfg(target_os = "macos")]
fn credential_store_description() -> &'static str {
    "Stored in the macOS Keychain"
}

#[cfg(target_os = "linux")]
fn credential_store_description() -> &'static str {
    "Stored in the Secret Service credential store"
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn credential_store_description() -> &'static str {
    "Stored in the OS credential store"
}

#[cfg(target_os = "macos")]
fn microphone_dependency_row() -> DepRow {
    DepRow {
        id: DepId::Microphone,
        state: DepState::Ok,
        name: "Microphone access".into(),
        description: "Required to capture audio".into(),
        status_word: "Check System Settings".into(),
        action_label: Some("Open System Settings".into()),
    }
}

#[cfg(target_os = "linux")]
fn microphone_dependency_row() -> DepRow {
    DepRow {
        id: DepId::Microphone,
        state: DepState::Ok,
        name: "Microphone access".into(),
        description: "Required to capture audio with ALSA".into(),
        status_word: "Checked when recording".into(),
        action_label: None,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn microphone_dependency_row() -> DepRow {
    DepRow {
        id: DepId::Microphone,
        state: DepState::Ok,
        name: "Microphone access".into(),
        description: "Required to capture audio".into(),
        status_word: "Checked when recording".into(),
        action_label: None,
    }
}

#[cfg(target_os = "macos")]
fn global_hotkey_dependency_row() -> DepRow {
    DepRow {
        id: DepId::InputMonitoring,
        state: DepState::Ok,
        name: "Input monitoring".into(),
        description: "Required for the global hotkeys".into(),
        status_word: "Check System Settings".into(),
        action_label: Some("Open System Settings".into()),
    }
}

#[cfg(target_os = "linux")]
fn global_hotkey_dependency_row() -> DepRow {
    DepRow {
        id: DepId::InputMonitoring,
        state: DepState::Ok,
        name: "X11 global shortcuts".into(),
        description: "System-wide hotkeys require X11; Wayland is unsupported".into(),
        status_word: "X11 only".into(),
        action_label: None,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn global_hotkey_dependency_row() -> DepRow {
    DepRow {
        id: DepId::InputMonitoring,
        state: DepState::Ok,
        name: "Global shortcuts".into(),
        description: "Required for system-wide hotkeys".into(),
        status_word: "Platform dependent".into(),
        action_label: None,
    }
}

#[cfg(target_os = "macos")]
fn launch_at_login_row(launch_installed: bool) -> Option<DepRow> {
    Some(DepRow {
        id: DepId::LaunchAtLogin,
        state: DepState::Ok,
        name: "Launch at login".into(),
        description: "Start Shama automatically".into(),
        status_word: if launch_installed {
            "Enabled".into()
        } else {
            "Disabled".into()
        },
        action_label: Some(if launch_installed {
            "Disable".into()
        } else {
            "Enable".into()
        }),
    })
}

#[cfg(not(target_os = "macos"))]
fn launch_at_login_row(_launch_installed: bool) -> Option<DepRow> {
    None
}

/// Build the four Rebind rows from the current accelerator bindings + their
/// registration errors (failures → red, handoff §12). `combo` is rendered from
/// the [`Accelerator`] via [`accelerator_glyphs`].
pub fn hotkey_rows(
    bindings: &[(HotkeyId, Option<Accelerator>)],
    failures: &[(HotkeyId, String)],
) -> Vec<HotkeyRow> {
    bindings
        .iter()
        .map(|(id, accel)| {
            let failure = failures
                .iter()
                .find(|(failed_id, _)| failed_id == id)
                .map(|(_, message)| message.clone());
            HotkeyRow {
                id: *id,
                name: hotkey_name(*id).to_string(),
                combo: accel
                    .as_ref()
                    .map(accelerator_glyphs)
                    .unwrap_or_else(|| "Unbound".into()),
                conflict: failure.is_some(),
                failure,
            }
        })
        .collect()
}

/// The display name for a hotkey id (handoff §12 Rebind rows).
fn hotkey_name(id: HotkeyId) -> &'static str {
    match id {
        HotkeyId::RecordClipboard => "Record (clipboard)",
        HotkeyId::RecordShell => "Record (shell)",
        HotkeyId::CorrectLast => "Correct last result",
        HotkeyId::OpenHistory => "Open history",
    }
}

pub fn binding_label(bindings: &[(HotkeyId, Option<Accelerator>)], id: HotkeyId) -> Option<String> {
    bindings
        .iter()
        .find(|(key, _)| *key == id)
        .and_then(|(_, accelerator)| accelerator.as_ref())
        .map(accelerator_glyphs)
}

/// Render an [`Accelerator`] for platform keycaps: compact modifier glyphs on
/// macOS (for example `"⌃⌥Space"`) and explicit X11 key names on Linux (for
/// example `"Ctrl+Alt+Space"`). The trailing key strips the
/// `KeyboardEvent.code` `Key`/`Digit` prefixes for letters/digits.
pub fn accelerator_glyphs(accel: &Accelerator) -> String {
    #[cfg(target_os = "macos")]
    {
        let mut s = String::new();
        if accel.mods.ctrl {
            s.push('⌃');
        }
        if accel.mods.alt {
            s.push('⌥');
        }
        if accel.mods.shift {
            s.push('⇧');
        }
        if accel.mods.meta {
            s.push('⌘');
        }
        s.push_str(&key_token_label(&accel.code));
        s
    }

    #[cfg(not(target_os = "macos"))]
    {
        let mut keys = Vec::new();
        if accel.mods.ctrl {
            keys.push("Ctrl".to_string());
        }
        if accel.mods.alt {
            keys.push("Alt".to_string());
        }
        if accel.mods.shift {
            keys.push("Shift".to_string());
        }
        if accel.mods.meta {
            keys.push("Super".to_string());
        }
        keys.push(key_token_label(&accel.code));
        keys.join("+")
    }
}

/// Friendly label for a `KeyboardEvent.code` token used in a chord.
fn key_token_label(code: &str) -> String {
    if let Some(letter) = code.strip_prefix("Key") {
        return letter.to_string();
    }
    if let Some(digit) = code.strip_prefix("Digit") {
        return digit.to_string();
    }
    code.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Mode;
    use crate::history::models::SessionStatus;
    use crate::platform::Modifiers;
    use std::path::PathBuf;

    fn vp(id: &str, name: &str) -> ValidProject {
        ValidProject {
            id: id.into(),
            name: name.into(),
            voice_json_path: PathBuf::from("/tmp/voice.json"),
        }
    }

    #[test]
    fn filter_projects_includes_removed_projects_referenced_by_rows() {
        let registry = ProjectCatalog::from_projects(vec![vp("p1", "Project One")]);
        let row_for = |id: Option<&str>| {
            let (project_name, project_removed) = resolve_project(id, &registry);
            crate::ui::history::HistoryRowVm {
                session_id: 1,
                timestamp: "May 30, 2:48 PM".into(),
                project_id: id.map(str::to_string),
                project_name,
                project_removed,
                mode: SessionMode::Clipboard,
                status: SessionStatus::Ok,
                serve_path: None,
                latest_text: None,
                clean_text: None,
                raw_text: None,
                error_message: None,
                duration_label: "0:11".into(),
                revisions: vec![],
            }
        };
        let rows = vec![
            row_for(Some("p1")),
            row_for(Some("gone")), // no longer registered
            row_for(Some("gone")), // duplicate must not produce two entries
            row_for(None),         // no-project rows add nothing
        ];

        let filters = filter_projects(&rows, &registry);
        assert_eq!(filters.len(), 2);
        assert_eq!(filters[0].id, "p1");
        assert!(!filters[0].removed);
        // The removed project is filterable, labeled by its retained id.
        assert_eq!(filters[1].id, "gone");
        assert_eq!(filters[1].name, "gone");
        assert!(filters[1].removed);
    }

    #[test]
    fn timestamp_formats_known_epoch() {
        // 2021-05-30 14:48:00 UTC = 1622386080 s = 1622386080000 ms.
        assert_eq!(
            format_timestamp_at_offset(1_622_386_080_000, 0),
            "May 30, 2:48 PM"
        );
        // Midnight is 12:00 AM; noon is 12:00 PM.
        // 2021-01-01 00:00:00 UTC = 1609459200 s.
        assert_eq!(
            format_timestamp_at_offset(1_609_459_200_000, 0),
            "Jan 1, 12:00 AM"
        );
        // 2021-01-01 12:05:00 UTC = 1609459200 + 12*3600 + 300.
        assert_eq!(
            format_timestamp_at_offset((1_609_459_200 + 12 * 3600 + 300) * 1000, 0),
            "Jan 1, 12:05 PM"
        );
        // 1 AM single-digit hour.
        assert_eq!(
            format_timestamp_at_offset((1_609_459_200 + 3600) * 1000, 0),
            "Jan 1, 1:00 AM"
        );
    }

    #[test]
    fn duration_formats_minutes_seconds() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(11_000), "0:11");
        assert_eq!(format_duration(71_500), "1:11");
        assert_eq!(format_duration(-5), "0:00"); // defensive
    }

    #[test]
    fn resolve_project_marks_removed_and_no_project() {
        let projects = ProjectCatalog::from_projects(vec![vp("p1", "Project One")]);
        assert_eq!(
            resolve_project(Some("p1"), &projects),
            (Some("Project One".into()), false)
        );
        // Unknown id → retained but removed.
        assert_eq!(
            resolve_project(Some("gone"), &projects),
            (Some("gone".into()), true)
        );
        // No project.
        assert_eq!(resolve_project(None, &projects), (None, false));
    }

    #[test]
    fn indicator_name_reresolves_active_project_from_registry() {
        // The fix for the "pill shows (no project) after a tray switch" bug: the
        // active-project changes must resolve the new name, so the indicator
        // recovers the name from the registry by the (still-present) id.
        let projects = ProjectCatalog::from_projects(vec![vp("ai-resources", "AI Resources")]);
        assert_eq!(
            indicator_project_name(Some("ai-resources"), &projects).as_deref(),
            Some("AI Resources")
        );
        // No active project → None → footer renders "(no project)".
        assert_eq!(indicator_project_name(None, &projects), None);
        // An id not in the registry (e.g. a just-removed project) → None, not the
        // raw id (you can't be actively recording into a removed project).
        assert_eq!(indicator_project_name(Some("gone"), &projects), None);
    }

    fn session(id: i64, status: SessionStatus, mode: SessionMode) -> Session {
        Session {
            id,
            created_at: 1_622_386_080_000,
            project_id: Some("p1".into()),
            status,
            raw_text: Some("uh hello".into()),
            clean_text: Some("Hello".into()),
            duration_ms: 11_000,
            transcription_model: "whisper".into(),
            cleanup_model: Some("claude".into()),
            mode,
            cleanup_fallback: false,
            config_snapshot_json: None,
            prompt_inputs_json: None,
            error_message: None,
        }
    }

    #[test]
    fn history_row_projects_fields() {
        let projects = ProjectCatalog::from_projects(vec![vp("p1", "Project One")]);
        let row = HistoryRow {
            serve_path: None,
            session: session(7, SessionStatus::Ok, SessionMode::Clipboard),
            latest_clean_text: Some("Hello there".into()),
        };
        let vm = history_row_vm(&row, &projects);
        assert_eq!(vm.session_id, 7);
        assert_eq!(vm.project_name.as_deref(), Some("Project One"));
        assert!(!vm.project_removed);
        assert_eq!(vm.latest_text.as_deref(), Some("Hello there"));
        assert_eq!(vm.duration_label, "0:11");
        assert!(vm.revisions.is_empty());
        assert_eq!(vm.timestamp, format_timestamp(1_622_386_080_000));
    }

    #[test]
    fn serve_row_extracts_project_path() {
        let projects = ProjectCatalog::default();
        let mut s = session(9, SessionStatus::Ok, SessionMode::Serve);
        s.project_id = None;
        s.config_snapshot_json = Some(
            serde_json::to_string(&crate::domain::RecordingConfigSnapshot {
                voice_json_path: Some("/code/thing".into()),
                ..Default::default()
            })
            .unwrap(),
        );
        let row = HistoryRow {
            serve_path: None,
            session: s,
            latest_clean_text: Some("x".into()),
        };
        let vm = history_row_vm(&row, &projects);
        assert_eq!(vm.serve_path.as_deref(), Some("/code/thing"));
    }

    #[test]
    fn revision_chain_starts_with_original_then_corrections() {
        use crate::history::models::Correction;
        let detail = SessionDetail {
            session: session(1, SessionStatus::Ok, SessionMode::Clipboard),
            corrections: vec![Correction {
                id: 1,
                session_id: 1,
                correction_attempt_id: 1,
                created_at: 1_622_386_140_000,
                instructions: "make it formal".into(),
                instructions_source: CorrectionSource::Typed,
                revised_clean_text: "Greetings".into(),
                cleanup_model: Some("claude".into()),
            }],
        };
        let chain = revision_chain(&detail);
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].source, "original");
        assert!(chain[0].instructions.is_empty());
        assert_eq!(chain[0].text, "Hello");
        assert_eq!(chain[1].source, "typed");
        assert_eq!(chain[1].instructions, "make it formal");
        assert_eq!(chain[1].text, "Greetings");
    }

    #[test]
    fn correction_target_projects_revision_count_and_mode() {
        let projects = ProjectCatalog::from_projects(vec![vp("p1", "Project One")]);
        let s = session(3, SessionStatus::Ok, SessionMode::Shell);
        let t = correction_target(&s, "current text", 2, &projects);
        assert_eq!(t.revision_count, 2);
        assert_eq!(t.latest_text, "current text");
        assert_eq!(t.mode, Mode::Shell);
        assert_eq!(t.project_name.as_deref(), Some("Project One"));
        assert!(!t.project_removed);
    }

    #[test]
    fn dependency_rows_reflect_blocker_and_degraded() {
        let deps = DependencyReport {
            api_key_source: ApiKeySource::Missing,
            claude_available: false,
            config_parse_error: false,
        };
        let rows = dependency_rows(&deps, false);
        // Missing key → OpenAiKey is a Blocker; missing claude → ClaudeCli degraded.
        let key = rows.iter().find(|r| r.id == DepId::OpenAiKey).unwrap();
        assert_eq!(key.state, DepState::Blocker);
        assert!(key.action_label.is_some());
        let claude = rows.iter().find(|r| r.id == DepId::ClaudeCli).unwrap();
        assert_eq!(claude.state, DepState::Degraded);
        assert!(
            claude.action_label.is_none(),
            "do not offer an unimplemented CLI picker"
        );
        // Healthy → both Ok, no action on the key row.
        let healthy = DependencyReport {
            api_key_source: ApiKeySource::Keychain,
            claude_available: true,
            config_parse_error: false,
        };
        let rows = dependency_rows(&healthy, true);
        let key = rows.iter().find(|r| r.id == DepId::OpenAiKey).unwrap();
        assert_eq!(key.state, DepState::Ok);
        assert!(key.action_label.is_none());
        assert_eq!(key.description, credential_store_description());
        #[cfg(target_os = "macos")]
        {
            let launch = rows.iter().find(|r| r.id == DepId::LaunchAtLogin).unwrap();
            assert_eq!(launch.status_word, "Enabled");
            assert_eq!(launch.action_label.as_deref(), Some("Disable"));
        }
        #[cfg(not(target_os = "macos"))]
        assert!(rows.iter().all(|r| r.id != DepId::LaunchAtLogin));
    }

    #[test]
    fn dependency_rows_use_platform_permission_wording() {
        let deps = DependencyReport {
            api_key_source: ApiKeySource::Keychain,
            claude_available: true,
            config_parse_error: false,
        };
        let rows = dependency_rows(&deps, false);
        let microphone = rows.iter().find(|r| r.id == DepId::Microphone).unwrap();
        let hotkeys = rows
            .iter()
            .find(|r| r.id == DepId::InputMonitoring)
            .unwrap();

        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                microphone.action_label.as_deref(),
                Some("Open System Settings")
            );
            assert_eq!(hotkeys.name, "Input monitoring");
            assert_eq!(
                hotkeys.action_label.as_deref(),
                Some("Open System Settings")
            );
        }
        #[cfg(target_os = "linux")]
        {
            assert!(microphone.action_label.is_none());
            assert_eq!(hotkeys.name, "X11 global shortcuts");
            assert!(hotkeys.description.contains("Wayland is unsupported"));
            assert_eq!(hotkeys.status_word, "X11 only");
            assert!(hotkeys.action_label.is_none());
        }
    }

    #[test]
    fn accelerator_glyphs_render_modifiers_and_key() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                accelerator_glyphs(&Accelerator::new(Modifiers::CTRL_ALT, "Space")),
                "⌃⌥Space"
            );
            assert_eq!(
                accelerator_glyphs(&Accelerator::new(Modifiers::CTRL_ALT, "KeyR")),
                "⌃⌥R"
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(
                accelerator_glyphs(&Accelerator::new(Modifiers::CTRL_ALT, "Space")),
                "Ctrl+Alt+Space"
            );
            assert_eq!(
                accelerator_glyphs(&Accelerator::new(Modifiers::CTRL_ALT, "KeyR")),
                "Ctrl+Alt+R"
            );
        }
        let mods = Modifiers {
            ctrl: false,
            alt: false,
            shift: true,
            meta: true,
        };
        #[cfg(target_os = "macos")]
        assert_eq!(accelerator_glyphs(&Accelerator::new(mods, "Digit5")), "⇧⌘5");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            accelerator_glyphs(&Accelerator::new(mods, "Digit5")),
            "Shift+Super+5"
        );
    }

    #[test]
    fn unbound_shortcut_does_not_display_an_active_default() {
        let bindings = [(HotkeyId::RecordClipboard, None)];
        assert_eq!(hotkey_rows(&bindings, &[])[0].combo, "Unbound");
        assert_eq!(binding_label(&bindings, HotkeyId::RecordClipboard), None);
    }

    #[test]
    fn hotkey_rows_flag_conflicts() {
        let bindings = vec![
            (
                HotkeyId::RecordClipboard,
                Some(Accelerator::default_for(HotkeyId::RecordClipboard)),
            ),
            (
                HotkeyId::OpenHistory,
                Some(Accelerator::default_for(HotkeyId::OpenHistory)),
            ),
        ];
        let rows = hotkey_rows(
            &bindings,
            &[(HotkeyId::OpenHistory, "test conflict".into())],
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "Record (clipboard)");
        assert!(!rows[0].conflict);
        assert!(rows[1].conflict);
        assert_eq!(rows[1].failure.as_deref(), Some("test conflict"));
        #[cfg(target_os = "macos")]
        assert_eq!(rows[1].combo, "⌃⌥V");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(rows[1].combo, "Ctrl+Alt+V");
    }
}
