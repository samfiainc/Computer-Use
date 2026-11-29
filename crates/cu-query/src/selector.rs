//! [`Selector`]: a parsed, compiled, ready-to-run selector, and the query entry points.

use std::fmt;
use std::str::FromStr;

use cu_core::Element;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ast::*;
use crate::error::{CandidateSummary, ParseError, QueryError};
use crate::eval::{self, Source, Walk};
use crate::index::Index;
use crate::parser::{self, suspicious_role};
use crate::path::{AsRoot, ElementPath, Match};
use crate::program::Program;

/// How many candidates an [`QueryError::Ambiguous`] error lists.
const MAX_LISTED: usize = 5;

/// A parsed and compiled selector.
///
/// Parse once and reuse: parsing and compiling cost a few microseconds, matching does not
/// allocate per element. `Display` (and serde) produce canonical selector text that parses
/// back to an equal selector.
///
/// ```
/// use cu_core::Element;
/// use cu_query::Selector;
///
/// let mut save = Element::new("AXButton");
/// save.title = Some("Save".into());
/// let mut window = Element::new("AXWindow");
/// window.title = Some("Settings".into());
/// window.children.push(save);
///
/// let selector: Selector = r#"window[title~="settings"] button[title="Save"]:enabled"#.parse().unwrap();
/// let found = selector.select_one(&window).unwrap();
/// assert_eq!(found.element.title.as_deref(), Some("Save"));
/// assert_eq!(found.path.to_string(), "/0");
/// ```
#[derive(Clone)]
pub struct Selector {
    ast: SelectorList,
    program: Program,
}

impl Selector {
    /// Parse and compile selector text.
    pub fn parse(source: &str) -> Result<Selector, ParseError> {
        parser::parse(source).map(Selector::from_ast)
    }

    /// Compile a syntax tree built by hand (or by [`parse`](crate::parse)).
    pub fn from_ast(ast: SelectorList) -> Selector {
        let program = Program::compile(&ast);
        Selector { ast, program }
    }

    /// The syntax tree.
    pub fn ast(&self) -> &SelectorList {
        &self.ast
    }

    pub(crate) fn program(&self) -> &Program {
        &self.program
    }

    /// Every matching element, in document order.
    pub fn select_all<'t>(&self, tree: &'t (impl AsRoot + ?Sized)) -> Vec<Match<'t>> {
        all(&*source(tree.as_root(), &self.program), &self.program)
    }

    /// The first matching element in document order. Stops walking as soon as it is found.
    pub fn select_first<'t>(&self, tree: &'t (impl AsRoot + ?Sized)) -> Option<Match<'t>> {
        first(&*source(tree.as_root(), &self.program), &self.program)
    }

    /// The single matching element. Fails with [`QueryError::NotFound`] when nothing matches
    /// and [`QueryError::Ambiguous`] (listing the candidates) when several elements do.
    pub fn select_one<'t>(&self, tree: &'t (impl AsRoot + ?Sized)) -> Result<Match<'t>, QueryError> {
        let root = tree.as_root();
        let matches = all(&*source(root, &self.program), &self.program);
        if matches.len() == 1 {
            return one(self, matches, &mut |_| 1, None, root);
        }
        // Error path: an index makes the follow-up queries cheap.
        let index = Index::new(root);
        one(self, matches, &mut |s| count(&index, &s.program), Some(&index), root)
    }

    /// Number of matching elements (cheaper than `select_all(..).len()`: no paths are built).
    pub fn count(&self, tree: &(impl AsRoot + ?Sized)) -> usize {
        count(&*source(tree.as_root(), &self.program), &self.program)
    }

    /// Whether the element at `path` matches. False if the path does not exist.
    pub fn matches(&self, tree: &(impl AsRoot + ?Sized), path: &ElementPath) -> bool {
        eval::test_path(&*source(tree.as_root(), &self.program), &self.program, path.indices())
            .unwrap_or(false)
    }
}

/// How to run `program` over a plain tree: by walking it, or through a structural index when
/// the program looks below elements (`:has`), which an index answers in linear time.
fn source<'t>(root: &'t Element, program: &Program) -> Box<dyn Source<'t> + 't> {
    if program.looks_down {
        Box::new(Index::structural(root))
    } else {
        Box::new(Walk::new(root))
    }
}

impl<'t> Index<'t> {
    /// Every matching element, in document order.
    pub fn select_all(&self, selector: &Selector) -> Vec<Match<'t>> {
        all(self, &selector.program)
    }

    /// The first matching element in document order.
    pub fn select_first(&self, selector: &Selector) -> Option<Match<'t>> {
        first(self, &selector.program)
    }

    /// The single matching element; see [`Selector::select_one`].
    pub fn select_one(&self, selector: &Selector) -> Result<Match<'t>, QueryError> {
        one(selector, all(self, &selector.program), &mut |s| count(self, &s.program), Some(self), self.root())
    }

    /// Number of matching elements.
    pub fn count(&self, selector: &Selector) -> usize {
        count(self, &selector.program)
    }

    /// Whether the element at `path` matches. False if the path does not exist.
    pub fn matches(&self, selector: &Selector, path: &ElementPath) -> bool {
        eval::test_path(self, &selector.program, path.indices()).unwrap_or(false)
    }
}

pub(crate) fn all<'t, S: Source<'t> + ?Sized>(src: &S, program: &Program) -> Vec<Match<'t>> {
    let mut out = Vec::new();
    eval::run(src, program, &mut |h| {
        out.push(Match { element: h.element(), path: h.path() });
        false
    });
    out
}

fn first<'t, S: Source<'t> + ?Sized>(src: &S, program: &Program) -> Option<Match<'t>> {
    let mut out = None;
    eval::run(src, program, &mut |h| {
        out = Some(Match { element: h.element(), path: h.path() });
        true
    });
    out
}

pub(crate) fn count<'t, S: Source<'t> + ?Sized>(src: &S, program: &Program) -> usize {
    let mut n = 0;
    eval::run(src, program, &mut |_| {
        n += 1;
        false
    });
    n
}

/// Turn a result set into exactly one match or a helpful error.
fn one<'t>(
    selector: &Selector,
    mut matches: Vec<Match<'t>>,
    count: &mut dyn FnMut(&Selector) -> usize,
    index: Option<&Index<'t>>,
    root: &'t Element,
) -> Result<Match<'t>, QueryError> {
    match matches.len() {
        1 => Ok(matches.pop().expect("length checked")),
        0 => {
            let mut hint = not_found_hint(selector, count);
            // Name the closest element, so a caller can correct the selector without asking.
            // When a role exists nowhere, elements of other roles are not useful suggestions.
            let typo = hint.as_deref().is_some_and(|h| h.starts_with("no element has role"));
            if let (Some(index), [_], false) = (index, selector.ast().selectors.as_slice(), typo) {
                let explanation = index.explain(selector);
                if let Some(miss) = explanation.alternatives.first().and_then(|a| a.near_misses.first()) {
                    let what = match &miss.selector {
                        Some(s) => format!("`{s}`"),
                        None => miss.description.clone(),
                    };
                    let mut nearest = format!("nearest: {what}");
                    if !miss.actual.is_empty() {
                        nearest.push_str(&format!(" ({})", miss.actual.join(", ")));
                    }
                    hint = Some(match hint {
                        Some(h) => format!("{h}; {nearest}"),
                        None => nearest,
                    });
                }
            }
            Err(QueryError::NotFound { selector: selector.to_string(), hint })
        }
        n => {
            // Error path only: an index makes generating a selector per candidate cheap.
            let built;
            let index = match index {
                Some(index) => index,
                None => {
                    built = Index::new(root);
                    &built
                }
            };
            let candidates = matches
                .iter()
                .take(MAX_LISTED)
                .map(|m| CandidateSummary {
                    path: m.path.clone(),
                    description: describe(m.element),
                    selector: index.selector_for(&m.path).map(|s| s.to_string()),
                })
                .collect();
            Err(QueryError::Ambiguous { selector: selector.to_string(), count: n, candidates })
        }
    }
}

/// A one-line description of an element: role, label, identifier and frame.
pub fn describe(el: &Element) -> String {
    use fmt::Write as _;
    let mut out = if el.role.is_empty() { "(no role)".to_string() } else { el.role.clone() };
    if let Some(label) = el.label() {
        let mut short: String = label.chars().take(40).collect();
        if short.len() < label.len() {
            short.push('…');
        }
        out.push(' ');
        let _ = write_quoted(&mut out, &short);
    }
    if let Some(id) = el.identifier.as_deref().filter(|s| !s.is_empty()) {
        let _ = write!(out, " #{id}");
    }
    if let Some(f) = el.frame {
        let _ = write!(out, " @({},{} {}x{})", f.x, f.y, f.width, f.height);
    }
    if !el.enabled {
        out.push_str(" (disabled)");
    }
    out
}

/// Explain why nothing matched: a misspelled role, or the first step of the selector at which
/// the result set becomes empty.
fn not_found_hint(selector: &Selector, count: &mut dyn FnMut(&Selector) -> usize) -> Option<String> {
    fn roles_in<'a>(selector: &'a ComplexSelector, out: &mut Vec<&'a str>) {
        for compound in selector.compounds() {
            if let Some(RoleSelector::Role(name)) = &compound.role {
                out.push(name);
            }
            for part in &compound.parts {
                match &part.kind {
                    PartKind::Pseudo(
                        Pseudo::Not(l)
                        | Pseudo::Below(l)
                        | Pseudo::Above(l)
                        | Pseudo::LeftOf(l)
                        | Pseudo::RightOf(l),
                    ) => l.selectors.iter().for_each(|s| roles_in(s, out)),
                    PartKind::Pseudo(Pseudo::Has(rels)) => {
                        rels.iter().for_each(|r| roles_in(&r.selector, out))
                    }
                    PartKind::Pseudo(Pseudo::Near { anchor, .. }) => roles_in(anchor, out),
                    _ => {}
                }
            }
        }
    }
    let mut names = Vec::new();
    selector.ast.selectors.iter().for_each(|s| roles_in(s, &mut names));
    for name in names {
        let alone = Selector::from_ast(single(CompoundSelector {
            role: Some(RoleSelector::Role(name.to_string())),
            ..Default::default()
        }));
        if count(&alone) == 0 {
            return Some(match suspicious_role(name) {
                Some(fix) => format!("no element has role `{name}`; did you mean `{fix}`?"),
                None => format!("no element has role `{name}`"),
            });
        }
    }

    // Find the shortest prefix of the (single) selector that already matches nothing.
    let [complex] = selector.ast.selectors.as_slice() else { return None };
    let compounds: Vec<&CompoundSelector> = complex.compounds().collect();
    let prefix = |n: usize, last: CompoundSelector| {
        let mut sel = ComplexSelector::single(if n == 0 { last.clone() } else { complex.first.clone() });
        if n > 0 {
            sel.rest = complex.rest[..n - 1].to_vec();
            sel.rest.push((complex.rest[n - 1].0, last));
        }
        Selector::from_ast(SelectorList { span: sel.span, selectors: vec![sel] })
    };
    let mut matched_before: Option<(String, usize)> = None;
    for (n, compound) in compounds.iter().enumerate() {
        let whole = prefix(n, (*compound).clone());
        let hits = count(&whole);
        if hits > 0 {
            matched_before = Some((whole.to_string(), hits));
            continue;
        }
        // This compound is where it goes wrong; find the first part that empties the result.
        for keep in 0..compound.parts.len() {
            let mut partial = (*compound).clone();
            partial.parts.truncate(keep + 1);
            if count(&prefix(n, partial.clone())) == 0 {
                partial.parts.truncate(keep);
                let before = prefix(n, partial);
                let culprit = &compound.parts[keep].kind;
                return Some(if keep == 0 && compound.role.is_none() {
                    format!("nothing matches `{culprit}`{}", after(&matched_before))
                } else {
                    format!(
                        "`{before}` matches {} element(s), but none of them match `{culprit}`",
                        count(&before)
                    )
                });
            }
        }
        return matched_before
            .map(|(text, hits)| format!("`{text}` matches {hits} element(s), but `{whole}` matches none"));
    }
    None
}

fn after(matched: &Option<(String, usize)>) -> String {
    matched.as_ref().map(|(text, hits)| format!(" after `{text}` ({hits} match(es))")).unwrap_or_default()
}

fn single(compound: CompoundSelector) -> SelectorList {
    SelectorList { span: compound.span, selectors: vec![ComplexSelector::single(compound)] }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.ast.fmt(f)
    }
}

impl fmt::Debug for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Selector({})", self.ast)
    }
}

impl PartialEq for Selector {
    fn eq(&self, other: &Selector) -> bool {
        self.ast == other.ast
    }
}

impl FromStr for Selector {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Selector::parse(s)
    }
}

impl TryFrom<&str> for Selector {
    type Error = ParseError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Selector::parse(s)
    }
}

impl From<SelectorList> for Selector {
    fn from(ast: SelectorList) -> Self {
        Selector::from_ast(ast)
    }
}

/// Serializes as canonical selector text.
impl Serialize for Selector {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Deserializes from selector text; parse errors are reported with their caret diagnostics.
impl<'de> Deserialize<'de> for Selector {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        Selector::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// Parse `selector` and return every match in `tree`, in document order.
pub fn select_all<'t>(
    tree: &'t (impl AsRoot + ?Sized),
    selector: &str,
) -> Result<Vec<Match<'t>>, QueryError> {
    Ok(Selector::parse(selector)?.select_all(tree))
}

/// Parse `selector` and return the first match in `tree`, or `None`.
pub fn select_first<'t>(
    tree: &'t (impl AsRoot + ?Sized),
    selector: &str,
) -> Result<Option<Match<'t>>, QueryError> {
    Ok(Selector::parse(selector)?.select_first(tree))
}

/// Parse `selector` and return its only match in `tree`; see [`Selector::select_one`].
pub fn select_one<'t>(tree: &'t (impl AsRoot + ?Sized), selector: &str) -> Result<Match<'t>, QueryError> {
    Selector::parse(selector)?.select_one(tree)
}

/// Parse `selector` and test the element at `path`; see [`Selector::matches`].
pub fn matches(
    tree: &(impl AsRoot + ?Sized),
    path: &ElementPath,
    selector: &str,
) -> Result<bool, QueryError> {
    Ok(Selector::parse(selector)?.matches(tree, path))
}
