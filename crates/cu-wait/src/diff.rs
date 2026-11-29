//! Cheap frame comparison: which parts of the screen differ between two captures.

use std::sync::Arc;

use cu_core::{Frame, Rect};

/// Where two frames differ, as rectangles in global points. Empty means no difference was
/// found in the compared area.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FrameDelta {
    pub rects: Vec<Rect>,
}

impl FrameDelta {
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Total area of the rectangles in square points.
    pub fn area(&self) -> f64 {
        self.rects.iter().map(Rect::area).sum()
    }

    /// The bounding box of every rectangle.
    pub fn bounds(&self) -> Option<Rect> {
        self.rects.iter().copied().reduce(|a, b| a.union(&b))
    }
}

/// What part of the frames to compare.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiffScope<'a> {
    /// Only compare inside this rectangle (global points). `None` compares everything.
    pub region: Option<Rect>,
    /// Differences that lie wholly inside one of these rectangles (global points) are not
    /// reported.
    pub masks: &'a [Rect],
}

/// A frame comparison strategy. [`SampledDiffer`] is the built-in one; `ImageDiffer` (feature
/// `image`) wraps cu-image's tile differ.
pub trait FrameDiffer: Send {
    /// Compare two captures of the same target. Frames of different size or format count as
    /// changed everywhere.
    fn diff(&mut self, prev: &Frame, next: &Frame, scope: &DiffScope<'_>) -> FrameDelta;
}

impl<D: FrameDiffer + ?Sized> FrameDiffer for Box<D> {
    fn diff(&mut self, prev: &Frame, next: &Frame, scope: &DiffScope<'_>) -> FrameDelta {
        (**self).diff(prev, next, scope)
    }
}

/// Compares every `row_step`-th pixel row, cell by cell.
///
/// Sampled rows are compared across their whole width, so any change at least `row_step`
/// pixels tall is caught however narrow it is (a text caret, a one-pixel progress hairline
/// that is tall enough); a change shorter than `row_step` pixels can be missed. Identical
/// rows cost one `memcmp`; only rows that differ are split into cells. Changes are reported
/// as rectangles on a `cell_px` grid. Masks are honoured per pixel span, not per cell, so a
/// mask drawn tightly around a clock works even though the grid is coarser.
#[derive(Debug, Clone)]
pub struct SampledDiffer {
    /// Grid cell edge in pixels (default 32).
    pub cell_px: u32,
    /// Compare one pixel row in this many (default 4; 1 compares every pixel).
    pub row_step: u32,
    grid: Vec<bool>,
}

impl Default for SampledDiffer {
    fn default() -> Self {
        Self::new(32, 4)
    }
}

/// A pixel rectangle, end-exclusive.
#[derive(Debug, Clone, Copy)]
struct Px {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

/// The pixels of `frame` that `rect` touches (rounded outward), or `None` if it misses.
fn to_pixels(frame: &Frame, rect: &Rect) -> Option<Px> {
    let (sx, sy) = (frame.scale_x(), frame.scale_y());
    let clamp = |v: f64, max: u32| v.clamp(0.0, f64::from(max)) as usize;
    // The epsilon keeps a rectangle that lands exactly on a pixel edge from spilling over it.
    let px = Px {
        x0: clamp(((rect.x - frame.bounds.x) * sx + 1e-6).floor(), frame.width),
        y0: clamp(((rect.y - frame.bounds.y) * sy + 1e-6).floor(), frame.height),
        x1: clamp(((rect.right() - frame.bounds.x) * sx - 1e-6).ceil(), frame.width),
        y1: clamp(((rect.bottom() - frame.bounds.y) * sy - 1e-6).ceil(), frame.height),
    };
    (px.x0 < px.x1 && px.y0 < px.y1).then_some(px)
}

fn same_shape(a: &Frame, b: &Frame) -> bool {
    a.width == b.width && a.height == b.height && a.format == b.format
}

/// The delta for frames that cannot be compared pixel by pixel: everything in scope changed.
fn everything(next: &Frame, scope: &DiffScope<'_>) -> FrameDelta {
    let rect = match scope.region {
        Some(region) => region.intersection(&next.bounds),
        None => Some(next.bounds),
    };
    FrameDelta { rects: rect.into_iter().collect() }
}

impl SampledDiffer {
    pub fn new(cell_px: u32, row_step: u32) -> Self {
        Self { cell_px: cell_px.max(1), row_step: row_step.max(1), grid: Vec::new() }
    }

    /// Compares every pixel.
    pub fn exact() -> Self {
        Self::new(32, 1)
    }
}

/// Whether the bytes that differ between `a` and `b` (one cell's worth of row `y`, starting at
/// pixel `x`) all fall inside a single mask.
fn span_masked(a: &[u8], b: &[u8], x: usize, y: usize, masks: &[Px]) -> bool {
    let differs = |(p, q): (&[u8; 4], &[u8; 4])| p != q;
    let mut pairs = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter());
    let Some(first) = pairs.clone().position(differs) else { return true };
    let last = pairs.rposition(differs).unwrap_or(first);
    let (x0, x1) = (x + first, x + last);
    masks.iter().any(|m| m.y0 <= y && y < m.y1 && m.x0 <= x0 && x1 < m.x1)
}

impl FrameDiffer for SampledDiffer {
    fn diff(&mut self, prev: &Frame, next: &Frame, scope: &DiffScope<'_>) -> FrameDelta {
        if !same_shape(prev, next) {
            return everything(next, scope);
        }
        if Arc::ptr_eq(&prev.data, &next.data) && prev.stride == next.stride {
            return FrameDelta::default();
        }
        let window = match scope.region {
            Some(region) => match to_pixels(next, &region) {
                Some(px) => px,
                None => return FrameDelta::default(),
            },
            None => Px { x0: 0, y0: 0, x1: next.width as usize, y1: next.height as usize },
        };
        let masks: Vec<Px> = scope.masks.iter().filter_map(|m| to_pixels(next, m)).collect();
        let cell = self.cell_px as usize;
        let cols = (window.x1 - window.x0).div_ceil(cell);
        let rows = (window.y1 - window.y0).div_ceil(cell);
        self.grid.clear();
        self.grid.resize(cols * rows, false);
        let mut any = false;

        let (a, b) = (&prev.data[..], &next.data[..]);
        let width_bytes = (window.x1 - window.x0) * 4;
        for y in (window.y0..window.y1).step_by(self.row_step as usize) {
            let ra = &a[y * prev.stride + window.x0 * 4..][..width_bytes];
            let rb = &b[y * next.stride + window.x0 * 4..][..width_bytes];
            if ra == rb {
                continue;
            }
            let flags = &mut self.grid[(y - window.y0) / cell * cols..][..cols];
            let cells = ra.chunks(cell * 4).zip(rb.chunks(cell * 4));
            for (c, (ca, cb)) in cells.enumerate() {
                if flags[c] || ca == cb {
                    continue;
                }
                if masks.is_empty() || !span_masked(ca, cb, window.x0 + c * cell, y, &masks) {
                    flags[c] = true;
                    any = true;
                }
            }
        }
        if !any {
            return FrameDelta::default();
        }

        // Turn flagged cells into rectangles: horizontal runs, merged down the rows while the
        // run repeats exactly.
        let (sx, sy) = (next.scale_x(), next.scale_y());
        let to_rect = |c0: usize, c1: usize, r0: usize, r1: usize| {
            let x0 = window.x0 + c0 * cell;
            let x1 = (window.x0 + c1 * cell).min(window.x1);
            let y0 = window.y0 + r0 * cell;
            let y1 = (window.y0 + r1 * cell).min(window.y1);
            Rect::new(
                next.bounds.x + x0 as f64 / sx,
                next.bounds.y + y0 as f64 / sy,
                (x1 - x0) as f64 / sx,
                (y1 - y0) as f64 / sy,
            )
        };
        let mut rects = Vec::new();
        // Runs still growing downward: (first column, end column, first row).
        let mut open: Vec<(usize, usize, usize)> = Vec::new();
        let mut current: Vec<(usize, usize)> = Vec::new();
        for r in 0..=rows {
            current.clear();
            if r < rows {
                let flags = &self.grid[r * cols..][..cols];
                let mut c = 0;
                while c < cols {
                    if flags[c] {
                        let start = c;
                        while c < cols && flags[c] {
                            c += 1;
                        }
                        current.push((start, c));
                    } else {
                        c += 1;
                    }
                }
            }
            open.retain(|&(c0, c1, r0)| {
                let continues = current.contains(&(c0, c1));
                if !continues {
                    rects.push(to_rect(c0, c1, r0, r));
                }
                continues
            });
            for &(c0, c1) in &current {
                if !open.iter().any(|&(o0, o1, _)| (o0, o1) == (c0, c1)) {
                    open.push((c0, c1, r));
                }
            }
        }
        FrameDelta { rects }
    }
}

/// [`FrameDiffer`] backed by `cu_image::diff`: a parallel tile comparison of every pixel,
/// with an optional per-channel tolerance for noisy captures.
///
/// Masks are applied to whole dirty rectangles (a rectangle is dropped when one mask contains
/// it), which is coarser than [`SampledDiffer`]'s per-pixel masking: make masks at least a
/// tile larger than what they cover.
#[cfg(feature = "image")]
#[derive(Debug, Clone, Default)]
pub struct ImageDiffer {
    pub options: cu_image::DiffOptions,
}

#[cfg(feature = "image")]
impl FrameDiffer for ImageDiffer {
    fn diff(&mut self, prev: &Frame, next: &Frame, scope: &DiffScope<'_>) -> FrameDelta {
        if !same_shape(prev, next) {
            return everything(next, scope);
        }
        // With a region, compare only the region's pixels (rounded outward, as
        // `SampledDiffer` does): diffing whole frames and clipping the tile rectangles
        // afterwards would report a change outside the region that shares a tile with it.
        let cropped;
        let (prev, next) = match scope.region {
            None => (prev, next),
            Some(region) => {
                let Some(px) = to_pixels(next, &region) else { return FrameDelta::default() };
                let px = cu_image::PixelRect::new(
                    px.x0 as u32,
                    px.y0 as u32,
                    (px.x1 - px.x0) as u32,
                    (px.y1 - px.y0) as u32,
                );
                match (cu_image::crop_pixels(prev, px), cu_image::crop_pixels(next, px)) {
                    (Ok(a), Ok(b)) => {
                        cropped = (a, b);
                        (&cropped.0, &cropped.1)
                    }
                    _ => return everything(next, scope),
                }
            }
        };
        let Ok(diff) = cu_image::diff::diff(prev, next, &self.options) else {
            return everything(next, scope);
        };
        let rects = diff
            .rects
            .iter()
            .map(|r| r.to_points(next))
            .filter_map(|r| match scope.region {
                Some(region) => r.intersection(&region),
                None => Some(r),
            })
            .filter(|r| !scope.masks.iter().any(|m| m.contains_rect(r)))
            .collect();
        FrameDelta { rects }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{paint, solid};

    const SCREEN: Rect = Rect::new(0.0, 0.0, 160.0, 100.0);

    fn base() -> Frame {
        // 320x200 px at 2x.
        solid(320, 200, SCREEN, [10, 20, 30, 255])
    }

    #[test]
    fn identical_frames_have_no_delta() {
        let a = base();
        let mut d = SampledDiffer::default();
        assert!(d.diff(&a, &a.clone(), &DiffScope::default()).is_empty());
        let b = base();
        assert!(d.diff(&a, &b, &DiffScope::default()).is_empty());
    }

    #[test]
    fn reports_changed_cells_in_points() {
        let a = base();
        // 40..50 pt x, 20..30 pt y -> pixels 80..100, 40..60: cells (2..=3, 1).
        let b = paint(&a, Rect::new(40.0, 20.0, 10.0, 10.0), [255, 255, 255, 255]);
        let delta = SampledDiffer::default().diff(&a, &b, &DiffScope::default());
        assert_eq!(delta.rects, [Rect::new(32.0, 16.0, 32.0, 16.0)]);
        assert_eq!(delta.area(), 512.0);
        assert_eq!(delta.bounds(), Some(Rect::new(32.0, 16.0, 32.0, 16.0)));
    }

    #[test]
    fn separate_changes_give_separate_rects_and_tall_runs_merge() {
        let a = base();
        let b = paint(&a, Rect::new(0.0, 0.0, 4.0, 40.0), [1, 1, 1, 255]);
        let b = paint(&b, Rect::new(120.0, 80.0, 4.0, 4.0), [1, 1, 1, 255]);
        let delta = SampledDiffer::default().diff(&a, &b, &DiffScope::default());
        assert_eq!(delta.rects, [Rect::new(0.0, 0.0, 16.0, 48.0), Rect::new(112.0, 80.0, 16.0, 16.0)]);
    }

    #[test]
    fn a_caret_is_caught_and_a_sub_step_change_needs_exact() {
        let a = base();
        // One pixel wide, 16 px tall.
        let caret = paint(&a, Rect::new(50.5, 30.0, 0.5, 8.0), [255, 255, 255, 255]);
        assert!(!SampledDiffer::default().diff(&a, &caret, &DiffScope::default()).is_empty());
        // A single pixel on a row the sampler skips.
        let dot = paint(&a, Rect::new(50.0, 30.5, 0.5, 0.5), [255, 255, 255, 255]);
        assert!(SampledDiffer::default().diff(&a, &dot, &DiffScope::default()).is_empty());
        assert!(!SampledDiffer::exact().diff(&a, &dot, &DiffScope::default()).is_empty());
    }

    #[test]
    fn region_limits_the_comparison_and_clips_rects() {
        let a = base();
        let b = paint(&a, Rect::new(10.0, 10.0, 4.0, 4.0), [9, 9, 9, 255]);
        let b = paint(&b, Rect::new(100.0, 60.0, 4.0, 4.0), [9, 9, 9, 255]);
        let region = Rect::new(90.0, 50.0, 40.0, 30.0);
        let scope = DiffScope { region: Some(region), masks: &[] };
        let delta = SampledDiffer::default().diff(&a, &b, &scope);
        assert_eq!(delta.rects, [Rect::new(90.0, 50.0, 16.0, 16.0)]);
        let elsewhere = DiffScope { region: Some(Rect::new(500.0, 500.0, 10.0, 10.0)), masks: &[] };
        assert!(SampledDiffer::default().diff(&a, &b, &elsewhere).is_empty());
    }

    #[test]
    fn masks_are_pixel_tight() {
        let a = base();
        let clock = Rect::new(140.0, 2.0, 18.0, 8.0);
        let b = paint(&a, Rect::new(142.0, 3.0, 10.0, 6.0), [200, 200, 200, 255]);
        let masks = [clock];
        let masked = DiffScope { region: None, masks: &masks };
        assert!(SampledDiffer::default().diff(&a, &b, &masked).is_empty());
        // A change poking out of the mask is still reported.
        let c = paint(&b, Rect::new(136.0, 3.0, 10.0, 2.0), [200, 200, 200, 255]);
        assert!(!SampledDiffer::default().diff(&a, &c, &masked).is_empty());
        // And so is one elsewhere in the same cell row.
        let d = paint(&b, Rect::new(20.0, 3.0, 2.0, 2.0), [200, 200, 200, 255]);
        assert_eq!(SampledDiffer::default().diff(&a, &d, &masked).rects, [Rect::new(16.0, 0.0, 16.0, 16.0)]);
    }

    #[test]
    fn different_shapes_change_everything_in_scope() {
        let a = base();
        let b = solid(160, 100, SCREEN, [10, 20, 30, 255]);
        let mut d = SampledDiffer::default();
        assert_eq!(d.diff(&a, &b, &DiffScope::default()).rects, [SCREEN]);
        let region = Rect::new(150.0, 90.0, 50.0, 50.0);
        let scope = DiffScope { region: Some(region), masks: &[] };
        assert_eq!(d.diff(&a, &b, &scope).rects, [Rect::new(150.0, 90.0, 10.0, 10.0)]);
    }

    #[test]
    fn padded_strides_and_odd_sizes() {
        // 70x45 px with 8 bytes of row padding; frames differ only in padding, then in the
        // last pixel.
        let make = |pad: u8, last: u8| {
            let stride = 70 * 4 + 8;
            let mut data = vec![7u8; stride * 45];
            for y in 0..45 {
                data[y * stride + 280..(y + 1) * stride].fill(pad);
            }
            data[44 * stride + 69 * 4] = last;
            Frame::new(70, 45, stride, cu_core::PixelFormat::Bgra8, Rect::new(0.0, 0.0, 70.0, 45.0), data)
        };
        let mut d = SampledDiffer::exact();
        assert!(d.diff(&make(1, 7), &make(2, 7), &DiffScope::default()).is_empty());
        let delta = d.diff(&make(1, 7), &make(1, 8), &DiffScope::default());
        assert_eq!(delta.rects, [Rect::new(64.0, 32.0, 6.0, 13.0)]);
    }

    #[cfg(feature = "image")]
    #[test]
    fn image_differ_agrees_on_where() {
        let a = base();
        let b = paint(&a, Rect::new(40.0, 20.0, 10.0, 10.0), [255, 255, 255, 255]);
        let mut d = ImageDiffer::default();
        assert!(d.diff(&a, &a.clone(), &DiffScope::default()).is_empty());
        let delta = d.diff(&a, &b, &DiffScope::default());
        assert!(delta.bounds().unwrap().contains_rect(&Rect::new(40.0, 20.0, 10.0, 10.0)));
        let masks = [Rect::new(0.0, 0.0, 100.0, 100.0)];
        assert!(d.diff(&a, &b, &DiffScope { region: None, masks: &masks }).is_empty());
    }

    /// A change outside the region that shares a 32 px tile with it is not "inside".
    #[cfg(feature = "image")]
    #[test]
    fn image_differ_compares_only_inside_the_region() {
        let a = base();
        // Pixels 0..8 changed; the region covers pixels 20..30 of the same tile.
        let b = paint(&a, Rect::new(0.0, 0.0, 4.0, 4.0), [255, 255, 255, 255]);
        let scope = DiffScope { region: Some(Rect::new(10.0, 0.0, 5.0, 5.0)), masks: &[] };
        assert!(SampledDiffer::exact().diff(&a, &b, &scope).is_empty());
        assert!(ImageDiffer::default().diff(&a, &b, &scope).is_empty());
        let c = paint(&b, Rect::new(12.0, 1.0, 1.0, 1.0), [1, 2, 3, 255]);
        let delta = ImageDiffer::default().diff(&a, &c, &scope);
        assert_eq!(delta.rects, [Rect::new(10.0, 0.0, 5.0, 5.0)]);
    }
}
