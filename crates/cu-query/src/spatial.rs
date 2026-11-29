//! Anchor sets for the spatial pseudo-classes, organised so that testing one element costs
//! about O(1) instead of O(anchors): `row:below(row)` over 50,000 rows must not do 2.5e9 frame
//! comparisons.
//!
//! Small sets are scanned linearly. Larger ones are bucketed on a grid:
//!
//! * directional queries (`:below` and friends) bucket anchors by columns (or rows) of the axis
//!   the frames must overlap on, each bucket sorted by the edge the query compares, so a lookup
//!   stops at the first anchor past the threshold;
//! * `:near` buckets anchors by grid cells about the size of the distance and checks only the
//!   cells around the element.
//!
//! Anchors too large for the grid (windows, full-height containers) sit in a separate list
//! that every lookup scans; there are few of them in real trees.

use cu_core::{Element, Rect};

use crate::index::FxMap;
use crate::program::{AnchorQuery, Direction};

/// Slack, in points, allowed when deciding that one frame lies wholly on one side of another.
pub(crate) const EDGE_TOLERANCE: f64 = 1.0;

/// Sets at most this large are scanned linearly.
const LINEAR: usize = 48;
/// An anchor spanning more grid buckets than this goes in the wide list.
const MAX_SPAN: i64 = 64;
/// Bucket width for directional queries, in points.
const COLUMN: f64 = 64.0;

/// The anchors of one spatial pseudo-class, resolved for one evaluation.
pub(crate) struct Anchors<'t> {
    items: Vec<(&'t Element, Rect)>,
    query: AnchorQuery,
    grid: Option<Grid>,
}

struct Grid {
    /// Cell size.
    size: f64,
    /// Anchor indices per bucket (a column / row for directions, a cell for `:near`). For
    /// directions each list is sorted by [`key`].
    buckets: FxMap<(i64, i64), Vec<u32>>,
    /// Anchors spanning too many buckets, sorted like a bucket.
    wide: Vec<u32>,
    /// Every anchor, sorted like a bucket, for elements too large to look up by bucket.
    all: Vec<u32>,
}

/// The distance between the closest edges of two rectangles (0 when they touch or overlap).
pub(crate) fn gap(a: &Rect, b: &Rect) -> f64 {
    let dx = (b.x - a.right()).max(a.x - b.right()).max(0.0);
    let dy = (b.y - a.bottom()).max(a.y - b.bottom()).max(0.0);
    dx.hypot(dy)
}

/// Whether `frame` lies in direction `dir` from `anchor` *and* lines up with it: something
/// "below" the anchor must share some horizontal extent with it, something "right of" it some
/// vertical extent.
pub(crate) fn is_direction(frame: &Rect, anchor: &Rect, dir: Direction) -> bool {
    let overlap_x = frame.x < anchor.right() && anchor.x < frame.right();
    let overlap_y = frame.y < anchor.bottom() && anchor.y < frame.bottom();
    match dir {
        Direction::Below => overlap_x && frame.y >= anchor.bottom() - EDGE_TOLERANCE,
        Direction::Above => overlap_x && frame.bottom() <= anchor.y + EDGE_TOLERANCE,
        Direction::RightOf => overlap_y && frame.x >= anchor.right() - EDGE_TOLERANCE,
        Direction::LeftOf => overlap_y && frame.right() <= anchor.x + EDGE_TOLERANCE,
    }
}

/// The interval on the axis a directional query requires overlap on.
fn cross(r: &Rect, dir: Direction) -> (f64, f64) {
    match dir {
        Direction::Below | Direction::Above => (r.x, r.right()),
        Direction::LeftOf | Direction::RightOf => (r.y, r.bottom()),
    }
}

/// An anchor can satisfy a directional query for `frame` only if `key(anchor) <= threshold(frame)`.
fn key(a: &Rect, dir: Direction) -> f64 {
    match dir {
        Direction::Below => a.bottom(),
        Direction::Above => -a.y,
        Direction::RightOf => a.right(),
        Direction::LeftOf => -a.x,
    }
}

fn threshold(f: &Rect, dir: Direction) -> f64 {
    match dir {
        Direction::Below => f.y + EDGE_TOLERANCE,
        Direction::Above => EDGE_TOLERANCE - f.bottom(),
        Direction::RightOf => f.x + EDGE_TOLERANCE,
        Direction::LeftOf => EDGE_TOLERANCE - f.right(),
    }
}

/// The bucket a coordinate falls in. Saturates for huge and non-finite values (NaN lands in
/// bucket 0; comparisons involving NaN are false anyway).
fn bucket(v: f64, size: f64) -> i64 {
    (v / size).floor().clamp(-1e15, 1e15) as i64
}

impl<'t> Anchors<'t> {
    pub(crate) fn new(items: Vec<(&'t Element, Rect)>, query: AnchorQuery) -> Self {
        let grid = (items.len() > LINEAR).then(|| match query {
            AnchorQuery::Direction(dir) => Grid::directional(&items, dir),
            AnchorQuery::Near(d) => Grid::near(&items, d),
        });
        Self { items, query, grid }
    }

    /// Whether some anchor other than `el` itself stands in this set's relation to `frame`.
    pub(crate) fn test(&self, el: &Element, frame: &Rect) -> bool {
        let ok = |i: u32| {
            let (a, r) = &self.items[i as usize];
            !std::ptr::eq(*a, el)
                && match self.query {
                    AnchorQuery::Near(d) => gap(frame, r) <= d,
                    AnchorQuery::Direction(dir) => is_direction(frame, r, dir),
                }
        };
        let Some(grid) = &self.grid else {
            return (0..self.items.len() as u32).any(ok);
        };
        match self.query {
            AnchorQuery::Direction(dir) => {
                // Lists are sorted by key: stop at the first anchor past the threshold. The slack
                // keeps rounding from cutting off an anchor the exact test would accept.
                let limit = threshold(frame, dir);
                let limit = limit + limit.abs() * 1e-9 + 1e-9;
                let scan = |list: &[u32]| {
                    list.iter().take_while(|&&i| key(&self.items[i as usize].1, dir) <= limit).any(|&i| ok(i))
                };
                if scan(&grid.wide) {
                    return true;
                }
                let (lo, hi) = cross(frame, dir);
                let (lo, hi) = (bucket(lo, grid.size), bucket(hi, grid.size));
                if hi.saturating_sub(lo) > MAX_SPAN {
                    return scan(&grid.all);
                }
                (lo..=hi).any(|b| grid.buckets.get(&(b, 0)).is_some_and(|list| scan(list)))
            }
            AnchorQuery::Near(d) => {
                if grid.wide.iter().any(|&i| ok(i)) {
                    return true;
                }
                let pad = d + d.abs() * 1e-9 + 1e-9;
                let (x0, x1) = (bucket(frame.x - pad, grid.size), bucket(frame.right() + pad, grid.size));
                let (y0, y1) = (bucket(frame.y - pad, grid.size), bucket(frame.bottom() + pad, grid.size));
                if x1.saturating_sub(x0).saturating_mul(y1.saturating_sub(y0)) > MAX_SPAN * MAX_SPAN {
                    return grid.all.iter().any(|&i| ok(i));
                }
                (y0..=y1).any(|y| {
                    (x0..=x1).any(|x| grid.buckets.get(&(x, y)).is_some_and(|l| l.iter().any(|&i| ok(i))))
                })
            }
        }
    }
}

impl Grid {
    fn directional(items: &[(&Element, Rect)], dir: Direction) -> Grid {
        let mut grid = Grid { size: COLUMN, buckets: FxMap::default(), wide: Vec::new(), all: Vec::new() };
        for (i, (_, r)) in items.iter().enumerate() {
            let (lo, hi) = cross(r, dir);
            let (lo, hi) = (bucket(lo, grid.size), bucket(hi, grid.size));
            if hi.saturating_sub(lo) > MAX_SPAN {
                grid.wide.push(i as u32);
            } else {
                for b in lo..=hi {
                    grid.buckets.entry((b, 0)).or_default().push(i as u32);
                }
            }
        }
        grid.all = (0..items.len() as u32).collect();
        let by_key =
            |a: &u32, b: &u32| key(&items[*a as usize].1, dir).total_cmp(&key(&items[*b as usize].1, dir));
        grid.wide.sort_by(by_key);
        grid.all.sort_by(by_key);
        for list in grid.buckets.values_mut() {
            list.sort_by(by_key);
        }
        grid
    }

    fn near(items: &[(&Element, Rect)], distance: f64) -> Grid {
        let size = if distance.is_finite() { (2.0 * distance).max(32.0) } else { f64::MAX };
        let mut grid = Grid { size, buckets: FxMap::default(), wide: Vec::new(), all: Vec::new() };
        for (i, (_, r)) in items.iter().enumerate() {
            let (x0, x1) = (bucket(r.x, size), bucket(r.right(), size));
            let (y0, y1) = (bucket(r.y, size), bucket(r.bottom(), size));
            if x1.saturating_sub(x0) > MAX_SPAN || y1.saturating_sub(y0) > MAX_SPAN {
                grid.wide.push(i as u32);
                continue;
            }
            for y in y0..=y1 {
                for x in x0..=x1 {
                    grid.buckets.entry((x, y)).or_default().push(i as u32);
                }
            }
        }
        grid.all = (0..items.len() as u32).collect();
        grid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect::new(x, y, w, h)
    }

    /// The grid answers exactly what a linear scan answers.
    #[test]
    fn grid_agrees_with_linear_scan() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let els: Vec<Element> = (0..400).map(|_| Element::new("AXRow")).collect();
        let frames: Vec<Rect> = (0..400)
            .map(|i| {
                let big = i % 37 == 0;
                let (w, h) = if big {
                    (5000.0, 3000.0)
                } else {
                    (1.0 + (next() % 120) as f64, 1.0 + (next() % 40) as f64)
                };
                rect((next() % 2000) as f64 - 300.0, (next() % 1500) as f64 - 200.0, w, h)
            })
            .collect();
        let items: Vec<(&Element, Rect)> = els.iter().zip(frames.iter().copied()).take(300).collect();
        let queries = [
            AnchorQuery::Near(0.0),
            AnchorQuery::Near(15.0),
            AnchorQuery::Near(400.0),
            AnchorQuery::Near(f64::INFINITY),
            AnchorQuery::Direction(Direction::Below),
            AnchorQuery::Direction(Direction::Above),
            AnchorQuery::Direction(Direction::LeftOf),
            AnchorQuery::Direction(Direction::RightOf),
        ];
        for query in queries {
            let fast = Anchors::new(items.clone(), query);
            assert!(fast.grid.is_some());
            let slow = Anchors { items: items.clone(), query, grid: None };
            for (el, frame) in els.iter().zip(&frames) {
                assert_eq!(fast.test(el, frame), slow.test(el, frame), "{query:?} {frame:?}");
            }
        }
    }

    #[test]
    fn hostile_coordinates_do_not_panic() {
        let els: Vec<Element> = (0..100).map(|_| Element::new("AXRow")).collect();
        let weird = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300, f64::MAX, 0.0];
        let items: Vec<(&Element, Rect)> = els
            .iter()
            .enumerate()
            .map(|(i, e)| {
                (e, rect(weird[i % 7], weird[(i / 7) % 7], 1.0 + weird[(i / 3) % 7].abs().min(1e9), 5.0))
            })
            .collect();
        for query in [
            AnchorQuery::Near(10.0),
            AnchorQuery::Direction(Direction::Below),
            AnchorQuery::Direction(Direction::LeftOf),
        ] {
            let anchors = Anchors::new(items.clone(), query);
            for (el, r) in &items {
                let _ = anchors.test(el, r);
            }
        }
    }
}
