//! Case-insensitive glob patterns (`*` = any run of characters, `?` = exactly one).
//!
//! Patterns are compiled once when a policy is loaded. The common shapes (exact, prefix,
//! suffix, substring) are recognised and matched with plain string operations on a case-folded
//! copy of the candidate; [`PatternSet`] additionally checks all of its substring patterns in
//! one pass over the candidate.

/// A compiled, case-insensitive glob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    source: String,
    shape: Shape,
    tokens: Vec<Token>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    /// A literal character, already case-folded.
    Char(char),
    /// `?`
    One,
    /// `*`
    Many,
}

/// Fast paths for patterns that are a single literal with stars only at the ends. The literal
/// is stored case-folded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    /// `*`
    Any,
    Exact(String),
    /// `literal*`
    Prefix(String),
    /// `*literal`
    Suffix(String),
    /// `*literal*`
    Contains(String),
    /// Anything else: matched token by token.
    General,
}

/// Case-fold one character: its (first) Unicode lowercase character, with final sigma `ς`
/// folded to `σ` so a title spelled "οδος" still meets a pattern written "ΟΔΟΣ" — the same
/// folding cu-query's `~=` and cu-wait's `ContainsIgnoreCase` use.
#[inline]
fn fold(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        match c.to_lowercase().next().unwrap_or(c) {
            'ς' => 'σ',
            l => l,
        }
    }
}

/// Substring test tuned for the short needles and haystacks of app names and window titles,
/// where the set-up cost of a general-purpose searcher dominates.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    let mut from = 0;
    while let Some(offset) = haystack[from..].iter().position(|&b| b == first) {
        let after = from + offset + 1;
        if haystack[after..].starts_with(rest) {
            return true;
        }
        from = after;
    }
    false
}

const INLINE: usize = 160;

/// A case-folded copy of a candidate string, made without allocating when the text is already
/// lower-case or short enough to fit on the stack.
pub(crate) enum Folded<'a> {
    Borrowed(&'a str),
    Inline { buf: [u8; INLINE], len: usize },
    Heap(String),
}

impl<'a> Folded<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        if !text.bytes().any(|b| b.is_ascii_uppercase() || b >= 0x80) {
            return Folded::Borrowed(text);
        }
        let mut buf = [0u8; INLINE];
        let mut len = 0;
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            if byte < 0x80 {
                if len == INLINE {
                    return Folded::Heap(text.chars().map(fold).collect());
                }
                buf[len] = byte.to_ascii_lowercase();
                len += 1;
                at += 1;
                continue;
            }
            // `at` is always on a char boundary: ASCII bytes and whole chars are consumed.
            let Some(original) = text[at..].chars().next() else { break };
            let c = fold(original);
            let width = c.len_utf8();
            if len + width > INLINE {
                return Folded::Heap(text.chars().map(fold).collect());
            }
            c.encode_utf8(&mut buf[len..]);
            len += width;
            at += original.len_utf8();
        }
        Folded::Inline { buf, len }
    }

    pub(crate) fn as_str(&self) -> &str {
        match self {
            Folded::Borrowed(text) => text,
            // The buffer holds whole encoded chars only, so this cannot fail.
            Folded::Inline { buf, len } => std::str::from_utf8(&buf[..*len]).unwrap_or(""),
            Folded::Heap(text) => text,
        }
    }
}

impl Pattern {
    /// A glob that must match the whole candidate string.
    pub fn new(source: &str) -> Self {
        let mut tokens = Vec::with_capacity(source.len());
        for c in source.chars() {
            match c {
                '?' => tokens.push(Token::One),
                // Collapse runs of `*`; they are equivalent to one.
                '*' if tokens.last() == Some(&Token::Many) => {}
                '*' => tokens.push(Token::Many),
                c => tokens.push(Token::Char(fold(c))),
            }
        }
        Self::from_tokens(source, tokens)
    }

    /// Like [`Pattern::new`], except that a pattern without wildcards matches anywhere inside
    /// the candidate (`bank` behaves as `*bank*`). Used for window-title keyword lists.
    pub fn substring(source: &str) -> Self {
        if source.contains(['*', '?']) {
            return Self::new(source);
        }
        let mut tokens = vec![Token::Many];
        tokens.extend(source.chars().map(|c| Token::Char(fold(c))));
        if tokens.len() > 1 {
            tokens.push(Token::Many);
        }
        Self::from_tokens(source, tokens)
    }

    fn from_tokens(source: &str, tokens: Vec<Token>) -> Self {
        let literal = |tokens: &[Token]| -> Option<String> {
            tokens.iter().map(|t| if let Token::Char(c) = t { Some(*c) } else { None }).collect()
        };
        let shape = match tokens.as_slice() {
            [Token::Many] => Some(Shape::Any),
            [Token::Many, middle @ .., Token::Many] => literal(middle).map(Shape::Contains),
            [Token::Many, rest @ ..] => literal(rest).map(Shape::Suffix),
            [rest @ .., Token::Many] => literal(rest).map(Shape::Prefix),
            all => literal(all).map(Shape::Exact),
        }
        .unwrap_or(Shape::General);
        Self { source: source.to_string(), shape, tokens }
    }

    /// The pattern as written in the policy.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// True when the pattern has no wildcards (as written).
    pub fn is_literal(&self) -> bool {
        !self.source.contains(['*', '?'])
    }

    /// Whether `text` matches, ignoring case.
    pub fn matches(&self, text: &str) -> bool {
        self.matches_folded(Folded::new(text).as_str())
    }

    /// [`matches`](Self::matches) for text that is already case-folded.
    pub(crate) fn matches_folded(&self, text: &str) -> bool {
        match &self.shape {
            Shape::Any => true,
            Shape::Exact(literal) => text == literal,
            Shape::Prefix(literal) => text.starts_with(literal.as_str()),
            Shape::Suffix(literal) => text.ends_with(literal.as_str()),
            Shape::Contains(literal) => contains(text.as_bytes(), literal.as_bytes()),
            Shape::General => self.matches_tokens(text),
        }
    }

    fn matches_tokens(&self, text: &str) -> bool {
        let tokens = &self.tokens[..];
        let next_char = |at: usize| text[at..].chars().next();
        let (mut t, mut p) = (0usize, 0usize);
        // Where to resume after the most recent `*` fails to extend: (pattern index after the
        // star, text byte offset the star currently swallows up to).
        let mut backtrack: Option<(usize, usize)> = None;
        while let Some(c) = next_char(t) {
            match tokens.get(p) {
                Some(Token::Many) => {
                    backtrack = Some((p + 1, t));
                    p += 1;
                    continue;
                }
                Some(Token::One) => {
                    t += c.len_utf8();
                    p += 1;
                    continue;
                }
                Some(Token::Char(want)) if *want == fold(c) => {
                    t += c.len_utf8();
                    p += 1;
                    continue;
                }
                _ => {}
            }
            match backtrack {
                Some((resume_p, star_t)) => {
                    // Let the star swallow one more character and retry.
                    let swallowed = next_char(star_t).map_or(1, char::len_utf8);
                    backtrack = Some((resume_p, star_t + swallowed));
                    p = resume_p;
                    t = star_t + swallowed;
                }
                None => return false,
            }
        }
        tokens[p..].iter().all(|tok| *tok == Token::Many)
    }
}

/// A list of patterns matched together. Substring patterns (the bulk of title keyword lists)
/// are all tested in a single pass over the candidate.
#[derive(Debug, Clone)]
pub(crate) struct PatternSet {
    patterns: Vec<Pattern>,
    /// Indices of patterns that are not `Contains`.
    others: Vec<usize>,
    /// Case-folded literals of the `Contains` patterns with their pattern index, sorted by
    /// first byte.
    needles: Vec<(Box<[u8]>, usize)>,
    /// `needles[bucket[b]..bucket[b + 1]]` are the needles starting with byte `b`.
    bucket: Box<[u16; 257]>,
}

impl Default for PatternSet {
    fn default() -> Self {
        Self { patterns: Vec::new(), others: Vec::new(), needles: Vec::new(), bucket: Box::new([0; 257]) }
    }
}

impl PatternSet {
    pub(crate) fn new(sources: &[String], make: fn(&str) -> Pattern) -> Self {
        let mut set = Self { patterns: sources.iter().map(|s| make(s)).collect(), ..Self::default() };
        for (index, pattern) in set.patterns.iter().enumerate() {
            match &pattern.shape {
                // The bucket table indexes with u16; absurdly long lists fall back to `others`.
                Shape::Contains(literal)
                    if !literal.is_empty() && set.needles.len() < usize::from(u16::MAX) =>
                {
                    set.needles.push((literal.as_bytes().into(), index));
                }
                _ => set.others.push(index),
            }
        }
        // Stable, so needles sharing a first byte keep their policy order.
        set.needles.sort_by_key(|(needle, _)| needle[0]);
        for (needle, _) in &set.needles {
            set.bucket[usize::from(needle[0]) + 1] += 1;
        }
        for byte in 0..256 {
            set.bucket[byte + 1] += set.bucket[byte];
        }
        set
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// A pattern matching the case-folded `text`, if any.
    pub(crate) fn find(&self, text: &str) -> Option<&Pattern> {
        if let Some(&index) = self.others.iter().find(|&&i| self.patterns[i].matches_folded(text)) {
            return Some(&self.patterns[index]);
        }
        if self.needles.is_empty() {
            return None;
        }
        let bytes = text.as_bytes();
        for (at, &byte) in bytes.iter().enumerate() {
            let (from, to) = (self.bucket[usize::from(byte)], self.bucket[usize::from(byte) + 1]);
            if from == to {
                continue;
            }
            let rest = &bytes[at..];
            let candidates = &self.needles[usize::from(from)..usize::from(to)];
            if let Some((_, index)) = candidates.iter().find(|(needle, _)| rest.starts_with(needle)) {
                return Some(&self.patterns[*index]);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_table() {
        let cases: &[(&str, &str, bool)] = &[
            ("com.apple.Terminal", "com.apple.terminal", true),
            ("com.apple.Terminal", "com.apple.Terminal2", false),
            ("com.apple.*", "com.apple.Safari", true),
            ("com.apple.*", "org.mozilla.firefox", false),
            ("*", "", true),
            ("*", "anything", true),
            ("", "", true),
            ("", "x", false),
            ("?", "", false),
            ("?", "é", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("*bank*", "My Bank — Accounts", true),
            ("*bank*", "Banana", false),
            ("a*b*c", "aXXbYYc", true),
            ("a*b*c", "aXXbYY", false),
            ("a**c", "abc", true),
            ("*.example.com", "a.b.example.com", true),
            ("*.example.com", "example.com", false),
            ("ÜBER*", "überweisung", true),
            ("*aab", "aaaab", true),
            ("*a*a*a*b", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaac", false),
        ];
        for (pattern, text, want) in cases {
            assert_eq!(Pattern::new(pattern).matches(text), *want, "{pattern:?} vs {text:?}");
        }
    }

    #[test]
    fn substring_mode() {
        assert!(Pattern::substring("bank").matches("Riverside Bank - Log in"));
        assert!(!Pattern::substring("bank").matches("Notes"));
        // An explicit wildcard switches back to whole-string matching.
        assert!(!Pattern::substring("bank*").matches("My bank"));
        assert!(Pattern::substring("bank*").matches("Banking"));
        assert!(Pattern::substring("bank").is_literal());
        assert_eq!(Pattern::substring("bank").as_str(), "bank");
        assert!(Pattern::substring("Wire Transfer").matches("Confirm WIRE TRANSFER – Bank"));
        assert!(Pattern::substring("überweisung").matches("Neue ÜBERWEISUNG"));
    }

    #[test]
    fn shapes_agree_with_the_general_matcher() {
        let patterns = ["", "*", "abc", "abc*", "*abc", "*abc*", "a*c", "a?c", "**", "*a*b*", "é*", "*É"];
        let texts =
            ["", "abc", "ABC", "xabcx", "abcabc", "ac", "aXc", "é", "éa", "aé", "ab", "a b c", "xxabc"];
        for pattern in patterns {
            for make in [Pattern::new, Pattern::substring] {
                let compiled = make(pattern);
                for text in texts {
                    let folded = Folded::new(text);
                    assert_eq!(
                        compiled.matches(text),
                        compiled.matches_tokens(folded.as_str()),
                        "{pattern:?} ({:?}) vs {text:?}",
                        compiled.shape
                    );
                }
            }
        }
    }

    #[test]
    fn folding_handles_long_and_non_ascii_text() {
        assert!(matches!(Folded::new("already lower 123"), Folded::Borrowed(_)));
        assert!(matches!(Folded::new("Mixed Case — Dash"), Folded::Inline { .. }));
        assert_eq!(Folded::new("Mixed Case — DASH É").as_str(), "mixed case — dash é");
        let long = "Ä".repeat(INLINE);
        let folded = Folded::new(&long);
        assert!(matches!(folded, Folded::Heap(_)));
        assert_eq!(folded.as_str(), "ä".repeat(INLINE));
        // Exactly filling the inline buffer works; one byte more spills to the heap.
        assert!(matches!(Folded::new(&"A".repeat(INLINE)), Folded::Inline { len: INLINE, .. }));
        assert!(matches!(Folded::new(&"A".repeat(INLINE + 1)), Folded::Heap(_)));
    }

    #[test]
    fn final_sigma_cannot_dodge_a_pattern() {
        for pattern in ["ΤΡΑΠΕΖΑ ΟΔΟΣ", "*οδοσ*", "τραπεζα οδος"] {
            let p = Pattern::substring(pattern);
            for title in ["Τράπεζα ΟΔΟΣ", "ΤΡΑΠΕΖΑ ΟΔΟΣ — login", "τραπεζα οδος", "ΤΡΑΠΕΖΑ οδοσ"]
            {
                if title.contains('ά') {
                    continue; // accents are not folded by globs
                }
                assert!(p.matches(title), "{pattern:?} vs {title:?}");
            }
        }
    }

    #[test]
    fn pattern_sets_find_any_member() {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let titles =
            PatternSet::new(&list(&["bank", "sign in", "pay*", "Password", "b"]), Pattern::substring);
        let find = |text: &str| titles.find(Folded::new(text).as_str()).map(Pattern::as_str);
        // The earliest position wins, then list order.
        assert_eq!(find("Riverside Bank"), Some("bank"));
        assert_eq!(find("Hub"), Some("b"));
        assert_eq!(find("Please Sign In"), Some("sign in"));
        assert_eq!(find("Payments"), Some("pay*"));
        assert_eq!(find("Repayments"), None);
        assert_eq!(find("Reset PASSWORD now"), Some("Password"));
        assert_eq!(find("Notes"), None);
        assert_eq!(find(""), None);
        // Needles that share a first byte, and a needle at the very end.
        let set = PatternSet::new(&list(&["signal", "sign in", "end"]), Pattern::substring);
        assert_eq!(set.find("please sign in").map(Pattern::as_str), Some("sign in"));
        assert_eq!(set.find("the end").map(Pattern::as_str), Some("end"));
        assert_eq!(set.find("the en"), None);
        let apps = PatternSet::new(&list(&["com.apple.*", "Notes", "*helper"]), Pattern::new);
        assert!(apps.find("com.apple.safari").is_some());
        assert!(apps.find("notes").is_some());
        assert!(apps.find("notes 2").is_none());
        assert!(apps.find("some helper").is_some());
        assert!(PatternSet::default().is_empty() && PatternSet::default().find("x").is_none());
    }
}
