//! macOS feedback-sound backend (spec § 8 `FeedbackSoundBackend`; § 6 sound map).
//!
//! v1 plays **user-supplied `.mp3` files** for the recording start/stop cues, so
//! the audible feedback is a distinct, branded sound rather than the OS alert.
//! The two files live next to the rest of the per-user state, in the app's
//! [`AppPaths::sounds_dir`](crate::config::AppPaths::sounds_dir)
//! (`~/Library/Application Support/Shama/sounds/`):
//!
//! | Event | File |
//! |-------|------|
//! | Recording started | [`RECORDING_START_FILE`] (`recording-start.mp3`) |
//! | Recording stopped | [`RECORDING_STOP_FILE`] (`recording-stop.mp3`) |
//! | Cleanup-fallback  | *(none — keeps the built-in system alert)* |
//!
//! If a file is missing the cue degrades gracefully to the built-in macOS alert
//! (`AudioServicesPlayAlertSound`), so the feature is a no-regression overlay:
//! drop the two mp3s in and they take over on the next launch.
//!
//! ## Threading (spec § 5.5)
//!
//! `.mp3` playback uses AppKit's `NSSound`, which is **not** `Send`/`Sync` and is
//! main-thread-affine. So — unlike the previous `AudioServices`-only impl, which
//! was thread-safe and ran inline — this backend now marshals a [`PlaySound`]
//! command to the eframe/main thread via [`MainThreadProxy::send`],
//! exactly like [`MacosNotificationBackend`](super::MacosNotificationBackend).
//! The retained `NSSound` pool lives in [`MacosSoundPlayer`], owned by the eframe
//! app on the main thread; the [`PlaySound`](MainThreadCommand::PlaySound)
//! handler calls into it. Playback is best-effort and non-blocking: the backend
//! fire-and-forgets (never awaits), and `NSSound::play` returns immediately
//! (the sound plays asynchronously), so a cue can never delay or fail a pipeline
//! transition (§ 6).

use std::path::{Path, PathBuf};

use objc2::AllocAnyThread;
use objc2_app_kit::NSSound;
use objc2_audio_toolbox::{kSystemSoundID_UserPreferredAlert, AudioServicesPlayAlertSound};
use objc2_foundation::NSString;

use crate::platform::{
    FeedbackSoundBackend, FeedbackSoundEvent, MainThreadCommand, MainThreadProxy,
};

/// Filename of the user-supplied recording-start cue (under `sounds_dir`).
pub const RECORDING_START_FILE: &str = "recording-start.mp3";
/// Filename of the user-supplied recording-stop cue (under `sounds_dir`).
pub const RECORDING_STOP_FILE: &str = "recording-stop.mp3";

/// Map a [`FeedbackSoundEvent`] to the `sounds_dir`-relative `.mp3` filename to
/// play, or `None` for events that keep the built-in system alert (pure → the
/// unit-tested seam; the player turns this into an absolute path via
/// [`sound_path`] and a fallback when the file is absent).
pub fn sound_file_name(event: FeedbackSoundEvent) -> Option<&'static str> {
    match event {
        FeedbackSoundEvent::RecordingStarted => Some(RECORDING_START_FILE),
        FeedbackSoundEvent::RecordingStopped => Some(RECORDING_STOP_FILE),
        // Cleanup-fallback has no bespoke asset; it keeps the soft system alert.
        FeedbackSoundEvent::CleanupFallback => None,
    }
}

/// Resolve the absolute `.mp3` path for `event` under `dir`, or `None` when the
/// event has no bespoke file (pure → unit-tested). Does **not** check existence;
/// that is the loader's job ([`MacosSoundPlayer::load`]).
pub fn sound_path(dir: &Path, event: FeedbackSoundEvent) -> Option<PathBuf> {
    sound_file_name(event).map(|name| dir.join(name))
}

/// macOS feedback-sound backend (marshals to the main thread).
///
/// Holds only the [`MainThreadProxy`] (so it stays `Send + Sync`); the actual
/// `NSSound` pool lives in [`MacosSoundPlayer`] on the main thread. `new` keeps
/// the single-argument signature the rest of [`super::build_backends`] expects.
pub struct MacosFeedbackSound {
    proxy: MainThreadProxy,
}

impl MacosFeedbackSound {
    pub fn new(proxy: MainThreadProxy) -> Self {
        MacosFeedbackSound { proxy }
    }
}

impl FeedbackSoundBackend for MacosFeedbackSound {
    fn play(&self, event: FeedbackSoundEvent, beep_enabled: bool) {
        // Gate on the resolved per-recording flag (default true). The Cancel path
        // passes no event at all (§ 6), so there is nothing to suppress here
        // beyond the flag. When disabled we do not even marshal a command.
        if !beep_enabled {
            return;
        }
        let ok = self.proxy.send(MainThreadCommand::PlaySound {
            event,
            beep_enabled,
        });
        if !ok {
            tracing::debug!(?event, "feedback sound dropped: main-thread proxy closed");
        }
    }
}

/// Main-thread `NSSound` pool (spec § 5.5): owned by the eframe app, driven by
/// the [`PlaySound`](MainThreadCommand::PlaySound) handler.
///
/// `NSSound` is `!Send`/`!Sync` and main-thread-affine, so this type is
/// constructed and only ever touched on the main thread. The two cue sounds are
/// preloaded once at startup (decoded into memory via `byReference: false`) so
/// the start cue fires with no disk hit; a missing/unreadable file leaves its
/// slot `None` and the cue degrades to the system alert.
pub struct MacosSoundPlayer {
    start: Option<objc2::rc::Retained<NSSound>>,
    stop: Option<objc2::rc::Retained<NSSound>>,
}

impl MacosSoundPlayer {
    /// Preload the start/stop cues from `sounds_dir`. Best-effort: any file that
    /// is absent or fails to decode simply leaves its slot empty (→ system-alert
    /// fallback at play time). Never fails.
    pub fn new(sounds_dir: &Path) -> Self {
        let start = sound_path(sounds_dir, FeedbackSoundEvent::RecordingStarted)
            .and_then(|p| Self::load(&p));
        let stop = sound_path(sounds_dir, FeedbackSoundEvent::RecordingStopped)
            .and_then(|p| Self::load(&p));
        if start.is_none() {
            tracing::debug!(
                file = RECORDING_START_FILE,
                "no custom start cue; using system alert"
            );
        }
        if stop.is_none() {
            tracing::debug!(
                file = RECORDING_STOP_FILE,
                "no custom stop cue; using system alert"
            );
        }
        MacosSoundPlayer { start, stop }
    }

    /// Load one `.mp3` into a retained [`NSSound`], or `None` if the file is
    /// absent/unreadable. `byReference: false` copies the decoded data into the
    /// object so playback never depends on the file remaining on disk.
    fn load(path: &Path) -> Option<objc2::rc::Retained<NSSound>> {
        // Cheap existence check first so a missing file is a quiet `None` rather
        // than relying on `init…` returning nil (which it also does, but this
        // keeps the common "user hasn't added sounds yet" path log-free).
        if !path.exists() {
            return None;
        }
        let ns_path = NSString::from_str(&path.to_string_lossy());
        // SAFETY: `initWithContentsOfFile:byReference:` takes a valid `NSString`
        // path and a `BOOL`; it returns nil (→ `None`) on any failure. We never
        // deref the result without checking.
        let sound = NSSound::initWithContentsOfFile_byReference(NSSound::alloc(), &ns_path, false);
        if sound.is_none() {
            tracing::warn!(path = %path.display(), "NSSound failed to load custom cue");
        }
        sound
    }

    /// Play the cue for `event` on the main thread (best-effort, non-blocking).
    /// Falls back to the built-in alert when there is no custom sound for the
    /// event (cleanup-fallback always; start/stop when the file is missing).
    pub fn play(&self, event: FeedbackSoundEvent) {
        let sound = match event {
            FeedbackSoundEvent::RecordingStarted => self.start.as_deref(),
            FeedbackSoundEvent::RecordingStopped => self.stop.as_deref(),
            FeedbackSoundEvent::CleanupFallback => None,
        };
        match sound {
            Some(s) => {
                // Restart from the top if it is still tailing from a prior cue;
                // `stop` then `play` is the documented NSSound replay sequence.
                s.stop();
                s.play();
            }
            None => play_system_alert(),
        }
    }
}

/// Play the user's preferred built-in alert (the v1 fallback / cleanup cue).
///
/// SAFETY: `AudioServicesPlayAlertSound` takes a plain `SystemSoundID` (`u32`)
/// with no preconditions beyond a valid (or well-known) id; it is documented
/// non-blocking. We pass a built-in constant, so it can never play a freed
/// custom sound.
fn play_system_alert() {
    unsafe {
        AudioServicesPlayAlertSound(kSystemSoundID_UserPreferredAlert);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_events_map_to_mp3_filenames() {
        assert_eq!(
            sound_file_name(FeedbackSoundEvent::RecordingStarted),
            Some(RECORDING_START_FILE)
        );
        assert_eq!(
            sound_file_name(FeedbackSoundEvent::RecordingStopped),
            Some(RECORDING_STOP_FILE)
        );
        // Cleanup-fallback keeps the built-in alert (no bespoke file).
        assert_eq!(sound_file_name(FeedbackSoundEvent::CleanupFallback), None);
    }

    #[test]
    fn sound_path_joins_under_the_sounds_dir() {
        let dir = Path::new("/cfg/sounds");
        assert_eq!(
            sound_path(dir, FeedbackSoundEvent::RecordingStarted),
            Some(dir.join(RECORDING_START_FILE))
        );
        assert_eq!(
            sound_path(dir, FeedbackSoundEvent::RecordingStopped),
            Some(dir.join(RECORDING_STOP_FILE))
        );
        assert_eq!(sound_path(dir, FeedbackSoundEvent::CleanupFallback), None);
    }

    #[test]
    fn enabled_beep_marshals_a_playsound_command() {
        let (proxy, mut rx) = MainThreadProxy::with_defaults();
        let be = MacosFeedbackSound::new(proxy);
        be.play(FeedbackSoundEvent::RecordingStarted, true);
        match rx.try_recv() {
            Ok(MainThreadCommand::PlaySound {
                event,
                beep_enabled,
                ..
            }) => {
                assert_eq!(event, FeedbackSoundEvent::RecordingStarted);
                assert!(beep_enabled);
            }
            _ => panic!("expected a PlaySound command on the proxy"),
        }
    }

    #[test]
    fn disabled_beep_marshals_nothing() {
        // With beep disabled, `play` must early-return before touching the proxy,
        // so the main-thread channel stays empty (nothing to play).
        let (proxy, mut rx) = MainThreadProxy::with_defaults();
        let be = MacosFeedbackSound::new(proxy);
        be.play(FeedbackSoundEvent::RecordingStarted, false);
        assert!(
            rx.try_recv().is_err(),
            "disabled beep must not enqueue a command"
        );
    }

    #[test]
    fn play_does_not_panic_when_proxy_closed() {
        let (proxy, rx) = MainThreadProxy::with_defaults();
        drop(rx);
        let be = MacosFeedbackSound::new(proxy);
        // Best-effort: a closed proxy must not panic or fail a transition.
        be.play(FeedbackSoundEvent::RecordingStopped, true);
    }

    #[test]
    fn player_with_no_files_loads_empty_slots() {
        // A fresh temp dir has neither cue file → both slots empty (so `play`
        // would fall back to the system alert). This exercises the missing-file
        // path without linking audio output.
        let tmp = tempfile::tempdir().unwrap();
        let player = MacosSoundPlayer::new(tmp.path());
        assert!(player.start.is_none());
        assert!(player.stop.is_none());
    }
}
