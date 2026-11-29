//! Cheap fuzzy text matching, tolerant of OCR noise and case / punctuation differences.

/// Lowercase alphanumerics only, whitespace collapsed to single spaces.
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.extend(c.to_lowercase());
        } else {
            space = true;
        }
    }
    out
}

/// Whether [`normalize`] would give the same string for `a` and `b`, without building either.
pub fn normalized_eq(a: &str, b: &str) -> bool {
    /// The characters `normalize` would emit, one at a time.
    fn stream(s: &str) -> impl Iterator<Item = char> + '_ {
        let mut space = false;
        let mut started = false;
        s.chars().flat_map(move |c| {
            let mut out = [None, None, None, None];
            if c.is_alphanumeric() {
                let mut i = 0;
                if space && started {
                    out[0] = Some(' ');
                    i = 1;
                }
                space = false;
                started = true;
                // Lowercasing can expand to up to three characters.
                for (slot, l) in out[i..].iter_mut().zip(c.to_lowercase()) {
                    *slot = Some(l);
                }
            } else {
                space = true;
            }
            out.into_iter().flatten()
        })
    }
    stream(a).eq(stream(b))
}

/// Sorted character bigrams of each word (single-character words count as one gram), so grams
/// never span a word boundary.
fn bigrams(s: &str) -> Vec<(char, char)> {
    let mut v = Vec::with_capacity(s.len());
    for word in s.split(' ') {
        let chars: Vec<char> = word.chars().collect();
        match chars.len() {
            0 => {}
            1 => v.push((chars[0], '\0')),
            _ => v.extend(chars.windows(2).map(|w| (w[0], w[1]))),
        }
    }
    v.sort_unstable();
    v
}

/// Count of shared bigrams between two sorted bigram multisets.
fn shared(a: &[(char, char)], b: &[(char, char)]) -> usize {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                n += 1;
                i += 1;
                j += 1;
            }
        }
    }
    n
}

/// Dice coefficient over character bigrams of the normalised strings, `0.0..=1.0`.
pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (normalize(a), normalize(b));
    if a.is_empty() || b.is_empty() {
        return if a == b { 1.0 } else { 0.0 };
    }
    if a == b {
        return 1.0;
    }
    let (ba, bb) = (bigrams(&a), bigrams(&b));
    2.0 * shared(&ba, &bb) as f64 / (ba.len() + bb.len()) as f64
}

/// Fraction of `needle`'s bigrams found in `haystack`, `0.0..=1.0`. High when `needle` is a
/// (possibly misread) substring of `haystack`.
pub fn coverage(needle: &str, haystack: &str) -> f64 {
    Prepared::new(needle).coverage_in(&Prepared::new(haystack))
}

/// A string normalised and split into bigrams once, for repeated comparisons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    norm: String,
    grams: Vec<(char, char)>,
}

impl Prepared {
    pub fn new(s: &str) -> Self {
        let norm = normalize(s);
        let grams = bigrams(&norm);
        Self { norm, grams }
    }

    /// [`coverage`] of `self` (the needle) in `haystack`.
    pub fn coverage_in(&self, haystack: &Prepared) -> f64 {
        if self.norm.is_empty() || haystack.norm.contains(&self.norm) {
            return 1.0;
        }
        if self.grams.is_empty() {
            return 0.0;
        }
        shared(&self.grams, &haystack.grams) as f64 / self.grams.len() as f64
    }
}

#[cfg(test)]
mod normalized_eq_tests {
    use super::*;

    #[test]
    fn agrees_with_normalize() {
        let samples =
            ["Save As…", "save  as", " SAVE-AS ", "Save", "", "  ", "İstanbul", "ǅ x", "a1 b2", "A1B2", "x"];
        for a in samples {
            for b in samples {
                assert_eq!(normalized_eq(a, b), normalize(a) == normalize(b), "{a:?} vs {b:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises() {
        assert_eq!(normalize("  Save As…  "), "save as");
        assert_eq!(normalize("File-Name.txt"), "file name txt");
    }

    #[test]
    fn similarity_and_coverage() {
        assert_eq!(similarity("Save", "save"), 1.0);
        assert!(similarity("Downloads", "Downloacls") > 0.6);
        assert!(similarity("Cancel", "Delete") < 0.3);
        assert_eq!(coverage("Send", "Send message"), 1.0);
        assert!(coverage("Sencl", "Send message now") >= 0.5);
        assert!(coverage("Unrelated", "Send message") < 0.3);
        assert_eq!(similarity("", ""), 1.0);
        assert_eq!(coverage("x", "x"), 1.0);
    }
}
