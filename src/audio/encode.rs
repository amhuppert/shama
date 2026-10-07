//! Encode bounded 16 kHz mono PCM captures directly to owned WAV bytes.

use std::io::{Cursor, Seek, Write};

use hound::{SampleFormat, WavSpec, WavWriter};

use crate::audio::normalize::TARGET_SAMPLE_RATE;
use crate::error::{AppError, Result};

/// The WAV spec for the locked transcription target (16 kHz mono 16-bit PCM).
fn target_spec() -> WavSpec {
    WavSpec {
        channels: 1,
        sample_rate: TARGET_SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    }
}

/// Canonical 44-byte PCM WAV header length, used to size the owned buffer.
const WAV_HEADER_BYTES: usize = 44;

/// Encode one bounded capture directly into its owned upload buffer.
pub fn encode_wav_16k_mono(samples: &[i16]) -> Result<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::with_capacity(WAV_HEADER_BYTES + samples.len() * 2));
    write_samples(&mut cursor, samples)?;
    Ok(cursor.into_inner())
}

/// Write all samples to a `Write + Seek` sink as a 16 kHz mono i16 WAV.
fn write_samples<W: Write + Seek>(sink: W, samples: &[i16]) -> Result<()> {
    let mut writer = WavWriter::new(sink, target_spec())
        .map_err(|e| AppError::Audio(format!("wav writer init: {e}")))?;
    for &s in samples {
        writer
            .write_sample(s)
            .map_err(|e| AppError::Audio(format!("wav write sample: {e}")))?;
    }
    writer
        .finalize()
        .map_err(|e| AppError::Audio(format!("wav finalize: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode a WAV byte buffer back to its samples + spec via hound.
    fn decode(bytes: &[u8]) -> (WavSpec, Vec<i16>) {
        let reader = hound::WavReader::new(Cursor::new(bytes)).unwrap();
        let spec = reader.spec();
        let samples = reader
            .into_samples::<i16>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        (spec, samples)
    }

    #[test]
    fn encodes_in_memory_for_small_buffers() {
        let samples: Vec<i16> = (0..1000).map(|i| (i % 100) as i16 - 50).collect();
        let wav = encode_wav_16k_mono(&samples).unwrap();
        assert!(wav.len() > WAV_HEADER_BYTES);

        let (spec, decoded) = decode(&wav);
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.sample_format, SampleFormat::Int);
        assert_eq!(decoded, samples);
    }

    #[test]
    fn empty_samples_produce_valid_empty_wav() {
        let wav = encode_wav_16k_mono(&[]).unwrap();
        assert!(!wav.is_empty());
        assert!(decode(&wav).1.is_empty());
    }
}
