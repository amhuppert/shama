//! macOS global hotkey backend via an `NSEvent` global monitor (spec § 8
//! `HotkeyBackend`; FR-G2.x).
//!
//! ## Why not `global-hotkey`?
//!
//! The `global-hotkey` crate uses Carbon `RegisterEventHotKey`, whose events are
//! dispatched through the main run loop — and that path is **not delivered under
//! `eframe`/`winit`** on macOS (registration succeeds but the handler never
//! fires). Instead we observe key-down events with
//! `+[NSEvent addGlobalMonitorForEventsMatchingMask:handler:]`, which runs
//! independently of winit's event loop. This is the same mechanism the legacy
//! Swift `MacKeyServer` uses and, like it, requires the **Input Monitoring**
//! permission the spec's Setup flow already asks for (FR-G2.8).
//!
//! ## Model
//!
//! A single global monitor observes every key-down and matches it against a
//! shared `HotkeyId → Chord` map; [`HotkeyBackend::register`]/`unregister` just
//! mutate that map (no per-chord OS registration, so there is no cross-app chord
//! conflict to fail on — only an unmapped key token fails, FR-G2.8). The monitor
//! is installed lazily by [`HotkeyBackend::arm`], which **must** be called on the
//! main thread after `NSApplication` exists and the run loop is pumping (the
//! `eframe` app creator). Matched presses are rebroadcast on a tokio
//! [`broadcast`] channel the actor subscribes to; FR-G2.1 is press-to-toggle, so
//! a key-down is exactly one intent (there is no key-up to suppress here).

use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags};
use tokio::sync::broadcast;

// CoreGraphics TCC (Input Monitoring / `kTCCServiceListenEvent`) gates whether a
// global key-down monitor's handler is ever invoked (macOS 10.15+). Preflight
// checks the current grant without prompting; Request prompts the user once and
// registers the app in System Settings → Privacy & Security → Input Monitoring.
// Declared directly (these C entry points are stable and not in the objc2 crates).
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

use crate::domain::ids::HotkeyId;
use crate::error::{AppError, Result};
use crate::platform::{Accelerator, HotkeyBackend, HotkeyEvent};

/// Capacity of the rebroadcast channel. Hotkey presses are rare; a small buffer
/// is plenty and a slow consumer simply lags (the actor only cares about the
/// latest intent).
const EVENT_CHANNEL_CAP: usize = 32;

/// A registered chord: a macOS virtual keycode plus an **exact** match on the
/// four device-independent modifier keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Chord {
    keycode: u16,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
}

impl Chord {
    /// Exact-match test against an observed key-down's keycode + modifier state.
    fn matches(&self, keycode: u16, ctrl: bool, alt: bool, shift: bool, meta: bool) -> bool {
        self.keycode == keycode
            && self.ctrl == ctrl
            && self.alt == alt
            && self.shift == shift
            && self.meta == meta
    }
}

/// Translate a platform-neutral [`Accelerator`] into a [`Chord`]. Pure (no OS
/// calls) so the mapping is unit-tested. Unknown code tokens are a config error
/// surfaced as [`AppError::Platform`] (FR-G2.8 — reported, never a panic).
fn accelerator_to_chord(accel: &Accelerator) -> Result<Chord> {
    let keycode = code_to_macos_keycode(&accel.code).ok_or_else(|| {
        AppError::Platform(format!(
            "unrecognized hotkey code token '{}' (expected a KeyboardEvent.code, e.g. 'Space' or 'KeyS')",
            accel.code
        ))
    })?;
    Ok(Chord {
        keycode,
        ctrl: accel.mods.ctrl,
        alt: accel.mods.alt,
        shift: accel.mods.shift,
        meta: accel.mods.meta,
    })
}

/// Map a `KeyboardEvent.code` token to a macOS virtual keycode (`kVK_*` from
/// Carbon `HIToolbox/Events.h`). macOS letter keycodes are **not** alphabetical,
/// so this is an explicit table. Covers the realistic configurable set; unknown
/// tokens return `None` and fail registration (FR-G2.8).
fn code_to_macos_keycode(code: &str) -> Option<u16> {
    Some(match code {
        // Letters (kVK_ANSI_*) — note the non-alphabetical ordering.
        "KeyA" => 0x00,
        "KeyS" => 0x01,
        "KeyD" => 0x02,
        "KeyF" => 0x03,
        "KeyH" => 0x04,
        "KeyG" => 0x05,
        "KeyZ" => 0x06,
        "KeyX" => 0x07,
        "KeyC" => 0x08,
        "KeyV" => 0x09,
        "KeyB" => 0x0B,
        "KeyQ" => 0x0C,
        "KeyW" => 0x0D,
        "KeyE" => 0x0E,
        "KeyR" => 0x0F,
        "KeyY" => 0x10,
        "KeyT" => 0x11,
        "KeyO" => 0x1F,
        "KeyU" => 0x20,
        "KeyI" => 0x22,
        "KeyP" => 0x23,
        "KeyL" => 0x25,
        "KeyJ" => 0x26,
        "KeyK" => 0x28,
        "KeyN" => 0x2D,
        "KeyM" => 0x2E,
        // Digit row.
        "Digit1" => 0x12,
        "Digit2" => 0x13,
        "Digit3" => 0x14,
        "Digit4" => 0x15,
        "Digit6" => 0x16,
        "Digit5" => 0x17,
        "Digit9" => 0x19,
        "Digit7" => 0x1A,
        "Digit8" => 0x1C,
        "Digit0" => 0x1D,
        // Punctuation.
        "Equal" => 0x18,
        "Minus" => 0x1B,
        "BracketRight" => 0x1E,
        "BracketLeft" => 0x21,
        "Quote" => 0x27,
        "Semicolon" => 0x29,
        "Backslash" => 0x2A,
        "Comma" => 0x2B,
        "Slash" => 0x2C,
        "Period" => 0x2F,
        "Backquote" => 0x32,
        // Named keys.
        "Return" | "Enter" => 0x24,
        "Tab" => 0x30,
        "Space" => 0x31,
        "Backspace" => 0x33,
        "Escape" => 0x35,
        "Insert" => 0x72,
        "Home" => 0x73,
        "PageUp" => 0x74,
        "Delete" => 0x75,
        "End" => 0x77,
        "PageDown" => 0x79,
        "ArrowLeft" => 0x7B,
        "ArrowRight" => 0x7C,
        "ArrowDown" => 0x7D,
        "ArrowUp" => 0x7E,
        // Function keys.
        "F1" => 0x7A,
        "F2" => 0x78,
        "F3" => 0x63,
        "F4" => 0x76,
        "F5" => 0x60,
        "F6" => 0x61,
        "F7" => 0x62,
        "F8" => 0x64,
        "F9" => 0x65,
        "F10" => 0x6D,
        "F11" => 0x67,
        "F12" => 0x6F,
        _ => return None,
    })
}

/// macOS global hotkey backend (NSEvent global monitor).
pub struct MacosHotkeyBackend {
    /// `HotkeyId → Chord` shared with the monitor block (which reads it on the
    /// main thread on every key-down). `register`/`unregister` mutate it.
    chords: Arc<Mutex<HashMap<HotkeyId, Chord>>>,
    tx: broadcast::Sender<HotkeyEvent>,
    /// Guards one-time monitor installation in [`Self::arm`].
    installed: Arc<AtomicBool>,
}

impl MacosHotkeyBackend {
    /// Construct the backend and its rebroadcast channel. Does **not** install
    /// the OS monitor — that happens in [`HotkeyBackend::arm`] on the main thread
    /// once `NSApplication` exists.
    pub fn new() -> Result<Self> {
        let (tx, _rx) = broadcast::channel(EVENT_CHANNEL_CAP);
        Ok(MacosHotkeyBackend {
            chords: Arc::new(Mutex::new(HashMap::new())),
            tx,
            installed: Arc::new(AtomicBool::new(false)),
        })
    }
}

impl HotkeyBackend for MacosHotkeyBackend {
    fn register(&mut self, id: HotkeyId, accel: Accelerator) -> Result<()> {
        let chord = accelerator_to_chord(&accel)?;
        let mut chords = self
            .chords
            .lock()
            .map_err(|_| AppError::Platform("hotkey chord map poisoned".into()))?;
        if chords
            .iter()
            .any(|(registered_id, registered)| *registered_id != id && *registered == chord)
        {
            return Err(AppError::Platform(format!(
                "hotkey chord is already assigned to another Shama action: {accel:?}"
            )));
        }
        chords.insert(id, chord);
        Ok(())
    }

    fn unregister(&mut self, id: HotkeyId) {
        if let Ok(mut m) = self.chords.lock() {
            m.remove(&id);
        }
    }

    fn events(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }

    fn arm(&self) -> crate::platform::HotkeyAccess {
        use crate::platform::HotkeyAccess;
        if self.installed.swap(true, Ordering::SeqCst) {
            return HotkeyAccess::Ready; // already installed
        }

        // Input Monitoring (TCC ListenEvent) gates delivery: without it the
        // global monitor's handler is never invoked. Preflight + (if needed)
        // prompt so the app is registered in System Settings and the user is
        // asked. A freshly-granted ListenEvent permission only takes effect on
        // the next launch, so we log a clear relaunch hint (FR-G2.8).
        // SAFETY: stable CoreGraphics C entry points, no arguments.
        let granted = unsafe { CGPreflightListenEventAccess() };
        tracing::info!(
            input_monitoring_granted = granted,
            "Input Monitoring (TCC ListenEvent) preflight"
        );
        if !granted {
            // SAFETY: as above; shows the system prompt at most once per app.
            let after_prompt = unsafe { CGRequestListenEventAccess() };
            tracing::warn!(
                granted = after_prompt,
                "global hotkeys need Input Monitoring — enable Shama (or the launching terminal) in System Settings → Privacy & Security → Input Monitoring, then relaunch"
            );
            self.installed.store(false, Ordering::SeqCst);
            return HotkeyAccess::PermissionRequired;
        }

        let chords = Arc::clone(&self.chords);
        let tx = self.tx.clone();
        let block = RcBlock::new(move |event: NonNull<NSEvent>| {
            // SAFETY: AppKit passes a valid, retained `NSEvent` for the duration
            // of the handler call.
            let event: &NSEvent = unsafe { event.as_ref() };
            if event.isARepeat() {
                return;
            }
            let keycode = event.keyCode(); // c_ushort == u16 on Apple targets
            let flags = event.modifierFlags();
            let ctrl = flags.contains(NSEventModifierFlags::Control);
            let alt = flags.contains(NSEventModifierFlags::Option);
            let shift = flags.contains(NSEventModifierFlags::Shift);
            let meta = flags.contains(NSEventModifierFlags::Command);
            let hit = chords.lock().ok().and_then(|m| {
                m.iter()
                    .find(|(_, c)| c.matches(keycode, ctrl, alt, shift, meta))
                    .map(|(id, _)| *id)
            });
            if let Some(id) = hit {
                tracing::debug!(?id, keycode, "NSEvent global monitor matched hotkey");
                let _ = tx.send(HotkeyEvent { id });
            }
        });
        // SAFETY/threading: must run on the main thread after NSApplication
        // exists (the eframe app creator) so the monitor binds to the run loop
        // winit pumps. Returns a token we intentionally leak: the monitor lives
        // for the resident process lifetime (FR-G1) and the OS reclaims it at
        // exit — leaking avoids storing a non-`Send` AppKit handle in this
        // `Send` backend.
        match NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block) {
            Some(token) => {
                std::mem::forget(token);
                tracing::info!("installed NSEvent global hotkey monitor");
                HotkeyAccess::Ready
            }
            None => {
                self.installed.store(false, Ordering::SeqCst);
                HotkeyAccess::Unavailable
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Modifiers;

    #[test]
    fn ctrl_alt_space_maps_to_chord() {
        let c = accelerator_to_chord(&Accelerator::new(Modifiers::CTRL_ALT, "Space")).unwrap();
        assert_eq!(c.keycode, 0x31); // kVK_Space
        assert!(c.ctrl && c.alt);
        assert!(!c.shift && !c.meta);
    }

    #[test]
    fn meta_keyr_maps_to_chord() {
        let c = accelerator_to_chord(&Accelerator::new(
            Modifiers {
                meta: true,
                ..Modifiers::NONE
            },
            "KeyR",
        ))
        .unwrap();
        assert_eq!(c.keycode, 0x0F); // kVK_ANSI_R
        assert!(c.meta && !c.ctrl && !c.alt && !c.shift);
    }

    #[test]
    fn all_default_accelerators_map_to_ctrl_alt_chords() {
        for id in HotkeyId::ALL {
            let c = accelerator_to_chord(&Accelerator::default_for(id)).expect("default must map");
            assert!(c.ctrl && c.alt, "defaults are Ctrl+Alt+<key>");
        }
    }

    #[test]
    fn rebind_accepts_navigation_keys_offered_by_setup() {
        let mut backend = MacosHotkeyBackend::new().unwrap();
        for (key, keycode) in [
            (egui::Key::Insert, 0x72),
            (egui::Key::Home, 0x73),
            (egui::Key::PageUp, 0x74),
            (egui::Key::Delete, 0x75),
            (egui::Key::End, 0x77),
            (egui::Key::PageDown, 0x79),
        ] {
            let accelerator =
                crate::ui::setup::egui_chord_to_accelerator(key, egui::Modifiers::CTRL).unwrap();
            let id = HotkeyId::OpenHistory;
            backend.register(id, accelerator).unwrap();
            assert!(backend.chords.lock().unwrap()[&id].matches(keycode, true, false, false, false));
        }
    }

    #[test]
    fn unknown_code_token_is_platform_error() {
        let err = accelerator_to_chord(&Accelerator::new(Modifiers::CTRL_ALT, "NotARealKey"))
            .unwrap_err();
        assert!(matches!(err, AppError::Platform(_)));
    }

    #[test]
    fn distinct_codes_map_to_distinct_keycodes() {
        let space = code_to_macos_keycode("Space").unwrap();
        let s = code_to_macos_keycode("KeyS").unwrap();
        let r = code_to_macos_keycode("KeyR").unwrap();
        let v = code_to_macos_keycode("KeyV").unwrap();
        assert_eq!([space, s, r, v], [0x31, 0x01, 0x0F, 0x09]);
        assert_ne!(space, s);
    }

    #[test]
    fn chord_matches_requires_exact_modifiers() {
        let c = accelerator_to_chord(&Accelerator::new(Modifiers::CTRL_ALT, "Space")).unwrap();
        // exact ctrl+alt+space matches
        assert!(c.matches(0x31, true, true, false, false));
        // adding shift must NOT match (exact modifier set)
        assert!(!c.matches(0x31, true, true, true, false));
        // wrong key must not match
        assert!(!c.matches(0x01, true, true, false, false));
        // missing alt must not match
        assert!(!c.matches(0x31, true, false, false, false));
    }
}
