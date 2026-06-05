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
use egui_kittest::Harness;

use shama::domain::ids::Mode;
use shama::ui::correction::{
    show_correction, CorrectionAction, CorrectionFlags, CorrectionState, CorrectionTarget,
};
use shama::ui::theme;

/// `pixels_per_point` for snapshot tests: 2× for retina-crisp, agent-legible PNGs.
const SNAPSHOT_PPP: f32 = 2.0;
/// `pixels_per_point` for interaction tests: must be 1.0. egui scales the
/// AccessKit bounds it emits by `pixels_per_point`, but `kittest` feeds
/// `node.rect().center()` back as *logical* pointer coordinates — so at any
/// ppp ≠ 1.0 simulated clicks land at the wrong place and never register.
const INTERACTION_PPP: f32 = 1.0;

/// Build a [`Harness`] that hosts a surface exactly the way the real app does:
/// a full-bleed [`egui::CentralPanel`] inside a fixed-size viewport, with the
/// Shama design system installed. Mirrors `main.rs`'s correction viewport so the
/// screenshot is faithful to production layout (the `right_to_left` header/footer
/// anchor to the real window width instead of overflowing an unbounded panel).
///
/// The brand theme (fonts/visuals/spacing) must be on the [`egui::Context`]
/// before any surface lays out text in a named brand family, so we install it on
/// the first frame and skip drawing that frame (named families don't exist until
/// `set_fonts` lands); [`Harness::run`] then loops until the themed UI settles.
fn themed_harness<'a>(
    size: egui::Vec2,
    pixels_per_point: f32,
    mut draw: impl FnMut(&mut egui::Ui) + 'a,
) -> Harness<'a> {
    let mut installed = false;
    #[allow(deprecated)] // ctx-based `build` is the only entry that exposes a CentralPanel
    let mut harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(pixels_per_point)
        .build(move |ctx| {
            if !installed {
                theme::install_theme(ctx);
                installed = true;
                ctx.request_repaint();
                return;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme::bg::SURFACE))
                .show(ctx, |ui| draw(ui));
        });
    harness.run();
    harness
}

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
    CorrectionFlags { applying: false, dictating: false, transcribing: false }
}

#[test]
fn correction_default_snapshot() {
    let target = sample_target();
    let mut state = CorrectionState::default();
    let mut harness = themed_harness(egui::vec2(460.0, 520.0), SNAPSHOT_PPP, |ui| {
        show_correction(ui, &target, &mut state, idle_flags(), false, false, 0.0, true);
    });
    harness.snapshot("correction_default");
}

#[test]
fn correction_filled_snapshot() {
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.text = "make it one sentence; keep the name".into();
    let mut harness = themed_harness(egui::vec2(460.0, 520.0), SNAPSHOT_PPP, |ui| {
        show_correction(ui, &target, &mut state, idle_flags(), false, false, 0.0, true);
    });
    harness.snapshot("correction_filled");
}

#[test]
fn correction_failed_snapshot() {
    let target = sample_target();
    let mut state = CorrectionState::default();
    state.text = "this is a name, not a verb".into();
    let mut harness = themed_harness(egui::vec2(460.0, 560.0), SNAPSHOT_PPP, |ui| {
        // failed = true → red fail strip + "Retry" primary label.
        show_correction(ui, &target, &mut state, idle_flags(), true, false, 0.0, true);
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
    state.text = "make it formal".into();
    let action: std::cell::RefCell<Option<CorrectionAction>> = std::cell::RefCell::new(None);

    let mut harness = themed_harness(egui::vec2(460.0, 520.0), INTERACTION_PPP, |ui| {
        if let Some(a) = show_correction(ui, &target, &mut state, idle_flags(), false, false, 0.0, true) {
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
    state.text = "make it formal".into();
    let action: std::cell::RefCell<Option<CorrectionAction>> = std::cell::RefCell::new(None);

    let mut harness = themed_harness(egui::vec2(460.0, 520.0), INTERACTION_PPP, |ui| {
        if let Some(a) = show_correction(ui, &target, &mut state, idle_flags(), false, false, 0.0, true) {
            *action.borrow_mut() = Some(a);
        }
    });

    harness.get_by_label("Apply correction").click();
    harness.run();

    assert_eq!(
        *action.borrow(),
        Some(CorrectionAction::Submit { instructions: "make it formal".into() }),
    );
}
