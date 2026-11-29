//! Screenshot redaction: which rectangles to black out, and blacking them out.
//!
//! [`redaction_rects`] works from the window list (and optionally accessibility trees);
//! [`apply_redactions`] paints the result into a copy of a [`Frame`]. The guarded
//! [`ScreenCapture`](cu_core::ScreenCapture) wires the two together, but both are usable on
//! their own, e.g. before handing a recorded frame to another process.

use std::sync::Arc;

use cu_core::{AppInfo, Element, Frame, Rect, WindowInfo};

use crate::rules::{CompiledPolicy, TargetView};

/// `a` minus `b`, as up to four rectangles appended to `out`.
fn subtract(a: Rect, b: &Rect, out: &mut Vec<Rect>) {
    let Some(cut) = a.intersection(b) else {
        out.push(a);
        return;
    };
    // Full-width bands above and below the cut, then the left and right remainders beside it.
    if cut.y > a.y {
        out.push(Rect::new(a.x, a.y, a.width, cut.y - a.y));
    }
    if cut.bottom() < a.bottom() {
        out.push(Rect::new(a.x, cut.bottom(), a.width, a.bottom() - cut.bottom()));
    }
    if cut.x > a.x {
        out.push(Rect::new(a.x, cut.y, cut.x - a.x, cut.height));
    }
    if cut.right() < a.right() {
        out.push(Rect::new(cut.right(), cut.y, a.right() - cut.right(), cut.height));
    }
}

/// Frames of every secure text field (password entry) in an element tree, appended to `out`.
pub fn secure_field_rects(root: &Element, out: &mut Vec<Rect>) {
    const SECURE: &str = "AXSecureTextField";
    for (element, _) in root.iter() {
        if element.role == SECURE || element.subrole.as_deref() == Some(SECURE) {
            if let Some(frame) = element.frame.filter(|f| !f.is_empty()) {
                out.push(frame);
            }
        }
    }
}

/// The rectangles (global points) to black out of a screenshot under `policy`.
///
/// `windows` must be front to back, as [`AppControl::windows`](cu_core::AppControl::windows)
/// returns them; `apps` supplies bundle ids for pattern matching; `trees` are accessibility
/// trees to scan for secure text fields (pass none to skip that).
///
/// Which windows are hidden follows [`ScreenshotRules`](crate::ScreenshotRules): windows the
/// app / title rules deny, optionally windows the sensitive-context detector flags, optionally
/// the off-limits regions. With `assume_opaque_windows`, a hidden window is blacked out only
/// where no permitted normal-layer (layer 0) window sits in front of it; windows on other
/// layers (menus, overlays, the Dock) are never trusted to cover anything.
pub fn redaction_rects(
    policy: &CompiledPolicy,
    windows: &[WindowInfo],
    apps: &[AppInfo],
    trees: &[&Element],
) -> Vec<Rect> {
    let rules = &policy.policy().screenshots;
    let mut out = Vec::new();
    if rules.redact_denied_windows || rules.redact_sensitive_windows {
        let hidden: Vec<bool> = windows
            .iter()
            .map(|w| {
                if !w.on_screen || w.bounds.is_empty() {
                    return false;
                }
                let view = TargetView::of_window(w, apps.iter().find(|a| a.pid == w.pid));
                (rules.redact_denied_windows && policy.target_denied(&view).is_some())
                    || (rules.redact_sensitive_windows && policy.sensitive_reason(&view).is_some())
            })
            .collect();
        let (mut pieces, mut next) = (Vec::new(), Vec::new());
        for (i, window) in windows.iter().enumerate().filter(|(i, _)| hidden[*i]) {
            pieces.clear();
            pieces.push(window.bounds);
            if rules.assume_opaque_windows {
                let covering = windows[..i]
                    .iter()
                    .enumerate()
                    .filter(|(j, w)| !hidden[*j] && w.on_screen && w.layer == 0);
                for (_, front) in covering {
                    next.clear();
                    for piece in pieces.drain(..) {
                        subtract(piece, &front.bounds, &mut next);
                    }
                    std::mem::swap(&mut pieces, &mut next);
                    if pieces.is_empty() {
                        break;
                    }
                }
            }
            out.append(&mut pieces);
        }
    }
    if rules.redact_denied_regions {
        out.extend(policy.policy().regions.deny.iter().copied().filter(|r| !r.is_empty()));
    }
    if rules.redact_secure_fields {
        for tree in trees {
            secure_field_rects(tree, &mut out);
        }
    }
    out
}

/// A copy of `frame` with every rectangle (global points) painted opaque black. Rectangles are
/// widened to whole pixels and clipped to the frame. When nothing overlaps the frame the
/// original is returned as is (sharing its pixel buffer), so the no-op case costs nothing.
pub fn apply_redactions(frame: &Frame, rects: &[Rect]) -> Frame {
    redact_frame(frame.clone(), rects)
}

/// [`apply_redactions`] for a frame the caller owns: when nothing else shares its pixel buffer
/// the rectangles are painted in place, without copying the image.
pub fn redact_frame(mut frame: Frame, rects: &[Rect]) -> Frame {
    let spans: Vec<(usize, usize, usize, usize)> =
        rects.iter().filter_map(|r| pixel_span(&frame, r)).collect();
    if spans.is_empty() {
        return frame;
    }
    if Arc::get_mut(&mut frame.data).is_none() {
        // Shared with someone else (a capture cache, the caller): paint a private copy.
        frame.data = Arc::from(&frame.data[..]);
    }
    let stride = frame.stride;
    let Some(data) = Arc::get_mut(&mut frame.data) else { return frame };
    for (x0, x1, y0, y1) in spans {
        for y in y0..y1 {
            let row = y * stride;
            // Both supported formats keep alpha in the fourth byte.
            for px in data[row + x0 * 4..row + x1 * 4].as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    frame
}

/// The half-open pixel range `(x0, x1, y0, y1)` a rectangle covers in a frame, if any.
fn pixel_span(frame: &Frame, rect: &Rect) -> Option<(usize, usize, usize, usize)> {
    let visible = rect.intersection(&frame.bounds)?;
    let (left, top) = frame.point_to_pixel(visible.origin());
    let (right, bottom) = frame.point_to_pixel(cu_core::Point::new(visible.right(), visible.bottom()));
    let clamp = |v: f64, max: u32| v.clamp(0.0, f64::from(max)) as usize;
    let (x0, x1) = (clamp(left.floor(), frame.width), clamp(right.ceil(), frame.width));
    let (y0, y1) = (clamp(top.floor(), frame.height), clamp(bottom.ceil(), frame.height));
    (x1 > x0 && y1 > y0).then_some((x0, x1, y0, y1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Policy;
    use cu_core::mock::MockComputer;
    use cu_core::{PixelFormat, WindowId};

    fn window(id: u32, pid: i32, app: &str, title: &str, bounds: Rect, layer: i32) -> WindowInfo {
        WindowInfo {
            id: WindowId(id),
            pid,
            app_name: app.into(),
            title: title.into(),
            bounds,
            layer,
            on_screen: true,
        }
    }

    fn app(pid: i32, name: &str, bundle: &str) -> AppInfo {
        AppInfo {
            pid,
            name: name.into(),
            bundle_id: Some(bundle.into()),
            path: None,
            active: false,
            hidden: false,
        }
    }

    fn policy(edit: impl FnOnce(&mut Policy)) -> CompiledPolicy {
        let mut p = Policy::default();
        edit(&mut p);
        CompiledPolicy::new(p).unwrap()
    }

    fn area(rects: &[Rect]) -> f64 {
        rects.iter().map(Rect::area).sum()
    }

    fn disjoint(rects: &[Rect]) -> bool {
        rects.iter().enumerate().all(|(i, a)| rects[i + 1..].iter().all(|b| !a.intersects(b)))
    }

    #[test]
    fn subtraction_pieces_tile_the_remainder() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        let cases = [
            (Rect::new(25.0, 25.0, 50.0, 50.0), 4, 7500.0),
            (Rect::new(-10.0, -10.0, 60.0, 60.0), 2, 7500.0),
            (Rect::new(0.0, 40.0, 100.0, 20.0), 2, 8000.0),
            (Rect::new(-5.0, -5.0, 200.0, 200.0), 0, 0.0),
            (Rect::new(200.0, 200.0, 10.0, 10.0), 1, 10000.0),
            (Rect::new(50.0, 0.0, 50.0, 100.0), 1, 5000.0),
        ];
        for (b, pieces, remaining) in cases {
            let mut out = Vec::new();
            subtract(a, &b, &mut out);
            assert_eq!(out.len(), pieces, "{b:?}: {out:?}");
            assert_eq!(area(&out), remaining, "{b:?}");
            assert!(disjoint(&out), "{b:?}: {out:?}");
            assert!(out.iter().all(|r| a.contains_rect(r) && !r.intersects(&b)), "{b:?}: {out:?}");
        }
    }

    #[test]
    fn denied_windows_are_hidden_where_visible() {
        let p = policy(|p| p.apps.deny = vec!["com.apple.Terminal".into()]);
        let apps = [app(1, "Safari", "com.apple.Safari"), app(2, "Terminal", "com.apple.Terminal")];
        let terminal = Rect::new(100.0, 100.0, 400.0, 300.0);
        // Safari in front, overlapping the terminal's left half.
        let windows = [
            window(10, 1, "Safari", "Start Page", Rect::new(0.0, 0.0, 300.0, 800.0), 0),
            window(20, 2, "Terminal", "zsh", terminal, 0),
        ];
        let rects = redaction_rects(&p, &windows, &apps, &[]);
        assert_eq!(rects, [Rect::new(300.0, 100.0, 200.0, 300.0)]);

        // Terminal in front: all of it is hidden.
        let front = [windows[1].clone(), windows[0].clone()];
        assert_eq!(redaction_rects(&p, &front, &apps, &[]), [terminal]);

        // A menu or overlay (non-zero layer) in front is not trusted to cover it.
        let overlay =
            [window(30, 1, "Safari", "", Rect::new(0.0, 0.0, 1280.0, 800.0), 101), windows[1].clone()];
        assert_eq!(redaction_rects(&p, &overlay, &apps, &[]), [terminal]);

        // Fully covered by a permitted window: nothing to hide.
        let covered = [
            window(10, 1, "Safari", "Start Page", Rect::new(0.0, 0.0, 1280.0, 800.0), 0),
            windows[1].clone(),
        ];
        assert!(redaction_rects(&p, &covered, &apps, &[]).is_empty());

        // Without the opacity assumption the full bounds are hidden regardless of stacking.
        let strict = policy(|p| {
            p.apps.deny = vec!["com.apple.Terminal".into()];
            p.screenshots.assume_opaque_windows = false;
        });
        assert_eq!(redaction_rects(&strict, &covered, &apps, &[]), [terminal]);

        // Off-screen and empty windows are ignored; the feature can be switched off.
        let mut hidden = windows[1].clone();
        hidden.on_screen = false;
        assert!(redaction_rects(&p, &[hidden], &apps, &[]).is_empty());
        let off = policy(|p| {
            p.apps.deny = vec!["com.apple.Terminal".into()];
            p.screenshots.redact_denied_windows = false;
        });
        assert!(redaction_rects(&off, &windows, &apps, &[]).is_empty());
    }

    #[test]
    fn allow_lists_titles_sensitive_windows_and_regions() {
        let apps = [app(1, "Safari", "com.apple.Safari"), app(2, "Mail", "com.apple.mail")];
        let windows = [
            window(10, 1, "Safari", "Riverside Bank", Rect::new(0.0, 0.0, 100.0, 100.0), 0),
            window(11, 1, "Safari", "Docs", Rect::new(200.0, 0.0, 100.0, 100.0), 0),
            window(20, 2, "Mail", "Inbox", Rect::new(400.0, 0.0, 100.0, 100.0), 0),
        ];
        // An allow list hides everything else.
        let allow = policy(|p| p.apps.allow = vec!["com.apple.Safari".into()]);
        assert_eq!(redaction_rects(&allow, &windows, &apps, &[]), [windows[2].bounds]);
        // Title rules hide single windows.
        let titles = policy(|p| p.windows.deny_titles = vec!["inbox".into()]);
        assert_eq!(redaction_rects(&titles, &windows, &apps, &[]), [windows[2].bounds]);
        // Sensitive windows are only hidden on request.
        assert!(redaction_rects(&policy(|_| {}), &windows, &apps, &[]).is_empty());
        let sensitive = policy(|p| p.screenshots.redact_sensitive_windows = true);
        assert_eq!(redaction_rects(&sensitive, &windows, &apps, &[]), [windows[0].bounds]);
        // Off-limits regions on request.
        let regions = policy(|p| {
            p.regions.deny = vec![Rect::new(0.0, 0.0, 1280.0, 24.0)];
            p.screenshots.redact_denied_regions = true;
        });
        assert_eq!(redaction_rects(&regions, &windows, &apps, &[]), [Rect::new(0.0, 0.0, 1280.0, 24.0)]);
    }

    #[test]
    fn secure_fields_are_found_by_role_or_subrole() {
        let mut password = Element::new("AXSecureTextField");
        password.frame = Some(Rect::new(10.0, 10.0, 100.0, 20.0));
        let mut by_subrole = Element::new("AXTextField");
        by_subrole.subrole = Some("AXSecureTextField".into());
        by_subrole.frame = Some(Rect::new(10.0, 40.0, 100.0, 20.0));
        let mut plain = Element::new("AXTextField");
        plain.frame = Some(Rect::new(10.0, 70.0, 100.0, 20.0));
        let frameless = Element::new("AXSecureTextField");
        let mut group = Element::new("AXGroup");
        group.children = vec![by_subrole, plain, frameless];
        let mut root = Element::new("AXWindow");
        root.children = vec![password, group];

        let mut found = Vec::new();
        secure_field_rects(&root, &mut found);
        assert_eq!(found, [Rect::new(10.0, 10.0, 100.0, 20.0), Rect::new(10.0, 40.0, 100.0, 20.0)]);

        let p = policy(|p| p.screenshots.redact_secure_fields = true);
        assert_eq!(redaction_rects(&p, &[], &[], &[&root]), found);
        assert!(redaction_rects(&policy(|_| {}), &[], &[], &[&root]).is_empty());
    }

    #[test]
    fn applies_black_rectangles_at_frame_scale() {
        // 2x frame of the mock display.
        let frame = MockComputer::test_pattern(2560, 1600, MockComputer::DISPLAY);
        let rect = Rect::new(100.0, 50.0, 10.0, 5.0);
        let out = apply_redactions(&frame, &[rect]);
        assert_eq!(
            (out.width, out.height, out.stride, out.sequence),
            (2560, 1600, frame.stride, frame.sequence)
        );
        for (x, y) in [(200, 100), (219, 109), (210, 105)] {
            assert_eq!(out.rgba(x, y), [0, 0, 0, 255], "({x}, {y})");
        }
        for (x, y) in [(199, 100), (220, 100), (200, 99), (200, 110), (0, 0), (2559, 1599)] {
            assert_eq!(out.rgba(x, y), frame.rgba(x, y), "({x}, {y})");
        }
        // The original is untouched.
        assert_ne!(frame.rgba(210, 105), [0, 0, 0, 255]);
        // Exactly the covered pixels changed.
        let changed = frame
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out.data.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(changed, 20 * 10);
    }

    #[test]
    fn clips_rounds_outward_and_shares_when_untouched() {
        let frame = MockComputer::test_pattern(100, 50, Rect::new(1000.0, 500.0, 100.0, 50.0));
        // Entirely outside, empty, or no rectangles: same buffer, no copy.
        for rects in [&[][..], &[Rect::new(0.0, 0.0, 50.0, 50.0)], &[Rect::new(1010.0, 510.0, 0.0, 10.0)]] {
            let out = apply_redactions(&frame, rects);
            assert!(Arc::ptr_eq(&out.data, &frame.data));
        }
        // Partially outside: clipped to the frame.
        let out = apply_redactions(&frame, &[Rect::new(990.0, 490.0, 20.0, 20.0)]);
        assert_eq!(out.rgba(0, 0), [0, 0, 0, 255]);
        assert_eq!(out.rgba(9, 9), [0, 0, 0, 255]);
        assert_eq!(out.rgba(10, 10), frame.rgba(10, 10));
        // Fractional edges grow to whole pixels so nothing sensitive survives at the border.
        let out = apply_redactions(&frame, &[Rect::new(1010.4, 510.6, 1.2, 0.2)]);
        assert_eq!(out.rgba(10, 10), [0, 0, 0, 255]);
        assert_eq!(out.rgba(11, 10), [0, 0, 0, 255]);
        assert_eq!(out.rgba(12, 10), frame.rgba(12, 10));
        assert_eq!(out.rgba(10, 11), frame.rgba(10, 11));
        // Covering everything blacks every pixel.
        let out = apply_redactions(&frame, &[Rect::new(0.0, 0.0, 5000.0, 5000.0)]);
        assert!(out.data.as_chunks::<4>().0.iter().all(|px| *px == [0, 0, 0, 255]));
    }

    #[test]
    fn owned_frames_are_painted_in_place() {
        let frame = MockComputer::test_pattern(64, 64, Rect::new(0.0, 0.0, 64.0, 64.0));
        let buffer = frame.data.as_ptr();
        let rect = [Rect::new(8.0, 8.0, 4.0, 4.0)];
        // Sole owner: same allocation, no copy.
        let out = redact_frame(frame, &rect);
        assert_eq!(out.data.as_ptr(), buffer);
        assert_eq!(out.rgba(9, 9), [0, 0, 0, 255]);
        // Shared: the other holder's pixels are left alone.
        let shared = MockComputer::test_pattern(64, 64, Rect::new(0.0, 0.0, 64.0, 64.0));
        let keeper = shared.clone();
        let out = redact_frame(shared, &rect);
        assert_ne!(out.data.as_ptr(), keeper.data.as_ptr());
        assert_eq!(out.rgba(9, 9), [0, 0, 0, 255]);
        assert_ne!(keeper.rgba(9, 9), [0, 0, 0, 255]);
    }

    #[test]
    fn respects_row_padding_and_pixel_format() {
        // 3x2 RGBA frame with 4 bytes of padding per row, filled with 0xAA.
        let stride = 3 * 4 + 4;
        let frame = Frame::new(
            3,
            2,
            stride,
            PixelFormat::Rgba8,
            Rect::new(0.0, 0.0, 3.0, 2.0),
            vec![0xAA; stride * 2],
        );
        let out = apply_redactions(&frame, &[Rect::new(1.0, 0.0, 1.0, 2.0)]);
        assert_eq!(out.rgba(1, 0), [0, 0, 0, 255]);
        assert_eq!(out.rgba(1, 1), [0, 0, 0, 255]);
        assert_eq!(out.rgba(0, 0), [0xAA; 4]);
        assert_eq!(out.rgba(2, 1), [0xAA; 4]);
        // Padding bytes are left alone.
        assert_eq!(&out.data[12..16], &[0xAA; 4]);
        assert_eq!(out.format, PixelFormat::Rgba8);
    }
}
