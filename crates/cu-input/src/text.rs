//! Splitting text into keyboard events.
//!
//! Text is sent as Unicode payloads on keyboard events (`CGEventKeyboardSetUnicodeString`),
//! at most [`MAX_UNICODE_UNITS`](crate::event::MAX_UNICODE_UNITS) UTF-16 units each. Chunks
//! break only between grapheme clusters, so an emoji with skin tone or a ZWJ family, a flag, or
//! a letter with combining marks is never split across events (apps may otherwise render the
//! halves separately). A single cluster longer than one event — rare, e.g. heavy stacks of
//! combining marks — is split between code points, never inside a surrogate pair.
//!
//! Newlines and tabs become real Return / Tab key presses by default, since many apps ignore
//! `"\n"` or `"\t"` delivered as text.

use unicode_segmentation::{GraphemeIndices, UnicodeSegmentation};

use crate::event::{UnicodeChunk, MAX_UNICODE_UNITS};

/// How `'\n'`, `'\r'` and `"\r\n"` are typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewlineMode {
    /// Press Return — what a person typing would do. In chat apps this usually sends.
    #[default]
    Return,
    /// Press Shift+Return — inserts a line break in chat apps instead of sending.
    ShiftReturn,
    /// Deliver `"\n"` as text in the Unicode payload.
    Text,
}

/// How `'\t'` is typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabMode {
    /// Press the Tab key (may move focus in forms).
    #[default]
    Key,
    /// Deliver `"\t"` as text.
    Text,
}

/// One unit of work produced by [`TextChunker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextItem {
    /// Insert this text with one key-down/key-up pair.
    Text(UnicodeChunk),
    /// Press Return (with Shift if `shift`).
    Return { shift: bool },
    /// Press Tab.
    Tab,
}

/// Iterator splitting text into [`TextItem`]s without allocating.
pub struct TextChunker<'a> {
    graphemes: GraphemeIndices<'a>,
    /// A cluster that did not fit in the previous chunk.
    pending: Option<&'a str>,
    /// Remainder of a cluster too long for any single chunk.
    oversize: Option<std::str::Chars<'a>>,
    max_units: usize,
    newline: NewlineMode,
    tab: TabMode,
}

impl<'a> TextChunker<'a> {
    /// `max_units` is clamped to `1..=MAX_UNICODE_UNITS`; 1 sends one cluster per event
    /// (clusters wider than one unit still go out whole when they fit an event).
    pub fn new(text: &'a str, max_units: usize, newline: NewlineMode, tab: TabMode) -> Self {
        Self {
            graphemes: text.grapheme_indices(true),
            pending: None,
            oversize: None,
            max_units: max_units.clamp(1, MAX_UNICODE_UNITS),
            newline,
            tab,
        }
    }

    fn special(&self, g: &str) -> Option<TextItem> {
        match g {
            "\n" | "\r" | "\r\n" => match self.newline {
                NewlineMode::Return => Some(TextItem::Return { shift: false }),
                NewlineMode::ShiftReturn => Some(TextItem::Return { shift: true }),
                NewlineMode::Text => None,
            },
            "\t" if self.tab == TabMode::Key => Some(TextItem::Tab),
            _ => None,
        }
    }

    /// Move as much of an oversize cluster's remainder into `chunk` as fits.
    fn fill_oversize(&mut self, chunk: &mut UnicodeChunk) {
        if let Some(chars) = self.oversize.as_mut() {
            while let Some(c) = chars.clone().next() {
                if !chunk.push_char(c) {
                    return;
                }
                chars.next();
            }
            self.oversize = None;
        }
    }
}

impl Iterator for TextChunker<'_> {
    type Item = TextItem;

    fn next(&mut self) -> Option<TextItem> {
        let mut chunk = UnicodeChunk::EMPTY;
        self.fill_oversize(&mut chunk);
        if !chunk.is_empty() {
            return Some(TextItem::Text(chunk));
        }
        loop {
            let g = match self.pending.take() {
                Some(g) => g,
                None => match self.graphemes.next() {
                    Some((_, g)) => g,
                    None => break,
                },
            };
            if let Some(item) = self.special(g) {
                if chunk.is_empty() {
                    return Some(item);
                }
                self.pending = Some(g);
                break;
            }
            let units: usize = g.chars().map(char::len_utf16).sum();
            if units > MAX_UNICODE_UNITS {
                if !chunk.is_empty() {
                    self.pending = Some(g);
                    break;
                }
                self.oversize = Some(g.chars());
                self.fill_oversize(&mut chunk);
                break;
            }
            // A single cluster may exceed `max_units` (e.g. a 2-unit emoji when sending one
            // unit per event); it still goes out whole in its own event.
            if !chunk.is_empty() && chunk.len() + units > self.max_units {
                self.pending = Some(g);
                break;
            }
            chunk.push_str(g);
            if chunk.len() >= self.max_units {
                break;
            }
        }
        (!chunk.is_empty()).then_some(TextItem::Text(chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(text: &str, max: usize) -> Vec<String> {
        TextChunker::new(text, max, NewlineMode::Return, TabMode::Key)
            .map(|item| match item {
                TextItem::Text(c) => c.to_string_lossy(),
                TextItem::Return { shift: false } => "<ret>".into(),
                TextItem::Return { shift: true } => "<shift-ret>".into(),
                TextItem::Tab => "<tab>".into(),
            })
            .collect()
    }

    #[test]
    fn splits_at_max_units() {
        let text = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(chunks(text, 20), ["abcdefghijklmnopqrst", "uvwxyz"]);
        assert_eq!(chunks(text, 10), ["abcdefghij", "klmnopqrst", "uvwxyz"]);
        assert_eq!(chunks("abc", 1), ["a", "b", "c"]);
        assert_eq!(chunks("", 20), Vec::<String>::new());
        // Out-of-range limits are clamped.
        assert_eq!(chunks(&"a".repeat(25), 100).len(), 2);
        assert_eq!(chunks("ab", 0), ["a", "b"]);
    }

    #[test]
    fn never_splits_surrogate_pairs_or_clusters() {
        // 19 ASCII + an emoji (2 units) must not straddle the boundary.
        let text = format!("{}😀x", "a".repeat(19));
        assert_eq!(chunks(&text, 20), ["a".repeat(19), "😀x".to_string()]);
        // Family emoji: 11 UTF-16 units in one grapheme cluster.
        let family = "👨‍👩‍👧‍👦";
        assert_eq!(family.encode_utf16().count(), 11);
        let text = format!("{}{family}", "a".repeat(10));
        assert_eq!(chunks(&text, 20), ["a".repeat(10), family.to_string()]);
        // Combining marks stay with their base.
        let e = "e\u{301}";
        let text = format!("{}{e}", "a".repeat(19));
        assert_eq!(chunks(&text, 20), ["a".repeat(19), e.to_string()]);
        // One cluster per event when max is 1, even for wide clusters.
        assert_eq!(chunks("a😀🇺🇸", 1), ["a", "😀", "🇺🇸"]);
    }

    #[test]
    fn oversize_cluster_splits_between_code_points() {
        let zalgo = format!("a{}", "\u{301}".repeat(30));
        let out = chunks(&format!("x{zalgo}y"), 20);
        assert_eq!(out[0], "x");
        assert_eq!(out[1].encode_utf16().count(), 20);
        assert_eq!(out[2].encode_utf16().count(), 11);
        assert_eq!(out[3], "y");
        assert_eq!(out[1..3].concat(), zalgo);
        // An oversize cluster built from surrogate pairs never splits a pair.
        let flags = "\u{1F3F4}".to_string() + &"\u{E0067}".repeat(12); // 26 units, one cluster
        for chunk in chunks(&flags, 20) {
            assert!(chunk.chars().all(|c| c != char::REPLACEMENT_CHARACTER));
        }
        assert_eq!(chunks(&flags, 20).concat(), flags);
    }

    #[test]
    fn newlines_and_tabs() {
        assert_eq!(chunks("ab\ncd", 20), ["ab", "<ret>", "cd"]);
        assert_eq!(chunks("a\r\nb", 20), ["a", "<ret>", "b"]);
        assert_eq!(chunks("\n\n", 20), ["<ret>", "<ret>"]);
        assert_eq!(chunks("a\tb", 20), ["a", "<tab>", "b"]);
        let shift: Vec<_> = TextChunker::new("a\nb", 20, NewlineMode::ShiftReturn, TabMode::Text).collect();
        assert_eq!(shift[1], TextItem::Return { shift: true });
        let text: Vec<_> = TextChunker::new("a\nb\tc", 20, NewlineMode::Text, TabMode::Text).collect();
        assert_eq!(text, [TextItem::Text(UnicodeChunk::new("a\nb\tc").unwrap())]);
    }

    #[test]
    fn round_trips_arbitrary_text() {
        let text = "Hello, wörld! 你好 🇯🇵 👍🏽 e\u{301} ok\twith\nlines";
        let mut rebuilt = String::new();
        for item in TextChunker::new(text, 7, NewlineMode::Return, TabMode::Key) {
            match item {
                TextItem::Text(c) => {
                    assert!(c.len() <= 7 || c.to_string_lossy().graphemes(true).count() == 1);
                    rebuilt.push_str(&c.to_string_lossy());
                }
                TextItem::Return { .. } => rebuilt.push('\n'),
                TextItem::Tab => rebuilt.push('\t'),
            }
        }
        assert_eq!(rebuilt, text);
    }
}
