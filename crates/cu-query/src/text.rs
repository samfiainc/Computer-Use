//! String matching: compiled text comparisons (case folding, normalisation, SIMD substring
//! search) and the tokenizer shared by the index and the fuzzy finder.
//!
//! Nothing here allocates per comparison. ASCII text — nearly all UI text — is compared in
//! place; text that has to be rewritten first (Unicode case folding, normalisation) goes through
//! a reused thread-local buffer.

use std::cell::RefCell;

use memchr::memmem;

/// A compiled comparison string: what to compare against, and how.
#[derive(Debug, Clone)]
pub(crate) struct TextMatcher {
    /// As written in the selector.
    raw: Box<str>,
    /// `raw` after the same transformation applied to the text it is compared with.
    key: Box<str>,
    /// Ignore case.
    fold: bool,
    /// Normalise whitespace, quotes, dashes and diacritics (see [`normalize_into`]).
    normalize: bool,
    /// `key` is ASCII, so ASCII text can be compared without rewriting it.
    ascii: bool,
    /// Substring search over `key`.
    finder: memmem::Finder<'static>,
}

thread_local! {
    static SCRATCH: RefCell<String> = const { RefCell::new(String::new()) };
}

impl TextMatcher {
    pub(crate) fn new(raw: &str, fold: bool, normalize: bool) -> Self {
        let key = if normalize {
            let mut out = String::with_capacity(raw.len());
            normalize_into(raw, fold, &mut out);
            out
        } else if fold {
            // Per character, exactly as the text it is compared with is lowercased below:
            // `str::to_lowercase` would turn a word-final `Σ` into `ς` here while the text's
            // `Σ` becomes `σ`, so `[title~="ΟΔΟΣ"]` would not match the title "ΟΔΟΣ".
            raw.chars().flat_map(fold_lower).collect()
        } else {
            raw.to_string()
        };
        let finder = memmem::Finder::new(key.as_bytes()).into_owned();
        Self { raw: raw.into(), ascii: key.is_ascii(), key: key.into(), fold, normalize, finder }
    }

    /// The comparison string as written.
    pub(crate) fn raw(&self) -> &str {
        &self.raw
    }

    pub(crate) fn folds(&self) -> bool {
        self.fold
    }

    pub(crate) fn normalizes(&self) -> bool {
        self.normalize
    }

    pub(crate) fn is_ascii(&self) -> bool {
        self.ascii
    }

    /// Run `op` on `hay` in comparable form. `op` gets the text and whether it still needs ASCII
    /// case folding (true only when the text was not rewritten and the comparison ignores case).
    #[inline]
    fn with<R>(&self, hay: &str, op: impl FnOnce(&str, bool) -> R) -> R {
        let rewrite = if self.normalize {
            !is_normal_ascii(hay)
        } else {
            self.fold && !hay.is_ascii() && (!self.ascii || lowercases_into_ascii(hay))
        };
        if !rewrite {
            return op(hay, self.fold);
        }
        let mut op = Some(op);
        let fold = self.fold;
        let normalize = self.normalize;
        let mut run = |buf: &mut String| {
            buf.clear();
            if normalize {
                normalize_into(hay, fold, buf);
            } else {
                buf.extend(hay.chars().flat_map(fold_lower));
            }
            (op.take().expect("called once"))(buf.as_str(), false)
        };
        let reused = SCRATCH.try_with(|cell| cell.try_borrow_mut().ok().map(|mut buf| run(&mut buf)));
        match reused {
            Ok(Some(r)) => r,
            // Re-entered, or the thread is shutting down: use a temporary buffer.
            _ => run(&mut String::new()),
        }
    }

    /// Whether a non-ASCII key can possibly occur in `hay` without rewriting it.
    #[inline]
    fn impossible(&self, hay: &str) -> bool {
        // An ASCII haystack never contains a non-ASCII key, folded or not — unless normalising
        // would turn the key into ASCII, which `ascii` already accounts for.
        !self.ascii && hay.is_ascii()
    }

    pub(crate) fn eq(&self, hay: &str) -> bool {
        if self.impossible(hay) {
            return false;
        }
        self.with(hay, |h, ci| if ci { h.eq_ignore_ascii_case(&self.key) } else { h == &*self.key })
    }

    pub(crate) fn contained_in(&self, hay: &str) -> bool {
        if self.impossible(hay) {
            return false;
        }
        self.with(hay, |h, ci| {
            if ci {
                ascii_icontains(h.as_bytes(), self.key.as_bytes())
            } else {
                self.finder.find(h.as_bytes()).is_some()
            }
        })
    }

    pub(crate) fn prefix_of(&self, hay: &str) -> bool {
        if self.impossible(hay) {
            return false;
        }
        self.with(hay, |h, ci| {
            let (h, k) = (h.as_bytes(), self.key.as_bytes());
            h.len() >= k.len() && if ci { h[..k.len()].eq_ignore_ascii_case(k) } else { &h[..k.len()] == k }
        })
    }

    pub(crate) fn suffix_of(&self, hay: &str) -> bool {
        if self.impossible(hay) {
            return false;
        }
        self.with(hay, |h, ci| {
            let (h, k) = (h.as_bytes(), self.key.as_bytes());
            h.len() >= k.len() && {
                let tail = &h[h.len() - k.len()..];
                if ci {
                    tail.eq_ignore_ascii_case(k)
                } else {
                    tail == k
                }
            }
        })
    }
}

/// Run `f` on the normalised form of `s` (see [`normalize_into`]), without allocating when `s`
/// is already normal.
pub(crate) fn with_normalized<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if is_normal_ascii(s) {
        return f(s);
    }
    let mut f = Some(f);
    let mut run = |buf: &mut String| {
        buf.clear();
        normalize_into(s, false, buf);
        (f.take().expect("called once"))(buf.as_str())
    };
    match SCRATCH.try_with(|cell| cell.try_borrow_mut().ok().map(|mut buf| run(&mut buf))) {
        Ok(Some(r)) => r,
        _ => run(&mut String::new()),
    }
}

/// One character lowercased for case-insensitive comparison: Unicode lowercase, per character
/// (so context never changes the result), with final sigma `ς` folded to `σ` so "ΟΔΟΣ",
/// "οδοσ" and "οδος" all compare equal. Every case-insensitive path — compiled keys, rewritten
/// text, normalisation and index tokens — goes through this one function.
#[inline]
pub(crate) fn fold_lower(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|l| if l == 'ς' { 'σ' } else { l })
}

/// Whether `hay` holds one of the two non-ASCII characters whose Unicode lowercase contains
/// an ASCII letter (KELVIN SIGN → `k`, LATIN CAPITAL I WITH DOT ABOVE → `i̇`), which ASCII case
/// folding alone would miss against an ASCII key.
#[inline]
fn lowercases_into_ascii(hay: &str) -> bool {
    hay.contains(['\u{212A}', '\u{0130}'])
}

/// Case-insensitive substring search; `needle` must already be ASCII lowercase.
fn ascii_icontains(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    if hay.len() < needle.len() {
        return false;
    }
    let last_start = hay.len() - needle.len();
    let window = &hay[..=last_start];
    let upper = first.to_ascii_uppercase();
    let mut from = 0;
    // memchr2 finds candidate positions for the first byte in either case, many bytes at a time.
    while let Some(i) = memchr::memchr2(first, upper, &window[from..]) {
        let at = from + i;
        if hay[at + 1..at + needle.len()].eq_ignore_ascii_case(rest) {
            return true;
        }
        from = at + 1;
    }
    false
}

/// ASCII text that normalisation would leave unchanged: no control characters, no leading,
/// trailing or repeated spaces.
#[inline]
fn is_normal_ascii(s: &str) -> bool {
    let b = s.as_bytes();
    if b.first() == Some(&b' ') || b.last() == Some(&b' ') {
        return false;
    }
    let mut prev_space = false;
    for &c in b {
        if !(0x20..0x7f).contains(&c) {
            return false;
        }
        let space = c == b' ';
        if space && prev_space {
            return false;
        }
        prev_space = space;
    }
    true
}

/// Base letters for U+00C0..=U+017F; `*` keeps the character, and a few ligatures are expanded
/// in [`fold_char`].
const LATIN_BASE: &[u8; 192] = b"AAAAAAACEEEEIIII\
DNOOOOO*OUUUUYTs\
aaaaaaaceeeeiiii\
dnooooo*ouuuuyty\
AaAaAaCcCcCcCcDd\
DdEeEeEeEeEeGgGg\
GgGgHhHhIiIiIiIi\
IiIiJjKkkLlLlLlL\
lLlNnNnNnnNnOoOo\
OoOoRrRrRrSsSsSs\
SsTtTtTtUuUuUuUu\
UuUuWwYyYZzZzZzs";

/// What normalisation turns one character into.
enum Folded {
    Drop,
    Space,
    Char(char),
    Str(&'static str),
}

fn fold_char(c: char) -> Folded {
    match c {
        '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}' => Folded::Drop,
        '\u{0300}'..='\u{036F}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE20}'..='\u{FE2F}' => Folded::Drop,
        c if c.is_whitespace() || c.is_control() => Folded::Space,
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' | '\u{2035}' => Folded::Char('\''),
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' | '\u{2036}' | '\u{00AB}'
        | '\u{00BB}' => Folded::Char('"'),
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}' => Folded::Char('-'),
        '\u{2026}' => Folded::Str("..."),
        'Æ' => Folded::Str("AE"),
        'æ' => Folded::Str("ae"),
        'Œ' => Folded::Str("OE"),
        'œ' => Folded::Str("oe"),
        'Ĳ' => Folded::Str("IJ"),
        'ĳ' => Folded::Str("ij"),
        'ß' => Folded::Str("ss"),
        'Þ' => Folded::Str("Th"),
        'þ' => Folded::Str("th"),
        '\u{00C0}'..='\u{017F}' => match LATIN_BASE[c as usize - 0xC0] {
            b'*' => Folded::Char(c),
            b => Folded::Char(char::from(b)),
        },
        c => Folded::Char(c),
    }
}

/// Append the normalised form of `s` to `out`: whitespace runs (including non-breaking and
/// other Unicode spaces, tabs and newlines) become one space and are trimmed; zero-width
/// characters and combining marks are dropped; Latin letters lose their diacritics (`é` → `e`,
/// `ß` → `ss`); curly quotes, primes and guillemets become `'` / `"`; dashes and minus signs
/// become `-`; `…` becomes `...`. With `fold`, the result is also lowercased.
pub(crate) fn normalize_into(s: &str, fold: bool, out: &mut String) {
    let start = out.len();
    let mut pending_space = false;
    let push = |c: char, out: &mut String, pending: &mut bool| {
        if *pending && out.len() > start {
            out.push(' ');
        }
        *pending = false;
        if fold {
            out.extend(fold_lower(c));
        } else {
            out.push(c);
        }
    };
    for c in s.chars() {
        match fold_char(c) {
            Folded::Drop => {}
            Folded::Space => pending_space = true,
            Folded::Char(c) => push(c, out, &mut pending_space),
            Folded::Str(s) => s.chars().for_each(|c| push(c, out, &mut pending_space)),
        }
    }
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
            buf.extend(run.chars().flat_map(fold_lower));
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

    fn ci(s: &str) -> TextMatcher {
        TextMatcher::new(s, true, false)
    }

    #[test]
    fn ascii_case_insensitive() {
        let n = ci("SaVe");
        assert!(n.eq("save") && n.eq("SAVE") && !n.eq("saved"));
        assert!(n.contained_in("Unsaved changes") && n.contained_in("SAVE") && !n.contained_in("sav"));
        assert!(n.prefix_of("Save As…") && !n.prefix_of("Unsaved") && !n.prefix_of("sa"));
        assert!(n.suffix_of("Quick save") && !n.suffix_of("saves") && n.suffix_of("…SAVE"));
        assert!(ci("").contained_in("") && ci("").contained_in("x"));
        assert!(!ci("abc").contained_in("ab"));
        assert!(ci("aab").contained_in("aaab") && ci("b").contained_in("aaaB"));
        // Multi-byte haystacks never match ASCII needles by accident.
        assert!(!ci("e").contained_in("é"));
    }

    #[test]
    fn unicode_case_insensitive() {
        let n = ci("ÉCOLE");
        assert!(
            n.eq("école") && n.contained_in("Une école") && n.prefix_of("École 2") && n.suffix_of("l'ÉCOLE")
        );
        assert!(!n.eq("ecole") && !n.contained_in("ascii only"));
    }

    #[test]
    fn folding_is_per_character_and_sigma_insensitive() {
        // The key's final Σ must fold like the text's.
        assert!(ci("ΟΔΟΣ").eq("ΟΔΟΣ") && ci("ΟΔΟΣ").eq("οδος") && ci("οδος").contained_in("ΟΔΟΣΑ"));
        assert!(ci("ΔΟΣ").contained_in("ΟΔΟΣΑ"));
        // Non-ASCII characters whose lowercase is ASCII still meet ASCII keys.
        assert!(ci("kelvin").eq("\u{212A}elvin") && ci("i").contained_in("\u{130}stanbul"));
        assert!(ci("KELVIN").prefix_of("\u{212A}ELVIN scale"));
    }

    #[test]
    fn exact() {
        let n = TextMatcher::new("Save", false, false);
        assert!(n.eq("Save") && !n.eq("save"));
        assert!(n.contained_in("Unsaved Save") && !n.contained_in("save"));
        assert!(n.prefix_of("Save As") && n.suffix_of("Autosave Save") && !n.suffix_of("Saves"));
        let u = TextMatcher::new("é", false, false);
        assert!(u.contained_in("café") && !u.contained_in("cafe"));
    }

    #[test]
    fn normalisation() {
        let mut out = String::new();
        normalize_into(
            "  Caf\u{e9}\u{a0}\u{a0}cr\u{e8}me \u{2014} \u{201c}Stra\u{df}e\u{201d}\u{2026}\t",
            false,
            &mut out,
        );
        assert_eq!(out, "Cafe creme - \"Strasse\"...");
        out.clear();
        normalize_into("Cafe\u{301} \u{2018}x\u{2019} \u{200b}ZW", true, &mut out);
        assert_eq!(out, "cafe 'x' zw");

        let n = TextMatcher::new("cafe creme", false, true);
        assert!(n.eq("Caf\u{e9}  cr\u{e8}me".to_lowercase().as_str()));
        assert!(n.eq("cafe creme") && n.eq(" cafe\ncreme ") && !n.eq("Cafe creme"));
        let ni = TextMatcher::new("CAFÉ", true, true);
        assert!(
            ni.eq("café") && ni.eq("Cafe") && ni.contained_in("Le  Café\u{a0}Noir") && ni.prefix_of("cafés")
        );
        assert!(ni.is_ascii(), "the normalised key is ASCII");
        let quotes = TextMatcher::new("Don't", false, true);
        assert!(quotes.eq("Don\u{2019}t") && quotes.suffix_of("I Don\u{2019}t"));
    }

    #[test]
    fn normal_ascii_detection() {
        assert!(is_normal_ascii("Save As") && is_normal_ascii(""));
        assert!(!is_normal_ascii(" Save") && !is_normal_ascii("Save ") && !is_normal_ascii("a  b"));
        assert!(!is_normal_ascii("a\tb") && !is_normal_ascii("é"));
    }

    #[test]
    fn tokenizer() {
        assert_eq!(tokens("Save As… (⌘S)"), ["save", "as", "s"]);
        assert_eq!(tokens("save-button_2 École"), ["save", "button", "2", "école"]);
        assert!(tokens("  +- ").is_empty());
    }
}
