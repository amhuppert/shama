//! Audio capture: a `cpal` configured-but-not-armed input stream feeding a
//! lock-free SPSC ring (spec § 5.7, FR-G5.1, § 16.4).
//!
//! ## What is testable here vs. what is hardware-gated
//!
//! The real `cpal` device path cannot run in CI (no microphone), so per
//! `ARCHITECTURE.md`/the L2 brief it is hidden behind the [`AudioCapture`]
//! trait. Everything that is *pure* — the SPSC [`AudioRing`] and its **overflow
//! policy**, plus the device/format [`negotiate`]/[`fallback_config`] selection
//! — is implemented here and unit-tested with a fake producer. The live macOS /
//! default impl ([`CpalCapture`]) is `cfg`-gated and compiles everywhere `cpal`
//! does; tests substitute [`tests::FakeCapture`].
//!
//! ## Real-time-safety of the capture callback (spec § 5.7)
//!
//! The `cpal` data callback only converts each native sample to `f32` (a
//! register-level cast) and calls [`RingProducer::push`], which writes into a
//! preallocated buffer with two atomic indices. There is **no allocation, no
//! lock, and no logging** on that path. On a full ring the producer sets an
//! atomic overflow flag and drops the *whole* incoming block (it never writes a
//! partial/wrapped frame, so neither oldest nor newest audio is silently
//! corrupted); the consumer observes [`RingConsumer::overflowed`] and stops the
//! recording with an `audio_buffer_overflow` diagnostic (spec § 5.7 overflow
//! policy — the actor performs the stop/notify, this layer surfaces the signal).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::audio::{SampleData, SampleSource};
use crate::error::Result;

/// Ring sizing target: ~5 s of audio (spec § 5.7) at the configured device
/// rate, used to derive the sample capacity from a negotiated [`CaptureFormat`].
pub const RING_SECONDS: usize = 5;

/// The negotiated capture format (what the device stream actually delivers).
///
/// The ring stores interleaved `f32` regardless of the device's native sample
/// type (the callback casts on the way in), so only the rate + channel count
/// are needed downstream to build a [`SampleSource`] for `normalize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CaptureFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl CaptureFormat {
    /// Number of `f32` samples that hold ~[`RING_SECONDS`] of interleaved audio
    /// at this format (minimum 1 to keep the ring non-degenerate).
    pub fn ring_capacity(self) -> usize {
        ((self.sample_rate as usize) * (self.channels.max(1) as usize) * RING_SECONDS).max(1)
    }
}

// ---------------------------------------------------------------------------
// Lock-free SPSC ring (single producer = audio callback, single consumer =
// drain task). Indices are monotonically increasing `usize`s reduced modulo
// capacity on access; a `usize` write/read is atomic on supported targets.
// ---------------------------------------------------------------------------

struct RingShared {
    buf: Box<[std::cell::UnsafeCell<f32>]>,
    capacity: usize,
    /// Total samples written by the producer (monotonic).
    head: AtomicUsize,
    /// Total samples read by the consumer (monotonic).
    tail: AtomicUsize,
    /// Set once if the producer ever found insufficient room (spec § 5.7).
    overflow: AtomicBool,
    stream_failed: AtomicBool,
}

// SAFETY: access is disciplined as SPSC — only the producer writes `buf`
// slots in `[tail, head)`-complement and advances `head`; only the consumer
// reads slots in `[tail, head)` and advances `tail`. The atomics order the
// slot writes/reads across the two threads (Release on head, Acquire on read).
unsafe impl Sync for RingShared {}
unsafe impl Send for RingShared {}

/// Build a producer/consumer pair over a ring of `capacity` `f32` samples.
fn ring(capacity: usize) -> (RingProducer, RingConsumer) {
    let capacity = capacity.max(1);
    let buf = (0..capacity)
        .map(|_| std::cell::UnsafeCell::new(0.0f32))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let shared = Arc::new(RingShared {
        buf,
        capacity,
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
        overflow: AtomicBool::new(false),
        stream_failed: AtomicBool::new(false),
    });
    (
        RingProducer {
            shared: shared.clone(),
        },
        RingConsumer { shared },
    )
}

/// Producer half — owned by the (RT-safe) capture callback.
pub struct RingProducer {
    shared: Arc<RingShared>,
}

impl RingProducer {
    /// Latch callback failure without allocating or locking on the audio thread.
    pub fn fail_stream(&self) {
        self.shared.stream_failed.store(true, Ordering::Release);
    }

    /// Push an interleaved block. RT-safe: no allocation, no locking. Returns
    /// `true` if the whole block was written; on insufficient free space it
    /// writes **nothing**, sets the overflow flag, and returns `false` (spec
    /// § 5.7: never silently drop oldest/newest — signal and stop instead).
    pub fn push(&self, samples: &[f32]) -> bool {
        let s = &*self.shared;
        let head = s.head.load(Ordering::Relaxed);
        let tail = s.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        let free = s.capacity - used;
        if samples.len() > free {
            s.overflow.store(true, Ordering::Release);
            return false;
        }
        for (i, &v) in samples.iter().enumerate() {
            let idx = (head.wrapping_add(i)) % s.capacity;
            // SAFETY: this slot is in the free region the consumer is not reading.
            unsafe {
                *s.buf[idx].get() = v;
            }
        }
        s.head
            .store(head.wrapping_add(samples.len()), Ordering::Release);
        true
    }
}

/// Consumer half — owned by the drain task.
pub struct RingConsumer {
    shared: Arc<RingShared>,
}

impl RingConsumer {
    pub fn stream_failed(&self) -> bool {
        self.shared.stream_failed.load(Ordering::Acquire)
    }

    /// Drain all currently-available samples into `out` (appended). Returns the
    /// number of samples moved.
    pub fn drain_into(&self, out: &mut Vec<f32>) -> usize {
        let s = &*self.shared;
        let head = s.head.load(Ordering::Acquire);
        let tail = s.tail.load(Ordering::Relaxed);
        let avail = head.wrapping_sub(tail);
        out.reserve(avail);
        for i in 0..avail {
            let idx = (tail.wrapping_add(i)) % s.capacity;
            // SAFETY: slot is in the committed [tail, head) region.
            out.push(unsafe { *s.buf[idx].get() });
        }
        s.tail.store(tail.wrapping_add(avail), Ordering::Release);
        avail
    }

    /// Whether the producer has signaled an overflow (spec § 5.7). Sticky once
    /// set; the consumer reads it after each drain to decide whether to abort.
    pub fn overflowed(&self) -> bool {
        self.shared.overflow.load(Ordering::Acquire)
    }

    /// Currently-buffered sample count (for diagnostics/tests).
    pub fn len(&self) -> usize {
        let s = &*self.shared;
        s.head
            .load(Ordering::Acquire)
            .wrapping_sub(s.tail.load(Ordering::Relaxed))
    }

    /// Whether the ring is currently empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The ring capacity in samples.
    pub fn capacity(&self) -> usize {
        self.shared.capacity
    }
}

/// A configured-but-not-armed capture session: the negotiated format, the
/// drain-side ring consumer, and an opaque arm/stop control. The stream is
/// **not** playing until [`CaptureSession::arm`] is called (spec § 5.7: don't
/// call `stream.play()` until armed) so hotkey→capture latency is minimal.
pub struct CaptureSession {
    pub format: CaptureFormat,
    pub consumer: RingConsumer,
    control: Box<dyn StreamControl>,
}

impl std::fmt::Debug for CaptureSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureSession")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl CaptureSession {
    /// Start delivering audio into the ring (calls `stream.play()`).
    pub fn arm(&mut self) -> Result<()> {
        self.control.play()
    }

    /// Stop delivering audio (pause/drop the stream).
    pub fn stop(&mut self) -> Result<()> {
        self.control.pause()
    }

    /// Build a [`SampleSource`] borrowing `samples` at this session's format,
    /// ready for `normalize_to_pcm16_16k_mono` (the ring stores `f32`).
    pub fn sample_source<'a>(&self, samples: &'a [f32]) -> SampleSource<'a> {
        SampleSource {
            data: SampleData::F32(samples),
            sample_rate: self.format.sample_rate,
            channels: self.format.channels,
        }
    }
}

/// Arm/disarm control over the underlying (possibly `!Send`) stream. Boxed so
/// the cpal `Stream` (held by the concrete impl) never crosses the trait
/// boundary by value.
trait StreamControl: Send {
    fn play(&mut self) -> Result<()>;
    fn pause(&mut self) -> Result<()>;
}

/// The DI seam for opening a capture session. The actor holds an
/// `Arc<dyn AudioCapture>`; the live impl is [`CpalCapture`], tests use a fake.
pub trait AudioCapture: Send + Sync {
    /// Build a configured-but-not-armed session on the default input device,
    /// negotiating the device-native format with a 16 kHz/mono/i16 fallback
    /// (spec § 5.7 fallback path). The returned session must not be capturing
    /// until [`CaptureSession::arm`] is called.
    fn open(&self) -> Result<CaptureSession>;
}

// ---------------------------------------------------------------------------
// Device/format negotiation (pure; testable without hardware).
// ---------------------------------------------------------------------------

/// The locked OpenAI-friendly fallback target (spec § 5.7): 16 kHz mono i16.
pub const FALLBACK_SAMPLE_RATE: u32 = 16_000;
pub const FALLBACK_CHANNELS: u16 = 1;

/// A device-supported config range, mirrored from `cpal` so negotiation is
/// testable without constructing real `cpal` types.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SupportedRange {
    pub channels: u16,
    pub min_rate: u32,
    pub max_rate: u32,
}

impl SupportedRange {
    /// Whether this range can supply exactly `rate` Hz at `channels` channels.
    fn supports(&self, rate: u32, channels: u16) -> bool {
        self.channels == channels && self.min_rate <= rate && rate <= self.max_rate
    }
}

/// Pick the capture format to *try first*: the device-native rate/channels
/// (spec § 5.7 — `normalize` handles any rate/channel count, so native is
/// preferred to avoid driver-side resampling). Returns the native format.
pub fn negotiate(native_rate: u32, native_channels: u16) -> CaptureFormat {
    CaptureFormat {
        sample_rate: native_rate.max(1),
        channels: native_channels.max(1),
    }
}

/// Whether the device can honor the 16 kHz/mono fallback request (spec § 5.7).
/// If `false`, recording must fail with "audio device incompatible" and write
/// no session row — the actor enforces that; this is the predicate it uses.
pub fn fallback_supported(ranges: &[SupportedRange]) -> bool {
    ranges
        .iter()
        .any(|r| r.supports(FALLBACK_SAMPLE_RATE, FALLBACK_CHANNELS))
}

/// The fallback format if supported (spec § 5.7).
pub fn fallback_config(ranges: &[SupportedRange]) -> Option<CaptureFormat> {
    fallback_supported(ranges).then_some(CaptureFormat {
        sample_rate: FALLBACK_SAMPLE_RATE,
        channels: FALLBACK_CHANNELS,
    })
}

// ---------------------------------------------------------------------------
// Live cpal capture (cfg-gated; compiles where cpal does, exercised manually).
// ---------------------------------------------------------------------------

/// The production [`AudioCapture`] backed by `cpal`'s default host + default
/// input device. Builds a configured-but-not-armed stream feeding the ring.
///
/// This is `#[cfg(not(test))]`-free but hardware-gated in practice: its
/// `open()` talks to a real device, so it is covered by the manual checklist
/// (spec § 16.4 "CI does not exercise the cpal device path"), while the ring +
/// negotiation logic it relies on are unit-tested above.
#[derive(Debug, Default)]
pub struct CpalCapture;

// The concrete cpal stream impl. cpal is always a dependency (Cargo.toml), so
// this compiles on every platform cpal supports; it is only *run* on hardware.
mod cpal_impl {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{Sample, SampleFormat};

    /// Holds the live `cpal::Stream`. `cpal::Stream` is `!Sync` (and `!Send` on
    /// some hosts), so it is owned here and only its play/pause cross the
    /// `StreamControl` boundary, on the thread that built it.
    struct CpalStreamControl {
        stream: cpal::Stream,
    }
    // SAFETY: the actor drives arm()/stop() from a single owning task; we never
    // share `&CpalStreamControl` across threads. This unsafe-Send mirror lets
    // the boxed control move into the single-owner `CaptureSession`. On macOS
    // CoreAudio the stream's callback runs on its own RT thread regardless.
    unsafe impl Send for CpalStreamControl {}

    impl StreamControl for CpalStreamControl {
        fn play(&mut self) -> Result<()> {
            self.stream.play().map_err(|e| {
                crate::error::AppError::Capture(crate::error::CaptureFailure::Unavailable(
                    e.to_string(),
                ))
            })
        }
        fn pause(&mut self) -> Result<()> {
            self.stream
                .pause()
                .map_err(|e| crate::error::AppError::Audio(format!("stream pause: {e}")))
        }
    }

    impl AudioCapture for CpalCapture {
        fn open(&self) -> Result<CaptureSession> {
            let host = cpal::default_host();
            let device = host.default_input_device().ok_or_else(|| {
                crate::error::AppError::Capture(crate::error::CaptureFailure::Unavailable(
                    "no default input device".into(),
                ))
            })?;
            let default_cfg = device.default_input_config().map_err(|e| {
                crate::error::AppError::Capture(crate::error::CaptureFailure::Unavailable(
                    e.to_string(),
                ))
            })?;

            // cpal 0.17: `SampleRate`/`ChannelCount` are plain u32/u16 aliases.
            let native = negotiate(default_cfg.sample_rate(), default_cfg.channels());
            let (producer, consumer) = ring(native.ring_capacity());

            // Try the native format first; on stream-build failure, fall back to
            // 16 kHz/mono if the device advertises support (spec § 5.7).
            match build_stream(&device, &default_cfg, producer) {
                Ok(control) => Ok(CaptureSession {
                    format: native,
                    consumer,
                    control: Box::new(control),
                }),
                Err(native_err) => {
                    let ranges = collect_ranges(&device);
                    let Some(fb) = fallback_config(&ranges) else {
                        return Err(crate::error::CaptureFailure::Incompatible(format!(
                            "native build failed: {native_err}; no 16 kHz/mono fallback"
                        ))
                        .into());
                    };
                    // Rebuild the ring for the fallback format and a fresh producer.
                    let (fb_producer, fb_consumer) = ring(fb.ring_capacity());
                    let fb_cfg = device
                        .supported_input_configs()
                        .map_err(|e| crate::error::AppError::Audio(format!("configs: {e}")))?
                        .find(|r| {
                            r.channels() == FALLBACK_CHANNELS
                                && r.min_sample_rate() <= FALLBACK_SAMPLE_RATE
                                && FALLBACK_SAMPLE_RATE <= r.max_sample_rate()
                        })
                        .map(|r| r.with_sample_rate(FALLBACK_SAMPLE_RATE))
                        .ok_or_else(|| {
                            crate::error::AppError::Capture(
                                crate::error::CaptureFailure::Incompatible(
                                    "no fallback format".into(),
                                ),
                            )
                        })?;
                    let control = build_stream(&device, &fb_cfg, fb_producer)?;
                    Ok(CaptureSession {
                        format: fb,
                        consumer: fb_consumer,
                        control: Box::new(control),
                    })
                }
            }
        }
    }

    /// Collect the device's supported input ranges into our mirror type.
    fn collect_ranges(device: &cpal::Device) -> Vec<SupportedRange> {
        device
            .supported_input_configs()
            .map(|it| {
                it.map(|r| SupportedRange {
                    channels: r.channels(),
                    min_rate: r.min_sample_rate(),
                    max_rate: r.max_sample_rate(),
                })
                .collect()
            })
            .unwrap_or_default()
    }

    /// Build a (not-yet-playing) input stream that casts each native sample to
    /// `f32` and pushes it into the ring. The callback is RT-safe (cast + a
    /// preallocated-buffer push; no alloc/lock/log).
    fn build_stream(
        device: &cpal::Device,
        cfg: &cpal::SupportedStreamConfig,
        producer: RingProducer,
    ) -> Result<CpalStreamControl> {
        let stream_cfg: cpal::StreamConfig = cfg.config();
        let error_signal = producer.shared.clone();
        let err_fn = move |_e| error_signal.stream_failed.store(true, Ordering::Release);
        let sample_format = cfg.sample_format();

        // One arm per cpal sample type → push f32. `Sample::to_float_sample`
        // (via dasp_sample) gives the canonical normalized f32.
        macro_rules! make {
            ($t:ty) => {{
                let p = producer;
                device
                    .build_input_stream(
                        &stream_cfg,
                        move |data: &[$t], _: &cpal::InputCallbackInfo| {
                            // Cast each sample to f32 in place via a small stack
                            // scratch to keep one push call (still no heap alloc).
                            // For RT-safety we push in bounded chunks.
                            const CHUNK: usize = 1024;
                            let mut scratch = [0.0f32; CHUNK];
                            let mut i = 0;
                            while i < data.len() {
                                let n = (data.len() - i).min(CHUNK);
                                for k in 0..n {
                                    scratch[k] = data[i + k].to_float_sample().to_sample::<f32>();
                                }
                                if !p.push(&scratch[..n]) {
                                    break; // overflow flagged; consumer will stop
                                }
                                i += n;
                            }
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| {
                        crate::error::AppError::Audio(format!("build input stream: {e}"))
                    })?
            }};
        }

        let stream = match sample_format {
            SampleFormat::I8 => make!(i8),
            SampleFormat::I16 => make!(i16),
            SampleFormat::I24 => make!(cpal::I24),
            SampleFormat::I32 => make!(i32),
            SampleFormat::I64 => make!(i64),
            SampleFormat::U8 => make!(u8),
            SampleFormat::U16 => make!(u16),
            SampleFormat::U24 => make!(cpal::U24),
            SampleFormat::U32 => make!(u32),
            SampleFormat::U64 => make!(u64),
            SampleFormat::F32 => make!(f32),
            SampleFormat::F64 => make!(f64),
            other => {
                return Err(crate::error::AppError::Audio(format!(
                    "unsupported sample format {other:?}"
                )))
            }
        };
        Ok(CpalStreamControl { stream })
    }
}

// ---------------------------------------------------------------------------
// Test seam: a fake AudioCapture that delivers scripted samples without a
// device. Lives outside `mod tests` (but `#[cfg(test)]`) so cross-module actor
// tests can inject it — `CaptureSession`'s `control` field and the `ring`/
// `StreamControl` constructors are private to this module, so a fake session
// can only be built here. Exercising the live cpal path still needs hardware.
// ---------------------------------------------------------------------------
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::Mutex;

    /// A fake stream control that records play/pause and, when "played", pushes
    /// the scripted block into the ring (stands in for the cpal callback thread).
    pub(crate) struct FakeControl {
        pub(crate) producer: Arc<Mutex<Option<RingProducer>>>,
        pub(crate) scripted: Vec<f32>,
        pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
    }
    impl StreamControl for FakeControl {
        fn play(&mut self) -> Result<()> {
            self.events.lock().unwrap().push("play");
            if let Some(p) = &*self.producer.lock().unwrap() {
                p.push(&self.scripted);
            }
            Ok(())
        }
        fn pause(&mut self) -> Result<()> {
            self.events.lock().unwrap().push("pause");
            *self.producer.lock().unwrap() = None; // stop delivering
            Ok(())
        }
    }

    /// A fake [`AudioCapture`] handing back a session backed by [`FakeControl`].
    /// `open()` optionally fails (to exercise the actor's open-Err notify path).
    pub(crate) struct FakeCapture {
        pub(crate) format: CaptureFormat,
        pub(crate) scripted: Vec<f32>,
        pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
        pub(crate) open_error: Option<String>,
        pub(crate) fail_after_samples: bool,
        producer: Arc<Mutex<Option<RingProducer>>>,
        pub(crate) opens: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl FakeCapture {
        pub fn push(&self, samples: &[f32]) {
            assert!(self
                .producer
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .push(samples));
        }
        /// A capture that delivers `scripted` f32 samples at `format` on arm.
        pub(crate) fn delivering(format: CaptureFormat, scripted: Vec<f32>) -> Self {
            FakeCapture {
                format,
                scripted,
                events: Arc::new(Mutex::new(Vec::new())),
                open_error: None,
                fail_after_samples: false,
                producer: Arc::new(Mutex::new(None)),
                opens: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }
        /// A capture whose `open()` fails (denied/absent mic → actor notify path).
        pub(crate) fn failing_open(message: &str) -> Self {
            FakeCapture {
                format: CaptureFormat {
                    sample_rate: FALLBACK_SAMPLE_RATE,
                    channels: FALLBACK_CHANNELS,
                },
                scripted: Vec::new(),
                events: Arc::new(Mutex::new(Vec::new())),
                open_error: Some(message.to_string()),
                fail_after_samples: false,
                producer: Arc::new(Mutex::new(None)),
                opens: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }
    }
    impl AudioCapture for FakeCapture {
        fn open(&self) -> Result<CaptureSession> {
            self.opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(msg) = &self.open_error {
                return Err(crate::error::AppError::Audio(msg.clone()));
            }
            let (producer, consumer) = ring(self.format.ring_capacity());
            if self.fail_after_samples {
                producer.fail_stream();
            }
            *self.producer.lock().unwrap() = Some(producer);
            Ok(CaptureSession {
                format: self.format,
                consumer,
                control: Box::new(FakeControl {
                    producer: self.producer.clone(),
                    scripted: self.scripted.clone(),
                    events: self.events.clone(),
                }),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // ---- ring + overflow policy (the RT-safe core) ----

    #[test]
    fn ring_roundtrips_pushed_samples_in_order() {
        let (p, c) = ring(8);
        assert!(p.push(&[1.0, 2.0, 3.0]));
        let mut out = Vec::new();
        assert_eq!(c.drain_into(&mut out), 3);
        assert_eq!(out, vec![1.0, 2.0, 3.0]);
        assert!(c.is_empty());
        assert!(!c.overflowed());
    }

    #[test]
    fn ring_wraps_around_capacity_without_loss() {
        let (p, c) = ring(4);
        // Fill, drain, refill across the wrap boundary repeatedly.
        let mut out = Vec::new();
        for round in 0..10 {
            let base = (round * 3) as f32;
            assert!(p.push(&[base, base + 1.0, base + 2.0]), "round {round}");
            let n = c.drain_into(&mut out);
            assert_eq!(n, 3);
        }
        // 30 samples, strictly increasing, none lost or reordered.
        assert_eq!(out.len(), 30);
        assert!(out.windows(2).all(|w| w[1] == w[0] + 1.0));
        assert!(!c.overflowed());
    }

    #[test]
    fn ring_overflow_flags_and_drops_whole_block_not_partial() {
        let (p, c) = ring(4);
        assert!(p.push(&[1.0, 2.0])); // 2 used, 2 free
                                      // A 3-sample block does not fit in 2 free slots → reject whole block.
        assert!(!p.push(&[3.0, 4.0, 5.0]));
        assert!(c.overflowed(), "overflow must be flagged");
        // The earlier samples are intact; the rejected block wrote nothing
        // (neither oldest nor newest corrupted, spec § 5.7).
        let mut out = Vec::new();
        c.drain_into(&mut out);
        assert_eq!(out, vec![1.0, 2.0]);
    }

    #[test]
    fn ring_exact_fill_is_accepted_then_next_overflows() {
        let (p, c) = ring(3);
        assert!(p.push(&[1.0, 2.0, 3.0])); // exactly full
        assert!(!c.overflowed());
        assert!(!p.push(&[4.0])); // zero free → overflow
        assert!(c.overflowed());
        let mut out = Vec::new();
        c.drain_into(&mut out);
        assert_eq!(out, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn ring_partial_drain_then_more_push() {
        // Producer/consumer interleave: push 2, drain 2, push 2 more.
        let (p, c) = ring(4);
        assert!(p.push(&[1.0, 2.0]));
        let mut out = Vec::new();
        assert_eq!(c.drain_into(&mut out), 2);
        assert!(p.push(&[3.0, 4.0, 5.0])); // 2 freed → 3 fits in cap 4
        assert_eq!(c.drain_into(&mut out), 3);
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn ring_spsc_across_threads_preserves_all_samples() {
        // Producer and consumer on dedicated OS threads (true SPSC). The
        // producer SPINS until room frees — note this is a *test-only* harness;
        // the real RT callback pushes once and treats a rejection as overflow.
        // Because the producer here always waits for room, the block is always
        // fully written when push() finally succeeds, so no sample is lost. We
        // therefore assert no loss + no reordering. (We do NOT assert
        // !overflowed(): a transient full ring legitimately sets the sticky flag
        // when push() is rejected before the consumer catches up; overflow
        // semantics are pinned by the dedicated single-thread tests.)
        let (p, c) = ring(1024);
        const TOTAL: usize = 200_000;
        let producer = std::thread::spawn(move || {
            let mut i = 0usize;
            while i < TOTAL {
                let block: Vec<f32> = (i..(i + 64).min(TOTAL)).map(|x| x as f32).collect();
                while !p.push(&block) {
                    std::hint::spin_loop();
                }
                i += block.len();
            }
        });
        let consumer = std::thread::spawn(move || {
            let mut got = Vec::with_capacity(TOTAL);
            while got.len() < TOTAL {
                if c.drain_into(&mut got) == 0 {
                    std::hint::spin_loop();
                }
            }
            got
        });
        producer.join().unwrap();
        let got = consumer.join().unwrap();
        assert_eq!(got.len(), TOTAL);
        // Strictly increasing 0..TOTAL → nothing dropped or reordered, even
        // across many wraps of the 1024-sample ring.
        assert!(got.iter().enumerate().all(|(i, &v)| v == i as f32));
    }

    #[test]
    fn ring_real_callback_semantics_overflow_drops_block_and_keeps_prior() {
        // Models the real RT callback: push ONCE; a rejection IS an overflow and
        // the rejected block is dropped wholesale (spec § 5.7). Here the
        // consumer never drains, so the second oversized push is rejected.
        let (p, c) = ring(4);
        let pushed_first = p.push(&[1.0, 2.0, 3.0, 4.0]); // fills exactly
        let pushed_second = p.push(&[5.0, 6.0]); // no room → rejected, dropped
        assert!(pushed_first);
        assert!(!pushed_second);
        assert!(c.overflowed());
        let mut out = Vec::new();
        c.drain_into(&mut out);
        // Only the first block survived; the rejected block left no trace.
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn capture_format_ring_capacity_is_about_five_seconds() {
        let f = CaptureFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        // 48k * 2ch * 5s = 480_000 interleaved samples.
        assert_eq!(f.ring_capacity(), 480_000);
        // Degenerate format still yields a usable ring.
        let z = CaptureFormat {
            sample_rate: 0,
            channels: 0,
        };
        assert_eq!(z.ring_capacity(), 1);
    }

    // ---- device/format negotiation (pure) ----

    #[test]
    fn negotiate_prefers_native_and_guards_zeroes() {
        assert_eq!(
            negotiate(44_100, 2),
            CaptureFormat {
                sample_rate: 44_100,
                channels: 2
            }
        );
        // Guard degenerate device reports.
        assert_eq!(
            negotiate(0, 0),
            CaptureFormat {
                sample_rate: 1,
                channels: 1
            }
        );
    }

    #[test]
    fn fallback_supported_requires_16k_mono_range() {
        // A device offering only 48k stereo cannot honor the fallback.
        let only_48k_stereo = [SupportedRange {
            channels: 2,
            min_rate: 44_100,
            max_rate: 48_000,
        }];
        assert!(!fallback_supported(&only_48k_stereo));
        assert_eq!(fallback_config(&only_48k_stereo), None);

        // A mono range spanning 16k qualifies.
        let mono_wide = [SupportedRange {
            channels: 1,
            min_rate: 8_000,
            max_rate: 48_000,
        }];
        assert!(fallback_supported(&mono_wide));
        assert_eq!(
            fallback_config(&mono_wide),
            Some(CaptureFormat {
                sample_rate: 16_000,
                channels: 1
            })
        );

        // Exact 16k mono point range qualifies (inclusive bounds).
        let exact = [SupportedRange {
            channels: 1,
            min_rate: 16_000,
            max_rate: 16_000,
        }];
        assert!(fallback_supported(&exact));
    }

    // ---- AudioCapture trait via a fake producer (no hardware) ----

    /// A fake stream control that records play/pause and pushes scripted audio
    /// into the ring when "played" (stands in for the cpal callback thread).
    struct FakeControl {
        producer: Option<RingProducer>,
        scripted: Vec<f32>,
        events: Arc<Mutex<Vec<&'static str>>>,
    }
    impl StreamControl for FakeControl {
        fn play(&mut self) -> Result<()> {
            self.events.lock().unwrap().push("play");
            // On arm, deliver the scripted block (simulating the device).
            if let Some(p) = &self.producer {
                p.push(&self.scripted);
            }
            Ok(())
        }
        fn pause(&mut self) -> Result<()> {
            self.events.lock().unwrap().push("pause");
            self.producer = None; // stop delivering
            Ok(())
        }
    }

    /// A fake [`AudioCapture`] that hands back a session backed by [`FakeControl`].
    struct FakeCapture {
        format: CaptureFormat,
        scripted: Vec<f32>,
        events: Arc<Mutex<Vec<&'static str>>>,
    }
    impl AudioCapture for FakeCapture {
        fn open(&self) -> Result<CaptureSession> {
            let (producer, consumer) = ring(self.format.ring_capacity());
            Ok(CaptureSession {
                format: self.format,
                consumer,
                control: Box::new(FakeControl {
                    producer: Some(producer),
                    scripted: self.scripted.clone(),
                    events: self.events.clone(),
                }),
            })
        }
    }

    #[test]
    fn capture_session_is_not_armed_until_arm_is_called() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let cap = FakeCapture {
            format: CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            scripted: vec![0.1, 0.2, 0.3, 0.4],
            events: events.clone(),
        };
        let mut session = cap.open().unwrap();
        // Before arm: ring is empty (no play() called → spec § 5.7).
        assert!(session.consumer.is_empty());
        assert!(events.lock().unwrap().is_empty());

        // Arm → the (fake) device delivers the scripted block.
        session.arm().unwrap();
        let mut out = Vec::new();
        session.consumer.drain_into(&mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!(events.lock().unwrap().as_slice(), &["play"]);

        // The session can build a SampleSource at its negotiated format.
        let src = session.sample_source(&out);
        assert_eq!(src.sample_rate, 16_000);
        assert_eq!(src.channels, 1);
        assert!(matches!(src.data, SampleData::F32(_)));

        // Stop → pause recorded; no more delivery.
        session.stop().unwrap();
        assert_eq!(events.lock().unwrap().as_slice(), &["play", "pause"]);
    }

    #[test]
    fn drain_to_sample_source_to_normalize_to_encode_yields_decodable_wav() {
        // Proves the production stop-stage chain composes end-to-end without a
        // device: arm → fully drain the ring → sample_source → normalize → encode
        // → a hound-decodable 16 kHz mono i16 WAV with a plausible duration.
        use crate::audio::{encode_wav_16k_mono, normalize_to_pcm16_16k_mono};

        // 16 kHz mono so normalize is a pass-through (deterministic length). One
        // second of a mid-amplitude tone-ish ramp; well above the 300 ms floor.
        let scripted: Vec<f32> = (0..16_000)
            .map(|i| ((i % 200) as f32 / 200.0) * 0.5)
            .collect();
        let events = Arc::new(Mutex::new(Vec::new()));
        let cap = FakeCapture {
            format: CaptureFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            scripted: scripted.clone(),
            events,
        };
        let mut session = cap.open().unwrap();
        session.arm().unwrap();

        // Fully drain the ring (the exact loop the actor's stop stage runs).
        let mut samples: Vec<f32> = Vec::new();
        loop {
            let n = session.consumer.drain_into(&mut samples);
            if n == 0 {
                break;
            }
        }
        assert_eq!(samples.len(), scripted.len());
        session.stop().unwrap();

        let src = session.sample_source(&samples);
        let norm = normalize_to_pcm16_16k_mono(src).unwrap();
        assert_eq!(norm.samples.len(), 16_000);
        assert_eq!(norm.duration_ms, 1000);

        let encoded = encode_wav_16k_mono(&norm.samples).unwrap();
        // The bytes must be a valid 16 kHz mono i16 WAV (hound-decodable).
        let reader = hound::WavReader::new(std::io::Cursor::new(encoded.as_slice())).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, 16_000);
        assert_eq!(spec.bits_per_sample, 16);
        let decoded = reader
            .into_samples::<i16>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(decoded.len(), 16_000);
    }

    #[test]
    fn fake_capture_overflow_is_observable_through_session() {
        let events = Arc::new(Mutex::new(Vec::new()));
        // Tiny format → tiny ring; scripted block exceeds it to force overflow.
        let cap = FakeCapture {
            format: CaptureFormat {
                sample_rate: 1, // ring_capacity = 1 * 1 * 5 = 5 samples
                channels: 1,
            },
            scripted: vec![1.0; 6], // 6 > 5 → overflow on arm
            events,
        };
        let mut session = cap.open().unwrap();
        assert_eq!(session.consumer.capacity(), 5);
        session.arm().unwrap();
        assert!(
            session.consumer.overflowed(),
            "consumer must observe the producer overflow signal"
        );
    }
}
