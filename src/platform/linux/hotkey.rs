//! X11 global-hotkey backend.
//!
//! `global-hotkey` owns the X11 connection and performs `XGrabKey` registration.
//! We retain the native `HotKey` values so bindings can be unregistered, and a
//! small listener thread translates native press events back into Shama's
//! domain-level [`HotkeyId`] broadcast. Release events are deliberately ignored:
//! Shama's shortcuts are press-to-toggle.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use global_hotkey::hotkey::{Code, HotKey, Modifiers as NativeModifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tokio::sync::broadcast;
use x11rb::protocol::xkb;

use crate::domain::ids::HotkeyId;
use crate::error::{AppError, Result};
use crate::platform::{Accelerator, HotkeyBackend, HotkeyEvent};

const EVENT_CHANNEL_CAPACITY: usize = 32;
const LISTENER_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Verify the same X11/XKB prerequisites the `global-hotkey` worker needs.
/// Version 0.8 initializes its worker asynchronously and otherwise reports a
/// misleading `Ok` when that worker has already died, so this synchronous probe
/// is what makes startup registration status trustworthy.
fn preflight_x11() -> Result<()> {
    if std::env::var("XDG_SESSION_TYPE")
        .map(|value| value.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
    {
        return Err(AppError::Platform(
            "global hotkeys require an X11 session; Wayland is not supported".into(),
        ));
    }
    if std::env::var_os("DISPLAY").is_none() {
        return Err(AppError::Platform(
            "global hotkeys require X11, but DISPLAY is not set".into(),
        ));
    }

    let (connection, _) = x11rb::connect(None)
        .map_err(|error| AppError::Platform(format!("cannot connect to X11: {error}")))?;
    let reply = xkb::ConnectionExt::xkb_use_extension(&connection, 1, 0)
        .map_err(|error| AppError::Platform(format!("cannot query XKB: {error}")))?
        .reply()
        .map_err(|error| AppError::Platform(format!("XKB query failed: {error}")))?;
    if !reply.supported {
        return Err(AppError::Platform(
            "the X11 server does not support the XKB extension".into(),
        ));
    }
    Ok(())
}

fn accelerator_to_native(accelerator: &Accelerator) -> Result<HotKey> {
    let code = accelerator.code.parse::<Code>().map_err(|error| {
        AppError::Platform(format!(
            "unrecognized hotkey code token '{}': {error}",
            accelerator.code
        ))
    })?;

    let mut modifiers = NativeModifiers::empty();
    if accelerator.mods.ctrl {
        modifiers |= NativeModifiers::CONTROL;
    }
    if accelerator.mods.alt {
        modifiers |= NativeModifiers::ALT;
    }
    if accelerator.mods.shift {
        modifiers |= NativeModifiers::SHIFT;
    }
    if accelerator.mods.meta {
        modifiers |= NativeModifiers::SUPER;
    }

    Ok(HotKey::new(Some(modifiers), code))
}

/// Real Linux/X11 hotkey backend.
pub struct LinuxHotkeyBackend {
    manager: GlobalHotKeyManager,
    registrations: HashMap<HotkeyId, HotKey>,
    native_ids: Arc<Mutex<HashMap<u32, HotkeyId>>>,
    tx: broadcast::Sender<HotkeyEvent>,
    listening: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl LinuxHotkeyBackend {
    pub fn new() -> Result<Self> {
        preflight_x11()?;
        let manager = GlobalHotKeyManager::new().map_err(|error| {
            AppError::Platform(format!(
                "global hotkey manager initialization failed: {error}"
            ))
        })?;
        let (tx, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let native_ids = Arc::new(Mutex::new(HashMap::<u32, HotkeyId>::new()));
        let listening = Arc::new(AtomicBool::new(true));

        let ids_for_thread = Arc::clone(&native_ids);
        let listening_for_thread = Arc::clone(&listening);
        let tx_for_thread = tx.clone();
        let native_rx = GlobalHotKeyEvent::receiver().clone();
        let listener = std::thread::Builder::new()
            .name("shama-global-hotkeys".into())
            .spawn(move || {
                while listening_for_thread.load(Ordering::Acquire) {
                    let Ok(event) = native_rx.recv_timeout(LISTENER_POLL_INTERVAL) else {
                        continue;
                    };
                    tracing::trace!(
                        native_id = event.id,
                        ?event.state,
                        "received native X11 hotkey event"
                    );
                    if event.state != HotKeyState::Pressed {
                        continue;
                    }
                    let id = ids_for_thread
                        .lock()
                        .ok()
                        .and_then(|ids| ids.get(&event.id).copied());
                    if let Some(id) = id {
                        tracing::debug!(?id, native_id = event.id, "X11 global hotkey pressed");
                        let _ = tx_for_thread.send(HotkeyEvent { id });
                    }
                }
            })
            .map_err(|error| {
                AppError::Platform(format!("global hotkey listener spawn failed: {error}"))
            })?;

        Ok(Self {
            manager,
            registrations: HashMap::new(),
            native_ids,
            tx,
            listening,
            listener: Some(listener),
        })
    }
}

/// Erroring backend used when X11 initialization fails. It retains a live event
/// channel for the normal subscriber wiring, but every registration returns the
/// original actionable error so all four bindings appear as unavailable.
pub struct UnavailableHotkeyBackend {
    reason: String,
    tx: broadcast::Sender<HotkeyEvent>,
}

impl UnavailableHotkeyBackend {
    pub fn new(reason: impl Into<String>) -> Self {
        let (tx, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            reason: reason.into(),
            tx,
        }
    }
}

impl HotkeyBackend for UnavailableHotkeyBackend {
    fn arm(&self) -> crate::platform::HotkeyAccess {
        crate::platform::HotkeyAccess::Unavailable
    }

    fn register(&mut self, _id: HotkeyId, _accelerator: Accelerator) -> Result<()> {
        Err(AppError::Platform(self.reason.clone()))
    }

    fn unregister(&mut self, _id: HotkeyId) {}

    fn events(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }
}

impl HotkeyBackend for LinuxHotkeyBackend {
    fn register(&mut self, id: HotkeyId, accelerator: Accelerator) -> Result<()> {
        let hotkey = accelerator_to_native(&accelerator)?;
        if self.registrations.get(&id) == Some(&hotkey) {
            return Ok(());
        }
        self.manager.register(hotkey).map_err(|error| {
            AppError::Platform(format!(
                "failed to register {} ({accelerator:?}): {error}",
                id.as_key()
            ))
        })?;

        if let Some(previous) = self.registrations.insert(id, hotkey) {
            let _ = self.manager.unregister(previous);
            if let Ok(mut native_ids) = self.native_ids.lock() {
                native_ids.remove(&previous.id());
            }
        }
        self.native_ids
            .lock()
            .map_err(|_| AppError::Platform("hotkey registration map poisoned".into()))?
            .insert(hotkey.id(), id);
        Ok(())
    }

    fn unregister(&mut self, id: HotkeyId) {
        let Some(hotkey) = self.registrations.remove(&id) else {
            return;
        };
        if let Err(error) = self.manager.unregister(hotkey) {
            tracing::warn!(?id, %error, "failed to unregister X11 global hotkey");
        }
        if let Ok(mut native_ids) = self.native_ids.lock() {
            native_ids.remove(&hotkey.id());
        }
    }

    fn events(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }
}

impl Drop for LinuxHotkeyBackend {
    fn drop(&mut self) {
        self.listening.store(false, Ordering::Release);
        for (_, hotkey) in self.registrations.drain() {
            let _ = self.manager.unregister(hotkey);
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Modifiers;

    #[test]
    fn default_accelerators_convert_to_distinct_native_hotkeys() {
        let mut ids = Vec::new();
        for id in HotkeyId::ALL {
            let native = accelerator_to_native(&Accelerator::default_for(id)).unwrap();
            assert!(native.mods.contains(NativeModifiers::CONTROL));
            assert!(native.mods.contains(NativeModifiers::ALT));
            ids.push(native.id());
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), HotkeyId::ALL.len());
    }

    #[test]
    fn all_platform_modifiers_are_preserved() {
        let native = accelerator_to_native(&Accelerator::new(
            Modifiers {
                ctrl: true,
                alt: true,
                shift: true,
                meta: true,
            },
            "KeyA",
        ))
        .unwrap();
        assert!(native.mods.contains(NativeModifiers::CONTROL));
        assert!(native.mods.contains(NativeModifiers::ALT));
        assert!(native.mods.contains(NativeModifiers::SHIFT));
        assert!(native.mods.contains(NativeModifiers::SUPER));
    }

    #[test]
    fn unknown_key_is_a_platform_error() {
        let error =
            accelerator_to_native(&Accelerator::new(Modifiers::CTRL_ALT, "NoSuchKey")).unwrap_err();
        assert!(matches!(error, AppError::Platform(_)));
    }

    #[test]
    fn backend_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LinuxHotkeyBackend>();
        assert_send_sync::<UnavailableHotkeyBackend>();
    }

    #[test]
    fn unavailable_backend_never_reports_registration_success() {
        let mut backend = UnavailableHotkeyBackend::new("not an X11 session");
        assert_eq!(backend.arm(), crate::platform::HotkeyAccess::Unavailable);
        let error = backend
            .register(
                HotkeyId::RecordClipboard,
                Accelerator::default_for(HotkeyId::RecordClipboard),
            )
            .unwrap_err();
        assert!(error.to_string().contains("not an X11 session"));
    }
}
