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
        last_session_id: None,
        mode,
        elapsed_ms: 11_000,
        health: Health::Ok,
    }
}

#[test]
fn pill_recording_with_project_snapshot() {
    let state = recording_state(Some("AI Resources"), Mode::Clipboard);
    let model = PillModel::from_state(&state, Some("AI Resources".into()))
        .expect("pill visible while Recording");
    let mut harness = themed_harness(egui::vec2(PILL_W, PILL_H), SNAPSHOT_PPP, move |ui| {
        show_pill(ui, &model, 0.0, true);
    });
    harness.snapshot("pill_recording_with_project");
}

#[test]
fn pill_recording_no_project_snapshot() {
    let state = recording_state(None, Mode::Clipboard);
    let model = PillModel::from_state(&state, None).expect("pill visible while Recording");
    let mut harness = themed_harness(egui::vec2(PILL_W, PILL_H), SNAPSHOT_PPP, move |ui| {
        show_pill(ui, &model, 0.0, true);
    });
    harness.snapshot("pill_recording_no_project");
}

#[test]
fn pill_shell_mode_with_project_snapshot() {
    let state = recording_state(Some("voice-to-text"), Mode::Shell);
    let model = PillModel::from_state(&state, Some("voice-to-text".into()))
        .expect("pill visible while Recording");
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
    let model = PillModel::from_state(&state, Some("AI Resources".into()))
        .expect("pill visible while Cleaning");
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
    let model = PillModel::from_state(&state, Some("AI Resources".into())).unwrap();
    assert_eq!(model.project_name.as_deref(), Some("AI Resources"));
}
