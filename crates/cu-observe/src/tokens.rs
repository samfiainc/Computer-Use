//! Token-count estimation without a tokenizer.
//!
//! Two estimators: [`chars_div4`], the classic "one token per four characters" rule, and
//! [`heuristic`], which approximates modern byte-pair tokenizers (cl100k / o200k-style
//! vocabularies) in one allocation-free pass.
//!
//! # How the heuristic works
//!
//! BPE tokenizers of the GPT-4 family first split text with a fixed regular expression — a word
//! with at most one leading non-letter (usually its space), a group of up to three digits, a run
//! of punctuation with an optional leading space and trailing line breaks, a run of line breaks,
//! a run of other whitespace — and only then merge bytes *inside* each piece. [`heuristic`]
//! reproduces that split exactly (minus the English-contraction special case) and charges each
//! piece its *expected* token count, in hundredths of a token, from a small cost model fitted to
//! real token counts:
//!
//! * a word is about one token, growing slowly with length; camelCase humps are charged
//!   separately (`AXStaticText` is three tokens); a word glued to punctuation (`.pdf`, `_name`)
//!   costs a little more than one after a space;
//! * a digit group is one token;
//! * a punctuation run of up to four characters is one token (`":"`, `"},{"`, `"\n`), longer
//!   runs about one token per two characters;
//! * a whitespace run of any length is one token, as is a run of line breaks; the single space
//!   before a word is free;
//! * non-ASCII text is charged by UTF-8 length.
//!
//! # Measured accuracy
//!
//! Calibrated offline against a byte-level BPE run with the Qwen2 merge table (a superset of
//! the cl100k vocabulary), counting each group of one to three digits as one token as cl100k
//! and o200k do. Total error by corpus (estimate vs. reference):
//!
//! | corpus | reference tokens | [`heuristic`] | [`chars_div4`] |
//! |---|---|---|---|
//! | rendered observations the model was fitted on (five formats) | 19.7k | −1.9% (worst single file −11.5%) | −27% |
//! | rendered observations of [`crate::fixtures::shapes`] (held out, 26 files) | 15.1k | −1.9% (worst file −7.2%) | — |
//! | raw accessibility trees as compact JSON | 82k | +0.7% | −25% |
//! | pretty-printed JSON | 47k | +0.3% | +43% |
//! | English prose / Markdown (fitted) | 39k | −2.6% | −7% |
//! | Markdown (held out) | 35k | −2.1% (worst file −5.1%) | −16% |
//! | Rust source (fitted) | 16k | +2.6% | −4% |
//! | Rust source (held out, 24 files) | 97k | +0.3% (worst file +2.5%) | +0.4% |
//!
//! Per rendered line the estimate is within one token of the reference 90–92% of the time (mean
//! absolute error 0.5 tokens). The largest misses are small flat-format outputs, whose role
//! names (`menubaritem`, `searchfield`) split into more pieces than an English word of the same
//! length, and long lines of source code shown as a value.
//!
//! Tokenizers that split numbers into single digits (Qwen, Llama-3-style vocabularies) count
//! 7–13% more tokens on these observations, because every mark index and coordinate costs more;
//! Anthropic's tokenizer is not available offline and was not measured. Treat a budget as
//! accurate to about ±5% for GPT-4-family tokenizers and leave 15% headroom otherwise.

use serde::{Deserialize, Serialize};

/// Which estimator to use for budgets and reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Estimator {
    /// `ceil(chars / 4)`.
    CharsDiv4,
    /// [`heuristic`].
    #[default]
    Heuristic,
}

impl Estimator {
    /// Estimate the token count of `s`.
    #[inline]
    pub fn estimate(self, s: &str) -> usize {
        match self {
            Estimator::CharsDiv4 => chars_div4(s),
            Estimator::Heuristic => heuristic(s),
        }
    }

    /// Estimate in hundredths of a token. Summing these over the lines of a text and rounding
    /// once avoids the per-line rounding error of summing [`Estimator::estimate`].
    #[inline]
    pub fn estimate_centi(self, s: &str) -> u64 {
        match self {
            Estimator::CharsDiv4 => s.chars().count() as u64 * 25,
            Estimator::Heuristic => heuristic_centi(s),
        }
    }
}

/// `ceil(chars / 4)`.
#[inline]
pub fn chars_div4(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

/// Approximate BPE token count; see the [module docs](self) for the model and its measured
/// error. Never zero for non-empty input.
pub fn heuristic(s: &str) -> usize {
    let centi = heuristic_centi(s);
    if centi == 0 {
        return 0;
    }
    (((centi + 50) / 100) as usize).max(1)
}

#[inline]
fn is_letter(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphabetic()
    } else {
        c.is_alphabetic()
    }
}

#[inline]
fn is_digit(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_digit()
    } else {
        c.is_numeric()
    }
}

#[inline]
fn is_space(c: char) -> bool {
    if c.is_ascii() {
        matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
    } else {
        c.is_whitespace()
    }
}

#[inline]
fn is_newline(c: char) -> bool {
    c == '\n' || c == '\r'
}

/// Punctuation and symbols: whatever is not a letter, digit or whitespace.
#[inline]
fn is_punct(c: char) -> bool {
    !is_space(c) && !is_letter(c) && !is_digit(c)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Lower,
    Upper,
    Capitalised,
}

/// Expected cost of one camelCase hump of `len` ASCII letters, in hundredths of a token.
#[inline]
fn hump_cost(case: Case, len: u64, lead_space: bool, first: bool) -> u64 {
    let over = |n: u64| len.saturating_sub(n);
    match case {
        Case::Lower if lead_space => 102 + 12 * over(9),
        Case::Lower if !first => 100 + 15 * over(6),
        Case::Lower if len <= 5 => 100,
        Case::Lower => 110 + 22 * over(8),
        Case::Upper if lead_space => 100 + 13 * over(3),
        Case::Upper if len <= 2 => 100 + 15 * over(1),
        Case::Upper => 115 + 15 * over(2),
        Case::Capitalised if lead_space => 106 + 10 * over(7),
        Case::Capitalised if !first => 100 + 12 * over(7),
        Case::Capitalised => (if len <= 3 { 100 } else { 112 }) + 12 * over(7),
    }
}

/// Cost of an ASCII word, split into camelCase humps (`AXStaticText` → `AX`, `Static`, `Text`;
/// `HTMLParser` → `HTML`, `Parser`).
fn ascii_word_cost(word: &[u8], lead_space: bool) -> u64 {
    let mut total = 0;
    let mut start = 0;
    let mut first = true;
    let mut flush = |from: usize, to: usize, first: &mut bool| {
        let hump = &word[from..to];
        let case = if hump.iter().all(u8::is_ascii_lowercase) {
            Case::Lower
        } else if hump.iter().all(u8::is_ascii_uppercase) {
            Case::Upper
        } else {
            Case::Capitalised
        };
        total += hump_cost(case, hump.len() as u64, lead_space && *first, *first);
        *first = false;
    };
    for i in 1..word.len() {
        let (a, b) = (word[i - 1], word[i]);
        let next_lower = word.get(i + 1).is_some_and(u8::is_ascii_lowercase);
        let boundary = b.is_ascii_uppercase() && (a.is_ascii_lowercase() || next_lower);
        if boundary {
            flush(start, i, &mut first);
            start = i;
        }
    }
    flush(start, word.len(), &mut first);
    total
}

/// [`heuristic`] in hundredths of a token, before rounding.
pub fn heuristic_centi(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut total = 0u64;
    let mut i = 0usize;
    // Decode the character starting at byte `at` (which is always a boundary).
    let char_at = |at: usize| -> Option<char> {
        let b = *bytes.get(at)?;
        if b < 0x80 {
            Some(b as char)
        } else {
            s[at..].chars().next()
        }
    };
    while i < n {
        let Some(c) = char_at(i) else { break };
        let c_len = c.len_utf8();
        // A word, optionally with one leading non-letter (its space, a quote, a dot).
        let lead = !is_letter(c) && !is_digit(c) && !is_newline(c);
        let word_start = if is_letter(c) {
            Some(i)
        } else if lead && char_at(i + c_len).is_some_and(is_letter) {
            Some(i + c_len)
        } else {
            None
        };
        if let Some(start) = word_start {
            let mut end = start;
            let mut ascii = true;
            while let Some(l) = char_at(end).filter(|&l| is_letter(l)) {
                ascii &= l.is_ascii();
                end += l.len_utf8();
            }
            let lead_space = start > i && c == ' ';
            let glued = start > i && !lead_space;
            let body = &bytes[start..end];
            total += if ascii {
                let lower = body.iter().all(u8::is_ascii_lowercase);
                ascii_word_cost(body, lead_space)
                    + if glued {
                        if lower {
                            20
                        } else {
                            55
                        }
                    } else {
                        0
                    }
            } else {
                100 + 40 * (body.len() as u64).saturating_sub(3) + if glued { 50 } else { 0 }
            };
            i = end;
            continue;
        }
        // Up to three digits.
        if is_digit(c) {
            let mut end = i;
            let mut count = 0u64;
            let mut ascii = true;
            while count < 3 {
                let Some(d) = char_at(end).filter(|&d| is_digit(d)) else { break };
                ascii &= d.is_ascii();
                end += d.len_utf8();
                count += 1;
            }
            total += if ascii { 100 } else { 100 * count };
            i = end;
            continue;
        }
        // A punctuation run with an optional leading space and trailing line breaks.
        let punct_start = if is_punct(c) {
            Some(i)
        } else if c == ' ' && char_at(i + 1).is_some_and(is_punct) {
            Some(i + 1)
        } else {
            None
        };
        if let Some(start) = punct_start {
            let mut end = start;
            let (mut narrow, mut wide) = (0u64, 0u64);
            while let Some(p) = char_at(end).filter(|&p| is_punct(p)) {
                if p.is_ascii() {
                    narrow += 1;
                } else {
                    wide += 1;
                }
                end += p.len_utf8();
            }
            while end < n && matches!(bytes[end], b'\n' | b'\r') {
                narrow += 1;
                end += 1;
            }
            total += 100 * wide
                + match narrow {
                    0 => 0,
                    1..=4 => 100,
                    5 => 115,
                    _ => 200 + 55 * (narrow - 6),
                };
            i = end;
            continue;
        }
        // Whitespace: everything up to the last line break is one token; what follows is another,
        // except that its final space belongs to the next word.
        let mut end = i;
        let mut after_newline = i;
        let mut last = i;
        while let Some(w) = char_at(end).filter(|&w| is_space(w)) {
            last = end;
            end += w.len_utf8();
            if is_newline(w) {
                after_newline = end;
            }
        }
        total += 100;
        i = if after_newline > i {
            after_newline
        } else if end < n && last > i {
            // Leave the final space for the word or symbol that follows.
            last
        } else {
            end
        };
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chars_div4_rounds_up() {
        assert_eq!(chars_div4(""), 0);
        assert_eq!(chars_div4("abc"), 1);
        assert_eq!(chars_div4("abcde"), 2);
        assert_eq!(chars_div4("éééé"), 1);
    }

    /// Reference counts come from the offline BPE run described in the module docs (digit
    /// groups counted cl100k-style).
    #[test]
    fn heuristic_tracks_reference_bpe_counts() {
        assert_eq!(heuristic(""), 0);
        for (text, reference) in [
            ("hello world", 2),
            (r#"[12] button "Save""#, 7),
            (r#"{"role":"button","label":"Save"}"#, 9),
            ("MockWindow", 2),
            ("1234567", 3),
            ("a\n    b", 4),
            ("The quick brown fox jumps over the lazy dog.", 10),
            ("AXStaticText", 3),
        ] {
            let got = heuristic(text);
            assert!(got.abs_diff(reference) <= 1, "{text:?}: estimated {got}, reference {reference}");
        }
        // Exact on the shapes renderers emit most.
        assert_eq!(heuristic("hello world"), 2);
        assert_eq!(heuristic(r#"{"role":"button","label":"Save"}"#), 9);
        assert_eq!(heuristic("1234567"), 3);
        assert_eq!(heuristic("    [12] button \"Save\"\n"), 8);
    }

    #[test]
    fn whitespace_and_unicode() {
        // Indentation of any width is one token; the last space joins the word.
        assert_eq!(heuristic_centi("        x"), 100 + 102);
        assert_eq!(heuristic_centi("\n\n"), 100);
        assert_eq!(heuristic_centi(" 7"), 200);
        assert_eq!(heuristic("…"), 1);
        assert!(heuristic("日本語のテキスト") >= 4);
        assert!(heuristic("🙂🙂") >= 2);
        // Never zero for non-empty input, and never panics on odd boundaries.
        for s in ["a", " ", "\t", "é", "'", "a\u{301}", " \n ", "x  ", "→ →", "١٢٣٤"] {
            assert!(heuristic(s) >= 1, "{s:?}");
        }
    }

    #[test]
    fn centi_sums_match_whole_text() {
        // Splitting at line breaks loses nothing: lines can be costed independently.
        let text = "window \"Documents\"\n  toolbar\n    [9] button \"Back\"\n    [10] button \"Forward\" (disabled)\n";
        let whole = heuristic_centi(text);
        let parts: u64 = text.split_inclusive('\n').map(heuristic_centi).sum();
        assert_eq!(whole, parts);
    }

    #[test]
    fn estimators_agree_roughly_on_prose() {
        let prose = "The quick brown fox jumps over the lazy dog while the agent waits for the page to load.";
        let (a, b) = (chars_div4(prose), heuristic(prose));
        assert!(a.abs_diff(b) * 3 <= a.max(b), "{a} vs {b}");
    }
}
