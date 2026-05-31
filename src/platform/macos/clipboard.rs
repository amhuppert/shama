//! macOS clipboard backend (spec § 8 `ClipboardBackend`) via [`arboard`].
//!
//! `arboard::Clipboard` is `Send + Sync` on macOS but `set_text` takes
//! `&mut self`, so the handle lives behind a `Mutex`. We lazily (re)construct
//! the handle: AppKit's `NSPasteboard` is occasionally unavailable transiently
//! (`ClipboardOccupied`), so a single retry with a fresh handle keeps the
//! happy path robust without surfacing spurious errors to the pipeline.

use std::sync::Mutex;

use arboard::Clipboard;

use crate::error::{AppError, Result};
use crate::platform::ClipboardBackend;

/// macOS clipboard backend.
pub struct MacosClipboardBackend {
    /// `None` until first use or after a failure forced us to drop the handle.
    inner: Mutex<Option<Clipboard>>,
}

impl MacosClipboardBackend {
    pub fn new() -> Self {
        MacosClipboardBackend {
            inner: Mutex::new(None),
        }
    }
}

impl Default for MacosClipboardBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardBackend for MacosClipboardBackend {
    fn set_text(&self, s: &str) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AppError::Platform("clipboard mutex poisoned".into()))?;

        // First attempt with the cached (or freshly created) handle.
        if guard.is_none() {
            *guard = Some(
                Clipboard::new()
                    .map_err(|e| AppError::Platform(format!("clipboard open failed: {e}")))?,
            );
        }
        if let Some(cb) = guard.as_mut() {
            match cb.set_text(s.to_owned()) {
                Ok(()) => return Ok(()),
                Err(_) => {
                    // Drop the possibly-stale handle and retry once with a fresh one.
                    *guard = None;
                }
            }
        }

        let mut fresh = Clipboard::new()
            .map_err(|e| AppError::Platform(format!("clipboard reopen failed: {e}")))?;
        fresh
            .set_text(s.to_owned())
            .map_err(|e| AppError::Platform(format!("clipboard set_text failed: {e}")))?;
        *guard = Some(fresh);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MacosClipboardBackend>();
    }

    // Note: a live set_text round-trip requires a window-server session and
    // would flake in CI / headless runners, so it is exercised only in the
    // manual release checklist (§ 16.5), not here.
}
