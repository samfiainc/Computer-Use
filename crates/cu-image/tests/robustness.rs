//! Adversarial tests through the public API: every encoder's output checked by independent
//! decoders over many shapes and contents, and every decoder fed malformed input.
//!
//! The release profile builds with `panic = "abort"`, so "returns an error" really has to
//! mean that: a panic inside a decoder would take the whole process down.

use cu_core::{Frame, PixelFormat, Rect};
use cu_image::decode::{decode, sniff};
use cu_image::encode::{encode, EncodeOptions, Format, JpegOptions, PngCompression, PngFilter, PngOptions};
use cu_image::synth;

/// xorshift32, so failures reproduce.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n.max(1)
    }
}

#[derive(Debug, Clone, Copy)]
enum Content {
    /// Every byte zero, alpha included.
    Zero,
    /// Every byte 0xFF.
    Full,
    Noise,
    Gradient,
    /// One-pixel vertical stripes: the worst case for the Sub filter's zero runs.
    Stripes,
    Checker,
    /// A crop of the synthetic desktop (text, flat chrome, photo, wallpaper).
    Desktop,
}

const CONTENTS: [Content; 7] = [
    Content::Zero,
    Content::Full,
    Content::Noise,
    Content::Gradient,
    Content::Stripes,
    Content::Checker,
    Content::Desktop,
];

fn make(w: u32, h: u32, pad: usize, format: PixelFormat, content: Content, seed: u32) -> Frame {
    let stride = w as usize * 4 + pad;
    // Padding bytes are garbage on purpose: no encoder may read them.
    let mut data = vec![0xA7u8; stride * h as usize];
    let desktop = matches!(content, Content::Desktop).then(|| synth::desktop(w.max(64), h.max(64)));
    let mut rng = Rng(seed | 1);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let px = match content {
                Content::Zero => [0; 4],
                Content::Full => [255; 4],
                Content::Noise => rng.next().to_le_bytes(),
                Content::Gradient => [x as u8, y as u8, (x * 3 + y) as u8, 255 - (x / 7) as u8],
                Content::Stripes => {
                    if x % 2 == 0 {
                        [0, 0, 0, 255]
                    } else {
                        [255, 255, 255, 255]
                    }
                }
                Content::Checker => {
                    if (x / 3 + y / 3) % 2 == 0 {
                        [10, 200, 30, 255]
                    } else {
                        [200, 10, 90, 128]
                    }
                }
                Content::Desktop => {
                    let d = desktop.as_ref().unwrap();
                    let p = d.rgba(x as u32, y as u32);
                    [p[2], p[1], p[0], p[3]]
                }
            };
            let i = y * stride + x * 4;
            data[i..i + 4].copy_from_slice(&px);
        }
    }
    Frame::new(w, h, stride, format, Rect::new(0.0, 0.0, w as f64, h as f64), data)
}

fn expected_rgba(f: &Frame, keep_alpha: bool) -> Vec<u8> {
    let mut v = f.to_rgba();
    if !keep_alpha {
        v.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    }
    v
}

/// Inflate a PNG's IDAT with zlib-rs (through flate2), which verifies the Adler-32, and check
/// every chunk CRC. This is a second inflater, independent of the one inside the `png` crate.
fn inflate_png(bytes: &[u8]) -> Vec<u8> {
    let mut i = 8;
    let mut idat = Vec::new();
    while i < bytes.len() {
        let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        let body = &bytes[i + 4..i + 8 + len];
        let crc = u32::from_be_bytes(bytes[i + 8 + len..i + 12 + len].try_into().unwrap());
        assert_eq!(crc, crc32fast::hash(body), "chunk CRC");
        if &body[..4] == b"IDAT" {
            idat.extend_from_slice(&body[4..]);
        }
        i += 12 + len;
    }
    assert_eq!(i, bytes.len());
    let mut out = Vec::new();
    let mut z = flate2::Decompress::new(true);
    loop {
        out.reserve(1 << 16);
        let consumed = z.total_in() as usize;
        let status = z
            .decompress_vec(&idat[consumed..], &mut out, flate2::FlushDecompress::Finish)
            .expect("valid zlib");
        if status == flate2::Status::StreamEnd {
            break;
        }
    }
    assert_eq!(z.total_in() as usize, idat.len(), "trailing bytes after the zlib stream");
    out
}

/// Decode with the `png` crate directly (not through `cu_image::decode`), returning RGBA.
fn png_crate_decode(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().expect("png header");
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).expect("png data");
    let n = (info.width * info.height) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..n * 4].to_vec(),
        png::ColorType::Rgb => {
            buf[..n * 3].as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
        }
        other => panic!("unexpected colour type {other:?}"),
    };
    (info.width, info.height, rgba)
}

#[test]
fn png_is_valid_for_many_shapes_contents_and_options() {
    let shapes: &[(u32, u32, usize)] = &[
        (1, 1, 0),
        (1, 1, 4),
        (1, 9, 0),
        (9, 1, 12),
        (2, 2, 0),
        (3, 5, 4),
        (5, 3, 0),
        (7, 7, 8),
        (8, 8, 0),
        (15, 4, 4),
        (16, 16, 0),
        (17, 3, 60),
        (31, 33, 0),
        (33, 2, 4),
        (63, 5, 0),
        (64, 3, 0),
        (65, 4, 12),
        (127, 2, 0),
        (257, 3, 4),
        (1000, 2, 0),
    ];
    use PngCompression::*;
    let filters = [
        PngFilter::Paeth,
        PngFilter::Up,
        PngFilter::Sub,
        PngFilter::Average,
        PngFilter::Adaptive,
        PngFilter::None,
    ];
    let mut checked = 0;
    for (k, &(w, h, pad)) in shapes.iter().enumerate() {
        for (c, content) in CONTENTS.into_iter().enumerate() {
            let format = if (k + c) % 2 == 0 { PixelFormat::Bgra8 } else { PixelFormat::Rgba8 };
            let f = make(w, h, pad, format, content, (k * 31 + c) as u32);
            for keep_alpha in [false, true] {
                let want = expected_rgba(&f, keep_alpha);
                for (i, filter) in filters.into_iter().enumerate() {
                    // Rotate through the compressors rather than taking the full product.
                    let compression = [Fastest, Fastest, Level(1), Stored, Level(9), Fastest][(i + k) % 6];
                    for parallel in [true, false] {
                        let opts = EncodeOptions {
                            png: PngOptions { compression, filter },
                            keep_alpha,
                            parallel,
                            ..EncodeOptions::png()
                        };
                        let bytes = encode(&f, &opts).unwrap();
                        let label = format!("{w}x{h}+{pad} {content:?} {format:?} {opts:?}");
                        let raw = inflate_png(&bytes);
                        let bpp = if keep_alpha { 4 } else { 3 };
                        assert_eq!(raw.len(), h as usize * (1 + w as usize * bpp), "{label}");
                        let (dw, dh, px) = png_crate_decode(&bytes);
                        assert_eq!((dw, dh), (w, h), "{label}");
                        assert!(px == want, "{label}: pixels differ");
                        checked += 1;
                    }
                }
            }
        }
    }
    assert_eq!(checked, shapes.len() * CONTENTS.len() * 2 * 6 * 2);
}

#[test]
fn png_strip_edge_cases_stay_valid() {
    // One row wider than a whole strip (each strip is then a single row), a tall image with
    // many strips and an uneven last one, and a two-row image.
    for (w, h, content) in [
        (140_000u32, 3u32, Content::Gradient),
        (140_000, 2, Content::Noise),
        (300, 2_901, Content::Desktop),
        (1_281, 803, Content::Stripes),
        (5_000, 2, Content::Zero),
    ] {
        let f = make(w, h, 8, PixelFormat::Bgra8, content, 7);
        for keep_alpha in [false, true] {
            let want = expected_rgba(&f, keep_alpha);
            let opts = EncodeOptions { keep_alpha, ..EncodeOptions::png() };
            let par = encode(&f, &opts).unwrap();
            let ser = encode(&f, &EncodeOptions { parallel: false, ..opts }).unwrap();
            for bytes in [&par, &ser] {
                assert_eq!(
                    inflate_png(bytes).len(),
                    h as usize * (1 + w as usize * if keep_alpha { 4 } else { 3 })
                );
                let (_, _, px) = png_crate_decode(bytes);
                assert!(px == want, "{w}x{h} {content:?} alpha={keep_alpha}");
            }
        }
    }
}

#[test]
fn qoi_and_jpeg_handle_odd_shapes_and_contents() {
    for &(w, h, pad) in &[(1u32, 1u32, 0usize), (2, 3, 4), (17, 9, 0), (33, 65, 12), (300, 257, 4)] {
        for content in CONTENTS {
            let f = make(w, h, pad, PixelFormat::Bgra8, content, w ^ h);
            for keep_alpha in [false, true] {
                let q = encode(&f, &EncodeOptions { keep_alpha, ..EncodeOptions::qoi() }).unwrap();
                let (hdr, px) = qoi::decode_to_vec(&q).unwrap();
                assert_eq!((hdr.width, hdr.height), (w, h));
                let px: Vec<u8> = if keep_alpha {
                    px
                } else {
                    px.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
                };
                assert!(px == expected_rgba(&f, keep_alpha), "QOI {w}x{h} {content:?}");
            }
            for chroma_subsampling in [true, false] {
                let opts = EncodeOptions {
                    jpeg: JpegOptions { quality: 90, chroma_subsampling },
                    ..EncodeOptions::jpeg(90)
                };
                let j = encode(&f, &opts).unwrap();
                let d = decode(&j).unwrap();
                assert_eq!((d.width, d.height), (w, h));
            }
        }
    }
}

/// Valid files of every format, small enough to mutate thousands of times.
fn corpus() -> Vec<(Format, Vec<u8>)> {
    let f = make(23, 17, 4, PixelFormat::Bgra8, Content::Desktop, 1);
    let g = make(40, 9, 0, PixelFormat::Rgba8, Content::Checker, 2);
    let mut out = Vec::new();
    for frame in [&f, &g] {
        for opts in [
            EncodeOptions::png(),
            EncodeOptions { keep_alpha: true, ..EncodeOptions::png() },
            EncodeOptions {
                png: PngOptions { compression: PngCompression::Level(6), filter: PngFilter::Adaptive },
                ..EncodeOptions::png()
            },
            EncodeOptions::jpeg(80),
            EncodeOptions {
                jpeg: JpegOptions { quality: 95, chroma_subsampling: false },
                ..EncodeOptions::jpeg(95)
            },
            EncodeOptions::qoi(),
            EncodeOptions { keep_alpha: true, ..EncodeOptions::qoi() },
            EncodeOptions::webp(),
            EncodeOptions { keep_alpha: true, ..EncodeOptions::webp() },
        ] {
            out.push((opts.format, encode(frame, &opts).unwrap()));
        }
    }
    // A restart-marker JPEG from the parallel strip path.
    out.push((Format::Jpeg, encode(&synth::desktop(800, 600), &EncodeOptions::jpeg(50)).unwrap()));
    out
}

fn mutate(bytes: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut v = bytes.to_vec();
    for _ in 0..1 + rng.below(4) {
        match rng.below(7) {
            0 | 1 => {
                // Flip a byte, avoiding the magic so the right decoder still runs.
                let i = 4 + rng.below(v.len().saturating_sub(4));
                if i < v.len() {
                    v[i] ^= 1 << rng.below(8);
                }
            }
            2 => {
                let i = 4 + rng.below(v.len().saturating_sub(4));
                if i < v.len() {
                    v[i] = [0, 0xFF, 0x7F, 0x80][rng.below(4)];
                }
            }
            3 => {
                let n = 4 + rng.below(v.len().saturating_sub(4));
                v.truncate(n);
            }
            4 => {
                let i = 4 + rng.below(v.len().saturating_sub(4));
                let junk: Vec<u8> = (0..rng.below(16)).map(|_| rng.next() as u8).collect();
                v.splice(i.min(v.len())..i.min(v.len()), junk);
            }
            5 => {
                // Overwrite a header-ish region (dimensions live there in every format).
                let i = 4 + rng.below(32.min(v.len().saturating_sub(4)));
                for j in i..(i + 4).min(v.len()) {
                    v[j] = rng.next() as u8;
                }
            }
            _ => {
                let i = 4 + rng.below(v.len().saturating_sub(4));
                let n = rng.below(24);
                let end = (i + n).min(v.len());
                if i < end {
                    v.drain(i..end);
                }
            }
        }
    }
    v
}

#[test]
fn decoders_reject_malformed_input_without_panicking() {
    let corpus = corpus();
    // `CU_IMAGE_FUZZ_ROUNDS` / `CU_IMAGE_FUZZ_SEED` turn this into a longer fuzzing run.
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u32>().ok());
    let mut rng = Rng(env("CU_IMAGE_FUZZ_SEED").unwrap_or(0x1234_5677) | 1);
    let mut rejected = 0usize;
    let rounds = env("CU_IMAGE_FUZZ_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 200 } else { 4000 });
    for (format, bytes) in &corpus {
        // Every truncation of the file.
        for n in 0..bytes.len().min(600) {
            let _ = decode(&bytes[..n]);
        }
        for _ in 0..rounds {
            let m = mutate(bytes, &mut rng);
            match decode(&m) {
                Ok(f) => assert_eq!(f.data.len(), f.width as usize * f.height as usize * 4, "{format:?}"),
                Err(_) => rejected += 1,
            }
        }
    }
    assert!(rejected > 0);
    // Garbage that only carries the magic bytes.
    for magic in [&b"\x89PNG\r\n\x1a\n"[..], b"\xFF\xD8\xFF", b"qoif", b"RIFF\0\0\0\0WEBP"] {
        for _ in 0..rounds {
            let mut v = magic.to_vec();
            v.extend((0..rng.below(300)).map(|_| rng.next() as u8));
            let _ = decode(&v);
        }
        assert!(decode(magic).is_err());
        assert!(sniff(magic).is_some());
    }
}

#[test]
fn qoi_header_cannot_force_a_huge_allocation() {
    // A 22-byte file claiming 20000 x 20000 pixels must be rejected up front rather than
    // allocating 1.6 GB first.
    let mut v = b"qoif".to_vec();
    v.extend_from_slice(&20_000u32.to_be_bytes());
    v.extend_from_slice(&20_000u32.to_be_bytes());
    v.extend_from_slice(&[3, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let t = std::time::Instant::now();
    assert!(decode(&v).is_err());
    assert!(t.elapsed() < std::time::Duration::from_millis(50), "took {:?}", t.elapsed());
}
