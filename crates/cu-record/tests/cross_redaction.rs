//! Two independent "black out these rectangles" implementations — `cu_safety::apply_redactions`
//! (the guarded screen capture) and `cu_record::redact::paint` (frame redaction in recordings
//! and `scrub`) — must cover the same pixels for the same rectangles, including hostile ones
//! (NaN, infinite, enormous, negative, sub-pixel). For redaction, the only safe disagreement
//! is none: a rectangle one of them ignores is a secret the other one would have hidden.

use cu_core::{Frame, PixelFormat, Rect};

fn frame(format: PixelFormat, scale: f64) -> Frame {
    let (w, h) = (64u32, 40u32);
    let stride = w as usize * 4 + 8;
    let data: Vec<u8> = (0..stride * h as usize).map(|i| (i % 251) as u8 | 1).collect();
    Frame::new(w, h, stride, format, Rect::new(100.0, 50.0, w as f64 / scale, h as f64 / scale), data)
}

/// Pixel coordinates that `after` changed relative to `before`.
fn painted(before: &Frame, after: &Frame) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for y in 0..before.height {
        for x in 0..before.width {
            if before.rgba(x, y) != after.rgba(x, y) {
                out.push((x, y));
            }
        }
    }
    out
}

fn rects() -> Vec<Rect> {
    let (n, i) = (f64::NAN, f64::INFINITY);
    let mut v = vec![
        Rect::new(110.0, 55.0, 5.0, 5.0),
        Rect::new(110.25, 55.75, 0.1, 0.1),
        Rect::new(110.0, 55.0, 0.0, 5.0),
        Rect::new(110.0, 55.0, -5.0, 5.0),
        Rect::new(0.0, 0.0, 105.0, 52.0),
        Rect::new(150.0, 70.0, 100.0, 100.0),
        Rect::new(500.0, 500.0, 5.0, 5.0),
        Rect::new(-1e300, -1e300, 2e300, 2e300),
        Rect::new(0.0, 0.0, i, i),
        Rect::new(-i, -i, i, i),
        Rect::new(-i, 55.0, 20.0, 5.0),
        Rect::new(110.0, 55.0, i, 5.0),
        Rect::new(n, 55.0, 5.0, 5.0),
        Rect::new(110.0, n, 5.0, 5.0),
        Rect::new(110.0, 55.0, n, 5.0),
        Rect::new(110.0, 55.0, 5.0, n),
        Rect::new(n, n, n, n),
    ];
    // A sweep of fractional positions and sizes around pixel edges.
    for k in 0..40 {
        let f = k as f64 * 0.37;
        v.push(Rect::new(100.0 + f, 50.0 + f * 0.5, 0.3 + f * 0.11, 1.7 - f * 0.03));
    }
    v
}

#[test]
fn safety_and_record_redaction_cover_the_same_pixels() {
    for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
        for scale in [1.0, 2.0, 1.5] {
            let f = frame(format, scale);
            for r in rects() {
                let safety = painted(&f, &cu_safety::apply_redactions(&f, &[r]));
                let record = cu_record::redact::paint(&f, &[r], [0, 0, 0, 255])
                    .map(|out| painted(&f, &out))
                    .unwrap_or_default();
                assert_eq!(
                    safety.len(),
                    record.len(),
                    "{r:?} at scale {scale}: cu-safety painted {} pixels, cu-record {}",
                    safety.len(),
                    record.len()
                );
                assert_eq!(safety, record, "{r:?} at scale {scale}");
            }
        }
    }
}
