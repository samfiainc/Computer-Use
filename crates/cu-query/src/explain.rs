//! Explain mode: for a selector that matches nothing, say which compound stopped matching,
//! which test emptied the result, and which elements came closest — with what they have
//! instead and a selector for each. This is what lets an agent fix a selector in one round
//! trip instead of guessing.

use std::fmt;

use cu_core::Element;

use crate::ast::*;
use crate::error::edit_distance;
use crate::index::Index;
use crate::parser::suspicious_role;
use crate::path::{AsRoot, ElementPath};
use crate::roles;
use crate::selector::{describe, Selector};

/// How many near misses an explanation lists per alternative.
const MAX_MISSES: usize = 5;

/// Why a selector matches what it matches — and, when it matches nothing, where it goes wrong
/// and what came closest. Produced by [`Selector::explain`] and [`Index::explain`].
///
/// `Display` renders a compact report meant to be shown to a person or a language model:
///
/// ```text
/// `window button[title="Sav"]` matches nothing
///   `window` matches 2 elements
///   `window button` matches 5 elements, but none of them match `[title="Sav"]`
///   nearest misses:
///     - AXButton "Save" #save @(780,650 90x30) at /1/2/10: title is "Save" — use `#save`
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Explanation {
    /// The selector, in canonical form.
    pub selector: String,
    /// Number of matching elements.
    pub matches: usize,
    /// One report per comma-separated alternative, in order.
    pub alternatives: Vec<AlternativeReport>,
}

/// The explanation of one alternative of a selector list.
#[derive(Debug, Clone, PartialEq)]
pub struct AlternativeReport {
    /// This alternative, in canonical form.
    pub selector: String,
    /// Its number of matches.
    pub matches: usize,
    /// Match counts of each prefix: `window` → 2, `window button` → 5, … Stops at the first
    /// prefix that matches nothing.
    pub steps: Vec<StepReport>,
    /// Where matching stops, when this alternative matches nothing.
    pub failure: Option<Failure>,
    /// The elements that came closest, best first (empty when the alternative matches).
    pub near_misses: Vec<NearMiss>,
}

/// The number of matches of one prefix of a selector.
#[derive(Debug, Clone, PartialEq)]
pub struct StepReport {
    /// The prefix, in canonical form.
    pub selector: String,
    /// How many elements it matches.
    pub matches: usize,
}

/// Where an alternative stops matching.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    /// Index (0-based, left to right) of the compound that empties the result.
    pub compound: usize,
    /// That compound, in canonical form.
    pub compound_text: String,
    /// The first test of the compound (the role, or one part) that empties the result.
    pub part: Option<String>,
    /// A one-line explanation.
    pub reason: String,
}

/// An element that almost matched.
#[derive(Debug, Clone, PartialEq)]
pub struct NearMiss {
    /// Where the element is.
    pub path: ElementPath,
    /// Role, label, identifier and frame, as in [`describe`].
    pub description: String,
    /// A selector that matches exactly this element, when one could be generated.
    pub selector: Option<String>,
    /// The tests of the failing compound this element does not pass, as selector text. A miss
    /// that has the right properties but sits in the wrong place fails `(position)`.
    pub failed: Vec<String>,
    /// What the element has instead, for the failed tests that read a property:
    /// `title is "Save"`, `role is AXLink`, `is disabled`.
    pub actual: Vec<String>,
    /// Closeness in `0.0..=1.0`: the share of tests passed, adjusted by how similar the failed
    /// texts are.
    pub score: f32,
}

impl Selector {
    /// Explain how this selector fares against `tree`; see [`Explanation`]. Builds a temporary
    /// [`Index`]; use [`Index::explain`] to reuse one.
    pub fn explain(&self, tree: &(impl AsRoot + ?Sized)) -> Explanation {
        Index::new(tree).explain(self)
    }
}

impl Index<'_> {
    /// Explain how `selector` fares against this tree; see [`Explanation`].
    pub fn explain(&self, selector: &Selector) -> Explanation {
        let alternatives: Vec<AlternativeReport> =
            selector.ast().selectors.iter().map(|complex| self.explain_complex(complex)).collect();
        Explanation { selector: selector.to_string(), matches: self.count(selector), alternatives }
    }

    fn explain_complex(&self, complex: &ComplexSelector) -> AlternativeReport {
        let compounds: Vec<&CompoundSelector> = complex.compounds().collect();
        let mut steps = Vec::new();
        let mut failing = None;
        for (n, compound) in compounds.iter().enumerate() {
            let sel = prefix(complex, n, (*compound).clone());
            let matches = self.count(&sel);
            steps.push(StepReport { selector: sel.to_string(), matches });
            if matches == 0 {
                failing = Some(n);
                break;
            }
        }
        let whole = single(complex.clone());
        let matches = steps.last().map_or(0, |s| if failing.is_some() { 0 } else { s.matches });
        let Some(n) = failing else {
            return AlternativeReport {
                selector: whole.to_string(),
                matches,
                steps,
                failure: None,
                near_misses: vec![],
            };
        };
        let compound = compounds[n];
        let units = units(compound);
        // The context: elements standing in the right relation to the matches so far.
        let any = CompoundSelector { role: Some(RoleSelector::Any), ..Default::default() };
        let context_sel = prefix(complex, n, any);
        let context = self.addresses(&context_sel);

        // The first test that empties the result, adding tests one at a time.
        let mut part = None;
        let mut reason = None;
        for j in 0..units.len() {
            let partial = compose(&units[..=j]);
            if self.count(&prefix(complex, n, partial)) > 0 {
                continue;
            }
            let culprit = &units[j];
            let text = culprit.to_string();
            // A role that exists nowhere is most likely a typo.
            if let Unit::Role(name) = culprit {
                if self.count(&single(ComplexSelector::single(culprit.compound()))) == 0 {
                    reason = Some(match suspicious_role(name) {
                        Some(fix) => format!("no element has role `{name}`; did you mean `{fix}`?"),
                        None => format!("no element has role `{name}`"),
                    });
                }
            }
            if reason.is_none() {
                let before = prefix(complex, n, compose(&units[..j]));
                let hits = self.count(&before);
                reason = Some(if n == 0 && j == 0 {
                    format!("nothing matches `{text}`")
                } else {
                    format!(
                        "`{before}` matches {hits} element{}, but none of them match `{text}`",
                        plural(hits)
                    )
                });
            }
            part = Some(text);
            break;
        }
        let reason = reason.unwrap_or_else(|| {
            let before = steps.len().checked_sub(2).map(|i| &steps[i]);
            match before {
                Some(b) => format!(
                    "`{}` matches {} element{}, but `{}` matches none",
                    b.selector,
                    b.matches,
                    plural(b.matches),
                    steps.last().map(|s| s.selector.as_str()).unwrap_or_default()
                ),
                None => format!("nothing matches `{compound}`"),
            }
        });

        let near_misses = self.near_misses(complex, n, &units, &context);
        let failure = Some(Failure { compound: n, compound_text: compound.to_string(), part, reason });
        AlternativeReport { selector: whole.to_string(), matches: 0, steps, failure, near_misses }
    }

    /// Rank the elements in `context` by how many of `units` they pass; add elements that pass
    /// all of them but sit in the wrong place.
    fn near_misses(
        &self,
        complex: &ComplexSelector,
        n: usize,
        units: &[Unit],
        context: &[usize],
    ) -> Vec<NearMiss> {
        let sets: Vec<Vec<usize>> =
            units.iter().map(|u| self.addresses(&prefix(complex, n, u.compound()))).collect();
        // (weighted failures, similarity, node, failed units). A wrong role weighs double: an
        // element of the requested kind in the wrong state is a better guess than another kind.
        let weight = |u: usize| if matches!(units[u], Unit::Role(_)) { 2 } else { 1 };
        let mut scored: Vec<(usize, f32, u32, Vec<usize>)> = Vec::new();
        let by_address = self.address_map();
        for &a in context {
            let failed: Vec<usize> =
                (0..units.len()).filter(|&u| sets[u].binary_search(&a).is_err()).collect();
            if failed.is_empty() || failed.len() == units.len() && units.len() > 1 {
                continue; // matches (cannot happen here) or shares nothing with the compound
            }
            let Some(&node) = by_address.get(&a) else { continue };
            let el = self.nodes[node as usize];
            let similarity =
                failed.iter().map(|&u| units[u].similarity(el)).sum::<f32>() / failed.len() as f32;
            scored.push((failed.iter().map(|&u| weight(u)).sum(), similarity, node, failed));
        }
        scored.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)).then(a.2.cmp(&b.2)));
        let total = (0..units.len()).map(weight).sum::<usize>().max(1) as f32;
        let mut out: Vec<NearMiss> = scored
            .into_iter()
            .take(MAX_MISSES)
            .map(|(weighted, similarity, node, failed)| {
                let el = self.nodes[node as usize];
                let passed = 1.0 - weighted as f32 / total;
                NearMiss {
                    path: self.path_of(node),
                    description: describe(el),
                    selector: self.selector_for(&self.path_of(node)).map(|s| s.to_string()),
                    failed: failed.iter().map(|&u| units[u].to_string()).collect(),
                    actual: failed.iter().filter_map(|&u| units[u].actual(el)).collect(),
                    score: (0.7 * passed + 0.3 * similarity).clamp(0.0, 1.0),
                }
            })
            .collect();

        // Right properties, wrong place: the compound on its own matches, just not here.
        if n > 0 {
            let alone =
                single(ComplexSelector::single(complex.compounds().nth(n).expect("in range").clone()));
            for m in self.select_all(&alone).into_iter().take(2) {
                let left = prefix_text(complex, n);
                out.push(NearMiss {
                    description: describe(m.element),
                    selector: self.selector_for(&m.path).map(|s| s.to_string()),
                    path: m.path,
                    failed: vec!["(position)".to_string()],
                    actual: vec![format!("not where `{left}` puts it")],
                    score: 0.6,
                });
            }
            out.sort_by(|a, b| b.score.total_cmp(&a.score));
            out.truncate(MAX_MISSES);
        }
        out
    }

    /// Addresses of the elements `selector` matches, sorted.
    fn addresses(&self, selector: &Selector) -> Vec<usize> {
        let mut out: Vec<usize> = self.select_all(selector).iter().map(|m| addr(m.element)).collect();
        out.sort_unstable();
        out
    }

    fn address_map(&self) -> crate::index::FxMap<usize, u32> {
        self.nodes.iter().enumerate().map(|(i, el)| (addr(el), i as u32)).collect()
    }
}

fn addr(el: &Element) -> usize {
    el as *const Element as usize
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// One test of a compound, for scoring near misses.
#[derive(Debug, Clone)]
enum Unit {
    Role(String),
    Part(PartKind),
}

impl Unit {
    fn compound(&self) -> CompoundSelector {
        compose(std::slice::from_ref(self))
    }

    /// How similar the element's corresponding text is to what this unit asks for (0..=1).
    fn similarity(&self, el: &Element) -> f32 {
        let (want, have): (&str, Option<&str>) = match self {
            Unit::Role(name) => (name.as_str(), Some(roles::strip_ax(&el.role))),
            Unit::Part(PartKind::Id(id)) => (id, el.identifier.as_deref()),
            Unit::Part(PartKind::Label(l)) => (l, el.label()),
            Unit::Part(PartKind::Attr(AttrTest { attr, matcher: Some(m) })) if m.op != AttrOp::Regex => {
                (&m.value, attr.get(el))
            }
            Unit::Part(PartKind::Pseudo(Pseudo::Text(t) | Pseudo::TextNormalized(t))) => (t, el.label()),
            _ => return 0.0,
        };
        let Some(have) = have else { return 0.0 };
        let (want, have) = (want.to_lowercase(), have.to_lowercase());
        if have.contains(&want) || want.contains(&have) && !have.is_empty() {
            return 0.9;
        }
        let longest = want.chars().count().max(have.chars().count()).max(1);
        if longest > 120 {
            return 0.0;
        }
        1.0 - edit_distance(&want, &have) as f32 / longest as f32
    }

    /// What the element has instead, for units that read a property.
    fn actual(&self, el: &Element) -> Option<String> {
        let quote = |s: &str| {
            let mut out = String::new();
            let short: String = s.chars().take(60).collect();
            let _ = write_quoted(&mut out, &short);
            if short.len() < s.len() {
                out.insert(out.len() - 1, '…');
            }
            out
        };
        let text = |what: &str, v: Option<&str>| match v.filter(|s| !s.is_empty()) {
            Some(s) => format!("{what} is {}", quote(s)),
            None => format!("has no {what}"),
        };
        Some(match self {
            Unit::Role(_) => format!("role is {}", el.role),
            Unit::Part(p) => match p {
                PartKind::Id(_) => text("identifier", el.identifier.as_deref()),
                PartKind::Label(_) => text("label", el.label()),
                PartKind::Attr(a) => text(a.attr.name(), a.attr.get(el)),
                PartKind::Compare(c) => match c.prop.get(el) {
                    Some(v) if c.prop.is_boolean() => format!("{} is {}", c.prop.name(), v == 1.0),
                    Some(v) => format!("{} is {v}", c.prop.name()),
                    None => "has no frame".to_string(),
                },
                PartKind::Pseudo(p) => match p {
                    Pseudo::Enabled | Pseudo::Disabled => {
                        (if el.enabled { "is enabled" } else { "is disabled" }).to_string()
                    }
                    Pseudo::Focused => "is not focused".to_string(),
                    Pseudo::Selected => "is not selected".to_string(),
                    Pseudo::Visible | Pseudo::Within { .. } | Pseudo::VisibleIn { .. } => match el.frame {
                        Some(f) => format!("frame is ({},{} {}x{})", f.x, f.y, f.width, f.height),
                        None => "has no frame".to_string(),
                    },
                    Pseudo::Actionable | Pseudo::HasAction(_) if el.actions.is_empty() => {
                        "has no actions".to_string()
                    }
                    Pseudo::Actionable | Pseudo::HasAction(_) => {
                        format!("actions are {}", el.actions.join(", "))
                    }
                    Pseudo::Text(_) | Pseudo::TextNormalized(_) => text("label", el.label()),
                    _ => return None,
                },
            },
        })
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unit::Role(name) => f.write_str(name),
            Unit::Part(p) => p.fmt(f),
        }
    }
}

/// The tests of a compound: its role (unless `*` or implicit), then each part.
fn units(c: &CompoundSelector) -> Vec<Unit> {
    let mut out = Vec::with_capacity(c.parts.len() + 1);
    if let Some(RoleSelector::Role(name)) = &c.role {
        out.push(Unit::Role(name.clone()));
    }
    out.extend(c.parts.iter().map(|p| Unit::Part(p.kind.clone())));
    out
}

/// A compound made of these units (`*` when empty).
fn compose(units: &[Unit]) -> CompoundSelector {
    let mut c = CompoundSelector::default();
    for u in units {
        match u {
            Unit::Role(name) => c.role = Some(RoleSelector::Role(name.clone())),
            Unit::Part(p) => c.parts.push(p.clone().into()),
        }
    }
    if c.role.is_none() && c.parts.is_empty() {
        c.role = Some(RoleSelector::Any);
    }
    c
}

/// The selector made of the first `n` compounds of `complex` followed by `last` (in place of
/// compound `n`).
fn prefix(complex: &ComplexSelector, n: usize, last: CompoundSelector) -> Selector {
    let mut sel = ComplexSelector::single(if n == 0 { last.clone() } else { complex.first.clone() });
    if n > 0 {
        sel.rest = complex.rest[..n - 1].to_vec();
        sel.rest.push((complex.rest[n - 1].0, last));
    }
    single(sel)
}

/// The text of the first `n` compounds and the combinator after them: `window > `.
fn prefix_text(complex: &ComplexSelector, n: usize) -> String {
    let mut sel = ComplexSelector::single(complex.first.clone());
    sel.rest = complex.rest[..n - 1].to_vec();
    format!("{sel}{}", complex.rest[n - 1].0).trim_end().to_string()
}

fn single(complex: ComplexSelector) -> Selector {
    Selector::from_ast(SelectorList { span: complex.span, selectors: vec![complex] })
}

impl fmt::Display for Explanation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.matches {
            0 => write!(f, "`{}` matches nothing", self.selector)?,
            n => write!(f, "`{}` matches {n} element{}", self.selector, plural(n))?,
        }
        let several = self.alternatives.len() > 1;
        for alt in &self.alternatives {
            let indent = if several { "    " } else { "  " };
            if several {
                write!(
                    f,
                    "\n  `{}`: {} match{}",
                    alt.selector,
                    alt.matches,
                    if alt.matches == 1 { "" } else { "es" }
                )?;
            }
            let shown = alt.steps.len().saturating_sub(usize::from(alt.failure.is_some()));
            for step in &alt.steps[..shown] {
                write!(
                    f,
                    "\n{indent}`{}` matches {} element{}",
                    step.selector,
                    step.matches,
                    plural(step.matches)
                )?;
            }
            if let Some(failure) = &alt.failure {
                write!(f, "\n{indent}{}", failure.reason)?;
            }
            if !alt.near_misses.is_empty() {
                write!(f, "\n{indent}nearest misses:")?;
                for m in &alt.near_misses {
                    write!(f, "\n{indent}  - {} at {}", m.description, m.path)?;
                    if !m.actual.is_empty() {
                        write!(f, ": {}", m.actual.join(", "))?;
                    } else if !m.failed.is_empty() {
                        write!(f, ": fails {}", m.failed.join(", "))?;
                    }
                    if let Some(s) = &m.selector {
                        write!(f, " — use `{s}`")?;
                    }
                }
            }
        }
        Ok(())
    }
}
