//! Screenshot-crop suggestions: which rectangles are worth sending to a model as pixels because
//! the accessibility tree does not explain them.
//!
//! Three kinds of region qualify:
//!
//! * [`CropReason::Unexplained`] — a large part of the window that no labelled element or text
//!   covers: a canvas, a map, a video, a game view, a web view the app does not expose;
//! * [`CropReason::UnlabelledControls`] — a cluster of interactive elements with no label (an
//!   icon toolbar): the agent can click them but cannot tell them apart without seeing them;
//! * [`CropReason::OcrOnly`] — a cluster of text found only by OCR, i.e. drawn content.
//!
//! The analysis is geometric (a coarse occupancy grid over the window) and never looks at
//! pixels, so blank padding in a well-described window can also come back as "unexplained";
//! [`CropSuggestion::score`] is the fraction of the window involved, and callers should only act
//! on suggestions when the tree is poor (few marks, many unlabelled) or the score is high.

use cu_core::{Element, Rect};
use serde::{Deserialize, Serialize};

use crate::marks::{Mark, Source};
use crate::role::Kind;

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
    /// An unexplained rectangle must cover at least this fraction of the area.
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
        Self { max: 3, min_fraction: 0.12, min_side: 96.0, cluster_gap: 24.0, padding: 6.0 }
    }
}

/// Cells per side of the occupancy grid.
const GRID: usize = 48;

/// Suggest crops of `area` (usually the focused window) given the pruned `tree` and its `marks`.
/// Best first. Empty when everything on screen is explained.
pub fn crop_suggestions(
    tree: Option<&Element>,
    marks: &[Mark],
    area: Rect,
    options: &CropOptions,
) -> Vec<CropSuggestion> {
    if area.is_empty() || options.max == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut grid = Grid::new(area);
    let total = area.area();

    // Clusters of unlabelled controls and of OCR-only text.
    for (reason, pick) in [
        (
            CropReason::UnlabelledControls,
            (|m: &Mark| m.label.is_none() && m.source != Source::Ocr) as fn(&Mark) -> bool,
        ),
        (CropReason::OcrOnly, |m: &Mark| m.source == Source::Ocr),
    ] {
        let members: Vec<(Rect, u32)> = marks
            .iter()
            .filter(|m| pick(m))
            .filter_map(|m| Some((m.frame?.intersection(&area)?, m.index)))
            .collect();
        for (rect, indices) in cluster(&members, options.cluster_gap) {
            // One stray OCR word is not worth an image; one unlabelled button is.
            if reason == CropReason::OcrOnly && indices.len() < 3 {
                continue;
            }
            let rect = rect.inset(-options.padding).intersection(&area).unwrap_or(rect);
            grid.cover(&rect);
            out.push(CropSuggestion { rect, reason, score: rect.area() / total, marks: indices });
        }
    }

    // Everything that explains its own pixels: labelled marks, text, labelled leaves.
    for m in marks.iter().filter(|m| m.label.is_some() || m.value.is_some()) {
        if let Some(f) = m.frame {
            grid.cover_explained(&f, total);
        }
    }
    if let Some(root) = tree {
        for (e, _) in root.iter() {
            let kind = Kind::of(e);
            let says_something = e.label().is_some() && (e.children.is_empty() || kind.is_control());
            if let (true, Some(f)) = (says_something, e.frame) {
                grid.cover_explained(&f, total);
            }
        }
    }
    for _ in 0..options.max {
        let Some(rect) = grid.largest_empty() else { break };
        let fraction = rect.area() / total;
        if fraction < options.min_fraction || rect.width.min(rect.height) < options.min_side {
            break;
        }
        grid.cover(&rect);
        out.push(CropSuggestion {
            rect,
            reason: CropReason::Unexplained,
            score: fraction,
            marks: Vec::new(),
        });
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

    /// Cover `r` unless it is so large that its label cannot be describing its pixels (a text
    /// area or a labelled group the size of the window explains little of what is drawn in it).
    fn cover_explained(&mut self, r: &Rect, total: f64) {
        if r.area() <= total * 0.2 {
            self.cover(r);
        }
    }

    /// The largest rectangle of uncovered cells (maximal rectangle under a histogram).
    fn largest_empty(&self) -> Option<Rect> {
        let mut heights = [0usize; GRID];
        let mut best: Option<(usize, usize, usize, usize)> = None; // x0, y0, w, h in cells
        let mut best_area = 0usize;
        let mut stack: Vec<usize> = Vec::with_capacity(GRID + 1);
        for y in 0..GRID {
            for (x, h) in heights.iter_mut().enumerate() {
                *h = if self.covered[y][x] { 0 } else { *h + 1 };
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

    fn el(role: &str, title: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = Element::new(role);
        if !title.is_empty() {
            e.title = Some(title.into());
        }
        e.frame = Some(Rect::new(frame.0, frame.1, frame.2, frame.3));
        e
    }

    const AREA: Rect = Rect::new(0.0, 0.0, 960.0, 720.0);

    #[test]
    fn finds_the_canvas_between_toolbar_and_panel() {
        // Toolbar across the top, inspector down the right, nothing in between.
        let mut window = el("AXWindow", "Drawing", (0.0, 0.0, 960.0, 720.0));
        for i in 0..16 {
            window.children.push(el("AXButton", &format!("Tool {i}"), (60.0 * i as f64, 0.0, 60.0, 60.0)));
        }
        for i in 0..11 {
            window.children.push(el(
                "AXTextField",
                &format!("Field {i}"),
                (720.0, 60.0 + 60.0 * i as f64, 240.0, 60.0),
            ));
        }
        let marks = extract(&window, &MarkOptions::default());
        let crops = crop_suggestions(Some(&window), &marks, AREA, &CropOptions::default());
        assert_eq!(crops.len(), 1, "{crops:?}");
        assert_eq!(crops[0].reason, CropReason::Unexplained);
        assert_eq!(crops[0].rect, Rect::new(0.0, 60.0, 720.0, 660.0));
        assert!((crops[0].score - 0.6875).abs() < 1e-9);
    }

    #[test]
    fn fully_described_window_has_no_suggestions() {
        let mut window = el("AXWindow", "Form", (0.0, 0.0, 960.0, 720.0));
        for row in 0..12 {
            for col in 0..8 {
                window.children.push(el(
                    "AXButton",
                    &format!("{row}/{col}"),
                    (120.0 * col as f64, 60.0 * row as f64, 120.0, 60.0),
                ));
            }
        }
        let marks = extract(&window, &MarkOptions::default());
        assert!(crop_suggestions(Some(&window), &marks, AREA, &CropOptions::default()).is_empty());
    }

    #[test]
    fn clusters_unlabelled_controls() {
        let mut window = el("AXWindow", "Icons", (0.0, 0.0, 960.0, 720.0));
        // Four icon buttons in a row, one far away; the rest of the window is described.
        for i in 0..4 {
            window.children.push(el("AXButton", "", (20.0 + 36.0 * i as f64, 20.0, 28.0, 28.0)));
        }
        window.children.push(el("AXButton", "", (900.0, 680.0, 28.0, 28.0)));
        let marks = extract(&window, &MarkOptions::default());
        let options = CropOptions { min_fraction: 2.0, ..Default::default() };
        let crops = crop_suggestions(Some(&window), &marks, AREA, &options);
        assert_eq!(crops.len(), 2);
        assert_eq!(crops[0].reason, CropReason::UnlabelledControls);
        assert_eq!(crops[0].marks, [1, 2, 3, 4]);
        assert_eq!(crops[0].rect, Rect::new(14.0, 14.0, 148.0, 40.0));
        assert_eq!(crops[1].marks, [5]);
    }

    #[test]
    fn degenerate_inputs() {
        assert!(crop_suggestions(None, &[], Rect::default(), &CropOptions::default()).is_empty());
        // Nothing known about the area at all: the whole of it is unexplained.
        let crops = crop_suggestions(None, &[], AREA, &CropOptions::default());
        assert_eq!(crops.len(), 1);
        assert_eq!(crops[0].rect, AREA);
    }
}
