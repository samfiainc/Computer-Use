//! Screenshot sizing and the mapping between model coordinates and global points.
//!
//! A model never sees points. It sees an image of some pixel size (or, for Gemini, a
//! 1000×1000 grid) and answers in that space. [`ScalePolicy`] picks the image size a provider
//! accepts without resizing it server-side; [`CoordMap`] converts both ways for one screenshot,
//! taking the captured region's origin and size from [`cu_core::Frame::bounds`], so secondary
//! displays (non-zero or negative origins) and Retina backing scales need no special casing.

use cu_core::{Point, Rect};

/// An image size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

impl ImageSize {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// A provider's documented image constraints. See `PROVIDERS.md` for where each number comes
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScalePolicy {
    /// Longest allowed side in pixels.
    pub max_long_edge: u32,
    /// Side of the square patch the provider tokenizes images with (28 Anthropic, 32 OpenAI).
    pub patch: u32,
    /// Maximum `ceil(w / patch) * ceil(h / patch)`.
    pub max_patches: u32,
    /// Whether the long-edge limit applies after padding each side up to a whole patch
    /// (Anthropic pads; OpenAI lets a patch overhang).
    pub pad_to_patch: bool,
    /// Never send more pixels than the region has points. On a Retina display this halves the
    /// native capture, which is what every provider's guidance recommends.
    pub cap_to_points: bool,
}

impl ScalePolicy {
    /// Claude 4.7 and later, including every `computer_toolset_20260801` model: 2576 px long
    /// edge, 4784 visual tokens.
    pub const fn anthropic_high_res() -> Self {
        Self { max_long_edge: 2576, patch: 28, max_patches: 4784, pad_to_patch: true, cap_to_points: true }
    }

    /// Earlier Claude models: 1568 px long edge, 1568 visual tokens (about 1.15 MP).
    pub const fn anthropic_standard() -> Self {
        Self { max_long_edge: 1568, patch: 28, max_patches: 1568, pad_to_patch: true, cap_to_points: true }
    }

    /// OpenAI `detail: "original"`: at most 1600 px on the long edge (the docs report strong
    /// results at 1440×900 and 1600×900) and 10,000 32-px patches.
    pub const fn openai() -> Self {
        Self { max_long_edge: 1600, patch: 32, max_patches: 10_000, pad_to_patch: false, cap_to_points: true }
    }

    /// Gemini answers on a normalized grid, so size only affects legibility and cost; 1440 px
    /// matches the documentation's sample screen.
    pub const fn gemini() -> Self {
        Self {
            max_long_edge: 1440,
            patch: 1,
            max_patches: u32::MAX,
            pad_to_patch: false,
            cap_to_points: true,
        }
    }

    /// Number of patches (visual tokens for Anthropic) an image of this size costs.
    pub fn patches(&self, width: u32, height: u32) -> u64 {
        let p = u64::from(self.patch.max(1));
        u64::from(width).div_ceil(p) * u64::from(height).div_ceil(p)
    }

    /// Whether an image of this size is accepted as-is.
    pub fn fits(&self, width: u32, height: u32) -> bool {
        let p = self.patch.max(1);
        let edge = |v: u32| {
            if self.pad_to_patch {
                u64::from(v).div_ceil(u64::from(p)) * u64::from(p)
            } else {
                u64::from(v)
            }
        };
        width > 0
            && height > 0
            && edge(width) <= u64::from(self.max_long_edge)
            && edge(height) <= u64::from(self.max_long_edge)
            && self.patches(width, height) <= u64::from(self.max_patches)
    }

    /// The largest aspect-preserving size that fits, or the input when it already fits. This is
    /// the binary search from Anthropic's `resized_size` reference helper.
    pub fn fit(&self, width: u32, height: u32) -> ImageSize {
        let (width, height) = (width.max(1), height.max(1));
        if self.fits(width, height) {
            return ImageSize::new(width, height);
        }
        if height > width {
            let s = self.fit(height, width);
            return ImageSize::new(s.height, s.width);
        }
        let aspect = f64::from(width) / f64::from(height);
        let short = |long: u32| ((f64::from(long) / aspect).round_ties_even() as u32).max(1);
        // `lo` always fits (a 1-px-wide sliver), `hi` never does.
        let (mut lo, mut hi) = (1u32, width);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if self.fits(mid, short(mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        ImageSize::new(lo, short(lo))
    }

    /// The size to send for a capture of `pixels` covering `bounds` points.
    pub fn target_for(&self, pixels: ImageSize, bounds: Rect) -> ImageSize {
        let mut size = pixels;
        if self.cap_to_points && bounds.width >= 1.0 && bounds.height >= 1.0 {
            let (pw, ph) = (bounds.width.round() as u32, bounds.height.round() as u32);
            if pw < size.width || ph < size.height {
                size = ImageSize::new(pw.min(size.width).max(1), ph.min(size.height).max(1));
            }
        }
        self.fit(size.width, size.height)
    }
}

/// Converts between one screenshot's model coordinate space and global points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoordMap {
    /// The region of the global point space the screenshot covers.
    pub bounds: Rect,
    /// The model's coordinate space: the sent image's pixel size, or 1000×1000 for a grid.
    pub space: ImageSize,
}

impl CoordMap {
    /// Model coordinates are pixels of an image of `image` size covering `bounds`.
    pub const fn pixels(bounds: Rect, image: ImageSize) -> Self {
        Self { bounds, space: image }
    }

    /// Model coordinates are integers `0..cells` on each axis (Gemini uses 1000).
    pub const fn grid(bounds: Rect, cells: u32) -> Self {
        Self { bounds, space: ImageSize::new(cells, cells) }
    }

    fn sx(&self) -> f64 {
        self.bounds.width / f64::from(self.space.width.max(1))
    }

    fn sy(&self) -> f64 {
        self.bounds.height / f64::from(self.space.height.max(1))
    }

    /// Whether a model coordinate lies inside the space. The far edge (`x == width`) is
    /// tolerated because models round up to it.
    pub fn in_range(&self, x: f64, y: f64) -> bool {
        x >= 0.0 && y >= 0.0 && x <= f64::from(self.space.width) && y <= f64::from(self.space.height)
    }

    /// The global point for a model coordinate. Whole numbers name a pixel (or grid cell) and
    /// map to its centre; fractional values map exactly. Values on the far edge are pulled in
    /// to the last cell.
    pub fn to_point(&self, x: f64, y: f64) -> Point {
        fn centre(v: f64, n: u32) -> f64 {
            let last = f64::from(n.max(1) - 1);
            if v.fract() == 0.0 {
                v.clamp(0.0, last) + 0.5
            } else {
                v.clamp(0.0, last + 1.0)
            }
        }
        Point::new(
            self.bounds.x + centre(x, self.space.width) * self.sx(),
            self.bounds.y + centre(y, self.space.height) * self.sy(),
        )
    }

    /// The model coordinate (pixel or cell index) containing a global point, clamped to the
    /// space. Exact inverse of [`to_point`](Self::to_point) for whole-number inputs.
    pub fn to_model(&self, p: Point) -> (u32, u32) {
        let cell = |v: f64, n: u32| -> u32 {
            let last = f64::from(n.max(1) - 1);
            if v.is_nan() {
                0
            } else {
                v.floor().clamp(0.0, last) as u32
            }
        };
        (
            cell((p.x - self.bounds.x) / self.sx(), self.space.width),
            cell((p.y - self.bounds.y) / self.sy(), self.space.height),
        )
    }

    /// A model-space rectangle given by two corners, as global points. Corners map as edges
    /// (not pixel centres) and are clamped to the space; the result is never inverted.
    pub fn rect_to_points(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
        let (w, h) = (f64::from(self.space.width), f64::from(self.space.height));
        let (ax, bx) = (x0.min(x1).clamp(0.0, w), x0.max(x1).clamp(0.0, w));
        let (ay, by) = (y0.min(y1).clamp(0.0, h), y0.max(y1).clamp(0.0, h));
        Rect::new(
            self.bounds.x + ax * self.sx(),
            self.bounds.y + ay * self.sy(),
            (bx - ax) * self.sx(),
            (by - ay) * self.sy(),
        )
    }

    /// Scale a distance in model units to points.
    pub fn delta_to_points(&self, dx: f64, dy: f64) -> (f64, f64) {
        (dx * self.sx(), dy * self.sy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn reproduces_documented_resizes() {
        let standard = ScalePolicy { cap_to_points: false, ..ScalePolicy::anthropic_standard() };
        let high = ScalePolicy { cap_to_points: false, ..ScalePolicy::anthropic_high_res() };
        // Worked examples from Anthropic's vision docs.
        assert_eq!(standard.fit(1075, 1520), ImageSize::new(924, 1307));
        assert_eq!(standard.fit(1920, 1080), ImageSize::new(1456, 819));
        // The docs' table lists 1269x952 for 2000x1500; their helper (and this code) gives the
        // equally valid 1270x952, which costs the same 1,564 tokens.
        assert_eq!(standard.fit(2000, 1500), ImageSize::new(1270, 952));
        assert_eq!(standard.patches(1270, 952), 1564);
        assert_eq!(standard.fit(3840, 2160), ImageSize::new(1456, 819));
        assert_eq!(high.fit(3840, 2160), ImageSize::new(2576, 1449));
        assert_eq!(high.fit(1920, 1080), ImageSize::new(1920, 1080));
        assert_eq!(standard.fit(1000, 1000), ImageSize::new(1000, 1000));
        assert_eq!(standard.patches(1456, 819), 1560);
        assert_eq!(high.patches(2576, 1449), 4784);
    }

    #[test]
    fn retina_capture_is_sent_at_point_size() {
        let bounds = Rect::new(0.0, 0.0, 1280.0, 800.0);
        let px = ImageSize::new(2560, 1600);
        assert_eq!(ScalePolicy::anthropic_high_res().target_for(px, bounds), ImageSize::new(1280, 800));
        assert_eq!(ScalePolicy::openai().target_for(px, bounds), ImageSize::new(1280, 800));
        // A 5K display at 2x: 2560x1440 points still has to shrink for the standard tier.
        let big = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let sent = ScalePolicy::anthropic_standard().target_for(ImageSize::new(5120, 2880), big);
        assert!(ScalePolicy::anthropic_standard().fits(sent.width, sent.height));
        assert_eq!(sent, ImageSize::new(1456, 819));
        assert_eq!(
            ScalePolicy::openai().target_for(ImageSize::new(5120, 2880), big),
            ImageSize::new(1600, 900)
        );
        let uncapped = ScalePolicy { cap_to_points: false, ..ScalePolicy::anthropic_high_res() };
        // Native Retina pixels exceed even the high-resolution token budget (92 x 58 patches).
        assert_eq!(uncapped.target_for(px, bounds), ImageSize::new(2420, 1512));
    }

    #[test]
    fn maps_pixel_centres_and_secondary_displays() {
        // 1280x800 pt display sent at 640x400: one model pixel is 2 pt.
        let map = CoordMap::pixels(Rect::new(0.0, 0.0, 1280.0, 800.0), ImageSize::new(640, 400));
        assert_eq!(map.to_point(0.0, 0.0), Point::new(1.0, 1.0));
        assert_eq!(map.to_point(639.0, 399.0), Point::new(1279.0, 799.0));
        assert_eq!(map.to_point(640.0, 400.0), Point::new(1279.0, 799.0));
        assert_eq!(map.to_model(Point::new(1279.9, 799.9)), (639, 399));
        assert_eq!(map.to_model(Point::new(-5.0, 9000.0)), (0, 399));
        assert!(map.in_range(640.0, 400.0) && !map.in_range(641.0, 0.0) && !map.in_range(-1.0, 0.0));
        // A display to the left of and above the main one.
        let left = CoordMap::pixels(Rect::new(-1920.0, -200.0, 1920.0, 1080.0), ImageSize::new(1920, 1080));
        assert_eq!(left.to_point(0.0, 0.0), Point::new(-1919.5, -199.5));
        assert_eq!(left.to_model(Point::new(-1.0, 879.5)), (1919, 1079));
        // Gemini grid.
        let grid = CoordMap::grid(Rect::new(0.0, 0.0, 1000.0, 500.0), 1000);
        assert_eq!(grid.to_point(500.0, 500.0), Point::new(500.5, 250.25));
        assert_eq!(grid.to_point(999.0, 999.0), Point::new(999.5, 499.75));
        assert_eq!(map.rect_to_points(100.0, 50.0, 200.0, 100.0), Rect::new(200.0, 100.0, 200.0, 100.0));
        assert_eq!(map.rect_to_points(200.0, 100.0, 100.0, 50.0), Rect::new(200.0, 100.0, 200.0, 100.0));
        assert_eq!(map.delta_to_points(10.0, -5.0), (20.0, -10.0));
    }

    fn arb_bounds() -> impl Strategy<Value = Rect> {
        (-6000i32..6000, -4000i32..4000, 200u32..6000, 200u32..4000, 0u8..4).prop_map(|(x, y, w, h, frac)| {
            // Quarter-point origins and sizes occur with fractional display scaling.
            let f = f64::from(frac) * 0.25;
            Rect::new(f64::from(x) + f, f64::from(y) - f, f64::from(w) + f, f64::from(h) + f)
        })
    }

    proptest! {
        #[test]
        fn model_point_model_round_trip(bounds in arb_bounds(), w in 1u32..4000, h in 1u32..4000, fx in 0.0f64..1.0, fy in 0.0f64..1.0) {
            let map = CoordMap::pixels(bounds, ImageSize::new(w, h));
            let (x, y) = (((f64::from(w) * fx) as u32).min(w - 1), ((f64::from(h) * fy) as u32).min(h - 1));
            let p = map.to_point(f64::from(x), f64::from(y));
            prop_assert!(bounds.contains(p), "{p:?} outside {bounds:?}");
            prop_assert_eq!(map.to_model(p), (x, y));
        }

        #[test]
        fn grid_round_trip(bounds in arb_bounds(), x in 0u32..1000, y in 0u32..1000) {
            let map = CoordMap::grid(bounds, 1000);
            let p = map.to_point(f64::from(x), f64::from(y));
            prop_assert!(bounds.contains(p));
            prop_assert_eq!(map.to_model(p), (x, y));
        }

        #[test]
        fn point_model_point_stays_within_one_cell(bounds in arb_bounds(), w in 1u32..4000, h in 1u32..4000, fx in 0.0f64..1.0, fy in 0.0f64..1.0) {
            let map = CoordMap::pixels(bounds, ImageSize::new(w, h));
            let p = Point::new(bounds.x + bounds.width * fx, bounds.y + bounds.height * fy);
            let (x, y) = map.to_model(p);
            let q = map.to_point(f64::from(x), f64::from(y));
            let (cw, ch) = map.delta_to_points(1.0, 1.0);
            prop_assert!((q.x - p.x).abs() <= cw / 2.0 + 1e-6 && (q.y - p.y).abs() <= ch / 2.0 + 1e-6);
        }

        #[test]
        fn retina_scale_round_trip(pw in 320u32..3000, ph in 240u32..2000, scale in 1u32..4, fx in 0.0f64..1.0, fy in 0.0f64..1.0) {
            // Capture at `scale` pixels per point, send what the policy picks, click, map back.
            let bounds = Rect::new(0.0, 0.0, f64::from(pw), f64::from(ph));
            for policy in [ScalePolicy::anthropic_high_res(), ScalePolicy::anthropic_standard(), ScalePolicy::openai(), ScalePolicy::gemini()] {
                let sent = policy.target_for(ImageSize::new(pw * scale, ph * scale), bounds);
                prop_assert!(policy.fits(sent.width, sent.height));
                prop_assert!(sent.width <= pw && sent.height <= ph);
                let map = CoordMap::pixels(bounds, sent);
                let (x, y) = (((f64::from(sent.width) * fx) as u32).min(sent.width - 1), ((f64::from(sent.height) * fy) as u32).min(sent.height - 1));
                prop_assert_eq!(map.to_model(map.to_point(f64::from(x), f64::from(y))), (x, y));
            }
        }

        #[test]
        fn fit_is_maximal_and_keeps_aspect(w in 1u32..9000, h in 1u32..9000) {
            for policy in [ScalePolicy::anthropic_high_res(), ScalePolicy::anthropic_standard(), ScalePolicy::openai()] {
                let s = policy.fit(w, h);
                prop_assert!(policy.fits(s.width, s.height), "{s:?} does not fit");
                prop_assert!(s.width <= w && s.height <= h);
                if (s.width, s.height) != (w, h) && s.width.min(s.height) > 8 {
                    let (a, b) = (f64::from(w) / f64::from(h), f64::from(s.width) / f64::from(s.height));
                    prop_assert!((a / b - 1.0).abs() < 0.08, "aspect {a} became {b}");
                }
            }
        }
    }
}
