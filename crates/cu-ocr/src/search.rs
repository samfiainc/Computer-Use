//! Finding text in recognised lines: exact, case-insensitive and fuzzy (edit distance).
//! Platform-free; works on any `&[TextLine]`, including results from another recogniser.

use cu_core::{Point, Rect};
use serde::{Deserialize, Serialize};

use crate::layout::interpolate_span;
use crate::types::TextLine;

/// How the query is compared to recognised text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    /// Byte-for-byte substring.
    Exact,
    /// Substring, ignoring case.
    #[default]
    CaseInsensitive,
    /// Best-matching substring within an edit distance (case-insensitive). Tolerates OCR
    /// slips such as `0`/`O`, `l`/`I` or a dropped character.
    Fuzzy,
}

/// Options for [`find_in_lines`] / [`find_best`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FindOptions {
    pub mode: MatchMode,
    /// Fuzzy only: the most edits (insert / delete / substitute) allowed. `None` allows about
    /// one edit per three query characters, at least one.
    pub max_distance: Option<usize>,
    /// Require the match to start and end on word boundaries.
    pub whole_word: bool,
    /// Only consider lines intersecting this rectangle (global points).
    pub region: Option<Rect>,
    /// Ignore lines below this confidence.
    pub min_confidence: f32,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            mode: MatchMode::CaseInsensitive,
            max_distance: None,
            whole_word: false,
            region: None,
            min_confidence: 0.0,
        }
    }
}

impl FindOptions {
    pub fn exact() -> Self {
        Self { mode: MatchMode::Exact, ..Self::default() }
    }

    pub fn case_insensitive() -> Self {
        Self::default()
    }

    pub fn fuzzy() -> Self {
        Self { mode: MatchMode::Fuzzy, ..Self::default() }
    }

    pub fn whole_word(mut self) -> Self {
        self.whole_word = true;
        self
    }

    pub fn in_region(mut self, region: Rect) -> Self {
        self.region = Some(region);
        self
    }
}

/// How the match sits within its line; lower is a better match for a UI label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchFit {
    /// The match is the whole line (ignoring surrounding whitespace/punctuation).
    WholeLine,
    /// The match starts and ends on word boundaries.
    WholeWord,
    /// The match starts or ends inside a word.
    Partial,
}

/// One occurrence of the query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextMatch {
    /// The recognised text that matched (may differ from the query for fuzzy matches).
    pub text: String,
    /// The full line it was found in.
    pub line_text: String,
    /// Index into the searched lines.
    pub line_index: usize,
    /// Byte range of `text` within `line_text`.
    pub start: usize,
    pub end: usize,
    /// Bounds of the matched span in global points.
    pub bounds: Rect,
    /// Centre of `bounds`: where to click.
    pub click_point: Point,
    /// Edit distance between the query and `text` (0 for exact / case-insensitive).
    pub distance: usize,
    /// 1.0 for a perfect match, falling with each edit.
    pub similarity: f32,
    pub fit: MatchFit,
    /// The line's recognition confidence.
    pub confidence: f32,
}

/// The single best match, or `None`. Ranking: fewest edits, then whole-line over whole-word
/// over partial matches, then exact case, then higher confidence, then reading order.
pub fn find_best(lines: &[TextLine], query: &str, opts: &FindOptions) -> Option<TextMatch> {
    find_in_lines(lines, query, opts).into_iter().next()
}

/// Every non-overlapping match in `lines`, best first (see [`find_best`] for the ranking).
pub fn find_in_lines(lines: &[TextLine], query: &str, opts: &FindOptions) -> Vec<TextMatch> {
    let Some(q) = Query::new(query, opts) else { return Vec::new() };
    let mut out: Vec<(bool, TextMatch)> = Vec::new();
    let mut chars: Vec<(usize, char)> = Vec::new();
    let mut hay: Vec<char> = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        if !q.admits(line, opts) {
            continue;
        }
        chars.clear();
        chars.extend(line.text.char_indices());
        hay.clear();
        hay.extend(chars.iter().map(|&(_, c)| if q.fold { lower(c) } else { c }));
        q.match_line(line, li, &chars, &hay, opts, &mut out);
    }
    rank(out)
}

/// A prepared query: trimmed, folded when the mode ignores case, with its edit budget.
pub(crate) struct Query {
    /// The query as typed (trimmed).
    raw: Vec<char>,
    /// The query as compared: lower-cased unless the mode is exact.
    pub(crate) needle: Vec<char>,
    pub(crate) fold: bool,
    /// Edits allowed (0 unless fuzzy).
    pub(crate) max_distance: usize,
}

impl Query {
    /// `None` for an empty query.
    pub(crate) fn new(query: &str, opts: &FindOptions) -> Option<Self> {
        let raw: Vec<char> = query.trim().chars().collect();
        if raw.is_empty() {
            return None;
        }
        let fold = opts.mode != MatchMode::Exact;
        let needle: Vec<char> = if fold { raw.iter().map(|&c| lower(c)).collect() } else { raw.clone() };
        let max_distance = match opts.mode {
            MatchMode::Fuzzy => opts.max_distance.unwrap_or(((raw.len() + 1) / 3).max(1)),
            _ => 0,
        };
        Some(Self { raw, needle, fold, max_distance })
    }

    /// Whether `line` passes the confidence and region filters.
    pub(crate) fn admits(&self, line: &TextLine, opts: &FindOptions) -> bool {
        line.confidence >= opts.min_confidence && opts.region.map_or(true, |r| line.bounds.intersects(&r))
    }

    /// Append every match in one line. `chars` are the line's `(byte offset, char)` pairs and
    /// `hay` the same chars as compared (folded when `self.fold`).
    pub(crate) fn match_line(
        &self,
        line: &TextLine,
        line_index: usize,
        chars: &[(usize, char)],
        hay: &[char],
        opts: &FindOptions,
        out: &mut Vec<(bool, TextMatch)>,
    ) {
        let spans = if self.max_distance == 0 {
            substring_spans(hay, &self.needle)
        } else {
            fuzzy_spans(hay, &self.needle, self.max_distance)
        };
        for (cs, ce, distance) in spans {
            let byte = |ci: usize| chars.get(ci).map_or(line.text.len(), |&(b, _)| b);
            let (start, end) = (byte(cs), byte(ce));
            let fit = fit_of(&line.text, start, end);
            if opts.whole_word && fit == MatchFit::Partial {
                continue;
            }
            let text = &line.text[start..end];
            let case_exact = text.chars().eq(self.raw.iter().copied());
            let bounds = span_bounds(line, start, end);
            out.push((
                case_exact,
                TextMatch {
                    text: text.to_string(),
                    line_text: line.text.clone(),
                    line_index,
                    start,
                    end,
                    bounds,
                    click_point: bounds.center(),
                    distance,
                    similarity: 1.0 - distance as f32 / self.raw.len().max(1) as f32,
                    fit,
                    confidence: line.confidence,
                },
            ));
        }
    }
}

/// Order matches best first (see [`find_best`]).
pub(crate) fn rank(mut out: Vec<(bool, TextMatch)>) -> Vec<TextMatch> {
    out.sort_by(|(ca, a), (cb, b)| {
        a.distance
            .cmp(&b.distance)
            .then(a.fit.cmp(&b.fit))
            .then(cb.cmp(ca))
            .then(b.confidence.partial_cmp(&a.confidence).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.line_index.cmp(&b.line_index))
            .then(a.start.cmp(&b.start))
    });
    out.into_iter().map(|(_, m)| m).collect()
}

#[inline]
pub(crate) fn lower(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn fit_of(text: &str, start: usize, end: usize) -> MatchFit {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let inner_first = text[start..end].chars().next();
    let inner_last = text[start..end].chars().next_back();
    let boundary = |outside: Option<char>, inside: Option<char>| match (outside, inside) {
        (Some(o), Some(i)) => !(is_word_char(o) && is_word_char(i)),
        _ => true,
    };
    if !boundary(before, inner_first) || !boundary(after, inner_last) {
        return MatchFit::Partial;
    }
    let only_filler = |s: &str| s.chars().all(|c| !c.is_alphanumeric());
    if only_filler(&text[..start]) && only_filler(&text[end..]) {
        MatchFit::WholeLine
    } else {
        MatchFit::WholeWord
    }
}

/// Non-overlapping exact occurrences, as char index ranges.
fn substring_spans(hay: &[char], needle: &[char]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    if needle.len() > hay.len() {
        return out;
    }
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == *needle {
            out.push((i, i + needle.len(), 0));
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Approximate substring matching (Sellers' algorithm): for every end position the minimum
/// edit distance of `needle` against any substring ending there, with the substring start
/// tracked alongside. Returns non-overlapping spans with distance <= `max_d`, best first.
fn fuzzy_spans(hay: &[char], needle: &[char], max_d: usize) -> Vec<(usize, usize, usize)> {
    let (n, m) = (hay.len(), needle.len());
    // Column-wise DP over the needle: prev[i] = (distance, start) for needle[..i] vs hay[..j].
    let mut prev: Vec<(usize, usize)> = (0..=m).map(|i| (i, 0)).collect();
    let mut cur = prev.clone();
    let mut cands: Vec<(usize, usize, usize)> = Vec::new();
    for j in 1..=n {
        cur[0] = (0, j); // a match may start at any position
        for i in 1..=m {
            let sub = prev[i - 1].0 + usize::from(needle[i - 1] != hay[j - 1]);
            let del = prev[i].0 + 1; // skip a hay char
            let ins = cur[i - 1].0 + 1; // skip a needle char
            cur[i] = if sub <= del && sub <= ins {
                (sub, prev[i - 1].1)
            } else if del <= ins {
                (del, prev[i].1)
            } else {
                (ins, cur[i - 1].1)
            };
        }
        let (d, s) = cur[m];
        if d <= max_d && s < j {
            cands.push((s, j, d));
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    // Trim spans to not begin/end on whitespace, then pick the best non-overlapping ones.
    for c in &mut cands {
        while c.0 < c.1 && hay[c.0].is_whitespace() {
            c.0 += 1;
        }
        while c.1 > c.0 && hay[c.1 - 1].is_whitespace() {
            c.1 -= 1;
        }
    }
    cands.retain(|c| c.0 < c.1);
    // Prefer fewer edits, then spans closest to the query length, then leftmost.
    cands.sort_by_key(|&(s, e, d)| (d, (e - s).abs_diff(m), s));
    let mut taken: Vec<(usize, usize, usize)> = Vec::new();
    for c in cands {
        if taken.iter().all(|t| c.1 <= t.0 || c.0 >= t.1) {
            taken.push(c);
        }
    }
    taken
}

/// Bounds of bytes `start..end` of the line: union of the overlapped words' boxes, each
/// trimmed proportionally when the match covers only part of the word.
pub fn span_bounds(line: &TextLine, start: usize, end: usize) -> Rect {
    let mut acc: Option<Rect> = None;
    for w in &line.words {
        if w.end <= start || w.start >= end {
            continue;
        }
        let (s, e) = (start.max(w.start), end.min(w.end));
        let r = if s == w.start && e == w.end {
            w.bounds
        } else {
            interpolate_span(&w.text, w.bounds, s - w.start, e - w.start)
        };
        acc = Some(acc.map_or(r, |a| a.union(&r)));
    }
    acc.unwrap_or_else(|| interpolate_span(&line.text, line.bounds, start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines() -> Vec<TextLine> {
        vec![
            TextLine::new("Autosave enabled", Rect::new(0.0, 0.0, 160.0, 10.0), 1.0),
            TextLine::new("Save As...", Rect::new(0.0, 20.0, 100.0, 10.0), 1.0),
            TextLine::new("Save", Rect::new(200.0, 20.0, 40.0, 10.0), 1.0),
            TextLine::new("Subrnit order", Rect::new(0.0, 40.0, 130.0, 10.0), 0.5),
        ]
    }

    #[test]
    fn ranks_whole_line_first() {
        let ls = lines();
        let all = find_in_lines(&ls, "save", &FindOptions::default());
        let texts: Vec<_> = all.iter().map(|m| (m.line_index, m.fit)).collect();
        assert_eq!(texts, [(2, MatchFit::WholeLine), (1, MatchFit::WholeWord), (0, MatchFit::Partial)]);
        let best = find_best(&ls, "save", &FindOptions::default()).unwrap();
        assert_eq!(best.bounds, Rect::new(200.0, 20.0, 40.0, 10.0));
        assert_eq!(best.click_point, Point::new(220.0, 25.0));
        // Exact mode is case-sensitive.
        assert!(find_best(&ls, "save", &FindOptions::exact()).unwrap().line_index == 0);
        assert_eq!(find_in_lines(&ls, "SAVE", &FindOptions::exact()).len(), 0);
        // Whole word drops "Autosave".
        assert_eq!(find_in_lines(&ls, "save", &FindOptions::default().whole_word()).len(), 2);
    }

    #[test]
    fn substring_bounds_follow_words() {
        let ls = lines();
        // "As" is the second word of "Save As..." (10 chars over 100 pt; word "As..." at 5..10).
        let m = find_best(&ls, "As", &FindOptions::exact()).unwrap();
        assert_eq!((m.start, m.end), (5, 7));
        assert_eq!(m.bounds, Rect::new(50.0, 20.0, 20.0, 10.0));
        // Spanning two words.
        let m = find_best(&ls, "save enabled", &FindOptions::default()).unwrap();
        assert_eq!(m.text, "save enabled");
        assert_eq!(m.bounds.right(), 160.0);
    }

    #[test]
    fn fuzzy_tolerates_ocr_slips() {
        let ls = lines();
        assert!(find_best(&ls, "Submit", &FindOptions::default()).is_none());
        let m = find_best(&ls, "Submit", &FindOptions::fuzzy()).unwrap();
        assert_eq!(m.text, "Subrnit");
        assert_eq!(m.distance, 2);
        assert_eq!(m.fit, MatchFit::WholeWord);
        assert!(m.similarity > 0.6);
        // Respect the edit budget.
        let strict = FindOptions { max_distance: Some(1), ..FindOptions::fuzzy() };
        assert!(find_best(&ls, "Submit", &strict).is_none());
        // Exact text is distance 0 in fuzzy mode too.
        assert_eq!(find_best(&ls, "order", &FindOptions::fuzzy()).unwrap().distance, 0);
    }

    #[test]
    fn filters_region_and_confidence() {
        let ls = lines();
        let o = FindOptions { min_confidence: 0.9, ..FindOptions::fuzzy() };
        assert!(find_best(&ls, "Submit", &o).is_none());
        let o = FindOptions::default().in_region(Rect::new(190.0, 0.0, 100.0, 100.0));
        let all = find_in_lines(&ls, "save", &o);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].line_index, 2);
    }

    #[test]
    fn fuzzy_spans_unicode_and_edges() {
        let hay: Vec<char> = "Grüße aus Köln".chars().collect();
        let needle: Vec<char> = "koln".chars().collect();
        let folded: Vec<char> = hay.iter().map(|&c| lower(c)).collect();
        let spans = fuzzy_spans(&folded, &needle, 1);
        assert_eq!(spans[0], (10, 14, 1));
        assert!(fuzzy_spans(&folded, &needle, 0).is_empty());
        assert!(find_in_lines(&[], "x", &FindOptions::fuzzy()).is_empty());
        assert!(find_in_lines(&lines(), "  ", &FindOptions::default()).is_empty());
    }
}
