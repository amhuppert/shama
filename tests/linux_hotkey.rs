//! Live X11 smoke coverage for the Linux global-hotkey adapter.
//!
//! Kept ignored in the ordinary suite because it needs a live X11 server and
//! `xdotool`. Run explicitly with:
//! `cargo test --test linux_hotkey -- --ignored --test-threads=1`.

#![cfg(target_os = "linux")]

use std::process::Command;
use std::time::{Duration, Instant};

use shama::domain::ids::HotkeyId;
use shama::platform::linux::LinuxHotkeyBackend;
use shama::platform::{Accelerator, HotkeyBackend, Modifiers};

fn wait_for_event(
    receiver: &mut tokio::sync::broadcast::Receiver<shama::platform::HotkeyEvent>,
    timeout: Duration,
) -> Option<shama::platform::HotkeyEvent> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match receiver.try_recv() {
            Ok(event) => return Some(event),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => return None,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    None
}

fn press_test_chord() {
    let status = Command::new("xdotool")
        .args(["key", "ctrl+alt+y"])
        .status()
        .expect("xdotool must be installed for this ignored test");
    assert!(status.success(), "xdotool failed to synthesize the chord");
}

#[test]
#[ignore = "requires a live X11 session and xdotool"]
fn x11_press_is_forwarded_once_and_unregister_stops_delivery() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    assert_eq!(
        std::env::var("XDG_SESSION_TYPE").as_deref(),
        Ok("x11"),
        "run the live hotkey smoke test from an X11 session"
    );

    let mut backend = LinuxHotkeyBackend::new().expect("initialize X11 hotkeys");
    let mut events = backend.events();
    backend
        .register(
            HotkeyId::OpenHistory,
            Accelerator::new(Modifiers::CTRL_ALT, "KeyY"),
        )
        .expect("register Ctrl+Alt+Y");

    // Let the global-hotkey worker finish processing the registration command
    // before synthesizing input on a separate X11 connection.
    std::thread::sleep(Duration::from_millis(100));
    press_test_chord();
    let event = wait_for_event(&mut events, Duration::from_secs(2))
        .expect("registered X11 chord should emit an event");
    assert_eq!(event.id, HotkeyId::OpenHistory);
    assert!(
        wait_for_event(&mut events, Duration::from_millis(200)).is_none(),
        "one physical press must emit exactly one activation"
    );

    backend.unregister(HotkeyId::OpenHistory);
    press_test_chord();
    assert!(
        wait_for_event(&mut events, Duration::from_millis(300)).is_none(),
        "unregistered chord must not emit"
    );
}
