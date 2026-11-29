//! Differential tests between the lane's independent "did the frame change, and where?"
//! implementations, fed the same frame pairs:
//!
//! * [`SampledDiffer::exact`] (this crate),
//! * `ImageDiffer` (this crate over `cu_image::diff`, feature `image`),
//! * `cu_image::diff::{diff, frames_equal, content_hash}`,
//! * `cu_record::ContentHash::of_frame` (frame deduplication in trajectories).
//!
//! They must agree on *whether* anything changed, and every changed pixel must be covered by
//! the rectangles each differ reports. With a region scope, nothing outside the region may be
//! reported (that is what "only compare inside this rectangle" promises).

use cu_core::{Frame, PixelFormat, Rect};
use cu_wait::{DiffScope, FrameDiffer, SampledDiffer};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn base(width: u32, height: u32, pad: usize, format: PixelFormat, scale: f64, rng: &mut Rng) -> Frame {
    let stride = width as usize * 4 + pad;
    let mut data = vec![0u8; stride * height as usize];
    let flat = rng.next().to_le_bytes();
    for y in 0..height as usize {
        for x in 0..width as usize {
            let i = y * stride + x * 4;
            data[i..i + 4].copy_from_slice(&[flat[0], (x * 3) as u8, (y * 7) as u8, 255]);
        }
    }
    let bounds = Rect::new(10.0, 20.0, width as f64 / scale, height as f64 / scale);
    Frame::new(width, height, stride, format, bounds, data)
}

/// A copy of `f` with some pixels changed; returns the changed pixel coordinates.
fn mutate(f: &Frame, rng: &mut Rng) -> (Frame, Vec<(u32, u32)>) {
    let mut data = f.data.to_vec();
    let mut changed = Vec::new();
    let edits = rng.below(4);
    for _ in 0..edits {
        let (w, h) = (1 + rng.below(u64::from(f.width).min(9)), 1 + rng.below(u64::from(f.height).min(9)));
        let (x0, y0) = (rng.below(u64::from(f.width)), rng.below(u64::from(f.height)));
        let channel = rng.below(4) as usize;
        for y in y0..(y0 + h).min(u64::from(f.height)) {
            for x in x0..(x0 + w).min(u64::from(f.width)) {
                let i = y as usize * f.stride + x as usize * 4 + channel;
                data[i] ^= 1 << rng.below(8);
                changed.push((x as u32, y as u32));
            }
        }
    }
    // Junk in the row padding must never count as a change.
    for y in 0..f.height as usize {
        for byte in &mut data[y * f.stride + f.width as usize * 4..(y + 1) * f.stride] {
            *byte = rng.next() as u8;
        }
    }
    changed.sort_unstable();
    changed.dedup();
    let out = Frame::new(f.width, f.height, f.stride, f.format, f.bounds, data);
    (out, changed)
}

fn covered(rects: &[Rect], frame: &Frame, (x, y): (u32, u32)) -> bool {
    let c = frame.pixel_to_point(x as f64 + 0.5, y as f64 + 0.5);
    rects.iter().any(|r| r.contains(c))
}

/// A frame, a mutated copy, and the pixels that changed.
type Case = (Frame, Frame, Vec<(u32, u32)>);

fn cases() -> Vec<Case> {
    let mut rng = Rng(42);
    let mut out = Vec::new();
    for i in 0..300 {
        let (w, h) = (1 + rng.below(130) as u32, 1 + rng.below(90) as u32);
        let pad = if i % 3 == 0 { 4 * rng.below(5) as usize } else { 0 };
        let format = if i % 2 == 0 { PixelFormat::Bgra8 } else { PixelFormat::Rgba8 };
        let scale = [1.0, 2.0, 1.5][i % 3];
        let a = base(w, h, pad, format, scale, &mut rng);
        let (b, changed) = mutate(&a, &mut rng);
        out.push((a, b, changed));
    }
    out
}

#[test]
fn every_implementation_agrees_on_whether_a_frame_changed() {
    for (i, (a, b, changed)) in cases().into_iter().enumerate() {
        let truth = !changed.is_empty();
        let sampled = SampledDiffer::exact().diff(&a, &b, &DiffScope::default());
        let image = cu_image::diff::diff(&a, &b, &cu_image::DiffOptions::default()).unwrap();
        let verdicts = [
            ("SampledDiffer::exact", !sampled.is_empty()),
            ("cu_image::diff", !image.is_identical()),
            ("cu_image::frames_equal", !cu_image::diff::frames_equal(&a, &b)),
            ("cu_image::content_hash", cu_image::diff::content_hash(&a) != cu_image::diff::content_hash(&b)),
            (
                "cu_record::ContentHash",
                cu_record::ContentHash::of_frame(&a) != cu_record::ContentHash::of_frame(&b),
            ),
        ];
        for (name, verdict) in verdicts {
            assert_eq!(verdict, truth, "case {i}: {name} says changed={verdict} ({}x{})", a.width, a.height);
        }
        for &p in &changed {
            assert!(covered(&sampled.rects, &b, p), "case {i}: SampledDiffer misses pixel {p:?}");
            assert!(
                image.rects.iter().any(|r| r.contains_px(p)),
                "case {i}: cu_image::diff misses pixel {p:?}"
            );
        }
    }
}

#[test]
fn a_format_change_counts_as_a_change_everywhere() {
    let mut rng = Rng(7);
    let a = base(20, 10, 0, PixelFormat::Bgra8, 1.0, &mut rng);
    let b = Frame { format: PixelFormat::Rgba8, ..a.clone() };
    assert!(!SampledDiffer::exact().diff(&a, &b, &DiffScope::default()).is_empty());
    assert!(cu_image::diff::diff(&a, &b, &cu_image::DiffOptions::default()).is_err());
    assert!(!cu_image::diff::frames_equal(&a, &b));
    assert_ne!(cu_image::diff::content_hash(&a), cu_image::diff::content_hash(&b));
    assert_ne!(cu_record::ContentHash::of_frame(&a), cu_record::ContentHash::of_frame(&b));
}

trait ContainsPx {
    fn contains_px(&self, p: (u32, u32)) -> bool;
}

impl ContainsPx for cu_image::PixelRect {
    fn contains_px(&self, (x, y): (u32, u32)) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

#[cfg(feature = "image")]
mod image_differ {
    use super::*;
    use cu_wait::ImageDiffer;

    #[test]
    fn image_differ_agrees_with_the_sampled_differ() {
        for (i, (a, b, changed)) in cases().into_iter().enumerate() {
            let truth = !changed.is_empty();
            let delta = ImageDiffer::default().diff(&a, &b, &DiffScope::default());
            assert_eq!(!delta.is_empty(), truth, "case {i}");
            for &p in &changed {
                assert!(covered(&delta.rects, &b, p), "case {i}: ImageDiffer misses pixel {p:?}");
            }
        }
    }

    /// The region scope means "only compare inside this rectangle": a change outside it must
    /// not be reported, even when it shares a tile with the region.
    #[test]
    fn region_scope_is_honoured_by_both_differs() {
        let mut rng = Rng(9);
        for (i, (a, b, changed)) in cases().into_iter().enumerate() {
            // A region with arbitrary (non tile-aligned) edges, in points.
            let (fw, fh) = (a.bounds.width, a.bounds.height);
            let rx = a.bounds.x + fw * rng.below(100) as f64 / 100.0;
            let ry = a.bounds.y + fh * rng.below(100) as f64 / 100.0;
            let region = Rect::new(
                rx,
                ry,
                fw * (1 + rng.below(60)) as f64 / 100.0,
                fh * (1 + rng.below(60)) as f64 / 100.0,
            );
            let inside: Vec<_> = changed
                .iter()
                .copied()
                .filter(|&(x, y)| {
                    // A pixel is compared when the region touches it (rounded outward).
                    let p = b.pixel_to_point(x as f64, y as f64);
                    let cell = Rect::new(p.x, p.y, 1.0 / b.scale_x(), 1.0 / b.scale_y());
                    cell.intersection(&region).is_some_and(|r| r.width > 1e-6 && r.height > 1e-6)
                })
                .collect();
            let scope = DiffScope { region: Some(region), masks: &[] };
            let sampled = SampledDiffer::exact().diff(&a, &b, &scope);
            let image = ImageDiffer::default().diff(&a, &b, &scope);
            for (name, delta) in [("SampledDiffer", &sampled), ("ImageDiffer", &image)] {
                assert_eq!(
                    !delta.is_empty(),
                    !inside.is_empty(),
                    "case {i}: {name} with region {region:?}: {:?} (changes inside: {})",
                    delta.rects,
                    inside.len()
                );
                // Rectangles snap outward to whole pixels, so allow one pixel of slack.
                let slack = region.inset(-1.0 / b.scale_x().min(b.scale_y()) - 1e-9);
                for r in &delta.rects {
                    assert!(
                        slack.contains_rect(r),
                        "case {i}: {name} reported {r:?} outside region {region:?}"
                    );
                }
                for &(x, y) in &inside {
                    // Pixels the region only partly covers may be clipped: require overlap.
                    let o = b.pixel_to_point(x as f64, y as f64);
                    let cell = Rect::new(o.x, o.y, 1.0 / b.scale_x(), 1.0 / b.scale_y());
                    assert!(
                        delta.rects.iter().any(|r| r.intersects(&cell)),
                        "case {i}: {name} misses pixel {:?} in region",
                        (x, y)
                    );
                }
            }
        }
    }
}
