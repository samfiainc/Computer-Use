//! Token-count estimation without a tokenizer.
//!
//! Two estimators: [`chars_div4`], the classic "one token per four characters" rule, and
//! [`heuristic`], a single-pass scanner that approximates byte-pair tokenizers (cl100k / o200k /
//! Claude-style vocabularies) by counting word pieces, digit groups, punctuation clusters and
//! line breaks. Its rules were hand-calibrated against cl100k-style splits of short samples (see
//! the tests); it has not been validated against a real tokenizer on large outputs, so treat
//! budgets as approximate. `chars / 4` undercounts punctuation-dense formats (JSON, HTML) and
//! overcounts indentation-heavy ones.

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
}

/// `ceil(chars / 4)`.
#[inline]
pub fn chars_div4(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Lower,
    Upper,
    Digit,
    Space,
    Newline,
    Punct,
    Wide,
}

#[inline]
fn class(c: char) -> Class {
    match c {
        'a'..='z' => Class::Lower,
        'A'..='Z' => Class::Upper,
        '0'..='9' => Class::Digit,
        ' ' | '\t' => Class::Space,
        '\n' | '\r' => Class::Newline,
        c if c.is_ascii() => Class::Punct,
        _ => Class::Wide,
    }
}

/// Approximate BPE token count.
///
/// Rules: a letter run is one token per ~7 characters (camelCase humps split runs); a digit run
/// is one token per 3 digits; a punctuation run is one token per 3 characters (`":"`, `{"`, `"}`
/// are single tokens in common vocabularies); a single space before a word is free; a line break
/// together with the indentation after it is one token; other whitespace runs are one token;
/// non-ASCII characters are one token each (two for astral-plane symbols such as emoji).
pub fn heuristic(s: &str) -> usize {
    let mut tokens = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match class(c) {
            Class::Lower | Class::Upper => {
                // A word: optional leading capital, then lowercase; or an all-caps run.
                let mut len = 1usize;
                let first_upper = class(c) == Class::Upper;
                let mut all_upper = first_upper;
                while let Some(&n) = chars.peek() {
                    match class(n) {
                        Class::Lower => {
                            if all_upper && len > 1 {
                                // "HTMLParser": the run of caps ends before "Parser".
                                break;
                            }
                            all_upper = false;
                        }
                        Class::Upper if all_upper => {}
                        _ => break,
                    }
                    len += 1;
                    chars.next();
                }
                tokens += len.div_ceil(7);
            }
            Class::Digit => {
                let mut len = 1usize;
                while chars.next_if(|&n| class(n) == Class::Digit).is_some() {
                    len += 1;
                }
                tokens += len.div_ceil(3);
            }
            Class::Punct => {
                let mut len = 1usize;
                while chars.next_if(|&n| class(n) == Class::Punct).is_some() {
                    len += 1;
                }
                tokens += len.div_ceil(3);
            }
            Class::Space => {
                let mut len = 1usize;
                while chars.next_if(|&n| class(n) == Class::Space).is_some() {
                    len += 1;
                }
                // One space merges into the following word / number / symbol.
                let merges = len == 1 && chars.peek().is_some_and(|&n| class(n) != Class::Newline);
                if !merges {
                    tokens += 1;
                }
            }
            Class::Newline => {
                while chars.next_if(|&n| matches!(class(n), Class::Newline | Class::Space)).is_some() {}
                tokens += 1;
            }
            Class::Wide => tokens += if (c as u32) >= 0x1_0000 { 2 } else { 1 },
        }
    }
    tokens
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

    #[test]
    fn heuristic_matches_hand_counted_bpe() {
        // Reference counts are hand-derived cl100k-style splits of these strings.
        assert_eq!(heuristic(""), 0);
        assert_eq!(heuristic("hello world"), 2);
        assert_eq!(heuristic(r#"[12] button "Save""#), 7);
        assert_eq!(heuristic(r#"{"role":"button","label":"Save"}"#), 9);
        assert_eq!(heuristic("MockWindow"), 2);
        assert_eq!(heuristic("1234567"), 3);
        assert_eq!(heuristic("a\n    b"), 3);
        assert_eq!(heuristic("日本"), 2);
    }

    #[test]
    fn estimators_agree_roughly_on_prose() {
        let prose = "The quick brown fox jumps over the lazy dog while the agent waits for the page to load.";
        let (a, b) = (chars_div4(prose), heuristic(prose));
        assert!(a.abs_diff(b) * 3 <= a.max(b), "{a} vs {b}");
    }
}
