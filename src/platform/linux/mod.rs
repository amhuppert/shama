//! Linux desktop backends.
//!
//! Shama's supported Linux path is X11: global shortcuts use XGrabKey through
//! `global-hotkey`, clipboard access uses `arboard`, and desktop notifications
//! use the freedesktop notification service through `notify-rust`. The egui
//! indicator/toast windows are rendered by the cross-platform UI shell in
//! `main.rs`; launch-at-login remains an inert fallback until a systemd user
//! service is implemented.

pub mod clipboard;
pub mod hotkey;
pub mod notification;

use std::sync::Arc;

use crate::platform::fallback::PlatformBackends;
use crate::platform::{
    NoopAutoInsertBackend, NoopFeedbackSoundBackend, NoopLaunchAgentBackend, NoopOverlayBackend,
};

pub use clipboard::LinuxClipboardBackend;
pub use hotkey::{LinuxHotkeyBackend, UnavailableHotkeyBackend};
pub use notification::LinuxNotificationBackend;

/// Build the Linux backend set. A hotkey initialization failure is degraded,
/// not fatal: the rest of the app still launches and Setup reports registration
/// failures so the user can correct their desktop/session configuration.
pub fn build_backends() -> PlatformBackends {
    let hotkey: Box<dyn crate::platform::HotkeyBackend> = match LinuxHotkeyBackend::new() {
        Ok(backend) => Box::new(backend),
        Err(error) => {
            tracing::error!(%error, "Linux global hotkeys unavailable");
            // Registration must fail visibly. A Noop would return Ok and make
            // Setup claim the shortcuts are registered even though no event can
            // ever arrive.
            let reason = match error {
                crate::error::AppError::Platform(reason) => reason,
                other => other.to_string(),
            };
            Box::new(UnavailableHotkeyBackend::new(reason))
        }
    };

    PlatformBackends {
        hotkey,
        // The cross-platform eframe shell owns the actual indicator viewports.
        overlay: Arc::new(NoopOverlayBackend),
        clipboard: Arc::new(LinuxClipboardBackend::new()),
        auto_insert: Arc::new(NoopAutoInsertBackend),
        launch_agent: Arc::new(NoopLaunchAgentBackend),
        notification: Arc::new(LinuxNotificationBackend),
        feedback_sound: Arc::new(NoopFeedbackSoundBackend),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::NoticeLevel;

    #[test]
    fn concrete_non_hotkey_backends_are_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LinuxClipboardBackend>();
        assert_send_sync::<LinuxNotificationBackend>();

        // Type-check the notification trait call without contacting D-Bus.
        let _notify: fn(&LinuxNotificationBackend, NoticeLevel, &str, &str) =
            <LinuxNotificationBackend as crate::platform::NotificationBackend>::notify;
    }
}
