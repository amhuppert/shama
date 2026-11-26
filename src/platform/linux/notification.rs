//! Freedesktop desktop notifications for Linux.

use notify_rust::{Notification, Urgency};

use crate::platform::{NoticeLevel, NotificationBackend};

#[derive(Default)]
pub struct LinuxNotificationBackend;

fn urgency(level: NoticeLevel) -> Urgency {
    match level {
        NoticeLevel::Info => Urgency::Low,
        NoticeLevel::Warn => Urgency::Normal,
        NoticeLevel::Error => Urgency::Critical,
    }
}

impl NotificationBackend for LinuxNotificationBackend {
    fn notify(&self, level: NoticeLevel, title: &str, body: &str) {
        if let Err(error) = Notification::new()
            .appname("Shama")
            .summary(title)
            .body(body)
            .urgency(urgency(level))
            .show()
        {
            // Notifications are advisory and must never fail the pipeline.
            tracing::warn!(%error, ?level, title, "desktop notification failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_levels_map_to_expected_urgency() {
        assert_eq!(urgency(NoticeLevel::Info), Urgency::Low);
        assert_eq!(urgency(NoticeLevel::Warn), Urgency::Normal);
        assert_eq!(urgency(NoticeLevel::Error), Urgency::Critical);
    }
}
