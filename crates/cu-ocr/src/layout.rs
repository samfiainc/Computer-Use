//! Reading order, word splitting and paragraph grouping. Platform-free.

use std::cmp::Ordering;

use cu_core::Rect;

use crate::types::{TextBlock, TextLine, TextWord};

/// Byte ranges of whitespace-separated words in `text`.
pub fn word_ranges(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut start: Option<usize> = None;
    let mut chars = text.char_indices().chain(std::iter::once((text.len(), ' ')));
    std::iter::from_fn(move || {
        for (i, c) in chars.by_ref() {
            match (c.is_whitespace(), start) {
                (false, None) => start = Some(i),
                (true, Some(s)) => {
                    start = None;
                    return Some((s, i));
                }
                _ => {}
            }
        }
        None
    })
}

/// The horizontal slice of `bounds` occupied by bytes `start..end` of `text`, estimated by
/// character count (good for proportional UI fonts at word granularity).
pub fn interpolate_span(text: &str, bounds: Rect, start: usize, end: usize) -> Rect {
    let total = text.chars().count().max(1) as f64;
    let before = text[..start].chars().count() as f64;
    let len = text[start..end].chars().count() as f64;
    Rect::new(bounds.x + bounds.width * before / total, bounds.y, bounds.width * len / total, bounds.height)
}

/// Words with boxes interpolated along the line box.
pub fn interpolate_words(text: &str, bounds: Rect) -> Vec<TextWord> {
    word_ranges(text)
        .map(|(s, e)| TextWord {
            text: text[s..e].to_string(),
            bounds: interpolate_span(text, bounds, s, e),
            start: s,
            end: e,
            measured: false,
        })
        .collect()
}

fn vertical_overlap(a: &Rect, b: &Rect) -> f64 {
    (a.bottom().min(b.bottom()) - a.y.max(b.y)).max(0.0)
}

/// Sort lines into reading order: rows top to bottom (lines whose vertical extents overlap by
/// at least half the shorter height share a row), left to right within a row.
pub fn sort_reading_order(lines: &mut [TextLine]) {
    if lines.len() < 2 {
        return;
    }
    lines.sort_by(|a, b| a.bounds.y.partial_cmp(&b.bounds.y).unwrap_or(Ordering::Equal));
    // Assign row ids greedily from the top.
    let mut rows: Vec<usize> = Vec::with_capacity(lines.len());
    let mut row = 0usize;
    let mut band = lines[0].bounds;
    rows.push(0);
    for l in &lines[1..] {
        let b = l.bounds;
        let min_h = b.height.min(band.height).max(f64::EPSILON);
        if vertical_overlap(&b, &band) >= 0.5 * min_h {
            band = Rect::new(
                band.x,
                band.y.min(b.y),
                band.width,
                band.bottom().max(b.bottom()) - band.y.min(b.y),
            );
        } else {
            row += 1;
            band = b;
        }
        rows.push(row);
    }
    let mut keyed: Vec<(usize, TextLine)> = rows.into_iter().zip(lines.iter().cloned()).collect();
    keyed.sort_by(|(ra, a), (rb, b)| {
        ra.cmp(rb).then(a.bounds.x.partial_cmp(&b.bounds.x).unwrap_or(Ordering::Equal))
    });
    for (dst, (_, l)) in lines.iter_mut().zip(keyed) {
        *dst = l;
    }
}

/// Group lines (assumed in reading order) into paragraph-like blocks: lines stacked in the
/// same column with similar heights and at most ~one line of gap between them.
pub fn group_blocks(lines: &[TextLine]) -> Vec<TextBlock> {
    let n = lines.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| lines[a].bounds.y.partial_cmp(&lines[b].bounds.y).unwrap_or(Ordering::Equal));
    for (k, &i) in order.iter().enumerate() {
        let a = lines[i].bounds;
        for &j in &order[k + 1..] {
            let b = lines[j].bounds;
            let h = a.height.max(b.height).max(f64::EPSILON);
            let gap = b.y - a.bottom();
            if gap > 1.2 * h {
                break; // sorted by top: nothing further down can join `a`
            }
            let same_row = vertical_overlap(&a, &b) >= 0.5 * a.height.min(b.height);
            let similar = a.height.max(b.height) <= 1.6 * a.height.min(b.height).max(f64::EPSILON);
            let h_overlap = a.x < b.right() && b.x < a.right();
            let left_aligned = (a.x - b.x).abs() <= h;
            if !same_row && gap >= -0.3 * h && similar && (h_overlap || left_aligned) {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj {
                    parent[ri.max(rj)] = ri.min(rj);
                }
            }
        }
    }
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut slot = vec![usize::MAX; n];
    for i in 0..n {
        let r = find(&mut parent, i);
        if slot[r] == usize::MAX {
            slot[r] = groups.len();
            groups.push((r, Vec::new()));
        }
        groups[slot[r]].1.push(i);
    }
    groups
        .into_iter()
        .map(|(_, idx)| {
            let bounds = idx.iter().fold(Rect::default(), |acc, &i| acc.union(&lines[i].bounds));
            let text = idx.iter().map(|&i| lines[i].text.as_str()).collect::<Vec<_>>().join("\n");
            TextBlock { bounds, lines: idx, text }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(t: &str, x: f64, y: f64, w: f64, h: f64) -> TextLine {
        TextLine::new(t, Rect::new(x, y, w, h), 1.0)
    }

    #[test]
    fn words_and_interpolation() {
        let ranges: Vec<_> = word_ranges("  ab  cde f ").collect();
        assert_eq!(ranges, [(2, 4), (6, 9), (10, 11)]);
        assert_eq!(word_ranges("").count(), 0);
        let words = interpolate_words("ab cd", Rect::new(10.0, 0.0, 50.0, 10.0));
        assert_eq!(words.len(), 2);
        assert_eq!(words[1].text, "cd");
        assert_eq!(words[1].bounds, Rect::new(40.0, 0.0, 20.0, 10.0));
        // Multi-byte text: ranges are byte offsets, interpolation counts chars.
        let w = interpolate_words("héllo wörld", Rect::new(0.0, 0.0, 110.0, 10.0));
        assert_eq!(&"héllo wörld"[w[1].start..w[1].end], "wörld");
        assert_eq!(w[1].bounds.x, 60.0);
    }

    #[test]
    fn reading_order_rows_then_columns() {
        let mut lines = vec![
            line("right", 300.0, 101.0, 50.0, 12.0),
            line("below", 10.0, 130.0, 50.0, 12.0),
            line("left", 10.0, 103.0, 50.0, 12.0),
            line("title", 10.0, 50.0, 80.0, 20.0),
        ];
        sort_reading_order(&mut lines);
        let order: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(order, ["title", "left", "right", "below"]);
    }

    #[test]
    fn blocks_group_paragraphs_and_split_columns() {
        let lines = vec![
            line("Heading", 10.0, 10.0, 200.0, 30.0),
            line("para one line one", 10.0, 60.0, 300.0, 14.0),
            line("side column", 600.0, 60.0, 100.0, 14.0),
            line("para one line two", 10.0, 78.0, 280.0, 14.0),
            line("side two", 600.0, 78.0, 90.0, 14.0),
            line("para two", 10.0, 140.0, 200.0, 14.0),
        ];
        let blocks = group_blocks(&lines);
        let texts: Vec<_> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(
            texts,
            ["Heading", "para one line one\npara one line two", "side column\nside two", "para two"]
        );
        assert_eq!(blocks[1].bounds, Rect::new(10.0, 60.0, 300.0, 32.0));
    }
}
