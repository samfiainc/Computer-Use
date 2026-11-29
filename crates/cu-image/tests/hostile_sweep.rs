//! Hostile-input sweep: every entry point that takes bytes or text from outside the process
//! (image files, base64, data URLs) is fed mutated real encodings and must return an error —
//! never panic (release builds abort), hang, or make an allocation out of proportion to the
//! limits the caller set. Uses the workspace's shared deterministic mutator; raise
//! `CU_FUZZ_ITERS` for a longer run.

use std::time::Duration;

use cu_core::PixelFormat;
use cu_image::encode::{encode, EncodeOptions, Format};
use cu_image::{base64, decode, synth};
use cu_wait::testing::fuzz::{fuzz, FuzzConfig, PeakAlloc};

#[global_allocator]
static A: PeakAlloc = PeakAlloc;

/// Pixel limit for the fuzzed decodes: a mutated header can claim at most this many pixels.
const MAX_PIXELS: u64 = 1 << 20;
/// 4 bytes per pixel plus decoder scratch (16-bit PNG rows, YCbCr planes).
const MAX_ALLOC: usize = 24 << 20;

fn corpus() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (w, h, seed) in [(1, 1, 1), (7, 5, 2), (33, 17, 3)] {
        let frame = synth::noise(w, h, seed);
        for format in [Format::Png, Format::Jpeg, Format::Qoi, Format::WebP] {
            for keep_alpha in [false, true] {
                let options =
                    EncodeOptions { format, keep_alpha, parallel: false, ..EncodeOptions::default() };
                out.push(encode(&frame, &options).expect("encode"));
            }
        }
    }
    out
}

fn config(name: &str) -> FuzzConfig {
    FuzzConfig::new(name).iterations(1_500).max_alloc(MAX_ALLOC).max_case_time(Duration::from_secs(3))
}

#[test]
fn decoders_survive_mutated_files() {
    let corpus = corpus();
    fuzz(&config("decode_with_limit"), &corpus, |bytes| {
        let _ = decode::sniff(bytes);
        if let Ok(frame) = decode::decode_with_limit(bytes, MAX_PIXELS) {
            assert!(u64::from(frame.width) * u64::from(frame.height) <= MAX_PIXELS);
            assert_eq!(frame.data.len(), frame.width as usize * frame.height as usize * 4);
        }
    });
}

#[test]
fn default_limit_decodes_survive_mutated_files() {
    // The default 64-megapixel limit legitimately allows a 256 MiB buffer; what matters here
    // is no panic or hang, and that small files cannot exceed what the limit permits.
    let corpus = corpus();
    let config = FuzzConfig::new("decode_as").iterations(300).max_alloc(600 << 20);
    fuzz(&config, &corpus, |bytes| {
        let _ = decode::decode_as(bytes, PixelFormat::Bgra8);
    });
}

#[test]
fn base64_and_data_urls_survive_mutated_text() {
    let mut corpus: Vec<Vec<u8>> = vec![
        base64::encode(b"hello world").into_bytes(),
        base64::data_url("image/png", &corpus()[0]).into_bytes(),
        b"data:;base64,".to_vec(),
        b"Zg==".to_vec(),
    ];
    corpus.push(base64::encode(&[0xffu8; 300]).into_bytes());
    fuzz(&config("base64"), &corpus, |bytes| {
        let text = String::from_utf8_lossy(bytes);
        if let Ok(decoded) = base64::decode(&text) {
            assert!(decoded.len() <= text.len());
        }
        if let Ok((mime, payload)) = base64::parse_data_url(&text) {
            assert!(mime.len() + payload.len() <= text.len());
        }
    });
}
