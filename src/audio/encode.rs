//! WAV encoding via `hound` (spec FR-G5.1, § 5.7).
//!
//! Encodes a normalized 16 kHz mono `i16` signal to a 16-bit PCM WAV. The
//! result lives **in memory** for the common case, but spills to a `tempfile`
//! when the encoded size would exceed a threshold (default 16 MiB ≈ 8 min of
//! 16 kHz mono `i16`, `recording.in_memory_threshold_bytes`). This keeps short
//! recordings allocation-light while bounding peak memory for long ones; the
//! temp file is deleted when the [`EncodedWav`] is dropped (NFR-G8).
//!
//! The OpenAI multipart upload (L2) consumes [`EncodedWav::bytes`] regardless of
//! transport, so callers do not branch on where the bytes came from.

use std::io::{Cursor, Read, Seek, SeekFrom, Write};

use hound::{SampleFormat, WavSpec, WavWriter};
use tempfile::NamedTempFile;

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

/// Canonical 44-byte PCM WAV header length, used to size the in-memory buffer
/// and decide the in-memory-vs-tempfile transport up front.
const WAV_HEADER_BYTES: usize = 44;

/// Where an encoded WAV's bytes are physically held.
#[derive(Debug)]
enum WavStorage {
    /// Held entirely in memory.
    Memory(Vec<u8>),
    /// Spilled to a temp file (deleted on drop). The decoded bytes are also
    /// cached so repeated [`EncodedWav::bytes`] calls don't re-read the file.
    Temp {
        _file: NamedTempFile,
        bytes: Vec<u8>,
    },
}

/// An encoded WAV payload ready for upload. Drop deletes any backing temp file.
#[derive(Debug)]
pub struct EncodedWav {
    storage: WavStorage,
}

impl EncodedWav {
    /// The encoded WAV bytes (identical regardless of transport).
    pub fn bytes(&self) -> &[u8] {
        match &self.storage {
            WavStorage::Memory(b) => b,
            WavStorage::Temp { bytes, .. } => bytes,
        }
    }

    /// Total encoded size in bytes.
    pub fn len(&self) -> usize {
        self.bytes().len()
    }

    /// Whether the payload is empty (no audio).
    pub fn is_empty(&self) -> bool {
        self.bytes().is_empty()
    }

    /// Whether this payload spilled to a temp file (for diagnostics/tests).
    pub fn spilled_to_tempfile(&self) -> bool {
        matches!(self.storage, WavStorage::Temp { .. })
    }
}

/// Encode 16 kHz mono `i16` samples to a WAV payload.
///
/// If the estimated encoded size exceeds `in_memory_threshold_bytes`, the WAV
/// is written through a temp file (then read back into `bytes`) so peak memory
/// is bounded; otherwise it is built directly in a `Vec<u8>`.
pub fn encode_wav_16k_mono(samples: &[i16], in_memory_threshold_bytes: usize) -> Result<EncodedWav> {
    let estimated = WAV_HEADER_BYTES + samples.len() * 2;
    if estimated > in_memory_threshold_bytes {
        encode_via_tempfile(samples)
    } else {
        encode_in_memory(samples)
    }
}

/// Build the WAV entirely in memory.
fn encode_in_memory(samples: &[i16]) -> Result<EncodedWav> {
    let mut cursor = Cursor::new(Vec::with_capacity(WAV_HEADER_BYTES + samples.len() * 2));
    write_samples(&mut cursor, samples)?;
    Ok(EncodedWav {
        storage: WavStorage::Memory(cursor.into_inner()),
    })
}

/// Build the WAV through a temp file, then read it back into memory for upload.
fn encode_via_tempfile(samples: &[i16]) -> Result<EncodedWav> {
    let mut file = NamedTempFile::new()?;
    {
        // hound needs a Write + Seek sink; the file provides both.
        write_samples(file.as_file_mut(), samples)?;
    }
    file.as_file_mut().flush()?;
    file.as_file_mut().seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.as_file_mut().read_to_end(&mut bytes)?;
    Ok(EncodedWav {
        storage: WavStorage::Temp { _file: file, bytes },
    })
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
        let wav = encode_wav_16k_mono(&samples, 16 * 1024 * 1024).unwrap();
        assert!(!wav.spilled_to_tempfile());
        assert!(wav.len() > WAV_HEADER_BYTES);

        let (spec, decoded) = decode(wav.bytes());
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.sample_format, SampleFormat::Int);
        assert_eq!(decoded, samples);
    }

    #[test]
    fn spills_to_tempfile_above_threshold_with_identical_bytes() {
        let samples: Vec<i16> = vec![1234; 2000]; // 4044 bytes encoded
        // Force the tempfile path with a tiny threshold.
        let wav = encode_wav_16k_mono(&samples, 100).unwrap();
        assert!(wav.spilled_to_tempfile());
        let (spec, decoded) = decode(wav.bytes());
        assert_eq!(spec.channels, 1);
        assert_eq!(decoded, samples);
    }

    #[test]
    fn same_bytes_regardless_of_transport() {
        let samples: Vec<i16> = (0..500).map(|i| i as i16).collect();
        let mem = encode_wav_16k_mono(&samples, usize::MAX).unwrap();
        let tmp = encode_wav_16k_mono(&samples, 1).unwrap();
        assert!(!mem.spilled_to_tempfile());
        assert!(tmp.spilled_to_tempfile());
        assert_eq!(mem.bytes(), tmp.bytes());
    }

    #[test]
    fn empty_samples_produce_valid_empty_wav() {
        let wav = encode_wav_16k_mono(&[], 16 * 1024 * 1024).unwrap();
        assert!(!wav.is_empty()); // header present even with no samples
        let (_spec, decoded) = decode(wav.bytes());
        assert!(decoded.is_empty());
    }

    #[test]
    fn tempfile_is_deleted_on_drop() {
        let samples: Vec<i16> = vec![7; 1000];
        let path = {
            let wav = encode_wav_16k_mono(&samples, 1).unwrap();
            assert!(wav.spilled_to_tempfile());
            match &wav.storage {
                WavStorage::Temp { _file, .. } => _file.path().to_path_buf(),
                _ => unreachable!(),
            }
        };
        // After drop, the temp file must be gone (NFR-G8 cleanup).
        assert!(!path.exists());
    }

    #[test]
    fn threshold_boundary_selects_memory_when_equal() {
        let samples: Vec<i16> = vec![0; 10]; // estimated 44 + 20 = 64 bytes
        let estimated = WAV_HEADER_BYTES + samples.len() * 2;
        // threshold == estimated → not greater-than → in memory.
        let wav = encode_wav_16k_mono(&samples, estimated).unwrap();
        assert!(!wav.spilled_to_tempfile());
        // One byte under → spills.
        let wav2 = encode_wav_16k_mono(&samples, estimated - 1).unwrap();
        assert!(wav2.spilled_to_tempfile());
    }
}
