//! The QOI ("Quite OK Image") format, <https://qoiformat.org/qoi-specification.pdf>.
//!
//! Byte order is preserved as captured: a BGRA frame is encoded with B in QOI's "r" slot. The
//! stream is still spec-valid QOI (4 channels); the referencing `FrameRef::format` says how to
//! interpret the channels.

use cu_core::Frame;

use super::{FrameEncoder, RawImage};
use crate::error::{RecordError, Result};

const OP_INDEX: u8 = 0x00;
const OP_DIFF: u8 = 0x40;
const OP_LUMA: u8 = 0x80;
const OP_RUN: u8 = 0xc0;
const OP_RGB: u8 = 0xfe;
const OP_RGBA: u8 = 0xff;
const MASK_2: u8 = 0xc0;
const HEADER_LEN: usize = 14;
const PADDING: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
/// The spec's upper bound on pixel count, guarding against hostile headers.
const PIXELS_MAX: usize = 400_000_000;

#[inline(always)]
fn hash(px: [u8; 4]) -> usize {
    (px[0] as usize * 3 + px[1] as usize * 5 + px[2] as usize * 7 + px[3] as usize * 11) % 64
}

/// Lossless QOI codec; the default frame encoder.
#[derive(Debug, Clone, Copy, Default)]
pub struct QoiEncoder;

impl FrameEncoder for QoiEncoder {
    fn name(&self) -> &str {
        "qoi"
    }

    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> Result<()> {
        let (w, h) = (frame.width, frame.height);
        if w as usize * h as usize > PIXELS_MAX {
            return Err(RecordError::InvalidArgument(format!("frame {w}x{h} too large for QOI")));
        }
        // UI screenshots typically compress to well under a byte per pixel.
        out.reserve(HEADER_LEN + PADDING.len() + w as usize * h as usize / 2);
        out.extend_from_slice(b"qoif");
        out.extend_from_slice(&w.to_be_bytes());
        out.extend_from_slice(&h.to_be_bytes());
        out.extend_from_slice(&[4, 0]);

        let mut index = [[0u8; 4]; 64];
        let mut prev = [0u8, 0, 0, 255];
        let mut run: u8 = 0;
        for y in 0..h {
            for c in frame.row(y).as_chunks::<4>().0.iter() {
                let px = [c[0], c[1], c[2], c[3]];
                if px == prev {
                    run += 1;
                    if run == 62 {
                        out.push(OP_RUN | (run - 1));
                        run = 0;
                    }
                    continue;
                }
                if run > 0 {
                    out.push(OP_RUN | (run - 1));
                    run = 0;
                }
                let ix = hash(px);
                if index[ix] == px {
                    out.push(OP_INDEX | ix as u8);
                } else {
                    index[ix] = px;
                    if px[3] == prev[3] {
                        let vr = px[0].wrapping_sub(prev[0]) as i8;
                        let vg = px[1].wrapping_sub(prev[1]) as i8;
                        let vb = px[2].wrapping_sub(prev[2]) as i8;
                        let vg_r = vr.wrapping_sub(vg);
                        let vg_b = vb.wrapping_sub(vg);
                        if (-2..=1).contains(&vr) && (-2..=1).contains(&vg) && (-2..=1).contains(&vb) {
                            out.push(
                                OP_DIFF | (((vr + 2) as u8) << 4) | (((vg + 2) as u8) << 2) | (vb + 2) as u8,
                            );
                        } else if (-8..=7).contains(&vg_r)
                            && (-32..=31).contains(&vg)
                            && (-8..=7).contains(&vg_b)
                        {
                            out.push(OP_LUMA | (vg + 32) as u8);
                            out.push((((vg_r + 8) as u8) << 4) | (vg_b + 8) as u8);
                        } else {
                            out.extend_from_slice(&[OP_RGB, px[0], px[1], px[2]]);
                        }
                    } else {
                        out.extend_from_slice(&[OP_RGBA, px[0], px[1], px[2], px[3]]);
                    }
                }
                prev = px;
            }
        }
        if run > 0 {
            out.push(OP_RUN | (run - 1));
        }
        out.extend_from_slice(&PADDING);
        Ok(())
    }

    fn decode(&self, bytes: &[u8]) -> Result<RawImage> {
        let corrupt = |m: &str| RecordError::Corrupt(format!("qoi: {m}"));
        if bytes.len() < HEADER_LEN + PADDING.len() || &bytes[..4] != b"qoif" {
            return Err(corrupt("bad header"));
        }
        let width = u32::from_be_bytes(bytes[4..8].try_into().expect("4 bytes"));
        let height = u32::from_be_bytes(bytes[8..12].try_into().expect("4 bytes"));
        let channels = bytes[12];
        if channels != 3 && channels != 4 {
            return Err(corrupt("bad channel count"));
        }
        let n = u64::from(width) * u64::from(height);
        let chunks_end = bytes.len() - PADDING.len();
        // Each byte encodes at most 62 pixels; reject headers the payload cannot back.
        if n > PIXELS_MAX as u64 || n > ((chunks_end - HEADER_LEN) as u64).saturating_mul(62) {
            return Err(corrupt("dimensions exceed payload"));
        }
        let n = n as usize;
        let mut data = Vec::with_capacity(n * 4);
        let mut index = [[0u8; 4]; 64];
        let mut px = [0u8, 0, 0, 255];
        let mut run = 0u8;
        let mut p = HEADER_LEN;
        for _ in 0..n {
            if run > 0 {
                run -= 1;
            } else {
                let b1 = *bytes.get(p).filter(|_| p < chunks_end).ok_or_else(|| corrupt("truncated"))?;
                p += 1;
                let need = |k: usize| if p + k <= chunks_end { Ok(()) } else { Err(corrupt("truncated")) };
                if b1 == OP_RGB {
                    need(3)?;
                    px[..3].copy_from_slice(&bytes[p..p + 3]);
                    p += 3;
                } else if b1 == OP_RGBA {
                    need(4)?;
                    px.copy_from_slice(&bytes[p..p + 4]);
                    p += 4;
                } else {
                    match b1 & MASK_2 {
                        OP_INDEX => px = index[b1 as usize],
                        OP_DIFF => {
                            px[0] = px[0].wrapping_add((b1 >> 4) & 3).wrapping_sub(2);
                            px[1] = px[1].wrapping_add((b1 >> 2) & 3).wrapping_sub(2);
                            px[2] = px[2].wrapping_add(b1 & 3).wrapping_sub(2);
                        }
                        OP_LUMA => {
                            need(1)?;
                            let b2 = bytes[p];
                            p += 1;
                            let vg = (b1 & 0x3f).wrapping_sub(32);
                            px[0] = px[0].wrapping_add(vg.wrapping_sub(8).wrapping_add((b2 >> 4) & 0x0f));
                            px[1] = px[1].wrapping_add(vg);
                            px[2] = px[2].wrapping_add(vg.wrapping_sub(8).wrapping_add(b2 & 0x0f));
                        }
                        _ => run = b1 & 0x3f,
                    }
                }
                index[hash(px)] = px;
            }
            data.extend_from_slice(&px);
        }
        Ok(RawImage { width, height, data })
    }

    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        if bytes.get(..4)? != b"qoif" {
            return None;
        }
        let w = u32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?);
        let h = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?);
        Some((w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{PixelFormat, Rect};

    fn round_trip(f: &Frame) -> Vec<u8> {
        let mut out = Vec::new();
        QoiEncoder.encode(f, &mut out).unwrap();
        let img = QoiEncoder.decode(&out).unwrap();
        assert_eq!((img.width, img.height), (f.width, f.height));
        assert_eq!(img.data, f.to_rgba_raw());
        out
    }

    trait Raw {
        fn to_rgba_raw(&self) -> Vec<u8>;
    }
    impl Raw for Frame {
        fn to_rgba_raw(&self) -> Vec<u8> {
            (0..self.height).flat_map(|y| self.row(y).to_vec()).collect()
        }
    }

    /// xorshift so the test needs no rand dependency.
    fn noise(n: usize, seed: u64) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect()
    }

    #[test]
    fn round_trips_patterns() {
        let grad = cu_core::mock::MockComputer::test_pattern(300, 200, Rect::new(0.0, 0.0, 300.0, 200.0));
        let enc = round_trip(&grad);
        assert!(enc.len() < 300 * 200 * 4 / 2, "gradient should compress: {}", enc.len());

        let solid = Frame::new(100, 100, 400, PixelFormat::Rgba8, Rect::default(), vec![7u8; 40_000]);
        let enc = round_trip(&solid);
        assert!(enc.len() < 400, "solid should be mostly runs: {}", enc.len());

        // Random pixels with random alpha exercise RGBA/RGB/INDEX paths.
        let rnd = Frame::new(64, 64, 256, PixelFormat::Bgra8, Rect::default(), noise(64 * 64 * 4, 7));
        round_trip(&rnd);
        // Small deltas exercise DIFF and LUMA.
        let mut d = noise(50 * 50 * 4, 3);
        for i in 4..d.len() {
            d[i] = d[i - 4].wrapping_add(d[i] % 5).wrapping_sub(2);
        }
        round_trip(&Frame::new(50, 50, 200, PixelFormat::Bgra8, Rect::default(), d));
        // Padded stride and an empty frame.
        let mut padded = noise(10 * 48, 9);
        padded.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        round_trip(&Frame::new(10, 10, 48, PixelFormat::Bgra8, Rect::default(), padded));
        round_trip(&Frame::new(0, 0, 0, PixelFormat::Bgra8, Rect::default(), Vec::new()));
    }

    #[test]
    fn long_runs_split_at_62() {
        let f = Frame::new(200, 1, 800, PixelFormat::Rgba8, Rect::default(), [1u8, 2, 3, 4].repeat(200));
        round_trip(&f);
    }

    #[test]
    fn rejects_corrupt_streams() {
        let grad = cu_core::mock::MockComputer::test_pattern(40, 40, Rect::default());
        let mut out = Vec::new();
        QoiEncoder.encode(&grad, &mut out).unwrap();
        assert!(QoiEncoder.decode(&out[..out.len() / 2]).is_err());
        assert!(QoiEncoder.decode(b"nope").is_err());
        let mut huge = out.clone();
        huge[4..8].copy_from_slice(&60_000u32.to_be_bytes());
        huge[8..12].copy_from_slice(&60_000u32.to_be_bytes());
        assert!(QoiEncoder.decode(&huge).is_err());
    }

    /// The canonical 1x1 example from the spec's structure: header, one RGBA op, padding.
    #[test]
    fn spec_byte_layout() {
        let f = Frame::new(1, 1, 4, PixelFormat::Rgba8, Rect::default(), vec![10, 20, 30, 40]);
        let mut out = Vec::new();
        QoiEncoder.encode(&f, &mut out).unwrap();
        assert_eq!(
            out,
            [b"qoif".as_slice(), &[0, 0, 0, 1, 0, 0, 0, 1, 4, 0], &[0xff, 10, 20, 30, 40], &PADDING].concat()
        );
    }
}
