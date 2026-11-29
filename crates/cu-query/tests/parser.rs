//! Parser golden tests: canonical text, AST shape, spans, and error diagnostics.

use cu_query::ast::*;
use cu_query::{parse, Selector};

/// `(input, canonical Display)`.
const GOLDEN: &[(&str, &str)] = &[
    ("button", "button"),
    ("  button  ", "button"),
    ("AXButton", "AXButton"),
    ("*", "*"),
    ("#save", "#save"),
    ("button#save-btn", "button#save-btn"),
    ("\"Save\"", "\"Save\""),
    ("'Save'", "\"Save\""),
    ("button\"Save\"", "button\"Save\""),
    ("button 'Save'", "button \"Save\""),
    ("[title]", "[title]"),
    ("[ title = \"Save\" ]", "[title=\"Save\"]"),
    ("[title=Save]", "[title=\"Save\"]"),
    ("[value=42]", "[value=\"42\"]"),
    ("[title!='x']", "[title!=\"x\"]"),
    ("[title*=x][value^=y][description$=z]", "[title*=\"x\"][value^=\"y\"][description$=\"z\"]"),
    ("[label~=\"save\"]", "[label~=\"save\"]"),
    ("[title=~\"^Save( As)?$\"]", "[title=~\"^Save( As)?$\"]"),
    ("[title=~\"\\d+\"]", "[title=~\"\\\\d+\"]"),
    ("[title=\"save\" i]", "[title=\"save\" i]"),
    ("[title=\"save\"i]", "[title=\"save\" i]"),
    ("[title=\"save\" s]", "[title=\"save\"]"),
    ("[id=x][desc=y]", "[identifier=\"x\"][description=\"y\"]"),
    ("[ROLE=AXButton][SubRole=AXCloseButton]", "[role=\"AXButton\"][subrole=\"AXCloseButton\"]"),
    ("window button", "window button"),
    ("window>button", "window > button"),
    ("window   >   button", "window > button"),
    ("a+b", "a + b"),
    ("a~b", "a ~ b"),
    ("a b > c + d ~ e", "a b > c + d ~ e"),
    ("a,b", "a, b"),
    ("a , b,c", "a, b, c"),
    ("button:enabled", "button:enabled"),
    (":ENABLED:Disabled", ":enabled:disabled"),
    (":focused:selected:visible:actionable", ":focused:selected:visible:actionable"),
    (":has-action(AXPress)", ":has-action(AXPress)"),
    (":has-action( \"Show Menu\" )", ":has-action(\"Show Menu\")"),
    (":nth(2)", ":nth(2)"),
    (":nth( -1 )", ":nth(-1)"),
    (":first", ":first"),
    ("button:last", "button:last"),
    (":has(button)", ":has(button)"),
    (":has(> button, + text)", ":has(> button, + text)"),
    (":has(~a b)", ":has(~ a b)"),
    (":not(:enabled)", ":not(:enabled)"),
    (":not(a, b > c)", ":not(a, b > c)"),
    (":text(\"hello\")", ":text(\"hello\")"),
    (":text(hello)", ":text(\"hello\")"),
    (":near(\"Name\")", ":near(\"Name\")"),
    (":near(text\"Name\" , 80)", ":near(text\"Name\", 80)"),
    (":near(#a, 12.5px)", ":near(#a, 12.5)"),
    (":below(\"Name\")", ":below(\"Name\")"),
    (":above(a, b)", ":above(a, b)"),
    ("input:left-of(button):right-of(text)", "input:left-of(button):right-of(text)"),
    (":within(0,0,800,600)", ":within(0, 0, 800, 600)"),
    (":within( -10 , 20.5 , 100 , 50 )", ":within(-10, 20.5, 100, 50)"),
    (":below(button:first)", ":below(button:first)"),
    (":not(:below(button:nth(2)))", ":not(:below(button:nth(2)))"),
    ("window:first button:last", "window:first button:last"),
    ("\"a\\\"b\\\\c\\n\"", "\"a\\\"b\\\\c\\n\""),
    ("\"\\u{1F600}\"", "\"😀\""),
    ("\"été\"", "\"été\""),
    (
        "window[title~=\"Settings\"] button[title=\"Save\"]:enabled",
        "window[title~=\"Settings\"] button[title=\"Save\"]:enabled",
    ),
    ("a\n\tb", "a b"),
    ("text-field", "text-field"),
    ("#_NS.42", "#_NS.42"),
];

#[test]
fn golden_canonical_form() {
    for &(input, want) in GOLDEN {
        let ast = parse(input).unwrap_or_else(|e| panic!("{input:?} should parse:\n{e}"));
        assert_eq!(ast.to_string(), want, "canonical form of {input:?}");
        // Canonical text is a fixed point and parses to an equal tree.
        let again = parse(want).unwrap_or_else(|e| panic!("canonical {want:?} should parse:\n{e}"));
        assert_eq!(again, ast, "round trip of {input:?}");
        assert_eq!(again.to_string(), want);
    }
}

#[test]
fn ast_shape() {
    let ast = parse(r#"window[title~="Settings"] > button#save"Save":enabled:nth(1), *"#).unwrap();
    assert_eq!(ast.selectors.len(), 2);
    let first = &ast.selectors[0];
    assert_eq!(first.first.role, Some(RoleSelector::Role("window".into())));
    assert_eq!(
        first.first.parts[0].kind,
        PartKind::Attr(AttrTest {
            attr: Attr::Title,
            matcher: Some(AttrMatcher {
                op: AttrOp::IContains,
                value: "Settings".into(),
                case_insensitive: false,
                normalize: false
            }),
        })
    );
    let (comb, button) = &first.rest[0];
    assert_eq!(*comb, Combinator::Child);
    assert_eq!(button.role.as_ref().unwrap().canonical().as_deref(), Some("button"));
    let kinds: Vec<&PartKind> = button.parts.iter().map(|p| &p.kind).collect();
    assert_eq!(
        kinds,
        [
            &PartKind::Id("save".into()),
            &PartKind::Label("Save".into()),
            &PartKind::Pseudo(Pseudo::Enabled),
            &PartKind::Pseudo(Pseudo::Nth(1)),
        ]
    );
    assert!(std::ptr::eq(first.subject(), button));
    assert_eq!(ast.selectors[1].first.role, Some(RoleSelector::Any));
    assert!(ast.selectors[1].first.parts.is_empty());

    let ast = parse(":has(> a b, c):near(d e, 5)").unwrap();
    let parts = &ast.selectors[0].first.parts;
    let PartKind::Pseudo(Pseudo::Has(rels)) = &parts[0].kind else { panic!("{parts:?}") };
    assert_eq!(rels[0].combinator, Some(Combinator::Child));
    assert_eq!(rels[0].selector.rest.len(), 1);
    assert_eq!(rels[1].combinator, None);
    let PartKind::Pseudo(Pseudo::Near { anchor, distance }) = &parts[1].kind else { panic!("{parts:?}") };
    assert_eq!(anchor.rest.len(), 1);
    assert_eq!(*distance, Some(5.0));
}

#[test]
fn role_aliases_resolve() {
    for (written, canonical) in [
        ("button", "button"),
        ("Button", "button"),
        ("AXButton", "button"),
        ("textfield", "textfield"),
        ("text-field", "textfield"),
        ("input", "textfield"),
        ("link", "link"),
        ("text", "statictext"),
        ("label", "statictext"),
        ("checkbox", "checkbox"),
        ("radio", "radiobutton"),
        ("popup", "popupbutton"),
        ("dropdown", "popupbutton"),
        ("app", "application"),
        ("img", "image"),
        ("AXWebArea", "webarea"),
        ("SomethingNew", "somethingnew"),
    ] {
        let ast = parse(written).unwrap();
        assert_eq!(
            ast.selectors[0].first.role.as_ref().unwrap().canonical().as_deref(),
            Some(canonical),
            "{written}"
        );
    }
}

#[test]
fn spans_cover_their_nodes() {
    let src = r#"window  >  button[title="Save"]:enabled , #x"#;
    let ast = parse(src).unwrap();
    let text = |s: cu_query::Span| &src[s.start..s.end];
    assert_eq!(text(ast.span), src);
    let first = &ast.selectors[0];
    assert_eq!(text(first.span), r#"window  >  button[title="Save"]:enabled"#);
    assert_eq!(text(first.first.span), "window");
    let button = &first.rest[0].1;
    assert_eq!(text(button.span), r#"button[title="Save"]:enabled"#);
    assert_eq!(text(button.parts[0].span), r#"[title="Save"]"#);
    assert_eq!(text(button.parts[1].span), ":enabled");
    assert_eq!(text(ast.selectors[1].span), "#x");

    let src = "a:has(> b):nth(3)";
    let ast = parse(src).unwrap();
    let parts = &ast.selectors[0].first.parts;
    assert_eq!(&src[parts[0].span.start..parts[0].span.end], ":has(> b)");
    assert_eq!(&src[parts[1].span.start..parts[1].span.end], ":nth(3)");
}

/// `(input, 1-based column, expected message fragment, expected help fragment)`.
const ERRORS: &[(&str, usize, &str, &str)] = &[
    ("", 1, "empty selector", "role"),
    ("   ", 1, "empty selector", ""),
    ("button:enabeld", 7, "unknown pseudo-class `:enabeld`", "did you mean `:enabled`?"),
    ("button:focus", 7, "unknown pseudo-class `:focus`", "`:focused`"),
    ("li:first-of-type", 3, "unknown pseudo-class", "`:first-child`"),
    ("a:nth-of-type(2)", 2, "unknown pseudo-class", "`:nth-child(An+B of button)`"),
    ("a:eq(2)", 2, "unknown pseudo-class", "`:nth(n)`"),
    ("a:nth-child(x)", 13, "expected `An+B`", "1-based"),
    ("a:nth-child(2n+)", 13, "expected `An+B`", ""),
    ("a:nth-child()", 13, "`:nth-child()` needs a position", "2n+1"),
    (":nth-child(2 of)", 16, "expected a selector after `of`", ""),
    (":nth-child(2 of :first)", 17, "positional pseudo-classes cannot be used inside `:nth-child(...)`", ""),
    (":not(a:closest(b))", 7, "`:closest` cannot be used inside `:not(...)`", "apply it outside"),
    (":has(a:closest(b))", 7, "`:closest` cannot be used inside `:has(...)`", ""),
    ("a:closest(b):closest(c)", 13, "only one `:closest`", "chain them"),
    ("[width>\"x\"]", 8, "expected a number", "[width>100]"),
    ("[title>3]", 7, "`title` is text", "numeric properties"),
    ("[width~=3]", 7, "compares text", ""),
    ("[enabled=maybe]", 10, "expected `true` or `false`", ""),
    ("[enabled>0]", 10, "compare it with `=` or `!=`", ""),
    ("[widht>3]", 2, "unknown attribute `widht`", "did you mean `width`?"),
    ("[title=x q]", 10, "unexpected `q` after the attribute value", "`n` (normalise"),
    (":in-window()", 11, "`:in-window()` needs an argument", ""),
    (":visible-in(1, 2, 3)", 20, "takes four numbers", ""),
    ("a:contains(\"x\")", 2, "unknown pseudo-class", ":text"),
    ("a:hidden", 2, "unknown pseudo-class", ":not(:visible)"),
    ("a:zzzzzz", 2, "unknown pseudo-class `:zzzzzz`", "pseudo-classes are"),
    ("a::before", 2, "pseudo-elements", "single `:`"),
    ("a:", 2, "expected a pseudo-class name", "pseudo-classes are"),
    ("a: enabled", 2, "expected a pseudo-class name", ""),
    ("button[titel=\"Save\"]", 8, "unknown attribute `titel`", "did you mean `title`?"),
    ("[name=\"x\"]", 2, "unknown attribute `name`", "`label`"),
    ("[class=x]", 2, "unknown attribute `class`", "`role`"),
    ("[qqqqqq]", 2, "unknown attribute `qqqqqq`", "attributes are title"),
    ("[=x]", 2, "expected an attribute name", "attributes are"),
    ("button[title=\"Save\"", 7, "unclosed `[`", "add `]`"),
    ("button[title", 7, "unclosed `[`", "add `]`"),
    ("button[title=]", 13, "expected a value after `=`", "[title=\"...\"]"),
    ("button[title==\"x\"]", 14, "unexpected second operator", "single operator"),
    ("button[title=\"a\" \"b\"]", 7, "unclosed `[`", ""),
    ("button[title=a b]", 16, "unexpected `b` after the attribute value", "quote values containing spaces"),
    ("button[title \"x\"]", 14, "expected an operator or `]`", "operators are"),
    ("[title=~\"(\"]", 9, "invalid regular expression", ""),
    ("button \"Save", 8, "unterminated string", "closing `\"`"),
    ("button 'Save", 8, "unterminated string", "closing `'`"),
    ("button.primary", 7, "class selectors", "`#id`"),
    ("a >", 3, "combinator `>` must be followed by a selector", "remove it"),
    ("a > > b", 3, "combinator `>` must be followed", ""),
    ("a +, b", 3, "combinator `+` must be followed", ""),
    ("> a", 1, "unexpected `>`", ""),
    ("a,", 2, "expected a selector after `,`", "trailing"),
    ("a,,b", 2, "expected a selector after `,`", ""),
    (",a", 1, "unexpected `,`", ""),
    ("a)", 2, "unmatched `)`", ""),
    ("a:not(b", 6, "unclosed `(`", "add `)`"),
    ("a:has(", 6, "unclosed `(`", ""),
    ("a:not()", 6, "`:not()` needs an argument", ""),
    ("a:not", 2, "`:not` requires an argument", ":not(:disabled)"),
    ("a:nth", 2, "`:nth` requires an argument", ":nth(0)"),
    ("a:nth(x)", 7, "expected an index", ""),
    ("a:nth(1.5)", 7, "`:nth` takes a whole number", "0-based"),
    ("a:enabled(1)", 10, "`:enabled` takes no arguments", "remove"),
    ("a:within(1,2,3)", 15, "`:within` takes four numbers", ":within(0, 0, 800, 600)"),
    ("a:within(1,2,-3,4)", 14, "width and height cannot be negative", ""),
    ("a:near(b, -5)", 11, "cannot be negative", ""),
    ("a:near(b, c)", 11, "expected a distance", ""),
    ("a:text(>)", 8, "expected a quoted string", ":text(\"Save\")"),
    ("a:has-action(1)", 14, "expected an action name", "AXPress"),
    ("a:not(:first)", 7, "positional pseudo-classes cannot be used inside `:not(...)`", "outside"),
    ("a:has(b:nth(2))", 8, "positional pseudo-classes cannot be used inside `:has(...)`", ""),
    ("a:first:last", 8, "only one of `:nth`, `:first`, `:last`", ""),
    ("\"Save\"button", 7, "unexpected `button`", "role comes first"),
    ("[title]*", 8, "unexpected `*`", "role comes first"),
    ("a = b", 3, "unexpected `=`", "inside brackets"),
    ("a ]", 3, "unexpected `]`", "matching `[`"),
    ("a 5", 3, "unexpected `5`", "pseudo-class arguments"),
    ("a ! b", 3, "must be followed by `=`", "!="),
    ("#", 1, "expected an identifier after `#`", "[identifier="),
    ("a | b", 3, "unexpected character `|`", ""),
    ("bouton é", 8, "unexpected character `é`", "quoted"),
    ("\"\\u{zz}\"", 2, "invalid unicode escape", "hex"),
];

#[test]
fn errors_point_at_the_offending_column() {
    for &(input, column, message, help) in ERRORS {
        let err = match parse(input) {
            Ok(ast) => panic!("{input:?} should not parse, got `{ast}`"),
            Err(e) => e,
        };
        assert!(
            err.message.contains(message),
            "{input:?}: message {:?} should contain {message:?}",
            err.message
        );
        assert_eq!(err.column(), column, "{input:?}: column ({})", err.message);
        let suggestion = err.suggestion.clone().unwrap_or_default();
        assert!(suggestion.contains(help), "{input:?}: help {suggestion:?} should contain {help:?}");
        assert_eq!(err.source, input);
        assert!(
            err.span.start <= err.span.end && err.span.end <= input.len(),
            "{input:?}: span {:?}",
            err.span
        );
        assert!(input.is_char_boundary(err.span.start) && input.is_char_boundary(err.span.end));
    }
}

#[test]
fn error_rendering() {
    let err = parse("button:enabeld").unwrap_err();
    assert_eq!(
        err.to_string(),
        "unknown pseudo-class `:enabeld` (column 7)\n  button:enabeld\n        ^^^^^^^^\n  help: did you mean `:enabled`?"
    );
    // Columns count characters, not bytes.
    let err = parse(r#""été" button[titel]"#).unwrap_err();
    assert_eq!(
        err.to_string(),
        "unknown attribute `titel` (column 14)\n  \"été\" button[titel]\n               ^^^^^\n  help: did you mean `title`?"
    );
    // The caret for an error at the very end sits one past the last character.
    let err = parse("a >").unwrap_err();
    assert!(err.to_string().contains("\n  a >\n    ^\n"), "{err}");
    // Newlines in the source do not break the caret line.
    let err = parse("a\n:bogus").unwrap_err();
    assert!(err.to_string().contains("\n  a :bogus\n    ^^^^^^\n"), "{err}");
    // Long selectors are windowed around the error.
    let long = format!("{} :bogus {}", "button ".repeat(40), "text ".repeat(40));
    let rendered = parse(&long).unwrap_err().to_string();
    let lines: Vec<&str> = rendered.lines().collect();
    assert!(lines[1].starts_with("  …") && lines[1].ends_with('…'), "{rendered}");
    assert!(lines[1].chars().count() < 120);
    let caret = lines[2].find('^').unwrap();
    assert_eq!(&lines[1][caret + "…".len() - 1..][..6], ":bogus", "{rendered}");
}

#[test]
fn nesting_is_bounded() {
    let deep = |n: usize| format!("{}a{}", ":not(".repeat(n), ")".repeat(n));
    assert!(parse(&deep(32)).is_ok());
    let err = parse(&deep(33)).unwrap_err();
    assert!(err.message.contains("deeper than 32"), "{err}");
    assert!(parse(&deep(5000)).is_err());

    assert_eq!(parse(&"a ".repeat(256)).unwrap().selectors[0].rest.len(), 255);
    let err = parse("a > ".repeat(300).trim_end_matches("> ")).unwrap_err();
    assert!(err.message.contains("more than 256 compound selectors"), "{err}");
    assert!(parse(&"a ".repeat(100_000)).is_err());
}

#[test]
fn selector_type_conversions_and_serde() {
    let sel: Selector = r#"window > button[title="Save"]:enabled"#.parse().unwrap();
    assert_eq!(sel.to_string(), r#"window > button[title="Save"]:enabled"#);
    assert_eq!(format!("{sel:?}"), r#"Selector(window > button[title="Save"]:enabled)"#);
    assert_eq!(Selector::try_from("  window>button[title=Save]:enabled").unwrap(), sel);
    assert_eq!(Selector::from(sel.ast().clone()), sel);

    let json = serde_json::to_string(&sel).unwrap();
    assert_eq!(json, r#""window > button[title=\"Save\"]:enabled""#);
    assert_eq!(serde_json::from_str::<Selector>(&json).unwrap(), sel);

    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Step {
        target: Selector,
        fallbacks: Vec<Selector>,
    }
    let step: Step =
        serde_json::from_str(r##"{"target": "#save", "fallbacks": ["button\"Save\"", "\"Save\""]}"##)
            .unwrap();
    assert_eq!(step.target.to_string(), "#save");
    assert_eq!(serde_json::from_str::<Step>(&serde_json::to_string(&step).unwrap()).unwrap(), step);
    // Also from an owned (non-borrowed) string source.
    let value = serde_json::json!("a b");
    assert_eq!(serde_json::from_value::<Selector>(value).unwrap().to_string(), "a b");

    let err = serde_json::from_str::<Selector>(r#""button:enabeld""#).unwrap_err().to_string();
    assert!(err.contains("unknown pseudo-class") && err.contains("did you mean `:enabled`?"), "{err}");
    assert!(serde_json::from_str::<Selector>("42").is_err());
}

#[test]
fn errors_convert_to_core_errors() {
    let parse_err: cu_core::Error = parse("a:").unwrap_err().into();
    assert_eq!(parse_err.code(), "invalid_argument");
    let tree = cu_core::Element::new("AXWindow");
    let missing: cu_core::Error = cu_query::select_one(&tree, "button").unwrap_err().into();
    assert_eq!(missing.code(), "not_found");
}
