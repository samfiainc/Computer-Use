//! Allocation-free string matching helpers and the tokenizer shared by the index and the fuzzy
//! finder.

/// A lowercased search string. ASCII needles are compared with ASCII case folding and no
/// allocation; anything else falls back to full Unicode lowercasing of the haystack.
#[derive(Debug, Clone)]
pub(crate) struct Needle {
    lower: Box<str>,
    ascii: bool,
}

impl Needle {
    pub(crate) fn new(s: &str) -> Self {
        Self { lower: s.to_lowercase().into(), ascii: s.is_ascii() }
    }

    pub(crate) fn is_ascii(&self) -> bool {
        self.ascii
    }

    pub(crate) fn eq(&self, hay: &str) -> bool {
        if self.ascii {
            hay.eq_ignore_ascii_case(&self.lower)
        } else {
            hay.to_lowercase() == *self.lower
        }
    }

    pub(crate) fn contained_in(&self, hay: &str) -> bool {
        if self.ascii {
            ascii_icontains(hay.as_bytes(), self.lower.as_bytes())
        } else {
            hay.to_lowercase().contains(&*self.lower)
        }
    }

    pub(crate) fn prefix_of(&self, hay: &str) -> bool {
        if self.ascii {
            let n = self.lower.len();
            hay.len() >= n && hay.as_bytes()[..n].eq_ignore_ascii_case(self.lower.as_bytes())
        } else {
            hay.to_lowercase().starts_with(&*self.lower)
        }
    }

    pub(crate) fn suffix_of(&self, hay: &str) -> bool {
        if self.ascii {
            let n = self.lower.len();
            hay.len() >= n && hay.as_bytes()[hay.len() - n..].eq_ignore_ascii_case(self.lower.as_bytes())
        } else {
            hay.to_lowercase().ends_with(&*self.lower)
        }
    }
}

/// Case-insensitive substring search; `needle` must already be ASCII lowercase.
fn ascii_icontains(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    if hay.len() < needle.len() {
        return false;
    }
    let last_start = hay.len() - needle.len();
    hay[..=last_start].iter().enumerate().any(|(i, b)| {
        b.to_ascii_lowercase() == first && hay[i + 1..i + needle.len()].eq_ignore_ascii_case(rest)
    })
}

/// Text longer than this is not tokenized into the index (think document bodies in a text area).
pub(crate) const MAX_INDEXED_LEN: usize = 256;

/// Call `f` with each lowercased alphanumeric run of `text`. `buf` is scratch space.
pub(crate) fn for_each_token(text: &str, buf: &mut String, mut f: impl FnMut(&str)) {
    for run in text.split(|c: char| !c.is_alphanumeric()) {
        if run.is_empty() {
            continue;
        }
        buf.clear();
        if run.is_ascii() {
            buf.push_str(run);
            buf.make_ascii_lowercase();
        } else {
            buf.extend(run.chars().flat_map(char::to_lowercase));
        }
        f(buf);
    }
}

/// The lowercased tokens of `text`, in order.
pub(crate) fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for_each_token(text, &mut String::new(), |t| out.push(t.to_string()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_needles() {
        let n = Needle::new("SaVe");
        assert!(n.eq("save") && n.eq("SAVE") && !n.eq("saved"));
        assert!(n.contained_in("Unsaved changes") && n.contained_in("SAVE") && !n.contained_in("sav"));
        assert!(n.prefix_of("Save As…") && !n.prefix_of("Unsaved") && !n.prefix_of("sa"));
        assert!(n.suffix_of("Quick save") && !n.suffix_of("saves") && n.suffix_of("…SAVE"));
        assert!(Needle::new("").contained_in("") && Needle::new("").contained_in("x"));
        assert!(!Needle::new("abc").contained_in("ab"));
        // Multi-byte haystacks never match ASCII needles by accident.
        assert!(!Needle::new("e").contained_in("é"));
    }

    #[test]
    fn unicode_needles() {
        let n = Needle::new("ÉCOLE");
        assert!(
            n.eq("école") && n.contained_in("Une école") && n.prefix_of("École 2") && n.suffix_of("l'ÉCOLE")
        );
        assert!(!n.eq("ecole"));
    }

    #[test]
    fn tokenizer() {
        assert_eq!(tokens("Save As… (⌘S)"), ["save", "as", "s"]);
        assert_eq!(tokens("save-button_2 École"), ["save", "button", "2", "école"]);
        assert!(tokens("  +- ").is_empty());
    }
}
