//! Pure geometry: output sizing, region → display mapping, point → pixel rectangles.

use cu_core::{DisplayInfo, Rect};

/// A rectangle in frame pixels, origin top-left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Tolerance for float noise when snapping point coordinates to the pixel grid.
const SNAP_EPSILON: f64 = 1e-6;

/// The size to capture at so that neither dimension exceeds `max_dimension`.
///
/// Never upscales, preserves the aspect ratio (to the nearest pixel) and never returns a zero
/// dimension. `None` keeps the native size.
pub fn fit_within(width: u32, height: u32, max_dimension: Option<u32>) -> (u32, u32) {
    let longest = width.max(height);
    let Some(max) = max_dimension.map(|m| m.max(1)) else {
        return (width, height);
    };
    if longest <= max {
        return (width, height);
    }
    let scale = |v: u32| -> u32 {
        let scaled = (u64::from(v) * u64::from(max) + u64::from(longest) / 2) / u64::from(longest);
        (scaled as u32).clamp(1, max)
    };
    (scale(width), scale(height))
}

/// Native pixel size of a display: its point bounds times its scale factor.
pub fn native_pixels(display: &DisplayInfo) -> (u32, u32) {
    let px = |points: f64| (points * display.scale).round().max(1.0) as u32;
    (px(display.bounds.width), px(display.bounds.height))
}

/// Pick the display a region should be captured from: the one it overlaps most.
///
/// Returns the display's index and the part of `region` that lies on it. Ties go to the main
/// display, then to the earlier entry. `None` when the region is empty or touches no display.
pub fn display_for_region(displays: &[DisplayInfo], region: Rect) -> Option<(usize, Rect)> {
    if region.is_empty() {
        return None;
    }
    let mut best: Option<(usize, Rect)> = None;
    for (index, display) in displays.iter().enumerate() {
        let Some(overlap) = display.bounds.intersection(&region) else {
            continue;
        };
        let better = match &best {
            None => true,
            Some((best_index, best_overlap)) => {
                let (area, best_area) = (overlap.area(), best_overlap.area());
                area > best_area || (area == best_area && display.is_main && !displays[*best_index].is_main)
            }
        };
        if better {
            best = Some((index, overlap));
        }
    }
    best
}

/// Every display a region lies on, with the part of the region on each: the main display
/// first, then by overlap area. Displays whose part is already covered by an earlier entry
/// (mirrored displays) are left out.
pub fn displays_for_region(displays: &[DisplayInfo], region: Rect) -> Vec<(usize, Rect)> {
    if region.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<(usize, Rect)> = displays
        .iter()
        .enumerate()
        .filter_map(|(index, display)| Some((index, display.bounds.intersection(&region)?)))
        .collect();
    parts.sort_by(|(a, ra), (b, rb)| {
        (displays[*b].is_main.cmp(&displays[*a].is_main)).then(rb.area().total_cmp(&ra.area())).then(a.cmp(b))
    });
    let mut kept: Vec<(usize, Rect)> = Vec::with_capacity(parts.len());
    for (index, part) in parts {
        if !kept.iter().any(|(_, earlier)| earlier.contains_rect(&part)) {
            kept.push((index, part));
        }
    }
    kept
}

/// Where a part covering `part` (global points) lands on a canvas whose top-left is `origin`
/// and which holds `scale` pixels per point, clipped to the canvas size.
pub fn canvas_rect(origin: (f64, f64), scale: f64, canvas: (u32, u32), part: Rect) -> PixelRect {
    let (width, height) = (canvas.0.max(1), canvas.1.max(1));
    let edge = |v: f64, lo: u32, hi: u32| ((v * scale).round().max(0.0).min(f64::from(hi)) as u32).max(lo);
    let x0 = edge(part.x - origin.0, 0, width - 1);
    let y0 = edge(part.y - origin.1, 0, height - 1);
    let x1 = edge(part.right() - origin.0, x0 + 1, width);
    let y1 = edge(part.bottom() - origin.1, y0 + 1, height);
    PixelRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
}

/// Map a region in global points onto the pixel grid of a frame covering `bounds`.
///
/// The region is clipped to the frame and snapped outward to whole pixels, so the result always
/// covers everything that was asked for. Returns the pixel rectangle together with the exact
/// point rectangle those pixels cover, or `None` when the region misses the frame.
pub fn region_to_pixels(bounds: Rect, width: u32, height: u32, region: Rect) -> Option<(PixelRect, Rect)> {
    if width == 0 || height == 0 || bounds.is_empty() {
        return None;
    }
    let clipped = bounds.intersection(&region)?;
    let (sx, sy) = (f64::from(width) / bounds.width, f64::from(height) / bounds.height);
    let lo = |v: f64, max: u32| ((v + SNAP_EPSILON).floor().max(0.0) as u32).min(max - 1);
    let hi = |v: f64, max: u32| ((v - SNAP_EPSILON).ceil().max(0.0) as u32).min(max);
    let x0 = lo((clipped.x - bounds.x) * sx, width);
    let y0 = lo((clipped.y - bounds.y) * sy, height);
    let x1 = hi((clipped.right() - bounds.x) * sx, width).max(x0 + 1);
    let y1 = hi((clipped.bottom() - bounds.y) * sy, height).max(y0 + 1);
    let pixels = PixelRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
    let points = Rect::new(
        bounds.x + f64::from(x0) / sx,
        bounds.y + f64::from(y0) / sy,
        f64::from(pixels.width) / sx,
        f64::from(pixels.height) / sy,
    );
    Some((pixels, points))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::DisplayId;

    fn display(id: u32, bounds: Rect, scale: f64, is_main: bool) -> DisplayInfo {
        DisplayInfo { id: DisplayId(id), bounds, scale, is_main, name: None }
    }

    #[test]
    fn fit_within_keeps_small_and_native() {
        assert_eq!(fit_within(3024, 1964, None), (3024, 1964));
        assert_eq!(fit_within(800, 600, Some(1568)), (800, 600));
        assert_eq!(fit_within(1568, 10, Some(1568)), (1568, 10));
    }

    #[test]
    fn fit_within_scales_the_longest_side() {
        assert_eq!(fit_within(3024, 1964, Some(1512)), (1512, 982));
        assert_eq!(fit_within(1964, 3024, Some(1512)), (982, 1512));
        let (w, h) = fit_within(3024, 1964, Some(1568));
        assert_eq!(w, 1568);
        assert!((f64::from(h) - 1964.0 * 1568.0 / 3024.0).abs() <= 0.5);
    }

    #[test]
    fn fit_within_never_returns_zero() {
        assert_eq!(fit_within(10_000, 1, Some(100)), (100, 1));
        assert_eq!(fit_within(1, 10_000, Some(100)), (1, 100));
        assert_eq!(fit_within(4000, 3000, Some(0)), (1, 1));
        assert_eq!(fit_within(u32::MAX, u32::MAX, Some(7)), (7, 7));
    }

    #[test]
    fn native_pixels_rounds_fractional_scales() {
        let d = display(1, Rect::new(0.0, 0.0, 1512.0, 982.0), 2.0, true);
        assert_eq!(native_pixels(&d), (3024, 1964));
        let d = display(2, Rect::new(0.0, 0.0, 1707.0, 960.0), 1.5, false);
        assert_eq!(native_pixels(&d), (2561, 1440));
    }

    fn two_displays() -> Vec<DisplayInfo> {
        vec![
            display(1, Rect::new(0.0, 0.0, 1512.0, 982.0), 2.0, true),
            // An external display to the left and slightly above the main one.
            display(2, Rect::new(-1920.0, -100.0, 1920.0, 1080.0), 1.0, false),
        ]
    }

    #[test]
    fn region_picks_the_display_with_most_overlap() {
        let displays = two_displays();
        let (index, clip) = display_for_region(&displays, Rect::new(100.0, 100.0, 50.0, 50.0)).unwrap();
        assert_eq!((index, clip), (0, Rect::new(100.0, 100.0, 50.0, 50.0)));

        let (index, clip) = display_for_region(&displays, Rect::new(-500.0, 0.0, 100.0, 100.0)).unwrap();
        assert_eq!((index, clip), (1, Rect::new(-500.0, 0.0, 100.0, 100.0)));

        // Straddling the seam: 300pt on the external display, 100pt on the main one.
        let (index, clip) = display_for_region(&displays, Rect::new(-300.0, 10.0, 400.0, 100.0)).unwrap();
        assert_eq!((index, clip), (1, Rect::new(-300.0, 10.0, 300.0, 100.0)));
    }

    #[test]
    fn region_ties_go_to_the_main_display() {
        let mut displays = two_displays();
        displays.reverse();
        let (index, clip) = display_for_region(&displays, Rect::new(-50.0, 0.0, 100.0, 100.0)).unwrap();
        assert!(displays[index].is_main);
        assert_eq!(clip, Rect::new(0.0, 0.0, 50.0, 100.0));
    }

    #[test]
    fn region_outside_every_display_or_empty_is_none() {
        let displays = two_displays();
        assert!(display_for_region(&displays, Rect::new(5000.0, 5000.0, 10.0, 10.0)).is_none());
        assert!(display_for_region(&displays, Rect::new(10.0, 10.0, 0.0, 10.0)).is_none());
        assert!(display_for_region(&[], Rect::new(0.0, 0.0, 10.0, 10.0)).is_none());
    }

    #[test]
    fn every_display_under_a_region_is_listed_main_first() {
        let displays = two_displays();
        let parts = displays_for_region(&displays, Rect::new(-300.0, 10.0, 400.0, 100.0));
        assert_eq!(
            parts,
            vec![(0, Rect::new(0.0, 10.0, 100.0, 100.0)), (1, Rect::new(-300.0, 10.0, 300.0, 100.0))]
        );
        assert_eq!(
            displays_for_region(&displays, Rect::new(10.0, 10.0, 5.0, 5.0)),
            vec![(0, Rect::new(10.0, 10.0, 5.0, 5.0))]
        );
        assert!(displays_for_region(&displays, Rect::new(5000.0, 0.0, 5.0, 5.0)).is_empty());
        assert!(displays_for_region(&displays, Rect::new(0.0, 0.0, 0.0, 5.0)).is_empty());

        // A mirror of the main display adds nothing.
        let mut mirrored = displays.clone();
        mirrored.push(display(3, Rect::new(0.0, 0.0, 1512.0, 982.0), 1.0, false));
        assert_eq!(displays_for_region(&mirrored, Rect::new(10.0, 10.0, 5.0, 5.0)).len(), 1);
    }

    #[test]
    fn canvas_rect_places_parts_on_the_pixel_grid() {
        // Canvas for a region starting at x = -30 at 2 px per point, 80x40 px.
        let rect = canvas_rect((-30.0, 0.0), 2.0, (80, 40), Rect::new(0.0, 0.0, 10.0, 20.0));
        assert_eq!(rect, PixelRect { x: 60, y: 0, width: 20, height: 40 });
        let rect = canvas_rect((-30.0, 0.0), 2.0, (80, 40), Rect::new(-30.0, 0.0, 30.0, 20.0));
        assert_eq!(rect, PixelRect { x: 0, y: 0, width: 60, height: 40 });
        // Never empty, never outside the canvas.
        let rect = canvas_rect((0.0, 0.0), 1.0, (10, 10), Rect::new(9.9, 9.9, 500.0, 0.01));
        assert_eq!(rect, PixelRect { x: 9, y: 9, width: 1, height: 1 });
    }

    #[test]
    fn region_to_pixels_scales_and_offsets() {
        // Retina display at a negative origin.
        let bounds = Rect::new(-1512.0, 0.0, 1512.0, 982.0);
        let (px, pts) = region_to_pixels(bounds, 3024, 1964, Rect::new(-1500.0, 10.0, 100.0, 50.0)).unwrap();
        assert_eq!(px, PixelRect { x: 24, y: 20, width: 200, height: 100 });
        assert_eq!(pts, Rect::new(-1500.0, 10.0, 100.0, 50.0));
    }

    #[test]
    fn region_to_pixels_snaps_outward_and_reports_covered_points() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
        // Downscaled frame: 0.5 px per point, so odd point edges land mid-pixel.
        let (px, pts) = region_to_pixels(bounds, 50, 50, Rect::new(3.0, 3.0, 4.0, 4.0)).unwrap();
        assert_eq!(px, PixelRect { x: 1, y: 1, width: 3, height: 3 });
        assert_eq!(pts, Rect::new(2.0, 2.0, 6.0, 6.0));
        assert!(pts.contains_rect(&Rect::new(3.0, 3.0, 4.0, 4.0)));
    }

    #[test]
    fn region_to_pixels_clips_and_keeps_at_least_one_pixel() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
        let (px, pts) = region_to_pixels(bounds, 200, 200, Rect::new(90.0, -20.0, 50.0, 30.0)).unwrap();
        assert_eq!(px, PixelRect { x: 180, y: 0, width: 20, height: 20 });
        assert_eq!(pts, Rect::new(90.0, 0.0, 10.0, 10.0));

        let (px, _) = region_to_pixels(bounds, 10, 10, Rect::new(99.9, 99.9, 0.05, 0.05)).unwrap();
        assert_eq!(px, PixelRect { x: 9, y: 9, width: 1, height: 1 });

        assert!(region_to_pixels(bounds, 200, 200, Rect::new(100.0, 0.0, 10.0, 10.0)).is_none());
        assert!(region_to_pixels(bounds, 0, 200, Rect::new(0.0, 0.0, 10.0, 10.0)).is_none());
    }

    #[test]
    fn region_to_pixels_absorbs_float_noise() {
        // 0.1 + 0.2 style noise must not spill into a neighbouring pixel.
        let bounds = Rect::new(0.0, 0.0, 1512.0, 982.0);
        let region = Rect::new(0.1 + 0.2 - 0.3 + 10.0, 10.0, 20.0, 20.0);
        let (px, _) = region_to_pixels(bounds, 3024, 1964, region).unwrap();
        assert_eq!(px, PixelRect { x: 20, y: 20, width: 40, height: 40 });
    }
}
