//! The recording indicator pill — the **hero surface** (handoff §07, `pill.css`
//! + `pill.jsx`).
//!
//! A small frameless, always-on-top, click-through-except-controls window
//! anchored top-center. The committed layout is the **Card**: a 3-row stack —
//! header (phase glyph · label · spacer · timer · cancel), full-width 28-bar
//! level meter, and a footer (folder · project · shell badge). It is hidden in
//! [`Phase::CorrectingAwaitingInstructions`] and all non-busy phases
//! (handoff §07 / FR-G3.2: the pill is only shown for in-progress work).
//!
//! The viewport (frameless / transparent / always-on-top / mouse-passthrough)
//! is created by the L5 bootstrap via `ViewportBuilder`; this module owns the
//! pure phase→presentation mapping ([`PillPresentation`]) and the egui drawing
//! ([`show_pill`]). The only interactive hit-target is the Cancel button, which
//! returns a [`PillAction`] the caller maps to [`Command::Cancel`].

use egui::{Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};

use crate::domain::ids::Mode;
use crate::domain::state::{AppState, Phase};

use super::theme::{accent, bg, border, glow, radius, space, text};
use super::widgets::{self, font, DotKind, MeterMode};

/// Minimum pill width (handoff §07 / `.pill-c { min-width: 232px }`).
pub const MIN_WIDTH: f32 = 232.0;

/// What the user can do from the pill. Mapped by the caller to a [`Command`].
///
/// [`Command`]: crate::domain::commands::Command
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillAction {
    /// The Cancel (× / Esc) control was activated — abort immediately
    /// (handoff §07: "aborts immediately and the window dismisses").
    Cancel,
}

/// The pill's per-phase presentation (handoff §07 "Phase → presentation"
/// table). Derived purely from a [`Phase`] so it is unit-tested.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PillPresentation {
    /// Header label ("Recording" / "Transcribing" / "Cleaning" / "Refining").
    pub label: &'static str,
    /// Header glyph: a pulsing live dot vs the processing spinner.
    pub glyph: PillGlyph,
    /// Meter animation mode.
    pub meter: MeterMode,
    /// Whether the surface reads as "live" (cyan border + glow, cyan timer).
    pub live: bool,
}

/// The header glyph variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillGlyph {
    /// Pulsing cyan dot (recording / re-dictating).
    LiveDot,
    /// Rotating spinner (processing).
    Spinner,
}

impl PillPresentation {
    /// Resolve the presentation for a phase, or `None` when the pill must be
    /// hidden (Idle, Error, AwaitingInstructions — handoff §07 / FR-G3.2).
    ///
    /// `Refining` (the three `Correcting*` work phases) shows a spinner and the
    /// processing meter while transcribing/cleaning, but a live dot + live
    /// meter while *re-dictating* instructions (`CorrectingRecordingInstr`),
    /// matching `pill.jsx` `PhaseGlyph({phase:"refining", live})`.
    pub fn for_phase(phase: &Phase) -> Option<Self> {
        let label = phase.indicator_label()?; // None ⇒ hidden
        let p = match phase {
            Phase::Recording => PillPresentation {
                label,
                glyph: PillGlyph::LiveDot,
                meter: MeterMode::Live,
                live: true,
            },
            Phase::Transcribing | Phase::Cleaning => PillPresentation {
                label,
                glyph: PillGlyph::Spinner,
                meter: MeterMode::Processing,
                live: false,
            },
            Phase::CorrectingRecordingInstr => PillPresentation {
                label, // "Refining"
                glyph: PillGlyph::LiveDot,
                meter: MeterMode::Live,
                live: true,
            },
            Phase::CorrectingTranscribingInstr | Phase::CorrectingCleaning => PillPresentation {
                label, // "Refining"
                glyph: PillGlyph::Spinner,
                meter: MeterMode::Processing,
                live: false,
            },
            // indicator_label() already returned None for these.
            Phase::Idle | Phase::CorrectingAwaitingInstructions => unreachable!(),
        };
        Some(p)
    }
}

/// The minimal data the pill draws, projected from [`AppState`] by the caller.
#[derive(Clone, Debug)]
pub struct PillModel {
    pub presentation: PillPresentation,
    /// Elapsed milliseconds (formatted to `m:ss`).
    pub elapsed_ms: u64,
    /// Active project display name, or `None` for `(no project)`.
    pub project_name: Option<String>,
    /// Whether the pipeline is in shell mode (violet badge in the footer).
    pub shell_mode: bool,
    /// Whether a Cancel control is offered (handoff §07: cancel btn).
    pub cancel_available: bool,
}

impl PillModel {
    /// Project a [`PillModel`] from app state, or `None` when the pill is hidden.
    pub fn from_state(state: &AppState, project_name: Option<String>) -> Option<Self> {
        let presentation = PillPresentation::for_phase(&state.phase)?;
        Some(PillModel {
            presentation,
            elapsed_ms: state.elapsed_ms,
            project_name,
            shell_mode: state.mode == Mode::Shell,
            cancel_available: state.phase.cancel_available(),
        })
    }
}

/// Draw the pill card into `ui` and return a [`PillAction`] if the user
/// activated a control this frame. `time` is `ctx.input(|i| i.time)` and drives
/// the dot pulse / spinner / meter; `reduced_motion` holds animations still.
pub fn show_pill(
    ui: &mut Ui,
    model: &PillModel,
    time: f64,
    reduced_motion: bool,
) -> Option<PillAction> {
    let p = model.presentation;

    let frame = egui::Frame::new()
        .fill(bg::SURFACE)
        .stroke(Stroke::new(
            1.0_f32,
            if p.live {
                // rgba(0,229,255,.35) live border.
                Color32::from_rgba_unmultiplied(0x00, 0xe5, 0xff, 89)
            } else {
                border::DEFAULT
            },
        ))
        .corner_radius(CornerRadius::same(radius::LG))
        .shadow(super::theme::shadow_pill())
        .inner_margin(egui::Margin {
            left: 13,
            right: 13,
            top: 11,
            bottom: 12,
        });

    let mut action = None;
    let inner = frame.show(ui, |ui| {
        ui.set_min_width(MIN_WIDTH - 26.0); // inner margin removed
        ui.spacing_mut().item_spacing = Vec2::new(space::SM, space::SM);

        // --- Row 1: header ---
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::SM;
            // Phase glyph (10px box).
            let (gr, _) = ui.allocate_exact_size(Vec2::new(14.0, 18.0), Sense::hover());
            match p.glyph {
                PillGlyph::LiveDot => widgets::paint_status_dot(
                    ui.painter(),
                    gr.center(),
                    DotKind::Live,
                    time,
                    reduced_motion,
                ),
                PillGlyph::Spinner => {
                    widgets::spinner(ui.painter(), gr.center(), 14.0, time, reduced_motion)
                }
            }
            // Phase label.
            ui.label(
                egui::RichText::new(p.label)
                    .font(widgets::mono(font::BODY_MONO))
                    .color(text::PRIMARY),
            );
            // Spacer.
            ui.add_space(ui.available_width() - timer_width(ui, model) - cancel_width(model));
            // Timer (cyan when live, secondary when processing; tabular mono).
            let timer_col = if p.live {
                accent::CYAN
            } else {
                text::SECONDARY
            };
            ui.label(
                egui::RichText::new(widgets::format_elapsed(model.elapsed_ms))
                    .font(widgets::mono(font::BODY_MONO))
                    .color(timer_col),
            );
            // Cancel button (22px circle, ghost → hover red tint).
            if model.cancel_available && cancel_button(ui, time).clicked() {
                action = Some(PillAction::Cancel);
            }
        });

        // --- Row 2: full-width meter ---
        let meter_h = 18.0;
        let (mrect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), meter_h), Sense::hover());
        widgets::level_meter(ui.painter(), mrect, p.meter, time, reduced_motion);

        // --- Row 3: footer ---
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.0;
            // Folder glyph (tertiary).
            let (fr, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
            super::icons::paint(
                ui.painter(),
                super::icons::Glyph::Folder,
                fr,
                text::TERTIARY,
            );
            // Project name (ellipsized, tertiary).
            let proj = model
                .project_name
                .clone()
                .unwrap_or_else(|| "(no project)".to_string());
            let proj = widgets::truncate_ellipsis(&proj, 32);
            ui.label(
                egui::RichText::new(proj)
                    .font(widgets::mono(font::HINT))
                    .color(text::TERTIARY),
            );
            if model.shell_mode {
                ui.add_space(ui.available_width().max(0.0));
                shell_badge(ui);
            }
        });
    });

    // Live glow: a second cyan shadow is approximated by a soft outer stroke.
    if p.live {
        ui.painter().rect_stroke(
            inner.response.rect.expand(2.0),
            CornerRadius::same(radius::LG),
            Stroke::new(2.0_f32, glow::LIVE),
            StrokeKind::Outside,
        );
    }

    action
}

/// Estimate the timer text width so the header spacer pushes it right.
fn timer_width(ui: &Ui, model: &PillModel) -> f32 {
    let g = ui.painter().layout_no_wrap(
        widgets::format_elapsed(model.elapsed_ms),
        widgets::mono(font::BODY_MONO),
        Color32::WHITE,
    );
    g.size().x
}

/// Reserve the cancel button's width (22px circle + gap) when shown.
fn cancel_width(model: &PillModel) -> f32 {
    if model.cancel_available {
        22.0 + 8.0
    } else {
        0.0
    }
}

/// The 22px circular cancel control (`.pill-cancel`): ghost at rest, red-tinted
/// on hover. Returns its [`egui::Response`].
fn cancel_button(ui: &mut Ui, _time: f64) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter();
    if hovered {
        painter.circle_filled(
            rect.center(),
            11.0,
            Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 31), // rgba(255,61,90,.12)
        );
        painter.circle_stroke(
            rect.center(),
            11.0,
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 89),
            ),
        );
    }
    let col = if hovered {
        accent::RED_TEXT
    } else {
        text::TERTIARY
    };
    // 13px × glyph.
    let g = Rect::from_center_size(rect.center(), Vec2::splat(13.0));
    super::icons::paint(painter, super::icons::Glyph::X, g, col);
    resp.on_hover_text("Cancel (esc)")
}

/// The violet `shell` footer badge (`.pill-shell`): terminal icon + "shell".
fn shell_badge(ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (ir, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
        super::icons::paint(
            ui.painter(),
            super::icons::Glyph::Terminal,
            ir,
            accent::VIOLET,
        );
        ui.label(
            egui::RichText::new("shell")
                .font(widgets::mono(font::CHIP))
                .color(accent::VIOLET),
        );
    });
}

/// Anchor the pill viewport top-center, just below the notch (handoff §07).
/// Given the screen width and a safe-area top inset, returns the top-left
/// position for a pill of `pill_width`. Pure so it can be unit-tested without a
/// windowing system.
pub fn top_center_position(screen_width: f32, safe_top: f32, pill_width: f32) -> Pos2 {
    let x = (screen_width - pill_width) / 2.0;
    // A small gap below the menu bar / notch safe area.
    let y = safe_top + 8.0;
    Pos2::new(x.max(0.0), y.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::state::Health;

    #[test]
    fn presentation_matches_handoff_table() {
        let rec = PillPresentation::for_phase(&Phase::Recording).unwrap();
        assert_eq!(rec.label, "Recording");
        assert_eq!(rec.glyph, PillGlyph::LiveDot);
        assert_eq!(rec.meter, MeterMode::Live);
        assert!(rec.live);

        for ph in [Phase::Transcribing, Phase::Cleaning] {
            let p = PillPresentation::for_phase(&ph).unwrap();
            assert_eq!(p.glyph, PillGlyph::Spinner);
            assert_eq!(p.meter, MeterMode::Processing);
            assert!(!p.live);
        }

        // Refining: re-dictation is live (dot), transcribe/clean are processing.
        let redict = PillPresentation::for_phase(&Phase::CorrectingRecordingInstr).unwrap();
        assert_eq!(redict.label, "Refining");
        assert_eq!(redict.glyph, PillGlyph::LiveDot);
        assert!(redict.live);
        let refine = PillPresentation::for_phase(&Phase::CorrectingCleaning).unwrap();
        assert_eq!(refine.label, "Refining");
        assert_eq!(refine.glyph, PillGlyph::Spinner);
        assert!(!refine.live);
    }

    #[test]
    fn pill_hidden_in_idle_and_awaiting() {
        assert!(PillPresentation::for_phase(&Phase::Idle).is_none());

        assert!(PillPresentation::for_phase(&Phase::CorrectingAwaitingInstructions).is_none());
        // And the model projection is correspondingly None.
        let s = AppState {
            phase: Phase::CorrectingAwaitingInstructions,
            ..Default::default()
        };
        assert!(PillModel::from_state(&s, Some("AI Resources".into())).is_none());
    }

    #[test]
    fn model_projects_shell_and_project_name() {
        let s = AppState {
            phase: Phase::Recording,
            mode: Mode::Shell,
            health: Health::Ok,
            ..Default::default()
        };
        let m = PillModel::from_state(&s, Some("AI Resources".into())).unwrap();
        assert!(m.shell_mode);
        assert_eq!(m.project_name.as_deref(), Some("AI Resources"));
        assert!(m.cancel_available);
    }

    #[test]
    fn top_center_centers_and_clamps() {
        // 1440 wide screen, 232 pill → x = 604.
        assert_eq!(top_center_position(1440.0, 0.0, 232.0).x, 604.0);
        // Safe-area top offsets y; never negative.
        assert_eq!(top_center_position(1440.0, 24.0, 232.0).y, 32.0);
        // Narrow screen clamps x to 0.
        assert_eq!(top_center_position(100.0, 0.0, 232.0).x, 0.0);
    }
}
