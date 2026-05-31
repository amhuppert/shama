//! The repaint pump (spec § 5.6). egui is immediate-mode and only repaints on
//! input or an explicit request, but Shama's UI is driven by an off-thread actor
//! (state changes arrive on a `watch` channel; discrete events on a `broadcast`
//! channel). This module bridges that gap: whenever the actor publishes a new
//! [`AppState`] or emits a [`UiEvent`], it calls `request_repaint` on **every
//! open viewport** so the pill/toast/windows reflect the change immediately —
//! without busy-looping at 60fps when nothing is happening.
//!
//! Viewports never call backends directly: they read the latest [`AppState`]
//! (via the `watch` receiver the UI thread already holds) and emit
//! [`Command`]s back to the actor (spec § 5.6). This pump only handles the
//! *repaint timing*.
//!
//! Animations (dot pulse, spinner, level meter) need continuous frames while a
//! surface is *live*; [`needs_continuous_repaint`] tells a viewport whether to
//! request an immediate follow-up repaint each frame for its phase.
//!
//! [`AppState`]: crate::domain::state::AppState
//! [`UiEvent`]: crate::domain::events::UiEvent
//! [`Command`]: crate::domain::commands::Command

use tokio::sync::{broadcast, watch};

use crate::domain::events::UiEvent;
use crate::domain::state::{AppState, Phase};

/// A handle to a single open egui viewport that can be asked to repaint. The
/// real UI passes `egui::Context` (which is cheap to clone and `Send + Sync`);
/// tests pass a fake recording counter. Implemented for `egui::Context` below.
pub trait Repaintable: Send + Sync + 'static {
    /// Request a repaint of this viewport as soon as possible.
    fn request_repaint(&self);
    /// Whether this viewport is still open (closed viewports are pruned so the
    /// pump doesn't hold them alive forever).
    fn is_open(&self) -> bool {
        true
    }
}

impl Repaintable for egui::Context {
    fn request_repaint(&self) {
        // In egui 0.34 multi-viewport, requesting a repaint on the root context
        // wakes the event loop, which re-renders all viewports the app draws
        // (§ 5.6). We also nudge child viewports explicitly via their ids in the
        // UI layer if needed; here the root context suffices.
        egui::Context::request_repaint(self);
    }
}

/// Whether the indicator pill viewport is shown in this phase (spec § 5.6 /
/// FR-G3.2): the busy capture/processing phases + the three `Refining`
/// sub-states, but **not** `Idle`, `Error`, or `CorrectingAwaitingInstructions`
/// (the correction window is open then, with no work in progress). This is the
/// L5 show/dismiss predicate for the deferred indicator viewport; it must agree
/// with [`Phase::indicator_label`] (asserted in the tests). Pure → unit-tested.
pub fn phase_shows_indicator(phase: &Phase) -> bool {
    phase.indicator_label().is_some()
}

/// Whether a phase requires continuous per-frame repaints to drive its
/// animations (live dot pulse / spinner / level meter — handoff §05). Idle and
/// the editing-only correction state are static (only the timer in busy phases
/// ticks, which is itself continuous). Pure → unit-tested.
pub fn needs_continuous_repaint(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Recording
            | Phase::Transcribing
            | Phase::Cleaning
            | Phase::CorrectingRecordingInstr
            | Phase::CorrectingTranscribingInstr
            | Phase::CorrectingCleaning
    )
}

/// Drive repaints from the actor's `watch` + `broadcast` channels. Spawn this on
/// the Tokio runtime; it runs until both channels close. Each time the state
/// changes or an event arrives, it prunes closed viewports and repaints the
/// rest.
///
/// `viewports` is a shared, mutable list of open viewport handles (the UI layer
/// pushes a handle when it opens a window and the handle's [`Repaintable::is_open`]
/// flips to `false` on close). Using a closure to fetch the current list keeps
/// the pump decoupled from how the UI stores them.
pub async fn run_pump<F>(
    mut state_rx: watch::Receiver<AppState>,
    mut event_rx: broadcast::Receiver<UiEvent>,
    viewports: F,
) where
    F: Fn() -> Vec<std::sync::Arc<dyn Repaintable>> + Send + 'static,
{
    loop {
        tokio::select! {
            changed = state_rx.changed() => {
                if changed.is_err() {
                    // Actor dropped the state sender → shutting down.
                    break;
                }
                repaint_all(&viewports());
            }
            evt = event_rx.recv() => {
                match evt {
                    Ok(_) => repaint_all(&viewports()),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // We missed events but the latest state is in `watch`;
                        // a repaint reconciles the UI. Keep going.
                        repaint_all(&viewports());
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

/// Request a repaint on every open viewport, skipping closed ones.
pub fn repaint_all(viewports: &[std::sync::Arc<dyn Repaintable>]) {
    for vp in viewports {
        if vp.is_open() {
            vp.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A fake viewport that counts repaint requests and can be "closed".
    struct FakeViewport {
        repaints: AtomicUsize,
        open: AtomicBool,
    }
    impl FakeViewport {
        fn new() -> Arc<Self> {
            Arc::new(FakeViewport {
                repaints: AtomicUsize::new(0),
                open: AtomicBool::new(true),
            })
        }
        fn count(&self) -> usize {
            self.repaints.load(Ordering::SeqCst)
        }
        fn close(&self) {
            self.open.store(false, Ordering::SeqCst);
        }
    }
    impl Repaintable for FakeViewport {
        fn request_repaint(&self) {
            self.repaints.fetch_add(1, Ordering::SeqCst);
        }
        fn is_open(&self) -> bool {
            self.open.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn indicator_visible_in_busy_and_refining_only() {
        // Shown for capture/processing + the three Refining sub-states.
        for p in [
            Phase::Recording,
            Phase::Transcribing,
            Phase::Cleaning,
            Phase::CorrectingRecordingInstr,
            Phase::CorrectingTranscribingInstr,
            Phase::CorrectingCleaning,
        ] {
            assert!(phase_shows_indicator(&p), "{p:?} should show the pill");
        }
        // Hidden in Idle/Error and while the correction window awaits input.
        for p in [Phase::Idle, Phase::Error, Phase::CorrectingAwaitingInstructions] {
            assert!(!phase_shows_indicator(&p), "{p:?} should hide the pill");
        }
        // Must agree with the canonical label mapping (single source of truth).
        for p in [
            Phase::Idle,
            Phase::Recording,
            Phase::Transcribing,
            Phase::Cleaning,
            Phase::CorrectingAwaitingInstructions,
            Phase::CorrectingRecordingInstr,
            Phase::CorrectingTranscribingInstr,
            Phase::CorrectingCleaning,
            Phase::Error,
        ] {
            assert_eq!(phase_shows_indicator(&p), p.indicator_label().is_some());
        }
    }

    #[test]
    fn continuous_repaint_for_busy_phases_only() {
        for p in [
            Phase::Recording,
            Phase::Transcribing,
            Phase::Cleaning,
            Phase::CorrectingRecordingInstr,
            Phase::CorrectingTranscribingInstr,
            Phase::CorrectingCleaning,
        ] {
            assert!(needs_continuous_repaint(&p), "{p:?} should animate");
        }
        for p in [Phase::Idle, Phase::Error, Phase::CorrectingAwaitingInstructions] {
            assert!(!needs_continuous_repaint(&p), "{p:?} should be static");
        }
    }

    #[test]
    fn repaint_all_skips_closed_viewports() {
        let a = FakeViewport::new();
        let b = FakeViewport::new();
        let list: Vec<Arc<dyn Repaintable>> = vec![a.clone(), b.clone()];
        repaint_all(&list);
        assert_eq!(a.count(), 1);
        assert_eq!(b.count(), 1);
        // Close b; only a repaints next time.
        b.close();
        repaint_all(&list);
        assert_eq!(a.count(), 2);
        assert_eq!(b.count(), 1);
    }

    #[tokio::test]
    async fn pump_repaints_on_state_change_and_event() {
        let (state_tx, state_rx) = watch::channel(AppState::default());
        let (event_tx, event_rx) = broadcast::channel(8);
        let vp = FakeViewport::new();
        let vp_for_closure = vp.clone();
        let handle = tokio::spawn(run_pump(state_rx, event_rx, move || {
            vec![vp_for_closure.clone() as Arc<dyn Repaintable>]
        }));

        // A state change triggers a repaint.
        state_tx
            .send(AppState {
                phase: Phase::Recording,
                ..Default::default()
            })
            .unwrap();
        // An event triggers a repaint.
        event_tx
            .send(UiEvent::SessionCommitted {
                session_id: 1,
                status: crate::history::models::SessionStatus::Ok,
            })
            .unwrap();

        // Give the pump a moment to process both notifications.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(vp.count() >= 2, "expected ≥2 repaints, got {}", vp.count());

        // Dropping both senders ends the pump.
        drop(state_tx);
        drop(event_tx);
        let _ = tokio::time::timeout(std::time::Duration::from_millis(200), handle).await;
    }
}
