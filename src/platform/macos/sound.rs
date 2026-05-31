//! macOS feedback-sound backend (spec § 8 `FeedbackSoundBackend`; § 6 sound map).
//!
//! Plays short built-in system sounds via CoreAudio's
//! `AudioServicesPlaySystemSoundID` (declared as a direct FFI to the
//! `AudioToolbox` framework — no audio assets ship with the binary, per the
//! § 8 matrix and § 6). `AudioServicesPlaySystemSoundID` is thread-safe and
//! returns immediately (the sound plays asynchronously on a system thread), so
//! playback is best-effort and non-blocking and does **not** route through the
//! main-thread proxy: a sound must never delay or fail a pipeline transition
//! (§ 6).
//!
//! Sound-ID choice (recorded inline per spec § 6, which defers the concrete IDs
//! to implementation time and explicitly permits `kSystemSoundID_UserPreferredAlert`
//! -style identifiers): v1 maps every feedback event to
//! `kSystemSoundID_UserPreferredAlert` (`0x0000_1000`), the user's selected
//! alert sound — a guaranteed built-in that needs no bundled `.aiff` and is
//! stable across macOS versions. It is played via
//! `AudioServicesPlayAlertSound` (the non-deprecated, completion-block-free
//! entry point in `objc2-audio-toolbox`; the legacy `AudioServicesPlaySystemSoundID`
//! is no longer exported by current SDK stubs). Distinct ascending/descending
//! blips per event are a later refinement; the public mapping
//! ([`system_sound_id`]) is the seam for that change and is unit-tested.

use objc2_audio_toolbox::{kSystemSoundID_UserPreferredAlert, AudioServicesPlayAlertSound};

use crate::platform::{FeedbackSoundBackend, FeedbackSoundEvent, MainThreadProxy};

/// CoreAudio `SystemSoundID` (an opaque `UInt32`).
type SystemSoundID = u32;

/// Map a [`FeedbackSoundEvent`] to the `SystemSoundID` to play (pure; the seam
/// for future per-event blips). v1 returns the user-preferred alert for all.
pub fn system_sound_id(_event: FeedbackSoundEvent) -> SystemSoundID {
    kSystemSoundID_UserPreferredAlert
}

/// macOS feedback-sound backend.
///
/// Holds a [`MainThreadProxy`] clone only for API uniformity with the other
/// main-thread backends; playback itself does not use it (AudioServices is
/// thread-safe), but keeping the field lets the constructor signature match the
/// other backends in [`super::build_backends`] and reserves the option to route
/// through the proxy later without a signature change.
pub struct MacosFeedbackSound {
    #[allow(dead_code)]
    proxy: MainThreadProxy,
}

impl MacosFeedbackSound {
    pub fn new(proxy: MainThreadProxy) -> Self {
        MacosFeedbackSound { proxy }
    }

    /// Fire the system sound for `event`. Separated from [`FeedbackSoundBackend::play`]
    /// so tests can exercise the gating/mapping without linking AudioToolbox in
    /// a headless runner.
    fn play_sound(&self, event: FeedbackSoundEvent) {
        let id = system_sound_id(event);
        // SAFETY: `AudioServicesPlayAlertSound` takes a plain `SystemSoundID`
        // (`u32`) with no preconditions beyond a valid (or well-known) id; it is
        // documented non-blocking (plays asynchronously). We pass a built-in
        // constant, so this can never play a freed custom sound.
        unsafe {
            AudioServicesPlayAlertSound(id);
        }
    }
}

impl FeedbackSoundBackend for MacosFeedbackSound {
    fn play(&self, event: FeedbackSoundEvent, beep_enabled: bool) {
        // Gate on the resolved per-recording flag (default true). The Cancel
        // path passes no event at all (§ 6), so there is nothing to suppress
        // here beyond the flag.
        if !beep_enabled {
            return;
        }
        self.play_sound(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_maps_to_a_builtin_id() {
        for ev in [
            FeedbackSoundEvent::RecordingStarted,
            FeedbackSoundEvent::RecordingStopped,
            FeedbackSoundEvent::CleanupFallback,
        ] {
            assert_eq!(system_sound_id(ev), kSystemSoundID_UserPreferredAlert);
        }
    }

    #[test]
    fn disabled_beep_plays_nothing() {
        // With beep disabled, `play` must early-return before touching CoreAudio.
        // We can't observe "no sound" directly, but we can assert it does not
        // panic and that the gate is the only branch (covered by the mapping
        // test above). A real audible check is in the manual checklist (§ 16.5).
        let (proxy, _rx) = MainThreadProxy::with_defaults();
        let be = MacosFeedbackSound::new(proxy);
        be.play(FeedbackSoundEvent::RecordingStarted, false);
    }
}
