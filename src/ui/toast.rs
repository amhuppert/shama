//! The result toast (handoff §08). Replaces the pill on completion at the same
//! top-center anchor: pill radius, `--bg-surface` fill, 8px 15px padding, pill
//! shadow, auto-dismiss ~2.6s.
//!
//! Two kinds:
//! - **Success** (green): green check + green text on a `rgba(0,230,118,.35)`
//!   border — "Cleaned · copied to clipboard" / "Revised · copied to clipboard".
//! - **Cleanup fallback** (amber): amber warn icon + amber text +
//!   `rgba(255,179,0,.35)` border — "Raw transcript · copied (cleanup
//!   unavailable)".
//!
//! The toast is driven by the actor's terminal [`UiEvent`]s
//! ([`SessionCommitted`]/[`CorrectionCommitted`] → success; the fallback variant
//! when the committed session status is `cleanup_fallback`). This module owns
//! the pure copy/styling mapping ([`ToastModel`]) and the drawing; the L5 layer
//! owns the timing/dismissal of the toast viewport.
//!
//! [`UiEvent`]: crate::domain::events::UiEvent
//! [`SessionCommitted`]: crate::domain::events::UiEvent::SessionCommitted
//! [`CorrectionCommitted`]: crate::domain::events::UiEvent::CorrectionCommitted

use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Sense, Stroke, StrokeKind, Ui, Vec2};

use super::icons::{self, Glyph};
use super::theme::{accent, bg, radius};
use super::widgets::{self, font};

/// Auto-dismiss duration (handoff §08: "Auto-dismisses ~2.6s").
pub const AUTO_DISMISS: Duration = Duration::from_millis(2600);

/// Which toast face to show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    /// Green success — cleaned/revised text copied.
    Success,
    /// Amber cleanup-fallback — raw transcript copied, cleanup unavailable.
    CleanupFallback,
}

impl ToastKind {
    /// (icon, accent color, border color) for the kind.
    fn style(self) -> (Glyph, Color32, Color32) {
        match self {
            // green text + rgba(0,230,118,.35) border.
            ToastKind::Success => (
                Glyph::Check,
                accent::GREEN,
                Color32::from_rgba_unmultiplied(0x00, 0xe6, 0x76, 89),
            ),
            // amber text + rgba(255,179,0,.35) border.
            ToastKind::CleanupFallback => (
                Glyph::Warn,
                accent::AMBER,
                Color32::from_rgba_unmultiplied(0xff, 0xb3, 0x00, 89),
            ),
        }
    }
}

/// A ready-to-draw toast: kind + message text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ToastModel {
    pub kind: ToastKind,
    pub message: String,
}

impl ToastModel {
    /// Success toast for a normal clipboard/serve completion (handoff §08
    /// "Cleaned · copied to clipboard").
    pub fn cleaned() -> Self {
        ToastModel {
            kind: ToastKind::Success,
            message: "Cleaned · copied to clipboard".into(),
        }
    }

    /// Success toast for a correction revision (handoff §08 "Revised · copied to
    /// clipboard").
    pub fn revised() -> Self {
        ToastModel {
            kind: ToastKind::Success,
            message: "Revised · copied to clipboard".into(),
        }
    }

    /// Cleanup-fallback toast (handoff §08 "Raw transcript · copied (cleanup
    /// unavailable)").
    pub fn cleanup_fallback() -> Self {
        ToastModel {
            kind: ToastKind::CleanupFallback,
            message: "Raw transcript · copied (cleanup unavailable)".into(),
        }
    }
}

/// The currently-showing toast plus its auto-dismiss deadline (L5 wiring). The
/// eframe loop holds one of these; it is set when a terminal [`UiEvent`] arrives
/// and cleared once `now >= deadline`. Kept here (not in `main.rs`) so the
/// deadline arithmetic — the only non-trivial, headless-testable piece of the
/// toast lifecycle — is colocated + unit-tested.
///
/// [`UiEvent`]: crate::domain::events::UiEvent
#[derive(Clone, Debug)]
pub struct ActiveToast {
    pub model: ToastModel,
    /// The instant at which the toast should disappear (`shown_at + AUTO_DISMISS`).
    pub deadline: Instant,
}

impl ActiveToast {
    /// Begin showing `model` now; it auto-dismisses [`AUTO_DISMISS`] later.
    pub fn show(model: ToastModel, now: Instant) -> Self {
        ActiveToast {
            model,
            deadline: now + AUTO_DISMISS,
        }
    }

    /// Whether the toast is still visible at `now` (i.e. before its deadline).
    pub fn is_visible(&self, now: Instant) -> bool {
        now < self.deadline
    }

    /// Time remaining until auto-dismiss, or [`Duration::ZERO`] once elapsed.
    /// Used to schedule the next repaint (`ctx.request_repaint_after(..)`) so the
    /// toast disappears without further user input.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }
}

/// Draw the toast into `ui`. The viewport (top-center, same anchor as the pill)
/// and the ~2.6s dismissal are owned by the caller; this paints the chip and
/// **centres it horizontally** in the available width.
///
/// The toast viewport is wider than any single message (it is sized for the
/// longest one), and the recording pill it replaces fills its own viewport — so
/// a left-aligned chip would visibly jump left when the pill→toast swap happens
/// (reported). We measure the chip with its real font and pad the left edge so
/// the chip's centre matches the viewport centre (hence the pill's centre, since
/// both viewports are anchored top-centre on the same display).
pub fn show_toast(ui: &mut Ui, model: &ToastModel) {
    // Chip metrics, shared between the width measurement and the drawing so they
    // can't drift out of sync.
    const MARGIN_X: i8 = 15; // horizontal inner margin (each side)
    const ICON: f32 = 15.0; // phase icon box
    const GAP: f32 = 8.0; // icon↔label spacing

    let (glyph, fg, border_c) = model.kind.style();

    // Width the chip will occupy: both margins + icon + gap + the laid-out text.
    let text_w = ui
        .painter()
        .layout_no_wrap(model.message.clone(), widgets::mono(font::BODY_MONO), fg)
        .size()
        .x;
    let chip_w = 2.0 * MARGIN_X as f32 + ICON + GAP + text_w;
    let pad = ((ui.available_width() - chip_w) / 2.0).max(0.0);

    ui.horizontal(|ui| {
        ui.add_space(pad);
        egui::Frame::new()
            .fill(bg::SURFACE)
            .stroke(Stroke::new(1.0_f32, border_c))
            // Fully-rounded pill (`.cliptoast { border-radius: 9999px }`, handoff
            // §08), NOT the 10px card radius — the toast is a lozenge that hugs
            // its text, distinct from the rounded-rect indicator card.
            .corner_radius(CornerRadius::same(radius::PILL))
            .shadow(super::theme::shadow_pill())
            .inner_margin(egui::Margin::symmetric(MARGIN_X, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(ICON), Sense::hover());
                    icons::paint(ui.painter(), glyph, ir, fg);
                    ui.label(
                        egui::RichText::new(&model.message)
                            .font(widgets::mono(font::BODY_MONO))
                            .color(fg),
                    );
                });
            });
    });
    // Border emphasis: the design border is ~0.35 alpha — already applied as the
    // frame stroke above; nothing further to paint.
    let _ = StrokeKind::Inside; // (kept import honest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_dismiss_is_about_2_6s() {
        assert_eq!(AUTO_DISMISS, Duration::from_millis(2600));
    }

    #[test]
    fn success_and_fallback_have_distinct_copy_and_icons() {
        let cleaned = ToastModel::cleaned();
        assert_eq!(cleaned.kind, ToastKind::Success);
        assert!(cleaned.message.contains("copied to clipboard"));
        assert_eq!(cleaned.kind.style().0, Glyph::Check);

        let revised = ToastModel::revised();
        assert_eq!(revised.kind, ToastKind::Success);
        assert!(revised.message.starts_with("Revised"));

        let fb = ToastModel::cleanup_fallback();
        assert_eq!(fb.kind, ToastKind::CleanupFallback);
        assert!(fb.message.contains("cleanup unavailable"));
        assert_eq!(fb.kind.style().0, Glyph::Warn);
        // The two faces use different accents.
        assert_ne!(cleaned.kind.style().1, fb.kind.style().1);
    }

    #[test]
    fn active_toast_visible_until_deadline_then_hidden() {
        let t0 = Instant::now();
        let toast = ActiveToast::show(ToastModel::cleaned(), t0);
        // Visible right away and just before the deadline.
        assert!(toast.is_visible(t0));
        assert!(toast.is_visible(t0 + Duration::from_millis(2599)));
        // Remaining shrinks toward zero.
        assert_eq!(toast.remaining(t0), AUTO_DISMISS);
        assert_eq!(
            toast.remaining(t0 + Duration::from_millis(600)),
            Duration::from_millis(2000)
        );
        // At/after the deadline it is hidden and remaining is zero (saturating).
        assert!(!toast.is_visible(t0 + AUTO_DISMISS));
        assert!(!toast.is_visible(t0 + Duration::from_secs(10)));
        assert_eq!(
            toast.remaining(t0 + Duration::from_secs(10)),
            Duration::ZERO
        );
    }
}
