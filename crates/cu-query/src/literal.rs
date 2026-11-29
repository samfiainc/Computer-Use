//! Required literals of a regular expression: substrings every match must contain. Checking
//! them with a SIMD substring search before running the (backtracking-free but slow) regex
//! engine rejects most elements for patterns like `^Save \d*77$` or `\d+ items`.
//!
//! The analysis is deliberately conservative: anything it does not fully understand (top-level
//! alternation, inline flags other than a leading `(?i)`, nested classes, Unicode escapes)
//! yields no literals rather than a wrong one. A wrong literal would silently lose matches.

/// Literal runs that every match of `pattern` contains, longest first, each at least two bytes,
/// and whether they must be compared ignoring case. `None` when nothing is provably required.
pub(crate) fn required_literals(pattern: &str, case_insensitive: bool) -> Option<(Vec<String>, bool)> {
    let mut ci = case_insensitive;
    let mut rest = pattern;
    if let Some(r) = rest.strip_prefix("(?i)") {
        ci = true;
        rest = r;
    }
    let chars: Vec<char> = rest.chars().collect();
    let mut runs: Vec<String> = Vec::new();
    let mut run = String::new();
    let mut i = 0;
    // Each iteration consumes one atom (and its quantifier).
    while i < chars.len() {
        let (atom, next): (Option<char>, usize) = match chars[i] {
            '|' => return None,
            '(' => (None, skip_group(&chars, i)?),
            '[' => (None, skip_class(&chars, i)?),
            ')' => return None,
            '\\' => {
                let e = *chars.get(i + 1)?;
                let lit = match e {
                    'n' => Some('\n'),
                    't' => Some('\t'),
                    'r' => Some('\r'),
                    // Escaped metacharacters. (`\<` and `\>` are word boundaries, not literals.)
                    c if ".\\+*?()|[]{}^$-".contains(c) => Some(c),
                    // Classes (`\d`, `\w`, …), assertions (`\b`, `\A`) and code escapes.
                    'x' | 'u' | 'U' | 'p' | 'P' => return None,
                    _ => None,
                };
                (lit, i + 2)
            }
            '.' | '^' | '$' => (None, i + 1),
            '*' | '+' | '?' | '{' => return None, // a quantifier with nothing to quantify
            c => (Some(c), i + 1),
        };
        let (min_zero, repeats, after) = quantifier(&chars, next)?;
        match atom {
            Some(c) if !min_zero && !(ci && !c.is_ascii()) => {
                run.push(c);
                if repeats {
                    // `ab+c` contains `ab`, but not necessarily `abc`.
                    flush(&mut run, &mut runs);
                }
            }
            _ => flush(&mut run, &mut runs),
        }
        i = after;
    }
    flush(&mut run, &mut runs);
    if runs.is_empty() {
        return None;
    }
    runs.sort_by_key(|r| std::cmp::Reverse(r.len()));
    runs.truncate(3);
    Some((runs, ci))
}

fn flush(run: &mut String, runs: &mut Vec<String>) {
    if run.len() >= 2 {
        runs.push(std::mem::take(run));
    } else {
        run.clear();
    }
}

/// Parse an optional quantifier at `i`: (may match zero times, may repeat, index after it).
fn quantifier(chars: &[char], i: usize) -> Option<(bool, bool, usize)> {
    let (min_zero, repeats, mut end) = match chars.get(i) {
        Some('?') => (true, false, i + 1),
        Some('*') => (true, true, i + 1),
        Some('+') => (false, true, i + 1),
        Some('{') => {
            let close = i + chars[i..].iter().position(|&c| c == '}')?;
            let body: String = chars[i + 1..close].iter().collect();
            let min = body.split(',').next()?.trim();
            let min: u32 = min.parse().ok()?;
            let exact_one = body.trim() == "1";
            (min == 0, !exact_one, close + 1)
        }
        _ => return Some((false, false, i)),
    };
    // Lazy / possessive markers.
    if matches!(chars.get(end), Some('?') | Some('+')) {
        end += 1;
    }
    // Stacked quantifiers (`a?*`) are rejected by the regex parser anyway; do not guess.
    if matches!(chars.get(end), Some('*' | '+' | '?' | '{')) {
        return None;
    }
    Some((min_zero, repeats, end))
}

/// The index after the class starting at `i` (a `[`). Nested classes give up.
fn skip_class(chars: &[char], i: usize) -> Option<usize> {
    let mut j = i + 1;
    if chars.get(j) == Some(&'^') {
        j += 1;
    }
    if chars.get(j) == Some(&']') {
        j += 1;
    }
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '[' => return None,
            ']' => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// The index after the group starting at `i` (a `(`). Inline flag groups give up.
fn skip_group(chars: &[char], i: usize) -> Option<usize> {
    if chars.get(i + 1) == Some(&'?') && chars.get(i + 2) != Some(&':') {
        return None; // `(?i)`, `(?x)`, `(?P<name>...)`: not worth understanding
    }
    let mut depth = 0usize;
    let mut j = i;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 1,
            '[' => {
                j = skip_class(chars, j)?;
                continue;
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(j + 1);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lits(p: &str) -> Option<Vec<String>> {
        required_literals(p, false).map(|(l, _)| l)
    }

    #[test]
    fn extracts_required_runs() {
        assert_eq!(lits(r"^Save \d*77$"), Some(vec!["Save ".into(), "77".into()]));
        assert_eq!(lits("Save( As)?"), Some(vec!["Save".into()]));
        assert_eq!(lits(r"\d+ items"), Some(vec![" items".into()]));
        assert_eq!(lits("abc+de"), Some(vec!["abc".into(), "de".into()]));
        assert_eq!(lits("abcd?e"), Some(vec!["abc".into()]));
        assert_eq!(lits(r"a\.b\.c"), Some(vec!["a.b.c".into()]));
        assert_eq!(lits("ab{0,3}cd"), Some(vec!["cd".into()]));
        assert_eq!(lits("x[a-z]+yz"), Some(vec!["yz".into()]));
        assert_eq!(lits("(?i)SAVE"), Some(vec!["SAVE".into()]));
        assert_eq!(required_literals("(?i)SAVE", false).map(|(_, ci)| ci), Some(true));
    }

    #[test]
    fn gives_up_when_unsure() {
        for p in [
            "a|b",
            "Save|Open",
            "(?x) a b",
            "[[:alpha:]]abc",
            r"\x41BC",
            "a",
            ".*",
            "(a|b)",
            "ab(?i)cd",
            r"a\>",
        ] {
            let got = lits(p);
            assert!(got.is_none() || p == "(a|b)", "{p}: {got:?}");
        }
        assert_eq!(lits("(a|b)cd"), Some(vec!["cd".into()]));
        // Word-boundary escapes are assertions, not literal `<` / `>`.
        assert_eq!(lits(r"\<ab"), Some(vec!["ab".into()]));
        assert_eq!(lits("é"), Some(vec!["é".into()]));
        // Non-ASCII letters under (?i) end a run rather than being compared byte-wise.
        assert_eq!(required_literals("(?i)café", false), Some((vec!["caf".into()], true)));
    }

    /// Every literal really is required: whenever the regex matches, the text contains it.
    #[test]
    fn literals_are_sound() {
        let patterns = [
            r"^Save \d*77$",
            "Save( As)?",
            r"\d+ items",
            "abc+de",
            "ab{0,3}cd",
            "ab{2}cd",
            "x[a-z]+yz",
            "(?i)save",
            "a(b|c)de",
            "ab?c",
            "a.c.e",
            "(ab)+cd",
            "a+?bc",
            r"\bword\b",
        ];
        let alphabet = [
            'a', 'b', 'c', 'd', 'e', 'x', 'y', 'z', ' ', '7', 'S', 'A', 'v', 's', 'i', 't', 'm', 'w', 'o',
            'r',
        ];
        let mut seed = 7u64;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for p in patterns {
            let re = regex_lite::Regex::new(p).unwrap();
            let Some((lits, ci)) = required_literals(p, false) else { continue };
            for _ in 0..4000 {
                let len = rnd(14);
                let mut s: String = (0..len).map(|_| alphabet[rnd(alphabet.len())]).collect();
                if rnd(3) == 0 {
                    // Splice in a literal so matches actually happen.
                    s.insert_str(rnd(s.len() + 1), &lits[rnd(lits.len())]);
                }
                if re.is_match(&s) {
                    for l in &lits {
                        let found = if ci {
                            s.to_lowercase().contains(&l.to_lowercase())
                        } else {
                            s.contains(l.as_str())
                        };
                        assert!(found, "`{p}` matches {s:?} but {l:?} is not in it");
                    }
                }
            }
        }
    }
}
