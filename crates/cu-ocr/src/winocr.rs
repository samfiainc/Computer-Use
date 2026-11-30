//! The platform-free half of the Windows backend (`Windows.Media.Ocr`): how a crop is split to
//! fit the engine's size limit, how frame pixels are copied into the engine's bitmap, and how
//! the engine's lines and word boxes become [`TextLine`]s. The WinRT calls live in
//! `winrt_ocr.rs`; everything here is unit-tested on every OS.

use cu_core::{Frame, PixelFormat};

use crate::geometry::{crop_span, plan_bands, Mapper, PixelRect};
use crate::types::{Candidate, OcrOptions, TextLine, TextWord};

/// Confidence given to every line on Windows. `Windows.Media.Ocr` reports no confidence at all,
/// so every line it returns counts as certain: `OcrOptions::min_confidence` and
/// `FindOptions::min_confidence` thresholds up to 1.0 keep everything, and search ranking falls
/// through to its other criteria.
pub const WINDOWS_OCR_CONFIDENCE: f32 = 1.0;

/// Vertical overlap (pixels) between bands when a crop is taller than the engine accepts. Must
/// exceed the tallest line expected; capped at a quarter of the band height.
const BAND_OVERLAP_PX: u32 = 160;

/// How one crop is fed to an engine whose images may be at most `max` pixels on a side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnginePlan {
    /// Downscale the crop to this size first (only when it is wider than `max`: a line cut at a
    /// vertical seam would be lost, so width is never split).
    pub scaled_to: Option<(u32, u32)>,
    /// Horizontal bands of the (possibly scaled) crop, relative to its top-left, with the row
    /// range ("core") whose lines each band keeps, so overlapping bands report a line once.
    pub bands: Vec<(PixelRect, (u32, u32))>,
}

/// Plan a `width` x `height` crop for an engine limited to `max` pixels per side (0 = no
/// limit). Too wide: scale uniformly so the width fits. Then too tall: overlapping bands.
pub(crate) fn plan_for_engine(width: u32, height: u32, max: u32) -> EnginePlan {
    let max = if max == 0 { u32::MAX } else { max };
    let (scaled_to, (w, h)) = if width > max {
        let h = ((height as f64 * max as f64 / width as f64).round() as u32).max(1);
        (Some((max, h)), (max, h))
    } else {
        (None, (width, height))
    };
    let bands = if h > max {
        plan_bands(w, h, max, BAND_OVERLAP_PX.min(max / 4))
    } else {
        vec![(PixelRect::new(0, 0, w, h), (0, h))]
    };
    EnginePlan { scaled_to, bands }
}

/// Copy `crop` of `frame` into `dst` as BGRA rows `dst_stride` bytes apart (swizzling RGBA
/// frames). `false`, with nothing written, if the crop is outside the frame, the frame's buffer
/// is shorter than its geometry, `dst_stride` is shorter than a row or `dst` is too small.
pub(crate) fn copy_bgra(frame: &Frame, crop: PixelRect, dst: &mut [u8], dst_stride: usize) -> bool {
    let bpp = frame.format.bytes_per_pixel();
    let Some((offset, _)) = crop_span(frame.width, frame.height, frame.stride, bpp, frame.data.len(), crop)
    else {
        return false;
    };
    let row = crop.width as usize * bpp;
    let need = (crop.height as usize - 1).checked_mul(dst_stride).and_then(|n| n.checked_add(row));
    if dst_stride < row || need.is_none_or(|n| n > dst.len()) {
        return false;
    }
    for y in 0..crop.height as usize {
        let src = &frame.data[offset + y * frame.stride..][..row];
        let out = &mut dst[y * dst_stride..][..row];
        match frame.format {
            PixelFormat::Bgra8 => out.copy_from_slice(src),
            PixelFormat::Rgba8 => {
                for (d, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                    *d = [s[2], s[1], s[0], s[3]];
                }
            }
        }
    }
    true
}

/// Smallest bitmap handed to the engine. `Windows.Media.Ocr` reads nothing in a tight crop
/// around a single label (seen on CI: a 60x27 px crop of "Cancel" came back empty while a
/// 300x100 px crop of the same text was read), so small crops are centred on a canvas of at
/// least this size filled with the crop's background.
pub(crate) const MIN_BITMAP: (u32, u32) = (256, 128);

/// Margin (pixels) around a crop that has to be padded anyway.
const PAD_MARGIN: u32 = 16;

/// The bitmap size for a `width` x `height` crop and where the crop sits in it: the crop
/// itself at (0, 0) when it is at least [`MIN_BITMAP`], else a padded canvas with the crop
/// centred (and at least [`PAD_MARGIN`] from every edge).
pub(crate) fn padded_size(width: u32, height: u32) -> ((u32, u32), (u32, u32)) {
    if width >= MIN_BITMAP.0 && height >= MIN_BITMAP.1 {
        return ((width, height), (0, 0));
    }
    let w = (width + 2 * PAD_MARGIN).max(MIN_BITMAP.0);
    let h = (height + 2 * PAD_MARGIN).max(MIN_BITMAP.1);
    ((w, h), ((w - width) / 2, (h - height) / 2))
}

/// Fill a `size` BGRA canvas (`dst`, rows `dst_stride` apart) with `crop` of `frame` placed at
/// `at`, and everything around it with the crop's top-left pixel (opaque). `false`, with the
/// canvas unspecified, under the same conditions as [`copy_bgra`] or if the crop does not fit.
pub(crate) fn copy_bgra_padded(
    frame: &Frame,
    crop: PixelRect,
    dst: &mut [u8],
    dst_stride: usize,
    size: (u32, u32),
    at: (u32, u32),
) -> bool {
    if at == (0, 0) && size == (crop.width, crop.height) {
        return copy_bgra(frame, crop, dst, dst_stride);
    }
    let row = size.0 as usize * 4;
    let need = (size.1 as usize)
        .checked_sub(1)
        .and_then(|n| n.checked_mul(dst_stride))
        .and_then(|n| n.checked_add(row));
    if crop.is_empty()
        || at.0 + crop.width > size.0
        || at.1 + crop.height > size.1
        || dst_stride < row
        || need.is_none_or(|n| n > dst.len())
        || crop.right() > frame.width
        || crop.bottom() > frame.height
    {
        return false;
    }
    let [r, g, b, _] = frame.rgba(crop.x, crop.y);
    for y in 0..size.1 as usize {
        for px in dst[y * dst_stride..][..row].as_chunks_mut::<4>().0 {
            *px = [b, g, r, 255];
        }
    }
    let offset = at.1 as usize * dst_stride + at.0 as usize * 4;
    copy_bgra(frame, crop, &mut dst[offset..], dst_stride)
}

/// A word as the engine reports it: text and box in pixels of the bitmap it was given.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawWord {
    pub text: String,
    /// `[x, y, width, height]` in bitmap pixels, top-left origin.
    pub rect: [f32; 4],
}

/// A line as the engine reports it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawLine {
    pub text: String,
    pub words: Vec<RawWord>,
}

/// Horizontal gap between two words, as a fraction of the line's height, below which they are
/// one word the engine split. The Windows engine breaks small screen text inside words where
/// kerning leaves a wide gap ("Or der", "C ancel"); a real space in UI fonts is at least about
/// 0.3 of the line's ink height, a split inside a word under 0.1.
const SPLIT_WORD_GAP: f64 = 0.18;

/// Merge neighbouring words separated by less than [`SPLIT_WORD_GAP`] of `line_height`.
fn join_split_words(words: Vec<RawWord>, line_height: f64) -> Vec<RawWord> {
    let mut out: Vec<RawWord> = Vec::with_capacity(words.len());
    for w in words {
        if let Some(prev) = out.last_mut() {
            let prev_right = f64::from(prev.rect[0]) + f64::from(prev.rect[2]);
            let gap = f64::from(w.rect[0]) - prev_right;
            if gap < SPLIT_WORD_GAP * line_height && gap > -0.5 * line_height {
                let (x, y) = (prev.rect[0].min(w.rect[0]), prev.rect[1].min(w.rect[1]));
                let right = (prev.rect[0] + prev.rect[2]).max(w.rect[0] + w.rect[2]);
                let bottom = (prev.rect[1] + prev.rect[3]).max(w.rect[1] + w.rect[3]);
                prev.rect = [x, y, right - x, bottom - y];
                prev.text.push_str(&w.text);
                continue;
            }
        }
        out.push(w);
    }
    out
}

/// Byte ranges of `words` within `text`, found left to right; `None` if any word is missing.
fn locate_words(text: &str, words: &[RawWord]) -> Option<Vec<(usize, usize)>> {
    let mut at = 0;
    words
        .iter()
        .map(|w| {
            let start = at + text[at..].find(w.text.as_str())?;
            at = start + w.text.len();
            Some((start, at))
        })
        .collect()
}

/// Turn the engine's lines for one bitmap into [`TextLine`]s in global points.
///
/// `mapper` maps the bitmap (its `crop`) into global points. With `core`, a line is kept only
/// if its vertical centre, in the mapper's frame pixels, lies in `core.0..core.1` (overlapping
/// bands). Lines without words or text, or shorter than `opts.min_text_height`, are dropped.
/// Word boxes are the engine's own (`measured`); the line box is their union.
pub(crate) fn assemble(
    raw: Vec<RawLine>,
    mapper: &Mapper,
    core: Option<(u32, u32)>,
    opts: &OcrOptions,
) -> Vec<TextLine> {
    let crop_y = mapper.crop().y as f64;
    let mut out = Vec::with_capacity(raw.len());
    for line in raw {
        let words: Vec<RawWord> = line.words.into_iter().filter(|w| !w.text.trim().is_empty()).collect();
        if words.is_empty() {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for w in &words {
            let [x, y, ww, wh] = w.rect.map(f64::from);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + ww), y1.max(y + wh));
        }
        let words = join_split_words(words, y1 - y0);
        if let Some((top, bottom)) = core {
            let cy = crop_y + (y0 + y1) / 2.0;
            if cy < top as f64 || cy >= bottom as f64 {
                continue;
            }
        }
        let bounds = mapper.crop_pixels_to_points(x0, y0, x1 - x0, y1 - y0);
        if opts.min_text_height.is_some_and(|min| bounds.height < min) {
            continue;
        }
        // Keep the engine's own line text (it knows whether its script puts spaces between
        // words) when every word can be found in it; otherwise rebuild it from the words.
        let (text, ranges) = match locate_words(&line.text, &words) {
            Some(r) => (line.text, r),
            None => {
                let mut text = String::new();
                let mut ranges = Vec::with_capacity(words.len());
                for (i, w) in words.iter().enumerate() {
                    if i > 0 {
                        text.push(' ');
                    }
                    ranges.push((text.len(), text.len() + w.text.len()));
                    text.push_str(&w.text);
                }
                (text, ranges)
            }
        };
        let mut tl = TextLine::new(text, bounds, WINDOWS_OCR_CONFIDENCE);
        tl.words = words
            .iter()
            .zip(ranges)
            .map(|(w, (start, end))| {
                let [x, y, ww, wh] = w.rect.map(f64::from);
                TextWord {
                    text: w.text.clone(),
                    bounds: mapper.crop_pixels_to_points(x, y, ww, wh),
                    start,
                    end,
                    measured: true,
                }
            })
            .collect();
        if opts.candidates > 1 {
            tl.candidates = vec![Candidate { text: tl.text.clone(), confidence: WINDOWS_OCR_CONFIDENCE }];
        }
        out.push(tl);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;

    fn word(text: &str, x: f32, y: f32, w: f32, h: f32) -> RawWord {
        RawWord { text: text.into(), rect: [x, y, w, h] }
    }

    #[test]
    fn plan_fits_engine_limit() {
        // Fits: one band, no scaling.
        let p = plan_for_engine(1920, 1080, 10_000);
        assert_eq!(
            p,
            EnginePlan { scaled_to: None, bands: vec![(PixelRect::new(0, 0, 1920, 1080), (0, 1080))] }
        );
        // No limit reported.
        assert_eq!(plan_for_engine(50_000, 10, 0).scaled_to, None);
        // Too wide: uniform downscale, aspect kept.
        let p = plan_for_engine(5120, 2880, 2600);
        assert_eq!(p.scaled_to, Some((2600, 1463)));
        assert_eq!(p.bands.len(), 1);
        // Too tall: bands no taller than the limit, cores tiling the height.
        let p = plan_for_engine(1000, 6000, 2600);
        assert_eq!(p.scaled_to, None);
        assert!(p.bands.len() >= 3);
        assert!(p.bands.iter().all(|(b, _)| b.height <= 2600 && b.width == 1000));
        assert_eq!(p.bands.first().unwrap().1 .0, 0);
        assert_eq!(p.bands.last().unwrap().1 .1, 6000);
        for w in p.bands.windows(2) {
            assert_eq!(w[0].1 .1, w[1].1 .0);
            assert!(w[1].0.y + BAND_OVERLAP_PX <= w[0].0.bottom());
        }
        // Both: scaled first, then banded.
        let p = plan_for_engine(4000, 12_000, 2000);
        assert_eq!(p.scaled_to, Some((2000, 6000)));
        assert!(p.bands.iter().all(|(b, _)| b.height <= 2000));
    }

    #[test]
    fn copy_handles_crop_stride_and_swizzle() {
        // 3x2 RGBA frame with 4 bytes of row padding; pixel (x, y) = [x, y, 9, 255].
        let stride = 3 * 4 + 4;
        let mut data = vec![0u8; stride * 2];
        for y in 0..2 {
            for x in 0..3 {
                data[y * stride + x * 4..][..4].copy_from_slice(&[x as u8, y as u8, 9, 255]);
            }
        }
        let f = Frame::new(3, 2, stride, PixelFormat::Rgba8, Rect::new(0.0, 0.0, 3.0, 2.0), data.clone());
        let mut dst = vec![0u8; 2 * 12];
        assert!(copy_bgra(&f, PixelRect::new(1, 0, 2, 2), &mut dst, 12));
        assert_eq!(&dst[..8], &[9, 0, 1, 255, 9, 0, 2, 255]);
        assert_eq!(&dst[12..20], &[9, 1, 1, 255, 9, 1, 2, 255]);
        // BGRA is copied as is.
        let b = Frame::new(3, 2, stride, PixelFormat::Bgra8, f.bounds, data);
        let mut dst = vec![0u8; 8];
        assert!(copy_bgra(&b, PixelRect::new(2, 1, 1, 1), &mut dst, 4));
        assert_eq!(&dst[..4], &[2, 1, 9, 255]);
        // Rejections: crop outside, destination too small, stride shorter than a row.
        assert!(!copy_bgra(&b, PixelRect::new(2, 1, 2, 1), &mut dst, 8));
        assert!(!copy_bgra(&b, PixelRect::new(0, 0, 3, 2), &mut dst, 12));
        assert!(!copy_bgra(&b, PixelRect::new(0, 0, 2, 1), &mut dst, 4));
    }

    #[test]
    fn small_crops_are_padded_onto_a_canvas() {
        assert_eq!(padded_size(1920, 1080), ((1920, 1080), (0, 0)));
        assert_eq!(padded_size(60, 27), ((256, 128), (98, 50)));
        // Wide but short: only as wide as the crop plus margins.
        assert_eq!(padded_size(600, 20), ((632, 128), (16, 54)));
        // A 3x2 frame: background (0, 0) is grey, the crop is the right 2x1 of row 1.
        let mut data = vec![100u8; 3 * 2 * 4];
        data[(3 + 1) * 4..(3 + 3) * 4].copy_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        let f = Frame::new(3, 2, 12, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 3.0, 2.0), data);
        let mut dst = vec![0u8; 4 * 4 * 3];
        assert!(copy_bgra_padded(&f, PixelRect::new(1, 1, 2, 1), &mut dst, 16, (4, 3), (1, 1)));
        let px = |x: usize, y: usize| &dst[y * 16 + x * 4..][..4];
        assert_eq!(px(1, 1), &[1, 2, 3, 0]);
        assert_eq!(px(2, 1), &[4, 5, 6, 0]);
        // Padding takes the crop's top-left colour, opaque.
        assert_eq!(px(0, 0), &[1, 2, 3, 255]);
        assert_eq!(px(3, 2), &[1, 2, 3, 255]);
        // A crop that does not fit the canvas, or a canvas larger than the buffer.
        assert!(!copy_bgra_padded(&f, PixelRect::new(1, 1, 2, 1), &mut dst, 16, (4, 3), (3, 1)));
        assert!(!copy_bgra_padded(&f, PixelRect::new(1, 1, 2, 1), &mut dst, 16, (4, 4), (1, 1)));
    }

    #[test]
    fn assembles_lines_in_global_points() {
        // 2x frame at (100, 50); the bitmap was the crop at (40, 20) px.
        let m =
            Mapper::new(Rect::new(100.0, 50.0, 500.0, 300.0), 1000, 600, PixelRect::new(40, 20, 400, 200));
        let raw = vec![
            RawLine {
                text: "Submit Order".into(),
                words: vec![word("Submit", 10.0, 20.0, 60.0, 20.0), word("Order", 80.0, 22.0, 50.0, 18.0)],
            },
            RawLine { text: String::new(), words: vec![] },
        ];
        let lines = assemble(raw, &m, None, &OcrOptions::default());
        assert_eq!(lines.len(), 1);
        let l = &lines[0];
        assert_eq!(l.text, "Submit Order");
        assert_eq!(l.confidence, WINDOWS_OCR_CONFIDENCE);
        // Union (10, 20)-(130, 40) px in the crop → (50, 40)-(170, 60) frame px → points.
        assert_eq!(l.bounds, Rect::new(125.0, 70.0, 60.0, 10.0));
        assert_eq!(l.words.len(), 2);
        assert!(l.words.iter().all(|w| w.measured));
        assert_eq!((l.words[1].start, l.words[1].end), (7, 12));
        assert_eq!(l.words[1].bounds, Rect::new(160.0, 71.0, 25.0, 9.0));
        assert!(l.candidates.is_empty() && l.rotated.is_none());
    }

    #[test]
    fn rebuilds_text_when_words_are_missing_and_keeps_cjk_spacing() {
        let m = Mapper::new(Rect::new(0.0, 0.0, 100.0, 100.0), 100, 100, PixelRect::new(0, 0, 100, 100));
        let raw = vec![
            // Engine line text that does not contain its words: rebuilt from them.
            RawLine {
                text: "??".into(),
                words: vec![word("a", 0.0, 0.0, 5.0, 5.0), word("bc", 7.0, 0.0, 8.0, 5.0)],
            },
            // CJK: no spaces between words, kept as the engine wrote it.
            RawLine {
                text: "日本語".into(),
                words: vec![word("日本", 0.0, 10.0, 20.0, 10.0), word("語", 20.0, 10.0, 10.0, 10.0)],
            },
        ];
        let opts = OcrOptions { candidates: 3, ..OcrOptions::default() };
        let lines = assemble(raw, &m, None, &opts);
        assert_eq!(lines[0].text, "a bc");
        assert_eq!((lines[0].words[1].start, lines[0].words[1].end), (2, 4));
        assert_eq!(lines[1].text, "日本語");
        // Touching glyphs are one word.
        assert_eq!(lines[1].words.len(), 1);
        assert_eq!((lines[1].words[0].start, lines[1].words[0].end), (0, "日本語".len()));
        assert_eq!(lines[1].candidates.len(), 1);
    }

    #[test]
    fn joins_words_the_engine_split_inside() {
        let m = Mapper::new(Rect::new(0.0, 0.0, 400.0, 100.0), 400, 100, PixelRect::new(0, 0, 400, 100));
        // "Submit Or der" as read from 16 px Segoe UI: a 4 px space, then a 1 px split.
        let raw = vec![RawLine {
            text: "Submit Or der".into(),
            words: vec![
                word("Submit", 10.0, 20.0, 46.0, 12.0),
                word("Or", 60.0, 20.0, 16.0, 12.0),
                word("der", 77.0, 20.0, 22.0, 12.0),
            ],
        }];
        let lines = assemble(raw, &m, None, &OcrOptions::default());
        assert_eq!(lines[0].text, "Submit Order");
        let w: Vec<_> = lines[0].words.iter().map(|w| (w.text.as_str(), w.bounds)).collect();
        assert_eq!(
            w,
            [("Submit", Rect::new(10.0, 20.0, 46.0, 12.0)), ("Order", Rect::new(60.0, 20.0, 39.0, 12.0))]
        );
        assert_eq!((lines[0].words[1].start, lines[0].words[1].end), (7, 12));
    }

    #[test]
    fn filters_by_band_core_and_min_height() {
        let m = Mapper::new(Rect::new(0.0, 0.0, 100.0, 1000.0), 100, 1000, PixelRect::new(0, 400, 100, 300));
        let raw = || {
            vec![
                RawLine { text: "top".into(), words: vec![word("top", 0.0, 10.0, 20.0, 10.0)] },
                RawLine { text: "mid".into(), words: vec![word("mid", 0.0, 150.0, 20.0, 20.0)] },
            ]
        };
        // Core rows 500..600: only the line centred at 400 + 160 survives.
        let kept = assemble(raw(), &m, Some((500, 600)), &OcrOptions::default());
        assert_eq!(kept.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["mid"]);
        let opts = OcrOptions { min_text_height: Some(15.0), ..OcrOptions::default() };
        let kept = assemble(raw(), &m, None, &opts);
        assert_eq!(kept.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["mid"]);
    }
}
