//! Accuracy metrics for recognised text against rendered ground truth.

use cu_core::Rect;
use cu_ocr::TextLine;

use super::{iou, Placed};

/// Levenshtein distance over chars.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let sub = prev[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Totals over a set of ground-truth labels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Score {
    pub labels: usize,
    /// Labels for which any recognised word landed on the label.
    pub found: usize,
    /// Labels read back exactly (whitespace-normalised).
    pub exact: usize,
    pub chars: usize,
    pub char_errors: usize,
    pub words: usize,
    pub words_ok: usize,
    /// Sum over found labels of IoU between the recognised words' union and the ink box.
    pub iou_sum: f64,
    /// Recognised words that landed on no label (hallucinated or badly placed text).
    pub stray_words: usize,
}

impl Score {
    /// 1 - character error rate.
    pub fn char_accuracy(&self) -> f64 {
        1.0 - self.char_errors as f64 / self.chars.max(1) as f64
    }

    pub fn word_accuracy(&self) -> f64 {
        self.words_ok as f64 / self.words.max(1) as f64
    }

    pub fn recall(&self) -> f64 {
        self.found as f64 / self.labels.max(1) as f64
    }

    pub fn exact_rate(&self) -> f64 {
        self.exact as f64 / self.labels.max(1) as f64
    }

    pub fn mean_iou(&self) -> f64 {
        self.iou_sum / self.found.max(1) as f64
    }

    pub fn add(&mut self, o: &Score) {
        self.labels += o.labels;
        self.found += o.found;
        self.exact += o.exact;
        self.chars += o.chars;
        self.char_errors += o.char_errors;
        self.words += o.words;
        self.words_ok += o.words_ok;
        self.iou_sum += o.iou_sum;
        self.stray_words += o.stray_words;
    }
}

/// What was read at each label: the recognised words whose centre lies on the label's box,
/// left to right, joined with spaces — so a recognised line that merges two neighbouring
/// labels (table cells) or splits one still scores per label.
pub fn readings(placed: &[Placed], lines: &[TextLine]) -> (Vec<(String, Option<Rect>)>, usize) {
    let mut assigned: Vec<Vec<(f64, &str, Rect)>> = vec![Vec::new(); placed.len()];
    let mut stray = 0;
    for w in lines.iter().flat_map(|l| &l.words) {
        let c = w.bounds.center();
        // The label whose (slightly inflated) box contains the word centre; nearest centre
        // line wins when boxes of adjacent rows both contain it.
        let hit = placed
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let b = p.bounds;
                Rect::new(b.x - 3.0, b.y - 0.15 * b.height, b.width + 6.0, b.height * 1.3).contains(c)
            })
            .min_by(|(_, a), (_, b)| {
                (a.bounds.center().y - c.y).abs().total_cmp(&(b.bounds.center().y - c.y).abs())
            });
        match hit {
            Some((i, _)) => assigned[i].push((w.bounds.x, &w.text, w.bounds)),
            None => stray += 1,
        }
    }
    let out = assigned
        .into_iter()
        .map(|mut ws| {
            ws.sort_by(|a, b| a.0.total_cmp(&b.0));
            let text = ws.iter().map(|w| w.1).collect::<Vec<_>>().join(" ");
            let bounds = ws.iter().map(|w| w.2).reduce(|a, b| a.union(&b));
            (text, bounds)
        })
        .collect();
    (out, stray)
}

/// Score `lines` against the labels of `placed` selected by `keep`.
pub fn score(placed: &[Placed], lines: &[TextLine], keep: impl Fn(&Placed) -> bool) -> Score {
    let (read, stray) = readings(placed, lines);
    let mut s = Score { stray_words: stray, ..Score::default() };
    for (p, (got, bounds)) in placed.iter().zip(&read) {
        if !keep(p) {
            continue;
        }
        let want = squash(&p.text);
        let got = squash(got);
        s.labels += 1;
        s.chars += want.chars().count();
        s.char_errors += edit_distance(&want, &got).min(want.chars().count());
        let mut pool: Vec<&str> = got.split(' ').collect();
        for w in want.split(' ') {
            s.words += 1;
            if let Some(i) = pool.iter().position(|g| *g == w) {
                pool.swap_remove(i);
                s.words_ok += 1;
            }
        }
        if let Some(b) = bounds {
            s.found += 1;
            s.iou_sum += iou(b, &p.ink);
        }
        if want == got {
            s.exact += 1;
        }
    }
    s
}
