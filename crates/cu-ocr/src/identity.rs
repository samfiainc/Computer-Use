//! Stable identity for text regions across frames, and the diff between two frames' text.
//! Platform-free.
//!
//! Recognition returns a fresh list of lines for every frame. An agent wants to know what
//! *changed*: which line is the one it saw before, which appeared, which went away, which was
//! edited in place, which merely scrolled. [`RegionTracker`] gives every line an id that
//! survives all of that.

use std::collections::HashMap;

use cu_core::Rect;
use serde::{Deserialize, Serialize};

use crate::types::TextLine;

/// Identifies one text region for as long as it stays on screen. Never reused by a tracker.
pub type RegionId = u64;

/// A region that left the screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemovedRegion {
    pub id: RegionId,
    pub text: String,
    pub bounds: Rect,
}

/// A region whose text changed where it stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangedRegion {
    pub id: RegionId,
    pub old_text: String,
}

/// A region whose text is the same but whose box moved (scrolling, a window drag).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MovedRegion {
    pub id: RegionId,
    pub from: Rect,
}

/// What changed between two consecutive frames' text.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TextDiff {
    /// Regions that were not there before.
    pub added: Vec<RegionId>,
    pub removed: Vec<RemovedRegion>,
    /// Same place, different text.
    pub changed: Vec<ChangedRegion>,
    /// Same text, different place.
    pub moved: Vec<MovedRegion>,
    /// Regions with the same text in the same place.
    pub unchanged: usize,
}

impl TextDiff {
    /// True when nothing was added, removed, changed or moved.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty() && self.moved.is_empty()
    }
}

fn iou(a: &Rect, b: &Rect) -> f64 {
    let i = a.intersection(b).map_or(0.0, |r| r.area());
    let u = a.area() + b.area() - i;
    if u > 0.0 {
        i / u
    } else {
        0.0
    }
}

/// Assigns [`RegionId`]s to the lines of successive frames.
///
/// Matching, in order: a line with the same text on (nearly) the same box keeps its id; lines
/// whose text reappears elsewhere keep their id as *moved*, preferring the displacement most
/// lines share (so a scrolled list maps row to row); a line overlapping an unmatched previous
/// box keeps that id as *changed*; everything else is *added* or *removed*.
#[derive(Debug, Clone, Default)]
pub struct RegionTracker {
    next: RegionId,
    prev: Vec<(RegionId, String, Rect)>,
}

impl RegionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget everything; the next frame's lines are all new (ids are still never reused).
    pub fn reset(&mut self) {
        self.prev.clear();
    }

    /// The ids and boxes assigned on the last call.
    pub fn regions(&self) -> impl Iterator<Item = (RegionId, &str, Rect)> {
        self.prev.iter().map(|(id, t, r)| (*id, t.as_str(), *r))
    }

    /// Assign an id to each of `lines` (aligned with it) and report the diff against the
    /// previous call.
    pub fn assign(&mut self, lines: &[TextLine]) -> (Vec<RegionId>, TextDiff) {
        let prev = std::mem::take(&mut self.prev);
        let mut ids: Vec<Option<RegionId>> = vec![None; lines.len()];
        let mut used = vec![false; prev.len()];
        let mut diff = TextDiff::default();

        let mut by_text: HashMap<&str, Vec<usize>> = HashMap::new();
        for (j, (_, text, _)) in prev.iter().enumerate() {
            by_text.entry(text.as_str()).or_default().push(j);
        }

        // 1. Same text, same place.
        for (i, l) in lines.iter().enumerate() {
            let Some(cands) = by_text.get(l.text.as_str()) else { continue };
            let best = cands
                .iter()
                .filter(|&&j| !used[j])
                .map(|&j| (iou(&prev[j].2, &l.bounds), j))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((overlap, j)) = best {
                if overlap >= 0.8 {
                    ids[i] = Some(prev[j].0);
                    used[j] = true;
                    diff.unchanged += 1;
                }
            }
        }

        // 2. Same text, moved. Vote for the displacement shared by most candidate pairs, then
        //    match pairs with that displacement first and the rest nearest-first.
        let displacement = |i: usize, j: usize| {
            let (a, b) = (prev[j].2, lines[i].bounds);
            ((b.x - a.x).round() as i64, (b.y - a.y).round() as i64)
        };
        let mut votes: HashMap<(i64, i64), usize> = HashMap::new();
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if ids[i].is_some() {
                continue;
            }
            for &j in by_text.get(l.text.as_str()).into_iter().flatten().filter(|&&j| !used[j]) {
                pairs.push((i, j));
                *votes.entry(displacement(i, j)).or_default() += 1;
            }
        }
        let common = votes
            .iter()
            .max_by_key(|(d, n)| (**n, std::cmp::Reverse(d.0.abs() + d.1.abs())))
            .map(|(d, _)| *d);
        let cost = |&(i, j): &(usize, usize)| {
            let d = displacement(i, j);
            let off = common.map_or(0, |c| (d.0 - c.0).abs() + (d.1 - c.1).abs());
            (off, d.0.abs() + d.1.abs())
        };
        pairs.sort_by_key(cost);
        for (i, j) in pairs {
            if ids[i].is_none() && !used[j] {
                ids[i] = Some(prev[j].0);
                used[j] = true;
                diff.moved.push(MovedRegion { id: prev[j].0, from: prev[j].2 });
            }
        }

        // 3. Different text on a box that overlaps an unmatched previous one: edited in place.
        for (i, l) in lines.iter().enumerate() {
            if ids[i].is_some() {
                continue;
            }
            let best = (0..prev.len())
                .filter(|&j| !used[j])
                .map(|j| (iou(&prev[j].2, &l.bounds), j))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((overlap, j)) = best {
                // Text edits change a line's width, so overlap is judged leniently, but the
                // two boxes must be on the same row.
                let same_row = (prev[j].2.center().y - l.bounds.center().y).abs() < 0.5 * l.bounds.height;
                if overlap >= 0.3 && same_row {
                    ids[i] = Some(prev[j].0);
                    used[j] = true;
                    diff.changed.push(ChangedRegion { id: prev[j].0, old_text: prev[j].1.clone() });
                }
            }
        }

        // 4. The rest.
        let ids: Vec<RegionId> = ids
            .into_iter()
            .map(|id| {
                id.unwrap_or_else(|| {
                    self.next += 1;
                    diff.added.push(self.next);
                    self.next
                })
            })
            .collect();
        for (j, (id, text, bounds)) in prev.into_iter().enumerate() {
            if !used[j] {
                diff.removed.push(RemovedRegion { id, text, bounds });
            }
        }
        self.prev = lines.iter().zip(&ids).map(|(l, &id)| (id, l.text.clone(), l.bounds)).collect();
        (ids, diff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(t: &str, x: f64, y: f64, w: f64) -> TextLine {
        TextLine::new(t, Rect::new(x, y, w, 12.0), 1.0)
    }

    #[test]
    fn ids_survive_reordering_and_small_jitter() {
        let mut t = RegionTracker::new();
        let a = vec![
            line("File", 10.0, 5.0, 30.0),
            line("Edit", 60.0, 5.0, 30.0),
            line("Save", 10.0, 50.0, 40.0),
        ];
        let (ids, diff) = t.assign(&a);
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(diff.added, [1, 2, 3]);
        // Same content, different order, sub-point jitter in the boxes.
        let b = vec![
            line("Save", 10.3, 50.2, 40.0),
            line("File", 10.0, 5.1, 30.2),
            line("Edit", 60.0, 5.0, 30.0),
        ];
        let (ids, diff) = t.assign(&b);
        assert_eq!(ids, [3, 1, 2]);
        assert!(diff.is_empty());
        assert_eq!(diff.unchanged, 3);
        assert_eq!(t.regions().count(), 3);
    }

    #[test]
    fn edits_additions_and_removals() {
        let mut t = RegionTracker::new();
        t.assign(&[
            line("Count: 41", 10.0, 10.0, 80.0),
            line("Status: idle", 10.0, 40.0, 100.0),
            line("Old", 300.0, 10.0, 30.0),
        ]);
        let (ids, diff) = t.assign(&[
            line("Count: 42", 10.0, 10.0, 80.0),
            line("Status: running now", 10.0, 40.0, 160.0),
            line("New", 500.0, 300.0, 30.0),
        ]);
        assert_eq!(ids, [1, 2, 4]);
        assert_eq!(
            diff.changed,
            [
                ChangedRegion { id: 1, old_text: "Count: 41".into() },
                ChangedRegion { id: 2, old_text: "Status: idle".into() }
            ]
        );
        assert_eq!(diff.added, [4]);
        assert_eq!(
            diff.removed,
            [RemovedRegion { id: 3, text: "Old".into(), bounds: Rect::new(300.0, 10.0, 30.0, 12.0) }]
        );
        assert_eq!(diff.unchanged, 0);
    }

    #[test]
    fn scrolling_moves_rows_instead_of_rewriting_them() {
        let mut t = RegionTracker::new();
        let rows = ["alpha", "beta", "gamma", "delta", "beta"];
        let at = |first: usize, n: usize| -> Vec<TextLine> {
            (0..n).map(|k| line(rows[first + k], 20.0, 100.0 + 20.0 * k as f64, 60.0)).collect()
        };
        let (ids, _) = t.assign(&at(0, 4)); // alpha beta gamma delta
        assert_eq!(ids, [1, 2, 3, 4]);
        // Scroll up by one row: beta gamma delta beta(new, same text as an earlier row).
        let (ids, diff) = t.assign(&at(1, 4));
        assert_eq!(ids, [2, 3, 4, 5]);
        assert_eq!(diff.moved.len(), 3);
        assert_eq!(diff.moved[0], MovedRegion { id: 2, from: Rect::new(20.0, 120.0, 60.0, 12.0) });
        assert_eq!(diff.added, [5]);
        assert_eq!(diff.removed.len(), 1);
        assert_eq!(diff.removed[0].text, "alpha");
        assert!(diff.changed.is_empty());
        // Reset: everything is new again, with fresh ids.
        t.reset();
        let (ids, diff) = t.assign(&at(1, 2));
        assert_eq!(ids, [6, 7]);
        assert!(diff.removed.is_empty());
    }
}
