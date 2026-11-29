//! Case-insensitive glob patterns (`*` = any run of characters, `?` = exactly one).
//!
//! Patterns are compiled once when a policy is loaded; matching allocates nothing.

/// A compiled, case-insensitive glob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    source: String,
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

#[inline]
fn fold(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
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
        Self { source: source.to_string(), tokens }
    }

    /// Like [`Pattern::new`], except that a pattern without wildcards matches anywhere inside
    /// the candidate (`bank` behaves as `*bank*`). Used for window-title keyword lists.
    pub fn substring(source: &str) -> Self {
        if source.contains(['*', '?']) {
            return Self::new(source);
        }
        let mut pattern = Self::new(source);
        pattern.tokens.insert(0, Token::Many);
        pattern.tokens.push(Token::Many);
        pattern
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

/// True if any pattern matches.
pub(crate) fn any_match<'p>(patterns: &'p [Pattern], text: &str) -> Option<&'p Pattern> {
    patterns.iter().find(|p| p.matches(text))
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
    }
}
