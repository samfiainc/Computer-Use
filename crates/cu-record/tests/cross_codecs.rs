//! Differential tests between this crate's built-in codecs and `cu-image`'s independent
//! implementations of the same formats (and the reference `qoi` crate): every encoder's output
//! must decode to the same pixels in every decoder.
//!
//! * built-in [`QoiEncoder`] (bytes in captured order) ↔ `cu_image::decode` and `qoi`;
//! * `cu-image` QOI (single- and multi-strip) → built-in [`QoiEncoder::decode`];
//! * [`encode_png_rgba`] → `cu_image::decode`;
//! * with `image-codecs`, every [`ImageEncoder`] round-trips through the trajectory codecs.

use cu_core::{Frame, PixelFormat, Rect};
use cu_image::{EncodeOptions, Format};
use cu_record::codec::encode_png_rgba;
use cu_record::{FrameEncoder, QoiEncoder};

/// Deterministic content that exercises every QOI op: runs, small and luma diffs, index hits,
/// full RGB and alpha changes.
fn pixels(width: u32, height: u32, seed: u32, kind: u8) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        s
    };
    let palette: Vec<[u8; 4]> = (0..7).map(|_| next().to_le_bytes()).collect();
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    let mut px = [10u8, 20, 30, 255];
    for y in 0..height {
        for x in 0..width {
            px = match kind {
                // Flat with occasional palette pixels: runs and index hits.
                0 => {
                    if (x + y) % 11 == 0 {
                        palette[(next() % 7) as usize]
                    } else {
                        [200, 200, 200, 255]
                    }
                }
                // Gradients: diff and luma ops.
                1 => [(x * 3) as u8, (y * 5) as u8, (x + y) as u8, 255],
                // Small random walks, including alpha.
                2 => {
                    let r = next();
                    [
                        px[0].wrapping_add((r & 3) as u8),
                        px[1].wrapping_add(((r >> 2) & 7) as u8),
                        px[2].wrapping_sub(((r >> 5) & 3) as u8),
                        if r % 17 == 0 { (r >> 8) as u8 } else { px[3] },
                    ]
                }
                // Pure noise with alpha.
                _ => next().to_le_bytes(),
            };
            out.extend_from_slice(&px);
        }
    }
    out
}

/// A frame with `pad` bytes of junk row padding.
fn frame(width: u32, height: u32, format: PixelFormat, pad: usize, seed: u32, kind: u8) -> Frame {
    let tight = pixels(width, height, seed, kind);
    let row = width as usize * 4;
    let stride = row + pad;
    let mut data = vec![0xA5u8; stride * height as usize];
    for y in 0..height as usize {
        data[y * stride..y * stride + row].copy_from_slice(&tight[y * row..(y + 1) * row]);
    }
    Frame::new(width, height, stride, format, Rect::new(0.0, 0.0, width as f64, height as f64), data)
}

fn tight(f: &Frame) -> Vec<u8> {
    (0..f.height).flat_map(|y| f.row(y).to_vec()).collect()
}

fn shapes() -> Vec<Frame> {
    let mut frames = Vec::new();
    let sizes = [(1, 1), (2, 1), (1, 3), (3, 2), (17, 5), (64, 33), (63, 1), (1, 70), (200, 9)];
    for (i, &(w, h)) in sizes.iter().enumerate() {
        for kind in 0..4u8 {
            for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
                frames.push(frame(w, h, format, (i % 3) * 4, i as u32 * 31 + kind as u32, kind));
            }
        }
    }
    frames
}

#[test]
fn builtin_qoi_decodes_identically_in_cu_image_and_the_reference_decoder() {
    for f in shapes() {
        let mut blob = Vec::new();
        QoiEncoder.encode(&f, &mut blob).unwrap();
        let want = tight(&f);
        // cu-image reads the channels as RGBA; the built-in codec stored captured order.
        let decoded = cu_image::decode::decode(&blob).unwrap();
        assert_eq!((decoded.width, decoded.height), (f.width, f.height));
        assert_eq!(tight(&decoded), want, "cu-image decode of built-in qoi {}x{}", f.width, f.height);
        let (header, reference) = qoi::decode_to_vec(&blob).unwrap();
        assert_eq!((header.width, header.height), (f.width, f.height));
        assert_eq!(reference, want, "reference decode of built-in qoi {}x{}", f.width, f.height);
        // And the built-in decoder agrees with itself.
        assert_eq!(QoiEncoder.decode(&blob).unwrap().data, want);
    }
}

#[test]
fn cu_image_qoi_decodes_identically_in_the_builtin_decoder() {
    let mut frames = shapes();
    // Big enough for cu-image to split the image into independently encoded strips.
    frames.push(frame(1024, 700, PixelFormat::Bgra8, 0, 5, 2));
    frames.push(frame(1500, 900, PixelFormat::Rgba8, 8, 6, 0));
    for f in frames {
        for parallel in [false, true] {
            let options =
                EncodeOptions { format: Format::Qoi, keep_alpha: true, parallel, ..Default::default() };
            let blob = cu_image::encode(&f, &options).unwrap();
            // cu-image writes canonical RGBA.
            let want = tight(&cu_image::convert::to_format(&f, PixelFormat::Rgba8));
            let got = QoiEncoder.decode(&blob).unwrap();
            assert_eq!((got.width, got.height), (f.width, f.height));
            assert_eq!(
                got.data, want,
                "built-in decode of cu-image qoi {}x{} parallel={parallel}",
                f.width, f.height
            );
            assert_eq!(QoiEncoder.dimensions(&blob), Some((f.width, f.height)));
        }
    }
}

#[test]
fn builtin_png_decodes_identically_in_cu_image() {
    let mut frames = shapes();
    frames.push(frame(9000, 2, PixelFormat::Rgba8, 0, 9, 1)); // rows wider than deflate's window
    for f in frames {
        let rgba = tight(&cu_image::convert::to_format(&f, PixelFormat::Rgba8));
        let png = encode_png_rgba(f.width, f.height, &rgba);
        let decoded = cu_image::decode::decode(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (f.width, f.height));
        assert_eq!(tight(&decoded), rgba, "cu-image decode of built-in png {}x{}", f.width, f.height);
    }
}

#[cfg(feature = "image-codecs")]
#[test]
fn image_codecs_round_trip_through_the_trajectory_registry() {
    use std::sync::Arc;

    use cu_record::{Codecs, ImageEncoder};

    let mut codecs = Codecs::default();
    for codec in [ImageEncoder::png(), ImageEncoder::qoi(), ImageEncoder::webp()] {
        codecs.register(Arc::new(codec));
    }
    for f in shapes() {
        for name in ["qoi", "raw", "png", "qoi-rgba", "webp"] {
            let codec = codecs.get(name).unwrap();
            let mut blob = Vec::new();
            codec.encode(&f, &mut blob).unwrap();
            let got = codec.decode_as(&blob, f.format).unwrap();
            assert_eq!(got.data, tight(&f), "{name} {}x{} {:?}", f.width, f.height, f.format);
            if let Some(dims) = codec.dimensions(&blob) {
                assert_eq!(dims, (f.width, f.height), "{name} header");
            }
        }
    }
}

/// A zero-area capture (an empty window, a clipped region) must either be refused by the
/// encoder or decode back to zero area; a codec that writes a blob it cannot read back makes
/// the trajectory unreadable at that frame.
#[test]
fn zero_area_frames_round_trip_or_are_refused() {
    #[cfg_attr(not(feature = "image-codecs"), allow(unused_mut))]
    let mut codecs: Vec<Box<dyn FrameEncoder>> = vec![Box::new(QoiEncoder), Box::new(cu_record::RawEncoder)];
    #[cfg(feature = "image-codecs")]
    {
        use cu_record::ImageEncoder;
        codecs.extend(
            [ImageEncoder::png(), ImageEncoder::qoi(), ImageEncoder::webp()].map(|c| Box::new(c) as _),
        );
    }
    for (w, h) in [(0, 0), (0, 5), (5, 0)] {
        let f = Frame::new(w, h, w as usize * 4, PixelFormat::Bgra8, Rect::default(), Vec::<u8>::new());
        for codec in &codecs {
            let mut blob = Vec::new();
            if codec.encode(&f, &mut blob).is_err() {
                continue;
            }
            let got = codec.decode_as(&blob, f.format);
            let got =
                got.unwrap_or_else(|e| panic!("{} wrote a {w}x{h} blob it cannot read: {e}", codec.name()));
            assert_eq!((got.width as u64 * got.height as u64, got.data.len()), (0, 0), "{}", codec.name());
        }
    }
}
