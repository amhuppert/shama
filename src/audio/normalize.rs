//! Audio normalization (pure, hardware-free): channel mixdown → resample to
//! 16 kHz mono → saturating `i16` conversion (spec FR-G5.1, § 16.4).
//!
//! The capture layer (`audio/capture.rs`, L2) hands raw device samples to
//! [`normalize_to_pcm16_16k_mono`], which produces the exact PCM the OpenAI
//! transcription endpoint requires. This module is deliberately free of any
//! `cpal`/device dependency so it runs in CI without hardware (§ 16.4).
//!
//! ## Pipeline order (and why)
//! 1. **Mixdown** every input channel to a single mono channel by *averaging*
//!    (spec: "channel mixdown (avg)"). Averaging in the float domain avoids the
//!    clipping a naive sum would introduce for multi-channel sources.
//! 2. **Resample** the mono signal to 16 kHz with rubato's FFT synchronous
//!    resampler (high-quality, deterministic). Done in `f32`.
//! 3. **Convert to `i16` with a SATURATING clamp**, counting how many samples
//!    saturated (FR-G5.12 diagnostic via `prompt_inputs.diagnostics`). A
//!    saturating cast — not a wrapping one — guarantees a hot mic never wraps a
//!    +full-scale sample to a large-negative value.
//!
//! Converting to `i16` *after* resampling means the saturation count reflects
//! the signal actually sent to OpenAI (the resampler can ring slightly past the
//! input peak), which is the number worth surfacing for "your mic is clipping".

use rubato::{Fft, FixedSync, Resampler};

use crate::audio::SampleSource;
use crate::error::{AppError, Result};

/// The locked transcription target sample rate (FR-G5.1).
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Result of normalizing a capture buffer to 16 kHz mono `i16`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedAudio {
    /// Mono 16 kHz signed-16-bit PCM samples.
    pub samples: Vec<i16>,
    /// How many samples saturated during the final `i16` clamp (FR-G5.12).
    pub saturated_samples: usize,
    /// Duration of the normalized audio in whole milliseconds.
    pub duration_ms: u64,
}

impl NormalizedAudio {
    /// Diagnostic string for `prompt_inputs.diagnostics` when clipping occurred,
    /// else `None` (§ 16.4: "saturation event count surfaces in diagnostics").
    pub fn saturation_diagnostic(&self) -> Option<String> {
        (self.saturated_samples > 0).then(|| {
            format!(
                "audio clipped: {} sample(s) saturated to i16 range during normalization",
                self.saturated_samples
            )
        })
    }
}

/// Normalize an interleaved capture buffer to 16 kHz mono `i16` PCM.
///
/// `source` describes the sample format, source sample rate, and channel count.
/// Returns [`AppError::Audio`] only on an internal resampler construction error
/// (invalid sample rates); an empty input returns empty output (the actor, not
/// this function, applies the sub-300 ms discard rule, FR-G5.9 — see
/// [`is_below_min_capture`]).
pub fn normalize_to_pcm16_16k_mono(source: SampleSource<'_>) -> Result<NormalizedAudio> {
    let channels = source.channels.max(1) as usize;
    let src_rate = source.sample_rate;

    // 1) Mixdown to mono f32 by averaging channels.
    let mono = mixdown_to_mono_f32(&source, channels);

    if mono.is_empty() {
        return Ok(NormalizedAudio {
            samples: Vec::new(),
            saturated_samples: 0,
            duration_ms: 0,
        });
    }

    // 2) Resample mono f32 → 16 kHz (skip if already at target rate).
    let resampled: Vec<f32> = if src_rate == TARGET_SAMPLE_RATE {
        mono
    } else {
        resample_mono(&mono, src_rate, TARGET_SAMPLE_RATE)?
    };

    // 3) Saturating f32 → i16 with a saturation count.
    let mut saturated_samples = 0usize;
    let samples: Vec<i16> = resampled
        .iter()
        .map(|&s| {
            let (v, sat) = f32_to_i16_saturating(s);
            if sat {
                saturated_samples += 1;
            }
            v
        })
        .collect();

    let duration_ms = (samples.len() as u64 * 1000) / TARGET_SAMPLE_RATE as u64;
    Ok(NormalizedAudio {
        samples,
        saturated_samples,
        duration_ms,
    })
}

/// Whether a normalized clip is below the sub-recording discard floor
/// (FR-G5.9, default 300 ms). The actor uses this to discard accidental taps
/// without writing a session row.
pub fn is_below_min_capture(duration_ms: u64, min_capture_ms: u64) -> bool {
    duration_ms < min_capture_ms
}

/// Average all channels of an interleaved buffer into a mono `f32` signal in
/// `[-1.0, 1.0]` (within rounding). Each format is normalized to `f32` first so
/// the averaging is uniform regardless of source bit depth.
fn mixdown_to_mono_f32(source: &SampleSource<'_>, channels: usize) -> Vec<f32> {
    match *source {
        SampleSource {
            data: SampleData::I16(samples),
            ..
        } => mix_frames(samples, channels, |s| s as f32 / 32768.0),
        SampleSource {
            data: SampleData::F32(samples),
            ..
        } => mix_frames(samples, channels, |s| s),
        SampleSource {
            data: SampleData::I24(samples),
            ..
        } => mix_frames(samples, channels, |s| {
            // i24 stored in the low 24 bits of an i32; full-scale is 2^23.
            s as f32 / 8_388_608.0
        }),
    }
}

/// Average interleaved frames to mono using a per-sample `to_f32` converter.
fn mix_frames<T: Copy>(samples: &[T], channels: usize, to_f32: impl Fn(T) -> f32) -> Vec<f32> {
    if channels <= 1 {
        return samples.iter().map(|&s| to_f32(s)).collect();
    }
    let frames = samples.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    let inv = 1.0 / channels as f32;
    for frame in 0..frames {
        let base = frame * channels;
        let mut acc = 0.0f32;
        for ch in 0..channels {
            acc += to_f32(samples[base + ch]);
        }
        mono.push(acc * inv);
    }
    mono
}

/// Saturating cast of an `f32` audio sample to `i16`, returning whether the
/// sample's magnitude exceeded the representable range (i.e. clipped).
///
/// The float full-scale `[-1.0, 1.0]` is mapped with a **symmetric** scale of
/// `32767`, so `1.0 → 32767` and `-1.0 → -32767`. A sample is reported as
/// saturated only when its magnitude is genuinely `> 1.0` — this makes the
/// saturation count a faithful "your mic is clipping" signal (§ 16.4) rather
/// than firing on values that merely round to the rail. The most-negative code
/// `-32768` is intentionally unused (the standard symmetric convention).
fn f32_to_i16_saturating(s: f32) -> (i16, bool) {
    const SCALE: f32 = 32_767.0;
    let scaled = (s * SCALE).round();
    if scaled > SCALE {
        (i16::MAX, true)
    } else if scaled < -SCALE {
        (i16::MIN + 1, true) // −32767, the symmetric negative rail
    } else {
        (scaled as i16, false)
    }
}

/// Resample a mono `f32` signal from `src_rate` to `dst_rate` using rubato's
/// FFT synchronous resampler. Uses `process_all_into_buffer` so the whole clip
/// is handled in one call with the resampler's intrinsic delay trimmed off.
fn resample_mono(mono: &[f32], src_rate: u32, dst_rate: u32) -> Result<Vec<f32>> {
    use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;

    let chunk_size = 1024usize;
    let mut resampler = Fft::<f32>::new(
        src_rate as usize,
        dst_rate as usize,
        chunk_size,
        2,
        1, // mono
        FixedSync::Input,
    )
    .map_err(|e| AppError::Audio(format!("resampler construction failed: {e}")))?;

    let input_len = mono.len();
    let input_data: Vec<Vec<f32>> = vec![mono.to_vec()];
    let input = SequentialSliceOfVecs::new(&input_data, 1, input_len)
        .map_err(|e| AppError::Audio(format!("resampler input adapter: {e}")))?;

    let output_len = resampler.process_all_needed_output_len(input_len);
    let mut output_data: Vec<Vec<f32>> = vec![vec![0.0f32; output_len]; 1];
    let mut output = SequentialSliceOfVecs::new_mut(&mut output_data, 1, output_len)
        .map_err(|e| AppError::Audio(format!("resampler output adapter: {e}")))?;

    let (_in_frames, out_frames) = resampler
        .process_all_into_buffer(&input, &mut output, input_len, None)
        .map_err(|e| AppError::Audio(format!("resample failed: {e}")))?;

    let mut out = std::mem::take(&mut output_data[0]);
    out.truncate(out_frames);
    Ok(out)
}

// Re-export the input data enum at module scope for ergonomic matching above.
use crate::audio::SampleData;

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    /// Generate `secs` seconds of a mono sine at `freq` Hz, sample rate `sr`.
    fn sine_mono_f32(freq: f32, sr: u32, secs: f32) -> Vec<f32> {
        let n = (sr as f32 * secs) as usize;
        (0..n)
            .map(|i| (2.0 * PI * freq * i as f32 / sr as f32).sin() * 0.5)
            .collect()
    }

    /// Interleave a mono signal into `channels` identical channels.
    fn interleave(mono: &[f32], channels: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(mono.len() * channels);
        for &s in mono {
            for _ in 0..channels {
                out.push(s);
            }
        }
        out
    }

    /// Find the dominant frequency bin of a real signal via rustfft.
    fn dominant_freq(samples: &[i16], sr: u32) -> f32 {
        use rustfft::{num_complex::Complex, FftPlanner};
        let n = samples.len().next_power_of_two();
        let mut buf: Vec<Complex<f32>> = samples
            .iter()
            .map(|&s| Complex::new(s as f32 / 32768.0, 0.0))
            .chain(std::iter::repeat(Complex::new(0.0, 0.0)))
            .take(n)
            .collect();
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(n);
        fft.process(&mut buf);
        // Inspect the first half (real spectrum); skip DC bin 0.
        let mut max_mag = 0.0f32;
        let mut max_bin = 0usize;
        for (bin, c) in buf.iter().enumerate().take(n / 2).skip(1) {
            let mag = c.norm();
            if mag > max_mag {
                max_mag = mag;
                max_bin = bin;
            }
        }
        max_bin as f32 * sr as f32 / n as f32
    }

    #[test]
    fn resamples_48k_stereo_to_16k_mono_preserving_frequency() {
        // §16.4: 48 kHz stereo i16-equivalent → 16 kHz mono, FFT freq assertion.
        let freq = 1000.0;
        let src_rate = 48_000;
        let mono = sine_mono_f32(freq, src_rate, 0.5);
        let stereo = interleave(&mono, 2);
        let source = SampleSource {
            data: SampleData::F32(&stereo),
            sample_rate: src_rate,
            channels: 2,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();

        // Output rate is 16k; length ≈ input_frames * 16/48.
        let in_frames = mono.len();
        let expected = in_frames / 3;
        assert!(
            (out.samples.len() as i64 - expected as i64).abs() < 50,
            "len {} vs expected ~{}",
            out.samples.len(),
            expected
        );

        // The dominant frequency must still be ~1000 Hz after resampling.
        let detected = dominant_freq(&out.samples, TARGET_SAMPLE_RATE);
        assert!(
            (detected - freq).abs() < 30.0,
            "detected {detected} Hz, expected {freq} Hz"
        );
        // A clean 0.5-amplitude sine must not saturate.
        assert_eq!(out.saturated_samples, 0);
    }

    #[test]
    fn f32_above_unity_saturates_without_wraparound() {
        // §16.4: f32 magnitudes > 1.0 → saturating clamp, no wraparound.
        // Already at 16k so no resampling perturbs the peak count.
        let data: Vec<f32> = vec![2.0, -2.0, 1.5, -1.5, 0.0, 0.25];
        let source = SampleSource {
            data: SampleData::F32(&data),
            sample_rate: 16_000,
            channels: 1,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        // Four out-of-range samples saturate; the two in-range do not.
        assert_eq!(out.saturated_samples, 4);
        // Saturated values clamp to the symmetric rails, NOT wrap to the
        // opposite sign (the negative rail is −32767, not i16::MIN).
        assert_eq!(out.samples[0], i16::MAX);
        assert_eq!(out.samples[1], i16::MIN + 1);
        assert_eq!(out.samples[2], i16::MAX);
        assert_eq!(out.samples[3], i16::MIN + 1);
        // Positive saturation must never wrap to a negative value.
        assert!(out.samples[0] > 0 && out.samples[2] > 0);
        assert_eq!(out.samples[4], 0);
        assert!(out.saturation_diagnostic().is_some());
    }

    #[test]
    fn full_scale_signal_does_not_falsely_saturate() {
        // A signal at/just-below float full-scale must map to the rails without
        // being counted as clipping (only |s| > 1.0 counts, § 16.4).
        let data: Vec<f32> = vec![0.999_99, -1.0, 1.0];
        let source = SampleSource {
            data: SampleData::F32(&data),
            sample_rate: 16_000,
            channels: 1,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        // ±1.0 map to the symmetric rails ±32767, not beyond.
        assert_eq!(out.samples[1], i16::MIN + 1); // −32767
        assert_eq!(out.samples[2], i16::MAX); // +32767
                                              // None counted as a saturation (none exceeded |1.0|).
        assert_eq!(out.saturated_samples, 0);
        assert!(out.saturation_diagnostic().is_none());
    }

    #[test]
    fn mixdown_51_to_mono_averages_channels() {
        // §16.4: 5.1 (6-channel) mixdown to mono. Put a known per-channel set
        // so the average is predictable; keep at 16k to avoid resampler drift.
        // Frame of 6 channels: values 0.6,0.0,0.0,0.0,0.0,0.0 → avg 0.1.
        let frame = [0.6f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let data: Vec<f32> = frame.iter().copied().cycle().take(6 * 100).collect();
        let source = SampleSource {
            data: SampleData::F32(&data),
            sample_rate: 16_000,
            channels: 6,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        assert_eq!(out.samples.len(), 100);
        // 0.1 * 32768 ≈ 3277.
        let expected = (0.1f32 * 32768.0).round() as i16;
        assert!(
            out.samples.iter().all(|&s| (s - expected).abs() <= 1),
            "first few: {:?}",
            &out.samples[..5]
        );
    }

    #[test]
    fn i16_input_is_mixed_and_passes_through_at_target_rate() {
        let data: Vec<i16> = vec![10_000, 10_000, -10_000, -10_000];
        let source = SampleSource {
            data: SampleData::I16(&data),
            sample_rate: 16_000,
            channels: 2,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        // Two stereo frames → two mono samples (channel pairs are identical).
        assert_eq!(out.samples.len(), 2);
        assert!((out.samples[0] - 10_000).abs() <= 2);
        assert!((out.samples[1] + 10_000).abs() <= 2);
        assert_eq!(out.saturated_samples, 0);
    }

    #[test]
    fn i24_input_scales_by_full_scale_2pow23() {
        // i24 full-scale positive (2^23 - 1) maps to ~i16::MAX.
        let data: Vec<i32> = vec![8_388_607, -8_388_608];
        let source = SampleSource {
            data: SampleData::I24(&data),
            sample_rate: 16_000,
            channels: 1,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        assert!(out.samples[0] >= i16::MAX - 1);
        // i24 −full-scale (−1.0) maps to the symmetric negative rail −32767.
        assert_eq!(out.samples[1], i16::MIN + 1);
    }

    #[test]
    fn empty_buffer_yields_empty_output() {
        // §16.4 pathological: empty buffer.
        let data: Vec<f32> = vec![];
        let source = SampleSource {
            data: SampleData::F32(&data),
            sample_rate: 48_000,
            channels: 2,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        assert!(out.samples.is_empty());
        assert_eq!(out.duration_ms, 0);
        assert_eq!(out.saturated_samples, 0);
    }

    #[test]
    fn sub_300ms_buffer_is_flagged_for_discard() {
        // §16.4 pathological: sub-300 ms buffer → discard semantics.
        // 100 ms of 16k mono = 1600 samples.
        let mono = sine_mono_f32(440.0, 16_000, 0.1);
        let source = SampleSource {
            data: SampleData::F32(&mono),
            sample_rate: 16_000,
            channels: 1,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        assert!(out.duration_ms < 300);
        assert!(is_below_min_capture(out.duration_ms, 300));

        // A 500 ms clip is above the floor.
        let long = sine_mono_f32(440.0, 16_000, 0.5);
        let src2 = SampleSource {
            data: SampleData::F32(&long),
            sample_rate: 16_000,
            channels: 1,
        };
        let out2 = normalize_to_pcm16_16k_mono(src2).unwrap();
        assert!(!is_below_min_capture(out2.duration_ms, 300));
    }

    #[test]
    fn short_clip_that_resamples_does_not_panic_and_keeps_length_ratio() {
        // A clip far shorter than one resampler chunk (1024) still resamples
        // cleanly through process_all_into_buffer's partial/zero-pump paths.
        // 600 frames @ 48k → ~200 frames @ 16k.
        let mono = sine_mono_f32(1000.0, 48_000, 600.0 / 48_000.0);
        assert_eq!(mono.len(), 600);
        let source = SampleSource {
            data: SampleData::F32(&mono),
            sample_rate: 48_000,
            channels: 1,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        // Output length tracks the 1/3 ratio within the resampler's slack.
        assert!(
            (out.samples.len() as i64 - 200).abs() < 40,
            "got {} samples",
            out.samples.len()
        );
    }

    #[test]
    fn duration_ms_matches_sample_count_at_16k() {
        let mono = sine_mono_f32(440.0, 16_000, 1.0); // exactly 16000 samples
        let source = SampleSource {
            data: SampleData::F32(&mono),
            sample_rate: 16_000,
            channels: 1,
        };
        let out = normalize_to_pcm16_16k_mono(source).unwrap();
        assert_eq!(out.samples.len(), 16_000);
        assert_eq!(out.duration_ms, 1000);
    }
}
