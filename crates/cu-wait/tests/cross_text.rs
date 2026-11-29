//! "Contains, ignoring case" and friends exist twice: cu-wait's [`TextMatch`] (window titles,
//! on-screen text) and cu-query's attribute operators (`~=`, `*=`, `=`, `i`). The same needle
//! and text must give the same answer in both — through the tree walk and through the index.

use cu_core::{Element, Tree};
use cu_query::{Index, Selector};
use cu_wait::TextMatch;

fn tree(titles: &[&str]) -> Tree {
    let mut root = Element::new("AXWindow");
    root.children = titles
        .iter()
        .map(|t| {
            let mut e = Element::new("AXStaticText");
            e.title = Some(t.to_string());
            e
        })
        .collect();
    Tree { pid: 1, app_name: "t".into(), root, truncated: false }
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

const TEXTS: &[&str] = &[
    "Save",
    "SAVE AS…",
    "save changes",
    "Ünïcödé Straße",
    "STRASSE",
    "ΟΔΟΣ",
    "ΟΔΟΣΑ",
    "οδος",
    "\u{212A}elvin",
    "\u{0130}stanbul",
    "istanbul",
    "kelvin",
    "ǅemal",
    "",
];

const NEEDLES: &[&str] = &[
    "save", "SAVE", "e a", "ünï", "ÜNÏ", "straße", "ΟΔΟΣ", "ΔΟΣ", "δοσ", "kelvin", "KELVIN", "\u{212A}", "i",
    "İ", "ǆ", "Ǆ", "",
];

#[test]
fn ignoring_case_agrees_between_cu_wait_and_cu_query() {
    let t = tree(TEXTS);
    let index = Index::new(&t);
    for needle in NEEDLES {
        let ours: Vec<&str> = TEXTS
            .iter()
            .copied()
            .filter(|s| TextMatch::ContainsIgnoreCase(needle.to_string()).matches(s))
            .collect();
        for selector in [
            format!("statictext[title~={}]", quote(needle)),
            format!("statictext[title*={} i]", quote(needle)),
        ] {
            let sel: Selector = selector.parse().unwrap();
            let walked: Vec<&str> =
                sel.select_all(&t).iter().map(|m| m.element.title.as_deref().unwrap_or("")).collect();
            let indexed: Vec<&str> =
                index.select_all(&sel).iter().map(|m| m.element.title.as_deref().unwrap_or("")).collect();
            assert_eq!(walked, ours, "{selector}: cu-query walk vs cu-wait ContainsIgnoreCase({needle:?})");
            assert_eq!(indexed, ours, "{selector}: cu-query index vs cu-wait ContainsIgnoreCase({needle:?})");
        }
    }
}

#[test]
fn exact_and_contains_agree_between_cu_wait_and_cu_query() {
    let t = tree(TEXTS);
    let index = Index::new(&t);
    for needle in NEEDLES.iter().chain(TEXTS) {
        for (op, matcher) in
            [("=", TextMatch::Exact(needle.to_string())), ("*=", TextMatch::Contains(needle.to_string()))]
        {
            if needle.is_empty() {
                continue; // `[title=""]` is "present and empty" in cu-query; not comparable.
            }
            let ours: Vec<&str> = TEXTS.iter().copied().filter(|s| matcher.matches(s)).collect();
            let sel: Selector = format!("statictext[title{op}{}]", quote(needle)).parse().unwrap();
            let walked: Vec<&str> =
                sel.select_all(&t).iter().map(|m| m.element.title.as_deref().unwrap_or("")).collect();
            let indexed: Vec<&str> =
                index.select_all(&sel).iter().map(|m| m.element.title.as_deref().unwrap_or("")).collect();
            assert_eq!(walked, ours, "[title{op}{needle:?}] walk");
            assert_eq!(indexed, ours, "[title{op}{needle:?}] index");
        }
    }
}
