//! macOS global hotkey backend (spec § 8 `HotkeyBackend`; FR-G2.x).
//!
//! Wraps the [`global_hotkey`] `GlobalHotKeyManager` (Carbon-style registration).
//! The crate delivers activations on a single process-global crossbeam channel
//! keyed by an opaque `u32` id; this backend keeps a `u32 → HotkeyId` map and a
//! background listener thread that rebroadcasts **press** events (FR-G2.1 is
//! press-to-toggle, so we ignore the matching key-up) onto a tokio
//! [`broadcast`] channel the actor subscribes to.
//!
//! Registration failures never panic (FR-G2.8): `register` returns
//! `Err(AppError::Platform(..))` and the bootstrap surfaces the conflict in the
//! tray badge + Rebind panel.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use global_hotkey::hotkey::{Code, HotKey, Modifiers as GhModifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tokio::sync::broadcast;

use crate::domain::ids::HotkeyId;
use crate::error::{AppError, Result};
use crate::platform::{Accelerator, HotkeyBackend, HotkeyEvent, Modifiers};

/// Capacity of the rebroadcast channel. Hotkey presses are rare; a small buffer
/// is plenty and a slow consumer simply lags (the actor only cares about the
/// latest intent).
const EVENT_CHANNEL_CAP: usize = 32;

/// Translate a platform-neutral [`Accelerator`] into a `global-hotkey`
/// [`HotKey`]. Pure (no OS calls) so the mapping is unit-tested.
///
/// The `code` token is a `KeyboardEvent.code` string (`"Space"`, `"KeyS"`, …)
/// parsed by `keyboard_types::Code::from_str`; unknown tokens are a config
/// error surfaced as [`AppError::Platform`].
pub fn accelerator_to_hotkey(accel: &Accelerator) -> Result<HotKey> {
    let code = Code::from_str(&accel.code).map_err(|_| {
        AppError::Platform(format!(
            "unrecognized hotkey code token '{}' (expected a KeyboardEvent.code, e.g. 'Space' or 'KeyS')",
            accel.code
        ))
    })?;
    let mods = modifiers_to_gh(accel.mods);
    Ok(HotKey::new(Some(mods), code))
}

/// Map our [`Modifiers`] bitset to `global-hotkey`'s `keyboard_types::Modifiers`.
fn modifiers_to_gh(m: Modifiers) -> GhModifiers {
    let mut out = GhModifiers::empty();
    if m.ctrl {
        out |= GhModifiers::CONTROL;
    }
    if m.alt {
        out |= GhModifiers::ALT;
    }
    if m.shift {
        out |= GhModifiers::SHIFT;
    }
    if m.meta {
        // global-hotkey normalizes META → SUPER internally; set SUPER directly.
        out |= GhModifiers::SUPER;
    }
    out
}

/// macOS global hotkey backend.
pub struct MacosHotkeyBackend {
    manager: GlobalHotKeyManager,
    /// `HotkeyId → registered HotKey`, so `unregister` can rebuild the exact
    /// `HotKey` value the manager expects.
    registered: HashMap<HotkeyId, HotKey>,
    /// `global-hotkey id (u32) → HotkeyId`, shared with the listener thread to
    /// resolve incoming events. Behind a `Mutex` because `register`/`unregister`
    /// mutate it from the owning thread while the listener reads it.
    id_map: Arc<Mutex<HashMap<u32, HotkeyId>>>,
    tx: broadcast::Sender<HotkeyEvent>,
    listener_started: Arc<AtomicBool>,
}

impl MacosHotkeyBackend {
    /// Construct the backend and the rebroadcast channel. Does not yet spawn the
    /// listener thread — that starts lazily on the first [`HotkeyBackend::events`]
    /// or first successful [`HotkeyBackend::register`], so a backend that is
    /// built but never used spawns no thread.
    pub fn new() -> Result<Self> {
        let manager = GlobalHotKeyManager::new()
            .map_err(|e| AppError::Platform(format!("global-hotkey manager init failed: {e}")))?;
        let (tx, _rx) = broadcast::channel(EVENT_CHANNEL_CAP);
        Ok(MacosHotkeyBackend {
            manager,
            registered: HashMap::new(),
            id_map: Arc::new(Mutex::new(HashMap::new())),
            tx,
            listener_started: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Spawn the crossbeam→broadcast forwarding thread exactly once.
    ///
    /// `global-hotkey` delivers every activation on a single process-global
    /// channel; we read it with a blocking `recv()` and forward only `Pressed`
    /// events whose id is in our map. The thread lives for the process lifetime
    /// (the global receiver never closes), which matches the resident-app model.
    fn ensure_listener(&self) {
        if self.listener_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let id_map = Arc::clone(&self.id_map);
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("shama-hotkey-listener".into())
            .spawn(move || {
                let rx = GlobalHotKeyEvent::receiver();
                // `recv()` only errors when the 'static global sender drops
                // (never, in practice); that ends the loop + thread cleanly.
                while let Ok(ev) = rx.recv() {
                    // Press-to-toggle: forward exactly one event per key-down;
                    // ignore the key-up (FR-G2.1).
                    if ev.state != HotKeyState::Pressed {
                        continue;
                    }
                    let id = id_map.lock().ok().and_then(|m| m.get(&ev.id).copied());
                    if let Some(hid) = id {
                        // A lagged/closed receiver just means no live subscriber;
                        // drop silently.
                        let _ = tx.send(HotkeyEvent { id: hid });
                    }
                }
            })
            .expect("spawn hotkey listener thread");
    }
}

impl HotkeyBackend for MacosHotkeyBackend {
    fn register(&mut self, id: HotkeyId, accel: Accelerator) -> Result<()> {
        let hotkey = accelerator_to_hotkey(&accel)?;
        // If this id was already bound to a different chord, drop the old one
        // first so the manager/id-map don't leak a stale registration.
        if let Some(prev) = self.registered.remove(&id) {
            if prev != hotkey {
                let _ = self.manager.unregister(prev);
                if let Ok(mut m) = self.id_map.lock() {
                    m.remove(&prev.id());
                }
            }
        }
        self.manager.register(hotkey).map_err(|e| {
            // FR-G2.8: never panic; report the conflict/permission failure.
            AppError::Platform(format!(
                "failed to register hotkey {id:?} ({}): {e}",
                accel.code
            ))
        })?;
        if let Ok(mut m) = self.id_map.lock() {
            m.insert(hotkey.id(), id);
        }
        self.registered.insert(id, hotkey);
        self.ensure_listener();
        Ok(())
    }

    fn unregister(&mut self, id: HotkeyId) {
        if let Some(hotkey) = self.registered.remove(&id) {
            // Best-effort: a failed unregister is logged, not fatal.
            if let Err(e) = self.manager.unregister(hotkey) {
                tracing::warn!(?id, error = %e, "hotkey unregister failed");
            }
            if let Ok(mut m) = self.id_map.lock() {
                m.remove(&hotkey.id());
            }
        }
    }

    fn events(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.ensure_listener();
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_alt_space_maps_to_control_alt_space() {
        let accel = Accelerator::new(Modifiers::CTRL_ALT, "Space");
        let hk = accelerator_to_hotkey(&accel).unwrap();
        assert_eq!(hk.key, Code::Space);
        assert!(hk.mods.contains(GhModifiers::CONTROL));
        assert!(hk.mods.contains(GhModifiers::ALT));
        assert!(!hk.mods.contains(GhModifiers::SHIFT));
        assert!(!hk.mods.contains(GhModifiers::SUPER));
    }

    #[test]
    fn meta_modifier_maps_to_super() {
        let accel = Accelerator::new(
            Modifiers {
                meta: true,
                ..Modifiers::NONE
            },
            "KeyR",
        );
        let hk = accelerator_to_hotkey(&accel).unwrap();
        assert_eq!(hk.key, Code::KeyR);
        assert!(hk.mods.contains(GhModifiers::SUPER));
    }

    #[test]
    fn all_default_accelerators_parse() {
        for id in HotkeyId::ALL {
            let accel = Accelerator::default_for(id);
            let hk = accelerator_to_hotkey(&accel).expect("default accel must parse");
            // Defaults are Ctrl+Alt+<key>.
            assert!(hk.mods.contains(GhModifiers::CONTROL));
            assert!(hk.mods.contains(GhModifiers::ALT));
        }
    }

    #[test]
    fn unknown_code_token_is_platform_error() {
        let accel = Accelerator::new(Modifiers::CTRL_ALT, "NotARealKey");
        let err = accelerator_to_hotkey(&accel).unwrap_err();
        assert!(matches!(err, AppError::Platform(_)));
    }

    #[test]
    fn empty_modifiers_map_to_empty() {
        let m = modifiers_to_gh(Modifiers::NONE);
        assert!(m.is_empty());
    }

    #[test]
    fn distinct_ids_for_distinct_chords() {
        // global-hotkey derives its u32 id from (mods, key); distinct chords
        // must not collide in our id_map.
        let a = accelerator_to_hotkey(&Accelerator::new(Modifiers::CTRL_ALT, "Space")).unwrap();
        let b = accelerator_to_hotkey(&Accelerator::new(Modifiers::CTRL_ALT, "KeyS")).unwrap();
        assert_ne!(a.id(), b.id());
    }
}
