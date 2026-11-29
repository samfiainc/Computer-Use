//! Fusion of OCR text with the accessibility tree.
//!
//! Canvases, images, games, remote desktops and poorly-accessible apps (many Electron apps)
//! expose little or nothing through accessibility, but their text is on screen. [`fuse`] takes
//! OCR [`TextRegion`]s and, for each one:
//!
//! 1. drops it if an accessibility element already says the same thing in the same place
//!    (geometric overlap plus fuzzy text match, tolerant of OCR misreads);
//! 2. otherwise, if it sits inside an interactive element that has no label (an icon button
//!    whose text is drawn, not exposed), uses it as that element's label ([`Source::AxOcr`]);
//! 3. otherwise, if it sits inside a labelled interactive element, drops it (the control is
//!    already a target);
//! 4. otherwise adds it as a new clickable mark ([`Source::Ocr`]).
//!
//! New OCR marks are appended after the accessibility marks, in reading order, so accessibility
//! indices never shift because of OCR.

use std::collections::HashMap;

use cu_core::{Element, Rect, TextRegion};
use serde::{Deserialize, Serialize};

use crate::fuzzy;
use crate::marks::{Mark, Source, States};
use crate::prune::reading_order;
use crate::role::{Interaction, Kind};

/// Fusion thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuseOptions {
    /// Ignore OCR regions below this confidence.
    pub min_confidence: f32,
    /// Ignore OCR regions with fewer alphanumeric characters than this.
    pub min_chars: usize,
    /// Fraction of one box that must lie inside the other to count as the same place.
    pub containment: f64,
    /// Bigram coverage needed to count two texts as the same (absorbs OCR misreads).
    pub text_match: f64,
    /// Fill in missing labels of interactive elements from OCR text inside them.
    pub label_unlabelled: bool,
    /// Ignore OCR regions outside this rectangle.
    pub viewport: Option<Rect>,
}

impl Default for FuseOptions {
    fn default() -> Self {
        Self {
            min_confidence: 0.4,
            min_chars: 2,
            containment: 0.6,
            text_match: 0.6,
            label_unlabelled: true,
            viewport: None,
        }
    }
}

/// An accessibility element more than this many times the area of an OCR region is a container,
/// not the text's own element.
const MAX_TEXT_AREA_RATIO: f64 = 64.0;

/// What fusion did with each OCR region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FuseStats {
    pub regions: usize,
    /// Below the confidence / length thresholds, outside the viewport, or duplicate OCR boxes.
    pub ignored: usize,
    /// Already present in the accessibility tree.
    pub covered: usize,
    /// Used as the label of an unlabelled interactive element.
    pub labelled: usize,
    /// Added as new OCR marks.
    pub added: usize,
}

/// A uniform-grid spatial index over rectangles; very large rectangles go on a side list.
struct Grid {
    cell: f64,
    cells: HashMap<(i32, i32), Vec<u32>>,
    big: Vec<u32>,
}

impl Grid {
    const CELL: f64 = 64.0;
    const MAX_CELLS: i64 = 64;

    fn new() -> Self {
        Self { cell: Self::CELL, cells: HashMap::new(), big: Vec::new() }
    }

    fn range(&self, r: &Rect) -> (i32, i32, i32, i32) {
        let c = |v: f64| (v / self.cell).floor() as i32;
        (c(r.x), c(r.y), c(r.right()), c(r.bottom()))
    }

    fn insert(&mut self, id: u32, r: &Rect) {
        let (x0, y0, x1, y1) = self.range(r);
        let n = (i64::from(x1 - x0) + 1) * (i64::from(y1 - y0) + 1);
        if n > Self::MAX_CELLS {
            self.big.push(id);
            return;
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                self.cells.entry((x, y)).or_default().push(id);
            }
        }
    }

    /// Candidate ids possibly intersecting `r` (may contain duplicates).
    fn query(&self, r: &Rect, out: &mut Vec<u32>) {
        out.clear();
        out.extend_from_slice(&self.big);
        let (x0, y0, x1, y1) = self.range(r);
        for x in x0..=x1 {
            for y in y0..=y1 {
                if let Some(ids) = self.cells.get(&(x, y)) {
                    out.extend_from_slice(ids);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

/// Fraction of `a` covered by `b`.
fn inside(a: &Rect, b: &Rect) -> f64 {
    let area = a.area();
    if area <= 0.0 {
        return 0.0;
    }
    a.intersection(b).map_or(0.0, |i| i.area() / area)
}

/// Intersection over union.
pub fn iou(a: &Rect, b: &Rect) -> f64 {
    let Some(i) = a.intersection(b) else { return 0.0 };
    let inter = i.area();
    inter / (a.area() + b.area() - inter)
}

/// Fuse OCR `regions` into `marks`, using the text of every element in `tree` (pruned or raw)
/// to decide what is already covered. New marks are numbered after the current last index.
pub fn fuse(
    tree: &Element,
    marks: &mut Vec<Mark>,
    regions: &[TextRegion],
    options: &FuseOptions,
) -> FuseStats {
    let mut stats = FuseStats { regions: regions.len(), ..Default::default() };

    // Every element that says something, with where it says it.
    let mut texts: Vec<(Rect, fuzzy::Prepared)> = Vec::new();
    for (e, _) in tree.iter() {
        let Some(f) = e.frame.filter(|f| !f.is_empty()) else { continue };
        let joined = [&e.title, &e.description, &e.value]
            .into_iter()
            .filter_map(|s| s.as_deref())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            texts.push((f, fuzzy::Prepared::new(&joined)));
        }
    }
    let mut text_grid = Grid::new();
    for (i, (r, _)) in texts.iter().enumerate() {
        text_grid.insert(i as u32, r);
    }
    let mut mark_grid = Grid::new();
    for (i, m) in marks.iter().enumerate() {
        if let Some(f) = m.frame.filter(|f| !f.is_empty()) {
            mark_grid.insert(i as u32, &f);
        }
    }

    let mut candidates = Vec::new();
    let mut accepted: Vec<&TextRegion> = Vec::new();
    let mut added: Vec<Mark> = Vec::new();
    'regions: for region in regions {
        let alnum = region.text.chars().filter(|c| c.is_alphanumeric()).count();
        let in_view = options.viewport.map_or(true, |v| v.intersects(&region.bounds));
        if region.confidence < options.min_confidence
            || alnum < options.min_chars
            || !in_view
            || region.bounds.is_empty()
        {
            stats.ignored += 1;
            continue;
        }
        // OCR engines sometimes report the same line twice.
        if accepted
            .iter()
            .any(|a| iou(&a.bounds, &region.bounds) > 0.5 && fuzzy::similarity(&a.text, &region.text) > 0.8)
        {
            stats.ignored += 1;
            continue;
        }
        accepted.push(region);

        // 1. Already said by the accessibility tree?
        let needle = fuzzy::Prepared::new(&region.text);
        text_grid.query(&region.bounds, &mut candidates);
        for &i in &candidates {
            let (r, t) = &texts[i as usize];
            // A window or web area title isn't drawn wherever its frame is; only elements of
            // roughly text size can vouch for a region.
            let text_sized = r.area() <= region.bounds.area() * MAX_TEXT_AREA_RATIO;
            let same_place = (text_sized && inside(&region.bounds, r) >= options.containment)
                || inside(r, &region.bounds) >= options.containment;
            if same_place
                && (needle.coverage_in(t) >= options.text_match
                    || t.coverage_in(&needle) >= options.text_match)
            {
                stats.covered += 1;
                continue 'regions;
            }
        }

        // 2./3. Inside an interactive element? Pick the smallest container.
        mark_grid.query(&region.bounds, &mut candidates);
        let container = candidates
            .iter()
            .map(|&i| i as usize)
            .filter(|&i| marks[i].frame.is_some_and(|f| inside(&region.bounds, &f) >= options.containment))
            .min_by(|&a, &b| {
                let area = |i: usize| marks[i].frame.map_or(f64::MAX, |f| f.area());
                area(a).total_cmp(&area(b))
            });
        if let Some(i) = container {
            let m = &mut marks[i];
            if m.label.is_none() && options.label_unlabelled && !m.kind.is_editable() {
                m.label = Some(region.text.trim().to_owned());
                m.source = Source::AxOcr;
                m.confidence = Some(region.confidence);
                stats.labelled += 1;
                continue;
            }
            if m.source == Source::AxOcr && options.label_unlabelled {
                // More drawn text in the same control: extend its label.
                if let Some(l) = m.label.as_mut() {
                    l.push(' ');
                    l.push_str(region.text.trim());
                }
                stats.labelled += 1;
                continue;
            }
            stats.covered += 1;
            continue;
        }

        // 4. New target.
        added.push(Mark {
            index: 0,
            kind: Kind::Text,
            role: "text".into(),
            label: Some(region.text.trim().to_owned()),
            value: None,
            states: States::default(),
            interaction: Interaction::Press,
            frame: Some(region.bounds),
            point: Some(region.bounds.center()),
            id: None,
            identifier: None,
            pressable: false,
            source: Source::Ocr,
            confidence: Some(region.confidence),
            node: None,
            weak: false,
        });
    }

    stats.added = added.len();
    let mut keyed: Vec<(usize, Rect)> =
        added.iter().map(|m| m.frame.unwrap_or_default()).enumerate().collect();
    let order = reading_order(&mut keyed);
    let mut next = marks.iter().map(|m| m.index.saturating_add(1)).max().unwrap_or(1);
    let mut slots: Vec<Option<Mark>> = added.into_iter().map(Some).collect();
    for i in order {
        if let Some(mut m) = slots[i].take() {
            m.index = next;
            next = next.saturating_add(1);
            marks.push(m);
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::marks::{extract, MarkOptions};
    use crate::prune::{prune, PruneOptions};

    fn region(text: &str, r: (f64, f64, f64, f64), confidence: f32) -> TextRegion {
        TextRegion { text: text.into(), bounds: Rect::new(r.0, r.1, r.2, r.3), confidence }
    }

    #[test]
    fn electron_gains_targets_from_ocr() {
        let s = fixtures::electron();
        let (tree, _) = prune(&s.tree.root, &PruneOptions::default().with_viewport(s.display));
        let mut marks = extract(&tree, &MarkOptions::default());
        let before = marks.len();
        let last = marks.last().unwrap().index;
        let stats = fuse(&tree, &mut marks, &s.ocr, &FuseOptions::default());
        assert_eq!(stats, FuseStats { regions: 9, ignored: 1, covered: 3, labelled: 1, added: 4 });
        let added: Vec<_> =
            marks[before..].iter().map(|m| (m.index, m.label.as_deref().unwrap(), m.source)).collect();
        assert_eq!(
            added,
            [
                (last + 1, "Q3 Roadmap", Source::Ocr),
                (last + 2, "Launch", Source::Ocr),
                (last + 3, "Beta", Source::Ocr),
                (last + 4, "GA", Source::Ocr)
            ]
        );
        let huddle = marks.iter().find(|m| m.label.as_deref() == Some("Huddle")).unwrap();
        assert_eq!((huddle.source, huddle.role.as_ref()), (Source::AxOcr, "button"));
        assert!(huddle.id.is_some());
    }

    #[test]
    fn well_labelled_apps_gain_nothing() {
        for s in [fixtures::finder(), fixtures::safari(), fixtures::settings()] {
            let (tree, _) = prune(&s.tree.root, &PruneOptions::default().with_viewport(s.display));
            let mut marks = extract(&tree, &MarkOptions::default());
            let n = marks.len();
            let stats = fuse(&tree, &mut marks, &s.ocr, &FuseOptions::default());
            assert_eq!(marks.len(), n, "{}: {stats:?}", s.name);
            assert_eq!(stats.covered, s.ocr.len(), "{}", s.name);
        }
    }

    #[test]
    fn misread_text_still_counts_as_covered_and_duplicates_are_ignored() {
        let mut root = Element::new("AXWindow");
        root.frame = Some(Rect::new(0.0, 0.0, 500.0, 500.0));
        let mut t = Element::new("AXStaticText");
        t.title = Some("Downloads folder".into());
        t.frame = Some(Rect::new(10.0, 10.0, 200.0, 20.0));
        root.children.push(t);
        let mut marks = Vec::new();
        let regions = [
            region("Downloacls folder", (12.0, 12.0, 190.0, 16.0), 0.9),
            region("Elsewhere", (300.0, 300.0, 80.0, 16.0), 0.9),
            region("Elsewhere", (301.0, 300.0, 80.0, 16.0), 0.9),
            region("x", (0.0, 400.0, 8.0, 8.0), 0.9),
        ];
        let stats = fuse(&root, &mut marks, &regions, &FuseOptions::default());
        assert_eq!(stats, FuseStats { regions: 4, ignored: 2, covered: 1, labelled: 0, added: 1 });
        assert_eq!(marks[0].index, 1);
        assert_eq!(marks[0].point, Some(cu_core::Point::new(340.0, 308.0)));
    }

    #[test]
    fn iou_basics() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(iou(&a, &a), 1.0);
        assert_eq!(iou(&a, &Rect::new(20.0, 0.0, 10.0, 10.0)), 0.0);
        assert!((iou(&a, &Rect::new(5.0, 0.0, 10.0, 10.0)) - 1.0 / 3.0).abs() < 1e-9);
    }
}
