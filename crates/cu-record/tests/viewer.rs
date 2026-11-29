//! The HTML viewer: well-formed, self-contained, safe against hostile recorded text.

mod common;

use std::collections::HashSet;

use cu_core::{mock::MockComputer, Action, Key, KeyChord, MouseButton, Point};
use cu_record::{Header, RecordOptions, RecordingBackend, Redaction, Sink, Trajectory, ViewerOptions};
use serde_json::Value;

const VOID: &[&str] = &["meta", "img", "br", "hr", "input", "link", "base"];
const RAW_TEXT: &[&str] = &["script", "style"];

#[derive(Debug)]
struct Tag {
    name: String,
    attrs: Vec<(String, String)>,
}

/// A strict little HTML checker: every element closed in order, every attribute quoted, text
/// and attribute values free of raw markup characters, no comments. Returns the start tags.
fn check_html(html: &str) -> Result<Vec<Tag>, String> {
    let rest = html.strip_prefix("<!doctype html>").ok_or("missing doctype")?;
    let mut tags = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut i = html.len() - rest.len();
    let entity_ok = |text: &str, what: &str| -> Result<(), String> {
        let mut t = text;
        while let Some(k) = t.find('&') {
            t = &t[k..];
            match ["&amp;", "&lt;", "&gt;", "&quot;"].iter().find(|e| t.starts_with(**e)) {
                Some(e) => t = &t[e.len()..],
                None => return Err(format!("bare & in {what}: {:?}", &t[..t.len().min(30)])),
            }
        }
        Ok(())
    };
    while i < html.len() {
        let Some(lt) = html[i..].find('<') else {
            if !html[i..].trim().is_empty() {
                return Err("text after the last tag".into());
            }
            break;
        };
        let text = &html[i..i + lt];
        if text.contains('>') {
            return Err(format!("raw > in text: {text:?}"));
        }
        entity_ok(text, "text")?;
        i += lt;
        if html[i..].starts_with("<!--") {
            return Err("comment".into());
        }
        let gt = html[i..].find('>').ok_or("unterminated tag")?;
        let inner = &html[i + 1..i + gt];
        i += gt + 1;
        if let Some(name) = inner.strip_prefix('/') {
            let top = stack.pop().ok_or_else(|| format!("</{name}> with nothing open"))?;
            if top != name {
                return Err(format!("</{name}> closes <{top}>"));
            }
            continue;
        }
        let name_end = inner.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(inner.len());
        let name = inner[..name_end].to_string();
        if name.is_empty() || name != name.to_ascii_lowercase() {
            return Err(format!("bad tag name in <{inner}>"));
        }
        let mut attrs = Vec::new();
        let mut a = inner[name_end..].trim_start();
        while !a.is_empty() {
            let eq = a.find('=').ok_or_else(|| format!("attribute without a value in <{name}>: {a:?}"))?;
            let key = a[..eq].to_string();
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
                return Err(format!("bad attribute name {key:?} in <{name}>"));
            }
            let v = a[eq + 1..]
                .strip_prefix('"')
                .ok_or_else(|| format!("unquoted attribute {key} in <{name}>"))?;
            let close = v.find('"').ok_or_else(|| format!("unterminated attribute {key} in <{name}>"))?;
            let value = &v[..close];
            if value.contains('<') {
                return Err(format!("raw < in attribute {key}"));
            }
            entity_ok(value, "attribute")?;
            attrs.push((key, value.to_string()));
            a = v[close + 1..].trim_start();
        }
        if RAW_TEXT.contains(&name.as_str()) {
            let close = format!("</{name}>");
            let end = html[i..].find(&close).ok_or_else(|| format!("unterminated <{name}>"))?;
            let body = &html[i..i + end];
            if body.to_ascii_lowercase().contains("<!--") || body.to_ascii_lowercase().contains("<script") {
                return Err(format!("<{name}> body contains markup that changes how it is parsed"));
            }
            i += end + close.len();
        } else if !VOID.contains(&name.as_str()) {
            stack.push(name.clone());
        }
        tags.push(Tag { name, attrs });
    }
    if !stack.is_empty() {
        return Err(format!("unclosed: {stack:?}"));
    }
    for one in ["html", "head", "body", "title", "main"] {
        if tags.iter().filter(|t| t.name == one).count() != 1 {
            return Err(format!("expected exactly one <{one}>"));
        }
    }
    let mut ids = HashSet::new();
    for t in &tags {
        for (k, v) in &t.attrs {
            if k == "id" && !ids.insert(v.clone()) {
                return Err(format!("duplicate id {v}"));
            }
        }
    }
    Ok(tags)
}

/// Nothing in the document can cause a network request.
fn assert_offline(html: &str, tags: &[Tag]) {
    for needle in [
        "http:",
        "https:",
        "ftp:",
        "ws:",
        "wss:",
        "//",
        "url(",
        "@import",
        "<link",
        "<iframe",
        "<object",
        "<embed",
        "<form",
        "fetch(",
        "XMLHttpRequest",
        "WebSocket",
        "EventSource",
        "sendBeacon",
        "import(",
        "innerHTML",
        "outerHTML",
        "document.write",
        "eval(",
        "srcdoc",
    ] {
        // `//` may only appear inside base64 image data, never in markup, CSS, or script.
        let hay = strip_base64(html);
        assert!(!hay.contains(needle), "viewer contains {needle:?}");
    }
    for t in tags {
        for (k, v) in &t.attrs {
            assert!(
                !["src", "href", "action", "poster", "srcset", "background"].contains(&k.as_str()),
                "<{} {k}={v:?}>",
                t.name
            );
            assert!(!k.starts_with("on"), "inline handler {k} on <{}>", t.name);
        }
    }
    let csp = tags
        .iter()
        .find(|t| t.attrs.iter().any(|(k, v)| k == "http-equiv" && v == "Content-Security-Policy"))
        .expect("a CSP meta tag");
    let policy = &csp.attrs.iter().find(|(k, _)| k == "content").unwrap().1;
    assert!(policy.contains("default-src 'none'") && policy.contains("img-src data:"), "{policy}");
    assert!(!policy.contains("connect-src") && !policy.contains('*'));
}

/// The document with the payload of every `data:image/png;base64,` URI removed.
fn strip_base64(html: &str) -> String {
    let marker = "data:image/png;base64,";
    let mut out = String::new();
    let mut rest = html;
    while let Some(k) = rest.find(marker) {
        out.push_str(&rest[..k + marker.len()]);
        rest = &rest[k + marker.len()..];
        let end = rest.find('"').unwrap_or(rest.len());
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn data(html: &str) -> Value {
    let open = "<script type=\"application/json\" id=\"data\">";
    let start = html.find(open).expect("data block") + open.len();
    let end = start + html[start..].find("</script>").unwrap();
    serde_json::from_str(&html[start..end]).expect("embedded data is JSON")
}

fn base64_decode(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let mut out = Vec::new();
    for chunk in s.trim_end_matches('=').as_bytes().chunks(4) {
        let n = chunk.iter().fold(0u32, |n, &c| (n << 6) | u32::from(val(c))) << (6 * (4 - chunk.len()));
        out.extend_from_slice(&n.to_be_bytes()[1..1 + chunk.len() * 6 / 8]);
    }
    out
}

const HOSTILE: &str = "</script><script>alert(1)</script><img src=x onerror=alert(2)>\u{2028}\"'&amp;<!--";

/// A session with before/after frames, every overlay kind, a failure, and hostile strings.
fn recorded(hostile: bool) -> Trajectory {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(320, 200, MockComputer::DISPLAY));
    let opts = RecordOptions {
        frames_before_actions: true,
        frames_after_actions: true,
        redaction: Redaction::keep_text(),
        title: Some(if hostile { format!("run {HOSTILE}") } else { "viewer run".into() }),
        ..RecordOptions::default()
    };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    let s = rec.step_begin(Some(if hostile { HOSTILE } else { "fill the form" }));
    rec.reasoning(if hostile { HOSTILE } else { "Click the field, then type." });
    b.perform(&Action::click(Point::new(400.0, 352.0))).unwrap();
    b.perform(&Action::type_text(if hostile { HOSTILE } else { "Sam" })).unwrap();
    rec.step_end(s, Some(true), Some("typed"));
    let s = rec.step_begin(None);
    // A different screen from here on.
    let mut other = MockComputer::test_pattern(320, 200, MockComputer::DISPLAY).data.to_vec();
    other[..320 * 4 * 50].fill(200);
    mock.set_frame(cu_core::Frame::new(
        320,
        200,
        1280,
        cu_core::PixelFormat::Bgra8,
        MockComputer::DISPLAY,
        other,
    ));
    b.input
        .drag(
            &[Point::new(10.0, 10.0), Point::new(50.0, 60.0), Point::new(90.0, 20.0)],
            MouseButton::Left,
            std::time::Duration::ZERO,
        )
        .unwrap();
    b.input.scroll(Some(Point::new(500.0, 300.0)), 0.0, 120.0).unwrap();
    b.input.key_chord(KeyChord::new(Key::Char('s'), cu_core::Modifiers::CMD)).unwrap();
    assert!(b.perform(&Action::Press { element: cu_core::ElementId::new("gone"), action: None }).is_err());
    rec.note_tagged("plan", if hostile { HOSTILE } else { "done" });
    rec.step_end(s, Some(false), None);
    rec.finish().unwrap().trajectory.unwrap()
}

#[test]
fn viewer_is_well_formed_and_self_contained() {
    let t = recorded(false);
    let html = t.to_viewer_html(&ViewerOptions::default());
    let tags = check_html(&html).unwrap_or_else(|e| panic!("not well-formed: {e}"));
    assert_offline(&html, &tags);

    // One timeline row per action, with a latency bar, grouped under the recorder's steps.
    let rows: Vec<&Tag> = tags
        .iter()
        .filter(|t| t.name == "li" && t.attrs.iter().any(|(k, v)| k == "class" && v.starts_with("row")))
        .collect();
    assert_eq!(rows.len(), 6);
    assert!(
        rows[5].attrs.iter().any(|(k, v)| k == "class" && v.contains("fail")),
        "the failed press is marked"
    );
    let bars =
        tags.iter().filter(|t| t.attrs.iter().any(|(k, v)| k == "style" && v.starts_with("width:"))).count();
    assert_eq!(bars, 6);
    assert!(html.contains("Step 0: fill the form ✓") && html.contains("Step 1 ✗"));
    assert!(tags.iter().any(|t| t.attrs.iter().any(|(k, v)| k == "role" && v == "listbox")));
    assert!(
        html.contains("ArrowRight") && html.contains("'j'") && html.contains("Home"),
        "keyboard navigation"
    );

    // The embedded data: one entry per action, overlays, before/after frames stored once each.
    let d = data(&html);
    let steps = d["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 6);
    assert_eq!(steps[0]["overlay"]["type"], "click");
    assert_eq!(steps[0]["overlay"]["points"], serde_json::json!([[400.0, 352.0]]));
    assert_eq!(steps[1]["overlay"]["label"], "⌨ Sam");
    assert_eq!(steps[2]["overlay"]["type"], "drag");
    assert_eq!(steps[2]["overlay"]["points"].as_array().unwrap().len(), 3);
    assert_eq!(steps[3]["overlay"]["type"], "scroll");
    assert_eq!(steps[4]["overlay"]["label"], "⌨ cmd+s");
    assert_eq!((steps[5]["ok"].as_bool(), steps[5]["target"].as_str()), (Some(false), Some("gone")));
    assert_eq!(steps[0]["notes"][0]["text"], "Click the field, then type.");
    assert_eq!(steps[2]["notes"][0], serde_json::json!({"kind": "step", "text": "typed"}));
    assert_eq!(d["trailing"][0]["kind"], "plan");
    let frames = d["frames"].as_object().unwrap();
    assert_eq!(frames.len(), 2, "twelve before/after references, two distinct screens");
    for s in steps {
        for side in ["before", "after"] {
            let key =
                s[side]["frame"].as_str().unwrap_or_else(|| panic!("{side} frame missing: {}", s[side]));
            assert!(frames.contains_key(key));
            assert_eq!(s[side]["bounds"].as_array().unwrap().len(), 4);
        }
    }
    // The screen changed between the second and third action.
    assert_eq!(steps[1]["after"]["frame"], steps[0]["before"]["frame"]);
    assert_ne!(steps[2]["before"]["frame"], steps[1]["after"]["frame"]);
    // Images are real PNGs, downscaled to the requested size.
    let small = t.to_viewer_html(&ViewerOptions { max_frame_dimension: 100, ..Default::default() });
    for f in data(&small)["frames"].as_object().unwrap().values() {
        assert_eq!((f["w"].as_u64(), f["h"].as_u64()), (Some(100), Some(63)));
        let png = base64_decode(f["src"].as_str().unwrap().strip_prefix("data:image/png;base64,").unwrap());
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..24], &[0, 0, 0, 100, 0, 0, 0, 63]);
    }
}

#[test]
fn hostile_recorded_text_cannot_inject_markup() {
    let t = recorded(true);
    let opts = ViewerOptions { include_observations: true, ..Default::default() };
    let html = t.to_viewer_html(&opts);
    let tags = check_html(&html).unwrap_or_else(|e| panic!("not well-formed: {e}"));
    assert_offline(&html, &tags);
    assert_eq!(tags.iter().filter(|t| t.name == "script").count(), 2, "no script element was injected");
    assert_eq!(tags.iter().filter(|t| t.name == "img").count(), 0);
    assert!(!html.contains("alert(1)</script>") && !html.contains("<img src=x"));
    // Inside the script block nothing can end the element or a line.
    let block = &html[html.find("id=\"data\">").unwrap()..];
    let block = &block[..block.find("</script>").unwrap()];
    assert!(!block.contains('\u{2028}') && !block.contains('<') && !block.contains('&'));
    // The text survives intact as data, to be shown as text.
    let d = data(&html);
    assert_eq!(d["title"], format!("run {HOSTILE}"));
    let steps = d["steps"].as_array().unwrap();
    assert_eq!(steps[0]["notes"][0]["text"], HOSTILE);
    assert!(steps[1]["overlay"]["label"].as_str().unwrap().contains("</script><script>alert(1)"));
    assert_eq!(d["trailing"][0]["text"], HOSTILE);
}

#[test]
fn degenerate_trajectories_still_render() {
    // Empty.
    let empty = Trajectory::empty(Header::new("qoi"));
    let html = empty.to_viewer_html(&ViewerOptions::default());
    let tags = check_html(&html).unwrap_or_else(|e| panic!("{e}"));
    assert_offline(&html, &tags);
    assert!(html.contains("No steps recorded") && html.contains("no end marker"));
    assert_eq!(data(&html)["steps"].as_array().unwrap().len(), 0);
    // No frames at all, and observations listed.
    let mock = MockComputer::new();
    let opts = RecordOptions { capture_frames: false, ..RecordOptions::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    b.apps.windows().unwrap();
    b.perform(&Action::click(Point::new(1.0, 2.0))).unwrap();
    let t = rec.finish().unwrap().trajectory.unwrap();
    let html = t.to_viewer_html(&ViewerOptions {
        include_observations: true,
        title: Some("T".into()),
        ..Default::default()
    });
    check_html(&html).unwrap();
    let d = data(&html);
    assert_eq!(d["steps"].as_array().unwrap().len(), 2);
    assert!(d["steps"][1]["before"]["missing"].is_string() && d["frames"].as_object().unwrap().is_empty());
    assert!(html.contains("<title>T</title>"));
    // A size budget of zero embeds nothing and says so.
    let html = recorded(false).to_viewer_html(&ViewerOptions { max_embedded_bytes: 0, ..Default::default() });
    check_html(&html).unwrap();
    assert!(data(&html)["frames"].as_object().unwrap().is_empty());
    assert!(html.contains("left out of this file"));
    // Written to disk.
    let path = common::scratch("viewer").join("run.html");
    recorded(false).write_viewer(&path, &ViewerOptions::default()).unwrap();
    assert!(std::fs::read_to_string(path).unwrap().starts_with("<!doctype html>"));
}

/// A stand-in DOM, just enough to run the viewer's script outside a browser.
const DOM_STUB: &str = r#"
const fs = require('fs');
const html = fs.readFileSync(process.argv[2], 'utf8');
const pick = (open) => { const a = html.indexOf(open) + open.length; return html.slice(a, html.indexOf('</script>', a)); };
const json = pick('<script type="application/json" id="data">');
const code = pick('<script>');
function Node(tag) { this.tag = tag; this.children = []; this.attrs = {}; this.listeners = {}; this._text = ''; this.className = ''; }
Node.prototype = {
  get textContent() { return this._text + this.children.map(c => c.textContent).join(''); },
  set textContent(v) { this.children = []; this._text = String(v); },
  appendChild(c) { this.children.push(c); return c; },
  setAttribute(k, v) { this.attrs[k] = String(v); },
  getAttribute(k) { return k in this.attrs ? this.attrs[k] : null; },
  removeAttribute(k) { delete this.attrs[k]; },
  addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); },
  cloneNode() { const n = new Node(this.tag); n.namespaceURI = this.namespaceURI; Object.assign(n.attrs, this.attrs); return n; },
  scrollIntoView() {}, focus() {},
  find(tag) { return this.children.filter(c => c.tag === tag); },
};
const data = JSON.parse(json);
const ids = {};
for (const id of ['steps', 'd-title', 'd-meta', 'd-notes', 'before', 'after']) ids[id] = new Node('div');
ids.data = new Node('script'); ids.data._text = json;
ids.tpl = new Node('svg'); ids.tpl.namespaceURI = 'svg-namespace';
data.steps.forEach((_, i) => { ids['s' + i] = new Node('li'); ids['s' + i].attrs['data-i'] = String(i); });
const docListeners = {};
global.document = {
  documentElement: new Node('html'),
  getElementById: (id) => ids[id] || null,
  createElement: (t) => new Node(t),
  createElementNS: (ns, t) => { const n = new Node(t); n.namespaceURI = ns; return n; },
  createTextNode: (t) => { const n = new Node('#text'); n._text = String(t); return n; },
  addEventListener: (t, f) => { (docListeners[t] = docListeners[t] || []).push(f); },
};
global.getComputedStyle = () => ({ getPropertyValue: () => '#f00' });
global.history = { replaceState: (a, b, hash) => { global.location.hash = hash; } };
global.location = { hash: process.argv[3] || '' };
new Function(code)();
const key = (k) => docListeners.keydown.forEach(f => f({ key: k, preventDefault() {} }));
const selected = () => Object.keys(ids).filter(k => ids[k].attrs['aria-selected'] === 'true');
const out = { initial: selected(), title0: ids['d-title'].textContent, hash0: location.hash };
out.before = { imgs: ids.before.find('img').length, svgs: ids.before.find('svg').length,
  shapes: (ids.before.find('svg')[0] || new Node('x')).children.map(c => c.tag), viewBox: (ids.before.find('svg')[0] || new Node('x')).attrs.viewBox,
  src: ((ids.before.find('img')[0] || {}).src || '').slice(0, 22), caption: ids.before.children.filter(c => c.className === 'caption').map(c => c.textContent) };
out.notes0 = ids['d-notes'].textContent;
key('ArrowRight'); out.afterRight = selected(); out.caption1 = ids.before.children.filter(c => c.className === 'caption').map(c => c.textContent);
key('j'); out.afterJ = selected(); out.shapes2 = (ids.before.find('svg')[0] || new Node('x')).children.map(c => c.tag);
key('k'); out.afterK = selected();
key('End'); out.afterEnd = selected(); out.metaEnd = ids['d-meta'].textContent; out.badEnd = ids['d-meta'].children.some(c => c.className === 'bad');
key('ArrowRight'); out.pastEnd = selected();
key('Home'); key('ArrowLeft'); out.beforeStart = selected();
docListeners.keydown.forEach(f => f({ key: 'j', metaKey: true, preventDefault() { throw new Error('shortcut swallowed'); } }));
ids.steps.listeners.click.forEach(f => f({ target: { closest: () => ids.s3 } })); out.afterClick = selected();
process.stdout.write(JSON.stringify(out));
"#;

#[test]
fn viewer_script_runs_and_navigates() {
    // Runs the page's own script against a stub DOM under Node.js; skipped where there is none.
    let Ok(version) = std::process::Command::new("node").arg("--version").output() else {
        eprintln!("skipping: node is not installed");
        return;
    };
    if !version.status.success() {
        eprintln!("skipping: node is not usable");
        return;
    }
    let dir = common::scratch("viewer-js");
    std::fs::write(dir.join("stub.js"), DOM_STUB).unwrap();
    for hostile in [false, true] {
        let page = dir.join(format!("run-{hostile}.html"));
        recorded(hostile).write_viewer(&page, &ViewerOptions::default()).unwrap();
        let run = |hash: &str| -> Value {
            let out = std::process::Command::new("node")
                .arg(dir.join("stub.js"))
                .arg(&page)
                .arg(hash)
                .output()
                .unwrap();
            assert!(out.status.success(), "viewer script failed:\n{}", String::from_utf8_lossy(&out.stderr));
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let r = run("");
        assert_eq!(r["initial"], serde_json::json!(["s0"]));
        assert!(r["title0"].as_str().unwrap().starts_with("1 / 6 · click at (400, 352)"), "{}", r["title0"]);
        assert_eq!(r["hash0"], "#s0");
        // Before frame: one image from a data URI, one overlay in point coordinates.
        assert_eq!((r["before"]["imgs"].as_u64(), r["before"]["svgs"].as_u64()), (Some(1), Some(1)));
        assert_eq!(r["before"]["src"], "data:image/png;base64,");
        assert_eq!(r["before"]["viewBox"], "0 0 1280 800");
        assert_eq!(r["before"]["shapes"], serde_json::json!(["circle", "line", "line"]));
        assert_eq!(r["before"]["caption"], serde_json::json!(["click at (400, 352)"]));
        // Navigation: → j k End Home, clamped at both ends, shortcuts left alone, click selects.
        assert_eq!(r["afterRight"], serde_json::json!(["s1"]));
        assert_eq!(r["afterJ"], serde_json::json!(["s2"]));
        assert_eq!(r["shapes2"], serde_json::json!(["polyline", "circle", "circle"]));
        assert_eq!(r["afterK"], serde_json::json!(["s1"]));
        assert_eq!(r["afterEnd"], serde_json::json!(["s5"]));
        assert_eq!(r["pastEnd"], serde_json::json!(["s5"]));
        assert_eq!(r["beforeStart"], serde_json::json!(["s0"]));
        assert_eq!(r["afterClick"], serde_json::json!(["s3"]));
        assert!(r["metaEnd"].as_str().unwrap().contains("stale_element") && r["badEnd"] == true);
        if hostile {
            // Shown as text, exactly as recorded.
            assert!(r["notes0"].as_str().unwrap().contains(HOSTILE));
            assert!(r["caption1"][0].as_str().unwrap().contains("</script><script>alert(1)"));
        } else {
            assert_eq!(r["notes0"], "reasoningClick the field, then type.");
            assert_eq!(r["caption1"], serde_json::json!(["⌨ Sam"]));
        }
        // A link to a step opens on that step; a bad fragment falls back to the first.
        assert_eq!(run("#s4")["initial"], serde_json::json!(["s4"]));
        assert_eq!(run("#s999")["initial"], serde_json::json!(["s5"]));
        assert_eq!(run("#nonsense")["initial"], serde_json::json!(["s0"]));
    }
}
