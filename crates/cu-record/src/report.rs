//! Human-readable step reports in Markdown and HTML.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use cu_core::{Action, Frame, MouseButton, Point};

use crate::codec::encode_png_rgba;
use crate::error::Result;
use crate::event::{Call, Event, EventKind, FrameRef, Outcome, Ret};
use crate::hash::ContentHash;
use crate::stats::fmt_dur;
use crate::trajectory::Trajectory;

/// Report settings.
#[derive(Debug, Clone)]
pub struct ReportOptions {
    /// Defaults to the header title.
    pub title: Option<String>,
    /// Include screen thumbnails (the latest frame before each action, when it changed).
    pub thumbnails: bool,
    /// Longest thumbnail side in pixels.
    pub thumbnail_max: u32,
    /// List observation calls too, not just actions and annotations.
    pub include_observations: bool,
    /// Include the latency table.
    pub include_stats: bool,
}

impl Default for ReportOptions {
    fn default() -> Self {
        ReportOptions {
            title: None,
            thumbnails: true,
            thumbnail_max: 320,
            include_observations: false,
            include_stats: true,
        }
    }
}

fn pt(p: Point) -> String {
    format!("({}, {})", trim_f(p.x), trim_f(p.y))
}

fn trim_f(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v:.1}")
    }
}

fn button(b: MouseButton) -> String {
    match b {
        MouseButton::Left => "left".into(),
        MouseButton::Right => "right".into(),
        MouseButton::Middle => "middle".into(),
        MouseButton::Other(n) => format!("button {n}"),
    }
}

fn quote(s: &str) -> String {
    let short: String = s.chars().take(80).collect();
    let ell = if short.len() < s.len() { "…" } else { "" };
    format!("{short:?}{ell}")
}

/// A one-line description of a call, e.g. `click left at (400, 352)`.
pub fn describe_call(call: &Call) -> String {
    let click = |at: Option<Point>, b: MouseButton, count: u8, mods: cu_core::Modifiers| {
        let mut s = match count {
            2 => "double-click".to_string(),
            3 => "triple-click".to_string(),
            _ => "click".to_string(),
        };
        if b != MouseButton::Left {
            s = format!("{} {s}", button(b));
        }
        if !mods.is_empty() {
            let chord = cu_core::KeyChord::new(cu_core::Key::Char('x'), mods).to_string();
            s = format!("{} {s}", chord.trim_end_matches("+x"));
        }
        match at {
            Some(p) => format!("{s} at {}", pt(p)),
            None => format!("{s} at cursor"),
        }
    };
    match call {
        Call::Perform { action } => match action {
            Action::MouseMove { to } => format!("move to {}", pt(*to)),
            Action::Click { at, button, count, modifiers } => click(*at, *button, *count, *modifiers),
            Action::MouseDown { at, button: b } => {
                format!("{} down at {}", button(*b), at.map_or("cursor".into(), pt))
            }
            Action::MouseUp { at, button: b } => {
                format!("{} up at {}", button(*b), at.map_or("cursor".into(), pt))
            }
            Action::Drag { path, .. } => match (path.first(), path.last()) {
                (Some(a), Some(b)) => format!("drag {} → {}", pt(*a), pt(*b)),
                _ => "drag (empty)".into(),
            },
            Action::Scroll { at, dx, dy } => {
                format!(
                    "scroll ({}, {}){}",
                    trim_f(*dx),
                    trim_f(*dy),
                    at.map_or(String::new(), |p| format!(" at {}", pt(p)))
                )
            }
            Action::TypeText { text } => format!("type {}", quote(text)),
            Action::Key { chord } => format!("key {chord}"),
            Action::KeyDown { key } => format!("key down {key}"),
            Action::KeyUp { key } => format!("key up {key}"),
            Action::Wait { ms } => format!("wait {ms}ms"),
            Action::Press { element, action } => {
                format!("press {element}{}", action.as_ref().map_or(String::new(), |a| format!(" ({a})")))
            }
            Action::SetValue { element, value } => format!("set {element} = {}", quote(value)),
            Action::Focus { element } => format!("focus {element}"),
            other => format!("{} {}", other.kind(), serde_json::to_string(other).unwrap_or_default()),
        },
        Call::Click { at, button, count, modifiers } => click(Some(*at), *button, *count, *modifiers),
        Call::PerformAction { id, action } => format!("press {id} ({action})"),
        Call::SetValue { id, value } => format!("set {id} = {}", quote(value)),
        Call::Focus { id } => format!("focus {id}"),
        Call::Launch { app } => format!("launch {app}"),
        Call::Activate { pid } => format!("activate pid {pid}"),
        Call::Quit { pid } => format!("quit pid {pid}"),
        Call::FocusWindow { id } => format!("focus window {}", id.0),
        Call::Open { target } => format!("open {target}"),
        Call::Hide { pid } => format!("hide pid {pid}"),
        Call::Unhide { pid } => format!("unhide pid {pid}"),
        Call::ElementPid { id } => format!("pid of {id}"),
        Call::Capture { options } => format!("capture {:?}", options.target),
        Call::Tree { options } => format!("tree {:?}", options.target),
        Call::ElementAt { point } => format!("element at {}", pt(*point)),
        Call::Element { id } => format!("element {id}"),
        Call::Recognize { .. } => "recognize text".into(),
        other => match other.to_action() {
            Some(a) => describe_call(&Call::Perform { action: a }),
            None => other.op().replace('_', " "),
        },
    }
}

fn describe_result(o: &Outcome) -> String {
    match o {
        Outcome::Ok(Ret::Unit) => "ok".into(),
        Outcome::Ok(Ret::Frame(f)) => format!("{}x{} frame", f.width, f.height),
        Outcome::Ok(Ret::Tree(t)) => format!("{} nodes ({})", t.nodes, t.app_name),
        Outcome::Ok(Ret::Element(e)) => format!("{} {}", e.role, e.label().map(quote).unwrap_or_default()),
        Outcome::Ok(Ret::Text(t)) => format!("{} text regions", t.len()),
        Outcome::Ok(Ret::Windows(w)) => format!("{} windows", w.len()),
        Outcome::Ok(Ret::Apps(a)) => format!("{} apps", a.len()),
        Outcome::Ok(Ret::App(a)) => a.name.clone(),
        Outcome::Ok(Ret::Pid(p)) => format!("pid {p}"),
        Outcome::Ok(Ret::Point(p)) => pt(*p),
        Outcome::Ok(Ret::Bool(b)) => b.to_string(),
        Outcome::Ok(Ret::Displays(d)) => format!("{} displays", d.len()),
        Outcome::Ok(Ret::MaybePid(p)) => p.map_or("no pid".into(), |p| format!("pid {p}")),
        Outcome::Err(e) => format!("error {}: {}", e.code, e.message),
    }
}

/// Downscale with box filtering (each output pixel averages its source block) to RGBA.
pub(crate) fn thumbnail(f: &Frame, max: u32) -> (u32, u32, Vec<u8>) {
    let scale = (f64::from(max) / f64::from(f.width.max(f.height).max(1))).min(1.0);
    let w = ((f64::from(f.width) * scale).round() as u32).max(1);
    let h = ((f64::from(f.height) * scale).round() as u32).max(1);
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        let y0 = (u64::from(y) * u64::from(f.height) / u64::from(h)) as u32;
        let y1 = ((u64::from(y + 1) * u64::from(f.height) / u64::from(h)) as u32).max(y0 + 1).min(f.height);
        for x in 0..w {
            let x0 = (u64::from(x) * u64::from(f.width) / u64::from(w)) as u32;
            let x1 = ((u64::from(x + 1) * u64::from(f.width) / u64::from(w)) as u32).max(x0 + 1).min(f.width);
            let mut acc = [0u32; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = f.rgba(sx, sy);
                    for k in 0..4 {
                        acc[k] += u32::from(p[k]);
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            out.extend(acc.iter().map(|&a| (a / n.max(1)) as u8));
        }
    }
    (w, h, out)
}

pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

pub(crate) fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn md_escape(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// One rendered row of the report.
enum Item<'a> {
    Step { title: String, success: Option<bool> },
    StepEnd { success: Option<bool>, note: Option<String> },
    Text { kind: &'static str, text: String },
    Call { t: String, desc: String, result: String, ok: bool, dur: String, frame: Option<&'a FrameRef> },
}

fn items<'a>(t: &'a Trajectory, opts: &ReportOptions) -> Vec<Item<'a>> {
    let mut out = Vec::new();
    let mut latest: Option<&FrameRef> = None;
    let mut shown: Option<ContentHash> = None;
    let note_frame = |ev: &'a Event, latest: &mut Option<&'a FrameRef>| match &ev.kind {
        EventKind::Frame(f) if f.frame.stored => *latest = Some(&f.frame),
        EventKind::Call(c) => {
            if let Outcome::Ok(Ret::Frame(f)) = &c.result {
                if f.stored {
                    *latest = Some(f);
                }
            }
        }
        _ => {}
    };
    for ev in &t.events {
        // Before-frames belong to the action that follows them.
        note_frame(ev, &mut latest);
        let secs = format!("{:.3}s", ev.t_us as f64 / 1e6);
        match &ev.kind {
            EventKind::StepBegin { step, label } => out.push(Item::Step {
                title: match label {
                    Some(l) => format!("Step {step}: {l}"),
                    None => format!("Step {step}"),
                },
                success: None,
            }),
            EventKind::StepEnd { success, note, .. } => {
                out.push(Item::StepEnd { success: *success, note: note.clone() })
            }
            EventKind::Reasoning { text } => out.push(Item::Text { kind: "reasoning", text: text.clone() }),
            EventKind::Note { text, tag } => out.push(Item::Text {
                kind: "note",
                text: match tag {
                    Some(tag) => format!("[{tag}] {text}"),
                    None => text.clone(),
                },
            }),
            EventKind::Error { source, error } => out.push(Item::Text {
                kind: "error",
                text: format!("{source}: {} {}", error.code, error.message),
            }),
            EventKind::Dropped { frames } => {
                out.push(Item::Text { kind: "note", text: format!("recorder dropped {frames} frames") })
            }
            EventKind::Call(c) if c.call.is_action() || opts.include_observations => {
                let frame = if c.call.is_action() && opts.thumbnails {
                    latest.filter(|f| f.hash != shown).inspect(|f| shown = f.hash)
                } else {
                    None
                };
                out.push(Item::Call {
                    t: secs,
                    desc: describe_call(&c.call),
                    result: describe_result(&c.result),
                    ok: c.result.is_ok(),
                    dur: fmt_dur(std::time::Duration::from_micros(c.dur_us)),
                    frame,
                });
            }
            _ => {}
        }
    }
    // Attach step outcomes to their headings.
    let mut open: Option<usize> = None;
    for i in 0..out.len() {
        match out[i] {
            Item::Step { .. } => open = Some(i),
            Item::StepEnd { success, .. } => {
                if let Some(Item::Step { success: s, .. }) = open.and_then(|j| out.get_mut(j)) {
                    *s = success;
                }
            }
            _ => {}
        }
    }
    out
}

fn verdict(s: Option<bool>) -> &'static str {
    match s {
        Some(true) => " ✅",
        Some(false) => " ❌",
        None => "",
    }
}

impl Trajectory {
    fn thumb_png(&self, f: &FrameRef, max: u32) -> Option<Vec<u8>> {
        let frame = self.frame(f).ok()?;
        let (w, h, rgba) = thumbnail(&frame, max);
        Some(encode_png_rgba(w, h, &rgba))
    }

    fn report_title(&self, opts: &ReportOptions) -> String {
        opts.title.clone().or_else(|| self.header.title.clone()).unwrap_or_else(|| "Trajectory report".into())
    }

    /// Render a Markdown report. Thumbnails are referenced as `frames/<hash>.png`; use
    /// [`write_markdown_report`](Self::write_markdown_report) to also write those files.
    pub fn to_markdown(&self, opts: &ReportOptions) -> String {
        self.markdown_with(opts, &mut |_| true)
    }

    fn markdown_with(&self, opts: &ReportOptions, have_thumb: &mut dyn FnMut(&FrameRef) -> bool) -> String {
        let mut md = String::new();
        let s = self.summary();
        let _ = writeln!(md, "# {}\n", self.report_title(opts));
        let _ = writeln!(
            md,
            "- **Duration:** {}\n- **Calls:** {} ({} actions, {} observations), **errors:** {}\n- **Steps:** {}\n- **Frames:** {} unique, {} stored\n- **Ended cleanly:** {}\n",
            fmt_dur(s.duration),
            s.calls,
            s.actions,
            s.observations,
            s.errors,
            s.steps,
            s.unique_frames,
            s.stored_frames,
            if s.clean_end { "yes" } else { "no" }
        );
        if opts.include_stats {
            let st = self.stats();
            let _ = writeln!(md, "## Latency\n\n| op | count | errors | p50 | p90 | p99 | max |\n|---|---:|---:|---:|---:|---:|---:|");
            for (op, l) in &st.per_op {
                let _ = writeln!(
                    md,
                    "| {op} | {} | {} | {} | {} | {} | {} |",
                    l.count,
                    l.errors,
                    fmt_dur(l.p50),
                    fmt_dur(l.p90),
                    fmt_dur(l.p99),
                    fmt_dur(l.max)
                );
            }
            let _ = writeln!(
                md,
                "\nTime in actions {}, observations {}, idle (thinking) {}.\n",
                fmt_dur(st.action_time),
                fmt_dur(st.observation_time),
                fmt_dur(st.idle_time)
            );
        }
        let _ = writeln!(md, "## Timeline\n");
        for item in items(self, opts) {
            match item {
                Item::Step { title, success } => {
                    let _ = writeln!(md, "\n### {title}{}\n", verdict(success));
                }
                Item::StepEnd { note: Some(n), .. } => {
                    let _ = writeln!(md, "_{}_\n", md_escape(&n));
                }
                Item::StepEnd { .. } => {}
                Item::Text { kind, text } => {
                    let _ = writeln!(md, "> **{kind}:** {}\n", md_escape(&text));
                }
                Item::Call { t, desc, result, ok, dur, frame } => {
                    if let Some(f) = frame.filter(|f| have_thumb(f)) {
                        let _ = writeln!(md, "![screen before]({})\n", thumb_name(f));
                    }
                    let mark = if ok { "" } else { " **(failed)**" };
                    let _ = writeln!(
                        md,
                        "- `{t}` **{}** — {} ({dur}){mark}",
                        md_escape(&desc),
                        md_escape(&result)
                    );
                }
            }
        }
        md
    }

    /// Write `report.md` plus PNG thumbnails under `dir/frames/`. Returns the report path. On
    /// Unix, directories it creates are `0700` and the files `0600`; symlinks planted at those
    /// names are refused rather than written through.
    pub fn write_markdown_report(&self, dir: impl AsRef<Path>, opts: &ReportOptions) -> Result<PathBuf> {
        let dir = dir.as_ref();
        crate::fsio::create_dir_all_private(&dir.join("frames"))?;
        let mut written = HashSet::new();
        let mut err = None;
        let md = self.markdown_with(opts, &mut |f| {
            let Some(h) = f.hash else { return false };
            if written.contains(&h) {
                return true;
            }
            match self.thumb_png(f, opts.thumbnail_max) {
                Some(png) => match crate::fsio::write_owned(&dir.join(thumb_name(f)), &png) {
                    Ok(()) => {
                        written.insert(h);
                        true
                    }
                    Err(e) => {
                        err.get_or_insert(e);
                        false
                    }
                },
                None => false,
            }
        });
        if let Some(e) = err {
            return Err(e.into());
        }
        let path = dir.join("report.md");
        crate::fsio::write_owned(&path, md.as_bytes())?;
        Ok(path)
    }

    /// Render a self-contained HTML report (thumbnails inlined as PNG data URIs).
    pub fn to_html(&self, opts: &ReportOptions) -> String {
        let title = html_escape(&self.report_title(opts));
        let s = self.summary();
        let mut h = String::new();
        let _ = write!(
            h,
            "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title><style>\
:root{{--bg:#fff;--fg:#1d1d1f;--muted:#6e6e73;--line:#e5e5ea;--bad:#c62828;--card:#f5f5f7}}\
@media (prefers-color-scheme:dark){{:root{{--bg:#1c1c1e;--fg:#f5f5f7;--muted:#a1a1a6;--line:#3a3a3c;--bad:#ff6b6b;--card:#2c2c2e}}}}\
body{{background:var(--bg);color:var(--fg);font:14px/1.5 -apple-system,system-ui,sans-serif;max-width:960px;margin:0 auto;padding:16px}}\
h1{{font-size:22px}}h2{{font-size:17px;margin-top:28px}}h3{{font-size:15px;margin:24px 0 8px;padding-top:8px;border-top:1px solid var(--line)}}\
table{{border-collapse:collapse;width:100%;font-variant-numeric:tabular-nums}}td,th{{padding:3px 8px;border-bottom:1px solid var(--line);text-align:right}}td:first-child,th:first-child{{text-align:left}}\
.call{{display:flex;gap:12px;padding:3px 0}}.t{{color:var(--muted);font-family:ui-monospace,monospace;min-width:72px}}.bad{{color:var(--bad)}}\
.text{{background:var(--card);border-radius:6px;padding:6px 10px;margin:6px 0;white-space:pre-wrap}}.kind{{font-weight:600;color:var(--muted);margin-right:6px}}\
img{{max-width:100%;border:1px solid var(--line);border-radius:4px;margin:6px 0}}.wrap{{overflow-x:auto}}\
</style></head><body><h1>{title}</h1>"
        );
        let _ = write!(
            h,
            "<p>{} · {} calls ({} actions, {} observations) · {} errors · {} steps · {} unique frames{}</p>",
            fmt_dur(s.duration),
            s.calls,
            s.actions,
            s.observations,
            s.errors,
            s.steps,
            s.unique_frames,
            if s.clean_end { "" } else { " · <span class=\"bad\">no end marker</span>" }
        );
        if opts.include_stats {
            let st = self.stats();
            h.push_str("<h2>Latency</h2><div class=\"wrap\"><table><tr><th>op</th><th>count</th><th>errors</th><th>p50</th><th>p90</th><th>p99</th><th>max</th></tr>");
            for (op, l) in &st.per_op {
                let _ = write!(
                    h,
                    "<tr><td>{op}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    l.count,
                    l.errors,
                    fmt_dur(l.p50),
                    fmt_dur(l.p90),
                    fmt_dur(l.p99),
                    fmt_dur(l.max)
                );
            }
            let _ = write!(
                h,
                "</table></div><p>Time in actions {}, observations {}, idle (thinking) {}.</p>",
                fmt_dur(st.action_time),
                fmt_dur(st.observation_time),
                fmt_dur(st.idle_time)
            );
        }
        h.push_str("<h2>Timeline</h2>");
        for item in items(self, opts) {
            match item {
                Item::Step { title, success } => {
                    let _ = write!(h, "<h3>{}{}</h3>", html_escape(&title), verdict(success));
                }
                Item::StepEnd { note: Some(n), .. } => {
                    let _ = write!(h, "<p><em>{}</em></p>", html_escape(&n));
                }
                Item::StepEnd { .. } => {}
                Item::Text { kind, text } => {
                    let _ = write!(
                        h,
                        "<div class=\"text\"><span class=\"kind\">{kind}</span>{}</div>",
                        html_escape(&text)
                    );
                }
                Item::Call { t, desc, result, ok, dur, frame } => {
                    if let Some(png) = frame.and_then(|f| self.thumb_png(f, opts.thumbnail_max)) {
                        let _ = write!(
                            h,
                            "<img alt=\"screen before\" src=\"data:image/png;base64,{}\">",
                            base64(&png)
                        );
                    }
                    let _ = write!(
                        h,
                        "<div class=\"call\"><span class=\"t\">{t}</span><span><b>{}</b> — <span{}>{}</span> ({dur})</span></div>",
                        html_escape(&desc),
                        if ok { "" } else { " class=\"bad\"" },
                        html_escape(&result)
                    );
                }
            }
        }
        h.push_str("</body></html>\n");
        h
    }
}

fn thumb_name(f: &FrameRef) -> String {
    format!("frames/{}.png", f.hash.map(|h| h.to_hex()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_known() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    /// The report's dependency-free encoder must agree byte for byte with cu-image's SIMD one
    /// (and decode with it), across every padding case and the SIMD block boundaries.
    #[test]
    fn base64_agrees_with_cu_image() {
        let data: Vec<u8> = (0..4099u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for n in (0..70).chain([255, 256, 257, 1023, 1024, 1025, 4096, 4097, 4098, 4099]) {
            let ours = base64(&data[..n]);
            assert_eq!(ours, cu_image::base64::encode(&data[..n]), "length {n}");
            assert_eq!(cu_image::base64::decode(&ours).unwrap(), &data[..n]);
        }
    }

    #[test]
    fn thumbnails_average() {
        // 4x2 frame: left half white, right half black; 2x1 thumbnail.
        let mut data = Vec::new();
        for _ in 0..2 {
            data.extend_from_slice(&[255; 8]);
            data.extend_from_slice(&[0, 0, 0, 255, 0, 0, 0, 255]);
        }
        let f = Frame::new(4, 2, 16, cu_core::PixelFormat::Rgba8, cu_core::Rect::default(), data);
        let (w, h, px) = thumbnail(&f, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(px, [255, 255, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn descriptions() {
        let c = Call::Perform { action: Action::double_click(Point::new(1.0, 2.5)) };
        assert_eq!(describe_call(&c), "double-click at (1, 2.5)");
        let c = Call::Click {
            at: Point::new(3.0, 4.0),
            button: MouseButton::Right,
            count: 1,
            modifiers: cu_core::Modifiers::CMD,
        };
        assert_eq!(describe_call(&c), "cmd right click at (3, 4)");
        assert_eq!(describe_call(&Call::TypeText { text: "hi".into() }), "type \"hi\"");
        assert_eq!(describe_call(&Call::Windows), "windows");
    }
}
