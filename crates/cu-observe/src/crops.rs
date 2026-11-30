//! Screenshot-crop suggestions: which rectangles are worth sending to a model as pixels because
//! the accessibility tree does not explain them.
//!
//! Three kinds of region qualify:
//!
//! * [`CropReason::Unexplained`] — an element of some size that exposes nothing (a canvas, a
//!   map, a video, a drawn minimap, an image without a description, an empty web view); or,
//!   when there is no usable tree at all, the largest parts of the window no labelled mark
//!   covers;
//! * [`CropReason::UnlabelledControls`] — a cluster of interactive elements with no label (an
//!   icon toolbar): the agent can click them but cannot tell them apart without seeing them;
//! * [`CropReason::OcrOnly`] — a cluster of text found only by OCR, i.e. drawn content.
//!
//! The analysis is geometric and never looks at pixels. [`CropSuggestion::score`] is the
//! fraction of the window involved.

use cu_core::{Element, Rect};
use serde::{Deserialize, Serialize};

use crate::marks::{Mark, Source};

/// Why a rectangle is suggested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CropReason {
    /// No labelled element or text covers it.
    Unexplained,
    /// Interactive elements without labels.
    UnlabelledControls,
    /// Text seen only by OCR.
    OcrOnly,
}

/// A rectangle worth capturing (`CaptureTarget::Region`) and sending as an image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CropSuggestion {
    /// In global points, inside the analysed area.
    pub rect: Rect,
    pub reason: CropReason,
    /// Fraction of the analysed area this rectangle covers, `0.0..=1.0`.
    pub score: f64,
    /// Marks inside the rectangle (unlabelled controls or OCR marks), for the caption.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<u32>,
}

/// Tuning for [`crop_suggestions`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropOptions {
    /// Return at most this many suggestions.
    pub max: usize,
    /// An opaque element must cover at least this fraction of the area to be suggested.
    pub min_opaque_fraction: f64,
    /// Without a tree to go by, an uncovered rectangle must cover at least this fraction.
    pub min_fraction: f64,
    /// ...and be at least this many points on its shorter side.
    pub min_side: f64,
    /// Marks closer than this (points) are clustered together.
    pub cluster_gap: f64,
    /// Padding (points) added around clusters.
    pub padding: f64,
}

impl Default for CropOptions {
    fn default() -> Self {
        Self {
            max: 3,
            min_opaque_fraction: 0.02,
            min_fraction: 0.12,
            min_side: 96.0,
            cluster_gap: 24.0,
            padding: 6.0,
        }
    }
}

/// Cells per side of the occupancy grid.
const GRID: usize = 48;

/// Suggest crops of `area` (usually the focused window) given the pruned `tree`, its `marks`,
/// and the `opaque` regions pruning reported ([`crate::prune::Pruned::opaque`]). Best first.
/// Empty when everything on screen is explained.
///
/// With a tree, "unexplained" means an opaque element: something sizeable that exposes no
/// label, value, children or actions. Without one (no Accessibility permission, or an app that
/// exposes nothing actionable in `area`) there is no such evidence, so the largest parts of the
/// area not covered by any labelled mark are suggested instead.
pub fn crop_suggestions(
    tree: Option<&Element>,
    marks: &[Mark],
    opaque: &[Rect],
    area: Rect,
    options: &CropOptions,
) -> Vec<CropSuggestion> {
    if area.is_empty() || options.max == 0 {
        return Vec::new();
    }
    let mut out: Vec<CropSuggestion> = Vec::new();
    let total = area.area();

    // What the tree cannot describe.
    for r in opaque {
        let Some(rect) = r.intersection(&area) else { continue };
        let score = rect.area() / total;
        if score >= options.min_opaque_fraction && !out.iter().any(|o| o.rect.contains_rect(&rect)) {
            out.retain(|o| !rect.contains_rect(&o.rect));
            out.push(CropSuggestion { rect, reason: CropReason::Unexplained, score, marks: Vec::new() });
        }
    }

    // Clusters of unlabelled controls and of OCR-only text.
    let unlabelled: fn(&Mark) -> bool =
        |m| m.label.is_none() && m.value.is_none() && !m.kind.is_editable() && m.source != Source::Ocr;
    let ocr_only: fn(&Mark) -> bool = |m| m.source == Source::Ocr;
    for (reason, pick) in [(CropReason::UnlabelledControls, unlabelled), (CropReason::OcrOnly, ocr_only)] {
        let mut members: Vec<(Rect, u32)> = Vec::new();
        for m in marks.iter().filter(|m| pick(m)) {
            let Some(f) = m.frame.and_then(|f| f.intersection(&area)) else { continue };
            // Text drawn on an opaque element is already covered by that element's crop.
            match out.iter_mut().find(|o| o.reason == CropReason::Unexplained && o.rect.contains(f.center()))
            {
                Some(o) => o.marks.push(m.index),
                None => members.push((f, m.index)),
            }
        }
        for (rect, indices) in cluster(&members, options.cluster_gap) {
            // One stray OCR word is not worth an image; one unlabelled button is.
            if reason == CropReason::OcrOnly && indices.len() < 3 {
                continue;
            }
            let rect = rect.inset(-options.padding).intersection(&area).unwrap_or(rect);
            out.push(CropSuggestion { rect, reason, score: rect.area() / total, marks: indices });
        }
    }

    // No evidence from the tree at all: fall back to geometry.
    let blind = tree.is_none()
        || !marks.iter().any(|m| m.source != Source::Ocr && m.frame.is_some_and(|f| f.intersects(&area)));
    if blind && !out.iter().any(|o| o.reason == CropReason::Unexplained) {
        let mut grid = Grid::new(area);
        for o in &out {
            grid.cover(&o.rect);
        }
        for m in marks.iter().filter(|m| m.label.is_some() || m.value.is_some()) {
            if let Some(f) = m.frame {
                grid.cover(&f);
            }
        }
        for _ in 0..options.max {
            let Some(rect) = grid.largest_empty() else { break };
            let score = rect.area() / total;
            if score < options.min_fraction || rect.width.min(rect.height) < options.min_side {
                break;
            }
            grid.cover(&rect);
            out.push(CropSuggestion { rect, reason: CropReason::Unexplained, score, marks: Vec::new() });
        }
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(options.max);
    out
}

/// Greedy single-link clustering of rectangles closer than `gap`; returns each cluster's
/// bounding box and members.
fn cluster(items: &[(Rect, u32)], gap: f64) -> Vec<(Rect, Vec<u32>)> {
    let mut clusters: Vec<(Rect, Vec<u32>)> = Vec::new();
    for &(r, index) in items {
        let grown = r.inset(-gap);
        // Merge every existing cluster this rectangle touches.
        let mut merged = (r, vec![index]);
        clusters.retain(|(cr, members)| {
            if cr.intersects(&grown) {
                merged.0 = merged.0.union(cr);
                merged.1.extend_from_slice(members);
                false
            } else {
                true
            }
        });
        merged.1.sort_unstable();
        clusters.push(merged);
    }
    clusters
}

/// Occupancy grid over an area.
struct Grid {
    area: Rect,
    cell_w: f64,
    cell_h: f64,
    covered: [[bool; GRID]; GRID],
}

impl Grid {
    fn new(area: Rect) -> Self {
        Self {
            area,
            cell_w: area.width / GRID as f64,
            cell_h: area.height / GRID as f64,
            covered: [[false; GRID]; GRID],
        }
    }

    /// Cell range `(x0, y0, x1, y1)` (exclusive ends) touched by `r`, if any.
    fn cells(&self, r: &Rect) -> Option<(usize, usize, usize, usize)> {
        let r = r.intersection(&self.area)?;
        let col = |x: f64| ((x - self.area.x) / self.cell_w).floor().clamp(0.0, GRID as f64 - 1.0) as usize;
        let row = |y: f64| ((y - self.area.y) / self.cell_h).floor().clamp(0.0, GRID as f64 - 1.0) as usize;
        // The far edges are exclusive: a rectangle ending exactly on a cell line stops there.
        let x1 = col(r.right() - 1e-9) + 1;
        let y1 = row(r.bottom() - 1e-9) + 1;
        Some((col(r.x), row(r.y), x1, y1))
    }

    fn cover(&mut self, r: &Rect) {
        if let Some((x0, y0, x1, y1)) = self.cells(r) {
            for row in &mut self.covered[y0..y1] {
                row[x0..x1].fill(true);
            }
        }
    }

    /// The largest rectangle of uncovered cells (maximal rectangle under a histogram).
    fn largest_empty(&self) -> Option<Rect> {
        let mut heights = [0usize; GRID];
        let mut best: Option<(usize, usize, usize, usize)> = None; // x0, y0, w, h in cells
        let mut best_area = 0usize;
        let mut stack: Vec<usize> = Vec::with_capacity(GRID + 1);
        for (y, row) in self.covered.iter().enumerate() {
            for (h, &covered) in heights.iter_mut().zip(row) {
                *h = if covered { 0 } else { *h + 1 };
            }
            stack.clear();
            for x in 0..=GRID {
                let h = if x < GRID { heights[x] } else { 0 };
                while let Some(&top) = stack.last() {
                    if heights[top] <= h {
                        break;
                    }
                    stack.pop();
                    let height = heights[top];
                    let left = stack.last().map_or(0, |&l| l + 1);
                    let area = height * (x - left);
                    if area > best_area {
                        best_area = area;
                        best = Some((left, y + 1 - height, x - left, height));
                    }
                }
                stack.push(x);
            }
        }
        best.map(|(x0, y0, w, h)| {
            Rect::new(
                self.area.x + x0 as f64 * self.cell_w,
                self.area.y + y0 as f64 * self.cell_h,
                w as f64 * self.cell_w,
                h as f64 * self.cell_h,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marks::{extract, MarkOptions};
    use crate::prune::{prune_report, PruneOptions};

    fn el(role: &str, title: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = Element::new(role);
        if !title.is_empty() {
            e.title = Some(title.into());
        }
        e.frame = Some(Rect::new(frame.0, frame.1, frame.2, frame.3));
        e
    }

    const AREA: Rect = Rect::new(0.0, 0.0, 960.0, 720.0);

    fn suggest(window: &Element, options: &CropOptions) -> Vec<CropSuggestion> {
        let p = prune_report(window, &PruneOptions::default().with_viewport(AREA));
        let marks = extract(&p.root, &MarkOptions { include_unlabelled_weak: true, ..Default::default() });
        crop_suggestions(Some(&p.root), &marks, &p.opaque, AREA, options)
    }

    #[test]
    fn finds_the_canvas_and_ignores_blank_padding() {
        // Toolbar across the top, an unlabelled canvas, and a lot of empty window to its right.
        let mut window = el("AXWindow", "Drawing", (0.0, 0.0, 960.0, 720.0));
        for i in 0..4 {
            window.children.push(el("AXButton", &format!("Tool {i}"), (60.0 * i as f64, 0.0, 60.0, 60.0)));
        }
        window.children.push(el("AXLayoutArea", "", (0.0, 60.0, 480.0, 660.0)));
        let crops = suggest(&window, &CropOptions::default());
        assert_eq!(crops.len(), 1, "{crops:?}");
        assert_eq!(crops[0].reason, CropReason::Unexplained);
        assert_eq!(crops[0].rect, Rect::new(0.0, 60.0, 480.0, 660.0));
        assert!((crops[0].score - 480.0 * 660.0 / (960.0 * 720.0)).abs() < 1e-9);
        // Without the canvas, the empty space is just empty space.
        window.children.pop();
        assert!(suggest(&window, &CropOptions::default()).is_empty());
    }

    #[test]
    fn clusters_unlabelled_controls_but_not_text_fields() {
        let mut window = el("AXWindow", "Icons", (0.0, 0.0, 960.0, 720.0));
        // Four icon buttons in a row, one far away, and an unlabelled document body.
        for i in 0..4 {
            window.children.push(el("AXButton", "", (20.0 + 36.0 * i as f64, 20.0, 28.0, 28.0)));
        }
        window.children.push(el("AXButton", "", (900.0, 680.0, 28.0, 28.0)));
        let mut body = el("AXTextArea", "", (100.0, 100.0, 700.0, 500.0));
        body.value = Some("Some text".into());
        window.children.push(body);
        let crops = suggest(&window, &CropOptions::default());
        assert_eq!(crops.len(), 2, "{crops:?}");
        assert_eq!(crops[0].reason, CropReason::UnlabelledControls);
        assert_eq!(crops[0].marks, [1, 2, 3, 4]);
        assert_eq!(crops[0].rect, Rect::new(14.0, 14.0, 148.0, 40.0));
        assert_eq!(crops[1].marks, [6]);
    }

    #[test]
    fn ocr_text_on_a_canvas_joins_the_canvas_crop() {
        let mut window = el("AXWindow", "Map", (0.0, 0.0, 960.0, 720.0));
        window.children.push(el("AXButton", "Zoom In", (0.0, 0.0, 60.0, 30.0)));
        window.children.push(el("AXImage", "", (0.0, 60.0, 960.0, 660.0)));
        let p = prune_report(&window, &PruneOptions::default().with_viewport(AREA));
        let mut marks = extract(&p.root, &MarkOptions::default());
        let regions: Vec<cu_core::TextRegion> = ["Paris", "Lyon", "Marseille"]
            .iter()
            .enumerate()
            .map(|(i, t)| cu_core::TextRegion {
                text: (*t).into(),
                bounds: Rect::new(200.0, 200.0 + 150.0 * i as f64, 80.0, 18.0),
                confidence: 0.9,
            })
            .collect();
        crate::fuse(&p.root, &mut marks, &regions, &crate::FuseOptions::default());
        let crops = crop_suggestions(Some(&p.root), &marks, &p.opaque, AREA, &CropOptions::default());
        assert_eq!(crops.len(), 1, "{crops:?}");
        assert_eq!((crops[0].reason, crops[0].marks.as_slice()), (CropReason::Unexplained, &[2, 3, 4][..]));
    }

    #[test]
    fn without_a_tree_falls_back_to_uncovered_space() {
        assert!(crop_suggestions(None, &[], &[], Rect::default(), &CropOptions::default()).is_empty());
        // Nothing known about the area at all: the whole of it is unexplained.
        let crops = crop_suggestions(None, &[], &[], AREA, &CropOptions::default());
        assert_eq!(crops.len(), 1);
        assert_eq!(crops[0].rect, AREA);
    }
}
