//! Hand-written recursive-descent parser: tokens → [`SelectorList`].

use crate::ast::*;
use crate::error::{closest, ParseError, Span};
use crate::lexer::{error, lex, Tok, Token};
use crate::roles;

/// How deeply `:has(...)`, `:not(...)` and the spatial pseudo-classes may nest.
pub(crate) const MAX_DEPTH: usize = 32;
/// How many compound selectors one complex selector may chain.
pub(crate) const MAX_COMPOUNDS: usize = 256;

/// Parse selector text into its syntax tree.
pub fn parse(src: &str) -> Result<SelectorList, ParseError> {
    let toks = lex(src)?;
    let mut p = Parser { src, toks, pos: 0, depth: 0, positional_ban: None };
    if matches!(p.peek().tok, Tok::Eof) {
        return Err(p.err(
            Span::new(0, src.len()),
            "empty selector",
            Some("write a role (`button`), an identifier (`#save`), a label (`\"Save\"`), or `*` for any element"),
        ));
    }
    let list = p.list()?;
    let t = p.peek();
    match t.tok {
        Tok::Eof => Ok(list),
        Tok::RParen => Err(p.err(t.span, "unmatched `)`", Some("remove it, or add the matching `(`"))),
        _ => Err(p.unexpected("a combinator, `,` or end of selector")),
    }
}

struct Parser<'s> {
    src: &'s str,
    toks: Vec<Token<'s>>,
    pos: usize,
    depth: usize,
    /// Set while inside `:has(...)` / `:not(...)`, where positional pseudo-classes are refused.
    positional_ban: Option<&'static str>,
}

type PResult<T> = Result<T, ParseError>;

impl<'s> Parser<'s> {
    fn peek(&self) -> &Token<'s> {
        // The token list always ends with Eof and `pos` never moves past it.
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    fn bump(&mut self) -> Token<'s> {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn prev_end(&self) -> usize {
        self.pos.checked_sub(1).map_or(0, |i| self.toks[i].span.end)
    }

    fn err(&self, span: Span, message: impl Into<String>, suggestion: Option<&str>) -> ParseError {
        error(self.src, span, message, suggestion)
    }

    fn unexpected(&self, expected: &str) -> ParseError {
        let t = self.peek();
        let suggestion = match &t.tok {
            Tok::Op(_) => Some("attribute comparisons go inside brackets: `[title=\"Save\"]`"),
            Tok::RBracket => Some("remove the `]`, or add the matching `[`"),
            Tok::Num(_) => Some("numbers are only valid as pseudo-class arguments, e.g. `:nth(2)`"),
            Tok::Ident(_) | Tok::Star if !t.ws => Some(
                "the role comes first in a compound (`button\"Save\"`); add a space to select a descendant",
            ),
            _ => None,
        };
        self.err(t.span, format!("unexpected {}; expected {expected}", t.tok.describe()), suggestion)
    }

    fn starts_compound(tok: &Tok<'_>) -> bool {
        matches!(tok, Tok::Ident(_) | Tok::Star | Tok::Hash(_) | Tok::Str(_) | Tok::LBracket | Tok::Colon)
    }

    fn list(&mut self) -> PResult<SelectorList> {
        let start = self.peek().span;
        let mut selectors = vec![self.complex()?];
        while matches!(self.peek().tok, Tok::Comma) {
            let comma = self.bump();
            if matches!(self.peek().tok, Tok::Eof | Tok::RParen | Tok::Comma) {
                return Err(self.err(
                    comma.span,
                    "expected a selector after `,`",
                    Some("remove the trailing `,` or add another selector"),
                ));
            }
            selectors.push(self.complex()?);
        }
        Ok(SelectorList { selectors, span: Span::new(start.start, self.prev_end()) })
    }

    fn complex(&mut self) -> PResult<ComplexSelector> {
        let first = self.compound()?;
        let mut rest = Vec::new();
        loop {
            let t = self.peek().clone();
            let combinator = match t.tok {
                Tok::Gt => Combinator::Child,
                Tok::Plus => Combinator::NextSibling,
                Tok::Tilde => Combinator::SubsequentSibling,
                Tok::Comma | Tok::RParen | Tok::Eof => break,
                ref tok if t.ws && Self::starts_compound(tok) => Combinator::Descendant,
                _ => return Err(self.unexpected("a combinator, `,` or end of selector")),
            };
            if combinator != Combinator::Descendant {
                self.bump();
                let next = self.peek();
                if matches!(next.tok, Tok::Comma | Tok::RParen | Tok::Eof | Tok::Gt | Tok::Plus | Tok::Tilde)
                {
                    return Err(self.err(
                        t.span,
                        format!("combinator `{}` must be followed by a selector", combinator.symbol()),
                        Some("add a selector after it (`a > b`) or remove it"),
                    ));
                }
            }
            if rest.len() + 1 == MAX_COMPOUNDS {
                return Err(self.err(
                    self.peek().span,
                    format!("selector chains more than {MAX_COMPOUNDS} compound selectors"),
                    None,
                ));
            }
            rest.push((combinator, self.compound()?));
        }
        let span = Span::new(first.span.start, self.prev_end());
        Ok(ComplexSelector { first, rest, span })
    }

    fn compound(&mut self) -> PResult<CompoundSelector> {
        let start = self.peek().span.start;
        let role = match self.peek().tok {
            Tok::Ident(name) => {
                self.bump();
                Some(RoleSelector::Role(name.to_string()))
            }
            Tok::Star => {
                self.bump();
                Some(RoleSelector::Any)
            }
            _ => None,
        };
        let mut parts: Vec<Part> = Vec::new();
        loop {
            let t = self.peek().clone();
            // After the first item, whitespace ends the compound (it is a descendant combinator).
            if t.ws && (role.is_some() || !parts.is_empty()) {
                break;
            }
            let kind = match t.tok {
                Tok::Hash(id) => {
                    self.bump();
                    PartKind::Id(id.to_string())
                }
                Tok::Str(_) => {
                    let Tok::Str(s) = self.bump().tok else { unreachable!("peeked a string") };
                    PartKind::Label(s)
                }
                Tok::LBracket => self.attr()?,
                Tok::Colon => PartKind::Pseudo(self.pseudo()?),
                _ => break,
            };
            let span = Span::new(t.span.start, self.prev_end());
            if let PartKind::Pseudo(p) = &kind {
                if p.is_set_level() {
                    if let Some(outer) = self.positional_ban {
                        let (what, help) = if p.is_positional() {
                            (
                                "positional pseudo-classes",
                                "apply the position outside it, e.g. `button:not(:disabled):first`",
                            )
                        } else {
                            ("`:closest`", "apply it outside, e.g. `text:not(:disabled):closest(row)`")
                        };
                        return Err(self.err(
                            span,
                            format!("{what} cannot be used inside `{outer}(...)`"),
                            Some(help),
                        ));
                    }
                }
                if p.is_positional()
                    && parts.iter().any(|p| matches!(&p.kind, PartKind::Pseudo(q) if q.is_positional()))
                {
                    return Err(self.err(
                        span,
                        "only one of `:nth`, `:first`, `:last` is allowed per compound selector",
                        None,
                    ));
                }
                if matches!(p, Pseudo::Closest(_))
                    && parts.iter().any(|p| matches!(&p.kind, PartKind::Pseudo(Pseudo::Closest(_))))
                {
                    return Err(self.err(
                        span,
                        "only one `:closest` is allowed per compound selector",
                        Some("chain them with a combinator instead: `text:closest(row) *:closest(table)`"),
                    ));
                }
            }
            parts.push(Part { kind, span });
        }
        if role.is_none() && parts.is_empty() {
            return Err(
                self.unexpected("a selector (a role, `*`, `#id`, `\"label\"`, `[attribute]` or `:pseudo`)")
            );
        }
        Ok(CompoundSelector { role, parts, span: Span::new(start, self.prev_end()) })
    }

    fn attr(&mut self) -> PResult<PartKind> {
        let open = self.bump().span;
        let name_tok = self.bump();
        let Tok::Ident(name) = name_tok.tok else {
            return Err(self.err(
                name_tok.span,
                format!("expected an attribute name after `[`, found {}", name_tok.tok.describe()),
                Some("attributes are title, value, description, identifier, role, subrole and label"),
            ));
        };
        if let Some(prop) = Prop::from_name(name).filter(|_| Attr::from_name(name).is_none()) {
            return self.comparison(open, prop, name);
        }
        let Some(attr) = Attr::from_name(name) else {
            let lower = name.to_ascii_lowercase();
            let suggestion = match lower.as_str() {
                "name" | "text" | "aria-label" | "axlabel" => Some("did you mean `label`?".to_string()),
                "class" | "type" | "kind" => Some("did you mean `role` or `subrole`?".to_string()),
                "help" | "placeholder" => Some("did you mean `description`?".to_string()),
                _ => closest(
                    &lower,
                    Attr::ALL.iter().map(|a| a.name()).chain(Prop::ALL.iter().map(|p| p.name())),
                )
                .map(|s| format!("did you mean `{s}`?")),
            }
            .unwrap_or_else(|| {
                "attributes are title, value, description, identifier, role, subrole and label; \
                 numeric properties are x, y, width, height, right, bottom, center-x, center-y, children, \
                 enabled, focused and selected"
                    .to_string()
            });
            return Err(self.err(name_tok.span, format!("unknown attribute `{name}`"), Some(&suggestion)));
        };
        let unclosed = |p: &Self| {
            p.err(open, "unclosed `[`", Some("add `]` after the attribute test, e.g. `[title=\"Save\"]`"))
        };
        let op = match self.peek().tok {
            Tok::RBracket => {
                self.bump();
                return Ok(PartKind::Attr(AttrTest { attr, matcher: None }));
            }
            Tok::Op(op) => op,
            Tok::Eof => return Err(unclosed(self)),
            Tok::Gt | Tok::GtEq | Tok::Lt | Tok::LtEq => {
                return Err(self.err(
                    self.peek().span,
                    format!("`{}` is text; `<` and `>` compare numeric properties", attr.name()),
                    Some("numeric properties are x, y, width, height, right, bottom, center-x, center-y and children"),
                ))
            }
            _ => {
                return Err(self.err(
                    self.peek().span,
                    format!(
                        "expected an operator or `]` after `{name}`, found {}",
                        self.peek().tok.describe()
                    ),
                    Some("operators are `=`, `!=`, `*=`, `^=`, `$=`, `~=` and `=~`"),
                ))
            }
        };
        let op_tok = self.bump();
        let value_tok = self.bump();
        let value = match value_tok.tok {
            Tok::Str(s) => s,
            Tok::Ident(_) | Tok::Num(_) | Tok::Hash(_) => {
                self.src[value_tok.span.start..value_tok.span.end].to_string()
            }
            Tok::Op(_) => {
                return Err(self.err(
                    value_tok.span,
                    format!("unexpected second operator after `{}`", op.symbol()),
                    Some("use a single operator: `=` tests equality, `=~` matches a regular expression"),
                ))
            }
            ref other => {
                return Err(self.err(
                    Span::new(op_tok.span.start, value_tok.span.end.max(op_tok.span.end)),
                    format!("expected a value after `{}`, found {}", op.symbol(), other.describe()),
                    Some(&format!("write `[{}{}\"...\"]`", attr.name(), op.symbol())),
                ))
            }
        };
        let (case_insensitive, normalize) = self.flags("the attribute value")?;
        if op == AttrOp::Regex {
            let pattern = if case_insensitive { format!("(?i){value}") } else { value.clone() };
            if let Err(e) = regex_lite::Regex::new(&pattern) {
                return Err(self.err(value_tok.span, format!("invalid regular expression: {e}"), None));
            }
        }
        match self.peek().tok {
            Tok::RBracket => {
                self.bump();
                Ok(PartKind::Attr(AttrTest {
                    attr,
                    matcher: Some(AttrMatcher { op, value, case_insensitive, normalize }),
                }))
            }
            _ => Err(unclosed(self)),
        }
    }

    /// Trailing comparison flags: any of `i` (ignore case), `n` (normalise) and `s` (the
    /// default, case-sensitive), as separate words or run together (`in`).
    fn flags(&mut self, after: &str) -> PResult<(bool, bool)> {
        let (mut ci, mut norm) = (false, false);
        while let Tok::Ident(flag) = self.peek().tok {
            let flag_tok = self.bump();
            for c in flag.chars() {
                match c.to_ascii_lowercase() {
                    'i' => ci = true,
                    'n' => norm = true,
                    's' => {}
                    _ => {
                        return Err(self.err(
                            flag_tok.span,
                            format!("unexpected `{flag}` after {after}"),
                            Some(
                                "quote values containing spaces; the flags are `i` (ignore case), `n` \
                                 (normalise whitespace, quotes and accents) and `s`",
                            ),
                        ))
                    }
                }
            }
        }
        Ok((ci, norm))
    }

    /// The rest of `[prop ...]` after the property name.
    fn comparison(&mut self, open: Span, prop: Prop, name: &str) -> PResult<PartKind> {
        let unclosed =
            |p: &Self| p.err(open, "unclosed `[`", Some("add `]` after the test, e.g. `[width>100]`"));
        let op = match self.peek().tok {
            Tok::RBracket => {
                self.bump();
                return Ok(PartKind::Compare(Comparison { prop, test: None }));
            }
            Tok::Eof => return Err(unclosed(self)),
            Tok::Op(AttrOp::Eq) => CmpOp::Eq,
            Tok::Op(AttrOp::Ne) => CmpOp::Ne,
            Tok::Gt => CmpOp::Gt,
            Tok::GtEq => CmpOp::Ge,
            Tok::Lt => CmpOp::Lt,
            Tok::LtEq => CmpOp::Le,
            Tok::Op(op) => {
                return Err(self.err(
                    self.peek().span,
                    format!("`{}` compares text; `{name}` is a number", op.symbol()),
                    Some("numeric properties take `=`, `!=`, `<`, `<=`, `>` and `>=`"),
                ))
            }
            _ => {
                return Err(self.err(
                    self.peek().span,
                    format!(
                        "expected a comparison or `]` after `{name}`, found {}",
                        self.peek().tok.describe()
                    ),
                    Some("for example `[width>100]` or `[enabled=false]`"),
                ))
            }
        };
        self.bump();
        let value_tok = self.bump();
        let value = match (&value_tok.tok, prop.is_boolean()) {
            (Tok::Num(n), false) => *n,
            (Tok::Num(n), true) if *n == 0.0 || *n == 1.0 => *n,
            (Tok::Ident(b), true) if b.eq_ignore_ascii_case("true") => 1.0,
            (Tok::Ident(b), true) if b.eq_ignore_ascii_case("false") => 0.0,
            (Tok::Str(t), false) if t.trim().parse::<f64>().is_ok_and(f64::is_finite) => {
                t.trim().parse::<f64>().unwrap_or_default()
            }
            (other, boolean) => {
                return Err(self.err(
                    value_tok.span,
                    format!(
                        "expected {} after `{}`, found {}",
                        if boolean { "`true` or `false`" } else { "a number" },
                        op.symbol(),
                        other.describe()
                    ),
                    Some(if boolean { "for example `[enabled=false]`" } else { "for example `[width>100]`" }),
                ))
            }
        };
        if prop.is_boolean() && !matches!(op, CmpOp::Eq | CmpOp::Ne) {
            return Err(self.err(
                value_tok.span,
                format!("`{name}` is true or false; compare it with `=` or `!=`"),
                None,
            ));
        }
        match self.peek().tok {
            Tok::RBracket => {
                self.bump();
                Ok(PartKind::Compare(Comparison { prop, test: Some((op, value)) }))
            }
            _ => Err(unclosed(self)),
        }
    }

    /// `An+B` from the raw argument of `:nth-child(`.
    fn anb(&self, raw: &str, span: Span) -> PResult<(i64, i64)> {
        let bad = || {
            self.err(
                span,
                format!("expected `An+B` (like `2n+1`, `3`, `-n+2`, `odd`, `even`), found `{raw}`"),
                Some("positions are 1-based: `:nth-child(1)` is the first child"),
            )
        };
        let s: String = raw.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        let num = |t: &str| -> Option<i64> {
            let v: i64 = t.parse().ok()?;
            (v.abs() <= 1_000_000_000).then_some(v)
        };
        match s.as_str() {
            "odd" => return Ok((2, 1)),
            "even" => return Ok((2, 0)),
            "" => return Err(bad()),
            _ => {}
        }
        let Some(npos) = s.find('n') else {
            return num(s.strip_prefix('+').unwrap_or(&s)).map(|b| (0, b)).ok_or_else(bad);
        };
        let (a_part, b_part) = (&s[..npos], &s[npos + 1..]);
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            t => num(t.strip_prefix('+').unwrap_or(t)).ok_or_else(bad)?,
        };
        let b = match b_part {
            "" => 0,
            t if t.starts_with('+') || t.starts_with('-') => {
                let digits = &t[1..];
                if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(bad());
                }
                num(t.strip_prefix('+').unwrap_or(t)).ok_or_else(bad)?
            }
            _ => return Err(bad()),
        };
        Ok((a, b))
    }

    /// Run `f` one nesting level down, between `(` (already peeked) and `)`.
    fn parens<T>(&mut self, name: &str, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        let open = self.bump().span;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err(open, format!("selector nesting is deeper than {MAX_DEPTH} levels"), None));
        }
        if matches!(self.peek().tok, Tok::Eof) {
            return Err(self.err(
                open,
                "unclosed `(`",
                Some(&format!("add an argument and `)` to finish `:{name}(`")),
            ));
        }
        if matches!(self.peek().tok, Tok::RParen) {
            return Err(self.err(
                Span::new(open.start, self.peek().span.end),
                format!("`:{name}()` needs an argument"),
                None,
            ));
        }
        let value = f(self)?;
        self.depth -= 1;
        match self.peek().tok {
            Tok::RParen => {
                self.bump();
                Ok(value)
            }
            Tok::Eof => Err(self.err(open, "unclosed `(`", Some(&format!("add `)` to close `:{name}(`")))),
            _ => Err(self.unexpected("`)`")),
        }
    }

    fn number(&mut self, what: &str) -> PResult<f64> {
        let t = self.bump();
        match t.tok {
            Tok::Num(n) => Ok(n),
            other => Err(self.err(t.span, format!("expected {what}, found {}", other.describe()), None)),
        }
    }

    /// A nested selector list, with positional pseudo-classes banned when `ban` is set.
    fn nested_list(&mut self, ban: Option<&'static str>) -> PResult<SelectorList> {
        let saved = std::mem::replace(&mut self.positional_ban, ban);
        let list = self.list();
        self.positional_ban = saved;
        list
    }

    fn pseudo(&mut self) -> PResult<Pseudo> {
        let colon = self.bump().span;
        let name_tok = self.peek().clone();
        let name = match name_tok.tok {
            Tok::Ident(name) if !name_tok.ws => name,
            Tok::Colon => {
                return Err(self.err(
                    Span::new(colon.start, name_tok.span.end),
                    "pseudo-elements (`::name`) are not supported",
                    Some("use a single `:`"),
                ))
            }
            _ => {
                return Err(self.err(
                    colon,
                    "expected a pseudo-class name after `:`",
                    Some(&format!("pseudo-classes are {}", pseudo_names())),
                ))
            }
        };
        self.bump();
        let span = Span::new(colon.start, name_tok.span.end);
        let lower = name.to_ascii_lowercase();
        let has_args = matches!(self.peek().tok, Tok::LParen) && !self.peek().ws;
        let simple = match lower.as_str() {
            "enabled" => Some(Pseudo::Enabled),
            "disabled" => Some(Pseudo::Disabled),
            "focused" => Some(Pseudo::Focused),
            "selected" => Some(Pseudo::Selected),
            "visible" => Some(Pseudo::Visible),
            "actionable" => Some(Pseudo::Actionable),
            "first" => Some(Pseudo::First),
            "last" => Some(Pseudo::Last),
            "first-child" => Some(Pseudo::FirstChild),
            "last-child" => Some(Pseudo::LastChild),
            "only-child" => Some(Pseudo::OnlyChild),
            _ => None,
        };
        if let Some(p) = simple {
            if has_args {
                return Err(self.err(
                    self.peek().span,
                    format!("`:{lower}` takes no arguments"),
                    Some("remove the parentheses"),
                ));
            }
            return Ok(p);
        }
        let example = match lower.as_str() {
            "has-action" => ":has-action(AXPress)",
            "nth" => ":nth(0)",
            "has" => ":has(button)",
            "not" => ":not(:disabled)",
            "text" => ":text(\"Save\")",
            "near" => ":near(\"Name\", 50)",
            "below" => ":below(\"Name\")",
            "above" => ":above(\"Name\")",
            "left-of" => ":left-of(\"Name\")",
            "right-of" => ":right-of(\"Name\")",
            "within" => ":within(0, 0, 800, 600)",
            "nth-child" => ":nth-child(2n+1)",
            "nth-last-child" => ":nth-last-child(1)",
            "closest" => ":closest(row)",
            "in-window" => ":in-window(\"Settings\")",
            "visible-in" => ":visible-in(0, 0, 1280, 800)",
            _ => {
                let suggestion = match lower.as_str() {
                    "first-of-type" => {
                        "did you mean `:first-child`, or `:nth-child(1 of button)`?".to_string()
                    }
                    "last-of-type" => {
                        "did you mean `:last-child`, or `:nth-last-child(1 of button)`?".to_string()
                    }
                    "nth-of-type" => "did you mean `:nth-child(An+B of button)`?".to_string(),
                    "nth-match" | "eq" => "did you mean `:nth(n)`? (0-based)".to_string(),
                    "contains" | "has-text" | "text-is" | "text-matches" => {
                        "did you mean `:text(\"...\")`? (or `[label=~\"regex\"]`)".to_string()
                    }
                    "hidden" => "did you mean `:not(:visible)`?".to_string(),
                    "focus" | "focus-within" | "active" => "did you mean `:focused`?".to_string(),
                    "checked" => "did you mean `:selected`, or `[value=\"1\"]` for checkboxes?".to_string(),
                    "is" | "where" | "matches" => "use a selector list instead: `a, b`".to_string(),
                    "clickable" | "pressable" => {
                        "did you mean `:actionable` or `:has-action(AXPress)`?".to_string()
                    }
                    "inside" | "in" => {
                        "did you mean `:within(x, y, w, h)`, or a descendant selector?".to_string()
                    }
                    "window" => "did you mean `:in-window(\"title\")`?".to_string(),
                    "parent" | "ancestor" | "up" => {
                        "did you mean `:closest(sel)`, or `:has(> sel)`?".to_string()
                    }
                    "viewport" | "on-screen" | "onscreen" | "in-viewport" => {
                        "did you mean `:visible-in(x, y, w, h)`?".to_string()
                    }
                    _ => closest(&lower, Pseudo::NAMES)
                        .map(|s| format!("did you mean `:{s}`?"))
                        .unwrap_or_else(|| format!("pseudo-classes are {}", pseudo_names())),
                };
                return Err(self.err(span, format!("unknown pseudo-class `:{name}`"), Some(&suggestion)));
            }
        };
        if !has_args {
            return Err(self.err(
                span,
                format!("`:{lower}` requires an argument"),
                Some(&format!("for example `{example}`")),
            ));
        }
        let name: &str = &lower;
        self.parens(name, |p| match name {
            "has-action" => {
                let t = p.bump();
                match t.tok {
                    Tok::Ident(a) => Ok(Pseudo::HasAction(a.to_string())),
                    Tok::Str(a) if !a.is_empty() => Ok(Pseudo::HasAction(a)),
                    other => Err(p.err(
                        t.span,
                        format!("expected an action name, found {}", other.describe()),
                        Some("for example `:has-action(AXPress)`"),
                    )),
                }
            }
            "nth" => {
                let t = p.peek().clone();
                let n = p.number("an index")?;
                if n.fract() != 0.0 || n.abs() > 1e9 {
                    return Err(p.err(
                        t.span,
                        "`:nth` takes a whole number",
                        Some("indices are 0-based; negative counts from the end"),
                    ));
                }
                Ok(Pseudo::Nth(n as i64))
            }
            "text" => {
                let t = p.bump();
                let text = match t.tok {
                    Tok::Str(s) => s,
                    Tok::Ident(_) | Tok::Num(_) => p.src[t.span.start..t.span.end].to_string(),
                    other => {
                        return Err(p.err(
                            t.span,
                            format!("expected a quoted string, found {}", other.describe()),
                            Some("for example `:text(\"Save\")`"),
                        ))
                    }
                };
                // `:text` already ignores case; `n` adds normalisation.
                let (_, normalize) = p.flags("the text")?;
                Ok(if normalize { Pseudo::TextNormalized(text) } else { Pseudo::Text(text) })
            }
            "in-window" => {
                let t = p.bump();
                match t.tok {
                    Tok::Str(s) => Ok(Pseudo::InWindow(s)),
                    Tok::Ident(_) | Tok::Num(_) => {
                        Ok(Pseudo::InWindow(p.src[t.span.start..t.span.end].to_string()))
                    }
                    other => Err(p.err(
                        t.span,
                        format!("expected a window title, found {}", other.describe()),
                        Some("for example `:in-window(\"Settings\")`"),
                    )),
                }
            }
            "nth-child" | "nth-last-child" => {
                let t = p.bump();
                let Tok::AnB(raw) = t.tok else {
                    return Err(p.err(t.span, "expected `An+B`", Some("for example `:nth-child(2n+1)`")));
                };
                if raw.is_empty() {
                    return Err(p.err(
                        t.span,
                        format!("`:{name}()` needs a position"),
                        Some("for example `2n+1` (odd), `3` (the third), `-n+2` (the first two)"),
                    ));
                }
                let (a, b) = p.anb(raw, t.span)?;
                let mut of = None;
                if matches!(p.peek().tok, Tok::Ident(w) if w.eq_ignore_ascii_case("of")) {
                    p.bump();
                    if matches!(p.peek().tok, Tok::RParen | Tok::Eof) {
                        return Err(p.err(
                            p.peek().span,
                            "expected a selector after `of`",
                            Some("for example `:nth-child(2 of button)`"),
                        ));
                    }
                    of = Some(p.nested_list(Some(":nth-child"))?);
                }
                let nth = NthChild { a, b, of };
                Ok(if name == "nth-child" { Pseudo::NthChild(nth) } else { Pseudo::NthLastChild(nth) })
            }
            "closest" => p.nested_list(None).map(Pseudo::Closest),
            "visible-in" | "within" => {
                let mut v = [0.0; 4];
                for (i, slot) in v.iter_mut().enumerate() {
                    if i > 0 {
                        let t = p.peek().clone();
                        if !matches!(t.tok, Tok::Comma) {
                            return Err(p.err(
                                t.span,
                                format!("`:{name}` takes four numbers (x, y, width, height); found {i}"),
                                Some(&format!("for example `:{name}(0, 0, 800, 600)`")),
                            ));
                        }
                        p.bump();
                    }
                    let t = p.peek().clone();
                    *slot = p.number(["x", "y", "a width", "a height"][i])?;
                    if i >= 2 && *slot < 0.0 {
                        return Err(p.err(t.span, "width and height cannot be negative", None));
                    }
                }
                let [x, y, width, height] = v;
                Ok(if name == "within" {
                    Pseudo::Within { x, y, width, height }
                } else {
                    Pseudo::VisibleIn { x, y, width, height }
                })
            }
            "has" => {
                let saved = p.positional_ban.replace(":has");
                let mut rels = Vec::new();
                let result = loop {
                    let combinator = match p.peek().tok {
                        Tok::Gt => Some(Combinator::Child),
                        Tok::Plus => Some(Combinator::NextSibling),
                        Tok::Tilde => Some(Combinator::SubsequentSibling),
                        _ => None,
                    };
                    if combinator.is_some() {
                        p.bump();
                    }
                    match p.complex() {
                        Ok(selector) => rels.push(RelativeSelector { combinator, selector }),
                        Err(e) => break Err(e),
                    }
                    if !matches!(p.peek().tok, Tok::Comma) {
                        break Ok(());
                    }
                    p.bump();
                };
                p.positional_ban = saved;
                result.map(|()| Pseudo::Has(rels))
            }
            "not" => p.nested_list(Some(":not")).map(Pseudo::Not),
            "below" => p.nested_list(None).map(Pseudo::Below),
            "above" => p.nested_list(None).map(Pseudo::Above),
            "left-of" => p.nested_list(None).map(Pseudo::LeftOf),
            "right-of" => p.nested_list(None).map(Pseudo::RightOf),
            "near" => {
                let saved = p.positional_ban.take();
                let anchor = p.complex();
                p.positional_ban = saved;
                let anchor = Box::new(anchor?);
                let mut distance = None;
                if matches!(p.peek().tok, Tok::Comma) {
                    p.bump();
                    let t = p.peek().clone();
                    let d = p.number("a distance in points")?;
                    if d < 0.0 {
                        return Err(p.err(t.span, "the distance for `:near` cannot be negative", None));
                    }
                    distance = Some(d);
                }
                Ok(Pseudo::Near { anchor, distance })
            }
            _ => unreachable!("argument pseudo-classes are listed above"),
        })
    }
}

fn pseudo_names() -> String {
    Pseudo::NAMES.iter().map(|n| format!("`:{n}`")).collect::<Vec<_>>().join(", ")
}

/// For "nothing matched" hints: a role name in the selector that looks like a typo of a known
/// role or alias, with the correction.
pub(crate) fn suspicious_role(name: &str) -> Option<&'static str> {
    let canonical = roles::canonical(name);
    if roles::KNOWN_ROLES.contains(&canonical.as_str()) {
        return None;
    }
    closest(&canonical, roles::KNOWN_ROLES.iter().copied().chain(roles::alias_names()))
}
