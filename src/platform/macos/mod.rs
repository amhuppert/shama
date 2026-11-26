//! macOS platform backends (spec § 8, "macOS impl" column).
//!
//! Every submodule implements one of the [`crate::platform`] traits against
//! AppKit / launchd / CoreAudio. Main-thread-pinned surfaces (overlay/NSPanel,
//! notifications, feedback sound, tray) route through [`MainThreadProxy`]
//! (§ 5.5) rather than touching non-`Send` AppKit handles off the main thread;
//! thread-safe surfaces (hotkey via `global-hotkey`, clipboard via `arboard`,
//! the launchd plist writer, the single-instance UDS) run inline.
//!
//! These modules are gated behind `cfg(target_os = "macos")` from
//! [`crate::platform`]; the [`crate::platform::fallback`] module covers every
//! other target so the crate still builds and the pure-logic tests run.

pub mod clipboard;
pub mod hotkey;
pub mod launch_agent;
pub mod notification;
pub mod overlay;
pub mod sound;

// Preserve the original macOS path for downstream callers while sharing the
// Unix-domain-socket implementation with Linux.
pub use crate::platform::single_instance;

use std::sync::Arc;

use crate::config::AppConfig;
use crate::config::AppPaths;
use crate::platform::fallback::PlatformBackends;
use crate::platform::MainThreadProxy;

pub use clipboard::MacosClipboardBackend;
pub use hotkey::MacosHotkeyBackend;
pub use launch_agent::MacosLaunchAgentBackend;
pub use notification::MacosNotificationBackend;
pub use overlay::MacosOverlayBackend;
pub use single_instance::{FocusRequest, SingleInstance, SingleInstanceOutcome};
pub use sound::{MacosFeedbackSound, MacosSoundPlayer};

use crate::platform::NoopAutoInsertBackend;

/// Build the macOS backend set, wiring main-thread-pinned backends to `proxy`
/// (§ 5.5) and inline backends directly.
///
/// `paths`/`config` supply the launchd plist target and the resolved executable
/// path; the actual `cargo build`-green path constructs this once in `main.rs`
/// and threads it via DI (no global singletons).
///
/// The hotkey backend may fail to construct (e.g. event tap unavailable); on
/// failure we fall back to the Noop hotkey backend so the app still launches and
/// the Rebind/Setup UI can report the degraded state (FR-G2.8) rather than
/// crashing.
pub fn build_backends(
    proxy: MainThreadProxy,
    paths: &AppPaths,
    _config: &AppConfig,
) -> PlatformBackends {
    let hotkey: Box<dyn crate::platform::HotkeyBackend> = match MacosHotkeyBackend::new() {
        Ok(h) => Box::new(h),
        Err(e) => {
            tracing::error!(error = %e, "global-hotkey manager init failed; hotkeys disabled");
            Box::new(crate::platform::NoopHotkeyBackend::new())
        }
    };

    PlatformBackends {
        hotkey,
        overlay: Arc::new(MacosOverlayBackend::new(proxy.clone())),
        clipboard: Arc::new(MacosClipboardBackend::new()),
        auto_insert: Arc::new(NoopAutoInsertBackend),
        launch_agent: Arc::new(MacosLaunchAgentBackend::for_paths(paths)),
        notification: Arc::new(MacosNotificationBackend::new(proxy.clone())),
        feedback_sound: Arc::new(MacosFeedbackSound::new(proxy)),
    }
}
