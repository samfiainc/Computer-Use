//! Physical pixels ↔ global logical points on Windows, as every Windows crate of the toolkit
//! defines them:
//!
//! * a monitor with physical rectangle (x, y, w, h) in virtual-screen pixels and scale
//!   s = dpi / 96 covers the logical rectangle (x / s, y / s, w / s, h / s);
//! * a physical point maps through the monitor containing it (else the nearest), divided by its
//!   scale; a logical point maps back through the monitor whose logical rectangle contains it
//!   (else the nearest), multiplied by its scale.
//!
//! Platform-free so it is unit-tested everywhere.

use cu_core::{Point, Rect};

/// One monitor's placement in physical virtual-screen pixels and its scale factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MonitorGeom {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// dpi / 96; never zero.
    pub scale: f64,
}

impl MonitorGeom {
    /// The monitor's rectangle in global logical points.
    pub fn logical(&self) -> Rect {
        let s = self.scale;
        Rect::new(
            f64::from(self.x) / s,
            f64::from(self.y) / s,
            f64::from(self.width) / s,
            f64::from(self.height) / s,
        )
    }

    fn physical(&self) -> Rect {
        Rect::new(f64::from(self.x), f64::from(self.y), f64::from(self.width), f64::from(self.height))
    }
}

/// Squared distance from `p` to the nearest point of `r` (zero inside).
fn distance_sq(r: &Rect, p: Point) -> f64 {
    let dx = (r.x - p.x).max(0.0).max(p.x - r.right());
    let dy = (r.y - p.y).max(0.0).max(p.y - r.bottom());
    dx * dx + dy * dy
}

/// The monitor whose rectangle (as `rect_of` gives it) contains `p`, else the nearest one.
fn pick(monitors: &[MonitorGeom], p: Point, rect_of: impl Fn(&MonitorGeom) -> Rect) -> Option<&MonitorGeom> {
    monitors.iter().find(|m| rect_of(m).contains(p)).or_else(|| {
        monitors.iter().min_by(|a, b| distance_sq(&rect_of(a), p).total_cmp(&distance_sq(&rect_of(b), p)))
    })
}

/// The monitor a physical point belongs to.
pub(crate) fn monitor_at_physical(monitors: &[MonitorGeom], x: f64, y: f64) -> Option<&MonitorGeom> {
    pick(monitors, Point::new(x, y), MonitorGeom::physical)
}

/// The monitor a logical point belongs to.
pub(crate) fn monitor_at_logical(monitors: &[MonitorGeom], p: Point) -> Option<&MonitorGeom> {
    pick(monitors, p, MonitorGeom::logical)
}

/// A physical point in global logical points (unchanged when there are no monitors).
pub(crate) fn physical_to_logical(monitors: &[MonitorGeom], x: f64, y: f64) -> Point {
    let s = monitor_at_physical(monitors, x, y).map_or(1.0, |m| m.scale);
    Point::new(x / s, y / s)
}

/// A logical point in physical virtual-screen pixels (unchanged when there are no monitors).
pub(crate) fn logical_to_physical(monitors: &[MonitorGeom], p: Point) -> (f64, f64) {
    let s = monitor_at_logical(monitors, p).map_or(1.0, |m| m.scale);
    (p.x * s, p.y * s)
}

/// A physical rectangle (left, top, right, bottom) in global logical points: its top-left corner
/// maps like a point, and its size is divided by the same monitor's scale.
pub(crate) fn physical_rect_to_logical(
    monitors: &[MonitorGeom],
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> Rect {
    let (l, t) = (f64::from(left), f64::from(top));
    let s = monitor_at_physical(monitors, l, t).map_or(1.0, |m| m.scale);
    let (w, h) = ((f64::from(right) - l).max(0.0), (f64::from(bottom) - t).max(0.0));
    Rect::new(l / s, t / s, w / s, h / s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4K primary at 150 % and a 1080p monitor at 100 % to its right.
    fn desk() -> Vec<MonitorGeom> {
        vec![
            MonitorGeom { x: 0, y: 0, width: 3840, height: 2160, scale: 1.5 },
            MonitorGeom { x: 3840, y: 0, width: 1920, height: 1080, scale: 1.0 },
        ]
    }

    #[test]
    fn monitors_map_to_logical_rectangles() {
        let d = desk();
        assert_eq!(d[0].logical(), Rect::new(0.0, 0.0, 2560.0, 1440.0));
        assert_eq!(d[1].logical(), Rect::new(3840.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn points_map_through_their_monitor() {
        let d = desk();
        assert_eq!(physical_to_logical(&d, 1500.0, 300.0), Point::new(1000.0, 200.0));
        assert_eq!(physical_to_logical(&d, 4000.0, 10.0), Point::new(4000.0, 10.0));
        // Off every monitor: the nearest one's scale.
        assert_eq!(physical_to_logical(&d, -30.0, 60.0), Point::new(-20.0, 40.0));
        assert_eq!(logical_to_physical(&d, Point::new(1000.0, 200.0)), (1500.0, 300.0));
        assert_eq!(logical_to_physical(&d, Point::new(4000.0, 10.0)), (4000.0, 10.0));
        // Round trip inside a monitor.
        let p = physical_to_logical(&d, 3000.0, 2000.0);
        assert_eq!(logical_to_physical(&d, p), (3000.0, 2000.0));
        // No monitors: identity.
        assert_eq!(physical_to_logical(&[], 5.0, 6.0), Point::new(5.0, 6.0));
        assert_eq!(monitor_at_logical(&d, Point::new(3500.0, 500.0)).unwrap().scale, 1.0);
    }

    #[test]
    fn rects_use_their_top_left_monitor() {
        let d = desk();
        assert_eq!(
            physical_rect_to_logical(&d, 150, 300, 1650, 1200),
            Rect::new(100.0, 200.0, 1000.0, 600.0)
        );
        assert_eq!(physical_rect_to_logical(&d, 4000, 0, 4100, 50), Rect::new(4000.0, 0.0, 100.0, 50.0));
        assert_eq!(physical_rect_to_logical(&d, 10, 10, 0, 0).width, 0.0);
    }
}
