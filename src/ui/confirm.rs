//! Quit-confirmation dialog (FR-G9.3/9.4, spec § 5.3 "Quit" column): tray
//! "Quit" while work is in flight asks before cancelling — it never aborts the
//! user's work implicitly. The phase → copy mapping and the draw fn are pure so
//! both are unit-testable without a window; `main.rs` hosts the surface in a
//! small always-on-top viewport and routes the action.

use egui::Ui;

use crate::domain::state::Phase;

use super::icons::{self, Glyph};
use super::theme::{accent, text};
use super::widgets::{self, font, BtnSize, BtnVariant};

/// Dialog window size (logical points).
pub const WIDTH: f32 = 420.0;
pub const HEIGHT: f32 = 132.0;

/// What the user chose this frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QuitConfirmAction {
    /// Cancel/discard the in-flight work with its §5.3 durable behavior, quit.
    ConfirmQuit,
    /// Keep working (dismiss the dialog, nothing is cancelled).
    KeepWorking,
}

/// Phase-specific confirmation copy (§ 5.3 Quit column: discard vs cancel vs
/// the FR-G9.4 cleanup-fallback wording). `None` means nothing in flight needs
/// confirming (Idle / Error) — quit may proceed immediately.
pub fn quit_confirm_message(phase: &Phase) -> Option<&'static str> {
    match phase {
        Phase::Recording => Some("Discard the in-progress recording and quit?"),
        Phase::Transcribing => Some("Cancel the in-flight transcription and quit?"),
        Phase::Cleaning => {
            Some("Cancel cleanup and quit? The raw transcript will be copied to the clipboard.")
        }
        Phase::CorrectingAwaitingInstructions => Some("Cancel the correction and quit?"),
        Phase::CorrectingRecordingInstr => Some("Discard the refinement recording and quit?"),
        Phase::CorrectingTranscribingInstr | Phase::CorrectingCleaning => {
            Some("Cancel the correction attempt and quit?")
        }
        Phase::Idle => None,
    }
}

/// Draw the dialog body. Returns the user's choice this frame, if any
/// (Esc = keep working).
pub fn show_quit_confirm(ui: &mut Ui, message: &str) -> Option<QuitConfirmAction> {
    let mut action = None;

    // --- Header: warning glyph + title ---
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let (ir, _) = ui.allocate_exact_size(egui::Vec2::splat(16.0), egui::Sense::hover());
        icons::paint(ui.painter(), Glyph::Warn, ir, accent::AMBER);
        ui.label(
            egui::RichText::new("Quit Shama?")
                .font(widgets::display(font::WIN_TITLE))
                .color(text::PRIMARY),
        );
    });
    ui.add_space(8.0);

    // --- Phase-specific consequence ---
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
    ui.label(
        egui::RichText::new(message)
            .font(widgets::body(13.0))
            .color(text::SECONDARY),
    );
    ui.add_space(12.0);

    // --- Actions: danger "Quit" pinned right, "Keep working" beside it ---
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        if widgets::button(ui, "Quit", BtnVariant::Danger, BtnSize::Default, true).clicked() {
            action = Some(QuitConfirmAction::ConfirmQuit);
        }
        if widgets::button(
            ui,
            "Keep working",
            BtnVariant::Default,
            BtnSize::Default,
            true,
        )
        .clicked()
        {
            action = Some(QuitConfirmAction::KeepWorking);
        }
    });

    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        action = Some(QuitConfirmAction::KeepWorking);
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_confirm_message_covers_every_busy_phase_and_skips_idle() {
        // § 5.3 Quit column: every busy phase confirms; Idle quits at once.
        assert!(quit_confirm_message(&Phase::Recording)
            .unwrap()
            .contains("Discard"));
        assert!(quit_confirm_message(&Phase::Transcribing)
            .unwrap()
            .contains("transcription"));
        // FR-G9.4: cleaning warns about the clipboard fallback, not discard.
        let cleaning = quit_confirm_message(&Phase::Cleaning).unwrap();
        assert!(cleaning.contains("clipboard"));
        assert!(quit_confirm_message(&Phase::CorrectingAwaitingInstructions).is_some());
        assert!(quit_confirm_message(&Phase::CorrectingRecordingInstr)
            .unwrap()
            .contains("Discard"));
        assert!(quit_confirm_message(&Phase::CorrectingTranscribingInstr).is_some());
        assert!(quit_confirm_message(&Phase::CorrectingCleaning).is_some());
        assert!(quit_confirm_message(&Phase::Idle).is_none());
    }
}
