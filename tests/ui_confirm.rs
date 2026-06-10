//! Tier-1 UI automation for the quit-confirmation dialog (FR-G9.3/9.4) via
//! `egui_kittest`: one snapshot per §5.3 wording family (discard vs
//! cleanup-fallback), plus an interaction check that the buttons emit the
//! right action.
//!
//! Re-baseline after an intentional change:
//!   `UPDATE_SNAPSHOTS=1 cargo test --test ui_confirm`

use std::cell::RefCell;
use std::rc::Rc;

use egui_kittest::kittest::Queryable; // brings get_by_label into scope

use shama::domain::state::Phase;
use shama::ui::confirm::{
    quit_confirm_message, show_quit_confirm, QuitConfirmAction, HEIGHT, WIDTH,
};

mod ui_harness;
use ui_harness::{themed_harness, INTERACTION_PPP, SNAPSHOT_PPP};

#[test]
fn quit_confirm_recording_snapshot() {
    let message = quit_confirm_message(&Phase::Recording).unwrap();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), SNAPSHOT_PPP, move |ui| {
        show_quit_confirm(ui, message);
    });
    harness.snapshot("quit_confirm_recording");
}

#[test]
fn quit_confirm_cleaning_snapshot() {
    // FR-G9.4 wording: warns about the clipboard fallback, not a discard.
    let message = quit_confirm_message(&Phase::Cleaning).unwrap();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), SNAPSHOT_PPP, move |ui| {
        show_quit_confirm(ui, message);
    });
    harness.snapshot("quit_confirm_cleaning");
}

#[test]
fn quit_button_confirms_and_keep_working_dismisses() {
    let action: Rc<RefCell<Option<QuitConfirmAction>>> = Rc::new(RefCell::new(None));
    let sink = action.clone();
    let message = quit_confirm_message(&Phase::Transcribing).unwrap();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), INTERACTION_PPP, move |ui| {
        if let Some(a) = show_quit_confirm(ui, message) {
            *sink.borrow_mut() = Some(a);
        }
    });

    harness.get_by_label("Quit").click();
    harness.run();
    assert_eq!(*action.borrow(), Some(QuitConfirmAction::ConfirmQuit));

    harness.get_by_label("Keep working").click();
    harness.run();
    assert_eq!(*action.borrow(), Some(QuitConfirmAction::KeepWorking));
}
