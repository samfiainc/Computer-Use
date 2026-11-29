//! Hostile-input sweep. This crate parses no files or wire formats; what reaches it from
//! outside the process is frames (a remote daemon, a replayed trajectory, a buggy capture
//! backend) and geometry (regions, masks, areas) that callers pass through from agents. The
//! shared mutator's bytes are decoded into frame shapes, bounds, scopes and tracker settings
//! — non-finite, negative, enormous, mismatched — and every differ and the settle tracker
//! must answer without a panic (the release profile aborts), a hang, or an outsized
//! allocation. Raise `CU_FUZZ_ITERS` for a longer run.

use std::time::Duration;

use cu_core::{Frame, PixelFormat, Rect};
use cu_wait::testing::fuzz::{fuzz, FuzzConfig, PeakAlloc};
use cu_wait::{DiffScope, FrameDiffer, NoiseOptions, SampledDiffer, SettleTracker, Tolerance, TrackerTiming};

#[global_allocator]
static A: PeakAlloc = PeakAlloc;

/// Reads parameters from fuzzer bytes, yielding zeroes once they run out.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn u8(&mut self) -> u8 {
        let (b, rest) = self.0.split_first().map_or((0, &[][..]), |(b, r)| (*b, r));
        self.0 = rest;
        b
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes([self.u8(), self.u8(), self.u8(), self.u8()])
    }

    /// Mostly ordinary values, sometimes the ones that break geometry code.
    fn f64(&mut self) -> f64 {
        match self.u8() % 16 {
            0 => f64::NAN,
            1 => f64::INFINITY,
            2 => f64::NEG_INFINITY,
            3 => 1e308,
            4 => -1e308,
            5 => -0.0,
            6 => f64::MIN_POSITIVE,
            7 => f64::from(self.u32() as i32),
            _ => f64::from(self.u8()) * 4.0 - 100.0,
        }
    }

    fn rect(&mut self) -> Rect {
        Rect::new(self.f64(), self.f64(), self.f64(), self.f64())
    }

    fn frame(&mut self) -> Frame {
        let (w, h) = (u32::from(self.u8() % 70), u32::from(self.u8() % 50));
        let pad = usize::from(self.u8() % 3) * 4;
        let format = if self.u8().is_multiple_of(2) { PixelFormat::Bgra8 } else { PixelFormat::Rgba8 };
        let stride = w as usize * 4 + pad;
        let fill = self.u8();
        let mut data = vec![fill; stride * h as usize];
        // A few changed pixels so frames differ somewhere.
        for _ in 0..self.u8() % 8 {
            if !data.is_empty() {
                let i = self.u32() as usize % data.len();
                data[i] ^= 0xff;
            }
        }
        let bounds = if self.u8().is_multiple_of(4) {
            self.rect()
        } else {
            Rect::new(0.0, 0.0, f64::from(w), f64::from(h))
        };
        Frame::new(w, h, stride, format, bounds, data)
    }
}

fn config(name: &str) -> FuzzConfig {
    FuzzConfig::new(name).iterations(3_000).max_alloc(8 << 20).max_case_time(Duration::from_secs(2))
}

fn corpus() -> Vec<Vec<u8>> {
    let mut rng = cu_wait::testing::fuzz::Rng::new(7);
    (0..16).map(|_| (0..96).map(|_| rng.next_u64() as u8).collect()).collect()
}

#[test]
fn differs_survive_hostile_frames_and_scopes() {
    fuzz(&config("frame differs"), &corpus(), |bytes| {
        let mut b = Bytes(bytes);
        let prev = b.frame();
        let next = if b.u8().is_multiple_of(3) { b.frame() } else { b.frame_like(&prev) };
        let region = b.u8().is_multiple_of(2).then(|| b.rect());
        let masks: Vec<Rect> = (0..b.u8() % 4).map(|_| b.rect()).collect();
        let scope = DiffScope { region, masks: &masks };
        let (cell, step) = match b.u8() % 4 {
            0 => (u32::MAX, u32::MAX),
            1 => (0, 0),
            _ => (u32::from(b.u8()), u32::from(b.u8() % 9)),
        };
        let mut differs: Vec<Box<dyn FrameDiffer>> = vec![Box::new(SampledDiffer::new(cell, step))];
        #[cfg(feature = "image")]
        differs.push(Box::new(cu_wait::ImageDiffer::default()));
        for differ in &mut differs {
            let delta = differ.diff(&prev, &next, &scope);
            assert!(delta.rects.len() <= 70 * 50 + 1, "{} rects", delta.rects.len());
            let _ = (delta.area(), delta.bounds());
            let _ = differ.diff(&next, &prev, &DiffScope::default());
        }
    });
}

impl Bytes<'_> {
    /// `frame` with a few bytes changed (and sometimes other bounds): the same shape, so the
    /// differs compare pixels instead of short-circuiting on a size mismatch.
    fn frame_like(&mut self, frame: &Frame) -> Frame {
        let mut data = frame.data.to_vec();
        for _ in 0..self.u8() % 16 {
            if !data.is_empty() {
                let i = self.u32() as usize % data.len();
                data[i] = data[i].wrapping_add(self.u8() | 1);
            }
        }
        let bounds = if self.u8().is_multiple_of(4) { self.rect() } else { frame.bounds };
        Frame::new(frame.width, frame.height, frame.stride, frame.format, bounds, data)
    }
}

#[test]
fn settle_tracker_survives_hostile_geometry() {
    fuzz(&config("SettleTracker"), &corpus(), |bytes| {
        let mut b = Bytes(bytes);
        let area = b.rect();
        let cell = b.f64();
        let tolerance = Tolerance {
            masks: (0..b.u8() % 3).map(|_| b.rect()).collect(),
            ignore_area: b.f64(),
            noise: b.u8().is_multiple_of(2).then(|| NoiseOptions {
                min_repeats: u16::from(b.u8()),
                min_span: Duration::from_millis(u64::from(b.u8())),
                max_fraction: b.f64(),
            }),
        };
        let timing = TrackerTiming {
            quiet: Duration::from_millis(u64::from(b.u8())),
            min_wait: Duration::from_millis(u64::from(b.u8())),
            reaction_window: Duration::from_millis(u64::from(b.u8())),
        };
        let mut tracker = SettleTracker::new(area, cell, Duration::ZERO, timing, &tolerance);
        let mut at = Duration::ZERO;
        for _ in 0..b.u8() % 12 {
            at += Duration::from_millis(u64::from(b.u8()));
            let rects: Vec<Rect> = (0..b.u8() % 4).map(|_| b.rect()).collect();
            let delta = cu_wait::FrameDelta { rects };
            let _ = tracker.is_significant(&delta);
            let _ = tracker.observe(at, &delta);
        }
        let _ = (tracker.is_stable(), tracker.ready_at(), tracker.changed_fraction(), tracker.quiet_for());
        assert!(tracker.changed_rects().len() <= 1 << 16);
        let _ = (tracker.changed_bounds(), tracker.noise_rects());
    });
}
