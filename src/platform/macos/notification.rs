//! macOS notification backend (spec § 8 `NotificationBackend`; FR-G2.8 etc.).
//!
//! Uses [`notify_rust`] (the § 8 matrix explicitly allows "`notify-rust` if
//! simpler" over hand-rolled `UserNotifications`). Posting a banner touches
//! AppKit / the notification center, which is main-thread-affine, so the call
//! is routed through [`MainThreadProxy::send`] (§ 5.5) and executed
//! by the eframe loop's `Notify` handler. Notifications are best-effort: a
//! dropped/closed proxy is logged, never surfaced as a pipeline error.
//!
//! The actual `Notification::show()` lives in the main-thread handler (L4/L5
//! eframe loop), not here; this backend only marshals the request.
//!
//! Note: `notify_rust::Notification::urgency` is unsupported on macOS (it is not
//! compiled on this target), so the macOS builder maps severity to a `[level]`
//! body prefix rather than an urgency hint.

use crate::platform::{MainThreadCommand, MainThreadProxy, NoticeLevel, NotificationBackend};

/// macOS notification backend (marshals to the main thread).
pub struct MacosNotificationBackend {
    proxy: MainThreadProxy,
}

impl MacosNotificationBackend {
    pub fn new(proxy: MainThreadProxy) -> Self {
        MacosNotificationBackend { proxy }
    }
}

impl NotificationBackend for MacosNotificationBackend {
    fn notify(&self, level: NoticeLevel, title: &str, body: &str) {
        let title = title.to_owned();
        let body = body.to_owned();
        let ok = self
            .proxy
            .send(MainThreadCommand::Notify { level, title, body });
        if !ok {
            tracing::debug!(?level, "notification dropped: main-thread proxy closed");
        }
    }
}

/// Build a configured [`notify_rust::Notification`] for the given inputs.
///
/// **Pure** (no `show()`), so the app name + summary/body wiring is unit-tested.
/// The eframe `Notify` handler calls `.show()` on the returned builder on the
/// main thread. macOS has no urgency channel, so an `Error`/`Warn` severity is
/// reflected by the summary alone (the caller already phrases it).
pub fn build_notification(
    _level: NoticeLevel,
    title: &str,
    body: &str,
) -> notify_rust::Notification {
    let mut n = notify_rust::Notification::new();
    n.appname("Shama").summary(title).body(body);
    n
}

/// Concrete main-thread delivery; this operation has no queue sender.
pub fn deliver_notice(level: NoticeLevel, title: &str, body: &str) -> crate::Result<()> {
    deliver_with(level, title, body, |notification| {
        notification
            .show()
            .map(|_| ())
            .map_err(|e| crate::AppError::Platform(e.to_string()))
    })
}

fn deliver_with(
    level: NoticeLevel,
    title: &str,
    body: &str,
    show: impl FnOnce(&mut notify_rust::Notification) -> crate::Result<()>,
) -> crate::Result<()> {
    show(&mut build_notification(level, title, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_post_produces_one_delivery_and_leaves_queue_empty() {
        let (proxy, mut receiver) = MainThreadProxy::with_defaults();
        MacosNotificationBackend::new(proxy).notify(NoticeLevel::Warn, "Shama", "test notice");
        let MainThreadCommand::Notify { level, title, body } = receiver.try_recv().unwrap() else {
            panic!("expected notice")
        };
        let mut delivered = 0;
        deliver_with(level, &title, &body, |notice| {
            assert_eq!(notice.body, "test notice");
            delivered += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(delivered, 1);
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn build_notification_sets_appname_summary_body() {
        let n = build_notification(NoticeLevel::Warn, "Hotkey conflict", "details");
        assert_eq!(n.appname, "Shama");
        assert_eq!(n.summary, "Hotkey conflict");
        assert_eq!(n.body, "details");
    }

    #[tokio::test]
    async fn notify_marshals_a_command_to_the_proxy() {
        let (proxy, mut rx) = MainThreadProxy::with_defaults();
        let be = MacosNotificationBackend::new(proxy);
        be.notify(NoticeLevel::Info, "t", "b");
        match rx.recv().await {
            Some(MainThreadCommand::Notify {
                level, title, body, ..
            }) => {
                assert_eq!(level, NoticeLevel::Info);
                assert_eq!(title, "t");
                assert_eq!(body, "b");
            }
            _ => panic!("expected a Notify command"),
        }
    }

    #[test]
    fn notify_does_not_panic_when_proxy_closed() {
        let (proxy, rx) = MainThreadProxy::with_defaults();
        drop(rx);
        let be = MacosNotificationBackend::new(proxy);
        // Best-effort: just must not panic.
        be.notify(NoticeLevel::Error, "t", "b");
    }
}
