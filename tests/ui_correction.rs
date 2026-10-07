//! Tier-1 UI automation for the Correction window via `egui_kittest` — the egui
//! equivalent of Playwright. These tests render the real [`show_correction`]
//! surface in-process (no window, no display server), drive it, and capture PNG
//! screenshots for visual-regression feedback.
//!
//! Two complementary mechanisms (see CLAUDE.md "agents drive the app"):
//! - **Snapshot tests** (here): render a surface in a fixed state and diff the
//!   pixels against a committed baseline in `tests/snapshots/`. Immediate-mode
//!   surfaces are pure `(state) → pixels`, so enumerating states + snapshotting
//!   is the robust way to "walk through every feature" with no flakiness.
//! - **Interaction tests** (`ui_correction_interaction`): query a widget by its
//!   AccessKit label, click it, and assert the emitted [`CorrectionAction`].
//!
//! Updating baselines after an intentional visual change:
//!   `UPDATE_SNAPSHOTS=1 cargo test --test ui_correction`
//! A failing snapshot writes `<name>.new.png` + `<name>.diff.png` next to the
//! baseline so the diff is eyeballable (by a human or an agent via Read).

use egui_kittest::kittest::Queryable; // brings get_by_label/get_by_role into scope

use shama::domain::ids::Mode;
use shama::ui::correction::{
    show_correction, CorrectionAction, CorrectionFlags, CorrectionState, CorrectionTarget,
};

mod ui_harness;
use ui_harness::{themed_harness, INTERACTION_PPP, SNAPSHOT_PPP};

/// A representative target for the Correction window.
fn sample_target() -> CorrectionTarget {
    CorrectionTarget {
        timestamp: "May 30, 2:48 PM".into(),
        project_name: Some("Shama".into()),
        project_removed: false,
        mode: Mode::Clipboard,
        latest_text: "Hey, so this is the current transcript that we want to refine.".into(),
        revision_count: 0,
    }
}

/// Idle "awaiting instructions" flags (nothing in flight).
fn idle_flags() -> CorrectionFlags {
    CorrectionFlags {
        applying: false,
        dictating: false,
        transcribing: false,
    }
}

#[test]
fn correction_default_snapshot() {
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.dictate_hotkey = Some("⌃⌥Space".into());
    let mut harness = themed_harness(egui::vec2(460.0, 520.0), SNAPSHOT_PPP, |ui| {
        show_correction(
            ui,
            &target,
            &mut state,
            idle_flags(),
            false,
            false,
            0.0,
            true,
        );
    });
    harness.snapshot("correction_default");
}

#[test]
fn correction_filled_snapshot() {
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.dictate_hotkey = Some("⌃⌥Space".into());
    state.text = "make it one sentence; keep the name".into();
    let mut harness = themed_harness(egui::vec2(460.0, 520.0), SNAPSHOT_PPP, |ui| {
        show_correction(
            ui,
            &target,
            &mut state,
            idle_flags(),
            false,
            false,
            0.0,
            true,
        );
    });
    harness.snapshot("correction_filled");
}

#[test]
fn correction_failed_snapshot() {
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.dictate_hotkey = Some("⌃⌥Space".into());
    state.text = "this is a name, not a verb".into();
    let mut harness = themed_harness(egui::vec2(460.0, 560.0), SNAPSHOT_PPP, |ui| {
        // failed = true → red fail strip + "Retry" primary label.
        show_correction(
            ui,
            &target,
            &mut state,
            idle_flags(),
            true,
            false,
            0.0,
            true,
        );
    });
    harness.snapshot("correction_failed");
}

#[test]
fn correction_dictate_emits_start_dictate() {
    // Interaction test (the egui equivalent of a Playwright click): query the
    // "Dictate instructions" button by its AccessKit label, click it, and assert
    // the surface emitted `StartDictate`. This proves the full automation loop —
    // accessible-label discovery → simulated pointer click → action emission —
    // and depends on the shared `widgets::button` exposing a `widget_info` label.
    //
    // We drive *this* button (not "Apply correction") because Apply currently
    // renders off-screen past the 460pt edge (see `correction_*_snapshot` and the
    // footer-overflow finding), so it cannot receive a pointer click at all.
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.dictate_hotkey = Some("⌃⌥Space".into());
    state.text = "make it formal".into();
    let action: std::cell::RefCell<Option<CorrectionAction>> = std::cell::RefCell::new(None);

    let mut harness = themed_harness(egui::vec2(460.0, 520.0), INTERACTION_PPP, |ui| {
        if let Some(a) = show_correction(
            ui,
            &target,
            &mut state,
            idle_flags(),
            false,
            false,
            0.0,
            true,
        ) {
            *action.borrow_mut() = Some(a);
        }
    });

    harness.get_by_label("Dictate instructions").click();
    harness.run();

    assert_eq!(*action.borrow(), Some(CorrectionAction::StartDictate));
}

#[test]
fn correction_apply_emits_submit() {
    // The primary action: clicking "Apply correction" must emit `Submit` with the
    // current instructions. This requires the button to actually be on-screen and
    // clickable at the spec'd 460pt width (regression guard for the footer that
    // used to push it off the right edge).
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.dictate_hotkey = Some("⌃⌥Space".into());
    state.text = "make it formal".into();
    let action: std::cell::RefCell<Option<CorrectionAction>> = std::cell::RefCell::new(None);

    let mut harness = themed_harness(egui::vec2(460.0, 520.0), INTERACTION_PPP, |ui| {
        if let Some(a) = show_correction(
            ui,
            &target,
            &mut state,
            idle_flags(),
            false,
            false,
            0.0,
            true,
        ) {
            *action.borrow_mut() = Some(a);
        }
    });

    harness.get_by_label("Apply correction").click();
    harness.run();

    assert_eq!(
        *action.borrow(),
        Some(CorrectionAction::Submit {
            instructions: "make it formal".into()
        }),
    );
}
