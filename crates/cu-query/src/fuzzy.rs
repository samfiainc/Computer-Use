//! Fuzzy element finder for loosely worded targets such as `"save button"` or
//! `"the search field"` — the way a language model (or a person) names things.

use cu_core::Element;

use crate::error::edit_distance;
use crate::eval::visible_frame;
use crate::index::{Candidates, Index};
use crate::path::{AsRoot, ElementPath};
use crate::roles;
use crate::text::{for_each_token, tokens, MAX_INDEXED_LEN};

/// An element proposed by the fuzzy finder.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate<'t> {
    /// The element.
    pub element: &'t Element,
    /// Where it sits in the tree.
    pub path: ElementPath,
    /// Confidence in `0.0..=1.0`; 1.0 means the role matched and the label matched exactly.
    pub score: f32,
    /// Whether a role word in the query (e.g. "button") matched this element's role.
    pub role_matched: bool,
}

/// Tuning for [`find_best_with`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FuzzyOptions {
    /// Maximum number of candidates returned.
    pub limit: usize,
    /// Candidates scoring below this are dropped.
    pub min_score: f32,
}

impl Default for FuzzyOptions {
    fn default() -> Self {
        Self { limit: 10, min_score: 0.3 }
    }
}

/// Rank the elements of `tree` against a natural-language-ish description, best first.
///
/// Words that name a kind of control ("button", "text field", "checkbox", "link", "tab", …)
/// become role hints; the remaining words are compared with each element's title, description,
/// value and identifier, tolerating prefixes and small typos. Returns at most 10 candidates
/// scoring at least 0.3; an empty result means nothing plausible exists.
///
/// Builds a temporary [`Index`]; for repeated lookups use [`Index::find_best`].
pub fn find_best<'t>(tree: &'t (impl AsRoot + ?Sized), query: &str) -> Vec<Candidate<'t>> {
    Index::new(tree).find_best(query)
}

/// [`find_best`] with explicit limits.
pub fn find_best_with<'t>(
    tree: &'t (impl AsRoot + ?Sized),
    query: &str,
    options: &FuzzyOptions,
) -> Vec<Candidate<'t>> {
    Index::new(tree).find_best_with(query, options)
}

impl<'t> Index<'t> {
    /// Rank this tree's elements against a loose description; see [`find_best`].
    pub fn find_best(&self, query: &str) -> Vec<Candidate<'t>> {
        self.find_best_with(query, &FuzzyOptions::default())
    }

    /// [`Index::find_best`] with explicit limits.
    pub fn find_best_with(&self, query: &str, options: &FuzzyOptions) -> Vec<Candidate<'t>> {
        let query = Query::new(query);
        if query.words.is_empty() || options.limit == 0 {
            return Vec::new();
        }

        // Only elements sharing a (similar) word with the query can score above zero — unless
        // the query is nothing but role words, in which case every element of that role does.
        let mut nodes: Vec<u32> = Vec::new();
        for (token, list) in self.tokens() {
            if query.words.iter().any(|w| word_similarity(w, token) > 0.0) {
                nodes.extend_from_slice(list);
            }
        }
        if query.label_words.is_empty() {
            for role in &query.roles {
                match self.with_role(role) {
                    Candidates::Some(list) => nodes.extend_from_slice(list),
                    Candidates::Merged(list) => nodes.extend(list),
                    Candidates::All => {}
                }
                nodes.extend(self.with_subrole(role));
            }
        }
        nodes.sort_unstable();
        nodes.dedup();

        let mut scratch = TokenBuf::default();
        let mut scored: Vec<(f32, bool, u32)> = nodes
            .into_iter()
            .filter_map(|n| {
                let (score, role_matched) = query.score(self.nodes[n as usize], &mut scratch);
                (score >= options.min_score && score > 0.0).then_some((score, role_matched, n))
            })
            .collect();
        // Best first; ties keep document order.
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.2.cmp(&b.2)));
        scored.truncate(options.limit);
        scored
            .into_iter()
            .map(|(score, role_matched, n)| Candidate {
                element: self.nodes[n as usize],
                path: self.path_of(n),
                score,
                role_matched,
            })
            .collect()
    }
}

/// Spoken names for kinds of control that are not role names or selector aliases, with the
/// canonical roles / subroles they may refer to.
const SYNONYMS: &[(&str, &[&str])] = &[
    ("box", &["textfield", "checkbox", "combobox"]),
    ("dialog", &["sheet", "window", "dialog", "systemdialog"]),
    ("dropdown", &["popupbutton", "combobox", "menubutton"]),
    ("entry", &["textfield", "textarea"]),
    ("field", &["textfield", "textarea", "combobox", "searchfield", "securetextfield"]),
    ("header", &["heading"]),
    ("hyperlink", &["link"]),
    ("icon", &["image"]),
    ("input", &["textfield", "textarea", "combobox", "searchfield", "securetextfield"]),
    ("option", &["radiobutton", "menuitem"]),
    ("pane", &["group", "splitgroup"]),
    ("panel", &["group", "splitgroup"]),
    ("password", &["securetextfield"]),
    ("picture", &["image"]),
    ("popup", &["popupbutton", "menubutton"]),
    ("searchbox", &["searchfield", "textfield"]),
    ("searchfield", &["searchfield", "textfield"]),
    ("select", &["popupbutton", "combobox"]),
    ("switch", &["checkbox", "switch", "toggle"]),
    ("tab", &["radiobutton", "tabbutton", "tab"]),
    ("textbox", &["textfield", "textarea"]),
    ("toggle", &["checkbox", "switch", "toggle"]),
];

/// Words that carry no information about the target.
const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "to", "of", "for", "on", "in", "that", "says", "labeled", "labelled", "named",
    "called", "with",
];

/// The roles a word (or several words run together, like "textfield") names, if any.
fn roles_for(word: &str) -> Option<Vec<&'static str>> {
    let singular = word.strip_suffix('s').filter(|w| w.len() > 2).unwrap_or(word);
    for w in [word, singular] {
        if let Some(&(_, list)) = SYNONYMS.iter().find(|&&(name, _)| name == w) {
            return Some(list.to_vec());
        }
        let canonical = roles::canonical(w);
        if let Some(known) = roles::KNOWN_ROLES.iter().find(|&&r| r == canonical) {
            return Some(vec![known]);
        }
    }
    None
}

struct Query {
    /// Every meaningful word, lowercased.
    words: Vec<String>,
    /// The words that were not consumed as role hints.
    label_words: Vec<String>,
    /// The words that were.
    role_words: Vec<String>,
    /// Canonical roles / subroles the query hints at.
    roles: Vec<&'static str>,
}

impl Query {
    fn new(text: &str) -> Self {
        let all = tokens(text);
        let meaningful: Vec<String> =
            all.iter().filter(|w| !STOP_WORDS.contains(&w.as_str())).cloned().collect();
        // A query made only of stop words ("on", "the to") is taken literally.
        let words = if meaningful.is_empty() { all } else { meaningful };
        let mut roles: Vec<&'static str> = Vec::new();
        let mut label_words = Vec::new();
        let mut role_words = Vec::new();
        let mut i = 0;
        'words: while i < words.len() {
            // Longest phrase first: "pop up button" before "button".
            for len in (1..=3.min(words.len() - i)).rev() {
                if let Some(found) = roles_for(&words[i..i + len].concat()) {
                    roles.extend(found);
                    role_words.extend_from_slice(&words[i..i + len]);
                    i += len;
                    continue 'words;
                }
            }
            label_words.push(words[i].clone());
            i += 1;
        }
        roles.sort_unstable();
        roles.dedup();
        Query { words, label_words, role_words, roles }
    }

    fn names_role(&self, role: &str) -> bool {
        self.roles.iter().any(|r| roles::matches(role, r))
    }

    /// `(score, role matched)` for one element. `scratch` holds token buffers reused across
    /// calls.
    fn score(&self, el: &Element, scratch: &mut TokenBuf) -> (f32, bool) {
        let role_matched = !self.roles.is_empty()
            && (self.names_role(&el.role) || el.subrole.as_deref().is_some_and(|s| self.names_role(s)));

        // Per field, two readings of the query; the best field wins each.
        //  - hinted: role words are hints, the rest is the label. A role word that also occurs
        //    in the text ("close tab button" / "Close Tab") counts as a label word there.
        //  - literal: the whole query is the label ("Close Window" is a button, not a window).
        let (mut label, mut literal) = (0.0f32, 0.0f32);
        for (text, weight) in
            [(&el.title, 1.0), (&el.description, 1.0), (&el.value, 1.0), (&el.identifier, 0.85)]
        {
            let Some(text) = text.as_deref().filter(|t| !t.is_empty() && t.len() <= MAX_INDEXED_LEN) else {
                continue;
            };
            let toks = scratch.fill(text);
            if !self.label_words.is_empty() {
                label = label.max(weight * text_similarity(&self.label_words, &self.role_words, toks));
            }
            if !self.roles.is_empty() {
                literal = literal.max(weight * text_similarity(&self.words, &[], toks));
            }
        }
        let hinted = if self.label_words.is_empty() {
            if role_matched {
                0.6
            } else {
                0.0
            }
        } else if label <= 0.0 || self.roles.is_empty() {
            label
        } else {
            0.7 * label + if role_matched { 0.3 } else { 0.0 }
        };

        let mut score = hinted.max(0.9 * literal);
        if !el.enabled {
            score *= 0.9;
        }
        if visible_frame(el).is_none() {
            score *= 0.85;
        }
        (score.min(1.0), role_matched)
    }
}

/// Reusable storage for the tokens of one text field.
#[derive(Default)]
struct TokenBuf {
    tokens: Vec<String>,
    scratch: String,
}

impl TokenBuf {
    /// Tokenize `text`, recycling the strings of the previous call.
    fn fill(&mut self, text: &str) -> &[String] {
        let mut len = 0;
        let tokens = &mut self.tokens;
        for_each_token(text, &mut self.scratch, |token| {
            match tokens.get_mut(len) {
                Some(slot) => {
                    slot.clear();
                    slot.push_str(token);
                }
                None => tokens.push(token.to_string()),
            }
            len += 1;
        });
        &self.tokens[..len]
    }
}

/// How well the query words are covered by an element's `tokens`, in `0.0..=1.0`: the average
/// of each word's best match, discounted when the element has many unrelated words.
///
/// Every `required` word counts; an `optional` word only counts when it matches something.
fn text_similarity(required: &[String], optional: &[String], tokens: &[String]) -> f32 {
    if required.is_empty() || tokens.is_empty() {
        return 0.0;
    }
    // Which tokens some word matched; fields are short, so 128 bits cover them in practice.
    let mut used = 0u128;
    let (mut total, mut counted) = (0.0f32, required.len());
    for (word, is_required) in required.iter().map(|w| (w, true)).chain(optional.iter().map(|w| (w, false))) {
        let best = tokens
            .iter()
            .enumerate()
            .map(|(i, t)| (word_similarity(word, t), i))
            .fold((0.0f32, usize::MAX), |best, cur| if cur.0 > best.0 { cur } else { best });
        if best.0 > 0.0 {
            used |= 1u128.checked_shl(best.1 as u32).unwrap_or(0);
            total += best.0;
            counted += usize::from(!is_required);
        }
    }
    let coverage = total / counted as f32;
    let matched = (used.count_ones() as usize).min(tokens.len());
    let precision = matched as f32 / tokens.len().min(128) as f32;
    coverage * (0.75 + 0.25 * precision)
}

/// Similarity of two lowercased words: exact, prefix, substring, or a small typo.
fn word_similarity(query: &str, token: &str) -> f32 {
    if query == token {
        return 1.0;
    }
    let (q, t) = (query.chars().count(), token.chars().count());
    if q >= 2 && token.starts_with(query) {
        return 0.9;
    }
    if t >= 3 && query.starts_with(token) {
        return 0.8;
    }
    if q >= 3 && token.contains(query) {
        return 0.75;
    }
    // Typos rarely hit the first letter; requiring it to match rejects almost every unrelated
    // word before the (comparatively expensive) edit distance.
    if q >= 4 && q.abs_diff(t) <= 2 && query.as_bytes()[0] == token.as_bytes()[0] {
        match edit_distance(query, token) {
            1 => return 0.8,
            2 if q >= 7 => return 0.65,
            _ => {}
        }
    }
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_parsing() {
        let q = Query::new("the Save button");
        assert_eq!(q.label_words, ["save"]);
        assert_eq!(q.roles, ["button"]);
        let q = Query::new("search text field");
        assert_eq!(q.label_words, ["search"]);
        assert_eq!(q.roles, ["textfield"]);
        let q = Query::new("pop up buttons");
        assert!(q.label_words.is_empty());
        assert_eq!(q.roles, ["popupbutton"]);
        let q = Query::new("username input");
        assert_eq!(q.label_words, ["username"]);
        assert!(q.roles.contains(&"textfield") && q.roles.contains(&"textarea"));
        let q = Query::new("the");
        assert_eq!(q.words, ["the"]);
    }

    #[test]
    fn word_scores_are_ordered() {
        assert_eq!(word_similarity("save", "save"), 1.0);
        assert!(word_similarity("sav", "save") > word_similarity("ave", "save"));
        // A transposition is a single typo; two unrelated letters are not.
        assert!(word_similarity("svae", "save") > 0.0);
        assert_eq!(word_similarity("sxye", "save"), 0.0);
        assert!(word_similarity("setings", "settings") > 0.0);
        assert_eq!(word_similarity("x", "xylophone"), 0.0);
        assert_eq!(word_similarity("open", "close"), 0.0);
    }

    #[test]
    fn text_scores_prefer_tight_matches() {
        let q = vec!["save".to_string()];
        let exact = text_similarity(&q, &[], &tokens("Save"));
        let longer = text_similarity(&q, &[], &tokens("Save As…"));
        let wordy = text_similarity(&q, &[], &tokens("Don't save changes to this document"));
        assert_eq!(exact, 1.0);
        assert!(exact > longer && longer > wordy && wordy > 0.0);
        assert_eq!(text_similarity(&q, &[], &tokens("Cancel")), 0.0);
        // Optional words help when present and cost nothing when absent.
        let tab = vec!["tab".to_string()];
        assert_eq!(text_similarity(&q, &tab, &tokens("Save")), 1.0);
        assert_eq!(text_similarity(&q, &tab, &tokens("Save Tab")), 1.0);
        assert!(text_similarity(&q, &[], &tokens("Save Tab")) < 1.0);
    }
}
