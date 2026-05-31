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

pub use encode::{encode_wav_16k_mono, EncodedWav};
pub use normalize::{
    is_below_min_capture, normalize_to_pcm16_16k_mono, NormalizedAudio, TARGET_SAMPLE_RATE,
};
