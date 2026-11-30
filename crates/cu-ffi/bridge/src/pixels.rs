//! Set-of-marks annotation and frame comparison.

use cu_core::{Frame, Rect, Result};
use cu_image::{Color, DiffOptions, Mark, MarkStyle};
use cu_observe::Observation;
use serde_json::{json, Value};

use crate::invalid;
use crate::options::{rect, Opts};

/// Most marks one overlay may draw; far above any real observation.
const MAX_MARKS: usize = 10_000;

fn check_frame(frame: &Frame, what: &str) -> Result<()> {
    let row = (frame.width as usize).checked_mul(4);
    let needed = match (frame.height as usize, row) {
        (_, None) => None,
        (0, Some(_)) => Some(0),
        (h, Some(row)) if frame.stride >= row => {
            frame.stride.checked_mul(h - 1).and_then(|n| n.checked_add(row))
        }
        _ => None,
    };
    match needed {
        Some(needed) if frame.data.len() >= needed && frame.width > 0 && frame.height > 0 => Ok(()),
        Some(_) if frame.width == 0 || frame.height == 0 => Err(invalid(format!("{what} is empty"))),
        _ => Err(invalid(format!("{what} has inconsistent geometry"))),
    }
}

fn color(value: &Value) -> Option<Color> {
    match value {
        Value::String(s) => {
            let hex = s.strip_prefix('#')?;
            if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            let alpha = if hex.len() == 8 { byte(6)? } else { 255 };
            Some(Color::rgba(byte(0)?, byte(2)?, byte(4)?, alpha))
        }
        Value::Array(parts) if parts.len() == 3 || parts.len() == 4 => {
            let byte = |v: &Value| v.as_u64().and_then(|n| u8::try_from(n).ok());
            let alpha = match parts.get(3) {
                Some(a) => byte(a)?,
                None => 255,
            };
            Some(Color::rgba(byte(&parts[0])?, byte(&parts[1])?, byte(&parts[2])?, alpha))
        }
        _ => None,
    }
}

fn style(value: &Value) -> Result<MarkStyle> {
    let mut o = Opts::new(value, "style")?;
    let mut style = MarkStyle::default();
    if let Some(thickness) = o.non_negative("thickness")? {
        style.thickness = thickness.min(64.0);
    }
    if let Some(scale) = o.u32("font_scale")? {
        if !(1..=16).contains(&scale) {
            return Err(invalid("`style.font_scale` must be in 1..=16"));
        }
        style.font_scale = Some(scale);
    }
    if let Some(alpha) = o.u32("fill_alpha")? {
        style.fill_alpha =
            u8::try_from(alpha).map_err(|_| invalid("`style.fill_alpha` must be in 0..=255"))?;
    }
    if let Some(palette) = o.get("palette") {
        let colors = palette
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 256)
            .and_then(|a| a.iter().map(color).collect::<Option<Vec<Color>>>())
            .ok_or_else(|| {
                invalid(
                    "`style.palette` must be a non-empty array of \"#rrggbb\" strings or [r, g, b] arrays",
                )
            })?;
        style.palette = colors;
    }
    o.finish()?;
    Ok(style)
}

fn draw(frame: &Frame, marks: &[Mark], style_json: &Value) -> Result<Frame> {
    check_frame(frame, "frame")?;
    let style = style(style_json)?;
    // cu-image clamps the tag of an off-frame mark to the nearest corner; a mark that shows
    // nothing of its element would only mislead, so those are dropped here.
    let visible: Vec<Mark> =
        marks.iter().filter(|m| m.rect.intersection(&frame.bounds).is_some()).cloned().collect();
    Ok(cu_image::annotate::draw_marks(frame, &visible, &style))
}

/// Draw a set-of-marks overlay on a copy of `frame`: an outline and a label tag per mark.
///
/// `marks` is an array of `{"rect": {x, y, width, height}, "label": "12"}` with rectangles
/// in global points (other keys are ignored, so the boxes an observation's overlay yields
/// can be passed straight in; a numeric `index` stands in for a missing label). `style` is
/// `{"thickness": 1.5, "font_scale": 2, "fill_alpha": 0, "palette": ["#e61928", [20,110,240]]}`,
/// all optional. Marks entirely outside the frame are not drawn. The result has the frame's size,
/// bounds and pixel format.
pub fn annotate(frame: &Frame, marks: &Value, style: &Value) -> Result<Frame> {
    let items = marks.as_array().ok_or_else(|| invalid("`marks` must be an array of {rect, label}"))?;
    if items.len() > MAX_MARKS {
        return Err(invalid(format!("too many marks ({}, at most {MAX_MARKS})", items.len())));
    }
    let mut parsed = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let rect: Rect = item.get("rect").and_then(rect).ok_or_else(|| {
            invalid(format!("`marks[{i}].rect` must be {{x, y, width, height}} of finite numbers"))
        })?;
        let label = match (item.get("label"), item.get("index")) {
            (Some(Value::String(s)), _) => s.clone(),
            (Some(Value::Number(n)), _) | (None | Some(Value::Null), Some(Value::Number(n))) => n.to_string(),
            (None | Some(Value::Null), None | Some(Value::Null)) => (i + 1).to_string(),
            _ => return Err(invalid(format!("`marks[{i}].label` must be a string or number"))),
        };
        if label.len() > 64 {
            return Err(invalid(format!("`marks[{i}].label` is longer than 64 bytes")));
        }
        parsed.push(Mark::new(rect, label));
    }
    draw(frame, &parsed, style)
}

/// [`annotate`] with the marks of an observation: every mark that has a frame is outlined
/// and tagged with its number, so a model can say "click 12" about the picture.
pub fn annotate_observation(frame: &Frame, observation: &Observation, style: &Value) -> Result<Frame> {
    let marks: Vec<Mark> = observation.overlay().into_iter().map(|b| Mark::new(b.rect, b.label)).collect();
    draw(frame, &marks, style)
}

/// A 64-bit hash of a frame's pixels (size, format and every visible byte; row padding and
/// metadata do not count), as 16 lowercase hex digits. Equal frames hash equal across
/// processes and languages.
pub fn content_hash_hex(frame: &Frame) -> String {
    format!("{:016x}", cu_image::diff::content_hash(frame))
}

/// Whether two frames show exactly the same pixels (same size and format required).
pub fn frames_equal(a: &Frame, b: &Frame) -> bool {
    cu_image::diff::frames_equal(a, b)
}

/// What changed between two frames of the same size and format.
///
/// `options`: `{"tile": 32, "tolerance": 0, "max_rects": 8, "merge_slack": 0.25}`, all
/// optional. Result:
///
/// ```json
/// {"identical": false, "changed_fraction": 0.01, "changed_tiles": 4, "total_tiles": 400,
///  "rects": [{"x": 0, "y": 0, "width": 64, "height": 32}],
///  "bounding": {"x": 0, "y": 0, "width": 64, "height": 32},
///  "bounds": {"x": 0.0, "y": 0.0, "width": 32.0, "height": 16.0}}
/// ```
///
/// `rects` and `bounding` are in pixels of the frames; `bounds` is `bounding` mapped to
/// global points through `b`. Frames of different size or format are
/// `Error::InvalidArgument`.
pub fn diff_frames(a: &Frame, b: &Frame, options: &Value) -> Result<Value> {
    check_frame(a, "first frame")?;
    check_frame(b, "second frame")?;
    let mut o = Opts::new(options, "diff")?;
    let mut diff_options = DiffOptions::default();
    if let Some(tile) = o.u32("tile")? {
        if !(1..=4096).contains(&tile) {
            return Err(invalid("`diff.tile` must be in 1..=4096"));
        }
        diff_options.tile = tile;
    }
    if let Some(tolerance) = o.u32("tolerance")? {
        diff_options.tolerance =
            u8::try_from(tolerance).map_err(|_| invalid("`diff.tolerance` must be in 0..=255"))?;
    }
    if let Some(max) = o.u32("max_rects")? {
        if !(1..=1024).contains(&max) {
            return Err(invalid("`diff.max_rects` must be in 1..=1024"));
        }
        diff_options.max_rects = max as usize;
    }
    if let Some(slack) = o.non_negative("merge_slack")? {
        diff_options.merge_slack = slack;
    }
    o.finish()?;
    let diff = cu_image::diff::diff(a, b, &diff_options)?;
    let pixel_rect =
        |r: &cu_image::PixelRect| json!({"x": r.x, "y": r.y, "width": r.width, "height": r.height});
    let bounds = diff.bounding.map(|r| {
        let origin = b.pixel_to_point(f64::from(r.x), f64::from(r.y));
        let (sx, sy) = (b.scale_x(), b.scale_y());
        let size = |pixels: u32, scale: f64| if scale > 0.0 { f64::from(pixels) / scale } else { 0.0 };
        json!({"x": origin.x, "y": origin.y, "width": size(r.width, sx), "height": size(r.height, sy)})
    });
    Ok(json!({
        "identical": diff.is_identical(),
        "changed_fraction": diff.changed_fraction(),
        "changed_tiles": diff.changed_tiles,
        "total_tiles": diff.total_tiles,
        "rects": diff.rects.iter().map(pixel_rect).collect::<Vec<_>>(),
        "bounding": diff.bounding.as_ref().map(pixel_rect),
        "bounds": bounds,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::PixelFormat;
    use cu_observe::ObserveOptions;

    fn frame() -> Frame {
        MockComputer::test_pattern(64, 48, Rect::new(0.0, 0.0, 32.0, 24.0))
    }

    #[test]
    fn annotate_draws_on_a_copy() {
        let original = frame();
        let marks = json!([{"rect": {"x": 4, "y": 4, "width": 12, "height": 8}, "label": "1"},
                           {"rect": {"x": 500, "y": 500, "width": 5, "height": 5}, "index": 7}]);
        let marked = annotate(&original, &marks, &Value::Null).unwrap();
        assert_eq!((marked.width, marked.height, marked.bounds), (64, 48, original.bounds));
        assert!(!frames_equal(&original, &marked));
        assert_eq!(content_hash_hex(&original), content_hash_hex(&frame()));
        assert_ne!(content_hash_hex(&original), content_hash_hex(&marked));
        assert_eq!(content_hash_hex(&marked).len(), 16);
        // Same input, same picture: the overlay is deterministic.
        let again = annotate(&original, &marks, &Value::Null).unwrap();
        assert_eq!(content_hash_hex(&marked), content_hash_hex(&again));
        let none = annotate(&original, &json!([]), &Value::Null).unwrap();
        assert!(frames_equal(&original, &none));
        let off = json!([{"rect": {"x": 500, "y": 500, "width": 5, "height": 5}, "label": "9"}]);
        assert!(frames_equal(&original, &annotate(&original, &off, &Value::Null).unwrap()));
    }

    #[test]
    fn annotate_rejects_hostile_input() {
        let f = frame();
        let ok = json!([{"rect": {"x": 0, "y": 0, "width": 1, "height": 1}}]);
        for (marks, style) in [
            (json!({}), Value::Null),
            (json!([{"label": "1"}]), Value::Null),
            (json!([{"rect": {"x": 0, "y": 0, "width": 1, "height": "1"}}]), Value::Null),
            (
                json!([{"rect": {"x": 0, "y": 0, "width": 1, "height": 1}, "label": "x".repeat(65)}]),
                Value::Null,
            ),
            (ok.clone(), json!({"palette": []})),
            (ok.clone(), json!({"palette": ["red"]})),
            (ok.clone(), json!({"palette": [[1, 2, 300]]})),
            (ok.clone(), json!({"font_scale": 0})),
            (ok.clone(), json!({"fill_alpha": 256})),
            (ok.clone(), json!({"colour": 1})),
        ] {
            assert_eq!(
                annotate(&f, &marks, &style).unwrap_err().code(),
                "invalid_argument",
                "{marks} {style}"
            );
        }
        let styled = json!({"thickness": 2, "font_scale": 1, "fill_alpha": 40, "palette": ["#ff0000", [0, 0, 255, 128]]});
        annotate(&f, &ok, &styled).unwrap();
        let empty = Frame::new(0, 0, 0, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 0.0, 0.0), Vec::new());
        assert!(annotate(&empty, &ok, &Value::Null).is_err());
    }

    #[test]
    fn observation_marks_become_an_overlay() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let obs = cu_observe::observe(&backend, &ObserveOptions::default());
        let shot = backend.screenshot().unwrap();
        let marked = annotate_observation(&shot, &obs, &Value::Null).unwrap();
        let diff = diff_frames(&shot, &marked, &Value::Null).unwrap();
        assert_eq!(diff["identical"], false);
        assert!(diff["changed_fraction"].as_f64().unwrap() > 0.0);
        assert!(diff["bounds"]["width"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn diff_reports_pixels_and_points() {
        let a = frame();
        let same = diff_frames(&a, &frame(), &Value::Null).unwrap();
        assert_eq!(same["identical"], true);
        assert!(same["bounding"].is_null() && same["bounds"].is_null());
        assert_eq!(same["rects"].as_array().unwrap().len(), 0);

        let mut data = a.data.to_vec();
        data[0] ^= 0xff;
        let b = Frame::new(a.width, a.height, a.stride, a.format, a.bounds, data);
        let diff = diff_frames(&a, &b, &json!({"tile": 16})).unwrap();
        assert_eq!(diff["changed_tiles"], 1);
        assert_eq!(diff["bounding"], json!({"x": 0, "y": 0, "width": 16, "height": 16}));
        assert_eq!(diff["bounds"], json!({"x": 0.0, "y": 0.0, "width": 8.0, "height": 8.0}));

        let other = MockComputer::test_pattern(32, 48, Rect::new(0.0, 0.0, 16.0, 24.0));
        assert_eq!(diff_frames(&a, &other, &Value::Null).unwrap_err().code(), "invalid_argument");
        for bad in
            [json!({"tile": 0}), json!({"tolerance": 256}), json!({"max_rects": 0}), json!({"tiles": 1})]
        {
            assert_eq!(diff_frames(&a, &b, &bad).unwrap_err().code(), "invalid_argument", "{bad}");
        }
    }
}
