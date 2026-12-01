//! Screenshots, displays and OCR.

use std::io::IsTerminal;

use cu_core::{Action, CaptureOptions, CaptureTarget, Error, Frame, Result, TextRegion};
use cu_image::{EncodeOptions, Encoder, Fit};
use serde_json::{json, Value};

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::{num, rect, Out};
use crate::parse;

/// The capture target named by `--window`, `--display` or `--region`.
pub fn capture_target(p: &Parsed) -> Result<CaptureTarget> {
    let given = ["window", "display", "region"].iter().filter(|k| p.get(k).is_some()).count();
    if given > 1 {
        return Err(Error::InvalidArgument("give at most one of --window, --display, --region".into()));
    }
    Ok(if let Some(w) = p.get("window") {
        CaptureTarget::Window(parse::window_id(w)?)
    } else if let Some(d) = p.get("display") {
        CaptureTarget::Display(parse::display_id(d)?)
    } else if let Some(r) = p.get("region") {
        CaptureTarget::Region(parse::rect(r)?)
    } else {
        CaptureTarget::MainDisplay
    })
}

fn encode_options(p: &Parsed) -> Result<EncodeOptions> {
    let quality = p.num::<u8>("quality")?.unwrap_or(80).clamp(1, 100);
    let mut options = match p.get("format").map(str::to_ascii_lowercase).as_deref() {
        None | Some("png") => EncodeOptions::png(),
        Some("jpeg") | Some("jpg") => EncodeOptions::jpeg(quality),
        Some("qoi") => EncodeOptions::qoi(),
        Some("webp") => EncodeOptions::webp(),
        Some(other) => return Err(Error::InvalidArgument(format!("unknown image format {other:?}"))),
    };
    if let Some(max) = p.num::<u32>("max-dim")? {
        if max == 0 {
            return Err(Error::InvalidArgument("--max-dim must be positive".into()));
        }
        options = options.with_fit(Fit::max_dimension(max));
    }
    Ok(options)
}

pub fn screenshot(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let options = encode_options(p)?;
    let capture = CaptureOptions {
        target: capture_target(p)?,
        max_dimension: p.num::<u32>("max-dim")?,
        show_cursor: p.has("cursor"),
        max_age_ms: 0,
    };
    let output = p.get("output");
    let to_stdout = output == Some("-");
    let to_terminal =
        output.is_none() && !ctx.g.json && !ctx.session && !p.has("base64") && !p.has("data-url");
    if to_terminal && std::io::stdout().is_terminal() {
        return Err(Error::InvalidArgument(
            "refusing to write an image to a terminal; use -o PATH, --base64 or --json".into(),
        ));
    }
    let frame = ctx.backend()?.screen.capture(&capture)?;
    let mut encoder = Encoder::new();
    let encoded = encoder.encode(&frame, &options)?;
    let info = encoded.info;
    let bytes = encoded.bytes;
    let mut value = json!({
        "format": info.format.mime(),
        "width": info.width,
        "height": info.height,
        "bytes": bytes.len(),
        "bounds": info.bounds,
        "scale": if info.bounds.width > 0.0 { f64::from(info.width) / info.bounds.width } else { 1.0 },
        "sequence": frame.sequence,
    });
    let summary = format!(
        "{}x{} {} ({} bytes) of {}",
        info.width,
        info.height,
        info.format.mime(),
        bytes.len(),
        rect(&info.bounds)
    );
    let map = value.as_object_mut().expect("object");
    match output {
        Some(path) if !to_stdout => {
            crate::output::write_private(path, bytes)?;
            map.insert("path".into(), json!(path));
            Ok(Out::new(value, format!("{path}: {summary}")))
        }
        _ if p.has("data-url") => {
            let url = cu_image::base64::data_url(info.format.mime(), bytes);
            map.insert("data_url".into(), json!(url));
            Ok(Out::new(value, url))
        }
        _ if p.has("base64") || ((ctx.g.json || ctx.session) && !to_stdout) => {
            let b64 = cu_image::base64::encode(bytes);
            map.insert("base64".into(), json!(b64));
            Ok(Out::new(value, b64))
        }
        _ => {
            let raw = bytes.to_vec();
            Ok(Out { value, text: summary, raw: Some(raw) })
        }
    }
}

pub fn displays(ctx: &mut Ctx, _p: &Parsed) -> Result<Out> {
    let displays = ctx.backend()?.screen.displays()?;
    let text = displays
        .iter()
        .map(|d| {
            format!(
                "{}{}  {}  @{}x{}",
                d.id.0,
                if d.is_main { " (main)" } else { "" },
                rect(&d.bounds),
                num(d.scale),
                d.name.as_deref().map(|n| format!("  {n:?}")).unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text =
        if displays.is_empty() { "no active displays (asleep or headless?)".to_string() } else { text };
    Ok(Out::new(json!({ "displays": displays }), text))
}

fn capture_for_ocr(ctx: &mut Ctx, p: &Parsed) -> Result<Frame> {
    ctx.backend()?.screen.capture(&CaptureOptions::target(capture_target(p)?))
}

fn region_line(r: &TextRegion) -> String {
    format!("{:?} @{} ({:.2})", r.text, rect(&r.bounds), r.confidence)
}

pub fn ocr(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let min = p.num::<f32>("min-confidence")?.unwrap_or(0.0);
    let frame = capture_for_ocr(ctx, p)?;
    let mut regions = ctx.backend()?.recognize_text(&frame)?;
    regions.retain(|r| r.confidence >= min);
    let text = regions.iter().map(region_line).collect::<Vec<_>>().join("\n");
    Ok(Out::new(json!({ "regions": regions, "bounds": frame.bounds }), text))
}

/// Text matches ranked best first: exact matches, then the shortest containing text.
pub fn match_text<'a>(
    regions: &'a [TextRegion],
    query: &str,
    exact: bool,
    case: bool,
) -> Vec<&'a TextRegion> {
    let norm = |s: &str| if case { s.trim().to_string() } else { s.trim().to_lowercase() };
    let q = norm(query);
    let mut hits: Vec<(bool, usize, &TextRegion)> = regions
        .iter()
        .filter_map(|r| {
            let t = norm(&r.text);
            let whole = t == q;
            (whole || (!exact && t.contains(&q))).then_some((!whole, t.len(), r))
        })
        .collect();
    hits.sort_by_key(|&(partial, len, _)| (partial, len));
    hits.into_iter().map(|(_, _, r)| r).collect()
}

fn match_value(r: &TextRegion) -> Value {
    json!({ "text": r.text, "bounds": r.bounds, "center": r.bounds.center(), "confidence": r.confidence })
}

pub fn find_text(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let query = p.arg(0);
    let frame = capture_for_ocr(ctx, p)?;
    let regions = ctx.backend()?.recognize_text(&frame)?;
    let hits = match_text(&regions, query, p.has("exact"), p.has("case-sensitive"));
    let Some(best) = hits.first() else {
        return Err(Error::NotFound(format!("no text on screen matches {query:?}")));
    };
    let shown: Vec<&TextRegion> = if p.has("all") { hits.clone() } else { vec![best] };
    let text = shown
        .iter()
        .map(|r| {
            let c = r.bounds.center();
            format!("{},{}  {}", num(c.x), num(c.y), region_line(r))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let matches: Vec<Value> = shown.iter().map(|r| match_value(r)).collect();
    if !p.has("click") {
        return Ok(Out::new(json!({ "matches": matches, "clicked": false }), text));
    }
    let click = Action::click(best.bounds.center());
    crate::cmd::act::around(ctx, p, None, |backend| {
        backend.perform(&click)?;
        Ok(Out::new(json!({ "matches": matches, "clicked": true }), text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;

    #[test]
    fn text_matching_ranks_exact_first() {
        let r =
            |t: &str| TextRegion { text: t.into(), bounds: Rect::new(0.0, 0.0, 1.0, 1.0), confidence: 1.0 };
        let regions = [r("Save As..."), r("save"), r("Unsaved changes")];
        let hits = match_text(&regions, "Save", false, false);
        assert_eq!(
            hits.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            ["save", "Save As...", "Unsaved changes"]
        );
        assert_eq!(match_text(&regions, "Save", true, true).len(), 0);
        assert_eq!(match_text(&regions, "save", true, true).len(), 1);
    }
}
