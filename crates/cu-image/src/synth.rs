//! Deterministic synthetic frames for tests and benchmarks.
//!
//! Real screenshots must never leave the machine or land in the repository, so benchmarks run
//! on [`desktop`]: a generated Retina-style desktop with a smooth noisy wallpaper, flat window
//! chrome, lots of soft-edged text and a photographic region — the same mix of trivially
//! compressible and incompressible content a real screen has.

use cu_core::{Frame, PixelFormat, Rect};

use crate::annotate::{Canvas, Color};
use crate::util::PixelRect;

/// xorshift32; deterministic across platforms.
#[derive(Debug, Clone)]
struct Rng(u32);

impl Rng {
    fn new(seed: u32) -> Self {
        Rng(seed.wrapping_mul(2654435761).max(1))
    }

    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n.max(1)
    }
}

#[inline]
fn hash2(x: u32, y: u32, seed: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h
}

/// Smooth value noise in 0..=255 with features about `cell` pixels across.
fn value_noise(x: u32, y: u32, cell: u32, seed: u32) -> u32 {
    let (gx, gy) = (x / cell, y / cell);
    let (fx, fy) = ((x % cell) * 256 / cell, (y % cell) * 256 / cell);
    let v = |dx, dy| hash2(gx + dx, gy + dy, seed) & 255;
    let top = v(0, 0) * (256 - fx) + v(1, 0) * fx;
    let bottom = v(0, 1) * (256 - fx) + v(1, 1) * fx;
    (top * (256 - fy) + bottom * fy) >> 16
}

/// Every pixel random: the worst case for every encoder and for diffing.
pub fn noise(width: u32, height: u32, seed: u32) -> Frame {
    let mut rng = Rng::new(seed);
    let mut data = vec![0u8; width as usize * height as usize * 4];
    for p in data.as_chunks_mut::<4>().0.iter_mut() {
        p.copy_from_slice(&(rng.next() | 0xFF00_0000).to_le_bytes());
    }
    Frame::new(
        width,
        height,
        width as usize * 4,
        PixelFormat::Bgra8,
        Rect::new(0.0, 0.0, width as f64, height as f64),
        data,
    )
}

const WORDS: [&str; 24] = [
    "let", "frame", "capture", "window", "return", "encode", "fn", "pixels", "match", "display", "Result",
    "self", "buffer", "width", "height", "impl", "screen", "for", "cursor", "event", "click", "scroll",
    "0x1F", "=>",
];

/// Text with one-pixel soft edges, standing in for antialiased glyphs.
fn soft_text(c: &mut Canvas, x: i32, y: i32, text: &str, scale: u32, color: Color) {
    c.text(x + 1, y, text, scale, color.with_alpha(70));
    c.text(x, y + 1, text, scale, color.with_alpha(70));
    c.text(x, y, text, scale, color);
}

fn text_block(c: &mut Canvas, area: PixelRect, scale: u32, colors: &[Color], rng: &mut Rng) {
    let line_h = (11 * scale) as i32;
    let mut y = area.y as i32 + line_h / 2;
    while y + line_h < area.bottom() as i32 {
        let mut x = area.x as i32 + (6 * scale * (rng.below(4) * 2)) as i32 + 8 * scale as i32;
        let limit = area.x as i32 + (area.width * (40 + rng.below(60)) / 100) as i32;
        while x < limit {
            let word = WORDS[rng.below(WORDS.len() as u32) as usize];
            let w = (word.len() as u32 * 6 * scale) as i32;
            if x + w >= area.right() as i32 {
                break;
            }
            soft_text(c, x, y, word, scale, colors[rng.below(colors.len() as u32) as usize]);
            x += w + 6 * scale as i32;
        }
        y += line_h;
    }
}

fn window(c: &mut Canvas, r: PixelRect, title: &str, body: Color, u: u32) -> PixelRect {
    let (x, y, w, h) = (r.x as i32, r.y as i32, r.width as i32, r.height as i32);
    let bar = (28 * u) as i32;
    // Soft drop shadow.
    for i in 0..(12 * u as i32) {
        c.stroke_rect(
            x - i,
            y - i + 4 * u as i32,
            w + 2 * i,
            h + 2 * i,
            1,
            Color::rgba(0, 0, 0, (28 - i * 2 / u as i32).max(1) as u8),
        );
    }
    c.fill_rect(x, y, w, h, body);
    c.fill_rect(x, y, w, bar, Color::rgb(232, 232, 236));
    c.fill_rect(x, y + bar - 1, w, 1, Color::rgb(190, 190, 196));
    for (i, col) in
        [Color::rgb(255, 95, 87), Color::rgb(254, 188, 46), Color::rgb(40, 200, 64)].into_iter().enumerate()
    {
        let d = (12 * u) as i32;
        c.fill_rect(x + (10 * u) as i32 + i as i32 * (20 * u) as i32, y + (8 * u) as i32, d, d, col);
    }
    soft_text(
        c,
        x + w / 2 - (title.len() as u32 * 3 * u) as i32,
        y + (10 * u) as i32,
        title,
        u,
        Color::rgb(60, 60, 64),
    );
    PixelRect::new(r.x, r.y + bar as u32, r.width, r.height - bar as u32)
}

/// A synthetic desktop at `width` × `height` pixels: BGRA, tightly packed, covering a
/// point-space rectangle half that size (a 2× Retina display). The same arguments always
/// produce the same pixels.
pub fn desktop(width: u32, height: u32) -> Frame {
    let u = 2u32; // pixels per point
    let bounds = Rect::new(0.0, 0.0, width as f64 / u as f64, height as f64 / u as f64);
    let mut c = Canvas::new(width, height, PixelFormat::Bgra8, bounds, Color::BLACK);
    if width < 640 || height < 400 {
        return c.into_frame();
    }
    let mut rng = Rng::new(0xC0FFEE);

    // Wallpaper: smooth multi-octave noise over a diagonal gradient.
    for y in 0..height {
        for x in 0..width {
            let n = value_noise(x, y, 220 * u, 1) * 4
                + value_noise(x, y, 55 * u, 2) * 2
                + value_noise(x, y, 13 * u, 3);
            let n = n / 7;
            let g = (x as u64 * 255 / width as u64 + y as u64 * 255 / height as u64) as u32 / 2;
            let grain = hash2(x, y, 9) & 3;
            let r = (30 + n / 3 + g / 4 + grain).min(255) as u8;
            let gr = (50 + n / 2 + grain).min(255) as u8;
            let b = (90 + n / 2 + (255 - g) / 3 + grain).min(255) as u8;
            c.set_pixel(x as i32, y as i32, Color::rgb(r, gr, b));
        }
    }

    // Menu bar.
    let bar = 24 * u;
    c.fill_rect(0, 0, width as i32, bar as i32, Color::rgba(245, 245, 247, 215));
    let mut x = (16 * u) as i32;
    for item in ["Finder", "File", "Edit", "View", "Go", "Window", "Help"] {
        soft_text(&mut c, x, (8 * u) as i32, item, u, Color::rgb(20, 20, 22));
        x += (item.len() as u32 * 6 * u + 18 * u) as i32;
    }
    soft_text(
        &mut c,
        width as i32 - (150 * u) as i32,
        (8 * u) as i32,
        "Sun 29 Nov  10:42",
        u,
        Color::rgb(20, 20, 22),
    );

    let (w, h) = (width, height - bar);
    // Editor: dark, dense coloured text.
    let editor = PixelRect::new(w * 3 / 100, bar + h * 5 / 100, w * 50 / 100, h * 78 / 100);
    let body = window(&mut c, editor, "main.rs - computer-use", Color::rgb(30, 31, 38), u);
    let gutter = 44 * u;
    c.fill_rect(body.x as i32, body.y as i32, gutter as i32, body.height as i32, Color::rgb(38, 39, 48));
    let mut line = 1;
    let mut y = body.y + 11 * u / 2;
    while y + 11 * u < body.bottom() {
        soft_text(
            &mut c,
            (body.x + 8 * u) as i32,
            y as i32,
            &format!("{line:>4}"),
            u,
            Color::rgb(110, 112, 130),
        );
        line += 1;
        y += 11 * u;
    }
    let code = PixelRect::new(body.x + gutter, body.y, body.width - gutter, body.height);
    let code_colors = [
        Color::rgb(220, 223, 228),
        Color::rgb(198, 120, 221),
        Color::rgb(97, 175, 239),
        Color::rgb(152, 195, 121),
        Color::rgb(229, 192, 123),
    ];
    text_block(&mut c, code, u, &code_colors, &mut rng);

    // Browser: white page, a paragraph, a photo, buttons.
    let browser = PixelRect::new(w * 42 / 100, bar + h * 12 / 100, w * 54 / 100, h * 70 / 100);
    let page = window(&mut c, browser, "Documentation", Color::rgb(255, 255, 255), u);
    c.fill_rect(page.x as i32, page.y as i32, page.width as i32, (36 * u) as i32, Color::rgb(246, 246, 248));
    c.fill_rect(
        (page.x + 80 * u) as i32,
        (page.y + 7 * u) as i32,
        page.width.saturating_sub(160 * u) as i32,
        (22 * u) as i32,
        Color::rgb(232, 233, 237),
    );
    soft_text(
        &mut c,
        (page.x + 92 * u) as i32,
        (page.y + 14 * u) as i32,
        "https://example.com/docs/getting-started",
        u,
        Color::rgb(70, 70, 76),
    );
    let photo = PixelRect::new(
        page.x + page.width * 55 / 100,
        page.y + 60 * u,
        page.width * 40 / 100,
        page.height * 45 / 100,
    );
    for yy in photo.y..photo.bottom() {
        for xx in photo.x..photo.right() {
            let n = value_noise(xx, yy, 40 * u, 7) + value_noise(xx, yy, 9 * u, 8) / 2;
            let grain = hash2(xx, yy, 5) & 15;
            let r = (n * 2 / 3 + 40 + grain).min(255) as u8;
            let g = (n / 2 + 60 + grain).min(255) as u8;
            let b = (200u32.saturating_sub(n / 2) + grain).min(255) as u8;
            c.set_pixel(xx as i32, yy as i32, Color::rgb(r, g, b));
        }
    }
    let prose = PixelRect::new(
        page.x + 16 * u,
        page.y + 50 * u,
        page.width * 50 / 100,
        page.height.saturating_sub(110 * u),
    );
    soft_text(&mut c, prose.x as i32, prose.y as i32, "Getting started", 2 * u, Color::rgb(20, 20, 24));
    let prose = PixelRect::new(prose.x, prose.y + 24 * u, prose.width, prose.height.saturating_sub(24 * u));
    text_block(
        &mut c,
        prose,
        u,
        &[Color::rgb(50, 50, 56), Color::rgb(50, 50, 56), Color::rgb(0, 102, 204)],
        &mut rng,
    );
    for (i, (label, col)) in
        [("Download", Color::rgb(0, 113, 227)), ("Learn more", Color::rgb(110, 110, 118))]
            .into_iter()
            .enumerate()
    {
        let bx = (page.x + 16 * u + i as u32 * 130 * u) as i32;
        let by = (page.bottom() - 48 * u) as i32;
        c.fill_rect(bx, by, (116 * u) as i32, (30 * u) as i32, col);
        soft_text(&mut c, bx + (14 * u) as i32, by + (11 * u) as i32, label, u, Color::WHITE);
    }

    // Terminal: striped list.
    let term = PixelRect::new(w * 8 / 100, bar + h * 62 / 100, w * 40 / 100, h * 28 / 100);
    let rows = window(&mut c, term, "zsh", Color::rgb(250, 250, 252), u);
    let row_h = 22 * u;
    let mut y = rows.y;
    let mut i = 0;
    while y + row_h <= rows.bottom() {
        if i % 2 == 1 {
            c.fill_rect(rows.x as i32, y as i32, rows.width as i32, row_h as i32, Color::rgb(240, 242, 247));
        }
        let name = format!("{}_{}.rs", WORDS[rng.below(20) as usize], WORDS[rng.below(20) as usize]);
        soft_text(&mut c, (rows.x + 12 * u) as i32, (y + 8 * u) as i32, &name, u, Color::rgb(30, 30, 34));
        let size = format!("{:>6} bytes", rng.below(90_000));
        soft_text(
            &mut c,
            (rows.right() - 110 * u) as i32,
            (y + 8 * u) as i32,
            &size,
            u,
            Color::rgb(120, 120, 128),
        );
        y += row_h;
        i += 1;
    }

    // Dock: gradient icons on a translucent shelf.
    let icon = 52 * u;
    let n_icons = ((width / (icon + 12 * u)) * 6 / 10).clamp(1, 14);
    let dock_w = n_icons * (icon + 12 * u) + 12 * u;
    let (dx, dy) = ((width - dock_w) / 2, height - icon - 20 * u);
    c.fill_rect(dx as i32, dy as i32, dock_w as i32, (icon + 14 * u) as i32, Color::rgba(240, 240, 245, 150));
    for i in 0..n_icons {
        let ix = dx + 12 * u + i * (icon + 12 * u);
        let base = hash2(i, 0, 77);
        for yy in 0..icon {
            let t = yy * 90 / icon;
            let col = Color::rgb(
                ((base & 255) * (165 - t) / 165).min(255) as u8,
                (((base >> 8) & 255) * (165 - t) / 165).min(255) as u8,
                (((base >> 16) & 255) * (165 - t) / 165).min(255) as u8,
            );
            c.fill_rect(ix as i32, (dy + 7 * u + yy) as i32, icon as i32, 1, col);
        }
        let letter = ((b'A' + (base % 26) as u8) as char).to_string();
        soft_text(
            &mut c,
            (ix + icon / 2 - 5 * u) as i32,
            (dy + 7 * u + icon / 2 - 7 * u) as i32,
            &letter,
            2 * u,
            Color::WHITE,
        );
    }
    c.into_frame()
}

/// A copy of `frame` with the pixels inside `rect` replaced by a seeded pattern, as if that
/// part of the screen had repainted. `rect` is clipped to the frame.
pub fn repaint(frame: &Frame, rect: PixelRect, seed: u32) -> Frame {
    let mut c = Canvas::from_frame(frame);
    let Some(r) = rect.intersection(&PixelRect::new(0, 0, frame.width, frame.height)) else {
        return c.into_frame();
    };
    for y in r.y..r.bottom() {
        for x in r.x..r.right() {
            let h = hash2(x / 3, y / 3, seed);
            c.set_pixel(x as i32, y as i32, Color::rgb(h as u8, (h >> 8) as u8, (h >> 16) as u8));
        }
    }
    c.into_frame()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_is_deterministic_and_retina_shaped() {
        let a = desktop(640, 400);
        let b = desktop(640, 400);
        assert_eq!(a.data, b.data);
        assert_eq!((a.width, a.height, a.stride, a.format), (640, 400, 2560, PixelFormat::Bgra8));
        assert_eq!(a.bounds, Rect::new(0.0, 0.0, 320.0, 200.0));
        assert_eq!(a.scale_x(), 2.0);
        // Plenty of distinct colours, all opaque.
        let colors: std::collections::HashSet<[u8; 4]> =
            a.data.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2], p[3]]).collect();
        assert!(colors.len() > 2000, "only {} colours", colors.len());
        assert!(a.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn tiny_sizes_do_not_panic() {
        for (w, h) in [(0, 0), (1, 1), (63, 200), (640, 400), (641, 401), (800, 400), (640, 900), (1000, 700)]
        {
            let f = desktop(w, h);
            assert_eq!((f.width, f.height), (w, h));
        }
    }

    #[test]
    fn repaint_changes_only_the_rect() {
        let a = noise(200, 120, 3);
        let r = PixelRect::new(50, 30, 20, 10);
        let b = repaint(&a, r, 1);
        let mut changed = 0;
        for y in 0..120 {
            for x in 0..200 {
                let inside = (50..70).contains(&x) && (30..40).contains(&y);
                if a.rgba(x, y) != b.rgba(x, y) {
                    assert!(inside, "({x},{y}) changed outside the rect");
                    changed += 1;
                }
            }
        }
        assert!(changed > 150);
        assert_eq!(repaint(&a, PixelRect::new(500, 500, 5, 5), 1).data, a.data);
        assert_ne!(noise(16, 16, 1).data, noise(16, 16, 2).data);
    }
}
