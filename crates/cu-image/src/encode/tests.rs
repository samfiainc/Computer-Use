use cu_core::{Frame, PixelFormat, Point, Rect};
use proptest::prelude::*;

use super::*;
use crate::decode::{decode, decode_as, sniff};
use crate::synth;

/// A frame with row padding, non-opaque alpha and enough structure to exercise every op.
fn test_frame(w: u32, h: u32, pad: usize, format: PixelFormat, seed: u32) -> Frame {
    let stride = w as usize * 4 + pad;
    let mut data = vec![0xCDu8; stride * h as usize];
    let mut s = seed.wrapping_mul(747796405).max(1);
    for y in 0..h {
        for x in 0..w {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let i = y as usize * stride + x as usize * 4;
            // Mix flat runs, smooth gradients and noise.
            let px = match (x / 8 + y / 8) % 3 {
                0 => [40, 90, 200, 255],
                1 => [x as u8, y as u8, (x + y) as u8, 255 - (x % 5) as u8],
                _ => [s as u8, (s >> 8) as u8, (s >> 16) as u8, (s >> 24) as u8],
            };
            data[i..i + 4].copy_from_slice(&px);
        }
    }
    Frame::new(w, h, stride, format, Rect::new(5.0, 7.0, w as f64 / 2.0, h as f64 / 2.0), data)
}

fn rgba_of(f: &Frame, keep_alpha: bool) -> Vec<u8> {
    let mut v = f.to_rgba();
    if !keep_alpha {
        v.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    }
    v
}

/// Walk the PNG chunks, verify every CRC, and inflate IDAT with a checksum-verifying zlib.
fn validate_png(bytes: &[u8]) -> Vec<u8> {
    assert_eq!(&bytes[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut i = 8;
    let mut idat = Vec::new();
    let mut kinds = Vec::new();
    while i < bytes.len() {
        let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        let kind = &bytes[i + 4..i + 8];
        let data = &bytes[i + 8..i + 8 + len];
        let crc = u32::from_be_bytes(bytes[i + 8 + len..i + 12 + len].try_into().unwrap());
        assert_eq!(
            crc,
            crc32fast::hash(&bytes[i + 4..i + 8 + len]),
            "CRC of {:?}",
            std::str::from_utf8(kind)
        );
        if kind == b"IDAT" {
            idat.extend_from_slice(data);
        }
        kinds.push(kind.to_vec());
        i += 12 + len;
    }
    assert_eq!(kinds.first().unwrap(), b"IHDR");
    assert_eq!(kinds.last().unwrap(), b"IEND");
    // flate2's zlib decoder checks the Adler-32 trailer and rejects trailing garbage.
    let mut raw = Vec::new();
    let mut z = flate2::Decompress::new(true);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let (before_in, before_out) = (z.total_in() as usize, z.total_out() as usize);
        let status = z
            .decompress(&idat[before_in..], &mut buf, flate2::FlushDecompress::None)
            .expect("valid zlib stream");
        raw.extend_from_slice(&buf[..z.total_out() as usize - before_out]);
        if status == flate2::Status::StreamEnd {
            break;
        }
        assert!(
            z.total_in() as usize > before_in || z.total_out() as usize > before_out,
            "zlib stream stalled"
        );
    }
    assert_eq!(z.total_in() as usize, idat.len(), "bytes after the zlib stream");
    raw
}

#[test]
fn png_round_trips_across_options() {
    let filters = [
        PngFilter::None,
        PngFilter::Sub,
        PngFilter::Up,
        PngFilter::Average,
        PngFilter::Paeth,
        PngFilter::Adaptive,
    ];
    for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
        for (w, h, pad) in [(1, 1, 0), (7, 3, 4), (64, 64, 0), (333, 211, 12)] {
            let f = test_frame(w, h, pad, format, w + h);
            for filter in filters {
                for keep_alpha in [false, true] {
                    use PngCompression::*;
                    for (compression, parallel) in [
                        (Stored, true),
                        (Fastest, true),
                        (Fastest, false),
                        (Level(1), true),
                        (Level(1), false),
                        (Level(6), true),
                    ] {
                        let opts = EncodeOptions {
                            png: PngOptions { compression, filter },
                            keep_alpha,
                            parallel,
                            ..EncodeOptions::png()
                        };
                        let bytes = encode(&f, &opts).unwrap();
                        let raw = validate_png(&bytes);
                        assert_eq!(raw.len(), h as usize * (1 + w as usize * if keep_alpha { 4 } else { 3 }));
                        let back = decode(&bytes).unwrap();
                        assert_eq!((back.width, back.height), (w, h));
                        assert_eq!(
                            &back.data[..],
                            &rgba_of(&f, keep_alpha)[..],
                            "{format:?} {w}x{h} {filter:?} a={keep_alpha} c={compression:?} p={parallel}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn png_strips_stitch_into_one_valid_stream() {
    // Big enough for many strips; rows not divisible by the strip count.
    let f = test_frame(1201, 1103, 8, PixelFormat::Bgra8, 3);
    let mut sizes = Vec::new();
    for compression in [PngCompression::Fastest, PngCompression::Level(1)] {
        for filter in [PngFilter::None, PngFilter::Up, PngFilter::Paeth, PngFilter::Adaptive] {
            let opts = EncodeOptions { png: PngOptions { compression, filter }, ..EncodeOptions::png() };
            let par = encode(&f, &opts).unwrap();
            let ser = encode(&f, &EncodeOptions { parallel: false, ..opts }).unwrap();
            // Same scanlines either way, bit for bit.
            assert_eq!(validate_png(&par), validate_png(&ser), "{compression:?} {filter:?}");
            assert_eq!(
                &decode(&par).unwrap().data[..],
                &rgba_of(&f, false)[..],
                "{compression:?} {filter:?}"
            );
            // Restarting per strip costs little.
            assert!(
                (par.len() as f64) < ser.len() as f64 * 1.05,
                "{compression:?} {filter:?}: {} vs {}",
                par.len(),
                ser.len()
            );
            sizes.push(par.len());
        }
    }
    assert!(sizes.iter().all(|&s| s < 1201 * 1103 * 3));
}

#[test]
fn png_compresses_ui_content_and_levels_trade_size() {
    let f = synth::desktop(1280, 800);
    let size = |compression| {
        encode(
            &f,
            &EncodeOptions { png: PngOptions { compression, ..Default::default() }, ..EncodeOptions::png() },
        )
        .unwrap()
        .len()
    };
    let (stored, fastest, fast, best) = (
        size(PngCompression::Stored),
        size(PngCompression::Fastest),
        size(PngCompression::Level(1)),
        size(PngCompression::Level(9)),
    );
    assert!(stored > 1280 * 800 * 3, "stored must not compress");
    assert!(fastest < stored / 3, "the default should compress a desktop well: {fastest} vs {stored}");
    assert!(fast < stored / 3 && best <= fast);
    // The specialised encoder is in the same league as zlib level 1.
    assert!((fastest as f64) < fast as f64 * 1.25, "fastest {fastest} vs zlib-1 {fast}");
    let bytes = encode(&f, &EncodeOptions::png()).unwrap();
    assert_eq!(&decode_as(&bytes, PixelFormat::Bgra8).unwrap().data[..], &f.data[..]);
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mut se = 0u64;
    let mut n = 0u64;
    for (p, q) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        for c in 0..3 {
            let d = p[c] as i64 - q[c] as i64;
            se += (d * d) as u64;
            n += 1;
        }
    }
    if se == 0 {
        return f64::INFINITY;
    }
    10.0 * (255.0f64 * 255.0 / (se as f64 / n as f64)).log10()
}

#[test]
fn jpeg_parallel_stitching_decodes_identically_to_serial() {
    // Sizes that are and are not multiples of the 16 px MCU, in both chroma modes.
    for (w, h) in [(640, 480), (1001, 777), (333, 1300), (2000, 64)] {
        let f = synth::desktop(w.max(640), h.max(400));
        let f = crate::util::crop_pixels(&f, crate::PixelRect::new(0, 0, w.min(f.width), h.min(f.height)))
            .unwrap();
        for chroma_subsampling in [true, false] {
            for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
                let f = crate::convert::to_format(&f, format);
                let opts = EncodeOptions {
                    jpeg: JpegOptions { quality: 85, chroma_subsampling },
                    ..EncodeOptions::jpeg(85)
                };
                let par = encode(&f, &opts).unwrap();
                let ser = encode(&f, &EncodeOptions { parallel: false, ..opts }).unwrap();
                assert_eq!(sniff(&par), Some(Format::Jpeg));
                let (dp, ds) = (decode(&par).unwrap(), decode(&ser).unwrap());
                assert_eq!((dp.width, dp.height), (f.width, f.height));
                assert_eq!(
                    dp.data, ds.data,
                    "{}x{} chroma={chroma_subsampling} {format:?}",
                    f.width, f.height
                );
                let q = psnr(&dp.data, &f.to_rgba());
                assert!(q > 28.0, "PSNR {q:.1} dB at {}x{}", f.width, f.height);
                if f.width as usize * f.height as usize >= 200_000 {
                    assert!(par.windows(2).any(|m| m == [0xFF, 0xDD]), "expected a restart interval");
                }
            }
        }
    }
}

#[test]
fn jpeg_quality_trades_size_for_fidelity() {
    let f = synth::desktop(800, 600);
    let reference = f.to_rgba();
    let run = |q| {
        let b = encode(&f, &EncodeOptions::jpeg(q)).unwrap();
        (b.len(), psnr(&decode(&b).unwrap().data, &reference))
    };
    let (lo, mid, hi) = (run(30), run(80), run(97));
    assert!(lo.0 < mid.0 && mid.0 < hi.0, "{lo:?} {mid:?} {hi:?}");
    assert!(lo.1 < mid.1 && mid.1 < hi.1, "{lo:?} {mid:?} {hi:?}");
    // 4:4:4 is bigger and at least as faithful.
    let full = encode(
        &f,
        &EncodeOptions {
            jpeg: JpegOptions { quality: 80, chroma_subsampling: false },
            ..EncodeOptions::jpeg(80)
        },
    )
    .unwrap();
    assert!(full.len() > mid.0);
    assert!(psnr(&decode(&full).unwrap().data, &reference) >= mid.1);
    // Tiny and odd-sized images work too.
    for (w, h) in [(1, 1), (3, 17), (17, 3)] {
        let t = test_frame(w, h, 4, PixelFormat::Bgra8, 1);
        let d = decode(&encode(&t, &EncodeOptions::jpeg(90)).unwrap()).unwrap();
        assert_eq!((d.width, d.height), (w, h));
    }
}

#[test]
fn qoi_golden_bytes() {
    let header = |w: u8, h: u8, ch: u8| vec![b'q', b'o', b'i', b'f', 0, 0, 0, w, 0, 0, 0, h, ch, 0];
    let end = [0u8, 0, 0, 0, 0, 0, 0, 1];
    let frame = |px: &[[u8; 4]], w: u32| {
        Frame::new(w, px.len() as u32 / w, w as usize * 4, PixelFormat::Rgba8, Rect::default(), px.concat())
    };
    // Two opaque black pixels equal the decoder's initial pixel: a single run of 2.
    let bytes = encode(&frame(&[[0, 0, 0, 255]; 2], 2), &EncodeOptions::qoi()).unwrap();
    assert_eq!(bytes, [header(2, 1, 3), vec![0xC1], end.to_vec()].concat());
    // A full RGB op, a +1/+1/+1 DIFF, a LUMA step, then an INDEX hit on the first colour.
    let px = [[100, 50, 20, 255], [101, 51, 21, 255], [111, 61, 31, 255], [100, 50, 20, 255]];
    let bytes = encode(&frame(&px, 4), &EncodeOptions::qoi()).unwrap();
    let slot = (100 * 3 + 50 * 5 + 20 * 7 + 255 * 11) % 64;
    assert_eq!(
        bytes,
        [
            header(4, 1, 3),
            vec![0xFE, 100, 50, 20, 0x40 | 3 << 4 | 3 << 2 | 3, 0x80 | (10 + 32), 8 << 4 | 8, slot as u8],
            end.to_vec()
        ]
        .concat()
    );
    // With alpha kept, a transparent pixel needs the RGBA op.
    let opts = EncodeOptions { keep_alpha: true, ..EncodeOptions::qoi() };
    let bytes = encode(&frame(&[[1, 2, 3, 4]], 1), &opts).unwrap();
    assert_eq!(bytes, [header(1, 1, 4), vec![0xFF, 1, 2, 3, 4], end.to_vec()].concat());
}

#[test]
fn qoi_matches_the_reference_implementation() {
    for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
        for (w, h, pad) in [(1, 1, 0), (5, 9, 8), (64, 64, 0), (130, 77, 4), (700, 500, 0)] {
            let f = test_frame(w, h, pad, format, w * 3 + h);
            for keep_alpha in [false, true] {
                let want = rgba_of(&f, keep_alpha);
                let serial =
                    encode(&f, &EncodeOptions { keep_alpha, parallel: false, ..EncodeOptions::qoi() })
                        .unwrap();
                // Single-threaded output is byte-identical to the reference encoder.
                let reference = if keep_alpha {
                    ::qoi::encode_to_vec(&want, w, h).unwrap()
                } else {
                    let rgb: Vec<u8> =
                        want.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
                    ::qoi::encode_to_vec(&rgb, w, h).unwrap()
                };
                if serial != reference {
                    let i = serial
                        .iter()
                        .zip(&reference)
                        .position(|(a, b)| a != b)
                        .unwrap_or(serial.len().min(reference.len()));
                    panic!(
                        "{format:?} {w}x{h} alpha={keep_alpha}: differ at {i}: ours {:?} reference {:?}",
                        &serial[i.saturating_sub(8)..(i + 8).min(serial.len())],
                        &reference[i.saturating_sub(8)..(i + 8).min(reference.len())]
                    );
                }
                // Multi-threaded output differs but decodes identically, by both decoders.
                let parallel = encode(&f, &EncodeOptions { keep_alpha, ..EncodeOptions::qoi() }).unwrap();
                for bytes in [&serial, &parallel] {
                    assert_eq!(&decode(bytes).unwrap().data[..], &want[..]);
                    let (hdr, px) = ::qoi::decode_to_vec(bytes).unwrap();
                    assert_eq!((hdr.width, hdr.height), (w, h));
                    let px: Vec<u8> = if keep_alpha {
                        px
                    } else {
                        px.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
                    };
                    assert_eq!(px, want, "{format:?} {w}x{h} alpha={keep_alpha} via reference decoder");
                }
                if w * h >= 300_000 {
                    assert_ne!(serial, parallel, "expected the strip path");
                    assert!(parallel.len() < serial.len() + 4096);
                }
            }
        }
    }
}

#[test]
fn qoi_decoder_rejects_garbage() {
    let good = encode(&test_frame(9, 9, 0, PixelFormat::Bgra8, 1), &EncodeOptions::qoi()).unwrap();
    assert!(crate::encode::qoi::decode(&good[..good.len() - 12], u64::MAX).is_err());
    assert!(crate::encode::qoi::decode(b"qoif", u64::MAX).is_err());
    let mut huge = good.clone();
    huge[4..12].copy_from_slice(&[0xFF; 8]);
    assert!(crate::encode::qoi::decode(&huge, u64::MAX).is_err());
    assert!(decode(b"definitely not an image").is_err());
    assert!(decode(&good[..3]).is_err());
}

#[test]
fn webp_is_lossless() {
    for keep_alpha in [false, true] {
        let f = test_frame(97, 53, 8, PixelFormat::Bgra8, 4);
        let bytes = encode(&f, &EncodeOptions { keep_alpha, ..EncodeOptions::webp() }).unwrap();
        assert_eq!(sniff(&bytes), Some(Format::WebP));
        assert_eq!(&decode(&bytes).unwrap().data[..], &rgba_of(&f, keep_alpha)[..]);
    }
}

#[test]
fn golden_png_decodes_to_known_pixels() {
    // 3x2 RGB written by CPython's zlib at level 9.
    const PNG: [u8; 81] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 2, 8, 2, 0, 0, 0,
        18, 22, 241, 77, 0, 0, 0, 24, 73, 68, 65, 84, 120, 218, 99, 248, 207, 192, 192, 0, 193, 92, 34, 114,
        26, 70, 54, 255, 255, 255, 7, 0, 55, 135, 6, 205, 173, 176, 90, 147, 0, 0, 0, 0, 73, 69, 78, 68, 174,
        66, 96, 130,
    ];
    let f = decode(&PNG).unwrap();
    assert_eq!((f.width, f.height, f.format), (3, 2, PixelFormat::Rgba8));
    assert_eq!(f.bounds, Rect::new(0.0, 0.0, 3.0, 2.0));
    let want: [[u8; 4]; 6] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [10, 20, 30, 255],
        [40, 50, 60, 255],
        [255, 255, 255, 255],
    ];
    assert_eq!(&f.data[..], want.concat());
    let bgra = decode_as(&PNG, PixelFormat::Bgra8).unwrap();
    assert_eq!(bgra.rgba(0, 0), [255, 0, 0, 255]);
    assert_eq!(&bgra.data[..4], &[0, 0, 255, 255]);
    // And our encoder's unfiltered output for the same pixels carries the same scanlines.
    let none = PngOptions { compression: PngCompression::Level(1), filter: PngFilter::None };
    let ours = encode(&f, &EncodeOptions { png: none, ..EncodeOptions::png() }).unwrap();
    assert_eq!(validate_png(&ours), validate_png(&PNG));
}

#[test]
fn fit_resizes_before_encoding_and_reports_the_mapping() {
    // 2x frame covering points (5,7)..(405,307).
    let f = test_frame(800, 600, 0, PixelFormat::Bgra8, 2);
    let mut enc = Encoder::new();
    for opts in [EncodeOptions::png(), EncodeOptions::jpeg(80), EncodeOptions::qoi()] {
        let opts = opts.with_fit(Fit::max_dimension(200)).with_filter(Filter::Bilinear);
        let e = enc.encode(&f, &opts).unwrap();
        assert_eq!((e.info.width, e.info.height, e.info.format), (200, 150, opts.format));
        assert_eq!((e.info.scale_x, e.info.scale_y), (0.25, 0.25));
        assert_eq!(e.info.to_point(100.0, 75.0), Point::new(205.0, 157.0));
        assert_eq!(e.info.from_point(Point::new(205.0, 157.0)), (100.0, 75.0));
        let d = decode(e.bytes).unwrap();
        assert_eq!((d.width, d.height), (200, 150));
        if opts.format != Format::Jpeg {
            let want = crate::scale::resize(&f, 200, 150, Filter::Bilinear).unwrap();
            assert_eq!(&d.data[..], &rgba_of(&want, false)[..]);
        }
    }
    // Limits the frame already satisfies leave it alone.
    let e = enc.encode(&f, &EncodeOptions::png().with_fit(Fit::CLAUDE)).unwrap();
    assert_eq!((e.info.width, e.info.scale_x), (800, 1.0));
    // Retina → points.
    let e = enc.encode(&f, &EncodeOptions::qoi().with_fit(Fit::POINTS)).unwrap();
    assert_eq!((e.info.width, e.info.height), (400, 300));
    assert_eq!(
        &decode(e.bytes).unwrap().data[..],
        &rgba_of(&crate::scale::downscale_2x(&f).unwrap(), false)[..]
    );
}

#[test]
fn encoder_reuse_gives_the_same_bytes_as_fresh_encodes() {
    let frames = [
        test_frame(900, 700, 0, PixelFormat::Bgra8, 1),
        test_frame(31, 17, 4, PixelFormat::Rgba8, 2),
        test_frame(1000, 900, 8, PixelFormat::Bgra8, 3),
        test_frame(200, 100, 0, PixelFormat::Bgra8, 4),
    ];
    let options = [
        EncodeOptions::png(),
        EncodeOptions {
            png: PngOptions { compression: PngCompression::Level(3), filter: PngFilter::Paeth },
            keep_alpha: true,
            ..EncodeOptions::png()
        },
        EncodeOptions::jpeg(70),
        EncodeOptions::qoi(),
        EncodeOptions::png().with_fit(Fit::max_dimension(300)),
    ];
    let mut enc = Encoder::new();
    for round in 0..2 {
        for f in &frames {
            for o in &options {
                let fresh = encode(f, o).unwrap();
                assert_eq!(enc.encode(f, o).unwrap().bytes, &fresh[..], "round {round} {o:?}");
                assert_eq!(enc.bytes(), &fresh[..]);
            }
        }
    }
}

#[test]
fn base64_and_data_url_wrap_the_same_bytes() {
    let f = test_frame(40, 30, 0, PixelFormat::Bgra8, 5);
    let mut enc = Encoder::new();
    for o in [EncodeOptions::png(), EncodeOptions::jpeg(80), EncodeOptions::qoi(), EncodeOptions::webp()] {
        let bytes = encode(&f, &o).unwrap();
        let b64 = encode_base64(&f, &o).unwrap();
        assert_eq!(crate::base64::decode(&b64).unwrap(), bytes);
        let url = encode_data_url(&f, &o).unwrap();
        assert_eq!(url, format!("data:{};base64,{b64}", o.format.mime()));
        assert_eq!(enc.encode_base64(&f, &o).unwrap().text, b64);
        let t = enc.encode_data_url(&f, &o).unwrap();
        assert_eq!((t.text, t.info.width), (url.as_str(), 40));
        let (mime, payload) = crate::base64::parse_data_url(&url).unwrap();
        assert_eq!((mime, sniff(&payload)), (o.format.mime(), Some(o.format)));
    }
    assert_eq!(
        (
            Format::Jpeg.extension(),
            Format::Png.extension(),
            Format::Qoi.extension(),
            Format::WebP.extension()
        ),
        ("jpg", "png", "qoi", "webp")
    );
}

#[test]
fn empty_and_oversized_frames_are_errors() {
    let empty = Frame::new(0, 0, 0, PixelFormat::Bgra8, Rect::default(), Vec::new());
    for o in [EncodeOptions::png(), EncodeOptions::jpeg(80), EncodeOptions::qoi(), EncodeOptions::webp()] {
        assert!(encode(&empty, &o).is_err());
    }
    // JPEG cannot exceed 65535 pixels per side.
    let wide = Frame::new(70_000, 1, 280_000, PixelFormat::Bgra8, Rect::default(), vec![0u8; 280_000]);
    assert!(encode(&wide, &EncodeOptions::jpeg(80)).is_err());
    assert!(encode(&wide, &EncodeOptions::png()).is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]
    #[test]
    fn lossless_formats_round_trip_arbitrary_pixels(
        w in 1u32..48, h in 1u32..48, pad in 0usize..3, bgra in any::<bool>(), keep_alpha in any::<bool>(),
        filter in 0usize..6, seed in any::<u32>(), flat in 0u8..4
    ) {
        let format = if bgra { PixelFormat::Bgra8 } else { PixelFormat::Rgba8 };
        let mut f = test_frame(w, h, pad * 4, format, seed);
        if flat == 0 {
            // Long runs and repeats stress QOI's run/index ops.
            let mut data = f.data.to_vec();
            for p in data.as_chunks_mut::<4>().0.iter_mut() {
                p.copy_from_slice(&[(seed % 3) as u8 * 100, 7, 7, 255]);
            }
            f = Frame { data: data.into(), ..f };
        }
        let want = rgba_of(&f, keep_alpha);
        let filter = [PngFilter::None, PngFilter::Sub, PngFilter::Up, PngFilter::Average, PngFilter::Paeth, PngFilter::Adaptive][filter];
        for compression in [PngCompression::Fastest, PngCompression::Level(1)] {
            let png = encode(&f, &EncodeOptions { png: PngOptions { compression, filter }, keep_alpha, ..EncodeOptions::png() }).unwrap();
            prop_assert_eq!(&decode(&png).unwrap().data[..], &want[..]);
            prop_assert_eq!(validate_png(&png).len(), h as usize * (1 + w as usize * if keep_alpha { 4 } else { 3 }));
        }
        let q = encode(&f, &EncodeOptions { keep_alpha, ..EncodeOptions::qoi() }).unwrap();
        prop_assert_eq!(&decode(&q).unwrap().data[..], &want[..]);
    }
}

#[test]
fn fused_half_downscale_is_bit_identical_to_downscaling_first() {
    // Even sizes take the fused path; the bytes must equal downscale_2x + encode. Sizes are
    // chosen to cover one strip, many strips, a single-row result and padded strides.
    let mut enc = Encoder::new();
    for (w, h, pad) in [(2, 2, 0), (6, 2, 4), (62, 46, 8), (1200, 980, 0), (2048, 8, 12), (1600, 1204, 4)] {
        let f = test_frame(w, h, pad, PixelFormat::Bgra8, w ^ h);
        let half = crate::scale::downscale_2x(&f).unwrap();
        for keep_alpha in [false, true] {
            for parallel in [true, false] {
                for base in [
                    EncodeOptions::png(),
                    EncodeOptions {
                        png: PngOptions {
                            compression: PngCompression::Level(1),
                            filter: PngFilter::Adaptive,
                        },
                        ..EncodeOptions::png()
                    },
                    EncodeOptions::jpeg(80),
                    EncodeOptions {
                        jpeg: JpegOptions { quality: 90, chroma_subsampling: false },
                        ..EncodeOptions::jpeg(90)
                    },
                    EncodeOptions::qoi(),
                ] {
                    let plain = EncodeOptions { keep_alpha, parallel, ..base };
                    let want = encode(&half, &plain).unwrap();
                    for filter in [Filter::Auto, Filter::Box] {
                        let opts = plain.with_fit(Fit::POINTS).with_filter(filter);
                        let got = enc.encode(&f, &opts).unwrap();
                        assert_eq!((got.info.width, got.info.height), (w / 2, h / 2));
                        assert!(got.bytes == &want[..], "{w}x{h}+{pad} {opts:?}");
                    }
                }
            }
        }
    }
    // Odd sizes and other filters are not fused and still agree with the two-step path.
    let f = test_frame(301, 201, 4, PixelFormat::Rgba8, 9);
    for (fit, filter) in
        [(Fit::POINTS, Filter::Auto), (Fit::max_dimension(150), Filter::Box), (Fit::POINTS, Filter::Bilinear)]
    {
        let (w, h) = fit.size_for(&f);
        let scaled = crate::scale::resize(&f, w, h, filter).unwrap();
        let opts = EncodeOptions::png().with_fit(fit).with_filter(filter);
        assert_eq!(
            encode(&f, &opts).unwrap(),
            encode(&scaled, &EncodeOptions::png()).unwrap(),
            "{fit:?} {filter:?}"
        );
    }
}

#[test]
fn frames_that_lie_about_their_buffer_are_errors_not_panics() {
    let good = test_frame(8, 4, 0, PixelFormat::Bgra8, 1);
    let short = Frame { data: good.data[..good.data.len() - 1].into(), ..good.clone() };
    let narrow = Frame { stride: 31, ..good.clone() };
    let huge = Frame { stride: usize::MAX / 2, ..good.clone() };
    for bad in [&short, &narrow, &huge] {
        for o in [EncodeOptions::png(), EncodeOptions::jpeg(80), EncodeOptions::qoi(), EncodeOptions::webp()]
        {
            assert!(encode(bad, &o).is_err());
        }
        assert!(crate::scale::resize(bad, 4, 2, Filter::Box).is_err());
        assert!(crate::scale::downscale_2x(bad).is_err());
        assert!(crate::diff::diff(bad, &good, &Default::default()).is_err());
        assert!(crate::diff::diff(&good, bad, &Default::default()).is_err());
        assert!(crate::util::crop_pixels(bad, crate::PixelRect::new(0, 0, 2, 2)).is_err());
    }
    // A buffer that is exactly long enough (no padding after the last row) is fine.
    let exact = Frame::new(8, 4, 40, PixelFormat::Bgra8, Rect::default(), vec![0u8; 40 * 3 + 32]);
    assert!(encode(&exact, &EncodeOptions::png()).is_ok());
}

#[test]
fn encoder_stays_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Encoder>();
    check::<EncodeOptions>();
}
