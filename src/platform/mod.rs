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

use std::time::Duration;

use tokio::sync::{broadcast, mpsc, oneshot};

use crate::domain::events::ErrorLevel;
use crate::domain::ids::HotkeyId;
use crate::error::{AppError, Result};

// Platform implementations (L2b). macOS variants are gated behind
// `target_os = "macos"`; the `fallback` module supplies Noop-backed impls so the
// crate builds (and the pure-logic test-suite runs) everywhere else.
pub mod fallback;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
// The single-instance implementation is Unix-domain-socket based and is shared
// by macOS and Linux. Keep its source next to the original macOS backends while
// exposing it from the platform-neutral namespace.
#[cfg(unix)]
#[path = "macos/single_instance.rs"]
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

/// Static configuration for the prewarmed indicator viewport (FR-G3.1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IndicatorConfig {
    /// Stable title used for the decorationless viewport.
    pub title: String,
}

impl Default for IndicatorConfig {
    fn default() -> Self {
        IndicatorConfig {
            title: "Shama Indicator".to_string(),
        }
    }
}

/// Mutable state pushed to the indicator each tick (FR-G3.2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IndicatorState {
    /// Phase label (e.g. `Recording`, `Transcribing`, `Cleaning`, `Refining`).
    pub phase_label: String,
    /// Elapsed mm:ss text.
    pub elapsed: String,
    /// Active project name, always shown (FR-G3.2). Empty when none.
    pub project_name: String,
    /// Whether to render the `shell` mode badge (FR-G11.2).
    pub shell_badge: bool,
    /// Whether the Cancel control is offered (FR-G3.6).
    pub cancel_available: bool,
}

/// Opaque handle to a created indicator overlay (FR-G3.1). The concrete macOS
/// impl maps this to an `NSPanel`-wrapped viewport id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OverlayHandle(pub u64);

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

pub trait HotkeyBackend: Send + Sync {
    fn register(&mut self, id: HotkeyId, accel: Accelerator) -> Result<()>;
    fn unregister(&mut self, id: HotkeyId);
    fn events(&self) -> broadcast::Receiver<HotkeyEvent>;
    /// Install any OS-level event hook required for delivery. Must be called once
    /// on the **main thread after the UI event loop is running** (the macOS
    /// `NSEvent` global monitor needs `NSApplication` to exist and the run loop
    /// to pump). Idempotent. Default: no-op — backends whose `register` is
    /// self-sufficient need not override it.
    fn arm(&self) {}
}

pub trait OverlayBackend: Send + Sync {
    /// Create a hidden/prewarmed viewport.
    fn prepare_indicator(&self, cfg: IndicatorConfig) -> Result<OverlayHandle>;
    fn show(&self, handle: &OverlayHandle) -> Result<()>;
    fn update(&self, handle: &OverlayHandle, state: IndicatorState);
    fn dismiss(&self, handle: OverlayHandle);
}

pub trait ClipboardBackend: Send + Sync {
    fn set_text(&self, s: &str) -> Result<()>;
}

pub trait AutoInsertBackend: Send + Sync {
    /// v1 macOS impl returns false (not implemented).
    fn supported(&self) -> bool;
    fn insert_text(&self, s: &str) -> Result<()>;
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

/// A discriminated command executed on the eframe/main thread (§ 5.5).
///
/// Each variant carries its request payload and a `oneshot::Sender` for the
/// reply. Trait impls `.await` the receiver; the eframe loop drains this
/// channel at the start of each tick, runs each command on the main thread, and
/// replies via the oneshot. Every handler must complete quickly — the proxy
/// never blocks the eframe loop on Tokio work.
pub enum MainThreadCommand {
    /// Create/prewarm the indicator viewport.
    PrepareIndicator {
        cfg: IndicatorConfig,
        reply: oneshot::Sender<Result<OverlayHandle>>,
    },
    /// Show the indicator.
    ShowIndicator {
        handle: OverlayHandle,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Push new indicator state (fire-and-forget; reply confirms receipt).
    UpdateIndicator {
        handle: OverlayHandle,
        state: IndicatorState,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Dismiss the indicator.
    DismissIndicator {
        handle: OverlayHandle,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Post an OS notification.
    Notify {
        level: NoticeLevel,
        title: String,
        body: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Play a feedback sound.
    PlaySound {
        event: FeedbackSoundEvent,
        beep_enabled: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Rebuild the tray menu / badge to reflect current state (FR-G8).
    RefreshTray { reply: oneshot::Sender<Result<()>> },
}

/// Send half of the main-thread proxy, cloned into every main-thread-pinned
/// trait impl (§ 5.5).
#[derive(Clone)]
pub struct MainThreadProxy {
    tx: mpsc::UnboundedSender<MainThreadCommand>,
    warn_after: Duration,
    hard_timeout: Duration,
}

impl MainThreadProxy {
    /// Default warn-after deadline (§ 5.5, `main_thread_proxy.warn_after_ms`).
    pub const DEFAULT_WARN_AFTER: Duration = Duration::from_millis(500);
    /// Default hard timeout (§ 5.5, `main_thread_proxy.hard_timeout_ms`).
    pub const DEFAULT_HARD_TIMEOUT: Duration = Duration::from_millis(2_000);

    /// Build a proxy + the receiver the eframe loop drains. Pass durations from
    /// [`crate::config::MainThreadProxySettings`].
    pub fn new(
        warn_after: Duration,
        hard_timeout: Duration,
    ) -> (Self, mpsc::UnboundedReceiver<MainThreadCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            MainThreadProxy {
                tx,
                warn_after,
                hard_timeout,
            },
            rx,
        )
    }

    /// Build a proxy with the spec defaults (500 ms warn, 2 s hard timeout).
    pub fn with_defaults() -> (Self, mpsc::UnboundedReceiver<MainThreadCommand>) {
        Self::new(Self::DEFAULT_WARN_AFTER, Self::DEFAULT_HARD_TIMEOUT)
    }

    pub fn warn_after(&self) -> Duration {
        self.warn_after
    }

    pub fn hard_timeout(&self) -> Duration {
        self.hard_timeout
    }

    /// Fire-and-forget enqueue of a main-thread command, ignoring the reply.
    ///
    /// Used by the best-effort, non-blocking trait methods whose synchronous
    /// signatures cannot `.await` a reply (e.g. [`NotificationBackend::notify`],
    /// [`FeedbackSoundBackend::play`], and every [`OverlayBackend`] op, which
    /// must not stall the actor — FR-G3.1's 50 ms budget). The caller supplies a
    /// throwaway [`oneshot::Sender<Result<T>>`]; we never await it (the handler
    /// still replies on the main thread, but the receiver is dropped here).
    /// Generic over the reply payload `T` so it serves both unit-reply commands
    /// and `PrepareIndicator`'s `OverlayHandle` reply. Returns `false` only if
    /// the eframe loop is gone (channel closed), so callers can log a
    /// best-effort miss without surfacing a pipeline error.
    pub fn dispatch_detached<T, F>(&self, build: F) -> bool
    where
        F: FnOnce(oneshot::Sender<Result<T>>) -> MainThreadCommand,
    {
        let (reply_tx, _reply_rx) = oneshot::channel::<Result<T>>();
        let cmd = build(reply_tx);
        self.tx.send(cmd).is_ok()
    }

    /// Dispatch a command built from a reply [`oneshot::Receiver`], awaiting the
    /// reply with the configured warn/hard-timeout policy (§ 5.5).
    ///
    /// `build` receives the reply sender and returns the [`MainThreadCommand`]
    /// to enqueue. On hard timeout this returns [`AppError::MainThreadTimeout`]
    /// rather than blocking indefinitely (e.g. if the eframe loop is stuck in a
    /// slow paint).
    pub async fn dispatch<T, F>(&self, build: F) -> Result<T>
    where
        F: FnOnce(oneshot::Sender<Result<T>>) -> MainThreadCommand,
    {
        let (reply_tx, reply_rx) = oneshot::channel::<Result<T>>();
        let cmd = build(reply_tx);
        self.tx
            .send(cmd)
            .map_err(|_| AppError::Platform("main-thread proxy channel closed".into()))?;

        // Warn (don't fail) after `warn_after`, hard-timeout after `hard_timeout`.
        let warn = tokio::time::sleep(self.warn_after);
        tokio::pin!(warn);
        tokio::pin!(reply_rx);

        // First, race the reply against the warn deadline.
        tokio::select! {
            biased;
            res = &mut reply_rx => return finish(res),
            _ = &mut warn => {
                tracing::warn!(
                    warn_after_ms = self.warn_after.as_millis() as u64,
                    "main-thread proxy call exceeded warn threshold"
                );
            }
        }

        // Then race the remaining time up to the hard timeout.
        let remaining = self.hard_timeout.saturating_sub(self.warn_after);
        match tokio::time::timeout(remaining, &mut reply_rx).await {
            Ok(res) => finish(res),
            Err(_) => {
                tracing::warn!(
                    hard_timeout_ms = self.hard_timeout.as_millis() as u64,
                    "main-thread proxy call hard-timed-out"
                );
                Err(AppError::MainThreadTimeout)
            }
        }
    }
}

/// Collapse the oneshot receive result into the inner `Result`.
fn finish<T>(res: std::result::Result<Result<T>, oneshot::error::RecvError>) -> Result<T> {
    match res {
        Ok(inner) => inner,
        Err(_) => Err(AppError::Platform(
            "main-thread proxy dropped the reply".into(),
        )),
    }
}

// ===========================================================================
// Noop fallback impls (compile everywhere; used on non-macOS and in tests)
// ===========================================================================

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

/// No-op overlay backend (returns a fixed handle; show/update/dismiss are inert).
#[derive(Default)]
pub struct NoopOverlayBackend;

impl OverlayBackend for NoopOverlayBackend {
    fn prepare_indicator(&self, _cfg: IndicatorConfig) -> Result<OverlayHandle> {
        Ok(OverlayHandle(0))
    }
    fn show(&self, _handle: &OverlayHandle) -> Result<()> {
        Ok(())
    }
    fn update(&self, _handle: &OverlayHandle, _state: IndicatorState) {}
    fn dismiss(&self, _handle: OverlayHandle) {}
}

/// No-op clipboard backend (drops text). Real backend is `arboard`.
#[derive(Default)]
pub struct NoopClipboardBackend;

impl ClipboardBackend for NoopClipboardBackend {
    fn set_text(&self, _s: &str) -> Result<()> {
        Ok(())
    }
}

/// Auto-insert stub: unsupported in v1 (FR-G5.6 / § 8).
#[derive(Default)]
pub struct NoopAutoInsertBackend;

impl AutoInsertBackend for NoopAutoInsertBackend {
    fn supported(&self) -> bool {
        false
    }
    fn insert_text(&self, _s: &str) -> Result<()> {
        Err(AppError::Platform("auto-insert not supported in v1".into()))
    }
}

/// No-op LaunchAgent backend (reports `Unknown`).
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

    #[test]
    fn noop_autoinsert_unsupported() {
        let b = NoopAutoInsertBackend;
        assert!(!b.supported());
        assert!(b.insert_text("x").is_err());
    }

    #[test]
    fn noop_overlay_roundtrip_compiles() {
        let o = NoopOverlayBackend;
        let h = o.prepare_indicator(IndicatorConfig::default()).unwrap();
        assert_eq!(h, OverlayHandle(0));
        o.show(&h).unwrap();
        o.update(
            &h,
            IndicatorState {
                phase_label: "Recording".into(),
                elapsed: "00:01".into(),
                project_name: "Shama".into(),
                shell_badge: false,
                cancel_available: true,
            },
        );
        o.dismiss(h);
    }

    #[test]
    fn proxy_defaults_are_500ms_and_2s() {
        let (proxy, _rx) = MainThreadProxy::with_defaults();
        assert_eq!(proxy.warn_after(), Duration::from_millis(500));
        assert_eq!(proxy.hard_timeout(), Duration::from_millis(2_000));
    }

    #[tokio::test(start_paused = true)]
    async fn proxy_dispatch_returns_reply_when_main_thread_responds() {
        let (proxy, mut rx) = MainThreadProxy::with_defaults();
        // Simulate the eframe loop draining and replying.
        let handle = tokio::spawn(async move {
            if let Some(cmd) = rx.recv().await {
                match cmd {
                    MainThreadCommand::RefreshTray { reply } => {
                        let _ = reply.send(Ok(()));
                    }
                    _ => panic!("unexpected command"),
                }
            }
        });
        let out = proxy
            .dispatch(|reply| MainThreadCommand::RefreshTray { reply })
            .await;
        assert!(out.is_ok());
        handle.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn proxy_dispatch_hard_times_out_when_main_thread_stuck() {
        let (proxy, _rx) = MainThreadProxy::with_defaults();
        // Never drain `_rx`: the reply never comes. Time is paused, so the
        // timeout fires deterministically once we advance the clock.
        let fut = proxy.dispatch(|reply| MainThreadCommand::RefreshTray { reply });
        tokio::pin!(fut);
        // Advance past the hard timeout.
        tokio::time::advance(Duration::from_millis(2_500)).await;
        let out = fut.await;
        assert!(matches!(out, Err(AppError::MainThreadTimeout)));
    }

    #[tokio::test]
    async fn proxy_dispatch_errors_when_loop_gone() {
        let (proxy, rx) = MainThreadProxy::with_defaults();
        drop(rx); // eframe loop never started / shut down
        let out: Result<()> = proxy
            .dispatch(|reply| MainThreadCommand::RefreshTray { reply })
            .await;
        assert!(matches!(out, Err(AppError::Platform(_))));
    }
}
