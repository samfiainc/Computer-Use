//! Spans and errors.

use std::fmt;

use crate::path::ElementPath;

/// A byte range into the selector source.
///
/// Spans are location metadata, not part of a selector's meaning, so **all spans compare equal**:
/// two ASTs that differ only in where their nodes came from are `==`. Compare `start` / `end`
/// directly when the location itself matters.
#[derive(Debug, Clone, Copy, Default, Eq)]
pub struct Span {
    /// Byte offset of the first character.
    pub start: usize,
    /// Byte offset one past the last character.
    pub end: usize,
}

impl Span {
    /// A span covering `start..end`.
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// The smallest span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span { start: self.start.min(other.start), end: self.end.max(other.end) }
    }
}

impl PartialEq for Span {
    fn eq(&self, _: &Span) -> bool {
        true
    }
}

/// A selector that could not be parsed.
///
/// `Display` renders the message, the source with a caret line under the offending columns, and
/// a suggestion when one is available:
///
/// ```text
/// unknown pseudo-class `:enabeld` (column 7)
///   button:enabeld
///         ^^^^^^^^
///   help: did you mean `:enabled`?
/// ```
#[derive(Debug, Clone)]
pub struct ParseError {
    /// What is wrong, without location.
    pub message: String,
    /// Where in [`source`](Self::source) it is wrong.
    pub span: Span,
    /// How to fix it, when the parser can tell.
    pub suggestion: Option<String>,
    /// The full selector text that failed to parse.
    pub source: String,
}

impl ParseError {
    /// 1-based column (in characters, not bytes) where the problem starts.
    pub fn column(&self) -> usize {
        let start = self.span.start.min(self.source.len());
        self.source.char_indices().take_while(|&(i, _)| i < start).count() + 1
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const BEFORE: usize = 60;
        const AFTER: usize = 40;
        write!(f, "{} (column {})", self.message, self.column())?;
        if !self.source.is_empty() {
            let start = self.span.start.min(self.source.len());
            let end = self.span.end.clamp(start, self.source.len());
            let chars: Vec<(usize, char)> = self.source.char_indices().collect();
            let col = chars.iter().take_while(|&&(i, _)| i < start).count();
            let width = chars.iter().filter(|&&(i, _)| i >= start && i < end).count().max(1);
            // Show a window around the span so very long selectors stay readable.
            let from = col.saturating_sub(BEFORE);
            let to = (col + width + AFTER).min(chars.len());
            let shown: String = chars[from..to]
                .iter()
                .map(|&(_, c)| if c.is_whitespace() || c.is_control() { ' ' } else { c })
                .collect();
            let (lead, trail) = (if from > 0 { "…" } else { "" }, if to < chars.len() { "…" } else { "" });
            let pad = col - from + lead.chars().count();
            write!(
                f,
                "\n  {lead}{shown}{trail}\n  {}{}",
                " ".repeat(pad),
                "^".repeat(width.min(to - col + 1))
            )?;
        }
        if let Some(s) = &self.suggestion {
            write!(f, "\n  help: {s}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ParseError {}

/// A short description of one element, used to list the candidates of an ambiguous query.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateSummary {
    /// Where the element is.
    pub path: ElementPath,
    /// Role, label, identifier and frame, e.g. `AXButton "Save" #save @(300,400 80x30)`.
    pub description: String,
    /// A selector that matches only this element, when one could be generated.
    pub selector: Option<String>,
}

impl fmt::Display for CandidateSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {}", self.description, self.path)?;
        if let Some(s) = &self.selector {
            write!(f, " — use `{s}`")?;
        }
        Ok(())
    }
}

/// Why a query produced no usable result.
#[derive(Debug, Clone)]
pub enum QueryError {
    /// The selector text is malformed.
    Parse(ParseError),
    /// Nothing matched.
    NotFound {
        /// The selector, in canonical form.
        selector: String,
        /// A likely reason (e.g. a misspelled role), when one was found.
        hint: Option<String>,
    },
    /// `select_one` matched more than one element.
    Ambiguous {
        /// The selector, in canonical form.
        selector: String,
        /// Total number of matches.
        count: usize,
        /// The first few matches, in document order.
        candidates: Vec<CandidateSummary>,
    },
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Parse(e) => write!(f, "invalid selector: {e}"),
            QueryError::NotFound { selector, hint } => {
                write!(f, "no element matches `{selector}`")?;
                if let Some(h) = hint {
                    write!(f, " ({h})")?;
                }
                Ok(())
            }
            QueryError::Ambiguous { selector, count, candidates } => {
                write!(f, "`{selector}` is ambiguous: it matches {count} elements")?;
                for c in candidates {
                    write!(f, "\n  - {c}")?;
                }
                if *count > candidates.len() {
                    write!(f, "\n  - … and {} more", count - candidates.len())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueryError::Parse(e) => Some(e),
            _ => None,
        }
    }
}

impl From<ParseError> for QueryError {
    fn from(e: ParseError) -> Self {
        QueryError::Parse(e)
    }
}

impl From<QueryError> for cu_core::Error {
    fn from(e: QueryError) -> Self {
        match &e {
            QueryError::NotFound { .. } => cu_core::Error::NotFound(e.to_string()),
            QueryError::Parse(_) | QueryError::Ambiguous { .. } => {
                cu_core::Error::InvalidArgument(e.to_string())
            }
        }
    }
}

impl From<ParseError> for cu_core::Error {
    fn from(e: ParseError) -> Self {
        QueryError::Parse(e).into()
    }
}

/// Edit distance over characters, counting a swap of two adjacent characters as one edit
/// (optimal string alignment) — transpositions are the most common typo.
pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    if a.is_ascii() && b.is_ascii() {
        return alignment_distance(a.as_bytes(), b.as_bytes());
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    alignment_distance(&a, &b)
}

fn alignment_distance<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    const ON_STACK: usize = 3 * 32;
    let width = b.len() + 1;
    // Three rolling rows (two back, previous, current) in one buffer; short words stay off the heap.
    let mut stack = [0usize; ON_STACK];
    let mut heap = Vec::new();
    let buf: &mut [usize] = if 3 * width <= ON_STACK {
        &mut stack[..3 * width]
    } else {
        heap.resize(3 * width, 0);
        &mut heap
    };
    let (mut older, mut prev, mut cur) = (0, width, 2 * width);
    for (j, cell) in buf[prev..prev + width].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        buf[cur] = i;
        for j in 1..=b.len() {
            let substitution = buf[prev + j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = substitution.min(buf[prev + j] + 1).min(buf[cur + j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(buf[older + j - 2] + 1);
            }
            buf[cur + j] = best;
        }
        (older, prev, cur) = (prev, cur, older);
    }
    buf[prev + b.len()]
}

/// The candidate closest to `name`, if it is close enough to be a plausible typo.
pub(crate) fn closest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = (name.chars().count() / 3).max(1);
    candidates
        .into_iter()
        .map(|c| (edit_distance(name, c), c))
        .filter(|&(d, _)| d <= limit)
        .min_by_key(|&(d, _)| d)
        .map(|(_, c)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances() {
        for (a, b, d) in [
            ("", "", 0),
            ("abc", "", 3),
            ("", "abc", 3),
            ("save", "save", 0),
            ("save", "safe", 1),
            ("save", "saves", 1),
            ("titel", "title", 1),
            ("enabeld", "enabled", 1),
            ("kitten", "sitting", 3),
            ("ab", "ba", 1),
            ("abc", "cab", 2),
            ("é", "e", 1),
            ("naïve", "naive", 1),
            (
                "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz",
                "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxzy",
                1,
            ),
        ] {
            assert_eq!(edit_distance(a, b), d, "{a} / {b}");
            assert_eq!(edit_distance(b, a), d, "{b} / {a}");
        }
    }

    #[test]
    fn closest_respects_the_typo_budget() {
        let names = ["enabled", "disabled", "first", "last", "has", "not"];
        assert_eq!(closest("enabeld", names), Some("enabled"));
        assert_eq!(closest("frist", names), Some("first"));
        assert_eq!(closest("hsa", names), Some("has"));
        assert_eq!(closest("zzzzzz", names), None);
        assert_eq!(closest("x", names), None);
    }
}
