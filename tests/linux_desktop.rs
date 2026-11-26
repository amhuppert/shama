//! Hardware/session-gated Linux desktop smoke tests.
//!
//! Run explicitly from the target user's X11 desktop:
//! `cargo test --test linux_desktop -- --ignored --test-threads=1`.

#![cfg(target_os = "linux")]

use std::process::Command;
use std::time::Duration;

use shama::audio::capture::{AudioCapture, CpalCapture};
use shama::platform::linux::LinuxClipboardBackend;
use shama::platform::ClipboardBackend;

#[test]
#[ignore = "requires a live X11 clipboard"]
fn clipboard_round_trips_through_x11() {
    let backend = LinuxClipboardBackend::new();
    let expected = format!("shama-linux-clipboard-smoke-{}", std::process::id());
    backend.set_text(&expected).expect("write X11 clipboard");

    let output = Command::new("xclip")
        .args(["-selection", "clipboard", "-o"])
        .output()
        .expect("xclip must be installed for this ignored test");
    assert!(
        output.status.success(),
        "xclip failed to read the clipboard"
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

#[test]
#[ignore = "requires a live default microphone"]
fn default_microphone_captures_samples() {
    let mut session = CpalCapture.open().expect("open default microphone");
    session.arm().expect("start microphone capture");
    std::thread::sleep(Duration::from_millis(350));
    session.stop().expect("stop microphone capture");

    let mut samples = Vec::new();
    session.consumer.drain_into(&mut samples);
    assert!(
        !samples.is_empty(),
        "default microphone produced no samples after 350 ms"
    );
    assert!(!session.consumer.overflowed(), "audio ring overflowed");
}
