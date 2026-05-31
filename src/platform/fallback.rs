//! Cross-platform / non-macOS platform backends (spec § 8 "Linux X11 (best-effort)"
//! column, reduced to inert Noops for v1).
//!
//! v1 only ships the macOS variants ([`super::macos`]); every other target uses
//! the [`Noop*`](super) backends defined in [`super`]. This module re-exports
//! them under stable `Fallback*` aliases and provides [`build_backends`] so
//! `main.rs` can construct the full backend set with a single `cfg`-selected
//! call (no global singletons — everything is owned and threaded via DI per
//! `CLAUDE.md`).

use std::sync::Arc;

use super::{
    AutoInsertBackend, ClipboardBackend, FeedbackSoundBackend, HotkeyBackend, LaunchAgentBackend,
    NoopAutoInsertBackend, NoopClipboardBackend, NoopFeedbackSoundBackend, NoopHotkeyBackend,
    NoopLaunchAgentBackend, NoopNotificationBackend, NoopOverlayBackend, NotificationBackend,
    OverlayBackend,
};

/// Stable alias for the fallback hotkey backend.
pub type FallbackHotkeyBackend = NoopHotkeyBackend;
/// Stable alias for the fallback overlay backend.
pub type FallbackOverlayBackend = NoopOverlayBackend;
/// Stable alias for the fallback clipboard backend.
pub type FallbackClipboardBackend = NoopClipboardBackend;
/// Stable alias for the fallback auto-insert backend.
pub type FallbackAutoInsertBackend = NoopAutoInsertBackend;
/// Stable alias for the fallback launch-agent backend.
pub type FallbackLaunchAgentBackend = NoopLaunchAgentBackend;
/// Stable alias for the fallback notification backend.
pub type FallbackNotificationBackend = NoopNotificationBackend;
/// Stable alias for the fallback feedback-sound backend.
pub type FallbackFeedbackSoundBackend = NoopFeedbackSoundBackend;

/// The DI bundle of platform backends handed to the actor / UI layer.
///
/// `hotkey` is boxed (not `Arc`) because [`HotkeyBackend::register`] takes
/// `&mut self`; the bootstrap owns it and registers chords before sharing the
/// `events()` receiver. Every other backend is `Arc<dyn …>` so the actor and UI
/// can hold cheap clones (§ 8 "actor holds `Arc<dyn Trait>`").
pub struct PlatformBackends {
    pub hotkey: Box<dyn HotkeyBackend>,
    pub overlay: Arc<dyn OverlayBackend>,
    pub clipboard: Arc<dyn ClipboardBackend>,
    pub auto_insert: Arc<dyn AutoInsertBackend>,
    pub launch_agent: Arc<dyn LaunchAgentBackend>,
    pub notification: Arc<dyn NotificationBackend>,
    pub feedback_sound: Arc<dyn FeedbackSoundBackend>,
}

/// Build the inert fallback backend set (used on non-macOS targets and in tests
/// that don't want real OS side effects).
pub fn build_backends() -> PlatformBackends {
    PlatformBackends {
        hotkey: Box::new(NoopHotkeyBackend::new()),
        overlay: Arc::new(NoopOverlayBackend),
        clipboard: Arc::new(NoopClipboardBackend),
        auto_insert: Arc::new(NoopAutoInsertBackend),
        launch_agent: Arc::new(NoopLaunchAgentBackend),
        notification: Arc::new(NoopNotificationBackend),
        feedback_sound: Arc::new(NoopFeedbackSoundBackend),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{FeedbackSoundEvent, IndicatorConfig};

    #[test]
    fn fallback_bundle_is_constructible_and_inert() {
        let b = build_backends();
        // Overlay round-trips through the Noop without panicking.
        let h = b.overlay.prepare_indicator(IndicatorConfig::default()).unwrap();
        b.overlay.show(&h).unwrap();
        b.overlay.dismiss(h);
        // Clipboard accepts text (dropped).
        b.clipboard.set_text("hello").unwrap();
        // Auto-insert is unsupported in the fallback.
        assert!(!b.auto_insert.supported());
        // Feedback sound + notification are best-effort no-ops.
        b.feedback_sound.play(FeedbackSoundEvent::RecordingStarted, true);
        b.notification
            .notify(crate::platform::NoticeLevel::Info, "t", "b");
    }
}
