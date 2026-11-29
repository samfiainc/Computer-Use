//! Trees shaped like the ones real macOS applications return, one per hard case for pruning:
//! a Chromium page with a deep `AXWebArea`, a 10,000-row table, a code editor, an Electron chat
//! client, a settings window with nested split views, an open menu, a modal sheet, an
//! authentication dialog with a secure field, and a mostly-canvas app.
//!
//! No tree here was captured from a machine (Accessibility permission was not available when
//! they were written). They follow Apple's documented roles and subroles and the structure
//! AppKit, WebKit and Chromium are known to expose: every menu bar item carries its (closed)
//! menu, tables list every row plus their column objects, web content is wrapped in landmark
//! groups with heading levels in `AXValue`, Chromium puts `AXPress` on text inside clickable
//! containers, secure fields report bullets, and scroll areas keep their scroll bars as
//! children.

use super::*;

const DISPLAY: Rect = Rect::new(0.0, 0.0, 1440.0, 900.0);

/// Every scenario in this module.
pub fn all() -> Vec<Scenario> {
    vec![
        browser(),
        table(10_000),
        editor(),
        chat(),
        network_settings(),
        menu_open(),
        sheet(),
        secure_dialog(),
        canvas(),
    ]
}

/// A menu bar the way AppKit reports it: every item has its menu as a child whether or not it
/// is showing. Closed menus have no geometry (alternately missing and zero-size frames, both of
/// which occur). `open` shows one menu with real frames.
fn menu_bar_with_menus(menus: &[(&str, &[&str])], open: Option<usize>) -> Element {
    let mut x = 10.0;
    let items = menus.iter().enumerate().map(|(i, (title, entries))| {
        let w = 14.0 + 8.0 * title.len() as f64;
        let showing = open == Some(i);
        let entry = |j: usize, label: &str| {
            let mut item = n("AXMenuItem").act(&["AXPress", "AXCancel"]);
            // "" is a separator; "… (off)" is disabled; "… >" has a (closed) submenu.
            let (label, off) = match label.strip_suffix(" (off)") {
                Some(l) => (l, true),
                None => (label, label.is_empty()),
            };
            if off {
                item = item.disabled();
            }
            if let Some(l) = label.strip_suffix(" >") {
                let sub = n("AXMenu").kids((0..4).map(|k| n("AXMenuItem").t(&format!("{l} option {k}"))));
                item = item.t(l).kids([sub]);
            } else if !label.is_empty() {
                item = item.t(label);
            }
            if showing {
                item.f(x, 24.0 + 22.0 * j as f64, 260.0, 22.0)
            } else if i % 2 == 0 {
                item.f(0.0, 0.0, 0.0, 0.0)
            } else {
                item
            }
        };
        let mut menu = n("AXMenu").kids(entries.iter().enumerate().map(|(j, l)| entry(j, l)));
        if showing {
            menu = menu.f(x, 24.0, 260.0, 22.0 * entries.len() as f64);
        } else if i % 2 == 0 {
            menu = menu.f(0.0, 0.0, 0.0, 0.0);
        }
        let mut item =
            n("AXMenuBarItem").t(title).f(x, 0.0, w, 24.0).act(&["AXPress", "AXCancel"]).kids([menu]);
        if showing {
            item = item.selected();
        }
        x += w;
        item
    });
    n("AXMenuBar").f(0.0, 0.0, 1440.0, 24.0).kids(items.collect::<Vec<_>>())
}

const FILE_MENU: &[&str] =
    &["New", "Open…", "Open Recent >", "", "Close", "Save…", "Revert To > (off)", "", "Print…"];
const EDIT_MENU: &[&str] =
    &["Undo (off)", "Redo (off)", "", "Cut", "Copy", "Paste", "Select All", "", "Find >"];
const VIEW_MENU: &[&str] = &["Show Tab Bar", "Show Sidebar", "", "Enter Full Screen"];
const WINDOW_MENU: &[&str] = &["Minimize", "Zoom", "", "Bring All to Front"];
const HELP_MENU: &[&str] = &["Search", "User Guide"];

fn standard_menus(app: &'static str) -> Vec<(&'static str, &'static [&'static str])> {
    vec![
        ("Apple", &["About This Mac", "System Settings…", "", "Sleep", "Restart…", "Shut Down…"]),
        (app, &["About", "Settings…", "", "Hide", "Quit"]),
        ("File", FILE_MENU),
        ("Edit", EDIT_MENU),
        ("View", VIEW_MENU),
        ("Window", WINDOW_MENU),
        ("Help", HELP_MENU),
    ]
}

fn scenario(
    name: &'static str,
    pid: Pid,
    app_name: &str,
    bundle: &str,
    tree: Tree,
    title: &str,
    bounds: Rect,
) -> Scenario {
    Scenario {
        name,
        display: DISPLAY,
        tree,
        apps: vec![app(pid, app_name, bundle, true), app(501, "Finder", "com.apple.finder", false)],
        windows: vec![window(pid as u32, pid, app_name, title, bounds)],
        ocr: Vec::new(),
    }
}

/// Wrap `e` in `depth` anonymous groups with the same frame, as web engines do.
fn nest(e: Element, depth: usize) -> Element {
    (0..depth).fold(e, |inner, _| {
        let f = inner.frame.unwrap_or_default();
        group(f.x, f.y, f.width, f.height).kids([inner])
    })
}

/// A web link: `AXLink` around static text that itself advertises `AXPress` (Chromium's
/// "click ancestor" default action).
fn link(label: &str, x: f64, y: f64, w: f64) -> Element {
    n("AXLink").f(x, y, w, 18.0).press().kids([text(label, x, y, w, 18.0).press()])
}

fn heading(level: u8, label: &str, x: f64, y: f64, w: f64) -> Element {
    n("AXHeading").v(&level.to_string()).f(x, y, w, 30.0).kids([text(label, x, y, w, 30.0)])
}

/// A paragraph the way browsers expose one: a group of inline runs — text, a link, more text —
/// wrapped over two lines.
fn paragraph(i: usize, x: f64, y: f64, w: f64) -> Element {
    group(x, y, w, 40.0).kids([
        text(
            &format!("Paragraph {i} opens with a plain run about ownership and borrowing in"),
            x,
            y,
            w - 120.0,
            18.0,
        ),
        link("the Rust book", x + w - 116.0, y, 110.0),
        text(
            "and continues on a second line with more detail than an agent needs.",
            x,
            y + 20.0,
            w - 80.0,
            18.0,
        ),
    ])
}

/// Chrome on a long Wikipedia-style article, scrolled about a third of the way down: a tab
/// strip, a toolbar, and a web area whose content sits under landmark groups nested many levels
/// deep, most of it above or below the viewport.
pub fn browser() -> Scenario {
    let pid = 3101;
    let (wx, wy, ww, wh) = (0.0, 25.0, 1440.0, 875.0);
    let title = "Rust (programming language) - Wikipedia";
    let tab = |label: &str, i: usize, active: bool| {
        let x = 80.0 + 240.0 * i as f64;
        n("AXRadioButton")
            .sub("AXTabButton")
            .t(label)
            .v(if active { "1" } else { "0" })
            .f(x, wy + 6.0, 236.0, 34.0)
            .press()
            .kids([n("AXButton").d("Close").f(x + 208.0, wy + 14.0, 18.0, 18.0).press()])
    };
    let tabs = n("AXTabGroup").f(wx, wy, ww, 40.0).kids([
        tab(title, 0, true),
        tab("crates.io: Rust Package Registry", 1, false),
        tab("Inbox (3)", 2, false),
        n("AXButton").d("New Tab").f(810.0, wy + 10.0, 28.0, 28.0).press(),
    ]);
    let toolbar = n("AXToolbar").f(wx, wy + 40.0, ww, 44.0).kids([
        n("AXButton").d("Back").f(12.0, wy + 48.0, 28.0, 28.0).press(),
        n("AXButton").d("Forward").f(46.0, wy + 48.0, 28.0, 28.0).press().disabled(),
        n("AXButton").d("Reload").f(80.0, wy + 48.0, 28.0, 28.0).press(),
        n("AXTextField")
            .d("Address and search bar")
            .v("en.wikipedia.org/wiki/Rust_(programming_language)")
            .f(120.0, wy + 46.0, 1100.0, 32.0),
        n("AXButton").d("Bookmark this tab").f(1230.0, wy + 48.0, 28.0, 28.0).press(),
        n("AXMenuButton").d("Chrome").f(1400.0, wy + 48.0, 28.0, 28.0).press(),
    ]);

    // Page coordinates → screen: the viewport starts at `top` and the page is scrolled by 1200.
    let top = wy + 84.0;
    let view_h = wh - 84.0;
    let sy = |page_y: f64| top + page_y - 1200.0;
    let banner = n("AXGroup").sub("AXLandmarkBanner").f(0.0, sy(0.0), ww, 60.0).kids([
        n("AXLink")
            .f(20.0, sy(10.0), 160.0, 40.0)
            .press()
            .kids([n("AXImage").d("Wikipedia, the free encyclopedia").f(20.0, sy(10.0), 160.0, 40.0)]),
        n("AXGroup").sub("AXLandmarkSearch").f(400.0, sy(12.0), 500.0, 36.0).kids([
            n("AXTextField").sub("AXSearchField").d("Search Wikipedia").f(400.0, sy(12.0), 420.0, 36.0),
            n("AXButton").t("Search").f(824.0, sy(12.0), 76.0, 36.0).press(),
        ]),
        link("Donate", 1180.0, sy(20.0), 60.0),
        link("Create account", 1250.0, sy(20.0), 110.0),
        link("Log in", 1370.0, sy(20.0), 50.0),
    ]);
    // The table of contents is sticky, so it stays in view.
    let sections = [
        "History",
        "Syntax and features",
        "Memory safety",
        "Ownership",
        "Types and polymorphism",
        "Macros",
        "Interface with C and C++",
        "Ecosystem",
        "Performance",
        "Adoption",
        "References",
    ];
    let toc =
        n("AXGroup").sub("AXLandmarkNavigation").d("Contents").f(20.0, top + 20.0, 220.0, 420.0).kids([
            heading(2, "Contents", 20.0, top + 20.0, 200.0),
            n("AXList").sub("AXContentList").f(20.0, top + 60.0, 220.0, 360.0).kids(
                sections.iter().enumerate().map(|(i, s)| {
                    let y = top + 60.0 + 30.0 * i as f64;
                    group(20.0, y, 220.0, 28.0).kids([link(s, 30.0, y + 4.0, 200.0)])
                }),
            ),
        ]);
    let cx = 280.0;
    let cw = 860.0;
    let mut article = vec![heading(1, "Rust (programming language)", cx, sy(80.0), cw)];
    let mut page_y = 140.0;
    for (i, s) in sections.iter().enumerate() {
        article.push(heading(2, s, cx, sy(page_y), cw));
        page_y += 44.0;
        for p in 0..5 {
            article.push(paragraph(i * 5 + p, cx, sy(page_y), cw));
            page_y += 52.0;
        }
        if i == 4 {
            // A code sample and a bulleted list, both in view.
            article.push(group(cx, sy(page_y), cw, 60.0).kids([
                text("fn main() {", cx + 10.0, sy(page_y), 300.0, 18.0),
                text("    println!(\"Hello, world!\");", cx + 10.0, sy(page_y) + 20.0, 300.0, 18.0),
                text("}", cx + 10.0, sy(page_y) + 40.0, 300.0, 18.0),
            ]));
            page_y += 70.0;
            article.push(n("AXList").sub("AXContentList").f(cx, sy(page_y), cw, 66.0).kids((0..3).map(
                |k| {
                    let y = sy(page_y) + 22.0 * k as f64;
                    group(cx, y, cw, 20.0).kids([
                        n("AXListMarker").v("• ").f(cx, y, 14.0, 18.0),
                        text(&format!("List item {k} about traits"), cx + 16.0, y, 400.0, 18.0),
                    ])
                },
            )));
            page_y += 80.0;
        }
    }
    // The infobox floats right of the first sections; part of it is in view.
    let infobox = n("AXTable").f(1160.0, sy(1100.0), 260.0, 300.0).kids(
        [
            ("Paradigms", "Concurrent, functional, generic"),
            ("First appeared", "2015"),
            ("Stable release", "1.91"),
            ("License", "MIT, Apache 2.0"),
            ("Website", "rust-lang.org"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (k, v))| {
            let y = sy(1100.0) + 60.0 * i as f64;
            n("AXRow").f(1160.0, y, 260.0, 58.0).kids([
                n("AXCell").f(1160.0, y, 100.0, 58.0).kids([text(k, 1164.0, y + 4.0, 92.0, 18.0)]),
                n("AXCell").f(1260.0, y, 160.0, 58.0).kids([text(v, 1264.0, y + 4.0, 152.0, 18.0)]),
            ])
        }),
    );
    let footer = n("AXGroup").sub("AXLandmarkContentInfo").f(0.0, sy(page_y + 40.0), ww, 80.0).kids([
        link("Privacy policy", 280.0, sy(page_y + 60.0), 100.0),
        link("About Wikipedia", 400.0, sy(page_y + 60.0), 120.0),
    ]);
    let main = n("AXGroup")
        .sub("AXLandmarkMain")
        .f(cx, sy(80.0), ww - cx, page_y)
        .kids([nest(group(cx, sy(80.0), cw, page_y).kids(article), 5), infobox]);
    let page_h = page_y + 140.0;
    let web = n("AXWebArea")
        .t(title)
        .f(0.0, top, ww, view_h)
        .kids([nest(group(0.0, sy(0.0), ww, page_h).kids([banner, toc, main, footer]), 3)]);
    let content = group(0.0, top, ww, view_h).kids([group(0.0, top, ww, view_h).kids([n("AXScrollArea")
        .f(0.0, top, ww, view_h)
        .kids([web, n("AXScrollBar").v("0.31").f(ww - 15.0, top, 15.0, view_h)])])]);
    let win = n("AXWindow")
        .t(&format!("{title} - Google Chrome"))
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids([group(wx, wy, ww, 84.0).kids([tabs, toolbar]), content])
        .kids(traffic_lights(12.0, wy + 14.0));
    let tree = app_tree(
        pid,
        "Google Chrome",
        "chrome",
        vec![menu_bar_with_menus(&standard_menus("Chrome"), None), win],
    );
    scenario(
        "browser",
        pid,
        "Google Chrome",
        "com.google.Chrome",
        tree,
        &format!("{title} - Google Chrome"),
        Rect::new(wx, wy, ww, wh),
    )
}

/// A native table with `rows` rows (all of them in the tree, as AppKit reports them), scrolled
/// to 40%: about 35 rows are in view, one of them selected, with further selected rows above
/// and below. Also carries the table's column objects and sort-header buttons.
pub fn table(rows: usize) -> Scenario {
    let pid = 3102;
    let (wx, wy, ww, wh) = (120.0, 60.0, 1000.0, 760.0);
    let row_h = 20.0;
    let list_top = wy + 100.0;
    let first_visible = rows * 2 / 5;
    let columns = [("ID", 100.0), ("Customer", 380.0), ("Status", 200.0), ("Updated", 300.0)];
    let status = ["Paid", "Pending", "Overdue", "Refunded"];
    let selected = [rows / 800, first_visible + 10, rows * 9 / 10];
    let row = |i: usize| {
        let y = list_top + row_h * (i as f64 - first_visible as f64);
        let values = [
            format!("{:05}", i + 1),
            format!("Customer {}", i + 1),
            status[i % 4].to_owned(),
            format!("2026-{:02}-{:02}", 1 + i % 12, 1 + i % 28),
        ];
        let mut x = wx + 10.0;
        let cells: Vec<Element> = columns
            .iter()
            .zip(values)
            .map(|((_, w), v)| {
                let cell = n("AXCell").f(x, y, *w, row_h).kids([text(&v, x + 4.0, y + 2.0, w - 8.0, 16.0)]);
                x += w;
                cell
            })
            .collect();
        let r = n("AXRow").sub("AXTableRow").f(wx + 10.0, y, ww - 20.0, row_h).kids(cells);
        if selected.contains(&i) {
            r.selected()
        } else {
            r
        }
    };
    let mut x = wx + 10.0;
    let headers: Vec<Element> = columns
        .iter()
        .map(|(c, w)| {
            let b = n("AXButton").sub("AXSortButton").t(c).f(x, list_top - 24.0, *w, 24.0).press();
            x += w;
            b
        })
        .collect();
    let table = n("AXTable")
        .d("Invoices")
        .f(wx + 10.0, list_top - row_h * first_visible as f64, ww - 20.0, row_h * rows as f64)
        .focused()
        .kids((0..rows).map(row))
        .kids(columns.iter().map(|(c, w)| n("AXColumn").t(c).f(wx + 10.0, list_top, *w, wh - 130.0)))
        .kids([n("AXGroup").f(wx + 10.0, list_top - 24.0, ww - 20.0, 24.0).kids(headers)]);
    let scroll = n("AXScrollArea").f(wx + 10.0, list_top - 24.0, ww - 20.0, wh - 130.0).kids([
        table,
        n("AXScrollBar")
            .v("0.40")
            .f(wx + ww - 25.0, list_top, 15.0, wh - 130.0)
            .kids([n("AXValueIndicator").f(wx + ww - 25.0, list_top + 200.0, 15.0, 30.0)]),
    ]);
    let toolbar = n("AXToolbar").f(wx, wy + 28.0, ww, 44.0).kids([
        button("New Invoice", wx + 20.0, wy + 36.0, 110.0, 28.0),
        button("Export…", wx + 140.0, wy + 36.0, 90.0, 28.0),
        n("AXTextField").sub("AXSearchField").d("Search").f(wx + ww - 260.0, wy + 36.0, 240.0, 28.0),
    ]);
    let status_bar = text(&format!("{} invoices, 3 selected", rows), wx + 20.0, wy + wh - 24.0, 300.0, 16.0);
    let win = n("AXWindow")
        .t("Invoices")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids(traffic_lights(wx + 12.0, wy + 8.0))
        .kids([toolbar, scroll, status_bar]);
    let tree =
        app_tree(pid, "Ledger", "ledger", vec![menu_bar_with_menus(&standard_menus("Ledger"), None), win]);
    scenario("table", pid, "Ledger", "com.example.Ledger", tree, "Invoices", Rect::new(wx, wy, ww, wh))
}

const SOURCE: &str = "use std::collections::HashMap;\n\n/// Counts words in the given text.\npub fn count_words(text: &str) -> HashMap<&str, usize> {\n    let mut counts = HashMap::new();\n    for word in text.split_whitespace() {\n        *counts.entry(word).or_insert(0) += 1;\n    }\n    counts\n}\n\nfn main() {\n    let text = std::fs::read_to_string(\"input.txt\").expect(\"readable input\");\n    let mut counts: Vec<_> = count_words(&text).into_iter().collect();\n    counts.sort_by(|a, b| b.1.cmp(&a.1));\n    for (word, n) in counts.iter().take(10) {\n        println!(\"{word}: {n}\");\n    }\n}\n";

/// A native code editor: project navigator (an outline with disclosure triangles), a jump bar,
/// one very large focused text area with a line-number ruler, a console, and a row of
/// icon-only buttons with no accessibility labels.
pub fn editor() -> Scenario {
    let pid = 3103;
    let (wx, wy, ww, wh) = (40.0, 40.0, 1360.0, 820.0);
    let top = wy + 52.0;
    let nav_w = 260.0;
    let files = [
        (0, "wordcount", true),
        (1, "src", true),
        (2, "main.rs", false),
        (2, "lib.rs", false),
        (2, "cli.rs", false),
        (1, "tests", false),
        (1, "Cargo.toml", false),
        (1, "README.md", false),
    ];
    let nav_rows = files.iter().enumerate().map(|(i, (level, name, folder))| {
        let y = top + 30.0 + 22.0 * i as f64;
        let x = wx + 8.0 + 16.0 * *level as f64;
        let mut cell = vec![
            n("AXImage").f(x + 16.0, y + 3.0, 16.0, 16.0),
            n("AXTextField").v(name).f(x + 36.0, y + 2.0, 180.0, 18.0),
        ];
        if *folder {
            cell.insert(
                0,
                n("AXDisclosureTriangle").v(if i < 2 { "1" } else { "0" }).f(x, y + 3.0, 14.0, 14.0).press(),
            );
        }
        let row = n("AXRow")
            .sub("AXOutlineRow")
            .f(wx, y, nav_w, 22.0)
            .kids([n("AXCell").f(wx, y, nav_w, 22.0).kids(cell)]);
        if *name == "main.rs" {
            row.selected()
        } else {
            row
        }
    });
    let navigator = group(wx, top, nav_w, wh - 52.0).kids([
        n("AXTextField").sub("AXSearchField").d("Filter").f(wx + 8.0, top + 4.0, nav_w - 16.0, 22.0),
        n("AXScrollArea").f(wx, top + 30.0, nav_w, wh - 82.0).kids([n("AXOutline")
            .d("Project navigator")
            .f(wx, top + 30.0, nav_w, 22.0 * files.len() as f64)
            .kids(nav_rows)]),
    ]);
    let ex = wx + nav_w + 1.0;
    let ew = ww - nav_w - 1.0;
    let source = SOURCE.repeat(12);
    let jump_bar = group(ex, top, ew, 26.0).kids([
        n("AXPopUpButton").v("wordcount").f(ex + 8.0, top + 2.0, 110.0, 22.0).press(),
        n("AXPopUpButton").v("main.rs").f(ex + 122.0, top + 2.0, 90.0, 22.0).press(),
        n("AXPopUpButton").v("count_words(text:)").f(ex + 216.0, top + 2.0, 170.0, 22.0).press(),
    ]);
    let editor_h = wh - 52.0 - 26.0 - 180.0;
    let code = n("AXScrollArea").f(ex, top + 26.0, ew, editor_h).kids([
        n("AXTextArea")
            .d("Source Editor")
            .v(&source)
            .f(ex + 44.0, top + 26.0, ew - 150.0, 17.0 * 228.0)
            .focused(),
        n("AXRuler").f(ex, top + 26.0, 44.0, editor_h).kids((0..30).map(|i| {
            n("AXRulerMarker").v(&(i + 1).to_string()).f(ex, top + 26.0 + 17.0 * i as f64, 44.0, 17.0)
        })),
        // The minimap: a drawn overview with nothing behind it.
        group(ex + ew - 106.0, top + 26.0, 90.0, editor_h),
        n("AXScrollBar").v("0.08").f(ex + ew - 15.0, top + 26.0, 15.0, editor_h),
    ]);
    let cy = top + 26.0 + editor_h;
    let console = n("AXSplitGroup").f(ex, cy, ew, 180.0).kids([
        group(ex, cy, ew, 28.0).kids([
            // Icon-only buttons: no title, no description.
            n("AXButton").f(ex + 8.0, cy + 4.0, 22.0, 20.0).press(),
            n("AXButton").f(ex + 34.0, cy + 4.0, 22.0, 20.0).press(),
            n("AXButton").f(ex + 60.0, cy + 4.0, 22.0, 20.0).press(),
            n("AXButton").f(ex + 86.0, cy + 4.0, 22.0, 20.0).press(),
            text("wordcount", ex + 130.0, cy + 6.0, 100.0, 16.0),
        ]),
        n("AXScrollArea").f(ex, cy + 28.0, ew, 152.0).kids([n("AXTextArea")
            .d("Console")
            .v("   Compiling wordcount v0.1.0\n    Finished dev [unoptimized + debuginfo] target(s) in 0.61s\n     Running `target/debug/wordcount`\nthe: 412\nof: 207\nand: 198\n")
            .f(ex, cy + 28.0, ew, 152.0)]),
    ]);
    let toolbar = n("AXToolbar").f(wx, wy, ww, 52.0).kids([
        n("AXButton").d("Run").f(wx + 90.0, wy + 12.0, 28.0, 28.0).press(),
        n("AXButton").d("Stop").f(wx + 122.0, wy + 12.0, 28.0, 28.0).press().disabled(),
        n("AXPopUpButton").d("Scheme").v("wordcount › My Mac").f(wx + 170.0, wy + 12.0, 220.0, 28.0).press(),
        text("Build Succeeded", wx + 600.0, wy + 18.0, 140.0, 16.0),
        n("AXButton").t("2").d("2 warnings").f(wx + 760.0, wy + 14.0, 40.0, 24.0).press(),
    ]);
    let status = text("Line 6, Column 9", ex + ew - 140.0, wy + wh - 20.0, 130.0, 14.0);
    let split = n("AXSplitGroup").f(wx, top, ww, wh - 52.0).kids([
        navigator,
        n("AXSplitter").f(wx + nav_w, top, 1.0, wh - 52.0),
        group(ex, top, ew, wh - 52.0).kids([
            jump_bar,
            code,
            n("AXSplitter").f(ex, cy - 1.0, ew, 1.0),
            console,
            status,
        ]),
    ]);
    let win = n("AXWindow")
        .t("wordcount — main.rs")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids(traffic_lights(wx + 12.0, wy + 18.0))
        .kids([toolbar, split]);
    let tree =
        app_tree(pid, "Xcode", "xcode", vec![menu_bar_with_menus(&standard_menus("Xcode"), None), win]);
    scenario(
        "editor",
        pid,
        "Xcode",
        "com.apple.dt.Xcode",
        tree,
        "wordcount — main.rs",
        Rect::new(wx, wy, ww, wh),
    )
}

/// An Electron chat client with a *good* Chromium tree (compare [`electron`](super::electron),
/// whose tree is poor): landmarks, a channel tree with a selected row, a message list scrolled
/// to the bottom whose messages are groups of inline runs, reaction buttons, a hover toolbar
/// collapsed to zero size, and a content-editable composer.
pub fn chat() -> Scenario {
    let pid = 3104;
    let (wx, wy, ww, wh) = (60.0, 40.0, 1240.0, 800.0);
    let title = "general (Channel) - Acme - Slack";
    let side_w = 260.0;
    let channels = ["announcements", "general", "engineering", "design", "random", "support", "incidents"];
    let channel_rows = channels.iter().enumerate().map(|(i, c)| {
        let y = wy + 120.0 + 28.0 * i as f64;
        let mut row = n("AXRow").sub("AXOutlineRow").f(wx, y, side_w, 28.0).press().kids([
            text("#", wx + 16.0, y + 5.0, 12.0, 18.0).press(),
            text(c, wx + 32.0, y + 5.0, 160.0, 18.0).press(),
        ]);
        if *c == "engineering" {
            // An unread badge.
            row = row.kids([text("3", wx + side_w - 30.0, y + 5.0, 14.0, 18.0).press()]);
        }
        if *c == "general" {
            row.selected()
        } else {
            row
        }
    });
    let sidebar = n("AXGroup")
        .sub("AXLandmarkNavigation")
        .d("Channels and direct messages")
        .f(wx, wy + 40.0, side_w, wh - 40.0)
        .kids([
            n("AXButton").t("Acme").f(wx + 12.0, wy + 50.0, 180.0, 30.0).press(),
            n("AXButton").d("New message").f(wx + 216.0, wy + 52.0, 28.0, 28.0).press(),
            n("AXOutline")
                .d("Channels")
                .f(wx, wy + 120.0, side_w, 28.0 * channels.len() as f64)
                .kids(channel_rows),
        ]);
    let mx = wx + side_w;
    let mw = ww - side_w;
    let list_top = wy + 90.0;
    let list_h = wh - 90.0 - 120.0;
    let people = ["Riley", "Sam", "Taylor", "Alex", "Jordan"];
    let total = 40;
    // The list is scrolled to the bottom: the last message ends at the bottom edge.
    let message = |i: usize| {
        let y = list_top + list_h - 64.0 * (total - i) as f64;
        let who = people[i % people.len()];
        let mut kids = vec![
            n("AXButton").t(who).f(mx + 60.0, y + 4.0, 60.0, 18.0).press(),
            n("AXLink").f(mx + 126.0, y + 4.0, 60.0, 18.0).press().kids([text(
                &format!("10:{:02} AM", i),
                mx + 126.0,
                y + 4.0,
                60.0,
                18.0,
            )]),
            text(&format!("Deploy {i} went out; thanks"), mx + 60.0, y + 26.0, 190.0, 18.0),
            n("AXLink").f(mx + 252.0, y + 26.0, 44.0, 18.0).press().kids([text(
                "@sam",
                mx + 252.0,
                y + 26.0,
                44.0,
                18.0,
            )]),
            text("for the review.", mx + 300.0, y + 26.0, 110.0, 18.0),
            // The hover toolbar exists but is collapsed until the pointer is over the message.
            group(mx + mw - 200.0, y, 0.0, 0.0).kids([
                n("AXButton").d("Add reaction…").f(mx + mw - 200.0, y, 0.0, 0.0).press(),
                n("AXButton").d("Reply in thread").f(mx + mw - 170.0, y, 0.0, 0.0).press(),
            ]),
        ];
        if i % 7 == 3 {
            kids.push(
                n("AXButton")
                    .t("👍 3")
                    .d("3 reactions, react with thumbs up")
                    .f(mx + 60.0, y + 46.0, 50.0, 16.0)
                    .press(),
            );
        }
        // Each message is a generic, clickable list item.
        n("AXGroup").f(mx, y, mw, 64.0).act(&["AXPress", "AXShowMenu", "AXScrollToVisible"]).kids(kids)
    };
    let messages =
        n("AXList").d("Messages in general").f(mx, list_top, mw, list_h).kids((0..total).map(message));
    let cy = wy + wh - 120.0;
    let composer = group(mx + 16.0, cy, mw - 32.0, 104.0).kids([
        group(mx + 16.0, cy, mw - 32.0, 30.0).kids([
            n("AXButton").d("Bold").f(mx + 24.0, cy + 4.0, 24.0, 22.0).press(),
            n("AXButton").d("Italic").f(mx + 52.0, cy + 4.0, 24.0, 22.0).press(),
            n("AXButton").d("Link").f(mx + 80.0, cy + 4.0, 24.0, 22.0).press(),
        ]),
        n("AXTextArea")
            .d("Message to general")
            .f(mx + 16.0, cy + 30.0, mw - 32.0, 44.0)
            .focused()
            .kids([text("Message #general", mx + 24.0, cy + 40.0, 200.0, 18.0)]),
        n("AXButton").d("Attach").f(mx + 24.0, cy + 78.0, 24.0, 22.0).press(),
        n("AXButton").d("Send now").f(mx + mw - 70.0, cy + 78.0, 40.0, 22.0).press().disabled(),
    ]);
    let main =
        n("AXGroup").sub("AXLandmarkMain").d("Channel general").f(mx, wy + 40.0, mw, wh - 40.0).kids([
            group(mx, wy + 40.0, mw, 50.0).kids([
                n("AXButton").t("# general").f(mx + 16.0, wy + 50.0, 120.0, 30.0).press(),
                n("AXButton").d("Start huddle").f(mx + mw - 140.0, wy + 50.0, 30.0, 30.0).press(),
                n("AXButton")
                    .t("42")
                    .d("View all 42 members")
                    .f(mx + mw - 100.0, wy + 50.0, 50.0, 30.0)
                    .press(),
            ]),
            nest(messages, 2),
            composer,
        ]);
    let search = n("AXGroup")
        .sub("AXLandmarkBanner")
        .f(wx, wy, ww, 40.0)
        .kids([n("AXButton").t("Search Acme").f(wx + 400.0, wy + 6.0, 440.0, 28.0).press()]);
    let web = n("AXWebArea")
        .t(title)
        .f(wx, wy, ww, wh)
        .kids([nest(group(wx, wy, ww, wh).kids([search, sidebar, main]), 4)]);
    let win = n("AXWindow")
        .t(title)
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids([nest(web, 3)])
        .kids(traffic_lights(wx + 12.0, wy + 14.0));
    let tree =
        app_tree(pid, "Slack", "slack", vec![menu_bar_with_menus(&standard_menus("Slack"), None), win]);
    scenario("chat", pid, "Slack", "com.tinyspeck.slackmacgap", tree, title, Rect::new(wx, wy, ww, wh))
}

/// System Settings › Network › Wi-Fi details: a split view inside a split view (pane list,
/// service list, detail form), a native tab view, a locked pane with disabled controls, level
/// and progress indicators, a stepper and a slider.
pub fn network_settings() -> Scenario {
    let pid = 3105;
    let (wx, wy, ww, wh) = (160.0, 90.0, 980.0, 660.0);
    let panes = ["Wi-Fi", "Bluetooth", "Network", "VPN", "Notifications", "Sound", "Focus", "General"];
    let pane_rows = panes.iter().enumerate().map(|(i, p)| {
        let y = wy + 60.0 + 30.0 * i as f64;
        let row = n("AXRow").sub("AXOutlineRow").f(wx, y, 220.0, 30.0).kids([n("AXCell")
            .f(wx, y, 220.0, 30.0)
            .kids([
                n("AXImage").f(wx + 10.0, y + 5.0, 20.0, 20.0),
                text(p, wx + 36.0, y + 7.0, 160.0, 16.0),
            ])]);
        if *p == "Network" {
            row.selected()
        } else {
            row
        }
    });
    let outer_left = group(wx, wy, 220.0, wh).kids([n("AXScrollArea")
        .f(wx, wy + 60.0, 220.0, wh - 60.0)
        .kids([n("AXOutline").f(wx, wy + 60.0, 220.0, 30.0 * panes.len() as f64).kids(pane_rows)])]);
    let sx = wx + 221.0;
    let services =
        [("Wi-Fi", "Connected"), ("Ethernet", "Not connected"), ("Thunderbolt Bridge", "Not connected")];
    let service_rows = services.iter().enumerate().map(|(i, (name, state))| {
        let y = wy + 60.0 + 44.0 * i as f64;
        let row = n("AXRow").sub("AXTableRow").f(sx, y, 240.0, 44.0).kids([n("AXCell")
            .f(sx, y, 240.0, 44.0)
            .kids([
                text(name, sx + 40.0, y + 6.0, 180.0, 16.0),
                text(state, sx + 40.0, y + 24.0, 180.0, 14.0),
            ])]);
        if i == 0 {
            row.selected()
        } else {
            row
        }
    });
    let inner_left = n("AXScrollArea").f(sx, wy + 60.0, 240.0, wh - 60.0).kids([n("AXTable")
        .d("Services")
        .f(sx, wy + 60.0, 240.0, 44.0 * services.len() as f64)
        .kids(service_rows)
        .kids([n("AXColumn").f(sx, wy + 60.0, 240.0, 132.0)])]);
    let dx = sx + 241.0;
    let dw = ww - 221.0 - 241.0;
    let field_y = |i: usize| wy + 150.0 + 36.0 * i as f64;
    let labelled = |label: &str, control: Element, i: usize| {
        group(dx + 10.0, field_y(i), dw - 20.0, 30.0)
            .kids([text(label, dx + 20.0, field_y(i) + 6.0, 140.0, 16.0), control])
    };
    let tab = |label: &str, i: usize| {
        n("AXRadioButton")
            .t(label)
            .v(if i == 0 { "1" } else { "0" })
            .f(dx + 20.0 + 90.0 * i as f64, wy + 100.0, 88.0, 24.0)
            .press()
    };
    let form = n("AXTabGroup").f(dx, wy + 96.0, dw, wh - 180.0).kids([
        tab("TCP/IP", 0),
        tab("DNS", 1),
        tab("Proxies", 2),
        tab("Hardware", 3),
        labelled(
            "Configure IPv4:",
            n("AXPopUpButton").v("Using DHCP").f(dx + 170.0, field_y(0), 200.0, 26.0).press().disabled(),
            0,
        ),
        labelled(
            "IP address:",
            n("AXTextField").v("192.168.1.24").f(dx + 170.0, field_y(1), 200.0, 24.0).disabled(),
            1,
        ),
        labelled(
            "Router:",
            n("AXTextField").v("192.168.1.1").f(dx + 170.0, field_y(2), 200.0, 24.0).disabled(),
            2,
        ),
        labelled(
            "MTU:",
            group(dx + 170.0, field_y(3), 120.0, 24.0).kids([
                n("AXTextField").v("1500").f(dx + 170.0, field_y(3), 90.0, 24.0).disabled(),
                n("AXIncrementor")
                    .f(dx + 262.0, field_y(3), 16.0, 24.0)
                    .act(&["AXIncrement", "AXDecrement"])
                    .disabled(),
            ]),
            3,
        ),
        labelled("Signal strength:", n("AXLevelIndicator").v("3").f(dx + 170.0, field_y(4), 120.0, 18.0), 4),
        labelled(
            "Transmit power:",
            n("AXSlider")
                .v("0.75")
                .f(dx + 170.0, field_y(5), 200.0, 22.0)
                .act(&["AXIncrement", "AXDecrement"])
                .disabled(),
            5,
        ),
        n("AXCheckBox")
            .t("Limit IP address tracking")
            .v("1")
            .f(dx + 20.0, field_y(6), 260.0, 22.0)
            .press()
            .disabled(),
        group(dx + 20.0, field_y(7), 300.0, 22.0).kids([
            n("AXBusyIndicator").f(dx + 20.0, field_y(7), 18.0, 18.0),
            n("AXProgressIndicator").d("Renewing DHCP lease").v("0.4").f(
                dx + 44.0,
                field_y(7) + 4.0,
                120.0,
                10.0,
            ),
            text("Renewing DHCP lease…", dx + 172.0, field_y(7), 150.0, 16.0),
        ]),
    ]);
    let detail = group(dx, wy, dw, wh).kids([
        n("AXHeading").f(dx + 20.0, wy + 60.0, 200.0, 24.0).kids([text(
            "Wi-Fi",
            dx + 20.0,
            wy + 60.0,
            100.0,
            24.0,
        )]),
        form,
        n("AXButton")
            .d("Click the lock to make changes")
            .ident("lock")
            .f(dx + 20.0, wy + wh - 60.0, 30.0, 30.0)
            .press(),
        text("Click the lock to make changes.", dx + 56.0, wy + wh - 52.0, 240.0, 16.0),
        button("Revert", dx + dw - 190.0, wy + wh - 58.0, 80.0, 26.0).disabled(),
        button("Apply", dx + dw - 100.0, wy + wh - 58.0, 80.0, 26.0).disabled(),
    ]);
    let inner = n("AXSplitGroup").f(sx, wy, ww - 221.0, wh).kids([
        inner_left,
        n("AXSplitter").f(dx - 1.0, wy, 1.0, wh),
        detail,
    ]);
    let outer = n("AXSplitGroup").f(wx, wy, ww, wh).kids([
        outer_left,
        n("AXSplitter").f(sx - 1.0, wy, 1.0, wh),
        group(sx, wy, ww - 221.0, wh).kids([inner]),
    ]);
    let win = n("AXWindow")
        .t("Network")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids(traffic_lights(wx + 12.0, wy + 18.0))
        .kids([outer]);
    let tree = app_tree(
        pid,
        "System Settings",
        "netset",
        vec![menu_bar_with_menus(&standard_menus("System Settings"), None), win],
    );
    scenario(
        "network",
        pid,
        "System Settings",
        "com.apple.systempreferences",
        tree,
        "Network",
        Rect::new(wx, wy, ww, wh),
    )
}

fn document_window(title: &str, wx: f64, wy: f64, ww: f64, wh: f64) -> Element {
    n("AXWindow")
        .t(title)
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids(traffic_lights(wx + 12.0, wy + 8.0))
        .kids([
            n("AXToolbar").f(wx, wy + 28.0, ww, 36.0).kids([
                n("AXPopUpButton")
                    .d("Font family")
                    .v("Helvetica")
                    .f(wx + 12.0, wy + 34.0, 140.0, 24.0)
                    .press(),
                n("AXComboBox").d("Font size").v("12").f(wx + 160.0, wy + 34.0, 60.0, 24.0),
                n("AXCheckBox").d("Bold").v("0").f(wx + 232.0, wy + 34.0, 28.0, 24.0).press(),
                n("AXCheckBox").d("Italic").v("1").f(wx + 262.0, wy + 34.0, 28.0, 24.0).press(),
            ]),
            n("AXScrollArea").f(wx, wy + 64.0, ww, wh - 64.0).kids([n("AXTextArea")
                .v("Meeting notes\n\nAttendees: Riley, Sam, Taylor.\nDecisions: ship on Friday.")
                .f(wx + 20.0, wy + 70.0, ww - 40.0, wh - 80.0)]),
        ])
}

/// TextEdit with the File menu open: the open menu has geometry, separators, a disabled item
/// and an item with a (closed) submenu; every other menu is in the tree too, closed.
pub fn menu_open() -> Scenario {
    let pid = 3106;
    let (wx, wy, ww, wh) = (240.0, 120.0, 720.0, 520.0);
    let win = document_window("Untitled", wx, wy, ww, wh);
    let tree = app_tree(
        pid,
        "TextEdit",
        "textedit",
        vec![menu_bar_with_menus(&standard_menus("TextEdit"), Some(2)), win],
    );
    scenario("menu", pid, "TextEdit", "com.apple.TextEdit", tree, "Untitled", Rect::new(wx, wy, ww, wh))
}

/// TextEdit with a Save sheet attached to the document window. The window's own controls are
/// still in the tree behind the sheet but do not respond.
pub fn sheet() -> Scenario {
    let pid = 3107;
    let (wx, wy, ww, wh) = (240.0, 120.0, 720.0, 520.0);
    let (sx, sy, sw, sh) = (wx + 110.0, wy + 28.0, 500.0, 230.0);
    let row = |i: usize| sy + 20.0 + 34.0 * i as f64;
    let sheet = n("AXSheet").f(sx, sy, sw, sh).kids([
        text("Save As:", sx + 40.0, row(0) + 4.0, 80.0, 16.0),
        n("AXTextField").v("Untitled").f(sx + 130.0, row(0), 300.0, 22.0).focused(),
        text("Tags:", sx + 40.0, row(1) + 4.0, 80.0, 16.0),
        n("AXTextField").f(sx + 130.0, row(1), 300.0, 22.0),
        text("Where:", sx + 40.0, row(2) + 4.0, 80.0, 16.0),
        n("AXPopUpButton").v("Documents").f(sx + 130.0, row(2), 260.0, 22.0).press(),
        n("AXButton")
            .sub("AXDisclosureTriangle")
            .d("show more options")
            .f(sx + 400.0, row(2), 24.0, 22.0)
            .press(),
        text("File Format:", sx + 40.0, row(3) + 4.0, 80.0, 16.0),
        n("AXPopUpButton").v("Rich Text Document").f(sx + 130.0, row(3), 260.0, 22.0).press(),
        n("AXCheckBox")
            .t("If no extension is provided, use \".rtf\"")
            .v("1")
            .f(sx + 130.0, row(4), 300.0, 18.0)
            .press(),
        button("Cancel", sx + sw - 190.0, sy + sh - 40.0, 80.0, 24.0),
        button("Save", sx + sw - 100.0, sy + sh - 40.0, 80.0, 24.0),
    ]);
    let win = document_window("Untitled", wx, wy, ww, wh).kids([sheet]);
    let tree = app_tree(
        pid,
        "TextEdit",
        "textedit",
        vec![menu_bar_with_menus(&standard_menus("TextEdit"), None), win],
    );
    scenario("sheet", pid, "TextEdit", "com.apple.TextEdit", tree, "Untitled", Rect::new(wx, wy, ww, wh))
}

/// The system authentication dialog: no menu bar, a dialog-subrole window, a user name field
/// and a focused secure field whose value is bullets.
pub fn secure_dialog() -> Scenario {
    let pid = 3108;
    let (wx, wy, ww, wh) = (490.0, 280.0, 460.0, 250.0);
    let win = n("AXWindow").sub("AXDialog").f(wx, wy, ww, wh).kids([
        n("AXImage").d("Lock").f(wx + 24.0, wy + 24.0, 64.0, 64.0),
        text(
            "System Settings is trying to unlock Privacy & Security settings.",
            wx + 108.0,
            wy + 24.0,
            330.0,
            34.0,
        ),
        text("Enter your password to allow this.", wx + 108.0, wy + 64.0, 330.0, 16.0),
        text("User Name:", wx + 108.0, wy + 104.0, 80.0, 16.0),
        n("AXTextField").v("sam").f(wx + 196.0, wy + 100.0, 240.0, 22.0),
        text("Password:", wx + 108.0, wy + 136.0, 80.0, 16.0),
        n("AXSecureTextField").v("••••••••").f(wx + 196.0, wy + 132.0, 240.0, 22.0).focused(),
        button("Cancel", wx + ww - 196.0, wy + wh - 44.0, 84.0, 24.0),
        button("Unlock", wx + ww - 104.0, wy + wh - 44.0, 84.0, 24.0),
    ]);
    let tree = app_tree(pid, "SecurityAgent", "auth", vec![win]);
    scenario("secure", pid, "SecurityAgent", "com.apple.SecurityAgent", tree, "", Rect::new(wx, wy, ww, wh))
}

/// A drawing app: almost everything is one unlabelled canvas. A strip of icon-only tool buttons
/// with no labels, a small labelled inspector, and OCR for the text drawn on the canvas.
pub fn canvas() -> Scenario {
    let pid = 3109;
    let (wx, wy, ww, wh) = (80.0, 50.0, 1280.0, 780.0);
    let tools = (0..9).map(|i| n("AXButton").f(wx + 12.0, wy + 70.0 + 40.0 * i as f64, 32.0, 32.0).press());
    let ix = wx + ww - 240.0;
    let field = |label: &str, value: &str, i: usize| {
        let y = wy + 110.0 + 32.0 * i as f64;
        group(ix, y, 240.0, 28.0).kids([
            text(label, ix + 12.0, y + 6.0, 60.0, 16.0),
            n("AXTextField").v(value).f(ix + 80.0, y + 2.0, 140.0, 22.0),
        ])
    };
    let inspector = group(ix, wy + 60.0, 240.0, wh - 60.0).kids([
        text("Inspector", ix + 12.0, wy + 72.0, 100.0, 18.0),
        field("X", "320", 0),
        field("Y", "180", 1),
        field("Width", "640", 2),
        field("Height", "360", 3),
        group(ix, wy + 250.0, 240.0, 28.0).kids([
            text("Opacity", ix + 12.0, wy + 256.0, 60.0, 16.0),
            n("AXSlider").v("0.8").f(ix + 80.0, wy + 252.0, 140.0, 22.0).act(&["AXIncrement", "AXDecrement"]),
        ]),
        group(ix, wy + 284.0, 240.0, 28.0).kids([
            text("Fill", ix + 12.0, wy + 290.0, 60.0, 16.0),
            n("AXColorWell").v("rgb 0.2 0.4 1.0").f(ix + 80.0, wy + 286.0, 44.0, 22.0).press(),
        ]),
    ]);
    let (cx, cy, cw, ch) = (wx + 56.0, wy + 60.0, ww - 56.0 - 240.0, wh - 60.0);
    let win = n("AXWindow")
        .t("Homepage mockup")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids(traffic_lights(wx + 12.0, wy + 18.0))
        .kids([
            n("AXToolbar").f(wx, wy, ww, 52.0).kids([
                button("Share", wx + ww - 180.0, wy + 12.0, 70.0, 28.0),
                n("AXPopUpButton").d("Zoom").v("100%").f(wx + ww - 100.0, wy + 12.0, 80.0, 28.0).press(),
            ]),
            group(wx, wy + 60.0, 56.0, wh - 60.0).kids(tools),
            // The canvas: a layout area with no children and nothing to say.
            n("AXLayoutArea").f(cx, cy, cw, ch),
            inspector,
        ]);
    let tree = app_tree(
        pid,
        "Sketchpad",
        "sketch",
        vec![menu_bar_with_menus(&standard_menus("Sketchpad"), None), win],
    );
    let mut s = scenario(
        "canvas",
        pid,
        "Sketchpad",
        "com.example.Sketchpad",
        tree,
        "Homepage mockup",
        Rect::new(wx, wy, ww, wh),
    );
    s.ocr = vec![
        ocr("Acme Analytics", cx + 60.0, cy + 60.0, 220.0, 28.0, 0.98),
        ocr("Pricing", cx + 520.0, cy + 66.0, 70.0, 18.0, 0.97),
        ocr("Docs", cx + 610.0, cy + 66.0, 50.0, 18.0, 0.96),
        ocr("Sign up", cx + 690.0, cy + 62.0, 90.0, 26.0, 0.97),
        ocr("Understand your users in minutes", cx + 60.0, cy + 200.0, 520.0, 40.0, 0.99),
        ocr("Start free trial", cx + 60.0, cy + 280.0, 160.0, 30.0, 0.98),
        ocr("No credit card required", cx + 240.0, cy + 286.0, 200.0, 18.0, 0.95),
    ];
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_are_well_formed() {
        for s in all() {
            let count = s.tree.root.count();
            assert!(count >= 10, "{} has only {count} nodes", s.name);
            let ids: std::collections::HashSet<_> =
                s.tree.root.iter().filter_map(|(e, _)| e.id.clone()).collect();
            assert_eq!(ids.len(), count, "{}: ids must be unique", s.name);
            assert!(s.apps.iter().any(|a| a.active && a.pid == s.tree.pid));
        }
        assert!(table(10_000).tree.root.count() > 90_000);
        // The browser page really is deep.
        let depth = browser().tree.root.iter().map(|(_, d)| d).max().unwrap();
        assert!(depth >= 18, "{depth}");
    }
}
