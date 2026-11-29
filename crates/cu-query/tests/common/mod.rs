//! Shared fixtures: a hand-built "settings window" tree, a deterministic PRNG, and random
//! tree / selector generators for the property tests.
#![allow(dead_code)]

pub mod reference;

use cu_core::{Element, Rect, Tree};
use cu_query::ast::*;
use cu_query::{Index, Match, Selector, Span};

pub fn el(role: &str) -> Element {
    Element::new(role)
}

pub trait Build: Sized {
    fn title(self, s: &str) -> Self;
    fn value(self, s: &str) -> Self;
    fn desc(self, s: &str) -> Self;
    fn ident(self, s: &str) -> Self;
    fn subrole(self, s: &str) -> Self;
    fn frame(self, x: f64, y: f64, w: f64, h: f64) -> Self;
    fn actions(self, a: &[&str]) -> Self;
    fn disabled(self) -> Self;
    fn focused(self) -> Self;
    fn selected(self) -> Self;
    fn kids(self, children: Vec<Element>) -> Self;
}

impl Build for Element {
    fn title(mut self, s: &str) -> Self {
        self.title = Some(s.into());
        self
    }
    fn value(mut self, s: &str) -> Self {
        self.value = Some(s.into());
        self
    }
    fn desc(mut self, s: &str) -> Self {
        self.description = Some(s.into());
        self
    }
    fn ident(mut self, s: &str) -> Self {
        self.identifier = Some(s.into());
        self
    }
    fn subrole(mut self, s: &str) -> Self {
        self.subrole = Some(s.into());
        self
    }
    fn frame(mut self, x: f64, y: f64, w: f64, h: f64) -> Self {
        self.frame = Some(Rect::new(x, y, w, h));
        self
    }
    fn actions(mut self, a: &[&str]) -> Self {
        self.actions = a.iter().map(|s| s.to_string()).collect();
        self
    }
    fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }
    fn focused(mut self) -> Self {
        self.focused = true;
        self
    }
    fn selected(mut self) -> Self {
        self.selected = true;
        self
    }
    fn kids(mut self, children: Vec<Element>) -> Self {
        self.children = children;
        self
    }
}

/// The fixture every evaluation test runs against. Tags (see [`tag`]) in document order:
///
/// ```text
/// /            Notes                      AXApplication
/// /0           AXMenuBar
/// /0/0         File                       AXMenuBarItem
/// /0/0/0       AXMenu
/// /0/0/0/0     New                        AXMenuItem  [AXPress]
/// /0/0/0/1     menu-save                  AXMenuItem "Save" [AXPress] disabled
/// /0/1         Edit                       AXMenuBarItem
/// /1           settings-window            AXWindow "Settings — Notes"   (100,100 800x600)
/// /1/0         toolbar                    AXToolbar                     (100,100 800x40)
/// /1/0/0       Back                       AXButton [AXPress]            (110,105 30x30)
/// /1/0/1       Forward                    AXButton disabled             (145,105 30x30)
/// /1/0/2       search                     AXTextField/AXSearchField desc "Search", focused (600,105 200x30)
/// /1/1         sidebar                    AXGroup                       (100,140 200x560)
/// /1/1/0       AXOutline
/// /1/1/0/0     AXRow (selected)  > General   AXStaticText
/// /1/1/0/1     AXRow             > Accounts  AXStaticText
/// /1/1/0/2     AXRow             > Advanced  AXStaticText
/// /1/2         content                    AXGroup                       (300,140 600x560)
/// /1/2/0       Name                       AXStaticText                  (320,160 80x20)
/// /1/2/1       name-field                 AXTextField value "Sam"       (410,160 200x20)
/// /1/2/2       Email                      AXStaticText                  (320,190 80x20)
/// /1/2/3       sam@example.com            AXTextField                   (410,190 200x20)
/// /1/2/4       Enable sync                AXCheckBox value "1" [AXPress] (320,220 150x20)
/// /1/2/5       Send analytics             AXCheckBox value "0" [AXPress] (320,250 150x20)
/// /1/2/6       Theme                      AXPopUpButton value "Dark" [AXPress, AXShowMenu] (320,280 150x24)
/// /1/2/7       Learn more…                AXLink [AXPress]              (320,310 100x20)
/// /1/2/8       Avatar                     AXImage (no frame)
/// /1/2/9       cancel                     AXButton "Cancel" [AXPress]   (680,650 90x30)
/// /1/2/10      save                       AXButton "Save" [AXPress]     (780,650 90x30)
/// /2           Untitled                   AXWindow                      (50,50 400x300)
/// /2/0         editor                     AXTextArea
/// /2/1         Save                       AXButton [AXPress]            (60,300 80x30)
/// ```
pub fn fixture() -> Tree {
    let press = &["AXPress"][..];
    let row = |text: &str| el("AXRow").kids(vec![el("AXStaticText").value(text)]);
    let root = el("AXApplication").title("Notes").kids(vec![
        el("AXMenuBar").kids(vec![
            el("AXMenuBarItem").title("File").kids(vec![el("AXMenu").kids(vec![
                el("AXMenuItem").title("New").actions(press),
                el("AXMenuItem").title("Save").ident("menu-save").actions(press).disabled(),
            ])]),
            el("AXMenuBarItem").title("Edit"),
        ]),
        el("AXWindow")
            .title("Settings — Notes")
            .ident("settings-window")
            .frame(100.0, 100.0, 800.0, 600.0)
            .kids(vec![
                el("AXToolbar").ident("toolbar").frame(100.0, 100.0, 800.0, 40.0).kids(vec![
                    el("AXButton").title("Back").frame(110.0, 105.0, 30.0, 30.0).actions(press),
                    el("AXButton").title("Forward").frame(145.0, 105.0, 30.0, 30.0).disabled(),
                    el("AXTextField")
                        .subrole("AXSearchField")
                        .desc("Search")
                        .ident("search")
                        .value("")
                        .frame(600.0, 105.0, 200.0, 30.0)
                        .focused(),
                ]),
                el("AXGroup").ident("sidebar").frame(100.0, 140.0, 200.0, 560.0).kids(vec![
                    el("AXOutline").kids(vec![row("General").selected(), row("Accounts"), row("Advanced")])
                ]),
                el("AXGroup").ident("content").frame(300.0, 140.0, 600.0, 560.0).kids(vec![
                    el("AXStaticText").value("Name").frame(320.0, 160.0, 80.0, 20.0),
                    el("AXTextField").ident("name-field").value("Sam").frame(410.0, 160.0, 200.0, 20.0),
                    el("AXStaticText").value("Email").frame(320.0, 190.0, 80.0, 20.0),
                    el("AXTextField").value("sam@example.com").frame(410.0, 190.0, 200.0, 20.0),
                    el("AXCheckBox")
                        .title("Enable sync")
                        .value("1")
                        .frame(320.0, 220.0, 150.0, 20.0)
                        .actions(press),
                    el("AXCheckBox")
                        .title("Send analytics")
                        .value("0")
                        .frame(320.0, 250.0, 150.0, 20.0)
                        .actions(press),
                    el("AXPopUpButton")
                        .title("Theme")
                        .value("Dark")
                        .frame(320.0, 280.0, 150.0, 24.0)
                        .actions(&["AXPress", "AXShowMenu"]),
                    el("AXLink").title("Learn more…").frame(320.0, 310.0, 100.0, 20.0).actions(press),
                    el("AXImage").desc("Avatar"),
                    el("AXButton")
                        .title("Cancel")
                        .ident("cancel")
                        .frame(680.0, 650.0, 90.0, 30.0)
                        .actions(press),
                    el("AXButton").title("Save").ident("save").frame(780.0, 650.0, 90.0, 30.0).actions(press),
                ]),
            ]),
        el("AXWindow").title("Untitled").frame(50.0, 50.0, 400.0, 300.0).kids(vec![
            el("AXTextArea").ident("editor").value("Hello world\nSecond line"),
            el("AXButton").title("Save").frame(60.0, 300.0, 80.0, 30.0).actions(press),
        ]),
    ]);
    Tree { pid: 1, app_name: "Notes".into(), root, truncated: false }
}

/// A short name for an element: identifier, else label, else role.
pub fn tag(e: &Element) -> String {
    e.identifier.clone().or_else(|| e.label().map(str::to_string)).unwrap_or_else(|| e.role.clone())
}

pub fn tags(matches: &[Match<'_>]) -> Vec<String> {
    matches.iter().map(|m| tag(m.element)).collect()
}

/// Run `selector` both by walking and through an index, check that every entry point agrees,
/// and return the tags of the matches.
pub fn query(tree: &Tree, selector: &str) -> Vec<String> {
    let sel = Selector::parse(selector).unwrap_or_else(|e| panic!("{selector}\n{e}"));
    check_consistent(&tree.root, &sel)
}

pub fn check_consistent(root: &Element, sel: &Selector) -> Vec<String> {
    let walked = sel.select_all(root);
    let index = Index::new(root);
    let indexed = index.select_all(sel);
    assert_eq!(walked, indexed, "walk and index disagree for `{sel}`");
    for m in &walked {
        assert!(std::ptr::eq(m.path.resolve(root).unwrap(), m.element), "bad path for `{sel}`");
        assert!(sel.matches(root, &m.path), "`{sel}` selected {} but matches() says no", m.path);
        assert!(index.matches(sel, &m.path));
    }
    assert_eq!(sel.select_first(root), walked.first().cloned(), "select_first for `{sel}`");
    assert_eq!(index.select_first(sel), walked.first().cloned());
    assert_eq!(sel.count(root), walked.len());
    assert_eq!(index.count(sel), walked.len());
    tags(&walked)
}

/// xorshift64*: deterministic, dependency-free randomness for property tests.
pub struct Rng(pub u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

pub const ROLES: &[&str] = &[
    "AXWindow",
    "AXButton",
    "AXStaticText",
    "AXTextField",
    "AXGroup",
    "AXRow",
    "AXCheckBox",
    "AXLink",
    "AXImage",
    "button",
    "Custom Role",
    "",
    "AXText",
];
pub const WORDS: &[&str] = &[
    "Save",
    "save",
    "Cancel",
    "Open File",
    "Open",
    "Settings",
    "Name",
    "Close \"tab\"",
    "back\\slash",
    "École",
    "naïve café",
    "line\nbreak",
    "",
    " ",
    "İstanbul",
    "tab\there",
    "OK",
    "Don\u{2019}t Save",
    "Save\u{a0}As\u{2026}",
    "Settings \u{2014} Window",
    "  spaced   out ",
];
pub const IDENTS: &[&str] =
    &["save", "cancel", "main", "_NS:42", "a.b", "has space", "x-1", "é", "", "dup", "dup"];

fn random_element(rng: &mut Rng) -> Element {
    let mut e = Element::new(rng.pick(ROLES));
    if rng.chance(45) {
        e.title = Some(rng.pick(WORDS).to_string());
    }
    if rng.chance(25) {
        e.value = Some(rng.pick(WORDS).to_string());
    }
    if rng.chance(20) {
        e.description = Some(rng.pick(WORDS).to_string());
    }
    if rng.chance(25) {
        e.identifier = Some(rng.pick(IDENTS).to_string());
    }
    if rng.chance(10) {
        e.subrole = Some(rng.pick(&["AXCloseButton", "AXSearchField"]).to_string());
    }
    if rng.chance(70) {
        let (w, h) = if rng.chance(10) {
            (0.0, 0.0)
        } else {
            (10.0 + rng.below(200) as f64, 10.0 + rng.below(60) as f64)
        };
        e.frame = Some(Rect::new(rng.below(800) as f64, rng.below(600) as f64, w, h));
    }
    e.enabled = !rng.chance(15);
    e.focused = rng.chance(3);
    e.selected = rng.chance(10);
    if rng.chance(40) {
        e.actions.push("AXPress".into());
    }
    if rng.chance(10) {
        e.actions.push("AXShowMenu".into());
    }
    e
}

/// A random tree with exactly `n` elements.
pub fn random_tree(rng: &mut Rng, n: usize) -> Element {
    // parents[i] < i, biased toward recent elements so trees get some depth.
    let mut nodes: Vec<Element> = (0..n.max(1)).map(|_| random_element(rng)).collect();
    let parents: Vec<usize> =
        (0..nodes.len()).map(|i| if i == 0 { 0 } else { i - 1 - rng.below(i.min(6)) }).collect();
    for i in (1..nodes.len()).rev() {
        let child = std::mem::take(&mut nodes[i]);
        // Children are attached in reverse; restore document order afterwards.
        nodes[parents[i]].children.push(child);
    }
    fn fix(e: &mut Element) {
        e.children.reverse();
        e.children.iter_mut().for_each(fix);
    }
    let mut root = nodes.swap_remove(0);
    fix(&mut root);
    root
}

const STRINGS: &[&str] = &[
    "Save",
    "save",
    "a",
    "Open",
    "é",
    "x\"y",
    "back\\slash",
    "new\nline",
    "tab\t",
    "",
    "İ",
    "1",
    "…",
    "'q'",
    "Don't save",
    "save as...",
    "settings - window",
    "spaced out",
];
const REGEXES: &[&str] = &["^Sa", "e$", "[A-Z]\\w+", "a|b", "\\d+", "(?i)SAVE", "."];
const ROLE_NAMES: &[&str] = &[
    "button",
    "AXButton",
    "text",
    "textfield",
    "group",
    "row",
    "AXStaticText",
    "link",
    "Check-Box",
    "custom_thing",
    "i",
    "s",
];
const HASHES: &[&str] = &["save", "cancel", "a.b", "x-1", "_NS.42", "dup", "9lives"];

fn list(rng: &mut Rng, depth: usize, positional: bool) -> SelectorList {
    let n = 1 + usize::from(rng.chance(25)) + usize::from(rng.chance(5));
    SelectorList {
        selectors: (0..n).map(|_| complex(rng, depth, positional)).collect(),
        span: Span::default(),
    }
}

fn complex(rng: &mut Rng, depth: usize, positional: bool) -> ComplexSelector {
    let n = if rng.chance(50) { 0 } else { 1 + rng.below(2) };
    ComplexSelector {
        first: compound(rng, depth, positional),
        rest: (0..n)
            .map(|_| {
                let comb = match rng.below(8) {
                    0..=3 => Combinator::Descendant,
                    4 | 5 => Combinator::Child,
                    6 => Combinator::NextSibling,
                    _ => Combinator::SubsequentSibling,
                };
                (comb, compound(rng, depth, positional))
            })
            .collect(),
        span: Span::default(),
    }
}

fn compound(rng: &mut Rng, depth: usize, positional: bool) -> CompoundSelector {
    let role = match rng.below(10) {
        0 => Some(RoleSelector::Any),
        1..=5 => Some(RoleSelector::Role(rng.pick(ROLE_NAMES).to_string())),
        _ => None,
    };
    let n = if role.is_some() { rng.below(3) } else { 1 + rng.below(2) };
    let mut parts: Vec<Part> = (0..n).map(|_| part(rng, depth).into()).collect();
    // `:closest` resolves against the whole tree, so (like positions) not inside `:has` / `:not`.
    if positional && depth > 0 && rng.chance(6) {
        let at = rng.below(parts.len() + 1);
        parts.insert(at, PartKind::Pseudo(Pseudo::Closest(list(rng, depth - 1, true))).into());
    }
    if positional && rng.chance(15) {
        let p = match rng.below(4) {
            0 => Pseudo::First,
            1 => Pseudo::Last,
            _ => Pseudo::Nth(rng.below(7) as i64 - 3),
        };
        let at = rng.below(parts.len() + 1);
        parts.insert(at, PartKind::Pseudo(p).into());
    }
    CompoundSelector { role, parts, span: Span::default() }
}

/// Parts added after the first generation of the language: properties, structural positions,
/// window scoping, viewport intersection and normalised text.
fn newer_part(rng: &mut Rng, depth: usize) -> PartKind {
    match rng.below(if depth == 0 { 7 } else { 8 }) {
        0 | 1 => {
            let prop = Prop::ALL[rng.below(Prop::ALL.len())];
            let test = if rng.chance(15) {
                None
            } else if prop.is_boolean() {
                Some(([CmpOp::Eq, CmpOp::Ne][rng.below(2)], rng.below(2) as f64))
            } else {
                let op = [CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge][rng.below(6)];
                let value = match prop {
                    Prop::Children => rng.below(4) as f64,
                    _ => (rng.below(80) * 10) as f64 - 20.0,
                };
                Some((op, value))
            };
            PartKind::Compare(Comparison { prop, test })
        }
        2 => {
            PartKind::Pseudo([Pseudo::FirstChild, Pseudo::LastChild, Pseudo::OnlyChild][rng.below(3)].clone())
        }
        3 | 7 => {
            let (a, b) = [(0, 1), (0, 2), (2, 1), (2, 0), (-1, 3), (1, 0), (3, -1), (0, -1)][rng.below(8)];
            let of = (depth > 0 && rng.chance(30)).then(|| list(rng, depth - 1, false));
            let nth = NthChild { a, b, of };
            PartKind::Pseudo(if rng.chance(50) { Pseudo::NthChild(nth) } else { Pseudo::NthLastChild(nth) })
        }
        4 => PartKind::Pseudo(Pseudo::InWindow(rng.pick(&["Save", "set", "", "WINDOW", "é"]).to_string())),
        5 => PartKind::Pseudo(Pseudo::VisibleIn {
            x: rng.below(600) as f64 - 50.0,
            y: rng.below(400) as f64,
            width: rng.below(400) as f64,
            height: rng.below(300) as f64 + 0.5,
        }),
        _ => PartKind::Pseudo(Pseudo::TextNormalized(rng.pick(STRINGS).to_string())),
    }
}

fn part(rng: &mut Rng, depth: usize) -> PartKind {
    if rng.chance(18) {
        return newer_part(rng, depth);
    }
    match rng.below(if depth == 0 { 12 } else { 16 }) {
        0 => PartKind::Id(rng.pick(HASHES).to_string()),
        1 => PartKind::Label(rng.pick(STRINGS).to_string()),
        2..=5 => {
            let attr = Attr::ALL[rng.below(Attr::ALL.len())];
            let matcher = if rng.chance(15) {
                None
            } else {
                let op = [
                    AttrOp::Eq,
                    AttrOp::Eq,
                    AttrOp::Ne,
                    AttrOp::Contains,
                    AttrOp::Prefix,
                    AttrOp::Suffix,
                    AttrOp::IContains,
                    AttrOp::Regex,
                ][rng.below(8)];
                let value = if op == AttrOp::Regex { rng.pick(REGEXES) } else { rng.pick(STRINGS) };
                let case_insensitive = rng.chance(30);
                Some(AttrMatcher {
                    op,
                    value: value.to_string(),
                    case_insensitive,
                    normalize: rng.chance(15),
                })
            };
            PartKind::Attr(AttrTest { attr, matcher })
        }
        6..=11 => PartKind::Pseudo(match rng.below(10) {
            0 => Pseudo::Enabled,
            1 => Pseudo::Disabled,
            2 => Pseudo::Focused,
            3 => Pseudo::Selected,
            4 => Pseudo::Visible,
            5 => Pseudo::Actionable,
            6 => Pseudo::HasAction(rng.pick(&["AXPress", "press", "AXShowMenu", "Show Menu"]).to_string()),
            7 => Pseudo::Text(rng.pick(STRINGS).to_string()),
            8 => Pseudo::Within {
                x: rng.below(400) as f64 - 50.0,
                y: rng.below(300) as f64 / 4.0,
                width: rng.below(900) as f64,
                height: rng.below(700) as f64 + 0.5,
            },
            _ => Pseudo::Visible,
        }),
        12 => PartKind::Pseudo(Pseudo::Not(list(rng, depth - 1, false))),
        13 => {
            let n = 1 + usize::from(rng.chance(20));
            PartKind::Pseudo(Pseudo::Has(
                (0..n)
                    .map(|_| RelativeSelector {
                        combinator: match rng.below(6) {
                            0 => Some(Combinator::Child),
                            1 => Some(Combinator::NextSibling),
                            2 => Some(Combinator::SubsequentSibling),
                            _ => None,
                        },
                        selector: complex(rng, depth - 1, false),
                    })
                    .collect(),
            ))
        }
        14 => PartKind::Pseudo(Pseudo::Near {
            anchor: Box::new(complex(rng, depth - 1, true)),
            distance: rng.chance(60).then(|| rng.below(300) as f64 / 2.0),
        }),
        _ => {
            let l = list(rng, depth - 1, true);
            PartKind::Pseudo(match rng.below(4) {
                0 => Pseudo::Below(l),
                1 => Pseudo::Above(l),
                2 => Pseudo::LeftOf(l),
                _ => Pseudo::RightOf(l),
            })
        }
    }
}

/// A random, valid selector syntax tree (obeying the rules the parser enforces).
pub fn random_selector(rng: &mut Rng) -> SelectorList {
    list(rng, 2, true)
}
