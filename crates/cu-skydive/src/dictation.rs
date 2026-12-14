//! Joins dictated chunks into natural text.
//!
//! The recognizer finalizes each chunk as if it were a complete sentence ("I think we should.")
//! even when the speaker only paused. Typing chunks verbatim produces "I think we should. Move
//! the meeting." This formatter holds back each chunk's closing period and decides when the
//! next chunk arrives: a quick continuation is joined lowercase ("I think we should move the
//! meeting"); a real gap gets the period and keeps the capital.

use std::time::{Duration, Instant};

/// Assembles dictated chunks. One per dictation session.
#[derive(Debug, Default)]
pub struct DictationFormatter {
    /// A closing period held back from the previous chunk.
    pending_period: bool,
    last: Option<Instant>,
}

impl DictationFormatter {
    /// Extra time beyond speaking the new chunk that still counts as continuing a sentence.
    const CONTINUE_WITHIN: Duration = Duration::from_millis(3_600);
    /// Rough speaking time per word, used to discount the new chunk's own duration.
    const PER_WORD: Duration = Duration::from_millis(420);

    /// Text to type for a newly finalized `chunk` (including any held-back punctuation and the
    /// separating space).
    pub fn push(&mut self, chunk: &str, now: Instant) -> String {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            return String::new();
        }
        let words = chunk.split_whitespace().count() as u32;
        let continues = self.pending_period
            && self.last.is_some_and(|last| {
                now.saturating_duration_since(last) <= Self::CONTINUE_WITHIN + Self::PER_WORD * words
            });
        let mut out = String::new();
        if let Some(_last) = self.last {
            if self.pending_period && !continues {
                out.push('.');
            }
            out.push(' ');
        }
        let (body, period) = match chunk.strip_suffix('.') {
            Some(body) if !body.ends_with('.') => (body, true),
            _ => (chunk, false),
        };
        if continues {
            out.push_str(&lowercase_first_word(body));
        } else {
            out.push_str(body);
        }
        self.pending_period = period;
        self.last = Some(now);
        out
    }

    /// Text that closes the session (a held-back period), resetting the formatter.
    pub fn finish(&mut self) -> String {
        let out = if self.pending_period { ".".to_owned() } else { String::new() };
        *self = Self::default();
        out
    }
}

/// Lowercase the first word unless it is "I" (or a contraction of it) or an acronym/name in
/// capitals ("NASA", "OK").
fn lowercase_first_word(text: &str) -> String {
    let first = text.split_whitespace().next().unwrap_or_default();
    let keep = first == "I"
        || first.starts_with("I'")
        || first.starts_with("I’")
        || (first.chars().filter(|c| c.is_alphabetic()).count() > 1
            && first.chars().filter(|c| c.is_alphabetic()).all(char::is_uppercase));
    if keep {
        return text.to_owned();
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_continuations_join_without_a_stray_period() {
        let start = Instant::now();
        let mut f = DictationFormatter::default();
        assert_eq!(f.push("I think we should.", start), "I think we should");
        assert_eq!(
            f.push("Move the meeting to Friday.", start + Duration::from_secs(4)),
            " move the meeting to Friday"
        );
        assert_eq!(f.finish(), ".");
    }

    #[test]
    fn real_gaps_start_new_sentences() {
        let start = Instant::now();
        let mut f = DictationFormatter::default();
        assert_eq!(f.push("Hello team.", start), "Hello team");
        assert_eq!(f.push("The build is green.", start + Duration::from_secs(12)), ". The build is green");
        assert_eq!(f.push("Is that OK?", start + Duration::from_secs(30)), ". Is that OK?");
        assert_eq!(f.push("Yes", start + Duration::from_secs(31)), " Yes");
        assert_eq!(f.finish(), "");
    }

    #[test]
    fn keeps_i_and_acronyms_capitalized() {
        let start = Instant::now();
        let mut f = DictationFormatter::default();
        f.push("So.", start);
        assert_eq!(f.push("I think so.", start + Duration::from_secs(2)), " I think so");
        assert_eq!(f.push("NASA said yes.", start + Duration::from_secs(4)), " NASA said yes");
        assert_eq!(f.push("Wait...", start + Duration::from_secs(5)), " wait...");
        assert_eq!(f.finish(), "");
        assert_eq!(f.push("", start), "");
    }
}
