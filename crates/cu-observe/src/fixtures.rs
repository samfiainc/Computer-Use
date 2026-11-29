//! Realistic hand-built accessibility trees for tests, benchmarks and downstream demos.
//!
//! Each [`Scenario`] models what a macOS backend returns for a real app — including the noise:
//! layout wrappers, scroll bars, columns, rows scrolled out of view, zero-size groups, icon-only
//! buttons with no label, and (for the Electron-style app) a tree so poor that OCR has to fill
//! in. Every element has an id, as a real backend would mint.
//!
//! [`shapes`] adds one scenario per hard case for pruning (deep web pages, a 10,000-row table,
//! open menus, sheets, secure fields, canvases). [`synthetic`] generates trees of arbitrary
//! size for benchmarks.

pub mod shapes;

use cu_core::mock::MockComputer;
use cu_core::{AppInfo, Element, ElementId, Pid, Rect, TextRegion, Tree, WindowId, WindowInfo};

/// A complete fake machine state: one frontmost app's tree, window list, OCR output.
#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: &'static str,
    pub display: Rect,
    pub tree: Tree,
    pub apps: Vec<AppInfo>,
    pub windows: Vec<WindowInfo>,
    pub ocr: Vec<TextRegion>,
}

impl Scenario {
    /// Load this scenario into a mock computer.
    pub fn install(&self, mock: &MockComputer) {
        mock.set_tree(self.tree.clone());
        mock.set_apps(self.apps.clone());
        mock.set_windows(self.windows.clone());
        mock.set_text(self.ocr.clone());
    }

    /// Observation options for this scenario: `profile`'s defaults with the viewport set to the
    /// scenario's display. [`MockComputer`] always reports a 1280×800 display, which would clip
    /// the right and bottom edges of these 1440×900 layouts.
    pub fn options(&self, profile: crate::Profile) -> crate::ObserveOptions {
        let mut options = crate::ObserveOptions::profile(profile);
        options.prune.viewport = Some(self.display);
        options
    }

    /// A mock computer already loaded with this scenario.
    pub fn mock(&self) -> MockComputer {
        let mock = MockComputer::new();
        self.install(&mock);
        mock
    }
}

/// All hand-built scenarios.
pub fn all() -> Vec<Scenario> {
    vec![finder(), safari(), settings(), electron()]
}

/// Chainable setters for terse fixture code.
trait B: Sized {
    fn t(self, s: &str) -> Self;
    fn v(self, s: &str) -> Self;
    fn d(self, s: &str) -> Self;
    fn sub(self, s: &str) -> Self;
    fn ident(self, s: &str) -> Self;
    fn f(self, x: f64, y: f64, w: f64, h: f64) -> Self;
    fn act(self, a: &[&str]) -> Self;
    fn kids(self, k: impl IntoIterator<Item = Element>) -> Self;
    fn focused(self) -> Self;
    fn selected(self) -> Self;
    fn disabled(self) -> Self;
    fn press(self) -> Self {
        self.act(&["AXPress", "AXShowMenu"])
    }
}

impl B for Element {
    fn t(mut self, s: &str) -> Self {
        self.title = Some(s.into());
        self
    }
    fn v(mut self, s: &str) -> Self {
        self.value = Some(s.into());
        self
    }
    fn d(mut self, s: &str) -> Self {
        self.description = Some(s.into());
        self
    }
    fn sub(mut self, s: &str) -> Self {
        self.subrole = Some(s.into());
        self
    }
    fn ident(mut self, s: &str) -> Self {
        self.identifier = Some(s.into());
        self
    }
    fn f(mut self, x: f64, y: f64, w: f64, h: f64) -> Self {
        self.frame = Some(Rect::new(x, y, w, h));
        self
    }
    fn act(mut self, a: &[&str]) -> Self {
        self.actions = a.iter().map(|s| s.to_string()).collect();
        self
    }
    fn kids(mut self, k: impl IntoIterator<Item = Element>) -> Self {
        self.children.extend(k);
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
    fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }
}

fn n(role: &str) -> Element {
    Element::new(role)
}

fn text(s: &str, x: f64, y: f64, w: f64, h: f64) -> Element {
    n("AXStaticText").v(s).f(x, y, w, h)
}

fn button(label: &str, x: f64, y: f64, w: f64, h: f64) -> Element {
    n("AXButton").t(label).f(x, y, w, h).press()
}

fn icon_button(desc: &str, x: f64, y: f64, w: f64, h: f64) -> Element {
    n("AXButton").d(desc).f(x, y, w, h).press().kids([n("AXImage").f(x + 4.0, y + 4.0, w - 8.0, h - 8.0)])
}

fn group(x: f64, y: f64, w: f64, h: f64) -> Element {
    n("AXGroup").f(x, y, w, h)
}

fn scroll_bar(x: f64, y: f64, h: f64) -> Element {
    n("AXScrollBar").f(x, y, 15.0, h).kids([n("AXValueIndicator").f(x, y, 15.0, h / 3.0)])
}

/// Give every element a backend-style id.
fn number(e: &mut Element, prefix: &str, next: &mut u32) {
    e.id = Some(ElementId::new(format!("{prefix}:{next}")));
    *next += 1;
    for c in &mut e.children {
        number(c, prefix, next);
    }
}

fn app_tree(pid: Pid, name: &str, prefix: &str, children: Vec<Element>) -> Tree {
    let mut root = n("AXApplication").t(name).kids(children);
    let mut next = 1;
    number(&mut root, prefix, &mut next);
    Tree { pid, app_name: name.into(), root, truncated: false }
}

fn app(pid: Pid, name: &str, bundle: &str, active: bool) -> AppInfo {
    AppInfo {
        pid,
        name: name.into(),
        bundle_id: Some(bundle.into()),
        path: Some(format!("/Applications/{name}.app")),
        active,
        hidden: false,
    }
}

fn window(id: u32, pid: Pid, app: &str, title: &str, bounds: Rect) -> WindowInfo {
    WindowInfo {
        id: WindowId(id),
        pid,
        app_name: app.into(),
        title: title.into(),
        bounds,
        layer: 0,
        on_screen: true,
    }
}

fn ocr(s: &str, x: f64, y: f64, w: f64, h: f64, confidence: f32) -> TextRegion {
    TextRegion { text: s.into(), bounds: Rect::new(x, y, w, h), confidence }
}

/// A byte index of a space near the middle of `s`, to split it into two text runs.
fn split_at_space(s: &str) -> usize {
    s[..s.len() / 2].rfind(' ').unwrap_or(0)
}

const DISPLAY: Rect = Rect::new(0.0, 0.0, 1440.0, 900.0);

fn menu_bar(items: &[&str]) -> Element {
    let mut x = 10.0;
    let kids: Vec<Element> = items
        .iter()
        .map(|t| {
            let w = 14.0 + 8.0 * t.len() as f64;
            let e = n("AXMenuBarItem").t(t).f(x, 0.0, w, 24.0).act(&["AXPress", "AXCancel"]);
            x += w;
            e
        })
        .collect();
    n("AXMenuBar").f(0.0, 0.0, 1440.0, 24.0).kids(kids)
}

fn traffic_lights(x: f64, y: f64) -> Vec<Element> {
    vec![
        n("AXButton").sub("AXCloseButton").d("close button").f(x, y, 14.0, 14.0).press(),
        n("AXButton").sub("AXMinimizeButton").d("minimize button").f(x + 20.0, y, 14.0, 14.0).press(),
        n("AXButton").sub("AXFullScreenButton").d("full screen button").f(x + 40.0, y, 14.0, 14.0).press(),
    ]
}

/// Finder showing ~40 files in list view, a sidebar, a toolbar and a status bar.
pub fn finder() -> Scenario {
    let (wx, wy, ww, wh) = (100.0, 80.0, 1000.0, 640.0);
    let sidebar_items = [
        "Favorites",
        "AirDrop",
        "Recents",
        "Applications",
        "Desktop",
        "Documents",
        "Downloads",
        "iCloud",
        "iCloud Drive",
        "Shared",
        "Locations",
        "Macintosh HD",
        "Network",
        "Tags",
        "Red",
        "Orange",
        "Yellow",
        "Green",
        "Blue",
        "Purple",
        "Gray",
        "Work",
        "Home",
        "Important",
        "All Tags…",
    ];
    let sidebar_rows: Vec<Element> = sidebar_items
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let y = 140.0 + 28.0 * i as f64;
            let header = matches!(*name, "Favorites" | "iCloud" | "Locations" | "Tags");
            let cell = n("AXCell").f(wx, y, 200.0, 28.0).kids(if header {
                vec![text(name, wx + 10.0, y + 6.0, 120.0, 16.0)]
            } else {
                vec![
                    n("AXImage").f(wx + 12.0, y + 6.0, 16.0, 16.0),
                    text(name, wx + 34.0, y + 6.0, 150.0, 16.0),
                ]
            });
            let row = n("AXRow").sub("AXOutlineRow").f(wx, y, 200.0, 28.0).kids([cell]);
            if *name == "Documents" {
                row.selected()
            } else {
                row
            }
        })
        .collect();
    let sidebar = n("AXScrollArea").f(wx, wy + 52.0, 200.0, wh - 52.0).kids([
        n("AXOutline")
            .d("sidebar")
            .f(wx, wy + 52.0, 200.0, 28.0 * sidebar_items.len() as f64 + 20.0)
            .kids(sidebar_rows)
            .kids([n("AXColumn").f(wx, wy + 52.0, 200.0, 700.0)]),
        scroll_bar(wx + 185.0, wy + 52.0, wh - 52.0),
    ]);

    let kinds = ["PDF Document", "Folder", "Markdown", "JPEG image", "Numbers Spreadsheet", "Keynote"];
    let exts = ["pdf", "", "md", "jpg", "numbers", "key"];
    let (cx, list_top) = (wx + 201.0, wy + 52.0);
    let header = group(cx, list_top, ww - 201.0, 24.0).kids([
        button("Name", cx, list_top, 340.0, 24.0).act(&["AXPress"]),
        button("Date Modified", cx + 340.0, list_top, 180.0, 24.0).act(&["AXPress"]),
        button("Size", cx + 520.0, list_top, 80.0, 24.0).act(&["AXPress"]),
        button("Kind", cx + 600.0, list_top, 199.0, 24.0).act(&["AXPress"]),
    ]);
    let file_rows: Vec<Element> = (0..40)
        .map(|i| {
            let y = list_top + 24.0 + 22.0 * i as f64;
            let k = i % kinds.len();
            let name = if exts[k].is_empty() {
                format!("Project {i:02}")
            } else {
                format!("report-{i:02}.{}", exts[k])
            };
            let size =
                if exts[k].is_empty() { "--".to_string() } else { format!("{} KB", 12 + i * 37 % 900) };
            n("AXRow").sub("AXTableRow").f(cx, y, ww - 201.0, 22.0).kids([
                n("AXCell").f(cx, y, 340.0, 22.0).kids([
                    n("AXImage").d(kinds[k]).f(cx + 4.0, y + 3.0, 16.0, 16.0),
                    n("AXTextField").v(&name).f(cx + 24.0, y + 3.0, 300.0, 16.0),
                ]),
                n("AXCell").f(cx + 340.0, y, 180.0, 22.0).kids([text(
                    &format!("Nov {}, 2026 at 9:{:02} AM", 1 + i % 28, i % 60),
                    cx + 344.0,
                    y + 3.0,
                    170.0,
                    16.0,
                )]),
                n("AXCell").f(cx + 520.0, y, 80.0, 22.0).kids([text(&size, cx + 524.0, y + 3.0, 70.0, 16.0)]),
                n("AXCell").f(cx + 600.0, y, 199.0, 22.0).kids([text(
                    kinds[k],
                    cx + 604.0,
                    y + 3.0,
                    190.0,
                    16.0,
                )]),
            ])
        })
        .collect();
    let columns = (0..4).map(|i| n("AXColumn").f(cx + 200.0 * i as f64, list_top, 200.0, 900.0));
    let content = group(cx, list_top, ww - 201.0, wh - 52.0 - 22.0).kids([n("AXScrollArea")
        .f(cx, list_top, ww - 201.0, wh - 52.0 - 22.0)
        .kids([
            n("AXOutline")
                .d("list view")
                .f(cx, list_top, ww - 201.0, 24.0 + 22.0 * 40.0)
                .kids([header])
                .kids(file_rows)
                .kids(columns),
            scroll_bar(wx + ww - 15.0, list_top, wh - 74.0),
        ])]);

    let toolbar = n("AXToolbar").f(wx, wy, ww, 52.0).kids([
        group(wx + 80.0, wy + 12.0, 60.0, 28.0).kids([
            icon_button("Back", wx + 80.0, wy + 12.0, 28.0, 28.0),
            icon_button("Forward", wx + 110.0, wy + 12.0, 28.0, 28.0).disabled(),
        ]),
        text("Documents", wx + 150.0, wy + 18.0, 90.0, 16.0),
        group(wx + 520.0, wy + 12.0, 130.0, 28.0).kids([n("AXRadioGroup")
            .f(wx + 520.0, wy + 12.0, 130.0, 28.0)
            .kids([
                n("AXRadioButton").d("Icons").v("0").f(wx + 520.0, wy + 12.0, 32.0, 28.0).press(),
                n("AXRadioButton").d("List").v("1").f(wx + 552.0, wy + 12.0, 32.0, 28.0).press(),
                n("AXRadioButton").d("Columns").v("0").f(wx + 584.0, wy + 12.0, 32.0, 28.0).press(),
                n("AXRadioButton").d("Gallery").v("0").f(wx + 616.0, wy + 12.0, 32.0, 28.0).press(),
            ])]),
        group(wx + 660.0, wy + 12.0, 40.0, 28.0)
            .kids([n("AXMenuButton").d("Group").f(wx + 660.0, wy + 12.0, 40.0, 28.0).press()]),
        icon_button("Share", wx + 710.0, wy + 12.0, 28.0, 28.0),
        icon_button("Edit Tags", wx + 745.0, wy + 12.0, 28.0, 28.0),
        n("AXMenuButton").d("Action").f(wx + 780.0, wy + 12.0, 40.0, 28.0).press(),
        group(wx + 830.0, wy + 12.0, 160.0, 28.0).kids([n("AXTextField")
            .sub("AXSearchField")
            .d("Search")
            .f(wx + 830.0, wy + 12.0, 160.0, 28.0)
            .act(&["AXConfirm", "AXCancel"])
            .kids([icon_button("search", wx + 834.0, wy + 16.0, 20.0, 20.0)])]),
    ]);
    let status = group(wx, wy + wh - 22.0, ww, 22.0).kids([text(
        "40 items, 512.3 GB available",
        wx + 400.0,
        wy + wh - 19.0,
        200.0,
        16.0,
    )]);
    let win = n("AXWindow")
        .t("Documents")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids([n("AXSplitGroup").f(wx, wy + 52.0, ww, wh - 74.0).kids([
            sidebar,
            n("AXSplitter").f(wx + 200.0, wy + 52.0, 1.0, wh - 74.0),
            content,
        ])])
        .kids([toolbar, status])
        .kids(traffic_lights(wx + 12.0, wy + 18.0))
        .kids([n("AXGroup").f(wx, wy, 0.0, 0.0)]);
    let pid = 501;
    let tree = app_tree(
        pid,
        "Finder",
        "finder",
        vec![menu_bar(&["Apple", "Finder", "File", "Edit", "View", "Go", "Window", "Help"]), win],
    );
    Scenario {
        name: "finder",
        display: DISPLAY,
        tree,
        apps: vec![
            app(pid, "Finder", "com.apple.finder", true),
            app(600, "Safari", "com.apple.Safari", false),
        ],
        windows: vec![
            window(10, pid, "Finder", "Documents", Rect::new(wx, wy, ww, wh)),
            window(20, 600, "Safari", "Rust Programming Language", Rect::new(0.0, 25.0, 1440.0, 875.0)),
        ],
        ocr: vec![
            ocr("Documents", wx + 150.0, wy + 18.0, 90.0, 16.0, 0.98),
            ocr("report-00.pdf", cx + 24.0, list_top + 27.0, 100.0, 16.0, 0.95),
            ocr("Name", cx + 4.0, list_top + 4.0, 40.0, 16.0, 0.97),
        ],
    }
}

/// Safari on a long marketing page: tabs, address bar, nav links, headings, paragraphs split
/// into text runs with inline links, a form, and plenty of content below the fold.
pub fn safari() -> Scenario {
    let (wx, wy, ww, wh) = (0.0, 25.0, 1440.0, 875.0);
    let toolbar = n("AXToolbar").f(wx, wy, ww, 52.0).kids([
        icon_button("Show Sidebar", 80.0, wy + 12.0, 28.0, 28.0),
        icon_button("Go back", 120.0, wy + 12.0, 28.0, 28.0),
        icon_button("Go forward", 150.0, wy + 12.0, 28.0, 28.0).disabled(),
        group(400.0, wy + 10.0, 640.0, 32.0).kids([n("AXTextField")
            .sub("AXSearchField")
            .d("Smart Search Field")
            .ident("WEB_BROWSER_ADDRESS_AND_SEARCH_FIELD")
            .v("rust-lang.org")
            .f(400.0, wy + 10.0, 640.0, 32.0)
            .act(&["AXConfirm"])
            .kids([icon_button("Reload this page", 1010.0, wy + 14.0, 24.0, 24.0)])]),
        icon_button("Share", 1300.0, wy + 12.0, 28.0, 28.0),
        icon_button("New Tab", 1340.0, wy + 12.0, 28.0, 28.0),
        icon_button("Show Tab Overview", 1380.0, wy + 12.0, 28.0, 28.0),
    ]);
    let tabs = n("AXTabGroup").f(wx, wy + 52.0, ww, 30.0).kids([
        n("AXRadioButton")
            .sub("AXTabButton")
            .t("Apple")
            .v("0")
            .f(0.0, wy + 52.0, 720.0, 30.0)
            .press()
            .kids([icon_button("Close Tab", 8.0, wy + 57.0, 20.0, 20.0)]),
        n("AXRadioButton")
            .sub("AXTabButton")
            .t("Rust Programming Language")
            .v("1")
            .f(720.0, wy + 52.0, 720.0, 30.0)
            .press(),
    ]);
    let top = wy + 82.0;
    let link = |label: &str, x: f64, y: f64, w: f64| {
        n("AXLink").f(x, y, w, 20.0).press().kids([group(x, y, w, 20.0).kids([text(label, x, y, w, 20.0)])])
    };
    let nav_labels = ["Install", "Learn", "Playground", "Tools", "Governance", "Community", "Blog"];
    let nav =
        n("AXList").f(700.0, top + 20.0, 700.0, 30.0).kids(nav_labels.iter().enumerate().map(|(i, l)| {
            let x = 700.0 + 100.0 * i as f64;
            group(x, top + 20.0, 90.0, 30.0).kids([link(l, x, top + 25.0, 80.0)])
        }));
    let banner = group(0.0, top, 1440.0, 70.0).kids([
        n("AXLink").f(40.0, top + 10.0, 60.0, 50.0).press().kids([n("AXImage").d("Rust Logo").f(
            40.0,
            top + 10.0,
            50.0,
            50.0,
        )]),
        nav,
    ]);
    let hero = group(0.0, top + 80.0, 1440.0, 300.0).kids([
        n("AXHeading").f(100.0, top + 100.0, 400.0, 80.0).kids([text(
            "Rust",
            100.0,
            top + 100.0,
            200.0,
            80.0,
        )]),
        group(100.0, top + 190.0, 700.0, 40.0).kids([group(100.0, top + 190.0, 700.0, 40.0).kids([text(
            "A language empowering everyone to build reliable and efficient software.",
            100.0,
            top + 190.0,
            700.0,
            40.0,
        )])]),
        link("Get Started", 900.0, top + 150.0, 200.0),
        link("Version 1.98.1", 900.0, top + 200.0, 200.0),
    ]);
    let why = [
        ("Performance", "Rust is blazingly fast and memory-efficient: with no runtime or garbage collector, it can power performance-critical services, run on embedded devices, and easily integrate with other languages."),
        ("Reliability", "Rust’s rich type system and ownership model guarantee memory-safety and thread-safety — enabling you to eliminate many classes of bugs at compile-time."),
        ("Productivity", "Rust has great documentation, a friendly compiler with useful error messages, and top-notch tooling — an integrated package manager and build tool, smart multi-editor support with auto-completion and type inspections, an auto-formatter, and more."),
    ];
    let sections: Vec<Element> = why
        .iter()
        .enumerate()
        .map(|(i, (h, body))| {
            let x = 100.0 + 420.0 * i as f64;
            let y = top + 420.0;
            group(x, y, 400.0, 260.0).kids([
                n("AXHeading").f(x, y, 400.0, 30.0).kids([text(h, x, y, 200.0, 30.0)]),
                group(x, y + 40.0, 400.0, 200.0).kids([
                    text(body.split_at(split_at_space(body)).0, x, y + 40.0, 400.0, 100.0),
                    text(body.split_at(split_at_space(body)).1.trim_start(), x, y + 140.0, 400.0, 100.0),
                ]),
            ])
        })
        .collect();
    let why_heading = n("AXHeading").f(100.0, top + 380.0, 400.0, 30.0).kids([text(
        "Why Rust?",
        100.0,
        top + 380.0,
        200.0,
        30.0,
    )]);
    // A paragraph with an inline link, then a newsletter form that is partially visible.
    let para = group(100.0, top + 700.0, 900.0, 40.0).kids([
        text(
            "Hundreds of companies around the world are using Rust in production. Read the",
            100.0,
            top + 700.0,
            600.0,
            20.0,
        ),
        link("production users", 700.0, top + 700.0, 130.0),
        text("page to learn more.", 830.0, top + 700.0, 150.0, 20.0),
    ]);
    let form = group(100.0, top + 760.0, 900.0, 120.0).kids([
        n("AXHeading").f(100.0, top + 760.0, 400.0, 24.0).kids([text(
            "Get the newsletter",
            100.0,
            top + 760.0,
            300.0,
            24.0,
        )]),
        n("AXTextField").d("Email address").f(100.0, top + 790.0, 300.0, 28.0),
        button("Subscribe", 420.0, top + 790.0, 100.0, 28.0),
    ]);
    let below_fold: Vec<Element> = (0..30)
        .map(|i| {
            let y = top + 900.0 + 60.0 * i as f64;
            group(100.0, y, 1200.0, 50.0).kids([
                n("AXHeading").f(100.0, y, 400.0, 24.0).kids([text(
                    &format!("Section {i}"),
                    100.0,
                    y,
                    300.0,
                    24.0,
                )]),
                text(
                    "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor.",
                    100.0,
                    y + 26.0,
                    900.0,
                    20.0,
                ),
                link("Learn more", 1100.0, y, 100.0),
            ])
        })
        .collect();
    let web = n("AXWebArea")
        .t("Rust Programming Language")
        .f(wx, top, ww, wh - 82.0)
        .kids([banner, hero, why_heading])
        .kids(sections)
        .kids([para, form])
        .kids(below_fold);
    let content = group(wx, top, ww, wh - 82.0).kids([n("AXScrollArea")
        .f(wx, top, ww, wh - 82.0)
        .kids([web, scroll_bar(ww - 15.0, top, wh - 82.0)])]);
    let win = n("AXWindow")
        .t("Rust Programming Language")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids([toolbar, tabs, content])
        .kids(traffic_lights(12.0, wy + 18.0));
    let pid = 600;
    let tree = app_tree(
        pid,
        "Safari",
        "safari",
        vec![
            menu_bar(&["Apple", "Safari", "File", "Edit", "View", "History", "Bookmarks", "Window", "Help"]),
            win,
        ],
    );
    Scenario {
        name: "safari",
        display: DISPLAY,
        tree,
        apps: vec![
            app(pid, "Safari", "com.apple.Safari", true),
            app(501, "Finder", "com.apple.finder", false),
        ],
        windows: vec![
            window(20, pid, "Safari", "Rust Programming Language", Rect::new(wx, wy, ww, wh)),
            window(10, 501, "Finder", "Documents", Rect::new(100.0, 80.0, 1000.0, 640.0)),
        ],
        ocr: vec![
            ocr("Rust", 100.0, top + 100.0, 200.0, 80.0, 0.99),
            ocr("Get Started", 900.0, top + 150.0, 200.0, 20.0, 0.97),
            ocr("Why Rust?", 100.0, top + 380.0, 200.0, 30.0, 0.98),
        ],
    }
}

/// System Settings › Appearance: sidebar of panes, radio groups, pop-ups whose labels are
/// separate text elements to their left, and a switch.
pub fn settings() -> Scenario {
    let (wx, wy, ww, wh) = (200.0, 100.0, 715.0, 600.0);
    let panes = [
        "Wi-Fi",
        "Bluetooth",
        "Network",
        "Battery",
        "General",
        "Accessibility",
        "Appearance",
        "Control Center",
        "Desktop & Dock",
        "Displays",
        "Screen Saver",
        "Siri",
        "Wallpaper",
        "Notifications",
        "Sound",
        "Focus",
        "Screen Time",
        "Lock Screen",
        "Privacy & Security",
        "Touch ID & Password",
        "Users & Groups",
        "Passwords",
        "Internet Accounts",
        "Game Center",
        "Wallet & Apple Pay",
        "Keyboard",
        "Mouse",
        "Printers & Scanners",
    ];
    let rows = panes.iter().enumerate().map(|(i, p)| {
        let y = wy + 90.0 + 28.0 * i as f64;
        let row = n("AXRow").sub("AXOutlineRow").f(wx, y, 215.0, 28.0).kids([n("AXCell")
            .f(wx, y, 215.0, 28.0)
            .kids([
                n("AXImage").f(wx + 10.0, y + 4.0, 20.0, 20.0),
                text(p, wx + 36.0, y + 6.0, 160.0, 16.0),
            ])]);
        if *p == "Appearance" {
            row.selected()
        } else {
            row
        }
    });
    let sidebar = group(wx, wy, 215.0, wh).kids([
        n("AXTextField").sub("AXSearchField").d("Search").f(wx + 10.0, wy + 50.0, 195.0, 26.0).focused(),
        n("AXScrollArea")
            .f(wx, wy + 84.0, 215.0, wh - 84.0)
            .kids([n("AXOutline").f(wx, wy + 84.0, 215.0, 28.0 * panes.len() as f64).kids(rows)]),
    ]);
    let cx = wx + 216.0;
    let row_y = |i: usize| wy + 80.0 + 50.0 * i as f64;
    let labelled_popup = |label: &str, value: &str, i: usize| {
        group(cx + 20.0, row_y(i), 460.0, 40.0).kids([
            text(label, cx + 30.0, row_y(i) + 12.0, 200.0, 16.0),
            n("AXPopUpButton").v(value).f(cx + 300.0, row_y(i) + 6.0, 170.0, 26.0).press(),
        ])
    };
    let radio_row = |label: &str, options: &[&str], chosen: usize, i: usize| {
        group(cx + 20.0, row_y(i), 460.0, 40.0).kids([
            text(label, cx + 30.0, row_y(i) + 12.0, 200.0, 16.0),
            n("AXRadioGroup").f(cx + 240.0, row_y(i), 240.0, 40.0).kids(options.iter().enumerate().map(
                |(j, o)| {
                    n("AXRadioButton")
                        .t(o)
                        .v(if j == chosen { "1" } else { "0" })
                        .f(cx + 240.0 + 80.0 * j as f64, row_y(i) + 6.0, 76.0, 26.0)
                        .press()
                },
            )),
        ])
    };
    let accent = group(cx + 20.0, row_y(1), 460.0, 40.0).kids([
        text("Accent color", cx + 30.0, row_y(1) + 12.0, 200.0, 16.0),
        n("AXRadioGroup").f(cx + 240.0, row_y(1), 240.0, 40.0).kids(
            ["Multicolor", "Blue", "Purple", "Pink", "Red", "Orange", "Yellow", "Green", "Graphite"]
                .iter()
                .enumerate()
                .map(|(j, c)| {
                    n("AXRadioButton")
                        .d(c)
                        .v(if j == 1 { "1" } else { "0" })
                        .f(cx + 240.0 + 26.0 * j as f64, row_y(1) + 10.0, 20.0, 20.0)
                        .press()
                }),
        ),
    ]);
    let switch_row = group(cx + 20.0, row_y(4), 460.0, 40.0).kids([n("AXCheckBox")
        .sub("AXSwitch")
        .t("Allow wallpaper tinting in windows")
        .v("1")
        .f(cx + 30.0, row_y(4) + 8.0, 440.0, 24.0)
        .press()
        .kids([text("Allow wallpaper tinting in windows", cx + 30.0, row_y(4) + 12.0, 300.0, 16.0)])]);
    let content = group(cx, wy, ww - 216.0, wh).kids([
        n("AXHeading").f(cx + 20.0, wy + 40.0, 300.0, 24.0).kids([text(
            "Appearance",
            cx + 20.0,
            wy + 40.0,
            200.0,
            24.0,
        )]),
        n("AXScrollArea").f(cx, wy + 70.0, ww - 216.0, wh - 70.0).kids([group(
            cx,
            wy + 70.0,
            ww - 216.0,
            600.0,
        )
        .kids([
            radio_row("Appearance", &["Auto", "Light", "Dark"], 0, 0),
            accent,
            labelled_popup("Highlight color", "Accent Color", 2),
            labelled_popup("Sidebar icon size", "Medium", 3),
            switch_row,
            radio_row("Show scroll bars", &["Automatically", "When scrolling", "Always"], 0, 5),
            radio_row("Click in the scroll bar to", &["Jump to the next page", "Jump to the spot"], 0, 6),
            group(cx + 20.0, row_y(7), 460.0, 40.0)
                .kids([n("AXButton").d("Help").f(cx + 440.0, row_y(7) + 8.0, 22.0, 22.0).press()]),
            // Scrolled out of the visible area.
            labelled_popup("Hidden below", "Value", 14),
        ])]),
    ]);
    let win = n("AXWindow")
        .t("Appearance")
        .sub("AXStandardWindow")
        .f(wx, wy, ww, wh)
        .kids([sidebar, n("AXSplitter").f(cx - 1.0, wy, 1.0, wh), content])
        .kids(traffic_lights(wx + 12.0, wy + 18.0))
        .kids([
            icon_button("Back", cx + 10.0, wy + 12.0, 24.0, 24.0).disabled(),
            icon_button("Forward", cx + 40.0, wy + 12.0, 24.0, 24.0).disabled(),
        ]);
    let pid = 700;
    let tree = app_tree(
        pid,
        "System Settings",
        "settings",
        vec![menu_bar(&["Apple", "System Settings", "Edit", "View", "Window", "Help"]), win],
    );
    Scenario {
        name: "settings",
        display: DISPLAY,
        tree,
        apps: vec![app(pid, "System Settings", "com.apple.systempreferences", true)],
        windows: vec![window(30, pid, "System Settings", "Appearance", Rect::new(wx, wy, ww, wh))],
        ocr: vec![ocr("Appearance", cx + 20.0, wy + 40.0, 120.0, 24.0, 0.99)],
    }
}

/// An Electron chat app with a poor tree: deep anonymous nesting, `AXPress` on plain groups,
/// icon buttons without labels, a canvas with no accessibility at all. OCR sees text the tree
/// doesn't expose.
pub fn electron() -> Scenario {
    let (wx, wy, ww, wh) = (0.0, 25.0, 1280.0, 775.0);
    // Chromium wraps everything in several anonymous groups.
    fn wrap(depth: usize, frame: Rect, inner: Element) -> Element {
        (0..depth)
            .fold(inner, |acc, _| n("AXGroup").f(frame.x, frame.y, frame.width, frame.height).kids([acc]))
    }
    let channels = ["general", "random", "engineering", "design", "launch-plan", "support", "watercooler"];
    let channel_list = channels.iter().enumerate().map(|(i, c)| {
        let y = wy + 120.0 + 30.0 * i as f64;
        let frame = Rect::new(wx + 10.0, y, 240.0, 28.0);
        let item = group(frame.x, y, frame.width, 28.0).press().kids([
            n("AXGroup").f(frame.x + 8.0, y + 6.0, 16.0, 16.0),
            text(&format!("# {c}"), frame.x + 30.0, y + 6.0, 150.0, 16.0),
        ]);
        wrap(2, frame, if i == 2 { item.selected() } else { item })
    });
    let sidebar = wrap(
        3,
        Rect::new(wx, wy, 260.0, wh),
        group(wx, wy, 260.0, wh)
            .kids([
                // Workspace switcher: unlabelled icon buttons.
                n("AXButton").f(wx + 10.0, wy + 50.0, 36.0, 36.0).press().kids([n("AXImage").f(
                    wx + 14.0,
                    wy + 54.0,
                    28.0,
                    28.0,
                )]),
                n("AXButton").f(wx + 54.0, wy + 50.0, 36.0, 36.0).press().kids([n("AXImage").f(
                    wx + 58.0,
                    wy + 54.0,
                    28.0,
                    28.0,
                )]),
                text("Acme Inc", wx + 100.0, wy + 58.0, 120.0, 20.0),
            ])
            .kids(channel_list),
    );
    let authors = ["Alex", "Jordan", "Riley", "Sam", "Taylor"];
    let messages = (0..24).map(|i| {
        // Older messages are scrolled above the visible area.
        let y = wy + 60.0 + 64.0 * (i as f64 - 12.0);
        let frame = Rect::new(wx + 270.0, y, 1000.0, 60.0);
        let body = format!("Message {i}: status update on the launch checklist, item {} is done.", i * 3);
        wrap(
            2,
            frame,
            group(frame.x, y, frame.width, 60.0).kids([
                n("AXGroup").f(frame.x + 10.0, y + 6.0, 36.0, 36.0).kids([n("AXImage").f(
                    frame.x + 10.0,
                    y + 6.0,
                    36.0,
                    36.0,
                )]),
                group(frame.x + 56.0, y + 4.0, 900.0, 20.0).kids([
                    text(authors[i % authors.len()], frame.x + 56.0, y + 4.0, 80.0, 18.0),
                    text(&format!("10:{:02} AM", 10 + i), frame.x + 140.0, y + 6.0, 60.0, 14.0),
                ]),
                group(frame.x + 56.0, y + 26.0, 900.0, 30.0).kids([text(
                    &body,
                    frame.x + 56.0,
                    y + 26.0,
                    800.0,
                    30.0,
                )]),
                // Hover toolbar: present in the tree but zero-size until hovered.
                group(frame.x + 900.0, y, 0.0, 0.0)
                    .kids([n("AXButton").f(frame.x + 900.0, y, 0.0, 0.0).press()]),
            ]),
        )
    });
    let header = group(wx + 270.0, wy, 1010.0, 50.0).kids([
        text("# engineering", wx + 280.0, wy + 14.0, 200.0, 22.0),
        // Unlabelled icon buttons; OCR reads "Huddle" on the first one.
        n("AXButton").f(wx + 1050.0, wy + 10.0, 90.0, 30.0).press().kids([n("AXGroup").f(
            wx + 1050.0,
            wy + 10.0,
            90.0,
            30.0,
        )]),
        n("AXButton").f(wx + 1150.0, wy + 10.0, 30.0, 30.0).press().kids([n("AXImage").f(
            wx + 1155.0,
            wy + 15.0,
            20.0,
            20.0,
        )]),
        n("AXButton").f(wx + 1190.0, wy + 10.0, 30.0, 30.0).press().kids([n("AXImage").f(
            wx + 1195.0,
            wy + 15.0,
            20.0,
            20.0,
        )]),
    ]);
    // An embedded whiteboard canvas (in the sidebar, under the channels) with no accessible
    // content.
    let canvas = group(wx + 10.0, wy + 400.0, 240.0, 160.0);
    let composer =
        wrap(
            2,
            Rect::new(wx + 270.0, wy + 660.0, 1000.0, 100.0),
            group(wx + 270.0, wy + 660.0, 1000.0, 100.0).kids([
                n("AXTextArea").f(wx + 280.0, wy + 670.0, 900.0, 40.0).v("").focused(),
                n("AXButton").f(wx + 1200.0, wy + 675.0, 30.0, 30.0).press().kids([n("AXImage").f(
                    wx + 1205.0,
                    wy + 680.0,
                    20.0,
                    20.0,
                )]),
                group(wx + 280.0, wy + 715.0, 300.0, 30.0).kids((0..6).map(|i| {
                    group(wx + 280.0 + 32.0 * i as f64, wy + 715.0, 28.0, 28.0)
                        .press()
                        .kids([n("AXImage").f(wx + 284.0 + 32.0 * i as f64, wy + 719.0, 20.0, 20.0)])
                })),
            ]),
        );
    let main = wrap(
        4,
        Rect::new(wx + 260.0, wy, 1020.0, wh),
        group(wx + 260.0, wy, 1020.0, wh)
            .kids([
                header,
                wrap(
                    2,
                    Rect::new(wx + 270.0, wy + 50.0, 1000.0, 600.0),
                    n("AXScrollArea").f(wx + 270.0, wy + 50.0, 1000.0, 600.0).kids(messages),
                ),
                canvas,
            ])
            .kids([composer]),
    );
    let web = n("AXWebArea").f(wx, wy, ww, wh).kids([wrap(
        3,
        Rect::new(wx, wy, ww, wh),
        group(wx, wy, ww, wh).kids([sidebar, main]),
    )]);
    let win = n("AXWindow")
        .t("engineering - Acme Inc - Chatter")
        .f(wx, wy, ww, wh)
        .kids([wrap(2, Rect::new(wx, wy, ww, wh), web)])
        .kids(traffic_lights(12.0, wy + 12.0));
    let pid = 800;
    let tree = app_tree(
        pid,
        "Chatter",
        "chatter",
        vec![menu_bar(&["Apple", "Chatter", "File", "Edit", "View", "Window", "Help"]), win],
    );
    let canvas_y = wy + 400.0;
    Scenario {
        name: "electron",
        display: DISPLAY,
        tree,
        apps: vec![app(pid, "Chatter", "com.example.chatter", true)],
        windows: vec![window(
            40,
            pid,
            "Chatter",
            "engineering - Acme Inc - Chatter",
            Rect::new(wx, wy, ww, wh),
        )],
        ocr: vec![
            // Covered by AX text.
            ocr("# engineering", wx + 280.0, wy + 14.0, 190.0, 22.0, 0.96),
            ocr("# general", wx + 40.0, wy + 126.0, 100.0, 16.0, 0.95),
            ocr("Acme lnc", wx + 100.0, wy + 58.0, 110.0, 20.0, 0.88),
            // Inside an unlabelled button: becomes its label.
            ocr("Huddle", wx + 1070.0, wy + 16.0, 50.0, 18.0, 0.93),
            // Canvas content the tree doesn't expose.
            ocr("Q3 Roadmap", wx + 20.0, canvas_y + 10.0, 120.0, 22.0, 0.97),
            ocr("Launch", wx + 20.0, canvas_y + 60.0, 60.0, 18.0, 0.94),
            ocr("Beta", wx + 100.0, canvas_y + 60.0, 40.0, 18.0, 0.91),
            ocr("GA", wx + 180.0, canvas_y + 60.0, 24.0, 18.0, 0.9),
            // Noise.
            ocr("~", wx + 100.0, canvas_y + 120.0, 8.0, 8.0, 0.2),
        ],
    }
}

/// A synthetic app tree with roughly `nodes` elements, for benchmarks. About half the content is
/// scrolled out of view; there are layout wrappers, text runs, rows and controls in realistic
/// proportions.
pub fn synthetic(nodes: usize) -> Tree {
    synthetic_with_pitch(nodes, 30.0)
}

/// Like [`synthetic`], but squeezed so that every element is inside the 1280×800 viewport: the
/// worst case for the pipeline, since nothing can be discarded as off-screen and every node is
/// classified, merged, sorted and kept or folded.
pub fn synthetic_dense(nodes: usize) -> Tree {
    // At least four nodes per block; all blocks must fit between y = 80 and y = 780.
    synthetic_with_pitch(nodes, 700.0 / (nodes as f64 / 4.0).max(1.0))
}

fn synthetic_with_pitch(nodes: usize, pitch: f64) -> Tree {
    let mut kids = Vec::new();
    let mut count = 2; // app + window
    let mut i = 0usize;
    while count < nodes {
        let y = 80.0 + pitch * i as f64;
        let x = 20.0 + (i % 3) as f64 * 400.0;
        // Element heights shrink with the pitch so neighbours never overlap.
        let (h, th) = ((pitch * 0.9).min(28.0), (pitch * 0.7).min(20.0));
        let block = match i % 4 {
            0 => group(x, y, 380.0, h).kids([group(x, y, 380.0, h).kids([
                text(&format!("Label {i}"), x, y, 100.0, th),
                button(&format!("Action {i}"), x + 200.0, y, 80.0, th),
            ])]),
            1 => n("AXRow").f(x, y, 380.0, h).kids([
                n("AXCell").f(x, y, 190.0, h).kids([
                    n("AXImage").f(x, y, 16.0, th),
                    text(&format!("Item {i}"), x + 20.0, y, 150.0, th),
                ]),
                n("AXCell").f(x + 190.0, y, 190.0, h).kids([text("value", x + 190.0, y, 150.0, th)]),
            ]),
            2 => group(x, y, 380.0, h).kids([
                text(&format!("Paragraph {i} first run"), x, y, 180.0, th),
                text("second run of text", x + 180.0, y, 180.0, th),
                n("AXScrollBar").f(x + 370.0, y, 10.0, h),
            ]),
            _ => group(x, y, 380.0, h).kids([
                n("AXCheckBox")
                    .t(&format!("Option {i}"))
                    .v(if i % 8 == 3 { "1" } else { "0" })
                    .f(x, y, 200.0, th)
                    .press(),
                n("AXTextField").d("Field").v("abc").f(x + 210.0, y, 160.0, th),
            ]),
        };
        count += block.count();
        kids.push(block);
        i += 1;
    }
    let win = n("AXWindow")
        .t("Synthetic")
        .f(0.0, 0.0, 1280.0, 800.0)
        .kids([n("AXScrollArea").f(0.0, 40.0, 1280.0, 760.0).kids(kids)]);
    app_tree(9000, "Synthetic", "syn", vec![win])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenarios_are_well_formed() {
        for s in all() {
            let n = s.tree.root.count();
            assert!(n > 100, "{} has only {n} nodes", s.name);
            let ids: std::collections::HashSet<_> =
                s.tree.root.iter().filter_map(|(e, _)| e.id.clone()).collect();
            assert_eq!(ids.len(), n, "{}: ids must be unique", s.name);
            assert!(s.apps.iter().any(|a| a.active && a.pid == s.tree.pid));
        }
    }

    #[test]
    fn synthetic_hits_requested_size() {
        for n in [1_000, 10_000] {
            let c = synthetic(n).root.count();
            assert!((n..n + 20).contains(&c), "{c}");
            let dense = synthetic_dense(n);
            let (pruned, stats) =
                crate::prune(&dense.root, &crate::PruneOptions::default().with_viewport(DISPLAY));
            assert_eq!(stats.offscreen, 0, "everything in the dense tree is on screen");
            assert!(pruned.count() * 3 > n, "{}", pruned.count());
        }
    }
}
