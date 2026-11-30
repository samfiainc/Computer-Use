//! Physical pixels ↔ global logical points on Windows, as every Windows crate of the toolkit
//! defines them:
//!
//! * a monitor with physical rectangle (x, y, w, h) in virtual-screen pixels and scale
//!   s = dpi / 96 covers the logical rectangle (x / s, y / s, w / s, h / s);
//! * a physical point maps through the monitor containing it (else the nearest), divided by its
//!   scale (and a logical point back through the monitor whose logical rectangle contains it,
//!   multiplied by its scale; capture never needs that direction).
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

/// The display id for a GDI device name: the number in `\\.\DISPLAYn`, which stays put while
/// other monitors come and go; otherwise a hash of the name with the top bit set.
pub(crate) fn display_id(device: &str) -> u32 {
    let digits = device.len() - device.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    match device[device.len() - digits..].parse::<u32>() {
        Ok(n) if n < 0x8000_0000 => n,
        _ => {
            // FNV-1a.
            let hash =
                device.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
            hash | 0x8000_0000
        }
    }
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
    fn points_pick_their_monitor_or_the_nearest() {
        let d = desk();
        assert_eq!(monitor_at_physical(&d, 1500.0, 300.0).unwrap().scale, 1.5);
        assert_eq!(monitor_at_physical(&d, 4000.0, 10.0).unwrap().scale, 1.0);
        assert_eq!(monitor_at_physical(&d, -30.0, 60.0).unwrap().scale, 1.5, "off every monitor: nearest");
        assert_eq!(monitor_at_physical(&d, 6000.0, 60.0).unwrap().scale, 1.0);
        assert!(monitor_at_physical(&[], 5.0, 6.0).is_none());
    }

    #[test]
    fn display_ids_come_from_device_names() {
        assert_eq!(display_id(r"\\.\DISPLAY1"), 1);
        assert_eq!(display_id(r"\\.\DISPLAY12"), 12);
        let odd = display_id("WinDisc");
        assert!(odd >= 0x8000_0000);
        assert_eq!(odd, display_id("WinDisc"));
        assert_ne!(odd, display_id("Other"));
        assert!(display_id(r"\\.\DISPLAY99999999999") >= 0x8000_0000);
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
