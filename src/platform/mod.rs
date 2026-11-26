//! Platform trait surface (spec § 8) and the main-thread proxy (§ 5.5).
//!
//! The egui layer never calls platform APIs directly; all platform behavior is
//! mediated by these traits. v1 implements the macOS variants (in
//! `platform/macos/`, L2); this module owns the trait + value-type contract and
//! cross-platform [`Noop`] fallbacks that compile everywhere and stand in for
//! tests and non-macOS builds.
//!
//! Trait signatures are pinned by spec § 8 verbatim (returning `crate::error`
//! results where applicable). Main-thread-only impls satisfy `Send + Sync` by
//! sending [`MainThreadCommand`]s to the proxy rather than making OS handles
//! `Send` (§ 5.5).

use tokio::sync::{broadcast, mpsc};

use crate::domain::events::ErrorLevel;
use crate::domain::ids::HotkeyId;
use crate::error::Result;

// Platform implementations (L2b). macOS variants are gated behind
// `target_os = "macos"`; the `fallback` module supplies Noop-backed impls so the
// crate builds (and the pure-logic test-suite runs) everywhere else.
pub mod clipboard;
pub mod fallback;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(unix)]
pub mod single_instance;

// ===========================================================================
// Value types
// ===========================================================================

/// Platform-neutral keyboard modifier set for a hotkey accelerator.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    /// Control (⌃).
    pub ctrl: bool,
    /// Alt / Option (⌥).
    pub alt: bool,
    /// Shift (⇧).
    pub shift: bool,
    /// Command (⌘) / Super / Meta.
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };

    /// Control+Option, the base of the Shama default chords (FR-G2.1).
    pub const CTRL_ALT: Modifiers = Modifiers {
        ctrl: true,
        alt: true,
        shift: false,
        meta: false,
    };
}

/// A parsed global-hotkey accelerator (modifiers + a key code).
///
/// The `code` is a `global-hotkey` `Code` token name (e.g. `"Space"`,
/// `"KeyS"`, `"KeyR"`, `"KeyV"`) kept as a `String` at this layer so L0 has no
/// hard dependency on any hotkey crate's enum in its public types; the macOS
/// hotkey backend maps it to a macOS virtual keycode for the `NSEvent` monitor.
/// This is the `accel: Accelerator` argument named in spec § 8.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Accelerator {
    pub mods: Modifiers,
    /// `KeyboardEvent.code`-style token (`"Space"`, `"KeyS"`, …).
    pub code: String,
}

impl Accelerator {
    pub fn new(mods: Modifiers, code: impl Into<String>) -> Self {
        Accelerator {
            mods,
            code: code.into(),
        }
    }

    /// The compiled-in default accelerator for a hotkey id (FR-G2.1).
    pub fn default_for(id: HotkeyId) -> Accelerator {
        match id {
            HotkeyId::RecordClipboard => Accelerator::new(Modifiers::CTRL_ALT, "Space"),
            HotkeyId::RecordShell => Accelerator::new(Modifiers::CTRL_ALT, "KeyS"),
            HotkeyId::CorrectLast => Accelerator::new(Modifiers::CTRL_ALT, "KeyR"),
            HotkeyId::OpenHistory => Accelerator::new(Modifiers::CTRL_ALT, "KeyV"),
        }
    }

    /// Serialize to the `app_meta.hotkeys_json` chord string (FR-G2.1, e.g.
    /// `"Ctrl+Alt+Space"` / `"Ctrl+Alt+S"`). Modifiers render in a fixed order
    /// (`Ctrl+Alt+Shift+Cmd`) and the trailing key strips the `KeyboardEvent.code`
    /// `Key`/`Digit` prefix for single letters/digits (`KeyS` → `S`), keeping
    /// multi-char tokens verbatim (`Space`, `Enter`, `F5`). Pure → unit-tested;
    /// inverse of [`parse_chord`](Self::parse_chord).
    pub fn to_chord_string(&self) -> String {
        let mut s = String::new();
        if self.mods.ctrl {
            s.push_str("Ctrl+");
        }
        if self.mods.alt {
            s.push_str("Alt+");
        }
        if self.mods.shift {
            s.push_str("Shift+");
        }
        if self.mods.meta {
            s.push_str("Cmd+");
        }
        s.push_str(&chord_key_label(&self.code));
        s
    }

    /// Parse a `app_meta.hotkeys_json` chord string (FR-G2.1) into an
    /// [`Accelerator`]. Tokens are `+`-separated: every leading token is a
    /// modifier (`Ctrl`/`Control`, `Alt`/`Option`/`Opt`, `Shift`, `Cmd`/`Command`/
    /// `Meta`/`Super`), the final token is the key, converted back to a
    /// `KeyboardEvent.code` (`S` → `KeyS`, `5` → `Digit5`, else verbatim). Returns
    /// `None` on an empty string, an empty/missing key token, or an unrecognized
    /// modifier token (so a single bad binding can be left `null`, per FR-G2.1).
    pub fn parse_chord(s: &str) -> Option<Accelerator> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        // The last part is the key; everything before it is a modifier.
        let (key_tok, mod_toks) = parts.split_last()?;
        if key_tok.is_empty() {
            return None;
        }
        let mut mods = Modifiers::NONE;
        for m in mod_toks {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" | "option" | "opt" => mods.alt = true,
                "shift" => mods.shift = true,
                "cmd" | "command" | "meta" | "super" => mods.meta = true,
                _ => return None, // unrecognized modifier → bad binding
            }
        }
        Some(Accelerator::new(mods, chord_key_code(key_tok)))
    }
}

/// Friendly key label for a `KeyboardEvent.code` token in a chord string
/// (`KeyS` → `S`, `Digit5` → `5`, else verbatim). Mirrors the UI keycap label.
fn chord_key_label(code: &str) -> String {
    if let Some(letter) = code.strip_prefix("Key") {
        return letter.to_string();
    }
    if let Some(digit) = code.strip_prefix("Digit") {
        return digit.to_string();
    }
    code.to_string()
}

/// Inverse of [`chord_key_label`]: a chord-string key token → `KeyboardEvent.code`
/// (`S` → `KeyS`, `5` → `Digit5`, else verbatim so `Space`/`Enter`/`F5` survive).
fn chord_key_code(tok: &str) -> String {
    let mut chars = tok.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => format!("Key{}", c.to_ascii_uppercase()),
        (Some(c), None) if c.is_ascii_digit() => format!("Digit{c}"),
        _ => tok.to_string(),
    }
}

/// A hotkey activation delivered on the `HotkeyBackend::events()` channel.
///
/// Hotkeys are press-to-toggle (FR-G2.1): one event per key-down. The actor
/// maps `id` to a [`crate::domain::Command`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HotkeyEvent {
    pub id: HotkeyId,
}

/// LaunchAgent installation status (FR-G1.2 / § 8).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LaunchStatus {
    /// Installed and enabled to start at login.
    Installed,
    /// Not installed.
    NotInstalled,
    /// Installed but disabled.
    Disabled,
    /// Status could not be determined.
    Unknown,
}

/// Notification severity (§ 8 `NotificationBackend`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

impl From<ErrorLevel> for NoticeLevel {
    fn from(l: ErrorLevel) -> Self {
        match l {
            ErrorLevel::Info => NoticeLevel::Info,
            ErrorLevel::Warn => NoticeLevel::Warn,
            ErrorLevel::Error => NoticeLevel::Error,
        }
    }
}

/// Feedback-sound events (spec § 8, verbatim).
///
/// Errors route through [`NotificationBackend`], which carries the user's OS
/// notification-sound preference; no event here for that path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedbackSoundEvent {
    RecordingStarted,
    RecordingStopped,
    CleanupFallback,
}

// ===========================================================================
// Traits (spec § 8, verbatim signatures)
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAccess {
    Ready,
    PermissionRequired,
    Unavailable,
}

pub trait HotkeyBackend: Send + Sync {
    fn register(&mut self, id: HotkeyId, accel: Accelerator) -> Result<()>;
    fn unregister(&mut self, id: HotkeyId);
    fn events(&self) -> broadcast::Receiver<HotkeyEvent>;
    /// Install any OS-level event hook required for delivery. Must be called once
    /// on the **main thread after the UI event loop is running** (the macOS
    /// `NSEvent` global monitor needs `NSApplication` to exist and the run loop
    /// to pump). Idempotent. Default: no-op — backends whose `register` is
    /// self-sufficient need not override it.
    fn arm(&self) -> HotkeyAccess {
        HotkeyAccess::Ready
    }
}

pub trait ClipboardBackend: Send + Sync {
    fn set_text(&self, s: &str) -> Result<()>;
}

pub trait LaunchAgentBackend: Send + Sync {
    fn install(&self) -> Result<()>;
    fn uninstall(&self) -> Result<()>;
    fn status(&self) -> LaunchStatus;
}

pub trait NotificationBackend: Send + Sync {
    fn notify(&self, level: NoticeLevel, title: &str, body: &str);
}

pub trait FeedbackSoundBackend: Send + Sync {
    /// Play a short, non-blocking feedback sound for the given event.
    /// Failures are best-effort and must not delay or fail pipeline
    /// transitions. `beep_enabled` is the resolved per-recording flag from the
    /// active `RecordingConfigSnapshot` (default `true`).
    fn play(&self, event: FeedbackSoundEvent, beep_enabled: bool);
}

// ===========================================================================
// Main-thread proxy (§ 5.5)
// ===========================================================================

/// Best-effort main-thread work. Sending never waits on the UI loop.
pub enum MainThreadCommand {
    Notify {
        level: NoticeLevel,
        title: String,
        body: String,
    },
    PlaySound {
        event: FeedbackSoundEvent,
        beep_enabled: bool,
    },
}

#[derive(Clone)]
pub struct MainThreadProxy {
    tx: mpsc::UnboundedSender<MainThreadCommand>,
}
impl MainThreadProxy {
    pub fn with_defaults() -> (Self, mpsc::UnboundedReceiver<MainThreadCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }
    pub fn send(&self, command: MainThreadCommand) -> bool {
        self.tx.send(command).is_ok()
    }
}

/// No-op hotkey backend. Holds a live broadcast sender so `events()` returns a
/// receiver that simply never yields.
pub struct NoopHotkeyBackend {
    tx: broadcast::Sender<HotkeyEvent>,
}

impl Default for NoopHotkeyBackend {
    fn default() -> Self {
        let (tx, _rx) = broadcast::channel(16);
        NoopHotkeyBackend { tx }
    }
}

impl NoopHotkeyBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test/inject hook: synthesize a hotkey event.
    pub fn emit(&self, id: HotkeyId) {
        let _ = self.tx.send(HotkeyEvent { id });
    }
}

impl HotkeyBackend for NoopHotkeyBackend {
    fn register(&mut self, _id: HotkeyId, _accel: Accelerator) -> Result<()> {
        Ok(())
    }
    fn unregister(&mut self, _id: HotkeyId) {}
    fn events(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }
}

/// Clipboard test double. Production uses SystemClipboard.
#[derive(Default)]
pub struct NoopClipboardBackend;

impl ClipboardBackend for NoopClipboardBackend {
    fn set_text(&self, _s: &str) -> Result<()> {
        Ok(())
    }
}

/// Launch-at-login test double.
#[derive(Default)]
pub struct NoopLaunchAgentBackend;

impl LaunchAgentBackend for NoopLaunchAgentBackend {
    fn install(&self) -> Result<()> {
        Ok(())
    }
    fn uninstall(&self) -> Result<()> {
        Ok(())
    }
    fn status(&self) -> LaunchStatus {
        LaunchStatus::Unknown
    }
}

/// No-op notification backend (logs at debug; never surfaces UI).
#[derive(Default)]
pub struct NoopNotificationBackend;

impl NotificationBackend for NoopNotificationBackend {
    fn notify(&self, level: NoticeLevel, title: &str, body: &str) {
        tracing::debug!(?level, title, body, "noop notification");
    }
}

/// No-op feedback-sound backend.
#[derive(Default)]
pub struct NoopFeedbackSoundBackend;

impl FeedbackSoundBackend for NoopFeedbackSoundBackend {
    fn play(&self, _event: FeedbackSoundEvent, _beep_enabled: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_accelerators_match_frg2_1() {
        assert_eq!(
            Accelerator::default_for(HotkeyId::RecordClipboard),
            Accelerator::new(Modifiers::CTRL_ALT, "Space")
        );
        assert_eq!(Accelerator::default_for(HotkeyId::RecordShell).code, "KeyS");
        assert_eq!(Accelerator::default_for(HotkeyId::CorrectLast).code, "KeyR");
        assert_eq!(Accelerator::default_for(HotkeyId::OpenHistory).code, "KeyV");
        // All defaults use Ctrl+Alt, never the colliding TS F9/Cmd chords.
        for id in HotkeyId::ALL {
            let a = Accelerator::default_for(id);
            assert!(a.mods.ctrl && a.mods.alt && !a.mods.meta);
        }
    }

    #[test]
    fn chord_string_round_trips_for_all_defaults() {
        // Every default serializes to a "Ctrl+Alt+<key>" chord and parses back.
        for id in HotkeyId::ALL {
            let accel = Accelerator::default_for(id);
            let s = accel.to_chord_string();
            assert!(s.starts_with("Ctrl+Alt+"), "{id:?} → {s}");
            assert_eq!(Accelerator::parse_chord(&s), Some(accel));
        }
        // Exact strings match the spec envelope example (FR-G2.1).
        assert_eq!(
            Accelerator::default_for(HotkeyId::RecordClipboard).to_chord_string(),
            "Ctrl+Alt+Space"
        );
        assert_eq!(
            Accelerator::default_for(HotkeyId::RecordShell).to_chord_string(),
            "Ctrl+Alt+S"
        );
    }

    #[test]
    fn parse_chord_handles_modifiers_digits_and_aliases() {
        // Cmd/Shift + a digit.
        let mods = Modifiers {
            ctrl: false,
            alt: false,
            shift: true,
            meta: true,
        };
        assert_eq!(
            Accelerator::parse_chord("Shift+Cmd+5"),
            Some(Accelerator::new(mods, "Digit5"))
        );
        // Modifier aliases (Control/Option/Command/Meta/Super) are accepted.
        assert_eq!(
            Accelerator::parse_chord("Control+Option+R"),
            Some(Accelerator::new(Modifiers::CTRL_ALT, "KeyR"))
        );
        assert!(Accelerator::parse_chord("Meta+Space").unwrap().mods.meta);
        // A bare key (no modifiers) parses.
        assert_eq!(
            Accelerator::parse_chord("Space"),
            Some(Accelerator::new(Modifiers::NONE, "Space"))
        );
    }

    #[test]
    fn parse_chord_rejects_empty_and_unknown_modifiers() {
        assert_eq!(Accelerator::parse_chord(""), None);
        assert_eq!(Accelerator::parse_chord("   "), None);
        // Trailing '+' → empty key token.
        assert_eq!(Accelerator::parse_chord("Ctrl+"), None);
        // Unrecognized modifier token.
        assert_eq!(Accelerator::parse_chord("Hyper+S"), None);
    }

    #[test]
    fn noop_hotkey_backend_delivers_emitted_events() {
        let backend = NoopHotkeyBackend::new();
        let mut rx = backend.events();
        backend.emit(HotkeyId::OpenHistory);
        let ev = rx.try_recv().unwrap();
        assert_eq!(ev.id, HotkeyId::OpenHistory);
    }
}
