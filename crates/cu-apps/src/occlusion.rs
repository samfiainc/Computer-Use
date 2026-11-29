//! Platform-free z-order reasoning over a front-to-back window list: which window a click at a
//! point would actually reach, and which parts of a window are actually visible.
//!
//! CoreGraphics does not say whether a window ignores mouse events, so click-through is
//! inferred ([`hit_class`]): fully transparent windows, the cursor, the window server's own
//! overlays and full-display overlays (the Dock's transparent surface, screen tint tools) are
//! not treated as click targets. Desktop-level windows (wallpaper, desktop icons) are excluded
//! as well, so "nothing" means "the desktop".

use cu_core::{Point, Rect, WindowId};
use serde::{Deserialize, Serialize};

use crate::window::{
    covers_display, WindowDetails, CURSOR_LAYER, DOCK_LAYER, MENU_BAR_LAYER, NORMAL_LAYER, STATUS_LAYER,
    WINDOW_SERVER_OWNER,
};

/// How a window participates in hit-testing and occlusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitClass {
    /// Receives clicks and hides what is behind it.
    Opaque,
    /// Probably click-through (a full-display overlay or a nearly invisible window): only
    /// chosen by [`window_at_point`] when no opaque window is under the point, and never
    /// counted as occluding.
    Weak,
    /// Never a click target and never occluding: off screen, empty, fully transparent, the
    /// cursor, window-server overlays, desktop-level windows.
    PassThrough,
}

/// Windows with alpha below this are treated as [`HitClass::Weak`].
pub const NEARLY_TRANSPARENT: f64 = 0.1;

/// Classify one window. `displays` are display bounds in global points (used to recognise
/// full-display overlays; pass `&[]` to skip that rule).
pub fn hit_class(w: &WindowDetails, displays: &[Rect]) -> HitClass {
    let i = &w.info;
    if !i.on_screen
        || i.bounds.is_empty()
        || w.alpha <= 0.0
        || i.layer < NORMAL_LAYER
        || i.layer >= CURSOR_LAYER
    {
        return HitClass::PassThrough;
    }
    if i.app_name == WINDOW_SERVER_OWNER && i.layer != MENU_BAR_LAYER {
        return HitClass::PassThrough;
    }
    let full_display = displays.iter().any(|d| covers_display(&i.bounds, d));
    if full_display && (i.layer == DOCK_LAYER || i.layer > STATUS_LAYER) {
        return HitClass::Weak;
    }
    if w.alpha < NEARLY_TRANSPARENT {
        return HitClass::Weak;
    }
    HitClass::Opaque
}

/// The window a click at `point` would most likely reach. `windows` must be front to back
/// (as the OS returns them). The first [`HitClass::Opaque`] window containing the point wins;
/// failing that, the first [`HitClass::Weak`] one (e.g. the Dock surface over an empty desktop
/// area, which is where the Dock's icons live).
pub fn window_at_point<'a>(
    windows: &'a [WindowDetails],
    point: Point,
    displays: &[Rect],
) -> Option<&'a WindowDetails> {
    let mut weak = None;
    for w in windows {
        if !w.info.bounds.contains(point) {
            continue;
        }
        match hit_class(w, displays) {
            HitClass::Opaque => return Some(w),
            HitClass::Weak if weak.is_none() => weak = Some(w),
            _ => {}
        }
    }
    weak
}

/// Options for [`visibility`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OcclusionOptions {
    /// Windows in front with alpha below this are treated as see-through (default 0.95).
    pub min_occluder_alpha: f64,
    /// Clip to the union of the display bounds passed in (default `true`): parts of a window
    /// hanging off every display are not visible.
    pub clip_to_displays: bool,
}

impl Default for OcclusionOptions {
    fn default() -> Self {
        Self { min_occluder_alpha: 0.95, clip_to_displays: true }
    }
}

/// Which parts of a window can be seen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Visibility {
    pub window: WindowId,
    pub bounds: Rect,
    /// Disjoint rectangles, in global points, that are visible.
    pub visible: Vec<Rect>,
    /// Sum of `visible` areas.
    pub visible_area: f64,
    /// `visible_area / bounds.area()`, 0.0 ..= 1.0.
    pub visible_fraction: f64,
    /// Windows in front that cover part of this one, front to back.
    pub occluded_by: Vec<WindowId>,
    /// True if the region got too fragmented and later occluders were ignored (the visible
    /// region is then an over-estimate).
    pub approximate: bool,
}

impl Visibility {
    /// Whether any part is visible.
    pub fn is_visible(&self) -> bool {
        !self.visible.is_empty()
    }

    /// Whether every part is visible.
    pub fn fully_visible(&self) -> bool {
        self.visible_fraction >= 1.0 - 1e-9
    }

    /// The centre of the largest visible rectangle — a good place to click a partly covered
    /// window.
    pub fn best_point(&self) -> Option<Point> {
        self.visible.iter().max_by(|a, b| a.area().total_cmp(&b.area())).map(Rect::center)
    }

    /// Whether `p` lies in a visible part.
    pub fn contains(&self, p: Point) -> bool {
        self.visible.iter().any(|r| r.contains(p))
    }
}

/// Fragment cap for [`visibility`]; beyond it remaining occluders are skipped.
pub const MAX_FRAGMENTS: usize = 2048;

/// Compute the visible region of window `id`. `windows` must be front to back; only windows in
/// front of the target can occlude it, and only [`HitClass::Opaque`] ones with alpha at least
/// `min_occluder_alpha`. Returns `None` if `id` is not in the list. Off-screen windows are
/// reported with an empty visible region.
pub fn visibility(
    windows: &[WindowDetails],
    id: WindowId,
    displays: &[Rect],
    options: &OcclusionOptions,
) -> Option<Visibility> {
    let idx = windows.iter().position(|w| w.info.id == id)?;
    let target = &windows[idx];
    let bounds = target.info.bounds;
    let mut region: Vec<Rect> = if !target.info.on_screen || bounds.is_empty() {
        Vec::new()
    } else if options.clip_to_displays && !displays.is_empty() {
        displays.iter().filter_map(|d| d.intersection(&bounds)).collect()
    } else {
        vec![bounds]
    };
    let mut scratch = Vec::with_capacity(region.len() * 4);
    let mut occluded_by = Vec::new();
    let mut approximate = false;
    for w in &windows[..idx] {
        if region.is_empty() {
            break;
        }
        if w.alpha < options.min_occluder_alpha || hit_class(w, displays) != HitClass::Opaque {
            continue;
        }
        let hole = w.info.bounds;
        if !region.iter().any(|r| r.intersects(&hole)) {
            continue;
        }
        if region.len() > MAX_FRAGMENTS {
            approximate = true;
            break;
        }
        occluded_by.push(w.info.id);
        scratch.clear();
        for r in &region {
            subtract(r, &hole, &mut scratch);
        }
        std::mem::swap(&mut region, &mut scratch);
    }
    // `+ 0.0` turns the empty sum's -0.0 into 0.0.
    let visible_area: f64 = region.iter().map(Rect::area).sum::<f64>() + 0.0;
    let total = bounds.area();
    Some(Visibility {
        window: id,
        bounds,
        visible_fraction: if total > 0.0 { (visible_area / total).clamp(0.0, 1.0) } else { 0.0 },
        visible: region,
        visible_area,
        occluded_by,
        approximate,
    })
}

/// Push the parts of `r` outside `hole` onto `out` (at most four disjoint rectangles).
pub fn subtract(r: &Rect, hole: &Rect, out: &mut Vec<Rect>) {
    let Some(i) = r.intersection(hole) else {
        out.push(*r);
        return;
    };
    if i.y > r.y {
        out.push(Rect::new(r.x, r.y, r.width, i.y - r.y));
    }
    if i.bottom() < r.bottom() {
        out.push(Rect::new(r.x, i.bottom(), r.width, r.bottom() - i.bottom()));
    }
    if i.x > r.x {
        out.push(Rect::new(r.x, i.y, i.x - r.x, i.height));
    }
    if i.right() < r.right() {
        out.push(Rect::new(i.right(), i.y, r.right() - i.right(), i.height));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::SharingState;
    use cu_core::WindowInfo;

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1512.0, 982.0);

    fn win(id: u32, owner: &str, layer: i32, alpha: f64, b: Rect) -> WindowDetails {
        WindowDetails {
            info: WindowInfo {
                id: WindowId(id),
                pid: id as i32,
                app_name: owner.into(),
                title: String::new(),
                bounds: b,
                layer,
                on_screen: true,
            },
            alpha,
            sharing: SharingState::None,
            bundle_id: None,
            on_active_space: Some(true),
            memory_usage: None,
        }
    }

    /// Shaped like the real macOS 26 on-screen list: cursor, a floating HUD, status items, the
    /// menu bar, the Dock's full-display surface, app windows, desktop.
    fn desktop() -> Vec<WindowDetails> {
        vec![
            win(6, WINDOW_SERVER_OWNER, CURSOR_LAYER, 1.0, Rect::new(650.0, 565.0, 32.0, 32.0)),
            win(42753, "Wispr Flow", 1000, 1.0, Rect::new(1440.0, 409.0, 72.0, 120.0)),
            win(9000, "Tint", 1000, 0.3, SCREEN),
            win(33, "Control Center", STATUS_LAYER, 1.0, Rect::new(1360.0, 0.0, 154.0, 33.0)),
            win(41716, WINDOW_SERVER_OWNER, MENU_BAR_LAYER, 1.0, Rect::new(0.0, 0.0, 1512.0, 33.0)),
            win(25259, "Dock", DOCK_LAYER, 1.0, SCREEN),
            win(4300, "Overlay", 0, 0.0, Rect::new(100.0, 100.0, 400.0, 400.0)),
            win(41937, "Editor", 0, 1.0, Rect::new(144.0, 88.0, 1282.0, 780.0)),
            win(34125, "Browser", 0, 1.0, Rect::new(0.0, 33.0, 1512.0, 871.0)),
            win(41750, "Wallpaper", -2147483625, 1.0, SCREEN),
        ]
    }

    fn id_at(ws: &[WindowDetails], x: f64, y: f64) -> Option<u32> {
        window_at_point(ws, Point::new(x, y), &[SCREEN]).map(|w| w.info.id.0)
    }

    #[test]
    fn classifies_overlays() {
        let ws = desktop();
        let class = |id: u32| hit_class(ws.iter().find(|w| w.info.id.0 == id).unwrap(), &[SCREEN]);
        assert_eq!(class(6), HitClass::PassThrough);
        assert_eq!(class(42753), HitClass::Opaque);
        assert_eq!(class(9000), HitClass::Weak);
        assert_eq!(class(41716), HitClass::Opaque);
        assert_eq!(class(25259), HitClass::Weak);
        assert_eq!(class(4300), HitClass::PassThrough);
        assert_eq!(class(41750), HitClass::PassThrough);
        // Without display info the Dock surface looks like any other window.
        assert_eq!(hit_class(&ws[5], &[]), HitClass::Opaque);
        let mut off = ws[7].clone();
        off.info.on_screen = false;
        assert_eq!(hit_class(&off, &[SCREEN]), HitClass::PassThrough);
        let mut faint = ws[7].clone();
        faint.alpha = 0.05;
        assert_eq!(hit_class(&faint, &[SCREEN]), HitClass::Weak);
    }

    #[test]
    fn hit_testing_follows_z_order_and_skips_click_through() {
        let ws = desktop();
        // Under the cursor sprite, the tint overlay, the Dock surface and the transparent
        // overlay: the editor gets the click.
        assert_eq!(id_at(&ws, 660.0, 575.0), Some(41937));
        assert_eq!(id_at(&ws, 200.0, 200.0), Some(41937));
        // The floating HUD is a real target.
        assert_eq!(id_at(&ws, 1450.0, 450.0), Some(42753));
        assert_eq!(id_at(&ws, 1400.0, 10.0), Some(33));
        assert_eq!(id_at(&ws, 500.0, 10.0), Some(41716));
        // Only the browser behind.
        assert_eq!(id_at(&ws, 50.0, 500.0), Some(34125));
        // Below every app window: only weak candidates remain; the first (tint) wins.
        assert_eq!(id_at(&ws, 50.0, 950.0), Some(9000));
        let no_tint: Vec<_> = ws.iter().filter(|w| w.info.id.0 != 9000).cloned().collect();
        assert_eq!(id_at(&no_tint, 50.0, 950.0), Some(25259));
        assert_eq!(id_at(&ws, -10.0, -10.0), None);
    }

    #[test]
    fn subtract_produces_disjoint_cover() {
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        let mut out = Vec::new();
        subtract(&r, &Rect::new(3.0, 3.0, 4.0, 4.0), &mut out);
        assert_eq!(out.len(), 4);
        assert_eq!(out.iter().map(Rect::area).sum::<f64>(), 100.0 - 16.0);
        for (i, a) in out.iter().enumerate() {
            for b in &out[i + 1..] {
                assert!(a.intersection(b).is_none(), "{a:?} overlaps {b:?}");
            }
        }
        out.clear();
        subtract(&r, &Rect::new(20.0, 20.0, 1.0, 1.0), &mut out);
        assert_eq!(out, vec![r]);
        out.clear();
        subtract(&r, &Rect::new(-1.0, -1.0, 20.0, 20.0), &mut out);
        assert!(out.is_empty());
        out.clear();
        subtract(&r, &Rect::new(5.0, -5.0, 20.0, 20.0), &mut out);
        assert_eq!(out, vec![Rect::new(0.0, 0.0, 5.0, 10.0)]);
    }

    #[test]
    fn visibility_of_covered_and_partly_covered_windows() {
        let ws = desktop();
        let opts = OcclusionOptions::default();
        let editor = visibility(&ws, WindowId(41937), &[SCREEN], &opts).unwrap();
        assert!(editor.fully_visible(), "{editor:?}");
        assert!(editor.occluded_by.is_empty());
        let browser = visibility(&ws, WindowId(34125), &[SCREEN], &opts).unwrap();
        assert!(browser.is_visible() && !browser.fully_visible());
        assert_eq!(browser.occluded_by, vec![WindowId(42753), WindowId(41937)]);
        let expected = 1512.0 * 871.0 - 1282.0 * 780.0 - 72.0 * 120.0;
        assert!((browser.visible_area - expected).abs() < 1e-6, "{} vs {expected}", browser.visible_area);
        assert!(!browser.contains(Point::new(500.0, 500.0)));
        assert!(browser.contains(Point::new(50.0, 500.0)));
        let p = browser.best_point().unwrap();
        assert!(browser.contains(p));
        assert!(visibility(&ws, WindowId(1), &[SCREEN], &opts).is_none());
    }

    #[test]
    fn visibility_clips_to_displays_and_handles_offscreen() {
        let mut ws = vec![win(1, "A", 0, 1.0, Rect::new(-100.0, 0.0, 200.0, 100.0))];
        let opts = OcclusionOptions::default();
        let v = visibility(&ws, WindowId(1), &[SCREEN], &opts).unwrap();
        assert_eq!(v.visible, vec![Rect::new(0.0, 0.0, 100.0, 100.0)]);
        assert!((v.visible_fraction - 0.5).abs() < 1e-9);
        let unclipped =
            visibility(&ws, WindowId(1), &[SCREEN], &OcclusionOptions { clip_to_displays: false, ..opts })
                .unwrap();
        assert!(unclipped.fully_visible());
        ws[0].info.on_screen = false;
        let v = visibility(&ws, WindowId(1), &[SCREEN], &opts).unwrap();
        assert!(!v.is_visible());
        assert_eq!(v.best_point(), None);
    }

    const MAIN: Rect = Rect::new(0.0, 0.0, 1512.0, 982.0);
    const UPPER: Rect = Rect::new(-204.0, -1080.0, 1920.0, 1080.0);

    fn macos26() -> Vec<WindowDetails> {
        let json = include_str!("../tests/fixtures/windows_macos26.json");
        crate::window::fixtures::details(json, &crate::window::WindowQuery::default())
    }

    #[test]
    fn real_two_display_layout() {
        let ws = macos26();
        assert_eq!(ws.len(), 20);
        let at = |x, y| window_at_point(&ws, Point::new(x, y), &[MAIN, UPPER]).map(|w| w.info.id.0);
        // The cursor sprite and the window server's full-display shield are skipped; the Dock's
        // full-display surface does not swallow clicks meant for the editor.
        assert_eq!(at(660.0, 575.0), Some(41937));
        // Status item and menu bar on the main display, menu bar on the upper display.
        assert_eq!(at(1400.0, 10.0), Some(33));
        assert_eq!(at(10.0, 10.0), Some(41716));
        assert_eq!(at(0.0, -1070.0), Some(43518));
        // Upper display: the chat window is in front of the design app.
        assert_eq!(at(300.0, -900.0), Some(37003));
        assert_eq!(at(-150.0, -900.0), Some(157));
        // The small Notes palette sits behind the editor in z-order.
        assert_eq!(at(630.0, 160.0), Some(41937));
        // Bottom strip of the main display: only the Dock surface remains (where its icons are).
        assert_eq!(at(700.0, 950.0), Some(25259));
        // Notes is entirely behind the editor and the full-width browser.
        let notes = visibility(&ws, WindowId(389), &[MAIN, UPPER], &OcclusionOptions::default()).unwrap();
        assert!(!notes.is_visible());
        assert_eq!(notes.occluded_by, vec![WindowId(41937), WindowId(34125)]);
        // The browser shows around the editor: left strip, right strip, top and bottom bands.
        let browser = visibility(&ws, WindowId(34125), &[MAIN, UPPER], &OcclusionOptions::default()).unwrap();
        let expected = 1512.0 * 871.0 - 1282.0 * 780.0 - 72.0 * 120.0;
        assert!((browser.visible_area - expected).abs() < 1e-6, "{}", browser.visible_area);
        assert!(browser.contains(Point::new(50.0, 500.0)));
        let design = visibility(&ws, WindowId(157), &[MAIN, UPPER], &OcclusionOptions::default()).unwrap();
        assert!(design.is_visible() && !design.fully_visible());
        assert_eq!(design.occluded_by, vec![WindowId(37003)]);
    }

    #[test]
    fn locked_screen_covers_everything() {
        let json = include_str!("../tests/fixtures/windows_locked_macos26.json");
        let ws = crate::window::fixtures::details(json, &crate::window::WindowQuery::default());
        let hit = window_at_point(&ws, Point::new(500.0, 500.0), &[MAIN]).unwrap();
        assert_eq!(hit.info.app_name, "loginwindow");
        let editor = visibility(&ws, WindowId(41937), &[MAIN], &OcclusionOptions::default()).unwrap();
        assert!(!editor.is_visible());
        assert_eq!(editor.occluded_by, vec![WindowId(43554)]);
    }

    #[test]
    fn translucent_windows_do_not_occlude() {
        let ws = vec![
            win(1, "Glass", 0, 0.5, Rect::new(0.0, 0.0, 100.0, 100.0)),
            win(2, "Back", 0, 1.0, Rect::new(0.0, 0.0, 100.0, 100.0)),
        ];
        let v = visibility(&ws, WindowId(2), &[SCREEN], &OcclusionOptions::default()).unwrap();
        assert!(v.fully_visible());
        let strict = OcclusionOptions { min_occluder_alpha: 0.4, ..Default::default() };
        assert!(!visibility(&ws, WindowId(2), &[SCREEN], &strict).unwrap().is_visible());
    }
}
