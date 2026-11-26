//! Linux clipboard backend via `arboard` (X11 on the supported Linux path).

use std::sync::Mutex;

use arboard::Clipboard;

use crate::error::{AppError, Result};
use crate::platform::ClipboardBackend;

/// Lazily opened clipboard handle. Reopening once after an error handles a
/// stale X11 selection connection without losing an otherwise successful
/// transcription.
pub struct LinuxClipboardBackend {
    inner: Mutex<Option<Clipboard>>,
}

impl LinuxClipboardBackend {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }
}

impl Default for LinuxClipboardBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardBackend for LinuxClipboardBackend {
    fn set_text(&self, text: &str) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| AppError::Platform("clipboard mutex poisoned".into()))?;

        if guard.is_none() {
            *guard =
                Some(Clipboard::new().map_err(|error| {
                    AppError::Platform(format!("clipboard open failed: {error}"))
                })?);
        }

        if let Some(clipboard) = guard.as_mut() {
            if clipboard.set_text(text.to_owned()).is_ok() {
                return Ok(());
            }
        }

        // Drop a potentially stale display/selection handle and retry once.
        *guard = None;
        let mut clipboard = Clipboard::new()
            .map_err(|error| AppError::Platform(format!("clipboard reopen failed: {error}")))?;
        clipboard
            .set_text(text.to_owned())
            .map_err(|error| AppError::Platform(format!("clipboard set_text failed: {error}")))?;
        *guard = Some(clipboard);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LinuxClipboardBackend>();
    }
}
