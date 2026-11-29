//! A few bytes of hostile header must not make a decoder reserve gigabytes before it notices
//! the data is missing. A counting global allocator records the largest single allocation.
//! (This file is its own test binary, so other tests' allocations do not interfere.)

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use cu_image::decode::{decode, decode_with_limit};
use cu_image::encode::{encode, EncodeOptions};

struct Peak;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to the system allocator unchanged; it only records sizes.
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LARGEST.fetch_max(new_size, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static GLOBAL: Peak = Peak;

/// Largest single allocation made while running `f`.
fn largest_allocation(f: impl FnOnce()) -> usize {
    LARGEST.store(0, Ordering::Relaxed);
    f();
    LARGEST.load(Ordering::Relaxed)
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

#[test]
fn tiny_files_claiming_huge_dimensions_allocate_little() {
    const BUDGET: usize = 4 << 20;
    let small = cu_image::synth::noise(16, 16, 1);

    // QOI: header says 20000 x 20000, body is one run op. Rejected even with no pixel limit,
    // because the body is far too short to describe that many pixels.
    let mut qoi = b"qoif".to_vec();
    qoi.extend_from_slice(&20_000u32.to_be_bytes());
    qoi.extend_from_slice(&20_000u32.to_be_bytes());
    qoi.extend_from_slice(&[3, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let peak = largest_allocation(|| assert!(decode_with_limit(&qoi, u64::MAX).is_err()));
    assert!(peak < BUDGET, "QOI allocated {peak} bytes");

    // PNG: a valid IHDR for 30000 x 30000 RGBA and a near-empty IDAT.
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&30_000u32.to_be_bytes());
    ihdr.extend_from_slice(&30_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &[0x78, 0x01, 0x03, 0x00]);
    png_chunk(&mut png, b"IEND", &[]);
    let peak = largest_allocation(|| assert!(decode(&png).is_err()));
    assert!(peak < BUDGET, "PNG allocated {peak} bytes");

    // JPEG: a real file whose SOF0 height and width are patched to 16000 x 16000.
    let mut jpeg = encode(&small, &EncodeOptions::jpeg(80)).unwrap();
    let sof = jpeg.windows(2).position(|m| m == [0xFF, 0xC0]).expect("SOF0");
    jpeg[sof + 5..sof + 7].copy_from_slice(&16_000u16.to_be_bytes());
    jpeg[sof + 7..sof + 9].copy_from_slice(&16_000u16.to_be_bytes());
    let peak = largest_allocation(|| assert!(decode(&jpeg).is_err()));
    assert!(peak < BUDGET, "JPEG allocated {peak} bytes");

    // WebP (lossless): the VP8L header's 14-bit width and height set to their maximum.
    let mut webp = encode(&small, &EncodeOptions::webp()).unwrap();
    let at = webp.windows(4).position(|m| m == b"VP8L").expect("VP8L chunk") + 8;
    assert_eq!(webp[at], 0x2F, "VP8L signature");
    let alpha_version = webp[at + 4] & 0xF0;
    webp[at + 1..at + 5].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0x0F | alpha_version]);
    let peak = largest_allocation(|| assert!(decode(&webp).is_err()));
    assert!(peak < BUDGET, "WebP allocated {peak} bytes");

    // An explicit limit applies to honest files too.
    let ok = encode(&small, &EncodeOptions::png()).unwrap();
    assert!(decode_with_limit(&ok, 256).is_ok());
    assert!(decode_with_limit(&ok, 255).is_err());
}
