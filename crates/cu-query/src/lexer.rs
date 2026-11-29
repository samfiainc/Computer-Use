//! Hand-written lexer. Tokens borrow from the source where they can and remember whether
//! whitespace preceded them, because whitespace is the descendant combinator.

use crate::ast::AttrOp;
use crate::error::{ParseError, Span};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok<'s> {
    Ident(&'s str),
    /// `#name`, without the `#`.
    Hash(&'s str),
    /// A quoted string, unescaped.
    Str(String),
    Num(f64),
    Star,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Colon,
    Comma,
    Gt,
    Plus,
    Tilde,
    Op(AttrOp),
    /// `<`, `<=`, `>=` (`>` is [`Tok::Gt`]); only meaningful inside brackets.
    Lt,
    LtEq,
    GtEq,
    /// The raw `An+B` argument of `:nth-child(` / `:nth-last-child(`, up to `)` or ` of `.
    AnB(&'s str),
    Eof,
}

impl Tok<'_> {
    /// How the token is shown in error messages.
    pub(crate) fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("`{s}`"),
            Tok::Hash(s) => format!("`#{s}`"),
            Tok::Str(_) => "a string".into(),
            Tok::Num(n) => format!("`{n}`"),
            Tok::Star => "`*`".into(),
            Tok::LBracket => "`[`".into(),
            Tok::RBracket => "`]`".into(),
            Tok::LParen => "`(`".into(),
            Tok::RParen => "`)`".into(),
            Tok::Colon => "`:`".into(),
            Tok::Comma => "`,`".into(),
            Tok::Gt => "`>`".into(),
            Tok::Plus => "`+`".into(),
            Tok::Tilde => "`~`".into(),
            Tok::Op(op) => format!("`{}`", op.symbol()),
            Tok::Lt => "`<`".into(),
            Tok::LtEq => "`<=`".into(),
            Tok::GtEq => "`>=`".into(),
            Tok::AnB(s) => format!("`{s}`"),
            Tok::Eof => "end of selector".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token<'s> {
    pub tok: Tok<'s>,
    pub span: Span,
    /// Whitespace separated this token from the previous one.
    pub ws: bool,
}

pub(crate) fn error(
    src: &str,
    span: Span,
    message: impl Into<String>,
    suggestion: Option<&str>,
) -> ParseError {
    ParseError {
        message: message.into(),
        span,
        suggestion: suggestion.map(str::to_string),
        source: src.to_string(),
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Tokenize the whole selector. The result always ends with [`Tok::Eof`].
pub(crate) fn lex(src: &str) -> Result<Vec<Token<'_>>, ParseError> {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(src.len() / 3 + 2);
    let mut i = 0;
    loop {
        let before = i;
        while let Some(c) = src[i..].chars().next().filter(|c| c.is_whitespace()) {
            i += c.len_utf8();
        }
        let ws = i > before;
        let Some(c) = src[i..].chars().next() else {
            out.push(Token { tok: Tok::Eof, span: Span::new(i, i), ws });
            return Ok(out);
        };
        let start = i;
        let next = bytes.get(i + 1).copied();
        let (tok, len) = match c {
            '[' => (Tok::LBracket, 1),
            ']' => (Tok::RBracket, 1),
            '(' => (Tok::LParen, 1),
            ')' => (Tok::RParen, 1),
            ':' => (Tok::Colon, 1),
            ',' => (Tok::Comma, 1),
            '>' if next == Some(b'=') => (Tok::GtEq, 2),
            '>' => (Tok::Gt, 1),
            '<' if next == Some(b'=') => (Tok::LtEq, 2),
            '<' => (Tok::Lt, 1),
            '+' => (Tok::Plus, 1),
            '*' if next == Some(b'=') => (Tok::Op(AttrOp::Contains), 2),
            '*' => (Tok::Star, 1),
            '~' if next == Some(b'=') => (Tok::Op(AttrOp::IContains), 2),
            '~' => (Tok::Tilde, 1),
            '=' if next == Some(b'~') => (Tok::Op(AttrOp::Regex), 2),
            '=' => (Tok::Op(AttrOp::Eq), 1),
            '!' if next == Some(b'=') => (Tok::Op(AttrOp::Ne), 2),
            '^' if next == Some(b'=') => (Tok::Op(AttrOp::Prefix), 2),
            '$' if next == Some(b'=') => (Tok::Op(AttrOp::Suffix), 2),
            '!' | '^' | '$' => {
                return Err(error(
                    src,
                    Span::new(i, i + 1),
                    format!("`{c}` must be followed by `=`"),
                    Some(&format!("the operator is `{c}=`, used inside brackets: `[title{c}=\"...\"]`")),
                ));
            }
            '"' | '\'' => {
                let (s, end) = lex_string(src, i, c)?;
                (Tok::Str(s), end - i)
            }
            '#' => {
                let len = src[i + 1..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
                    .unwrap_or(src.len() - i - 1);
                if len == 0 {
                    return Err(error(
                        src,
                        Span::new(i, i + 1),
                        "expected an identifier after `#`",
                        Some("write `#my-id`, or `[identifier=\"...\"]` for identifiers with special characters"),
                    ));
                }
                (Tok::Hash(&src[i + 1..i + 1 + len]), len + 1)
            }
            c if is_ident_start(c) => {
                let len = src[i..].find(|c: char| !is_ident_continue(c)).unwrap_or(src.len() - i);
                (Tok::Ident(&src[i..i + len]), len)
            }
            c if c.is_ascii_digit() || (c == '-' && next.is_some_and(|b| b.is_ascii_digit())) => {
                let mut end = i + 1;
                while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                }
                if bytes.get(end) == Some(&b'.') && bytes.get(end + 1).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                        end += 1;
                    }
                }
                let n = match src[i..end].parse::<f64>() {
                    Ok(n) if n.is_finite() => n,
                    // Overflowing literals would print as `inf`, which does not parse back.
                    Ok(_) => return Err(error(src, Span::new(i, end), "number is too large", None)),
                    Err(_) => return Err(error(src, Span::new(i, end), "malformed number", None)),
                };
                // Allow a CSS-style unit: `:near(sel, 50px)`.
                if src[end..].starts_with("px") && !src[end + 2..].starts_with(is_ident_continue) {
                    end += 2;
                }
                (Tok::Num(n), end - i)
            }
            '.' => {
                return Err(error(
                    src,
                    Span::new(i, i + 1),
                    "class selectors (`.name`) do not exist for accessibility elements",
                    Some("select by role (`button`), identifier (`#id`), or attribute (`[subrole=\"...\"]`)"),
                ));
            }
            '|' | '&' | '/' | '@' | '{' | '}' | ';' | '%' | '?' | '\\' | '`' | '-' => {
                return Err(error(src, Span::new(i, i + 1), format!("unexpected character `{c}`"), None));
            }
            c => {
                return Err(error(
                    src,
                    Span::new(i, i + c.len_utf8()),
                    format!("unexpected character `{c}`"),
                    Some("text with spaces or non-ASCII characters must be quoted: `\"...\"`"),
                ));
            }
        };
        i = start + len;
        let nth_child = matches!(tok, Tok::Ident(name) if name.eq_ignore_ascii_case("nth-child")
            || name.eq_ignore_ascii_case("nth-last-child"));
        out.push(Token { tok, span: Span::new(start, i), ws });
        // `An+B` (`-n+3`, `2n+1`, `odd`) does not tokenize like the rest of the language, so the
        // argument of `:nth-child(` is captured raw, up to `)` or a standalone word `of`.
        let after_colon = out.len() >= 2 && matches!(out[out.len() - 2].tok, Tok::Colon);
        if nth_child && after_colon && bytes.get(i) == Some(&b'(') {
            out.push(Token { tok: Tok::LParen, span: Span::new(i, i + 1), ws: false });
            i += 1;
            let rest = &src[i..];
            let mut end = rest.find(')').unwrap_or(rest.len());
            let b = rest.as_bytes();
            for (k, _) in rest.match_indices("of") {
                if k >= end {
                    break;
                }
                let before = k == 0 || b[k - 1].is_ascii_whitespace();
                let after =
                    b.get(k + 2).map_or(true, |c| c.is_ascii_whitespace() || matches!(c, b'(' | b')'));
                if before && after {
                    end = k;
                    break;
                }
            }
            let raw = &rest[..end];
            let lead = raw.len() - raw.trim_start().len();
            let trimmed = raw.trim();
            let at = i + lead;
            out.push(Token { tok: Tok::AnB(trimmed), span: Span::new(at, at + trimmed.len()), ws: lead > 0 });
            i += end;
        }
    }
}

/// Lex a quoted string starting at `start` (which holds `quote`). Returns the unescaped text
/// and the offset just past the closing quote.
///
/// `\\`, `\"`, `\'`, `\n`, `\r`, `\t` and `\u{hex}` are escapes; any other backslash is kept
/// literally so regular expressions like `"\d+"` need no doubling.
fn lex_string(src: &str, start: usize, quote: char) -> Result<(String, usize), ParseError> {
    let mut out = String::new();
    let mut chars = src[start + 1..].char_indices().map(|(i, c)| (start + 1 + i, c)).peekable();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Ok((out, i + 1));
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some((_, e @ ('\\' | '"' | '\''))) => {
                out.push(e);
                chars.next();
            }
            Some((_, 'n')) => {
                out.push('\n');
                chars.next();
            }
            Some((_, 'r')) => {
                out.push('\r');
                chars.next();
            }
            Some((_, 't')) => {
                out.push('\t');
                chars.next();
            }
            Some((_, 'u')) if src[i + 2..].starts_with('{') => {
                let close = src[i + 3..].find('}').map(|n| i + 3 + n);
                let decoded = close
                    .and_then(|close| u32::from_str_radix(&src[i + 3..close], 16).ok())
                    .and_then(char::from_u32);
                match (close, decoded) {
                    (Some(close), Some(ch)) => {
                        out.push(ch);
                        while chars.peek().is_some_and(|&(j, _)| j <= close) {
                            chars.next();
                        }
                    }
                    _ => {
                        let end = close.map_or(i + 3, |c| c + 1);
                        return Err(error(
                            src,
                            Span::new(i, end),
                            "invalid unicode escape",
                            Some("write `\\u{...}` with 1-6 hex digits naming a valid character, e.g. `\\u{2026}`"),
                        ));
                    }
                }
            }
            _ => out.push('\\'),
        }
    }
    Err(error(
        src,
        Span::new(start, src.len()),
        "unterminated string",
        Some(&format!("add a closing `{quote}`")),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> Vec<Tok<'_>> {
        lex(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn punctuation_and_operators() {
        assert_eq!(
            toks("a > b + c ~ d, *"),
            [
                Tok::Ident("a"),
                Tok::Gt,
                Tok::Ident("b"),
                Tok::Plus,
                Tok::Ident("c"),
                Tok::Tilde,
                Tok::Ident("d"),
                Tok::Comma,
                Tok::Star,
                Tok::Eof
            ]
        );
        assert_eq!(
            toks("= != *= ^= $= ~= =~"),
            [
                Tok::Op(AttrOp::Eq),
                Tok::Op(AttrOp::Ne),
                Tok::Op(AttrOp::Contains),
                Tok::Op(AttrOp::Prefix),
                Tok::Op(AttrOp::Suffix),
                Tok::Op(AttrOp::IContains),
                Tok::Op(AttrOp::Regex),
                Tok::Eof
            ]
        );
    }

    #[test]
    fn idents_hashes_numbers() {
        assert_eq!(
            toks("AXButton text-field _x"),
            [Tok::Ident("AXButton"), Tok::Ident("text-field"), Tok::Ident("_x"), Tok::Eof]
        );
        assert_eq!(toks("#save-btn#_NS.8"), [Tok::Hash("save-btn"), Tok::Hash("_NS.8"), Tok::Eof]);
        assert_eq!(
            toks("12 -3 4.5 -0.25 50px"),
            [Tok::Num(12.0), Tok::Num(-3.0), Tok::Num(4.5), Tok::Num(-0.25), Tok::Num(50.0), Tok::Eof]
        );
    }

    #[test]
    fn strings_and_escapes() {
        assert_eq!(
            toks(r#""Save" 'it''s'"#),
            [Tok::Str("Save".into()), Tok::Str("it".into()), Tok::Str("s".into()), Tok::Eof]
        );
        assert_eq!(toks(r#""a\"b\\c\n\t\u{2026}\d+\'""#), [Tok::Str("a\"b\\c\n\t…\\d+'".into()), Tok::Eof]);
        assert_eq!(toks(r#""trailing\\""#), [Tok::Str("trailing\\".into()), Tok::Eof]);
    }

    #[test]
    fn whitespace_flags_and_spans() {
        let t = lex("a  b>c").unwrap();
        assert_eq!(t.iter().map(|t| t.ws).collect::<Vec<_>>(), [false, true, false, false, false]);
        assert_eq!((t[1].span.start, t[1].span.end), (3, 4));
        assert_eq!((t[4].span.start, t[4].span.end), (6, 6));
    }

    #[test]
    fn errors_point_at_the_problem() {
        let e = lex("button \"Save").unwrap_err();
        assert_eq!((e.span.start, e.span.end), (7, 12));
        assert!(e.message.contains("unterminated"));
        let e = lex("button.primary").unwrap_err();
        assert_eq!(e.column(), 7);
        assert!(e.message.contains("class selectors"));
        let e = lex("a ! b").unwrap_err();
        assert!(e.suggestion.unwrap().contains("!="));
        let e = lex(r#""\u{110000}""#).unwrap_err();
        assert!(e.message.contains("unicode"));
        assert!(lex("#").is_err());
        assert!(lex("é").is_err());
    }
}
