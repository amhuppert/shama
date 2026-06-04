//! macOS recording-indicator overlay backend (spec § 8 `OverlayBackend`; FR-G3.x).
//!
//! ## Strategy (and an explicit TODO)
//!
//! The indicator is a prewarmed egui **viewport** owned by the eframe loop
//! (created at startup, kept hidden until `Recording`, FR-G3.1). Per the § 8
//! matrix the macOS target should wrap that viewport in an `NSPanel`
//! (status-bar level, non-activating, all-Spaces, click-through except
//! controls, FR-G3.3). Full `NSPanel` specialization (re-parenting eframe's
//! `NSWindow`, flipping `NSWindowStyleMask`/level/collectionBehavior, and
//! `setIgnoresMouseEvents`) is **deferred** — see `TODO(FR-G3.3)` below — and is
//! implemented in the main-thread `PrepareIndicator`/`ShowIndicator` handlers
//! (L4/L5 `ui/indicator.rs`) where the live `NSWindow` ptr is reachable. This
//! backend implements the **documented viewport-config fallback** from the same
//! matrix (`always_on_top` + `decorations(false)` + `transparent(true)`) by
//! marshaling create/show/update/dismiss to that main-thread owner via
//! [`MainThreadProxy`]; the actual `ViewportBuilder` flags are set there.
//!
//! All four trait methods are **non-blocking**: they mint/track an opaque
//! [`OverlayHandle`] locally (an atomic counter — the main-thread side keys its
//! viewport by this id) and fire a detached [`MainThreadCommand`] rather than
//! awaiting a reply, because the trait surface is synchronous and an indicator
//! show must never stall the actor (FR-G3.1's 50 ms budget). A closed proxy is
//! logged best-effort.
//!
//! The notch-aware top-center anchor math ([`compute_anchor`]) is **pure** and
//! the OS-independent piece (FR-G3.5); the main-thread handler feeds it
//! `NSScreen` geometry. It is the part most worth unit-testing and is the
//! contract the NSPanel specialization must honor.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::platform::{
    IndicatorConfig, IndicatorState, MainThreadCommand, MainThreadProxy, OverlayBackend,
    OverlayHandle,
};
use crate::error::Result;

/// macOS overlay backend (marshals viewport ops to the main thread).
pub struct MacosOverlayBackend {
    proxy: MainThreadProxy,
    next_handle: AtomicU64,
}

impl MacosOverlayBackend {
    pub fn new(proxy: MainThreadProxy) -> Self {
        MacosOverlayBackend {
            proxy,
            // Start at 1 so 0 is never a live handle (mirrors the Noop's 0).
            next_handle: AtomicU64::new(1),
        }
    }
}

impl OverlayBackend for MacosOverlayBackend {
    fn prepare_indicator(&self, cfg: IndicatorConfig) -> Result<OverlayHandle> {
        // Mint the handle locally so the actor has it immediately; the
        // main-thread handler keys the viewport it creates by this id and
        // replies on the (dropped) `reply` channel. We never await it — prewarm
        // is fire-and-forget (FR-G3.1).
        let handle = OverlayHandle(self.next_handle.fetch_add(1, Ordering::Relaxed));
        let ok = self
            .proxy
            .dispatch_detached(move |reply| MainThreadCommand::PrepareIndicator { cfg, reply });
        if !ok {
            tracing::debug!("prepare_indicator dropped: main-thread proxy closed");
        }
        Ok(handle)
    }

    fn show(&self, handle: &OverlayHandle) -> Result<()> {
        let handle = handle.clone();
        let ok = self
            .proxy
            .dispatch_detached(move |reply| MainThreadCommand::ShowIndicator { handle, reply });
        if !ok {
            tracing::debug!("show indicator dropped: main-thread proxy closed");
        }
        Ok(())
    }

    fn update(&self, handle: &OverlayHandle, state: IndicatorState) {
        let handle = handle.clone();
        let ok = self
            .proxy
            .dispatch_detached(move |reply| MainThreadCommand::UpdateIndicator {
                handle,
                state,
                reply,
            });
        if !ok {
            tracing::debug!("update indicator dropped: main-thread proxy closed");
        }
    }

    fn dismiss(&self, handle: OverlayHandle) {
        let ok = self
            .proxy
            .dispatch_detached(move |reply| MainThreadCommand::DismissIndicator { handle, reply });
        if !ok {
            tracing::debug!("dismiss indicator dropped: main-thread proxy closed");
        }
    }
}

// FR-G3.3/FR-G3.5: full NSPanel *class* specialization (re-parenting eframe's
// `NSWindow` into an `NSPanel` for non-activating styleMask) is still deferred —
// eframe 0.34 exposes no live `NSWindow` pointer for *deferred* child viewports.
// Instead `ShamaApp::specialize_overlay_window` (main.rs) locates the window by
// its unique title in `NSApp.windows` and applies status-bar level +
// `CanJoinAllSpaces` collectionBehavior, while the top-center anchor (FR-G3.5) is
// applied at *creation* via the `ViewportBuilder`'s `with_position`
// (`focused_overlay_position`, main.rs) so the overlay never flashes at eframe's
// default placement before jumping. That builder path is preferred over moving
// the live window with `setFrameTopLeftPoint:` because eframe re-applies a
// deferred viewport's position on reveal (which raced the move). The remaining
// builder fallback flags (`always_on_top` + `decorations(false)` +
// `transparent(true)` [+ `mouse_passthrough(true)` for the toast]) are set in
// `render_indicator` / `render_toast`.
//
// The pure [`compute_anchor`] geometry below remains the OS-independent,
// unit-tested statement of the anchor contract (top-center, gap below
// `max(safeAreaInsets.top, status thickness)`); `focused_overlay_position`
// realises the same intent in winit's coordinate space using `NSScreen`'s
// `visibleFrame` (which already excludes the menu bar / notch).

// ===========================================================================
// Pure anchor geometry (FR-G3.5) — independent of AppKit, unit-tested.
// ===========================================================================

/// A point in the AppKit (bottom-left origin) coordinate space, in points.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct AnchorPoint {
    /// Left edge x of the pill.
    pub x: f64,
    /// **Top-left** y of the pill (suitable for `NSWindow::setFrameTopLeftPoint:`).
    pub top_y: f64,
}

/// A screen rect in AppKit coordinates (bottom-left origin), in points.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ScreenRect {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

/// Compute the top-center anchor for the indicator pill (FR-G3.5).
///
/// Inputs are taken from `NSScreen` on the main thread:
/// - `screen`: the primary screen's `frame` (full frame, not `visibleFrame`).
/// - `safe_area_top`: `NSScreen.safeAreaInsets.top` — non-zero only on notched
///   displays; the pill's top must sit **below** it so the notch never clips it.
/// - `status_thickness`: `NSStatusBar.systemStatusBar.thickness` — the menu-bar
///   baseline used when there is no notch (`safe_area_top == 0`).
/// - `pill`: the pill's `(width, height)` in points.
/// - `top_gap`: extra padding below the menu-bar / safe-area baseline.
///
/// The pill is horizontally centered on the screen and its **top** edge is
/// placed `top_gap` points below `max(safe_area_top, status_thickness)` measured
/// from the top of the screen. The returned `top_y` is in AppKit's bottom-left
/// space so it can be passed straight to `setFrameTopLeftPoint:`.
pub fn compute_anchor(
    screen: ScreenRect,
    safe_area_top: f64,
    status_thickness: f64,
    pill: (f64, f64),
    top_gap: f64,
) -> AnchorPoint {
    let (pill_w, _pill_h) = pill;
    // Horizontal center.
    let x = screen.origin_x + (screen.width - pill_w) / 2.0;
    // Distance from the top of the screen to the pill's top edge.
    let inset = safe_area_top.max(status_thickness).max(0.0) + top_gap.max(0.0);
    // Screen top in AppKit coords is origin_y + height; subtract the inset to
    // get the pill's top-left y (still in bottom-left origin space).
    let screen_top = screen.origin_y + screen.height;
    let top_y = screen_top - inset;
    AnchorPoint { x, top_y }
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx::assert_relative_eq;

    fn primary_1440() -> ScreenRect {
        // A 1440x900 primary display at the global origin.
        ScreenRect {
            origin_x: 0.0,
            origin_y: 0.0,
            width: 1440.0,
            height: 900.0,
        }
    }

    #[test]
    fn centers_horizontally() {
        let a = compute_anchor(primary_1440(), 0.0, 24.0, (220.0, 44.0), 6.0);
        // (1440 - 220)/2 = 610.
        assert_relative_eq!(a.x, 610.0);
    }

    #[test]
    fn non_notched_uses_status_thickness_baseline() {
        // No notch: inset = max(0, 24) + gap(6) = 30 below the screen top.
        let a = compute_anchor(primary_1440(), 0.0, 24.0, (220.0, 44.0), 6.0);
        // screen_top = 900; top_y = 900 - 30 = 870.
        assert_relative_eq!(a.top_y, 870.0);
    }

    #[test]
    fn notched_respects_safe_area_when_larger_than_status_bar() {
        // Notched MBP: safeAreaInsets.top (e.g. 38) dominates the 24pt menu bar.
        let a = compute_anchor(primary_1440(), 38.0, 24.0, (220.0, 44.0), 6.0);
        // inset = max(38,24) + 6 = 44; top_y = 900 - 44 = 856.
        assert_relative_eq!(a.top_y, 856.0);
    }

    #[test]
    fn respects_nonzero_screen_origin_multi_display() {
        // Secondary display whose AppKit origin is offset (e.g. to the right and
        // above the primary). Anchor must be relative to that screen's frame.
        let screen = ScreenRect {
            origin_x: 1440.0,
            origin_y: 200.0,
            width: 1920.0,
            height: 1080.0,
        };
        let a = compute_anchor(screen, 0.0, 24.0, (200.0, 40.0), 10.0);
        // x = 1440 + (1920-200)/2 = 1440 + 860 = 2300.
        assert_relative_eq!(a.x, 2300.0);
        // top_y = (200 + 1080) - (24 + 10) = 1280 - 34 = 1246.
        assert_relative_eq!(a.top_y, 1246.0);
    }

    #[test]
    fn negative_insets_are_clamped_to_zero() {
        // Defensive: a bogus negative safe-area/gap never pushes the pill above
        // the screen top.
        let a = compute_anchor(primary_1440(), -5.0, -3.0, (220.0, 44.0), -2.0);
        // All clamped to 0 -> inset 0 -> top_y = screen top.
        assert_relative_eq!(a.top_y, 900.0);
    }

    #[test]
    fn handles_are_monotonic_and_nonzero() {
        let (proxy, _rx) = MainThreadProxy::with_defaults();
        let be = MacosOverlayBackend::new(proxy);
        let h1 = be.prepare_indicator(IndicatorConfig::default()).unwrap();
        let h2 = be.prepare_indicator(IndicatorConfig::default()).unwrap();
        assert_ne!(h1.0, 0);
        assert!(h2.0 > h1.0);
    }

    #[test]
    fn ops_do_not_panic_when_proxy_closed() {
        let (proxy, rx) = MainThreadProxy::with_defaults();
        drop(rx);
        let be = MacosOverlayBackend::new(proxy);
        let h = be.prepare_indicator(IndicatorConfig::default()).unwrap();
        be.show(&h).unwrap();
        be.update(
            &h,
            IndicatorState {
                phase_label: "Recording".into(),
                elapsed: "00:01".into(),
                project_name: "Shama".into(),
                shell_badge: false,
                cancel_available: true,
            },
        );
        be.dismiss(h);
    }
}
