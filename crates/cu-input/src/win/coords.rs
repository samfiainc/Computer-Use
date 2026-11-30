//! Global logical points ↔ Windows physical pixels ↔ `SendInput` absolute coordinates.
//!
//! The toolkit-wide rule (every Windows crate implements exactly this): for a monitor with
//! physical rect `(x, y, w, h)` in virtual-screen pixels and scale `s = dpi / 96`, its logical
//! rect is `(x/s, y/s, w/s, h/s)`. Physical → logical: find the monitor containing the physical
//! point (else the nearest one) and divide by its scale. Logical → physical: find the monitor
//! whose logical rect contains the point (else the nearest one) and multiply. The origin is the
//! top-left of the primary monitor (Windows' own virtual-screen origin), y down.
//!
//! `SendInput` with `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` takes coordinates
//! normalised to `0..=65535` across the whole virtual screen; [`normalize_axis`] aims at the
//! centre of the target pixel so the result is exact whichever rounding Windows applies.

use cu_core::{Point, Rect};

/// A rectangle in physical virtual-screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PhysRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    /// From `RECT`-style edges.
    pub const fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { x: left, y: top, width: right - left, height: bottom - top }
    }

    /// Half-open containment.
    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    fn distance_sq(&self, x: f64, y: f64) -> f64 {
        let r = self.x as f64 + self.width.max(1) as f64 - 1.0;
        let b = self.y as f64 + self.height.max(1) as f64 - 1.0;
        let dx = if x < self.x as f64 { self.x as f64 - x } else { (x - r).max(0.0) };
        let dy = if y < self.y as f64 { self.y as f64 - y } else { (y - b).max(0.0) };
        dx * dx + dy * dy
    }

    fn clamp(&self, x: i32, y: i32) -> (i32, i32) {
        (x.clamp(self.x, self.x + self.width.max(1) - 1), y.clamp(self.y, self.y + self.height.max(1) - 1))
    }
}

/// One monitor: its physical rect and its scale (`effective DPI / 96`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    pub physical: PhysRect,
    pub scale: f64,
}

impl Monitor {
    pub fn new(physical: PhysRect, dpi: u32) -> Self {
        Self { physical, scale: if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 } }
    }

    /// The monitor's rect in global logical points.
    pub fn logical(&self) -> Rect {
        let s = self.scale;
        Rect::new(
            f64::from(self.physical.x) / s,
            f64::from(self.physical.y) / s,
            f64::from(self.physical.width) / s,
            f64::from(self.physical.height) / s,
        )
    }
}

/// The monitors plus the virtual-screen rect: everything needed to convert coordinates.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScreenMap {
    monitors: Vec<Monitor>,
    virtual_screen: PhysRect,
}

impl ScreenMap {
    /// `virtual_screen` is `SM_XVIRTUALSCREEN`.. as a rect; when empty it is derived from the
    /// monitors.
    pub fn new(monitors: Vec<Monitor>, virtual_screen: PhysRect) -> Self {
        let virtual_screen = if virtual_screen.width > 0 && virtual_screen.height > 0 {
            virtual_screen
        } else {
            let mut it = monitors.iter().map(|m| m.physical);
            match it.next() {
                Some(first) => it.fold(first, |a, b| {
                    let l = a.x.min(b.x);
                    let t = a.y.min(b.y);
                    let r = (a.x + a.width).max(b.x + b.width);
                    let bt = (a.y + a.height).max(b.y + b.height);
                    PhysRect::from_edges(l, t, r, bt)
                }),
                None => PhysRect::default(),
            }
        };
        Self { monitors, virtual_screen }
    }

    /// One monitor at the origin with the given size and DPI (tests, fallbacks).
    pub fn single(width: i32, height: i32, dpi: u32) -> Self {
        let r = PhysRect::new(0, 0, width, height);
        Self::new(vec![Monitor::new(r, dpi)], r)
    }

    pub fn monitors(&self) -> &[Monitor] {
        &self.monitors
    }

    pub fn virtual_screen(&self) -> PhysRect {
        self.virtual_screen
    }

    fn for_logical(&self, p: Point) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.logical().contains(p)).or_else(|| {
            self.monitors.iter().min_by(|a, b| {
                let da = logical_distance_sq(&a.logical(), p);
                let db = logical_distance_sq(&b.logical(), p);
                da.total_cmp(&db)
            })
        })
    }

    fn for_physical(&self, x: i32, y: i32) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.physical.contains(x, y)).or_else(|| {
            self.monitors.iter().min_by(|a, b| {
                a.physical
                    .distance_sq(f64::from(x), f64::from(y))
                    .total_cmp(&b.physical.distance_sq(f64::from(x), f64::from(y)))
            })
        })
    }

    /// The scale of the monitor a logical point belongs to (1.0 with no monitors).
    pub fn scale_at(&self, p: Point) -> f64 {
        self.for_logical(p).map_or(1.0, |m| m.scale)
    }

    /// The physical pixel holding logical point `p`, clamped onto its monitor (a point beyond
    /// every monitor lands on the nearest edge, as the cursor would).
    pub fn to_physical(&self, p: Point) -> (i32, i32) {
        match self.for_logical(p) {
            Some(m) => {
                // A hair of slack so values like 0.1 * 30 land on the pixel they name.
                let x = (p.x * m.scale + 1e-9).floor();
                let y = (p.y * m.scale + 1e-9).floor();
                m.physical.clamp(saturate(x), saturate(y))
            }
            None => (saturate(p.x.floor()), saturate(p.y.floor())),
        }
    }

    /// The logical point of physical pixel `(x, y)` (its top-left corner).
    pub fn to_logical(&self, x: i32, y: i32) -> Point {
        let s = self.for_physical(x, y).map_or(1.0, |m| m.scale);
        Point::new(f64::from(x) / s, f64::from(y) / s)
    }

    /// A logical rect converted corner by corner (both corners use the monitor of the
    /// top-left one, so a rect spanning monitors keeps its shape).
    pub fn rect_to_physical(&self, r: Rect) -> PhysRect {
        let s = self.scale_at(r.origin());
        let x = (r.x * s).round() as i32;
        let y = (r.y * s).round() as i32;
        PhysRect::new(x, y, (r.width * s).round() as i32, (r.height * s).round() as i32)
    }

    /// `SendInput` absolute coordinates (`MOUSEEVENTF_VIRTUALDESK`) for a physical pixel.
    pub fn normalize(&self, x: i32, y: i32) -> (i32, i32) {
        let v = self.virtual_screen;
        (normalize_axis(x, v.x, v.width), normalize_axis(y, v.y, v.height))
    }

    /// Logical point straight to `SendInput` absolute coordinates.
    pub fn logical_to_absolute(&self, p: Point) -> (i32, i32) {
        let (x, y) = self.to_physical(p);
        self.normalize(x, y)
    }
}

fn logical_distance_sq(r: &Rect, p: Point) -> f64 {
    let dx = if p.x < r.x { r.x - p.x } else { (p.x - r.right()).max(0.0) };
    let dy = if p.y < r.y { r.y - p.y } else { (p.y - r.bottom()).max(0.0) };
    dx * dx + dy * dy
}

fn saturate(v: f64) -> i32 {
    v.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Normalise pixel `p` on an axis starting at `origin` with `size` pixels to `0..=65535`,
/// aiming at the pixel's centre: `floor((p - origin + 0.5) * 65536 / size)`. Windows maps the
/// value back with either `n * size / 65536` (floored) or `n * (size - 1) / 65535` (rounded)
/// depending on the code path; the pixel centre lands on `p` under both for any size below
/// 32768.
pub fn normalize_axis(p: i32, origin: i32, size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    let rel = i64::from(p) - i64::from(origin);
    let rel = rel.clamp(0, i64::from(size) - 1);
    let n = ((2 * rel + 1) * 65536) / (2 * i64::from(size));
    n.clamp(0, 65535) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two monitors: a 4K primary at 150 % and a 1080p one at 100 % to its left, offset down.
    fn two() -> ScreenMap {
        ScreenMap::new(
            vec![
                Monitor::new(PhysRect::new(0, 0, 3840, 2160), 144),
                Monitor::new(PhysRect::new(-1920, 300, 1920, 1080), 96),
            ],
            PhysRect::default(),
        )
    }

    #[test]
    fn virtual_screen_is_derived_from_monitors() {
        assert_eq!(two().virtual_screen(), PhysRect::from_edges(-1920, 0, 3840, 2160));
        assert_eq!(ScreenMap::single(800, 600, 96).virtual_screen(), PhysRect::new(0, 0, 800, 600));
    }

    #[test]
    fn logical_rects_follow_the_rule() {
        let m = two();
        assert_eq!(m.monitors()[0].logical(), Rect::new(0.0, 0.0, 2560.0, 1440.0));
        assert_eq!(m.monitors()[1].logical(), Rect::new(-1920.0, 300.0, 1920.0, 1080.0));
    }

    #[test]
    fn round_trips_on_each_monitor() {
        let m = two();
        assert_eq!(m.to_physical(Point::new(100.0, 200.0)), (150, 300));
        assert_eq!(m.to_logical(150, 300), Point::new(100.0, 200.0));
        assert_eq!(m.to_physical(Point::new(-10.0, 400.0)), (-10, 400));
        assert_eq!(m.to_logical(-10, 400), Point::new(-10.0, 400.0));
        assert_eq!(m.scale_at(Point::new(5.0, 5.0)), 1.5);
        assert_eq!(m.scale_at(Point::new(-5.0, 500.0)), 1.0);
        // Fractional points land in the pixel that holds them.
        assert_eq!(m.to_physical(Point::new(100.5, 0.4)), (150, 0));
        assert_eq!(m.to_physical(Point::new(0.1 * 30.0, 0.0)), (4, 0));
    }

    #[test]
    fn points_off_every_monitor_snap_to_the_nearest() {
        let m = two();
        // Just above the left monitor (its logical rect starts at y=300): snapped onto it.
        assert_eq!(m.to_physical(Point::new(-100.0, 250.0)), (-100, 300));
        // Nearer the primary: snapped onto the primary's left column.
        assert_eq!(m.to_physical(Point::new(-100.0, 0.0)), (0, 0));
        // Far right of the primary: clamped to its last column.
        assert_eq!(m.to_physical(Point::new(99999.0, 10.0)), (3839, 15));
        // A physical point in the gap just below the left monitor maps through it.
        assert_eq!(m.to_logical(-100, 1400), Point::new(-100.0, 1400.0));
    }

    #[test]
    fn normalisation_hits_the_intended_pixel_under_both_roundings() {
        for size in [1, 2, 3, 800, 1366, 1920, 3840, 5760, 7680, 16384] {
            for p in (0..size).step_by((size as usize / 97).max(1)).chain([size - 1]) {
                let n = normalize_axis(p, 0, size);
                assert!((0..=65535).contains(&n));
                let floored = (i64::from(n) * i64::from(size)) >> 16;
                assert_eq!(floored, i64::from(p), "floor model, size {size}, pixel {p}");
                if size > 1 {
                    let rounded = (f64::from(n) * f64::from(size - 1) / 65535.0).round() as i64;
                    assert_eq!(rounded, i64::from(p), "round model, size {size}, pixel {p}");
                }
            }
        }
        assert_eq!(normalize_axis(-5, 0, 100), normalize_axis(0, 0, 100), "clamped");
        assert_eq!(normalize_axis(500, 0, 100), normalize_axis(99, 0, 100));
        assert_eq!(normalize_axis(3, 0, 0), 0);
    }

    #[test]
    fn absolute_coordinates_span_the_virtual_screen() {
        let m = two();
        let (x, y) = m.logical_to_absolute(Point::new(-1920.0, 300.0));
        assert_eq!(x, normalize_axis(-1920, -1920, 5760));
        assert_eq!(x, 5, "leftmost pixel of the virtual screen");
        assert_eq!(y, normalize_axis(300, 0, 2160));
        let (x, _) = m.logical_to_absolute(Point::new(2559.9, 0.0));
        assert_eq!(x, normalize_axis(3839, -1920, 5760));
    }

    #[test]
    fn physical_rects() {
        let m = two();
        assert_eq!(m.rect_to_physical(Rect::new(10.0, 20.0, 100.0, 50.0)), PhysRect::new(15, 30, 150, 75));
    }
}
