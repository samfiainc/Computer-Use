//! Bake-off of candidate encoders against `cu-image`, on the synthetic desktop frame.
//!
//! Prints Markdown tables. Third-party encoders are handed tightly packed RGB that was
//! converted beforehand (their best case); `cu-image` rows start from the BGRA frame, as a
//! capture backend delivers it, so they include pixel conversion.

use std::hint::black_box;
use std::io::Write;
use std::time::Instant;

use cu_image::encode::{EncodeOptions, Encoder, JpegOptions, PngCompression, PngFilter, PngOptions};
use cu_image::{convert, synth};

/// Best and median wall time of `f` in milliseconds, plus its last result.
fn time<T>(budget_ms: f64, mut f: impl FnMut() -> T) -> (f64, f64, T) {
    let mut out = f(); // warm-up, also sizes any reusable buffers
    let mut samples = Vec::new();
    let start = Instant::now();
    while samples.len() < 5 || (start.elapsed().as_secs_f64() * 1e3 < budget_ms && samples.len() < 200) {
        let t = Instant::now();
        out = black_box(f());
        samples.push(t.elapsed().as_secs_f64() * 1e3);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (samples[0], samples[samples.len() / 2], out)
}

fn row(name: &str, (best, median, size): (f64, f64, usize), raw: usize) {
    println!("| {name} | {median:.2} | {best:.2} | {:.0} | {:.1}% |", size as f64 / 1024.0, size as f64 * 100.0 / raw as f64);
    std::io::stdout().flush().ok();
}

fn header(title: &str) {
    println!("\n#### {title}\n\n| encoder | median ms | best ms | size KiB | % of raw RGB |\n|---|---:|---:|---:|---:|");
}

fn png_crate(rgb: &[u8], w: u32, h: u32, c: png::Compression, f: Option<png::Filter>) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 4);
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(c);
    if let Some(f) = f {
        e.set_filter(f);
    }
    let mut writer = e.write_header().unwrap();
    writer.write_image_data(rgb).unwrap();
    writer.finish().unwrap();
    out
}

fn mtpng_encode(rgb: &[u8], w: u32, h: u32, level: mtpng::CompressionLevel) -> Vec<u8> {
    let mut options = mtpng::encoder::Options::new();
    options.set_compression_level(level).unwrap();
    let mut header = mtpng::Header::new();
    header.set_size(w, h).unwrap();
    header.set_color(mtpng::ColorType::Truecolor, 8).unwrap();
    let mut e = mtpng::encoder::Encoder::new(Vec::with_capacity(rgb.len() / 4), &options);
    e.write_header(&header).unwrap();
    e.write_image_rows(rgb).unwrap();
    e.finish().unwrap()
}

fn zune_png(rgb: &[u8], w: u32, h: u32) -> Vec<u8> {
    use zune_core::{bit_depth::BitDepth, colorspace::ColorSpace, options::EncoderOptions};
    let options = EncoderOptions::new(w as usize, h as usize, ColorSpace::RGB, BitDepth::Eight);
    let mut out = Vec::with_capacity(rgb.len() / 4);
    zune_png::PngEncoder::new(rgb, options).encode(&mut out).unwrap();
    out
}

/// PNG scanlines with filter byte 0, as fed to bare deflate implementations.
fn scanlines(rgb: &[u8], w: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() + rgb.len() / (w * 3));
    for r in rgb.chunks_exact(w * 3) {
        out.push(0);
        out.extend_from_slice(r);
    }
    out
}

fn main() {
    let budget = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(1500.0);
    println!("Threads: {}", std::thread::available_parallelism().map_or(1, |n| n.get()));
    for (w, h) in [(2560u32, 1600u32), (5120, 2880)] {
        let frame = synth::desktop(w, h);
        let rgb = convert::to_rgb_vec(&frame);
        let raw = rgb.len();
        let lines = scanlines(&rgb, w as usize);
        let mut enc = Encoder::new();
        println!("\n### {w}x{h} ({:.1} MiB raw RGB)", raw as f64 / 1048576.0);

        header("PNG");
        let ours = |enc: &mut Encoder, compression, filter, parallel| {
            let o = EncodeOptions { png: PngOptions { compression, filter }, parallel, ..EncodeOptions::png() };
            let (b, m, n) = time(budget, || enc.encode(&frame, &o).unwrap().bytes.len());
            (b, m, n)
        };
        use PngCompression::{Fastest, Level, Stored};
        row("**cu-image** Fastest + Paeth (default)", ours(&mut enc, Fastest, PngFilter::Paeth, true), raw);
        row("cu-image Fastest + Paeth, 1 thread", ours(&mut enc, Fastest, PngFilter::Paeth, false), raw);
        row("cu-image Fastest + Up", ours(&mut enc, Fastest, PngFilter::Up, true), raw);
        row("cu-image Fastest + Sub", ours(&mut enc, Fastest, PngFilter::Sub, true), raw);
        row("cu-image Fastest + Average", ours(&mut enc, Fastest, PngFilter::Average, true), raw);
        row("cu-image Fastest + Adaptive", ours(&mut enc, Fastest, PngFilter::Adaptive, true), raw);
        row("cu-image Fastest + None", ours(&mut enc, Fastest, PngFilter::None, true), raw);
        row("cu-image zlib 1 + Paeth", ours(&mut enc, Level(1), PngFilter::Paeth, true), raw);
        row("cu-image zlib 1 + Paeth, 1 thread", ours(&mut enc, Level(1), PngFilter::Paeth, false), raw);
        row("cu-image zlib 1 + None", ours(&mut enc, Level(1), PngFilter::None, true), raw);
        row("cu-image zlib 2 + Paeth", ours(&mut enc, Level(2), PngFilter::Paeth, true), raw);
        row("cu-image zlib 3 + Paeth", ours(&mut enc, Level(3), PngFilter::Paeth, true), raw);
        row("cu-image zlib 3 + Up", ours(&mut enc, Level(3), PngFilter::Up, true), raw);
        row("cu-image zlib 3 + Paeth, 1 thread", ours(&mut enc, Level(3), PngFilter::Paeth, false), raw);
        row("cu-image zlib 6 + Paeth", ours(&mut enc, Level(6), PngFilter::Paeth, true), raw);
        row("cu-image zlib 9 + Paeth", ours(&mut enc, Level(9), PngFilter::Paeth, true), raw);
        row("cu-image Stored", ours(&mut enc, Stored, PngFilter::None, true), raw);
        let t = |f: &dyn Fn() -> Vec<u8>| {
            let (b, m, v) = time(budget, f);
            (b, m, v.len())
        };
        row("png 0.18 Fastest", t(&|| png_crate(&rgb, w, h, png::Compression::Fastest, None)), raw);
        row("png 0.18 Fast (fdeflate, default filter)", t(&|| png_crate(&rgb, w, h, png::Compression::Fast, None)), raw);
        row("png 0.18 Fast, no filter", t(&|| png_crate(&rgb, w, h, png::Compression::Fast, Some(png::Filter::NoFilter))), raw);
        row("png 0.18 Balanced", t(&|| png_crate(&rgb, w, h, png::Compression::Balanced, None)), raw);
        row("zune-png 0.5 default", t(&|| zune_png(&rgb, w, h)), raw);
        row("mtpng 0.4 Fast (C zlib, threads)", t(&|| mtpng_encode(&rgb, w, h, mtpng::CompressionLevel::Fast)), raw);
        row("mtpng 0.4 Default (C zlib, threads)", t(&|| mtpng_encode(&rgb, w, h, mtpng::CompressionLevel::Default)), raw);

        header("Bare deflate of unfiltered scanlines, 1 thread (no PNG framing)");
        row("fdeflate 0.3", t(&|| fdeflate::compress_to_vec(&lines)), raw);
        row("miniz_oxide 0.8 level 1", t(&|| miniz_oxide::deflate::compress_to_vec_zlib(&lines, 1)), raw);
        for level in [1u32, 2, 3] {
            row(
                &format!("zlib-rs (flate2) level {level}"),
                t(&|| {
                    let mut e = flate2::write::ZlibEncoder::new(Vec::with_capacity(raw / 4), flate2::Compression::new(level));
                    e.write_all(&lines).unwrap();
                    e.finish().unwrap()
                }),
                raw,
            );
        }

        header("JPEG");
        let ours = |enc: &mut Encoder, quality, chroma_subsampling, parallel| {
            let o = EncodeOptions { jpeg: JpegOptions { quality, chroma_subsampling }, parallel, ..EncodeOptions::jpeg(quality) };
            let (b, m, n) = time(budget, || enc.encode(&frame, &o).unwrap().bytes.len());
            (b, m, n)
        };
        row("**cu-image** q80 4:2:0, parallel (default)", ours(&mut enc, 80, true, true), raw);
        row("cu-image q80 4:2:0, 1 thread", ours(&mut enc, 80, true, false), raw);
        row("cu-image q80 4:4:4, parallel", ours(&mut enc, 80, false, true), raw);
        row("cu-image q90 4:2:0, parallel", ours(&mut enc, 90, true, true), raw);
        row("cu-image q60 4:2:0, parallel", ours(&mut enc, 60, true, true), raw);
        let je = |sampling: jpeg_encoder::SamplingFactor| {
            let mut out = Vec::with_capacity(raw / 8);
            let mut e = jpeg_encoder::Encoder::new(&mut out, 80);
            e.set_sampling_factor(sampling);
            e.encode(&frame.data, w as u16, h as u16, jpeg_encoder::ColorType::Bgra).unwrap();
            out
        };
        row("jpeg-encoder 0.7 q80 4:2:0 (BGRA in)", t(&|| je(jpeg_encoder::SamplingFactor::F_2_2)), raw);
        row("jpeg-encoder 0.7 q80 4:4:4 (BGRA in)", t(&|| je(jpeg_encoder::SamplingFactor::F_1_1)), raw);

        header("QOI");
        let ours = |enc: &mut Encoder, parallel| {
            let o = EncodeOptions { parallel, ..EncodeOptions::qoi() };
            let (b, m, n) = time(budget, || enc.encode(&frame, &o).unwrap().bytes.len());
            (b, m, n)
        };
        row("**cu-image** parallel (default)", ours(&mut enc, true), raw);
        row("cu-image 1 thread", ours(&mut enc, false), raw);
        row("qoi 0.4 (RGB in)", t(&|| qoi::encode_to_vec(&rgb, w, h).unwrap()), raw);

        header("WebP (lossless)");
        let o = EncodeOptions::webp();
        let (b, m, n) = time(budget, || enc.encode(&frame, &o).unwrap().bytes.len());
        row("cu-image via image-webp 0.2", (b, m, n), raw);

        header("Whole pipeline: BGRA frame → data URL (base64 included)");
        for (name, o) in [
            ("PNG native size", EncodeOptions::png()),
            ("JPEG q80 native size", EncodeOptions::jpeg(80)),
            ("QOI native size", EncodeOptions::qoi()),
            ("PNG, Fit::POINTS (2x box)", EncodeOptions::png().with_fit(cu_image::Fit::POINTS)),
            ("JPEG q80, Fit::POINTS (2x box)", EncodeOptions::jpeg(80).with_fit(cu_image::Fit::POINTS)),
            ("PNG, Fit::CLAUDE (Catmull-Rom)", EncodeOptions::png().with_fit(cu_image::Fit::CLAUDE)),
            ("JPEG q80, Fit::CLAUDE (Catmull-Rom)", EncodeOptions::jpeg(80).with_fit(cu_image::Fit::CLAUDE)),
        ] {
            let (b, m, n) = time(budget, || enc.encode_data_url(&frame, &o).unwrap().text.len());
            row(name, (b, m, n), raw);
        }
    }

    let payload: Vec<u8> = (0..8usize << 20).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
    println!("\n### base64 of 8 MiB\n\n| encoder | median ms | best ms | GiB/s |\n|---|---:|---:|---:|");
    let gib = |ms: f64| payload.len() as f64 / (1u64 << 30) as f64 / (ms / 1e3);
    let mut s = String::new();
    let (b, m, _) = time(budget, || {
        cu_image::base64::encode_into(&payload, &mut s);
        s.len()
    });
    println!("| **cu-image** (base64-simd, chunked across threads) | {m:.3} | {b:.3} | {:.1} |", gib(m));
    let (b, m, _) = time(budget, || {
        s.clear();
        base64_simd::STANDARD.encode_append(&payload, &mut s);
        s.len()
    });
    println!("| base64-simd 0.8, 1 thread | {m:.3} | {b:.3} | {:.1} |", gib(m));
    let (b, m, _) = time(budget, || {
        use base64::Engine;
        s.clear();
        base64::engine::general_purpose::STANDARD.encode_string(&payload, &mut s);
        s.len()
    });
    println!("| base64 0.22 | {m:.3} | {b:.3} | {:.1} |", gib(m));
}
