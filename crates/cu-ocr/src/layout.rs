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

/// Sort lines into column-aware reading order.
///
/// A recursive XY cut: wherever a set of lines can be split by a vertical strip of empty space
/// (at least ~1.5 line heights wide, with two or more lines on each side) the left part is
/// read before the right part — unless the two sides line up row by row, which marks a table
/// or a label/value form and keeps row order. Where no such strip exists the set is split at
/// its largest horizontal gap (which peels off full-width things like a menu bar or a footer)
/// and each part is tried again. Sets with no gaps at all fall back to
/// [`sort_reading_order`].
pub fn sort_reading_order_columns(lines: &mut [TextLine]) {
    // The cut is quadratic in the worst case; beyond any real screen fall back to rows.
    if lines.len() < 3 || lines.len() > 4000 {
        return sort_reading_order(lines);
    }
    let rects: Vec<Rect> = lines.iter().map(|l| l.bounds).collect();
    let order = column_order(&rects);
    let mut taken: Vec<Option<TextLine>> = lines.iter().cloned().map(Some).collect();
    for (dst, i) in lines.iter_mut().zip(order) {
        if let Some(l) = taken[i].take() {
            *dst = l;
        }
    }
}

/// The permutation of `rects` in column-aware reading order (see
/// [`sort_reading_order_columns`]).
pub fn column_order(rects: &[Rect]) -> Vec<usize> {
    let mut out = Vec::with_capacity(rects.len());
    let mut stack: Vec<Vec<usize>> = vec![(0..rects.len()).collect()];
    while let Some(mut set) = stack.pop() {
        if set.len() <= 1 {
            out.extend(set);
            continue;
        }
        let mut heights: Vec<f64> = set.iter().map(|&i| rects[i].height).collect();
        heights.sort_by(f64::total_cmp);
        let h = heights[heights.len() / 2].max(1.0);

        // 1. The widest valid column cut.
        set.sort_by(|&a, &b| rects[a].x.total_cmp(&rects[b].x));
        let mut best: Option<(f64, usize, f64)> = None;
        let mut reach = rects[set[0]].right();
        for k in 1..set.len() {
            let gap = rects[set[k]].x - reach;
            let wide = gap >= (1.5 * h).max(10.0) && best.map_or(true, |(g, ..)| gap > g);
            if wide && k >= 2 && set.len() - k >= 2 && !rows_line_up(rects, &set[..k], &set[k..]) {
                best = Some((gap, k, reach + gap / 2.0));
            }
            reach = reach.max(rects[set[k]].right());
        }
        if let Some((_, k, cut_x)) = best {
            // A single row across the top with items on both sides of the cut (menu bar,
            // toolbar, table header) belongs to neither column: peel it off first.
            if let Some(n) = header_row(rects, &mut set, cut_x, h) {
                let rest = set.split_off(n);
                stack.push(rest);
                stack.push(set);
                continue;
            }
            set.sort_by(|&a, &b| rects[a].x.total_cmp(&rects[b].x));
            let right = set.split_off(k);
            stack.push(right);
            stack.push(set);
            continue;
        }

        // 2. The largest horizontal gap.
        set.sort_by(|&a, &b| rects[a].y.total_cmp(&rects[b].y));
        let mut best: Option<(f64, usize)> = None;
        let mut reach = rects[set[0]].bottom();
        for k in 1..set.len() {
            let gap = rects[set[k]].y - reach;
            if gap > 0.0 && best.map_or(true, |(g, _)| gap > g) {
                best = Some((gap, k));
            }
            reach = reach.max(rects[set[k]].bottom());
        }
        match best {
            // Only gaps wider than a normal line gap can free up a column cut below them;
            // tighter stacks are plain rows.
            Some((gap, k)) if gap >= 0.5 * h => {
                let below = set.split_off(k);
                stack.push(below);
                stack.push(set);
            }
            _ => out.extend(row_order(rects, set)),
        }
    }
    out
}

/// Sorts `set` top to bottom and returns how many leading lines form a header: a single row
/// with lines on both sides of `cut_x`, separated from what follows by at least a line height
/// `h` of empty space (first lines of two columns that merely start level are closer than that
/// to their own second lines).
fn header_row(rects: &[Rect], set: &mut [usize], cut_x: f64, h: f64) -> Option<usize> {
    set.sort_by(|&a, &b| rects[a].y.total_cmp(&rects[b].y));
    let mut reach = rects[set[0]].bottom();
    let mut tallest = rects[set[0]].height;
    let n = (1..set.len()).find(|&k| {
        let r = rects[set[k]];
        if r.y > reach {
            return true;
        }
        reach = reach.max(r.bottom());
        tallest = tallest.max(r.height);
        false
    })?;
    let band = &set[..n];
    let single_row = reach - rects[band[0]].y <= 1.25 * tallest;
    let detached = rects[set[n]].y - reach >= h;
    let left = band.iter().any(|&i| rects[i].x < cut_x);
    let right = band.iter().any(|&i| rects[i].x >= cut_x);
    (single_row && detached && left && right).then_some(n)
}

/// Whether most lines of the smaller side sit on the same baseline as a line of the other
/// side: the signature of a table or form rather than independent columns.
fn rows_line_up(rects: &[Rect], a: &[usize], b: &[usize]) -> bool {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let aligned = small
        .iter()
        .filter(|&&i| {
            let r = rects[i];
            large.iter().any(|&j| {
                let o = rects[j];
                (r.center().y - o.center().y).abs() <= 0.25 * r.height.min(o.height)
            })
        })
        .count();
    aligned as f64 >= 0.6 * small.len() as f64
}

/// Row-major order of `set` (same rule as [`sort_reading_order`]).
fn row_order(rects: &[Rect], mut set: Vec<usize>) -> Vec<usize> {
    set.sort_by(|&a, &b| rects[a].y.total_cmp(&rects[b].y));
    let mut keyed: Vec<(usize, usize)> = Vec::with_capacity(set.len());
    let mut row = 0usize;
    let mut band = rects[set[0]];
    for &i in &set {
        let b = rects[i];
        let min_h = b.height.min(band.height).max(f64::EPSILON);
        if vertical_overlap(&b, &band) >= 0.5 * min_h {
            let top = band.y.min(b.y);
            band = Rect::new(band.x, top, band.width, band.bottom().max(b.bottom()) - top);
        } else {
            row += 1;
            band = b;
        }
        keyed.push((row, i));
    }
    keyed.sort_by(|&(ra, a), &(rb, b)| ra.cmp(&rb).then(rects[a].x.total_cmp(&rects[b].x)));
    keyed.into_iter().map(|(_, i)| i).collect()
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

    fn texts(lines: &[TextLine]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn columns_sidebar_then_content_with_full_width_header() {
        // Menu bar across the top, a sidebar at 24 pt pitch, content at 20 pt pitch.
        let mut lines = vec![line("File", 10.0, 4.0, 30.0, 13.0), line("Help", 400.0, 4.0, 30.0, 13.0)];
        for i in 0..6 {
            lines.push(line(&format!("side{i}"), 16.0, 50.0 + 24.0 * i as f64, 60.0, 13.0));
        }
        for i in 0..7 {
            lines.push(line(&format!("body{i}"), 240.0, 56.0 + 20.0 * i as f64, 300.0, 13.0));
        }
        lines.reverse();
        let mut rows = lines.clone();
        sort_reading_order_columns(&mut lines);
        assert_eq!(
            texts(&lines),
            [
                "File", "Help", "side0", "side1", "side2", "side3", "side4", "side5", "body0", "body1",
                "body2", "body3", "body4", "body5", "body6"
            ]
        );
        // Row order interleaves the two columns.
        sort_reading_order(&mut rows);
        assert_eq!(&texts(&rows)[2..5], ["side0", "body0", "side1"]);
    }

    #[test]
    fn columns_keep_tables_and_forms_in_row_order() {
        let mut lines = Vec::new();
        for (r, name) in ["Name", "alpha.rs", "beta.rs", "gamma.rs"].iter().enumerate() {
            let y = 20.0 + 18.0 * r as f64;
            lines.push(line(name, 10.0, y, 70.0, 12.0));
            lines.push(line(&format!("size{r}"), 200.0, y + 0.5, 40.0, 12.0));
            lines.push(line(&format!("date{r}"), 400.0, y, 80.0, 12.0));
        }
        lines.reverse();
        sort_reading_order_columns(&mut lines);
        assert_eq!(&texts(&lines)[..6], ["Name", "size0", "date0", "alpha.rs", "size1", "date1"]);
    }

    #[test]
    fn columns_two_text_columns_and_degenerate_inputs() {
        let mut lines = Vec::new();
        for i in 0..5 {
            lines.push(line(&format!("L{i}"), 20.0, 10.0 + 18.0 * i as f64, 250.0, 13.0));
            lines.push(line(&format!("R{i}"), 300.0, 19.0 + 18.0 * i as f64, 250.0, 13.0));
        }
        sort_reading_order_columns(&mut lines);
        assert_eq!(texts(&lines), ["L0", "L1", "L2", "L3", "L4", "R0", "R1", "R2", "R3", "R4"]);
        let mut none: Vec<TextLine> = Vec::new();
        sort_reading_order_columns(&mut none);
        let mut same = vec![line("a", 0.0, 0.0, 10.0, 10.0); 5];
        sort_reading_order_columns(&mut same);
        assert_eq!(same.len(), 5);
        assert_eq!(column_order(&[]), Vec::<usize>::new());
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
