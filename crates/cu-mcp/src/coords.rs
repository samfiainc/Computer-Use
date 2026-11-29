//! Mapping between screenshot pixels (what the model sees) and global logical points (what the
//! backend speaks).
//!
//! Every screenshot the server returns records a [`Mapping`]: the region of the point space it
//! covers and its pixel size after downscaling. A pixel coordinate `(px, py)` in that image maps
//! to the global point
//!
//! ```text
//! x = bounds.x + px * bounds.width  / width
//! y = bounds.y + py * bounds.height / height
//! ```
//!
//! Coordinates the model passes are interpreted against the **most recent** screenshot unless the
//! call names an explicit `screenshot_id` (the last [`MappingStore::CAPACITY`] are kept). Before
//! any screenshot, the mapping is the one a default full-display screenshot would produce, so a
//! model told the screen size up front (e.g. the `computer` tool) is consistent from the start.

use std::collections::VecDeque;

use cu_core::{Point, Rect};

/// How one screenshot's pixels relate to global points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mapping {
    /// Screenshot id; 0 for the implicit default mapping.
    pub id: u64,
    /// Region of global points the image covers.
    pub bounds: Rect,
    /// Image size in pixels.
    pub width: u32,
    pub height: u32,
}

impl Mapping {
    /// The identity mapping (pixels are points), used in [`crate::CoordinateSpace::Points`] mode.
    pub const IDENTITY: Mapping = Mapping {
        id: 0,
        bounds: Rect::new(0.0, 0.0, 1_000_000.0, 1_000_000.0),
        width: 1_000_000,
        height: 1_000_000,
    };

    /// Points per pixel horizontally.
    #[inline]
    pub fn sx(&self) -> f64 {
        self.bounds.width / f64::from(self.width.max(1))
    }

    /// Points per pixel vertically.
    #[inline]
    pub fn sy(&self) -> f64 {
        self.bounds.height / f64::from(self.height.max(1))
    }

    #[inline]
    pub fn to_point(&self, px: f64, py: f64) -> Point {
        Point::new(self.bounds.x + px * self.sx(), self.bounds.y + py * self.sy())
    }

    #[inline]
    pub fn to_pixel(&self, p: Point) -> (f64, f64) {
        ((p.x - self.bounds.x) / self.sx(), (p.y - self.bounds.y) / self.sy())
    }

    /// A point-space rectangle in this mapping's pixels.
    pub fn rect_to_pixels(&self, r: &Rect) -> Rect {
        let (x, y) = self.to_pixel(r.origin());
        Rect::new(x, y, r.width / self.sx(), r.height / self.sy())
    }

    /// A pixel-space rectangle in global points.
    pub fn rect_to_points(&self, r: &Rect) -> Rect {
        let p = self.to_point(r.x, r.y);
        Rect::new(p.x, p.y, r.width * self.sx(), r.height * self.sy())
    }

    pub fn is_identity(&self) -> bool {
        self.sx() == 1.0 && self.sy() == 1.0 && self.bounds.x == 0.0 && self.bounds.y == 0.0
    }
}

/// The recent screenshot mappings.
#[derive(Debug, Default)]
pub struct MappingStore {
    recent: VecDeque<Mapping>,
    next_id: u64,
}

impl MappingStore {
    pub const CAPACITY: usize = 16;

    /// Record a new screenshot and return its mapping (with a fresh id).
    pub fn push(&mut self, bounds: Rect, width: u32, height: u32) -> Mapping {
        self.next_id += 1;
        let m = Mapping { id: self.next_id, bounds, width, height };
        if self.recent.len() == Self::CAPACITY {
            self.recent.pop_front();
        }
        self.recent.push_back(m);
        m
    }

    pub fn latest(&self) -> Option<Mapping> {
        self.recent.back().copied()
    }

    pub fn get(&self, id: u64) -> Option<Mapping> {
        self.recent.iter().rev().find(|m| m.id == id).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_downscaled_screenshots() {
        // A 2560x1600 px Retina capture of a 1280x800 pt display, downscaled to 1024x640.
        let m = Mapping { id: 1, bounds: Rect::new(0.0, 0.0, 1280.0, 800.0), width: 1024, height: 640 };
        assert_eq!(m.to_point(512.0, 320.0), Point::new(640.0, 400.0));
        assert_eq!(m.to_pixel(Point::new(1280.0, 800.0)), (1024.0, 640.0));
        // A window capture offset on a secondary display left of the main one.
        let w = Mapping { id: 2, bounds: Rect::new(-1000.0, 100.0, 500.0, 250.0), width: 1000, height: 500 };
        assert_eq!(w.to_point(10.0, 20.0), Point::new(-995.0, 110.0));
        assert_eq!(
            w.rect_to_pixels(&Rect::new(-990.0, 110.0, 50.0, 25.0)),
            Rect::new(20.0, 20.0, 100.0, 50.0)
        );
        assert_eq!(
            w.rect_to_points(&Rect::new(20.0, 20.0, 100.0, 50.0)),
            Rect::new(-990.0, 110.0, 50.0, 25.0)
        );
        assert!(Mapping::IDENTITY.is_identity());
        assert_eq!(Mapping::IDENTITY.to_point(3.0, 4.0), Point::new(3.0, 4.0));
    }

    #[test]
    fn store_keeps_recent() {
        let mut s = MappingStore::default();
        assert!(s.latest().is_none());
        for _ in 0..20 {
            s.push(Rect::new(0.0, 0.0, 10.0, 10.0), 10, 10);
        }
        assert_eq!(s.latest().unwrap().id, 20);
        assert!(s.get(4).is_none());
        assert_eq!(s.get(5).unwrap().id, 5);
    }
}
