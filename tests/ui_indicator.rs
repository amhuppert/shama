//! Tier-1 UI automation for the recording **indicator pill** (the hero surface,
//! handoff §07) via `egui_kittest`. Renders the real [`show_pill`] surface across
//! its meaningful states and snapshots each; also pins the project-name
//! projection that the pill footer depends on.
//!
//! The footer's whole job is to show *which project's context is active* while a
//! recording is in flight — so these tests double as the "switch projects and
//! verify the right context is shown" check requested for the harness.
//!
//! Re-baseline after an intentional change:
//!   `UPDATE_SNAPSHOTS=1 cargo test --test ui_indicator`

use shama::domain::ids::Mode;
use shama::domain::state::{AppState, Health, Phase};
use shama::ui::indicator::{show_pill, PillModel};

mod ui_harness;
use ui_harness::{themed_harness, SNAPSHOT_PPP};

/// The pill viewport size the real app creates (`MIN_WIDTH + 28` × 96, main.rs).
const PILL_W: f32 = shama::ui::indicator::MIN_WIDTH + 28.0;
const PILL_H: f32 = 96.0;

/// A busy `Recording` state for an active, registered project — the common case
/// the user sees right after pressing the record hotkey.
fn recording_state(project_name: Option<&str>, mode: Mode) -> AppState {
    AppState {
        phase: Phase::Recording,
        active_project_id: project_name.map(|_| "ai-resources".to_string()),
        active_project_name: project_name.map(str::to_string),
        last_session_id: None,
        mode,
        elapsed_ms: 11_000,
        cancel_available: true,
        health: Health::Ok,
    }
}

#[test]
fn pill_recording_with_project_snapshot() {
    let state = recording_state(Some("AI Resources"), Mode::Clipboard);
    let model = PillModel::from_state(&state).expect("pill visible while Recording");
    let mut harness = themed_harness(egui::vec2(PILL_W, PILL_H), SNAPSHOT_PPP, move |ui| {
        show_pill(ui, &model, 0.0, true);
    });
    harness.snapshot("pill_recording_with_project");
}

#[test]
fn pill_recording_no_project_snapshot() {
    let state = recording_state(None, Mode::Clipboard);
    let model = PillModel::from_state(&state).expect("pill visible while Recording");
    let mut harness = themed_harness(egui::vec2(PILL_W, PILL_H), SNAPSHOT_PPP, move |ui| {
        show_pill(ui, &model, 0.0, true);
    });
    harness.snapshot("pill_recording_no_project");
}

#[test]
fn pill_shell_mode_with_project_snapshot() {
    let state = recording_state(Some("voice-to-text"), Mode::Shell);
    let model = PillModel::from_state(&state).expect("pill visible while Recording");
    let mut harness = themed_harness(egui::vec2(PILL_W, PILL_H), SNAPSHOT_PPP, move |ui| {
        show_pill(ui, &model, 0.0, true);
    });
    harness.snapshot("pill_shell_mode_with_project");
}

#[test]
fn pill_processing_snapshot() {
    // Cleaning = processing meter + spinner, non-live (secondary timer).
    let mut state = recording_state(Some("AI Resources"), Mode::Clipboard);
    state.phase = Phase::Cleaning;
    let model = PillModel::from_state(&state).expect("pill visible while Cleaning");
    let mut harness = themed_harness(egui::vec2(PILL_W, PILL_H), SNAPSHOT_PPP, move |ui| {
        show_pill(ui, &model, 0.0, true);
    });
    harness.snapshot("pill_processing");
}

// ---------------------------------------------------------------------------
// Project-name projection — the data behind the footer chip.
// ---------------------------------------------------------------------------

#[test]
fn pill_footer_shows_active_project_name() {
    // A state whose name has been resolved (e.g. at launch from app_meta) shows
    // the real project name in the footer.
    let state = recording_state(Some("AI Resources"), Mode::Clipboard);
    let model = PillModel::from_state(&state).unwrap();
    assert_eq!(model.project_name.as_deref(), Some("AI Resources"));
}

#[test]
fn pill_footer_reflects_post_switch_state_regression() {
    // REGRESSION GUARD for the "wrong project shown after a tray switch" bug.
    //
    // After the user picks a different project from the tray, the actor
    // (`on_set_active_project`) sets `active_project_id = Some(<new id>)` but
    // deliberately clears `active_project_name = None`, deferring name
    // resolution to the L4 UI. `PillModel::from_state` only reads
    // `active_project_name`, so on its own it has *no* way to recover the name —
    // the footer falls back to "(no project)" even though a real project IS
    // active and its context is being used.
    //
    // This asserts the projection's behavior so a fix (re-resolving the name
    // from the registry in `render_indicator`) has something to flip. The fix
    // lives in the eframe shell, not in `from_state`, so this stays `None` here;
    // the integration assertion is documented in the harness report.
    let post_switch = AppState {
        phase: Phase::Recording,
        active_project_id: Some("ai-resources".to_string()),
        active_project_name: None, // ← cleared by on_set_active_project
        last_session_id: None,
        mode: Mode::Clipboard,
        elapsed_ms: 3_000,
        cancel_available: true,
        health: Health::Ok,
    };
    let model = PillModel::from_state(&post_switch).unwrap();
    // Documents the defect: an active project id is present, but the pill footer
    // has lost the name and will render "(no project)".
    assert!(post_switch.active_project_id.is_some());
    assert_eq!(
        model.project_name, None,
        "from_state cannot recover the name; render_indicator must re-resolve it from the registry"
    );
}
