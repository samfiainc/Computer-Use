//! [`TextIndex`]: one recognition result prepared for many lookups — repeated text searches,
//! hit-testing, and text-anchored relative lookups ("what is right of the label 'Email'?").
//! Platform-free.

use cu_core::{Point, Rect};
use serde::{Deserialize, Serialize};

use crate::search::{lower, rank, span_bounds, FindOptions, Query, TextMatch};
use crate::types::{OcrResult, TextLine};

/// A screen direction relative to an anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Above,
    Below,
}

/// The text next to an anchor, from [`TextIndex::neighbor`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Neighbor {
    pub text: String,
    /// Bounds in global points.
    pub bounds: Rect,
    /// Index of the line it belongs to. It is the anchor's own line when the recogniser
    /// joined label and value into one line ("Email  sam@example.com").
    pub line_index: usize,
    /// Empty space between the anchor and this text, in points.
    pub distance: f64,
}

/// What lies in one direction from a piece of anchor text; see [`TextIndex::relative`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelativeMatch {
    /// The anchor text that was searched for.
    pub anchor: TextMatch,
    pub direction: Direction,
    /// The nearest text in that direction, if any.
    pub neighbor: Option<Neighbor>,
    /// The text-free strip between the anchor and the neighbour (or the frame edge): as tall
    /// (left/right) or as wide (above/below) as the anchor. An empty input field next to a
    /// label lies in here.
    pub gap: Rect,
    /// Where to click to hit "the thing in that direction": the neighbour's centre when it is
    /// close (within a few line heights), otherwise a point in the gap a short way from the
    /// anchor — where an empty field next to its label would be.
    pub click_point: Point,
}

impl RelativeMatch {
    /// Refine `click_point` with the frame's pixels: walk from the anchor across the gap and,
    /// at the first visible edge (a field's border, or a differently coloured field
    /// background), aim just inside it. This is what puts the click inside an empty text
    /// field whose distance from its label is unknown. Does nothing — and returns `false` —
    /// when the click already targets a nearby neighbour, or no edge is found.
    pub fn snap_to_edge(&mut self, frame: &cu_core::Frame) -> bool {
        if self.neighbor.as_ref().is_some_and(|n| n.bounds.contains(self.click_point)) {
            return false;
        }
        let from = self.anchor.bounds;
        let (dx, dy, len) = match self.direction {
            Direction::Right => (1.0, 0.0, self.gap.width),
            Direction::Left => (-1.0, 0.0, self.gap.width),
            Direction::Below => (0.0, 1.0, self.gap.height),
            Direction::Above => (0.0, -1.0, self.gap.height),
        };
        // Start on the anchor's edge, on its centre line (left/right) or a line height in
        // from its left end (above/below: fields are left-aligned with their labels).
        let start = match self.direction {
            Direction::Right => Point::new(from.right(), from.center().y),
            Direction::Left => Point::new(from.x, from.center().y),
            Direction::Below => Point::new(from.x + from.height.min(from.width / 2.0), from.bottom()),
            Direction::Above => Point::new(from.x + from.height.min(from.width / 2.0), from.y),
        };
        let sample = |d: f64| -> Option<[u8; 4]> {
            let (px, py) = frame.point_to_pixel(start.offset(dx * d, dy * d));
            let inside = px >= 0.0 && py >= 0.0 && px < frame.width as f64 && py < frame.height as f64;
            inside.then(|| frame.rgba(px as u32, py as u32))
        };
        let step = 1.0 / frame.scale_x().max(frame.scale_y()).max(1.0);
        // Skip the anchor's own antialiasing fringe, then take the background colour.
        let mut d = 0.15 * from.height + step;
        let Some(background) = sample(d) else { return false };
        let differs = |c: [u8; 4]| (0..3).map(|i| c[i].abs_diff(background[i]) as u32).sum::<u32>() > 24;
        while d < len {
            match sample(d) {
                Some(c) if differs(c) => break,
                Some(_) => d += step,
                None => return false,
            }
        }
        let room = len - d;
        if room < 0.5 * from.height {
            return false;
        }
        let inset = (0.75 * from.height).max(8.0).min(room / 2.0);
        self.click_point = start.offset(dx * (d + inset), dy * (d + inset));
        true
    }
}

/// One bit per character, for rejecting lines that cannot contain a query without scanning them.
#[inline]
fn char_bit(c: char) -> u64 {
    1u64 << ((c as u32).wrapping_mul(0x9E37_79B1) >> 26)
}

fn mask(chars: impl Iterator<Item = char>) -> u64 {
    chars.fold(0, |m, c| m | char_bit(c))
}

struct Entry {
    /// `(byte offset, char)` of the line's text.
    chars: Vec<(usize, char)>,
    plain: Vec<char>,
    folded: Vec<char>,
    plain_mask: u64,
    folded_mask: u64,
}

/// A recognition result indexed for repeated queries.
///
/// Building it costs about as much as one search over the result; after that
/// [`find`](Self::find) skips the per-line preparation and never scans a line that lacks the
/// query's characters. Results are identical to [`OcrResult::find`] / [`OcrResult::find_all`].
pub struct TextIndex {
    lines: Vec<TextLine>,
    entries: Vec<Entry>,
    frame_bounds: Rect,
}

impl std::fmt::Debug for TextIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextIndex").field("lines", &self.lines.len()).finish_non_exhaustive()
    }
}

impl TextIndex {
    /// Index a recognition result (its lines are copied).
    pub fn new(result: &OcrResult) -> Self {
        Self::from_lines(result.lines.clone(), result.frame_bounds)
    }

    /// Index arbitrary lines; `frame_bounds` limits [`gap`](Self::gap).
    pub fn from_lines(lines: Vec<TextLine>, frame_bounds: Rect) -> Self {
        let entries = lines
            .iter()
            .map(|l| {
                let chars: Vec<(usize, char)> = l.text.char_indices().collect();
                let plain: Vec<char> = chars.iter().map(|&(_, c)| c).collect();
                let folded: Vec<char> = plain.iter().map(|&c| lower(c)).collect();
                let (plain_mask, folded_mask) = (mask(plain.iter().copied()), mask(folded.iter().copied()));
                Entry { chars, plain, folded, plain_mask, folded_mask }
            })
            .collect();
        Self { lines, entries, frame_bounds }
    }

    /// The indexed lines, in the order they were given (reading order for an [`OcrResult`]).
    pub fn lines(&self) -> &[TextLine] {
        &self.lines
    }

    pub fn frame_bounds(&self) -> Rect {
        self.frame_bounds
    }

    /// Every match for `query`, best first. Same results as [`crate::find_in_lines`].
    pub fn find_all(&self, query: &str, opts: &FindOptions) -> Vec<TextMatch> {
        let Some(q) = Query::new(query, opts) else { return Vec::new() };
        let needle_mask = mask(q.needle.iter().copied());
        let mut out = Vec::new();
        for (li, (line, e)) in self.lines.iter().zip(&self.entries).enumerate() {
            let (hay, hay_mask) = if q.fold { (&e.folded, e.folded_mask) } else { (&e.plain, e.plain_mask) };
            // Each edit can excuse at most one character the line lacks.
            if (needle_mask & !hay_mask).count_ones() as usize > q.max_distance || !q.admits(line, opts) {
                continue;
            }
            q.match_line(line, li, &e.chars, hay, opts, &mut out);
        }
        rank(out)
    }

    /// The best match for `query`, or `None`. Same result as [`crate::find_best`].
    pub fn find(&self, query: &str, opts: &FindOptions) -> Option<TextMatch> {
        self.find_all(query, opts).into_iter().next()
    }

    /// Index of the line whose box contains `p` (the smallest, if boxes overlap).
    pub fn line_at(&self, p: Point) -> Option<usize> {
        (0..self.lines.len())
            .filter(|&i| self.lines[i].bounds.contains(p))
            .min_by(|&a, &b| self.lines[a].bounds.area().total_cmp(&self.lines[b].bounds.area()))
    }

    /// `(line index, word index)` of the word whose box contains `p`.
    pub fn word_at(&self, p: Point) -> Option<(usize, usize)> {
        let li = self.line_at(p)?;
        let wi = self.lines[li].words.iter().position(|w| w.bounds.contains(p))?;
        Some((li, wi))
    }

    /// Indices of the lines intersecting `area`, in index order.
    pub fn lines_in(&self, area: Rect) -> Vec<usize> {
        (0..self.lines.len()).filter(|&i| self.lines[i].bounds.intersects(&area)).collect()
    }

    /// Index of the line closest to `p` (distance to its box; 0 inside it).
    pub fn nearest(&self, p: Point) -> Option<usize> {
        let dist = |r: &Rect| {
            let dx = (r.x - p.x).max(p.x - r.right()).max(0.0);
            let dy = (r.y - p.y).max(p.y - r.bottom()).max(0.0);
            dx.hypot(dy)
        };
        (0..self.lines.len())
            .min_by(|&a, &b| dist(&self.lines[a].bounds).total_cmp(&dist(&self.lines[b].bounds)))
    }

    /// The nearest text in `direction` from the span `start..end` (bytes) of line `line_index`
    /// — typically a match's `line_index`, `start` and `end`.
    ///
    /// Left and right look along the anchor's row (boxes sharing at least a third of the
    /// shorter height), first at the rest of the anchor's own line; above and below look at
    /// lines overlapping the anchor horizontally, falling back to lines whose left edges align
    /// with it.
    pub fn neighbor(
        &self,
        line_index: usize,
        start: usize,
        end: usize,
        direction: Direction,
    ) -> Option<Neighbor> {
        let line = self.lines.get(line_index)?;
        let from = span_bounds(line, start, end);
        // The rest of the anchor's own line.
        let own = |words: Vec<&crate::TextWord>| -> Option<Neighbor> {
            let (first, last) = (words.first()?, words.last()?);
            let (s, e) = (first.start.min(last.start), first.end.max(last.end));
            let bounds = span_bounds(line, s, e);
            let distance = match direction {
                Direction::Right => bounds.x - from.right(),
                _ => from.x - bounds.right(),
            };
            Some(Neighbor {
                text: line.text[s..e].to_string(),
                bounds,
                line_index,
                distance: distance.max(0.0),
            })
        };
        match direction {
            Direction::Right => {
                if let Some(n) = own(line.words.iter().filter(|w| w.start >= end).collect()) {
                    return Some(n);
                }
            }
            Direction::Left => {
                if let Some(n) = own(line.words.iter().filter(|w| w.end <= start).collect()) {
                    return Some(n);
                }
            }
            _ => {}
        }
        let v_overlap = |r: &Rect| (from.bottom().min(r.bottom()) - from.y.max(r.y)).max(0.0);
        let h_overlap = |r: &Rect| (from.right().min(r.right()) - from.x.max(r.x)).max(0.0);
        let same_row = |r: &Rect| v_overlap(r) >= from.height.min(r.height) / 3.0;
        // (distance along the direction, tie-break) for each candidate line.
        let key = |r: &Rect| -> Option<(f64, f64)> {
            let slack = 0.25 * from.height;
            match direction {
                Direction::Right => {
                    (same_row(r) && r.x >= from.right() - slack).then(|| (r.x - from.right(), 0.0))
                }
                Direction::Left => {
                    (same_row(r) && r.right() <= from.x + slack).then(|| (from.x - r.right(), 0.0))
                }
                Direction::Below | Direction::Above => {
                    let d = match direction {
                        Direction::Below => r.y - from.bottom(),
                        _ => from.y - r.bottom(),
                    };
                    let aligned = (r.x - from.x).abs() <= from.height;
                    (d >= -slack && (h_overlap(r) > 0.0 || aligned)).then(|| (d, (r.x - from.x).abs()))
                }
            }
        };
        (0..self.lines.len())
            .filter(|&i| i != line_index)
            .filter_map(|i| key(&self.lines[i].bounds).map(|k| (k, i)))
            .min_by(|(a, _), (b, _)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .map(|((d, _), i)| Neighbor {
                text: self.lines[i].text.clone(),
                bounds: self.lines[i].bounds,
                line_index: i,
                distance: d.max(0.0),
            })
    }

    /// The text-free strip beside `from` in `direction`: it keeps `from`'s extent across the
    /// direction and runs to the nearest text it would hit, or to the frame edge.
    pub fn gap(&self, from: Rect, direction: Direction) -> Rect {
        let fb = self.frame_bounds;
        let strip = match direction {
            Direction::Right => {
                Rect::new(from.right(), from.y, (fb.right() - from.right()).max(0.0), from.height)
            }
            Direction::Left => Rect::new(fb.x, from.y, (from.x - fb.x).max(0.0), from.height),
            Direction::Below => {
                Rect::new(from.x, from.bottom(), from.width, (fb.bottom() - from.bottom()).max(0.0))
            }
            Direction::Above => Rect::new(from.x, fb.y, from.width, (from.y - fb.y).max(0.0)),
        };
        let mut gap = strip;
        for w in self.lines.iter().flat_map(|l| &l.words) {
            let Some(hit) = w.bounds.intersection(&strip) else { continue };
            // Ignore the anchor's own glyphs poking a hair into the strip.
            if hit.area() < 0.05 * w.bounds.area() {
                continue;
            }
            match direction {
                Direction::Right => gap.width = gap.width.min((w.bounds.x - gap.x).max(0.0)),
                Direction::Below => gap.height = gap.height.min((w.bounds.y - gap.y).max(0.0)),
                Direction::Left => {
                    let edge = w.bounds.right().min(strip.right()).max(gap.x);
                    gap = Rect::new(edge, gap.y, strip.right() - edge, gap.height);
                }
                Direction::Above => {
                    let edge = w.bounds.bottom().min(strip.bottom()).max(gap.y);
                    gap = Rect::new(gap.x, edge, gap.width, strip.bottom() - edge);
                }
            }
        }
        gap
    }

    /// Find `anchor` (best match under `opts`) and describe what lies in `direction` from it:
    /// "the value right of 'Email'", "the field below 'Password'". `None` when the anchor
    /// text is not found.
    pub fn relative(&self, anchor: &str, direction: Direction, opts: &FindOptions) -> Option<RelativeMatch> {
        let anchor = self.find(anchor, opts)?;
        Some(self.relative_to(anchor, direction))
    }

    /// Like [`relative`](Self::relative) for an anchor match already in hand (for example one
    /// of several from [`find_all`](Self::find_all)).
    pub fn relative_to(&self, anchor: TextMatch, direction: Direction) -> RelativeMatch {
        let neighbor = self.neighbor(anchor.line_index, anchor.start, anchor.end, direction);
        let from = anchor.bounds;
        let gap = self.gap(from, direction);
        let horizontal = matches!(direction, Direction::Left | Direction::Right);
        // A value or placeholder sits within a few line heights of its label; anything
        // farther is more likely unrelated text beyond an empty field.
        let reach = if horizontal { 8.0 * from.height } else { 3.0 * from.height };
        let click_point = match &neighbor {
            Some(n) if n.distance <= reach => n.bounds.center(),
            _ => {
                let (len, step) =
                    if horizontal { (gap.width, 4.0 * from.height) } else { (gap.height, 1.5 * from.height) };
                let d = step.min(len / 2.0);
                let c = from.center();
                match direction {
                    Direction::Right => Point::new(from.right() + d, c.y),
                    Direction::Left => Point::new(from.x - d, c.y),
                    Direction::Below => Point::new(c.x.min(from.x + 4.0 * from.height), from.bottom() + d),
                    Direction::Above => Point::new(c.x.min(from.x + 4.0 * from.height), from.y - d),
                }
            }
        };
        RelativeMatch { anchor, direction, neighbor, gap, click_point }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{find_best, find_in_lines};
    use std::time::Duration;

    fn line(t: &str, x: f64, y: f64, w: f64, h: f64) -> TextLine {
        TextLine::new(t, Rect::new(x, y, w, h), 1.0)
    }

    /// A small settings form: labels at x=20, values at x=200, one joined line, one empty field.
    fn form() -> TextIndex {
        let lines = vec![
            line("Account Settings", 20.0, 10.0, 200.0, 20.0),
            line("Name", 20.0, 50.0, 40.0, 13.0),
            line("Maria Jensen", 200.0, 50.0, 90.0, 13.0),
            line("Email maria@example.com", 20.0, 80.0, 230.0, 13.0),
            line("Password", 20.0, 110.0, 64.0, 13.0),
            line("Remember me", 20.0, 170.0, 90.0, 13.0),
            line("Sign In", 700.0, 110.0, 50.0, 13.0),
        ];
        TextIndex::from_lines(lines, Rect::new(0.0, 0.0, 800.0, 600.0))
    }

    #[test]
    fn find_agrees_with_the_linear_scan() {
        let idx = form();
        let queries =
            ["name", "Email", "maria", "Pasword", "Sign In", "settings", "zzz", "e", "", "ACCOUNT settings"];
        for opts in [
            FindOptions::exact(),
            FindOptions::default(),
            FindOptions::fuzzy(),
            FindOptions::fuzzy().whole_word(),
        ] {
            for q in queries {
                assert_eq!(idx.find_all(q, &opts), find_in_lines(idx.lines(), q, &opts), "{q:?} {opts:?}");
                assert_eq!(idx.find(q, &opts), find_best(idx.lines(), q, &opts));
            }
        }
        let region = FindOptions::default().in_region(Rect::new(0.0, 0.0, 100.0, 60.0));
        assert_eq!(idx.find_all("a", &region), find_in_lines(idx.lines(), "a", &region));
    }

    #[test]
    fn index_from_result_and_hit_testing() {
        let result = OcrResult {
            lines: form().lines().to_vec(),
            frame_bounds: Rect::new(0.0, 0.0, 800.0, 600.0),
            sequence: 1,
            elapsed: Duration::ZERO,
        };
        let idx = TextIndex::new(&result);
        assert_eq!(idx.frame_bounds(), result.frame_bounds);
        assert_eq!(idx.line_at(Point::new(30.0, 55.0)), Some(1));
        assert_eq!(idx.line_at(Point::new(500.0, 300.0)), None);
        // "Email maria@example.com": the second word starts 6/23 of the way along.
        assert_eq!(idx.word_at(Point::new(200.0, 85.0)), Some((3, 1)));
        assert_eq!(idx.lines_in(Rect::new(0.0, 40.0, 300.0, 30.0)), vec![1, 2]);
        assert_eq!(idx.nearest(Point::new(690.0, 140.0)), Some(6));
    }

    #[test]
    fn relative_lookups() {
        let idx = form();
        let opts = FindOptions::default().whole_word();
        // A value in its own line, right of the label.
        let r = idx.relative("Name", Direction::Right, &opts).unwrap();
        let n = r.neighbor.as_ref().unwrap();
        assert_eq!((n.text.as_str(), n.line_index), ("Maria Jensen", 2));
        assert_eq!(n.distance, 140.0);
        assert_eq!(r.gap, Rect::new(60.0, 50.0, 140.0, 13.0));
        // 140 pt is beyond 8 line heights: click a short way into the gap, not on the value.
        assert_eq!(r.click_point, Point::new(60.0 + 52.0, 56.5));
        // Label and value recognised as one line.
        let r = idx.relative("Email", Direction::Right, &opts).unwrap();
        let n = r.neighbor.as_ref().unwrap();
        assert_eq!((n.text.as_str(), n.line_index), ("maria@example.com", 3));
        assert!(n.bounds.contains(r.click_point));
        // And back again from the value.
        let r = idx.relative("maria@example.com", Direction::Left, &opts).unwrap();
        assert_eq!(r.neighbor.unwrap().text, "Email");
        // An empty field: the next text on the row is far away, so the click lands in the gap.
        let r = idx.relative("Password", Direction::Right, &opts).unwrap();
        assert_eq!(r.neighbor.as_ref().unwrap().text, "Sign In");
        assert_eq!(r.gap, Rect::new(84.0, 110.0, 616.0, 13.0));
        assert_eq!(r.click_point, Point::new(84.0 + 52.0, 116.5));
        // Below and above.
        let r = idx.relative("Password", Direction::Below, &opts).unwrap();
        assert_eq!(r.neighbor.as_ref().unwrap().text, "Remember me");
        assert_eq!(r.gap, Rect::new(20.0, 123.0, 64.0, 47.0));
        assert_eq!(r.click_point, Point::new(52.0, 123.0 + 19.5));
        let r = idx.relative("Name", Direction::Above, &opts).unwrap();
        assert_eq!(r.neighbor.unwrap().text, "Account Settings");
        // Nothing below the last line: the gap runs to the frame edge.
        let r = idx.relative("Remember me", Direction::Below, &opts).unwrap();
        assert!(r.neighbor.is_none());
        assert_eq!(r.gap.bottom(), 600.0);
        assert!(idx.relative("Nonexistent", Direction::Right, &opts).is_none());
    }

    #[test]
    fn snapping_finds_the_field_edge_in_pixels() {
        use cu_core::{Frame, PixelFormat};
        // 2x frame of the form: white, with a grey-bordered field at x 150..400 pt on the
        // "Password" row (y 105..128 pt) and one below "Remember me" (y 190..214 pt).
        let (w, h) = (1600usize, 1200usize);
        let mut data = vec![255u8; w * h * 4];
        let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize, v: u8| {
            for y in y0..y1 {
                for x in x0..x1 {
                    data[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(v);
                }
            }
        };
        fill(300, 210, 800, 256, 160);
        fill(303, 213, 797, 253, 255);
        fill(36, 380, 600, 428, 235); // a borderless field with a tinted background
        let frame = Frame::new(
            w as u32,
            h as u32,
            w * 4,
            PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, 800.0, 600.0),
            data,
        );
        let idx = form();
        let opts = FindOptions::default().whole_word();
        let mut r = idx.relative("Password", Direction::Right, &opts).unwrap();
        assert!(r.snap_to_edge(&frame));
        // Just inside the border at x = 150 pt, on the label's centre line.
        assert_eq!(r.click_point.y, 116.5);
        assert!((158.0..165.0).contains(&r.click_point.x), "{:?}", r.click_point);
        let mut r = idx.relative("Remember me", Direction::Below, &opts).unwrap();
        assert!(r.snap_to_edge(&frame));
        assert!((190.0..214.0).contains(&r.click_point.y), "{:?}", r.click_point);
        // A click already on a close neighbour is left alone; so is a gap with no edge in it.
        let mut r = idx.relative("Email", Direction::Right, &opts).unwrap();
        let before = r.click_point;
        assert!(!r.snap_to_edge(&frame));
        assert_eq!(r.click_point, before);
        let mut r = idx.relative("Sign In", Direction::Right, &opts).unwrap();
        assert!(!r.snap_to_edge(&frame));
    }
}
