//! Non-macOS services. Unsupported capabilities report their actual availability.
use super::*;
use crate::AppError;
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Default)]
struct UnsupportedHotkeys(NoopHotkeyBackend);
impl HotkeyBackend for UnsupportedHotkeys {
    fn register(&mut self, _: HotkeyId, _: Accelerator) -> Result<()> {
        Err(AppError::Platform(
            "global hotkeys are unavailable on this platform".into(),
        ))
    }
    fn unregister(&mut self, _: HotkeyId) {}
    fn events(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.0.events()
    }
    fn arm(&self) -> HotkeyAccess {
        HotkeyAccess::Unavailable
    }
}
pub(super) struct UnsupportedLaunch;
impl LaunchAgentBackend for UnsupportedLaunch {
    fn install(&self) -> Result<()> {
        Err(AppError::Platform(
            "launch at login is unavailable on this platform".into(),
        ))
    }
    fn uninstall(&self) -> Result<()> {
        Err(AppError::Platform(
            "launch at login is unavailable on this platform".into(),
        ))
    }
    fn status(&self) -> LaunchStatus {
        LaunchStatus::Unknown
    }
}
struct SystemNotifications;
impl NotificationBackend for SystemNotifications {
    fn notify(&self, _: NoticeLevel, title: &str, body: &str) {
        if let Err(e) = notify_rust::Notification::new()
            .appname("Shama")
            .summary(title)
            .body(body)
            .show()
        {
            tracing::warn!(error = %e, "notification delivery failed");
        }
    }
}
pub struct PlatformBackends {
    pub hotkey: Box<dyn HotkeyBackend>,
    pub clipboard: Arc<dyn ClipboardBackend>,
    pub launch_agent: Arc<dyn LaunchAgentBackend>,
    pub notification: Arc<dyn NotificationBackend>,
    pub feedback_sound: Arc<dyn FeedbackSoundBackend>,
}
pub fn build_backends() -> PlatformBackends {
    PlatformBackends {
        hotkey: Box::<UnsupportedHotkeys>::default(),
        clipboard: Arc::new(clipboard::SystemClipboard::new()),
        launch_agent: Arc::new(UnsupportedLaunch),
        notification: Arc::new(SystemNotifications),
        feedback_sound: Arc::new(NoopFeedbackSoundBackend),
    }
}
