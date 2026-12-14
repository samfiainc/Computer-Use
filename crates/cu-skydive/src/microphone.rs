//! Native microphone capture and low-latency PCM playback.
//!
//! Constructing [`SystemMicrophone`] or [`SystemPlayback`] does not access an audio device.
//! Devices are opened only by their explicit `start` methods. The conversion helpers and
//! [`AudioFifo`] are platform-independent and do not require audio hardware.

use std::collections::VecDeque;

use crate::{Error, Result};

/// Convert interleaved `f32` samples to mono signed PCM16.
///
/// Channels are averaged and incomplete trailing frames are ignored. Samples are clamped to
/// `-1.0..=1.0`; NaN produces silence. `output` is cleared first and its allocation is reused.
pub fn interleaved_f32_to_mono_pcm16(input: &[f32], channels: usize, output: &mut Vec<i16>) -> Result<()> {
    output.clear();
    validate_channels(channels)?;
    output.reserve(input.len() / channels);
    for frame in input.chunks_exact(channels) {
        let mean = frame.iter().map(|&sample| f64::from(sample)).sum::<f64>() / channels as f64;
        output.push(f32_to_pcm16(mean as f32));
    }
    Ok(())
}

/// Convert interleaved `i16` samples to mono signed PCM16.
///
/// Channels are averaged with a wide accumulator and incomplete trailing frames are ignored.
/// `output` is cleared first and its allocation is reused.
pub fn interleaved_i16_to_mono_pcm16(input: &[i16], channels: usize, output: &mut Vec<i16>) -> Result<()> {
    output.clear();
    validate_channels(channels)?;
    output.reserve(input.len() / channels);
    for frame in input.chunks_exact(channels) {
        let sum = frame.iter().map(|&sample| i64::from(sample)).sum::<i64>();
        output.push((sum / channels as i64) as i16);
    }
    Ok(())
}

/// Convert interleaved unsigned `u16` samples to mono signed PCM16.
///
/// `32768` is the unsigned zero point. Channels are averaged and incomplete trailing frames are
/// ignored. `output` is cleared first and its allocation is reused.
pub fn interleaved_u16_to_mono_pcm16(input: &[u16], channels: usize, output: &mut Vec<i16>) -> Result<()> {
    output.clear();
    validate_channels(channels)?;
    output.reserve(input.len() / channels);
    for frame in input.chunks_exact(channels) {
        let sum = frame.iter().map(|&sample| i64::from(sample) - 32_768).sum::<i64>();
        output.push((sum / channels as i64) as i16);
    }
    Ok(())
}

fn validate_channels(channels: usize) -> Result<()> {
    if channels == 0 {
        Err(Error::InvalidConfig("audio channel count must be non-zero".into()))
    } else {
        Ok(())
    }
}

fn f32_to_pcm16(sample: f32) -> i16 {
    if sample.is_nan() {
        return 0;
    }
    (sample.clamp(-1.0, 1.0) * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// A bounded mono PCM16 queue that retains the newest audio when it overflows.
///
/// Capture uses this to bound producer backlog. Playback uses the same policy so a slow consumer
/// hears recent audio instead of an ever-growing delayed queue. All operations are allocation-free
/// after construction except [`drain_into`](Self::drain_into), whose destination may reserve space.
#[derive(Debug, Clone)]
pub struct AudioFifo {
    samples: VecDeque<i16>,
    capacity: usize,
}

impl AudioFifo {
    /// Construct an empty queue holding at most `capacity` samples.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero.
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "audio FIFO capacity must be non-zero");
        Self { samples: VecDeque::with_capacity(capacity), capacity }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Append samples, discarding the oldest queued or incoming samples as necessary.
    ///
    /// Returns the number of samples discarded. If `input` alone exceeds the capacity, only its
    /// newest `capacity` samples are retained.
    pub fn push(&mut self, input: &[i16]) -> usize {
        if input.len() >= self.capacity {
            let discarded = self.samples.len() + input.len() - self.capacity;
            self.samples.clear();
            self.samples.extend(input[input.len() - self.capacity..].iter().copied());
            return discarded;
        }

        let overflow = (self.samples.len() + input.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            self.samples.drain(..overflow);
        }
        self.samples.extend(input.iter().copied());
        overflow
    }

    /// Remove and return the oldest sample.
    pub fn pop(&mut self) -> Option<i16> {
        self.samples.pop_front()
    }

    /// Append at most `max` of the oldest samples to `output`, removing them from the queue.
    pub fn drain_into(&mut self, output: &mut Vec<i16>, max: usize) {
        let count = max.min(self.samples.len());
        output.reserve(count);
        output.extend(self.samples.drain(..count));
    }

    /// Fill `output` with the oldest samples, padding the remainder with silence.
    pub fn fill(&mut self, output: &mut [i16]) {
        for sample in output {
            *sample = self.pop().unwrap_or(0);
        }
    }

    /// Immediately discard all queued and currently buffered samples.
    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard};
    use std::thread::{self, JoinHandle};

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{SampleFormat, Stream};

    use super::{
        interleaved_f32_to_mono_pcm16, interleaved_i16_to_mono_pcm16, interleaved_u16_to_mono_pcm16,
        AudioFifo,
    };
    use crate::audio::resample_pcm16;
    use crate::{pcm16_24khz, AudioChunk, Error, Result, AUDIO_SAMPLE_RATE};

    const BUFFER_SECONDS: usize = 2;
    const CAPTURE_CHUNKS_PER_SECOND: usize = 50;

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cpal_error(action: &str, error: cpal::Error) -> Error {
        Error::Core(cu_core::Error::Other(format!("{action}: {error}")))
    }

    fn unsupported(message: impl Into<String>) -> Error {
        Error::Core(cu_core::Error::Unsupported(message.into()))
    }

    fn save_error(slot: &Mutex<Option<String>>, error: cpal::Error) {
        *lock(slot) = Some(error.to_string());
    }

    struct CaptureShared {
        queue: Mutex<AudioFifo>,
        ready: Condvar,
        stopped: AtomicBool,
    }

    impl CaptureShared {
        fn new(capacity: usize) -> Self {
            Self {
                queue: Mutex::new(AudioFifo::new(capacity)),
                ready: Condvar::new(),
                stopped: AtomicBool::new(false),
            }
        }

        fn push(&self, samples: &[i16]) {
            if samples.is_empty() || self.stopped.load(Ordering::Acquire) {
                return;
            }
            lock(&self.queue).push(samples);
            self.ready.notify_one();
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
            lock(&self.queue).clear();
            self.ready.notify_all();
        }
    }

    fn capture_samples<T>(
        input: &[T],
        channels: usize,
        buffer: &mut Vec<i16>,
        shared: &CaptureShared,
        convert: fn(&[T], usize, &mut Vec<i16>) -> Result<()>,
    ) {
        // The channel count comes from CPAL and was checked before stream construction.
        if convert(input, channels, buffer).is_ok() {
            shared.push(buffer);
        }
    }

    /// Default-device microphone capture with bounded buffering.
    ///
    /// Construction performs no device enumeration or permission request. [`start`](Self::start)
    /// opens the default input and may therefore trigger the operating system's microphone
    /// permission flow. Converted chunks are resampled to 24 kHz and delivered on a worker thread,
    /// never on CPAL's real-time callback.
    pub struct SystemMicrophone {
        stream: Option<Stream>,
        worker: Option<JoinHandle<()>>,
        shared: Option<Arc<CaptureShared>>,
        last_error: Arc<Mutex<Option<String>>>,
    }

    impl SystemMicrophone {
        /// Construct an inactive adapter without touching audio hardware.
        pub fn new() -> Self {
            Self { stream: None, worker: None, shared: None, last_error: Arc::new(Mutex::new(None)) }
        }

        /// Start default-device capture and deliver mono 24 kHz [`AudioChunk`]s to `callback`.
        ///
        /// At most two seconds of native-rate audio can wait for the worker. On overflow the
        /// oldest audio is dropped. Calling this while already started returns an error.
        pub fn start<F>(&mut self, mut callback: F) -> Result<()>
        where
            F: FnMut(AudioChunk) + Send + 'static,
        {
            if self.stream.is_some() {
                return Err(Error::InvalidConfig("microphone is already started".into()));
            }

            let host = cpal::default_host();
            let device = host
                .default_input_device()
                .ok_or_else(|| Error::Core(cu_core::Error::NotFound("default audio input device".into())))?;
            let supported = device
                .default_input_config()
                .map_err(|error| cpal_error("query default microphone format", error))?;
            let sample_rate = supported.sample_rate();
            let channels = usize::from(supported.channels());
            if sample_rate == 0 || channels == 0 {
                return Err(unsupported("microphone reported an invalid stream format"));
            }
            let sample_format = supported.sample_format();
            let config = supported.config();
            let shared = Arc::new(CaptureShared::new((sample_rate as usize * BUFFER_SECONDS).max(1)));
            *lock(&self.last_error) = None;

            let stream = match sample_format {
                SampleFormat::F32 => {
                    let capture = Arc::clone(&shared);
                    let errors = Arc::clone(&self.last_error);
                    let mut converted = Vec::new();
                    device.build_input_stream(
                        config,
                        move |input: &[f32], _| {
                            capture_samples(
                                input,
                                channels,
                                &mut converted,
                                &capture,
                                interleaved_f32_to_mono_pcm16,
                            );
                        },
                        move |error| save_error(&errors, error),
                        None,
                    )
                }
                SampleFormat::I16 => {
                    let capture = Arc::clone(&shared);
                    let errors = Arc::clone(&self.last_error);
                    let mut converted = Vec::new();
                    device.build_input_stream(
                        config,
                        move |input: &[i16], _| {
                            capture_samples(
                                input,
                                channels,
                                &mut converted,
                                &capture,
                                interleaved_i16_to_mono_pcm16,
                            );
                        },
                        move |error| save_error(&errors, error),
                        None,
                    )
                }
                SampleFormat::U16 => {
                    let capture = Arc::clone(&shared);
                    let errors = Arc::clone(&self.last_error);
                    let mut converted = Vec::new();
                    device.build_input_stream(
                        config,
                        move |input: &[u16], _| {
                            capture_samples(
                                input,
                                channels,
                                &mut converted,
                                &capture,
                                interleaved_u16_to_mono_pcm16,
                            );
                        },
                        move |error| save_error(&errors, error),
                        None,
                    )
                }
                other => {
                    return Err(unsupported(format!(
                        "microphone sample format {other:?}; expected f32, i16, or u16"
                    )))
                }
            }
            .map_err(|error| cpal_error("open microphone stream", error))?;

            let worker_shared = Arc::clone(&shared);
            let worker = thread::Builder::new().name("skydive-microphone".into()).spawn(move || {
                let chunk_size = (sample_rate as usize / CAPTURE_CHUNKS_PER_SECOND).max(1);
                let mut native = Vec::with_capacity(chunk_size);
                loop {
                    {
                        let mut queue = lock(&worker_shared.queue);
                        while queue.is_empty() && !worker_shared.stopped.load(Ordering::Acquire) {
                            queue = worker_shared
                                .ready
                                .wait(queue)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                        if worker_shared.stopped.load(Ordering::Acquire) {
                            queue.clear();
                            break;
                        }
                        native.clear();
                        queue.drain_into(&mut native, chunk_size);
                    }

                    // Resampling and owned-chunk allocation deliberately happen off the
                    // real-time callback. A fresh vector is required because AudioChunk owns it.
                    let mut wire = Vec::new();
                    if pcm16_24khz(&native, sample_rate, &mut wire).is_ok() && !wire.is_empty() {
                        callback(AudioChunk { samples: wire, sample_rate: AUDIO_SAMPLE_RATE });
                    }
                }
            })?;

            self.shared = Some(shared);
            self.worker = Some(worker);
            self.stream = Some(stream);
            if let Err(error) = self.stream.as_ref().expect("stream was stored").play() {
                self.stop();
                return Err(cpal_error("start microphone stream", error));
            }
            Ok(())
        }

        /// Stop capture, discard buffered input, and join the delivery worker.
        pub fn stop(&mut self) {
            self.stream.take();
            if let Some(shared) = self.shared.take() {
                shared.stop();
            }
            if let Some(worker) = self.worker.take() {
                if worker.thread().id() != thread::current().id() {
                    let _ = worker.join();
                }
            }
        }

        pub fn is_started(&self) -> bool {
            self.stream.is_some()
        }

        /// The most recent asynchronous stream error, if CPAL reported one.
        pub fn last_error(&self) -> Option<String> {
            lock(&self.last_error).clone()
        }
    }

    impl Default for SystemMicrophone {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for SystemMicrophone {
        fn drop(&mut self) {
            self.stop();
        }
    }

    trait OutputSample: cpal::SizedSample + Copy {
        fn from_pcm16(sample: i16) -> Self;
    }

    impl OutputSample for f32 {
        fn from_pcm16(sample: i16) -> Self {
            f32::from(sample) / 32_768.0
        }
    }

    impl OutputSample for i16 {
        fn from_pcm16(sample: i16) -> Self {
            sample
        }
    }

    impl OutputSample for u16 {
        fn from_pcm16(sample: i16) -> Self {
            (sample as u16) ^ 0x8000
        }
    }

    fn render_output<T: OutputSample>(output: &mut [T], channels: usize, queue: &Mutex<AudioFifo>) {
        let mut queue = lock(queue);
        for frame in output.chunks_mut(channels) {
            let sample = T::from_pcm16(queue.pop().unwrap_or(0));
            frame.fill(sample);
        }
    }

    /// Default-device playback for 24 kHz mono PCM16 audio.
    ///
    /// Input is resampled to the device's native rate by [`play`](Self::play), outside the audio
    /// callback. The queue holds at most two seconds and drops its oldest audio on overflow.
    /// [`clear`](Self::clear) synchronously discards both pending and partially played samples.
    pub struct SystemPlayback {
        stream: Option<Stream>,
        queue: Arc<Mutex<AudioFifo>>,
        output_rate: Option<u32>,
        last_error: Arc<Mutex<Option<String>>>,
    }

    impl SystemPlayback {
        /// Construct an inactive adapter without touching audio hardware.
        pub fn new() -> Self {
            Self {
                stream: None,
                queue: Arc::new(Mutex::new(AudioFifo::new(AUDIO_SAMPLE_RATE as usize * BUFFER_SECONDS))),
                output_rate: None,
                last_error: Arc::new(Mutex::new(None)),
            }
        }

        /// Open and start the default output stream. No audio is emitted until [`play`](Self::play).
        pub fn start(&mut self) -> Result<()> {
            if self.stream.is_some() {
                return Err(Error::InvalidConfig("playback is already started".into()));
            }

            let host = cpal::default_host();
            let device = host
                .default_output_device()
                .ok_or_else(|| Error::Core(cu_core::Error::NotFound("default audio output device".into())))?;
            let supported = device
                .default_output_config()
                .map_err(|error| cpal_error("query default playback format", error))?;
            let sample_rate = supported.sample_rate();
            let channels = usize::from(supported.channels());
            if sample_rate == 0 || channels == 0 {
                return Err(unsupported("playback device reported an invalid stream format"));
            }
            let sample_format = supported.sample_format();
            let config = supported.config();
            let queue = Arc::new(Mutex::new(AudioFifo::new((sample_rate as usize * BUFFER_SECONDS).max(1))));
            *lock(&self.last_error) = None;

            let stream = match sample_format {
                SampleFormat::F32 => {
                    let output = Arc::clone(&queue);
                    let errors = Arc::clone(&self.last_error);
                    device.build_output_stream(
                        config,
                        move |data: &mut [f32], _| render_output(data, channels, &output),
                        move |error| save_error(&errors, error),
                        None,
                    )
                }
                SampleFormat::I16 => {
                    let output = Arc::clone(&queue);
                    let errors = Arc::clone(&self.last_error);
                    device.build_output_stream(
                        config,
                        move |data: &mut [i16], _| render_output(data, channels, &output),
                        move |error| save_error(&errors, error),
                        None,
                    )
                }
                SampleFormat::U16 => {
                    let output = Arc::clone(&queue);
                    let errors = Arc::clone(&self.last_error);
                    device.build_output_stream(
                        config,
                        move |data: &mut [u16], _| render_output(data, channels, &output),
                        move |error| save_error(&errors, error),
                        None,
                    )
                }
                other => {
                    return Err(unsupported(format!(
                        "playback sample format {other:?}; expected f32, i16, or u16"
                    )))
                }
            }
            .map_err(|error| cpal_error("open playback stream", error))?;
            stream.play().map_err(|error| cpal_error("start playback stream", error))?;

            self.queue = queue;
            self.output_rate = Some(sample_rate);
            self.stream = Some(stream);
            Ok(())
        }

        /// Queue 24 kHz mono PCM16 audio, resampling it to the native output rate.
        ///
        /// If the bounded queue is full, old audio is discarded in favour of the latest input.
        pub fn play(&self, pcm24: &[i16]) -> Result<()> {
            let output_rate = self
                .output_rate
                .filter(|_| self.stream.is_some())
                .ok_or_else(|| Error::InvalidConfig("playback is not started".into()))?;
            if pcm24.is_empty() {
                return Ok(());
            }
            if output_rate == AUDIO_SAMPLE_RATE {
                lock(&self.queue).push(pcm24);
            } else {
                let mut native = Vec::new();
                resample_pcm16(pcm24, AUDIO_SAMPLE_RATE, output_rate, &mut native)?;
                lock(&self.queue).push(&native);
            }
            Ok(())
        }

        /// Immediately discard all pending playback audio. Subsequent callbacks output silence.
        pub fn clear(&self) {
            lock(&self.queue).clear();
        }

        /// Stop the output stream and discard all pending audio.
        pub fn stop(&mut self) {
            self.stream.take();
            self.output_rate = None;
            self.clear();
        }

        pub fn is_started(&self) -> bool {
            self.stream.is_some()
        }

        /// The most recent asynchronous stream error, if CPAL reported one.
        pub fn last_error(&self) -> Option<String> {
            lock(&self.last_error).clone()
        }
    }

    impl Default for SystemPlayback {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for SystemPlayback {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(target_os = "macos")]
pub use platform::{SystemMicrophone, SystemPlayback};

#[cfg(not(target_os = "macos"))]
mod unsupported_platform {
    use crate::{AudioChunk, Error, Result};

    fn unsupported(adapter: &str) -> Error {
        Error::Core(cu_core::Error::Unsupported(format!("{adapter} is only supported on macOS")))
    }

    /// Inactive non-macOS placeholder; starting it returns `cu_core::Error::Unsupported`.
    pub struct SystemMicrophone;

    impl SystemMicrophone {
        pub fn new() -> Self {
            Self
        }

        pub fn start<F>(&mut self, _callback: F) -> Result<()>
        where
            F: FnMut(AudioChunk) + Send + 'static,
        {
            Err(unsupported("microphone capture"))
        }

        pub fn stop(&mut self) {}

        pub fn is_started(&self) -> bool {
            false
        }

        pub fn last_error(&self) -> Option<String> {
            None
        }
    }

    impl Default for SystemMicrophone {
        fn default() -> Self {
            Self::new()
        }
    }

    /// Inactive non-macOS placeholder; starting or playing returns `cu_core::Error::Unsupported`.
    pub struct SystemPlayback;

    impl SystemPlayback {
        pub fn new() -> Self {
            Self
        }

        pub fn start(&mut self) -> Result<()> {
            Err(unsupported("audio playback"))
        }

        pub fn play(&self, _pcm24: &[i16]) -> Result<()> {
            Err(unsupported("audio playback"))
        }

        pub fn clear(&self) {}

        pub fn stop(&mut self) {}

        pub fn is_started(&self) -> bool {
            false
        }

        pub fn last_error(&self) -> Option<String> {
            None
        }
    }

    impl Default for SystemPlayback {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use unsupported_platform::{SystemMicrophone, SystemPlayback};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_downmix_clamps_and_reuses_output() {
        let mut output = vec![42];
        interleaved_f32_to_mono_pcm16(&[1.0, -1.0, 0.5, 0.5, 2.0, 2.0, f32::NAN, 0.0], 2, &mut output)
            .unwrap();
        assert_eq!(output, [0, 16_384, 32_767, 0]);

        interleaved_f32_to_mono_pcm16(&[-1.0, 0.25, 99.0], 1, &mut output).unwrap();
        assert_eq!(output, [-32_768, 8_192, 32_767]);
        assert!(interleaved_f32_to_mono_pcm16(&[1.0], 0, &mut output).is_err());
        assert!(output.is_empty());
    }

    #[test]
    fn signed_downmix_uses_wide_accumulator() {
        let mut output = Vec::new();
        interleaved_i16_to_mono_pcm16(
            &[i16::MAX, i16::MAX, i16::MIN, i16::MIN, 1_000, 3_000, 12_345],
            2,
            &mut output,
        )
        .unwrap();
        assert_eq!(output, [i16::MAX, i16::MIN, 2_000]);
    }

    #[test]
    fn unsigned_downmix_centers_zero() {
        let mut output = Vec::new();
        interleaved_u16_to_mono_pcm16(
            &[0, 0, u16::MAX, u16::MAX, 32_768, 32_768, 32_768, 0, 99],
            2,
            &mut output,
        )
        .unwrap();
        assert_eq!(output, [i16::MIN, i16::MAX, 0, -16_384]);
    }

    #[test]
    fn fifo_is_bounded_and_retains_latest_audio() {
        let mut fifo = AudioFifo::new(4);
        assert_eq!(fifo.push(&[1, 2, 3]), 0);
        assert_eq!(fifo.push(&[4, 5, 6]), 2);
        assert_eq!(fifo.len(), 4);

        let mut drained = Vec::new();
        fifo.drain_into(&mut drained, 3);
        assert_eq!(drained, [3, 4, 5]);
        assert_eq!(fifo.pop(), Some(6));
        assert_eq!(fifo.pop(), None);

        assert_eq!(fifo.push(&[7, 8, 9, 10, 11]), 1);
        fifo.fill(&mut drained);
        // `fill` appends nothing: it overwrites its destination, as an output callback requires.
        assert_eq!(drained, [8, 9, 10]);
        let mut output = [99; 6];
        fifo.fill(&mut output);
        assert_eq!(output, [11, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn clear_immediately_removes_pending_playback() {
        let mut fifo = AudioFifo::new(8);
        fifo.push(&[1, 2, 3, 4]);
        fifo.clear();
        assert!(fifo.is_empty());
        let mut output = [7; 4];
        fifo.fill(&mut output);
        assert_eq!(output, [0; 4]);

        fifo.push(&[5, 6]);
        fifo.clear();
        fifo.push(&[9]);
        assert_eq!(fifo.pop(), Some(9));
        assert_eq!(fifo.pop(), None);
    }

    #[test]
    fn empty_and_incomplete_frames_are_handled() {
        let mut output = vec![1, 2, 3];
        interleaved_i16_to_mono_pcm16(&[], 2, &mut output).unwrap();
        assert!(output.is_empty());
        interleaved_i16_to_mono_pcm16(&[100, 200, 300], 2, &mut output).unwrap();
        assert_eq!(output, [150]);
    }
}
