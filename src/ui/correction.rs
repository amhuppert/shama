//! The Correction window (handoff §11, `correction.jsx` + `windows.css`
//! `.corr-*`). A 460px window to refine the last result: re-runs cleanup on the
//! original transcript with the user's extra instruction; corrections stack on
//! the latest revision (multi-step).
//!
//! Contents (top→bottom): a target row (timestamp · project chip · shell badge),
//! a read-only "current text" well (labelled `rev N`), a multiline instructions
//! field, a Dictate toggle (primary while live), the "transcribed — edit before
//! applying" hint, an optional fail strip + Retry, and the footer (hint · Cancel
//! · primary Apply / Applying spinner).
//!
//! **Core promise (handoff §11): never discard the user's words on failure.**
//! The instruction text lives in [`CorrectionState`] (owned by the viewport) and
//! is preserved across a failed attempt; only a successful Apply (the window
//! closes on [`UiEvent::CorrectionCommitted`]) clears it.
//!
//! The viewport emits [`CorrectionAction`]s that the caller maps to
//! [`Command`]s; it never calls a backend directly (spec § 5.6).
//!
//! [`Command`]: crate::domain::commands::Command
//! [`UiEvent::CorrectionCommitted`]: crate::domain::events::UiEvent::CorrectionCommitted

use egui::Ui;

use crate::domain::ids::Mode;
use crate::domain::state::Phase;

use super::icons::{self, Glyph};
use super::theme::{accent, bg, radius, text};
use super::widgets::{self, font, BtnSize, BtnVariant, ChipTint};

/// Window width (handoff §17: "Correction 460px wide").
pub const WIDTH: f32 = 460.0;

/// The session being corrected (projected from the loaded base session).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CorrectionTarget {
    /// Display timestamp (e.g. "May 30, 2:48 PM").
    pub timestamp: String,
    /// Project display name, or `None` for `(no project)`.
    pub project_name: Option<String>,
    /// Whether the project has been removed from the registry (dashed chip).
    pub project_removed: bool,
    /// Original mode — drives the violet shell badge.
    pub mode: Mode,
    /// The latest revision text shown in the read-only well.
    pub latest_text: String,
    /// Revision count (0 = original only); shown as `rev N` when > 0.
    pub revision_count: usize,
}

/// What the user did in the Correction window this frame.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CorrectionAction {
    /// Apply the typed/dictated instructions (→ [`Command::SubmitCorrection`]).
    ///
    /// [`Command::SubmitCorrection`]: crate::domain::commands::Command::SubmitCorrection
    Submit { instructions: String },
    /// Start dictating instructions (→ `StartDictateInstructions`).
    StartDictate,
    /// Stop dictating (→ `StopDictateInstructions`).
    StopDictate,
    /// Close the window (Cancel / × / Esc).
    Cancel,
}

/// Viewport-owned editable state. The instruction text and the
/// last-injected-dictation marker live here so dictated text is appended once
/// and user edits are never lost on a failed attempt (handoff §11 promise).
#[derive(Clone, Default, Debug)]
pub struct CorrectionState {
    pub dictate_hotkey: Option<String>,
    /// The current instructions text (typed and/or dictated).
    pub text: String,
    /// The last dictated transcript we injected, so re-renders don't re-append.
    last_injected: Option<String>,
}

impl CorrectionState {
    /// Inject a freshly-transcribed dictation into the field exactly once,
    /// appending to any text the user already typed (mirrors `correction.jsx`'s
    /// `useEffect` injection). Subsequent calls with the same text are no-ops.
    pub fn inject_dictation(&mut self, transcribed: &str) {
        if transcribed.is_empty() {
            return;
        }
        if self.last_injected.as_deref() == Some(transcribed) {
            return;
        }
        self.last_injected = Some(transcribed.to_string());
        if self.text.trim().is_empty() {
            self.text = transcribed.to_string();
        } else {
            self.text = format!("{} {}", self.text.trim(), transcribed);
        }
    }

    /// Whether the green "transcribed — edit before applying" hint applies:
    /// only once a dictated transcript was injected this correction session,
    /// and not while a new dictation is live (mirrors `correction.jsx`, where
    /// the hint is gated on `transcribedInstr && !dictating`). Hand-typed text
    /// must not claim it was transcribed.
    pub fn show_transcribed_hint(&self, flags: CorrectionFlags) -> bool {
        self.last_injected.is_some() && !flags.dictating
    }
}

/// Phase-derived flags for the Correction UI (handoff §11 "States"). Pure so it
/// is unit-tested against the [`Phase`] machine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CorrectionFlags {
    /// Re-running cleanup (Applying spinner; field locked).
    pub applying: bool,
    /// Dictation sub-recording is live (Dictate button is primary "Stop").
    pub dictating: bool,
    /// Transcribing the dictated instructions (field locked, no submit).
    pub transcribing: bool,
}

impl CorrectionFlags {
    /// Derive the UI flags from the correction sub-phase.
    pub fn from_phase(phase: &Phase) -> Self {
        CorrectionFlags {
            applying: matches!(phase, Phase::CorrectingCleaning),
            dictating: matches!(phase, Phase::CorrectingRecordingInstr),
            transcribing: matches!(phase, Phase::CorrectingTranscribingInstr),
        }
    }

    /// Whether Apply is allowed: non-empty instructions, not applying, not
    /// dictating/transcribing (mirrors `correction.jsx` `canSubmit`).
    pub fn can_submit(&self, instructions: &str) -> bool {
        !instructions.trim().is_empty() && !self.applying && !self.dictating && !self.transcribing
    }
}

/// Draw the Correction window body into `ui`. Returns an action if the user
/// activated a control. `failed` shows the red fail strip + "Retry" label;
/// `show_transcribed_hint` shows the green "transcribed — edit before applying"
/// note. `time`/`reduced_motion` drive the Applying spinner.
#[allow(clippy::too_many_arguments)]
pub fn show_correction(
    ui: &mut Ui,
    target: &CorrectionTarget,
    state: &mut CorrectionState,
    flags: CorrectionFlags,
    failed: bool,
    show_transcribed_hint: bool,
    time: f64,
    reduced_motion: bool,
) -> Option<CorrectionAction> {
    let mut action = None;
    ui.set_width(WIDTH);

    // --- Header ---
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let (ir, _) = ui.allocate_exact_size(egui::Vec2::splat(16.0), egui::Sense::hover());
        icons::paint(ui.painter(), Glyph::Edit, ir, accent::CYAN);
        ui.label(
            egui::RichText::new("Correct last result")
                .font(widgets::display(font::WIN_TITLE))
                .color(text::PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::ghost_icon_button(ui, Glyph::X).clicked() {
                action = Some(CorrectionAction::Cancel);
            }
        });
    });
    ui.separator();
    ui.add_space(widgets::spacing::MD);

    // --- Target row ---
    widgets::well(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            let (cr, _) = ui.allocate_exact_size(egui::Vec2::splat(13.0), egui::Sense::hover());
            icons::paint(ui.painter(), Glyph::Clock, cr, text::TERTIARY);
            ui.label(
                egui::RichText::new(&target.timestamp)
                    .font(widgets::mono(font::HINT))
                    .color(text::SECONDARY),
            );
            match (&target.project_name, target.project_removed) {
                (Some(name), removed) => {
                    let tint = if removed {
                        ChipTint::RemovedNeutral
                    } else {
                        ChipTint::Neutral
                    };
                    let label = if removed {
                        format!("{name} · removed")
                    } else {
                        name.clone()
                    };
                    widgets::chip(ui, &label, tint);
                }
                (None, _) => {
                    widgets::chip(ui, "(no project)", ChipTint::Tertiary);
                }
            }
            if target.mode == Mode::Shell {
                widgets::chip(ui, "shell", ChipTint::Violet);
            }
        });
    });
    ui.add_space(widgets::spacing::MD);

    // --- Current text well ---
    let rev_label = if target.revision_count > 0 {
        format!("Current text · rev {}", target.revision_count)
    } else {
        "Current text".to_string()
    };
    widgets::section_label(ui, &rev_label);
    ui.add_space(widgets::spacing::XS);
    widgets::well(ui, |ui| {
        ui.label(
            egui::RichText::new(&target.latest_text)
                .font(widgets::body(font::PROSE))
                .color(text::SECONDARY),
        );
    });
    ui.add_space(widgets::spacing::MD);

    // --- Instructions field ---
    widgets::section_label(ui, "Refinement instructions");
    ui.add_space(widgets::spacing::XS);
    let locked = flags.dictating || flags.applying || flags.transcribing;
    let placeholder = if flags.dictating {
        "Listening…"
    } else {
        "e.g. don't strip the 'um's · this is a name, not a verb · make it one sentence"
    };
    ui.add_enabled_ui(!locked, |ui| {
        let edit = egui::TextEdit::multiline(&mut state.text)
            .font(widgets::mono(font::FIELD))
            .text_color(text::PRIMARY)
            .hint_text(egui::RichText::new(placeholder).color(text::TERTIARY))
            .desired_width(f32::INFINITY)
            .desired_rows(4)
            // Recessed `--bg-base` fill matching `.field` (handoff §15).
            .background_color(bg::BASE);
        let resp = ui.add(edit);
        // Cyan accent focus ring (radius-md), mirroring widgets::text_field —
        // never removed (handoff §15 focus-ring requirement).
        if resp.has_focus() {
            ui.painter().rect_stroke(
                resp.rect,
                egui::CornerRadius::same(radius::MD),
                egui::Stroke::new(1.0_f32, accent::CYAN),
                egui::StrokeKind::Inside,
            );
        }
    });
    ui.add_space(widgets::spacing::XS);

    // Dictate toggle + transcribed hint + chord hint.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 9.0;
        let dictate_label = if flags.dictating {
            "Stop dictating"
        } else {
            "Dictate instructions"
        };
        let dictate_variant = if flags.dictating {
            BtnVariant::Primary
        } else {
            BtnVariant::Default
        };
        if widgets::button(
            ui,
            dictate_label,
            dictate_variant,
            BtnSize::Small,
            !flags.applying,
        )
        .clicked()
        {
            action = Some(if flags.dictating {
                CorrectionAction::StopDictate
            } else {
                CorrectionAction::StartDictate
            });
        }
        if show_transcribed_hint && !flags.dictating {
            let (chr, _) = ui.allocate_exact_size(egui::Vec2::splat(13.0), egui::Sense::hover());
            icons::paint(ui.painter(), Glyph::Check, chr, accent::GREEN);
            ui.label(
                egui::RichText::new("transcribed — edit before applying")
                    .font(widgets::mono(font::HINT))
                    .color(accent::GREEN),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Keycaps (icon-rendered) rather than a plain-text "⌃⌥R" hint, whose
            // ⌃/⌥ glyphs aren't in egui's built-in fonts (they'd render as tofu).
            if let Some(chord) = &state.dictate_hotkey {
                widgets::keycap_strip(ui, chord, widgets::KeycapSize::Menu, false);
            }
        });
    });

    // --- Fail strip ---
    if failed {
        ui.add_space(widgets::spacing::MD);
        fail_strip(
            ui,
            "Cleanup failed — clipboard and history are unchanged. Edit the instructions and try again.",
        );
    }

    ui.add_space(widgets::spacing::MD);

    // --- Footer ---
    // CSS `.corr-actions` is `[hint] [flex:1 spacer] Cancel Apply`. Pin the
    // buttons to the right first, *then* let the hint wrap in whatever width is
    // left (mirroring the browser's `white-space: normal`). Rendering the hint
    // first in a non-wrapping row pushed the primary action off the 460px window.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 9.0;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Apply / Applying / Retry primary button (rightmost), then Cancel.
            let can_submit = flags.can_submit(&state.text);
            if flags.applying {
                applying_button(ui, time, reduced_motion);
            } else {
                let label = if failed { "Retry" } else { "Apply correction" };
                if widgets::button(ui, label, BtnVariant::Primary, BtnSize::Default, can_submit).clicked() {
                    action = Some(CorrectionAction::Submit {
                        instructions: state.text.clone(),
                    });
                }
            }
            if widgets::button(ui, "Cancel", BtnVariant::Default, BtnSize::Default, true).clicked() {
                action = Some(CorrectionAction::Cancel);
            }
            // Remaining left-hand width holds the hint, wrapping so it grows
            // downward instead of shoving the buttons off-screen.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                widgets::hint(
                    ui,
                    "Re-runs cleanup on the original transcript. Multi-step: corrections stack on the latest revision.",
                );
            });
        });
    });

    action
}

/// The red fail strip (`.corr-fail`).
fn fail_strip(ui: &mut Ui, message: &str) {
    egui::Frame::new()
        .fill(egui::Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 20)) // ~0.08
        .stroke(egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 64),
        ))
        .corner_radius(egui::CornerRadius::same(super::theme::radius::MD))
        .inner_margin(egui::Margin::symmetric(11, 9))
        .show(ui, |ui| {
            // `.corr-fail` is `align-items: flex-start` with a wrapping message.
            // `horizontal_top` keeps the warn icon at the first line; wrapping the
            // label keeps the strip within the 460px window (an unwrapped label
            // here widened the whole column and pushed the footer buttons off).
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                let (ir, _) = ui.allocate_exact_size(egui::Vec2::splat(15.0), egui::Sense::hover());
                icons::paint(ui.painter(), Glyph::Warn, ir, accent::RED_TEXT);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                ui.label(
                    egui::RichText::new(message)
                        .font(widgets::mono(font::HINT))
                        .color(accent::RED_TEXT),
                );
            });
        });
}

/// The primary "Applying…" button with an inverse spinner (field-locked state).
fn applying_button(ui: &mut Ui, time: f64, reduced_motion: bool) {
    let pad = egui::Vec2::new(13.0, 7.0);
    let galley = ui.painter().layout_no_wrap(
        "Applying…".to_string(),
        widgets::mono(font::BODY_MONO),
        text::INVERSE,
    );
    let desired = egui::Vec2::new(
        galley.size().x + 18.0 + pad.x * 2.0,
        galley.size().y + pad.y * 2.0,
    );
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(super::theme::radius::MD),
        accent::CYAN,
    );
    // Inverse spinner on the left.
    let spin_center = egui::Pos2::new(rect.left() + pad.x + 6.5, rect.center().y);
    // Draw a dark track + inverse arc.
    painter.circle_stroke(
        spin_center,
        6.0,
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgba_unmultiplied(6, 9, 15, 77)),
    );
    let t = if reduced_motion {
        0.0
    } else {
        (time / 0.8) % 1.0
    };
    let start = (t as f32) * std::f32::consts::TAU;
    for s in 0..8 {
        let a0 = start + std::f32::consts::FRAC_PI_2 * (s as f32 / 8.0);
        let a1 = start + std::f32::consts::FRAC_PI_2 * ((s + 1) as f32 / 8.0);
        painter.line_segment(
            [
                spin_center + egui::Vec2::angled(a0) * 6.0,
                spin_center + egui::Vec2::angled(a1) * 6.0,
            ],
            egui::Stroke::new(2.0_f32, text::INVERSE),
        );
    }
    painter.galley(
        egui::Pos2::new(
            rect.left() + pad.x + 18.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        text::INVERSE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_derive_from_phase() {
        assert_eq!(
            CorrectionFlags::from_phase(&Phase::CorrectingCleaning),
            CorrectionFlags {
                applying: true,
                dictating: false,
                transcribing: false
            }
        );
        assert_eq!(
            CorrectionFlags::from_phase(&Phase::CorrectingRecordingInstr),
            CorrectionFlags {
                applying: false,
                dictating: true,
                transcribing: false
            }
        );
        assert_eq!(
            CorrectionFlags::from_phase(&Phase::CorrectingTranscribingInstr),
            CorrectionFlags {
                applying: false,
                dictating: false,
                transcribing: true
            }
        );
        let idle = CorrectionFlags::from_phase(&Phase::CorrectingAwaitingInstructions);
        assert!(!idle.applying && !idle.dictating && !idle.transcribing);
    }

    #[test]
    fn transcribed_hint_requires_an_injected_dictation_not_typed_text() {
        let awaiting = CorrectionFlags::from_phase(&Phase::CorrectingAwaitingInstructions);
        let dictating = CorrectionFlags::from_phase(&Phase::CorrectingRecordingInstr);

        // Hand-typed text alone must NOT claim it was transcribed.
        let typed = CorrectionState {
            text: "make it shorter".into(),
            ..Default::default()
        };
        assert!(!typed.show_transcribed_hint(awaiting));

        // After a dictation is injected the hint shows — but not while a new
        // dictation is live.
        let mut dictated = CorrectionState::default();
        dictated.inject_dictation("spoken fix");
        assert!(dictated.show_transcribed_hint(awaiting));
        assert!(!dictated.show_transcribed_hint(dictating));
    }

    #[test]
    fn can_submit_requires_text_and_idle() {
        let awaiting = CorrectionFlags::from_phase(&Phase::CorrectingAwaitingInstructions);
        assert!(awaiting.can_submit("make it shorter"));
        assert!(!awaiting.can_submit("   ")); // whitespace only
        assert!(!awaiting.can_submit("")); // empty
                                           // Cannot submit while applying / dictating / transcribing.
        assert!(!CorrectionFlags::from_phase(&Phase::CorrectingCleaning).can_submit("x"));
        assert!(!CorrectionFlags::from_phase(&Phase::CorrectingRecordingInstr).can_submit("x"));
        assert!(!CorrectionFlags::from_phase(&Phase::CorrectingTranscribingInstr).can_submit("x"));
    }

    #[test]
    fn dictation_injects_once_and_appends() {
        let mut s = CorrectionState::default();
        s.inject_dictation("make it formal");
        assert_eq!(s.text, "make it formal");
        // Same text again is a no-op (no duplication).
        s.inject_dictation("make it formal");
        assert_eq!(s.text, "make it formal");
        // A *new* dictation appends to existing text.
        s.inject_dictation("and concise");
        assert_eq!(s.text, "make it formal and concise");
    }

    #[test]
    fn dictation_appends_to_typed_text() {
        let mut s = CorrectionState {
            text: "keep names".into(),
            last_injected: None,
            ..Default::default()
        };
        s.inject_dictation("drop filler words");
        assert_eq!(s.text, "keep names drop filler words");
    }

    #[test]
    fn empty_dictation_is_ignored() {
        let mut s = CorrectionState {
            text: "x".into(),
            last_injected: None,
            ..Default::default()
        };
        s.inject_dictation("");
        assert_eq!(s.text, "x");
    }

    #[test]
    fn failed_attempt_preserves_user_words() {
        // The core promise: after a failure the viewport state retains the text.
        // We model "failure" as the phase returning to AwaitingInstructions with
        // the same CorrectionState — the text field is never cleared by the UI.
        let mut s = CorrectionState {
            text: "this is a name not a verb".into(),
            last_injected: None,
            ..Default::default()
        };
        let flags = CorrectionFlags::from_phase(&Phase::CorrectingAwaitingInstructions);
        // can_submit stays true so the user can Retry with the same words.
        assert!(flags.can_submit(&s.text));
        // Re-injecting an old dictation does not wipe typed edits.
        s.last_injected = Some("old".into());
        s.inject_dictation("old");
        assert_eq!(s.text, "this is a name not a verb");
    }
}
