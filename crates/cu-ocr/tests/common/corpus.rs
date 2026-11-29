//! A rendered corpus of UI-like text with ground truth: small fonts, light and dark themes,
//! low-contrast greys, coloured buttons, monospace code, identifiers and symbols, a dense
//! table, an app layout with a sidebar, and non-Latin scripts. Every scene is a full
//! 1280x800 pt screen so latency and accuracy are measured on screen-sized input.

use cu_core::{Frame, Rect};

use super::{hex, label, Canvas, Font, Label, Placed, Rgb, Shape, BLACK, WHITE};

pub const WIDTH: f64 = 1280.0;
pub const HEIGHT: f64 = 800.0;

pub struct Scene {
    pub name: &'static str,
    pub background: Rgb,
    pub labels: Vec<Label>,
    pub shapes: Vec<Shape>,
    /// Recognition languages this scene needs (empty: Vision's default, English).
    pub languages: &'static [&'static str],
}

impl Scene {
    /// Render at `scale` pixels per point (2.0 = Retina).
    pub fn render(&self, scale: f64) -> (Frame, Vec<Placed>) {
        let canvas = Canvas { scale, background: self.background, ..Canvas::retina(WIDTH, HEIGHT) };
        canvas.render(&self.labels, &self.shapes)
    }

    pub fn is_latin(&self) -> bool {
        self.languages.is_empty()
    }
}

/// Deterministic picker (an LCG), so the corpus is identical on every run.
struct Pick(u64);

impl Pick {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n
    }
}

const PHRASES: &[&str] = &[
    "Show Bluetooth in menu bar",
    "Automatically adjust brightness",
    "Last opened 3 minutes ago",
    "Allow notifications from this app",
    "Open at Login",
    "Software Update Available",
    "Reduce motion and transparency",
    "Turn On FileVault",
    "Connected to Office Wi-Fi",
    "Rename 14 selected items",
    "Move to Trash",
    "Export as PDF",
    "Sort By Date Modified",
    "Sign in with a passkey",
    "Two-factor authentication is on",
    "Storage almost full",
    "Check for Updates",
    "Restore Defaults",
    "Keyboard Shortcuts",
    "Show Path Bar",
    "Recently Deleted",
    "Shared with You",
    "Add Account",
    "Billing and invoices",
    "Edit Profile",
    "Dark appearance after sunset",
    "Remember this device for 30 days",
    "Download Linux installer",
    "Pull request #4821 merged",
    "Build succeeded in 42.7 s",
    "No results for query",
    "Unsaved changes will be lost",
    "Enable hardware acceleration",
    "Send crash reports",
    "Language and Region",
    "Trackpad scrolling speed",
    "Password must be 12 characters",
    "View all 238 comments",
    "Assigned to Maria Jensen",
    "Due Friday at 5:30 PM",
    "Quarterly revenue up 8.4%",
    "Invite teammates by email",
    "Copy link to clipboard",
    "Mark conversation as unread",
    "Zoom to fit window",
    "Print on both sides",
    "Battery health is normal",
    "Mirror built-in display",
];

const WORDS: &[&str] = &[
    "General",
    "Appearance",
    "Accessibility",
    "Bluetooth",
    "Network",
    "Notifications",
    "Sound",
    "Focus",
    "Privacy",
    "Desktop",
    "Displays",
    "Wallpaper",
    "Battery",
    "Keyboard",
    "Trackpad",
    "Printers",
    "Passwords",
    "Wallet",
    "Users",
    "Sharing",
    "Storage",
    "Siri",
    "Spotlight",
    "Updates",
    "Downloads",
    "Documents",
    "Favorites",
    "Recents",
    "Applications",
    "Library",
];

const CODE: &[&str] = &[
    "fn main() -> Result<(), Box<dyn Error>> {",
    "    let cfg = Config::from_env()?;",
    "    for (idx, item) in items.iter().enumerate() {",
    "        if item.len() >= MAX_LEN && !seen[idx] {",
    "            total += item.price * 0.85;",
    "    println!(\"{:>8.2} ms\", elapsed_ms);",
    "#[derive(Debug, Clone, PartialEq)]",
    "pub struct FrameKey { seq: u64, hash: u64 }",
    "const TIMEOUT_MS: u32 = 30_000;",
    "import numpy as np",
    "def parse_args(argv: list[str]) -> dict:",
    "    return {k: v for k, v in zip(keys, vals)}",
    "SELECT id, name FROM users WHERE age > 21;",
    "git commit -m \"fix: handle empty input\"",
    "export PATH=\"$HOME/.cargo/bin:$PATH\"",
    "const res = await fetch(`/api/v2/users/${id}`);",
    "if (a !== b || x <= 0) { return null; }",
    "curl -sSL https://example.com/install.sh | sh",
    "docker run --rm -p 8080:80 nginx:1.27",
    "std::vector<int> v = {1, 2, 3};",
    "let ptr = buf.as_ptr().add(offset) as *const u8;",
    "match self.state { State::Idle => 0, _ => 1 }",
    "@media (max-width: 640px) { .nav { display: none; } }",
    "<div class=\"row\" id=\"main\">Hello</div>",
];

const IDENTIFIERS: &[&str] = &[
    "kCGImageAlphaPremultipliedFirst",
    "NSApplicationDidBecomeActive",
    "setComputeDevice:forComputeStage:",
    "recognize_incremental",
    "MAX_BUFFER_SIZE",
    "XMLHttpRequest",
    "v2.14.3-rc1",
    "0x7ffee4b2a1c0",
    "$1,234.56",
    "user@example.com",
    "~/Library/Caches",
    "192.168.0.14:8443",
    "2026-11-29T15:09:42Z",
    "+1 (415) 555-0132",
    "99.97%",
    "Il1|O0o",
    "rgba(255, 59, 48, 0.8)",
    "C:\\Users\\Public",
    "sha256:9f86d081884c",
    "#ff3b30",
    "a1b2c3d4-e5f6-7890",
    "node_modules/.bin/tsc",
    "3.14159e-10",
    "[INFO] 12:04:55.301",
    "getElementById",
    "iPhone17,2",
    "README.md",
    "Cmd+Shift+P",
    "x86_64-apple-darwin",
    "±0.5 °C",
    "1,048,576 KB",
    "feat/ocr-speed",
    "T&Cs apply*",
    "Q3 FY26",
    "<unknown>",
    "50 ÷ 4 = 12.5",
];

fn phrase(pick: &mut Pick) -> &'static str {
    PHRASES[pick.next(PHRASES.len())]
}

/// Five bands, one per font size 9..=13 pt, seven rows of three phrases each (745 pt in all).
fn sizes(name: &'static str, background: Rgb, text: Rgb) -> Scene {
    let groups = ["9pt", "10pt", "11pt", "12pt", "13pt"];
    let mut pick = Pick(7);
    let mut labels = Vec::new();
    let mut y = 16.0;
    for (i, group) in groups.iter().enumerate() {
        let size = 9.0 + i as f64;
        let pitch = (size * 1.75).round();
        for _ in 0..7 {
            for x in [24.0, 440.0, 860.0] {
                labels.push(label(phrase(&mut pick), x, y, size).font(Font::System).color(text).group(group));
            }
            y += pitch;
        }
        y += 10.0;
    }
    Scene { name, background, labels, shapes: Vec::new(), languages: &[] }
}

/// Secondary, tertiary and disabled greys in both themes, 11 and 13 pt.
fn low_contrast() -> Scene {
    // (group, panel background, text colour): Apple's label greys and typical disabled text.
    let bands: [(&'static str, Rgb, Rgb); 6] = [
        ("grey-secondary-light", WHITE, hex(0x8e8e93)),
        ("grey-tertiary-light", WHITE, hex(0xc7c7cc)),
        ("grey-on-grey-light", hex(0xf2f2f7), hex(0xaeaeb2)),
        ("grey-secondary-dark", hex(0x1c1c1e), hex(0x8e8e93)),
        ("grey-tertiary-dark", hex(0x1c1c1e), hex(0x48484a)),
        ("grey-on-grey-dark", hex(0x2c2c2e), hex(0x636366)),
    ];
    let mut pick = Pick(11);
    let (mut labels, mut shapes) = (Vec::new(), Vec::new());
    let band_h = HEIGHT / bands.len() as f64;
    for (i, (group, bg, fg)) in bands.into_iter().enumerate() {
        let top = i as f64 * band_h;
        shapes.push(Shape::fill(Rect::new(0.0, top, WIDTH, band_h), bg));
        let mut y = top + 10.0;
        for row in 0..6 {
            let size = if row % 2 == 0 { 11.0 } else { 13.0 };
            for x in [24.0, 440.0, 860.0] {
                labels.push(label(phrase(&mut pick), x, y, size).font(Font::System).color(fg).group(group));
            }
            y += 20.0;
        }
    }
    Scene { name: "low-contrast", background: WHITE, labels, shapes, languages: &[] }
}

/// Filled buttons with white (or dark) captions, and tinted link text, on both themes.
fn buttons() -> Scene {
    let fills: [(&'static str, Rgb, Rgb); 6] = [
        ("button-blue", hex(0x007aff), WHITE),
        ("button-red", hex(0xff3b30), WHITE),
        ("button-green", hex(0x34c759), WHITE),
        ("button-orange", hex(0xff9500), WHITE),
        ("button-yellow", hex(0xffcc00), BLACK),
        ("button-grey", hex(0xe5e5ea), BLACK),
    ];
    let captions = [
        "Save",
        "Delete",
        "Continue",
        "Sign In",
        "Cancel",
        "Apply",
        "Download",
        "Retry",
        "Next",
        "Done",
        "Buy Now",
        "Subscribe",
        "Allow",
        "Deny",
        "Upgrade",
        "Share",
        "Submit",
        "Open",
        "Install",
        "Send",
    ];
    let mut pick = Pick(3);
    let (mut labels, mut shapes) = (Vec::new(), Vec::new());
    shapes.push(Shape::fill(Rect::new(0.0, 400.0, WIDTH, 400.0), hex(0x1e1e1e)));
    for half in 0..2 {
        let top = half as f64 * 400.0;
        for (row, &(group, fill, fg)) in fills.iter().enumerate() {
            let y = top + 16.0 + row as f64 * 44.0;
            for col in 0..9 {
                let x = 24.0 + col as f64 * 138.0;
                let caption = captions[pick.next(captions.len())];
                let size = if col % 2 == 0 { 13.0 } else { 11.0 };
                shapes.push(Shape::fill(Rect::new(x, y, 118.0, 28.0), fill));
                let tx = x + 59.0 - caption.len() as f64 * size * 0.28;
                labels.push(
                    label(caption, tx, y + 14.0 - size * 0.6, size).font(Font::Bold).color(fg).group(group),
                );
            }
        }
        // Tinted link text straight on the theme background.
        let link = if half == 0 { hex(0x007aff) } else { hex(0x0a84ff) };
        for row in 0..4 {
            for (c, x) in [24.0, 440.0, 860.0].into_iter().enumerate() {
                let size = 11.0 + ((row + c) % 3) as f64;
                let y = top + 290.0 + row as f64 * 24.0;
                labels
                    .push(label(phrase(&mut pick), x, y, size).font(Font::System).color(link).group("link"));
            }
        }
    }
    Scene { name: "buttons", background: WHITE, labels, shapes, languages: &[] }
}

/// Menlo source code: 11 pt on a light editor, 12 pt on a dark one.
fn code() -> Scene {
    let (mut labels, mut shapes) = (Vec::new(), Vec::new());
    shapes.push(Shape::fill(Rect::new(640.0, 0.0, 640.0, HEIGHT), hex(0x1e1e1e)));
    let mut pick = Pick(5);
    for (x, size, pitch, fg, group) in [
        (20.0, 11.0, 17.0, hex(0x24292e), "mono-11-light"),
        (660.0, 12.0, 18.0, hex(0xd4d4d4), "mono-12-dark"),
    ] {
        let mut y = 14.0;
        while y < HEIGHT - 24.0 {
            let text = CODE[pick.next(CODE.len())];
            labels.push(label(text, x, y, size).font(Font::Mono).color(fg).group(group));
            y += pitch;
        }
    }
    Scene { name: "code", background: WHITE, labels, shapes, languages: &[] }
}

/// Mixed-case identifiers, numbers, paths and symbols, one token per label.
fn identifiers() -> Scene {
    let mut labels = Vec::new();
    for (i, id) in IDENTIFIERS.iter().enumerate() {
        let (col, row) = (i % 3, i / 3);
        let (x, y) = (24.0 + col as f64 * 420.0, 20.0 + row as f64 * 30.0);
        labels.push(label(id, x, y, 12.0).font(Font::System).group("identifiers-12"));
        // The same token in the monospace font further down.
        labels.push(label(id, x, y + 400.0, 11.0).font(Font::Mono).group("identifiers-mono-11"));
    }
    Scene { name: "identifiers", background: WHITE, labels, shapes: Vec::new(), languages: &[] }
}

/// A dense file-list table: 11 pt, 17 pt row pitch, five columns, bold header, zebra rows.
fn table() -> Scene {
    let cols =
        [(20.0, "Name"), (420.0, "Date Modified"), (680.0, "Size"), (820.0, "Kind"), (1040.0, "Owner")];
    let stems = ["report", "invoice", "IMG", "notes", "budget", "main", "index", "backup", "draft", "logo"];
    let exts = ["pdf", "xlsx", "png", "txt", "rs", "html", "zip", "docx", "json", "mov"];
    let kinds = ["PDF Document", "Spreadsheet", "PNG image", "Plain Text", "Rust Source", "HTML text"];
    let owners = ["sam", "maria.jensen", "root", "build-bot", "j.okafor"];
    let mut pick = Pick(13);
    let (mut labels, mut shapes) = (Vec::new(), Vec::new());
    for (x, title) in cols {
        labels.push(label(title, x, 10.0, 11.0).font(Font::Bold).group("table-header"));
    }
    let mut row = 0;
    let mut y = 32.0;
    while y < HEIGHT - 20.0 {
        if row % 2 == 1 {
            shapes.push(Shape::fill(Rect::new(0.0, y - 2.0, WIDTH, 17.0), hex(0xf4f5f5)));
        }
        let n = pick.next(9000) + 100;
        let name = format!("{}_{}.{}", stems[pick.next(stems.len())], n, exts[pick.next(exts.len())]);
        let date = format!("{} Nov 2026 at {:02}:{:02}", pick.next(28) + 1, pick.next(24), pick.next(60));
        let size = match pick.next(3) {
            0 => format!("{} KB", pick.next(900) + 1),
            1 => format!("{}.{} MB", pick.next(90) + 1, pick.next(10)),
            _ => format!("{} bytes", pick.next(999) + 1),
        };
        let cells =
            [name, date, size, kinds[pick.next(kinds.len())].into(), owners[pick.next(owners.len())].into()];
        for ((x, _), text) in cols.iter().zip(cells) {
            labels.push(label(&text, *x, y, 11.0).font(Font::System).group("table-cell"));
        }
        y += 17.0;
        row += 1;
    }
    Scene { name: "table", background: WHITE, labels, shapes, languages: &[] }
}

/// Knobs of the app-window scene, for characterising what makes a level drop the sidebar.
#[derive(Clone, Copy, Debug)]
pub struct AppLayout {
    pub dark: bool,
    /// Fill the sidebar with its own panel colour (as real sidebars do).
    pub sidebar_fill: bool,
    /// Vertical distance between sidebar labels, points.
    pub sidebar_pitch: f64,
    pub sidebar_size: f64,
    /// Draw the title, body paragraphs and asides right of the sidebar.
    pub body: bool,
    /// Two words per sidebar label instead of one.
    pub two_words: bool,
}

impl AppLayout {
    pub const fn new(dark: bool) -> Self {
        Self {
            dark,
            sidebar_fill: true,
            sidebar_pitch: 24.0,
            sidebar_size: 13.0,
            body: true,
            two_words: false,
        }
    }
}

/// An app window: menu bar, a sidebar of single-word labels, a title and body paragraphs,
/// and two buttons.
pub fn app_layout(dark: bool) -> Scene {
    app_layout_with(AppLayout::new(dark))
}

pub fn app_layout_with(cfg: AppLayout) -> Scene {
    let dark = cfg.dark;
    let (bg, side_bg, fg, dim) = if dark {
        (hex(0x1e1e1e), hex(0x2a2a2c), hex(0xe6e6e6), hex(0x98989d))
    } else {
        (WHITE, hex(0xf2f2f7), hex(0x1d1d1f), hex(0x6e6e73))
    };
    let mut pick = Pick(17);
    let (mut labels, mut shapes) = (Vec::new(), Vec::new());
    if cfg.sidebar_fill {
        shapes.push(Shape::fill(Rect::new(0.0, 28.0, 200.0, HEIGHT - 28.0), side_bg));
    }
    for (i, m) in ["File", "Edit", "View", "Go", "Window", "Help"].iter().enumerate() {
        labels
            .push(label(m, 20.0 + i as f64 * 62.0, 6.0, 13.0).font(Font::System).color(fg).group("menubar"));
    }
    let mut y = 44.0;
    let mut i = 0;
    while y < HEIGHT - 30.0 {
        let text = if cfg.two_words {
            format!("{} {}", WORDS[i % WORDS.len()], WORDS[(i + 7) % WORDS.len()])
        } else {
            WORDS[i % WORDS.len()].to_string()
        };
        labels.push(label(&text, 16.0, y, cfg.sidebar_size).font(Font::System).color(fg).group("sidebar"));
        y += cfg.sidebar_pitch;
        i += 1;
    }
    if cfg.body {
        labels
            .push(label("Network Preferences", 232.0, 44.0, 22.0).font(Font::Bold).color(fg).group("title"));
        let mut y = 92.0;
        while y < HEIGHT - 70.0 {
            let text = format!("{}. {}. {}.", phrase(&mut pick), phrase(&mut pick), phrase(&mut pick));
            labels.push(label(&text, 232.0, y, 13.0).font(Font::System).color(fg).group("body"));
            labels
                .push(label(phrase(&mut pick), 980.0, y, 11.0).font(Font::System).color(dim).group("aside"));
            y += 21.0;
        }
    }
    labels.push(
        label("Cancel", WIDTH - 200.0, HEIGHT - 44.0, 13.0).font(Font::System).color(fg).group("button"),
    );
    labels.push(
        label("Apply", WIDTH - 100.0, HEIGHT - 44.0, 13.0).font(Font::System).color(fg).group("button"),
    );
    let name = if dark { "app-dark" } else { "app-light" };
    Scene { name, background: bg, labels, shapes, languages: &[] }
}

fn script(name: &'static str, languages: &'static [&'static str], lines: &[&str]) -> Scene {
    let mut labels = Vec::new();
    let mut y = 20.0;
    for size in [11.0, 13.0, 16.0] {
        for (i, text) in lines.iter().enumerate() {
            let x = if i % 2 == 0 { 24.0 } else { 660.0 };
            labels.push(label(text, x, y, size).font(Font::System).group(name));
            if i % 2 == 1 {
                y += size * 2.0;
            }
        }
        y += 24.0;
    }
    Scene { name, background: WHITE, labels, shapes: Vec::new(), languages }
}

/// The Latin-script scenes: what the fast level can read.
pub fn latin() -> Vec<Scene> {
    vec![
        sizes("sizes-light", WHITE, hex(0x1d1d1f)),
        sizes("sizes-dark", hex(0x1e1e1e), hex(0xe6e6e6)),
        low_contrast(),
        buttons(),
        code(),
        identifiers(),
        table(),
        app_layout(false),
        app_layout(true),
    ]
}

/// Non-Latin scripts (rendered with whatever fallback fonts the system has), each with the
/// recognition languages it needs. Only the accurate level supports these.
pub fn non_latin() -> Vec<Scene> {
    vec![
        script(
            "cyrillic",
            &["ru-RU", "en-US"],
            &[
                "Настройки системы",
                "Сохранить изменения",
                "Отменить загрузку",
                "Показать все файлы",
                "Обновление доступно",
                "Войти в учётную запись",
                "Удалить выбранные элементы",
                "Последнее изменение вчера",
            ],
        ),
        script(
            "chinese",
            &["zh-Hans", "en-US"],
            &[
                "系统设置",
                "保存更改",
                "取消下载",
                "显示所有文件",
                "有可用的更新",
                "登录您的账户",
                "删除所选项目",
                "上次修改时间为昨天",
            ],
        ),
        script(
            "japanese",
            &["ja-JP", "en-US"],
            &[
                "システム設定",
                "変更を保存",
                "ダウンロードをキャンセル",
                "すべてのファイルを表示",
                "アップデートがあります",
                "アカウントにサインイン",
                "選択した項目を削除",
                "最終変更日は昨日です",
            ],
        ),
        script(
            "korean",
            &["ko-KR", "en-US"],
            &[
                "시스템 설정",
                "변경 사항 저장",
                "다운로드 취소",
                "모든 파일 보기",
                "업데이트 사용 가능",
                "계정에 로그인",
                "선택한 항목 삭제",
                "어제 마지막으로 수정됨",
            ],
        ),
    ]
}
