//! The typed syntax tree of a selector. Every node carries the [`Span`] it was parsed from, and
//! `Display` prints canonical selector text that parses back to an equal tree.

use std::fmt;

use cu_core::Element;

use crate::error::Span;
use crate::roles;

/// One or more selectors separated by `,`; an element matches if it matches any of them.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectorList {
    /// The alternatives, in source order. Never empty for a parsed selector.
    pub selectors: Vec<ComplexSelector>,
    /// Source location.
    pub span: Span,
}

/// Compound selectors joined by combinators, e.g. `window > toolbar button`.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplexSelector {
    /// The leftmost compound.
    pub first: CompoundSelector,
    /// Each following compound with the combinator that precedes it. The last one is the
    /// *subject*: the element the selector actually selects.
    pub rest: Vec<(Combinator, CompoundSelector)>,
    /// Source location.
    pub span: Span,
}

impl ComplexSelector {
    /// A selector consisting of a single compound.
    pub fn single(compound: CompoundSelector) -> Self {
        Self { span: compound.span, first: compound, rest: Vec::new() }
    }

    /// The compound describing the selected element (the rightmost one).
    pub fn subject(&self) -> &CompoundSelector {
        self.rest.last().map_or(&self.first, |(_, c)| c)
    }

    /// All compounds, left to right.
    pub fn compounds(&self) -> impl Iterator<Item = &CompoundSelector> {
        std::iter::once(&self.first).chain(self.rest.iter().map(|(_, c)| c))
    }
}

/// How two compounds relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Combinator {
    /// `a b` — `b` is somewhere inside `a`.
    Descendant,
    /// `a > b` — `b` is a direct child of `a`.
    Child,
    /// `a + b` — `b` is the sibling immediately after `a`.
    NextSibling,
    /// `a ~ b` — `b` is a later sibling of `a`.
    SubsequentSibling,
}

impl Combinator {
    /// The symbol as written (`" "` for descendant).
    pub fn symbol(self) -> &'static str {
        match self {
            Combinator::Descendant => " ",
            Combinator::Child => ">",
            Combinator::NextSibling => "+",
            Combinator::SubsequentSibling => "~",
        }
    }
}

/// Conditions on a single element: an optional role followed by any number of parts,
/// e.g. `button#save[title^="Sa"]:enabled`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompoundSelector {
    /// The role test; `None` when the compound starts directly with a part (implicit `*`).
    pub role: Option<RoleSelector>,
    /// Further tests, all of which must hold.
    pub parts: Vec<Part>,
    /// Source location.
    pub span: Span,
}

/// The leading role test of a compound.
#[derive(Debug, Clone, PartialEq)]
pub enum RoleSelector {
    /// `*` — any role.
    Any,
    /// A role name as written: `button`, `AXButton`, `text-field`, …
    Role(String),
}

impl RoleSelector {
    /// The lowercase, `AX`-less role this refers to after alias resolution (`None` for `*`).
    pub fn canonical(&self) -> Option<String> {
        match self {
            RoleSelector::Any => None,
            RoleSelector::Role(name) => Some(roles::canonical(name)),
        }
    }
}

/// One test inside a compound selector.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// What is tested.
    pub kind: PartKind,
    /// Source location.
    pub span: Span,
}

impl From<PartKind> for Part {
    fn from(kind: PartKind) -> Self {
        Part { kind, span: Span::default() }
    }
}

/// The kinds of test a compound can contain.
#[derive(Debug, Clone, PartialEq)]
pub enum PartKind {
    /// `#save` — the identifier equals this exactly.
    Id(String),
    /// `"Save"` — the element's label (title, else description, else value) equals this exactly.
    Label(String),
    /// `[title="Save"]`, `[value]`, …
    Attr(AttrTest),
    /// `:enabled`, `:has(...)`, …
    Pseudo(Pseudo),
    /// `[width>100]`, `[enabled]`, `[children=0]` — a numeric or boolean property.
    Compare(Comparison),
}

/// Numeric and boolean element properties, compared with `=`, `!=`, `<`, `<=`, `>`, `>=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Prop {
    /// Left edge of the frame.
    X,
    /// Top edge of the frame.
    Y,
    /// Frame width.
    Width,
    /// Frame height.
    Height,
    /// Right edge of the frame (`x + width`).
    Right,
    /// Bottom edge of the frame (`y + height`).
    Bottom,
    /// Horizontal centre of the frame.
    CenterX,
    /// Vertical centre of the frame.
    CenterY,
    /// Number of children.
    Children,
    /// `AXEnabled` (true / false).
    Enabled,
    /// `AXFocused` (true / false).
    Focused,
    /// `AXSelected` (true / false).
    Selected,
}

impl Prop {
    /// Every property, for error messages.
    pub const ALL: [Prop; 12] = [
        Prop::X,
        Prop::Y,
        Prop::Width,
        Prop::Height,
        Prop::Right,
        Prop::Bottom,
        Prop::CenterX,
        Prop::CenterY,
        Prop::Children,
        Prop::Enabled,
        Prop::Focused,
        Prop::Selected,
    ];

    /// The canonical name used in selectors.
    pub fn name(self) -> &'static str {
        match self {
            Prop::X => "x",
            Prop::Y => "y",
            Prop::Width => "width",
            Prop::Height => "height",
            Prop::Right => "right",
            Prop::Bottom => "bottom",
            Prop::CenterX => "center-x",
            Prop::CenterY => "center-y",
            Prop::Children => "children",
            Prop::Enabled => "enabled",
            Prop::Focused => "focused",
            Prop::Selected => "selected",
        }
    }

    /// Parse a property name (case-insensitive; accepts `w`, `h`, `cx`, `cy`).
    pub fn from_name(name: &str) -> Option<Prop> {
        Some(match name.to_ascii_lowercase().as_str() {
            "x" | "left" => Prop::X,
            "y" | "top" => Prop::Y,
            "width" | "w" => Prop::Width,
            "height" | "h" => Prop::Height,
            "right" => Prop::Right,
            "bottom" => Prop::Bottom,
            "center-x" | "cx" => Prop::CenterX,
            "center-y" | "cy" => Prop::CenterY,
            "children" => Prop::Children,
            "enabled" => Prop::Enabled,
            "focused" => Prop::Focused,
            "selected" => Prop::Selected,
            _ => return None,
        })
    }

    /// True for `enabled`, `focused` and `selected`, whose values are `true` / `false`.
    pub fn is_boolean(self) -> bool {
        matches!(self, Prop::Enabled | Prop::Focused | Prop::Selected)
    }

    /// Read this property from an element. Frame properties are `None` without a frame;
    /// booleans read as 1.0 / 0.0.
    #[inline]
    pub fn get(self, el: &Element) -> Option<f64> {
        let frame = || el.frame;
        Some(match self {
            Prop::X => frame()?.x,
            Prop::Y => frame()?.y,
            Prop::Width => frame()?.width,
            Prop::Height => frame()?.height,
            Prop::Right => frame()?.right(),
            Prop::Bottom => frame()?.bottom(),
            Prop::CenterX => frame()?.center().x,
            Prop::CenterY => frame()?.center().y,
            Prop::Children => el.children.len() as f64,
            Prop::Enabled => f64::from(u8::from(el.enabled)),
            Prop::Focused => f64::from(u8::from(el.focused)),
            Prop::Selected => f64::from(u8::from(el.selected)),
        })
    }
}

/// Numeric comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CmpOp {
    /// `=`
    Eq,
    /// `!=` — also true when the property is absent (no frame).
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

impl CmpOp {
    /// The operator as written.
    pub fn symbol(self) -> &'static str {
        match self {
            CmpOp::Eq => "=",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }

    /// Apply the comparison. An absent value (`None`) satisfies only `!=`.
    #[inline]
    pub fn apply(self, actual: Option<f64>, value: f64) -> bool {
        let Some(a) = actual else { return self == CmpOp::Ne };
        match self {
            CmpOp::Eq => a == value,
            CmpOp::Ne => a != value,
            CmpOp::Lt => a < value,
            CmpOp::Le => a <= value,
            CmpOp::Gt => a > value,
            CmpOp::Ge => a >= value,
        }
    }
}

/// A property test: `[width>100]`, `[enabled=false]`. Without a comparison (`[width]`,
/// `[enabled]`) a frame property tests that the element has a frame and a boolean that it is
/// true.
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    /// Which property.
    pub prop: Prop,
    /// The comparison, if any. Booleans compare against 1.0 (true) or 0.0 (false).
    pub test: Option<(CmpOp, f64)>,
}

impl Comparison {
    /// Whether an element passes this test.
    #[inline]
    pub fn matches(&self, el: &Element) -> bool {
        let actual = self.prop.get(el);
        match self.test {
            Some((op, value)) => op.apply(actual, value),
            None if self.prop.is_boolean() => actual == Some(1.0),
            None => actual.is_some(),
        }
    }
}

/// `An+B` with an optional `of S` filter, as in CSS `:nth-child()`.
#[derive(Debug, Clone, PartialEq)]
pub struct NthChild {
    /// Step (`A`); 0 selects exactly position `b`.
    pub a: i64,
    /// Offset (`B`).
    pub b: i64,
    /// `of S`: count only siblings matching this list (and require the element to match it).
    pub of: Option<SelectorList>,
}

impl NthChild {
    /// Whether 1-based `position` is `A·n + B` for some integer `n ≥ 0`.
    pub fn matches_position(&self, position: i64) -> bool {
        let d = position - self.b;
        if self.a == 0 {
            d == 0
        } else {
            d % self.a == 0 && d / self.a >= 0
        }
    }
}

/// The element properties attribute tests can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Attr {
    /// `AXTitle`.
    Title,
    /// `AXValue`, as text.
    Value,
    /// `AXDescription`.
    Description,
    /// `AXIdentifier`.
    Identifier,
    /// The raw role string, e.g. `AXButton` (no alias resolution).
    Role,
    /// `AXSubrole`.
    Subrole,
    /// The first non-empty of title, description, value.
    Label,
}

impl Attr {
    /// Every attribute, for error messages.
    pub const ALL: [Attr; 7] = [
        Attr::Title,
        Attr::Value,
        Attr::Description,
        Attr::Identifier,
        Attr::Role,
        Attr::Subrole,
        Attr::Label,
    ];

    /// The canonical name used in selectors.
    pub fn name(self) -> &'static str {
        match self {
            Attr::Title => "title",
            Attr::Value => "value",
            Attr::Description => "description",
            Attr::Identifier => "identifier",
            Attr::Role => "role",
            Attr::Subrole => "subrole",
            Attr::Label => "label",
        }
    }

    /// Parse an attribute name (case-insensitive; accepts `id` and `desc`).
    pub fn from_name(name: &str) -> Option<Attr> {
        Some(match name.to_ascii_lowercase().as_str() {
            "title" => Attr::Title,
            "value" => Attr::Value,
            "description" | "desc" => Attr::Description,
            "identifier" | "id" => Attr::Identifier,
            "role" => Attr::Role,
            "subrole" => Attr::Subrole,
            "label" => Attr::Label,
            _ => return None,
        })
    }

    /// Read this attribute from an element.
    #[inline]
    pub fn get(self, el: &Element) -> Option<&str> {
        match self {
            Attr::Title => el.title.as_deref(),
            Attr::Value => el.value.as_deref(),
            Attr::Description => el.description.as_deref(),
            Attr::Identifier => el.identifier.as_deref(),
            Attr::Role => Some(el.role.as_str()),
            Attr::Subrole => el.subrole.as_deref(),
            Attr::Label => el.label(),
        }
    }
}

/// An attribute test. Without a matcher (`[title]`) it requires the attribute to be present
/// and non-empty.
#[derive(Debug, Clone, PartialEq)]
pub struct AttrTest {
    /// Which attribute.
    pub attr: Attr,
    /// The comparison, if any.
    pub matcher: Option<AttrMatcher>,
}

/// The comparison half of an attribute test.
#[derive(Debug, Clone, PartialEq)]
pub struct AttrMatcher {
    /// The operator.
    pub op: AttrOp,
    /// The right-hand side (a regular expression for [`AttrOp::Regex`]).
    pub value: String,
    /// The trailing `i` flag: compare case-insensitively.
    pub case_insensitive: bool,
    /// The trailing `n` flag: normalise whitespace, quotes, dashes and diacritics on both sides
    /// before comparing (see SELECTORS.md).
    pub normalize: bool,
}

/// Attribute comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttrOp {
    /// `=` — equal.
    Eq,
    /// `!=` — different, or the attribute is absent.
    Ne,
    /// `*=` — contains.
    Contains,
    /// `^=` — starts with.
    Prefix,
    /// `$=` — ends with.
    Suffix,
    /// `~=` — contains, ignoring case.
    IContains,
    /// `=~` — matches a regular expression (unanchored).
    Regex,
}

impl AttrOp {
    /// The operator as written.
    pub fn symbol(self) -> &'static str {
        match self {
            AttrOp::Eq => "=",
            AttrOp::Ne => "!=",
            AttrOp::Contains => "*=",
            AttrOp::Prefix => "^=",
            AttrOp::Suffix => "$=",
            AttrOp::IContains => "~=",
            AttrOp::Regex => "=~",
        }
    }
}

/// Pseudo-classes.
#[derive(Debug, Clone, PartialEq)]
pub enum Pseudo {
    /// `:enabled`
    Enabled,
    /// `:disabled`
    Disabled,
    /// `:focused`
    Focused,
    /// `:selected`
    Selected,
    /// `:visible` — has a frame with positive width and height.
    Visible,
    /// `:actionable` — enabled and supports at least one action.
    Actionable,
    /// `:has-action(AXPress)` — supports this action (`AX` prefix and case optional).
    HasAction(String),
    /// `:nth(n)` — the n-th match (0-based, document order) of the selector up to this point;
    /// negative counts from the end.
    Nth(i64),
    /// `:first` — same as `:nth(0)`.
    First,
    /// `:last` — same as `:nth(-1)`.
    Last,
    /// `:has(sel)` — some descendant (or child / sibling, with a leading combinator) matches.
    Has(Vec<RelativeSelector>),
    /// `:not(sel)` — the element does not match.
    Not(SelectorList),
    /// `:text("...")` — title, value or description contains this, ignoring case.
    Text(String),
    /// `:near(sel, px)` — within `px` points (default 50) of an element matching `sel`.
    Near {
        /// What to be near to.
        anchor: Box<ComplexSelector>,
        /// Maximum gap between the two frames, in points.
        distance: Option<f64>,
    },
    /// `:below(sel)`
    Below(SelectorList),
    /// `:above(sel)`
    Above(SelectorList),
    /// `:left-of(sel)`
    LeftOf(SelectorList),
    /// `:right-of(sel)`
    RightOf(SelectorList),
    /// `:within(x, y, w, h)` — the frame lies entirely inside this rectangle (global points).
    Within {
        /// Left edge.
        x: f64,
        /// Top edge.
        y: f64,
        /// Width.
        width: f64,
        /// Height.
        height: f64,
    },
    /// `:first-child` — the first of its parent's children.
    FirstChild,
    /// `:last-child` — the last of its parent's children.
    LastChild,
    /// `:only-child` — its parent's only child.
    OnlyChild,
    /// `:nth-child(An+B [of S])` — 1-based position among its siblings.
    NthChild(NthChild),
    /// `:nth-last-child(An+B [of S])` — 1-based position counted from the last sibling.
    NthLastChild(NthChild),
    /// `:closest(sel)` — selects, instead of each element matched so far, its nearest
    /// ancestor-or-self matching `sel`.
    Closest(SelectorList),
    /// `:in-window("title")` — inside (or is) a window whose title contains this, ignoring case.
    InWindow(String),
    /// `:visible-in(x, y, w, h)` — the frame overlaps this rectangle by a positive area.
    VisibleIn {
        /// Left edge.
        x: f64,
        /// Top edge.
        y: f64,
        /// Width.
        width: f64,
        /// Height.
        height: f64,
    },
    /// `:text("..." n)` — like `:text`, after normalising both sides (whitespace, quotes,
    /// dashes, diacritics).
    TextNormalized(String),
}

impl Pseudo {
    /// Every pseudo-class name, for error messages.
    pub const NAMES: [&'static str; 27] = [
        "enabled",
        "disabled",
        "focused",
        "selected",
        "visible",
        "actionable",
        "has-action",
        "nth",
        "first",
        "last",
        "has",
        "not",
        "text",
        "near",
        "below",
        "above",
        "left-of",
        "right-of",
        "within",
        "first-child",
        "last-child",
        "only-child",
        "nth-child",
        "nth-last-child",
        "closest",
        "in-window",
        "visible-in",
    ];

    /// True for `:nth`, `:first` and `:last`, which select by position in the result set.
    pub fn is_positional(&self) -> bool {
        matches!(self, Pseudo::Nth(_) | Pseudo::First | Pseudo::Last)
    }

    /// True for pseudo-classes that resolve against the whole result set or move the subject
    /// (`:nth`, `:first`, `:last`, `:closest`); these are not allowed inside `:has` / `:not`.
    pub fn is_set_level(&self) -> bool {
        self.is_positional() || matches!(self, Pseudo::Closest(_))
    }
}

/// A selector inside `:has(...)`, optionally starting with a combinator (`:has(> button)`).
#[derive(Debug, Clone, PartialEq)]
pub struct RelativeSelector {
    /// How the selector's leftmost compound relates to the element `:has` is attached to.
    /// `None` means descendant.
    pub combinator: Option<Combinator>,
    /// The selector itself.
    pub selector: ComplexSelector,
}

// ---------------------------------------------------------------------------------------------
// Display
// ---------------------------------------------------------------------------------------------

/// Write `s` as a double-quoted selector string.
pub(crate) fn write_quoted(f: &mut impl fmt::Write, s: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c if c.is_control() => write!(f, "\\u{{{:x}}}", c as u32)?,
            c => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

/// Whether `s` lexes as a single identifier token.
pub(crate) fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Whether `s` can be written as `#s`.
pub(crate) fn is_hash_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn write_list<T: fmt::Display>(f: &mut fmt::Formatter<'_>, items: &[T]) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        item.fmt(f)?;
    }
    Ok(())
}

impl fmt::Display for SelectorList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_list(f, &self.selectors)
    }
}

impl fmt::Display for Combinator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Combinator::Descendant => f.write_str(" "),
            other => write!(f, " {} ", other.symbol()),
        }
    }
}

impl fmt::Display for ComplexSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.first.fmt(f)?;
        self.rest.iter().try_for_each(|(comb, compound)| write!(f, "{comb}{compound}"))
    }
}

impl fmt::Display for CompoundSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.role {
            Some(RoleSelector::Any) => f.write_str("*")?,
            // A role that is not a plain identifier can only be expressed as an attribute test.
            Some(RoleSelector::Role(name)) if !is_ident(name) => {
                f.write_str("[role=")?;
                write_quoted(f, name)?;
                f.write_str("]")?;
            }
            Some(RoleSelector::Role(name)) => f.write_str(name)?,
            None if self.parts.is_empty() => f.write_str("*")?,
            None => {}
        }
        self.parts.iter().try_for_each(|p| p.kind.fmt(f))
    }
}

impl fmt::Display for PartKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PartKind::Id(id) if is_hash_name(id) => write!(f, "#{id}"),
            PartKind::Id(id) => {
                f.write_str("[identifier=")?;
                write_quoted(f, id)?;
                f.write_str("]")
            }
            PartKind::Label(label) => write_quoted(f, label),
            PartKind::Attr(test) => test.fmt(f),
            PartKind::Pseudo(pseudo) => pseudo.fmt(f),
            PartKind::Compare(c) => c.fmt(f),
        }
    }
}

impl fmt::Display for Comparison {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}", self.prop.name())?;
        match self.test {
            None => {}
            Some((op, v)) if self.prop.is_boolean() && (v == 0.0 || v == 1.0) => {
                write!(f, "{}{}", op.symbol(), v == 1.0)?;
            }
            Some((op, v)) => write!(f, "{}{v}", op.symbol())?,
        }
        f.write_str("]")
    }
}

impl fmt::Display for NthChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.a, self.b) {
            (0, b) => write!(f, "{b}")?,
            (a, b) => {
                match a {
                    1 => f.write_str("n")?,
                    -1 => f.write_str("-n")?,
                    a => write!(f, "{a}n")?,
                }
                match b {
                    0 => {}
                    b if b > 0 => write!(f, "+{b}")?,
                    b => write!(f, "{b}")?,
                }
            }
        }
        if let Some(of) = &self.of {
            write!(f, " of {of}")?;
        }
        Ok(())
    }
}

impl fmt::Display for AttrTest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}", self.attr.name())?;
        if let Some(m) = &self.matcher {
            f.write_str(m.op.symbol())?;
            write_quoted(f, &m.value)?;
            match (m.case_insensitive, m.normalize) {
                (true, true) => f.write_str(" in")?,
                (true, false) => f.write_str(" i")?,
                (false, true) => f.write_str(" n")?,
                (false, false) => {}
            }
        }
        f.write_str("]")
    }
}

impl fmt::Display for RelativeSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.combinator {
            None | Some(Combinator::Descendant) => {}
            Some(c) => write!(f, "{} ", c.symbol())?,
        }
        self.selector.fmt(f)
    }
}

impl fmt::Display for Pseudo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pseudo::Enabled => f.write_str(":enabled"),
            Pseudo::Disabled => f.write_str(":disabled"),
            Pseudo::Focused => f.write_str(":focused"),
            Pseudo::Selected => f.write_str(":selected"),
            Pseudo::Visible => f.write_str(":visible"),
            Pseudo::Actionable => f.write_str(":actionable"),
            Pseudo::HasAction(a) if is_ident(a) => write!(f, ":has-action({a})"),
            Pseudo::HasAction(a) => {
                f.write_str(":has-action(")?;
                write_quoted(f, a)?;
                f.write_str(")")
            }
            Pseudo::Nth(n) => write!(f, ":nth({n})"),
            Pseudo::First => f.write_str(":first"),
            Pseudo::Last => f.write_str(":last"),
            Pseudo::Has(rels) => {
                f.write_str(":has(")?;
                write_list(f, rels)?;
                f.write_str(")")
            }
            Pseudo::Not(list) => write!(f, ":not({list})"),
            Pseudo::Text(t) => {
                f.write_str(":text(")?;
                write_quoted(f, t)?;
                f.write_str(")")
            }
            Pseudo::Near { anchor, distance: Some(d) } => write!(f, ":near({anchor}, {d})"),
            Pseudo::Near { anchor, distance: None } => write!(f, ":near({anchor})"),
            Pseudo::Below(list) => write!(f, ":below({list})"),
            Pseudo::Above(list) => write!(f, ":above({list})"),
            Pseudo::LeftOf(list) => write!(f, ":left-of({list})"),
            Pseudo::RightOf(list) => write!(f, ":right-of({list})"),
            Pseudo::Within { x, y, width, height } => write!(f, ":within({x}, {y}, {width}, {height})"),
            Pseudo::FirstChild => f.write_str(":first-child"),
            Pseudo::LastChild => f.write_str(":last-child"),
            Pseudo::OnlyChild => f.write_str(":only-child"),
            Pseudo::NthChild(n) => write!(f, ":nth-child({n})"),
            Pseudo::NthLastChild(n) => write!(f, ":nth-last-child({n})"),
            Pseudo::Closest(list) => write!(f, ":closest({list})"),
            Pseudo::InWindow(t) => {
                f.write_str(":in-window(")?;
                write_quoted(f, t)?;
                f.write_str(")")
            }
            Pseudo::VisibleIn { x, y, width, height } => {
                write!(f, ":visible-in({x}, {y}, {width}, {height})")
            }
            Pseudo::TextNormalized(t) => {
                f.write_str(":text(")?;
                write_quoted(f, t)?;
                f.write_str(" n)")
            }
        }
    }
}
