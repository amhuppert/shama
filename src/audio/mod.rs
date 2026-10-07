//! Audio pipeline: [`capture`] → [`normalize`] → [`encode`].
//!
//! L1 shipped the pure, hardware-free [`normalize`] (mixdown + resample +
//! saturating `i16`) and [`encode`] (hound WAV) modules with colocated tests
//! (§ 16.4). L2 adds [`capture`]: the cpal configured-but-not-armed device
//! stream feeding a lock-free SPSC ring, with the hardware path behind the
//! [`capture::AudioCapture`] trait and the ring/overflow/negotiation logic
//! unit-tested with a fake producer (§ 5.7, § 16.4).

pub mod capture;
pub mod encode;
pub mod normalize;

/// Canonical audio metadata for the OpenAI transcription multipart `file` part.
///
/// Native capture is always normalized to WAV, but the `serve` API must preserve
/// legacy upload formats such as WebM/Opus. The canonical filename mirrors the
/// legacy TS `getMimeInfo` mapping (`recording.webm` is forwarded as
/// `audio.webm`, not forced to `audio.wav`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadFormat {
    pub filename: &'static str,
    pub mime: &'static str,
    pub extension: &'static str,
}

impl UploadFormat {
    pub const fn wav() -> Self {
        UploadFormat {
            filename: "audio.wav",
            mime: "audio/wav",
            extension: "wav",
        }
    }

    pub fn from_upload(filename: Option<&str>, content_type: Option<&str>) -> Self {
        filename
            .and_then(Self::from_filename)
            .or_else(|| content_type.and_then(Self::from_mime))
            .unwrap_or_default()
    }

    pub fn from_filename(filename: &str) -> Option<Self> {
        std::path::Path::new(filename)
            .extension()
            .and_then(|ext| ext.to_str())
            .and_then(Self::from_extension)
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "wav" | "wave" => Some(Self::wav()),
            "webm" => Some(UploadFormat {
                filename: "audio.webm",
                mime: "audio/webm",
                extension: "webm",
            }),
            "mp3" => Some(UploadFormat {
                filename: "audio.mp3",
                mime: "audio/mpeg",
                extension: "mp3",
            }),
            "ogg" => Some(UploadFormat {
                filename: "audio.ogg",
                mime: "audio/ogg",
                extension: "ogg",
            }),
            "flac" => Some(UploadFormat {
                filename: "audio.flac",
                mime: "audio/flac",
                extension: "flac",
            }),
            "m4a" => Some(UploadFormat {
                filename: "audio.m4a",
                mime: "audio/mp4",
                extension: "m4a",
            }),
            _ => None,
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        match mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "audio/wav" | "audio/wave" | "audio/x-wav" => Some(Self::wav()),
            "audio/webm" => Self::from_extension("webm"),
            "audio/mpeg" | "audio/mp3" => Self::from_extension("mp3"),
            "audio/ogg" => Self::from_extension("ogg"),
            "audio/flac" => Self::from_extension("flac"),
            "audio/mp4" | "audio/m4a" => Self::from_extension("m4a"),
            _ => None,
        }
    }
}

impl Default for UploadFormat {
    fn default() -> Self {
        Self::wav()
    }
}

/// The raw sample format of a capture buffer handed to normalization.
///
/// Type-safe over the formats `cpal` can deliver (FR-G5.1 normalizes all of
/// them to 16 kHz mono `i16`). `I24` is stored sign-extended in the low 24 bits
/// of each `i32` (cpal's `I24` layout). Borrowing avoids copying the (possibly
/// large) capture buffer before normalization.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SampleData<'a> {
    /// Signed 16-bit PCM.
    I16(&'a [i16]),
    /// 32-bit float in `[-1.0, 1.0]` (values beyond saturate, FR-G5.12).
    F32(&'a [f32]),
    /// Signed 24-bit PCM, sign-extended in the low 24 bits of each `i32`.
    I24(&'a [i32]),
}

/// An interleaved capture buffer plus its format metadata.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampleSource<'a> {
    /// Interleaved samples (frame-major: `[c0,c1,…,c0,c1,…]`).
    pub data: SampleData<'a>,
    /// Source sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count (1 = mono).
    pub channels: u16,
}

pub use encode::encode_wav_16k_mono;
pub use normalize::{
    is_below_min_capture, normalize_to_pcm16_16k_mono, NormalizedAudio, TARGET_SAMPLE_RATE,
};

#[cfg(test)]
mod tests {
    use super::UploadFormat;

    #[test]
    fn upload_format_matches_legacy_extension_map() {
        let cases = [
            ("clip.wav", "audio.wav", "audio/wav"),
            ("clip.webm", "audio.webm", "audio/webm"),
            ("clip.mp3", "audio.mp3", "audio/mpeg"),
            ("clip.ogg", "audio.ogg", "audio/ogg"),
            ("clip.flac", "audio.flac", "audio/flac"),
            ("clip.m4a", "audio.m4a", "audio/mp4"),
        ];

        for (upload, expected_name, expected_mime) in cases {
            let got = UploadFormat::from_upload(Some(upload), None);
            assert_eq!(got.filename, expected_name, "{upload}");
            assert_eq!(got.mime, expected_mime, "{upload}");
        }
    }

    #[test]
    fn upload_format_prefers_filename_and_falls_back_to_mime_then_wav() {
        let by_name = UploadFormat::from_upload(Some("clip.webm"), Some("audio/wav"));
        assert_eq!(by_name.filename, "audio.webm");
        assert_eq!(by_name.mime, "audio/webm");

        let by_mime = UploadFormat::from_upload(Some("clip"), Some("audio/ogg"));
        assert_eq!(by_mime.filename, "audio.ogg");
        assert_eq!(by_mime.mime, "audio/ogg");

        assert_eq!(
            UploadFormat::from_upload(Some("clip.bin"), None),
            UploadFormat::wav()
        );
    }
}
