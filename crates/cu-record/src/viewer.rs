//! Self-contained interactive HTML viewer for a trajectory.
//!
//! [`Trajectory::to_viewer_html`] renders one file with everything inline — styles, script,
//! data, and screenshots as `data:` URIs — that makes no network requests of any kind (a
//! `Content-Security-Policy` of `default-src 'none'` enforces it). It shows:
//!
//! * a **timeline** with one row per action (optionally observations too), a latency bar
//!   scaled to the slowest step, failed steps highlighted, and the recorder's step boundaries;
//! * a **detail pane** for the selected step: the screen before and after, with the action
//!   drawn over it (click point, drag path, scroll direction, typed text or key), the result,
//!   the duration, and the agent's reasoning and notes leading up to it;
//! * **keyboard navigation**: ←/→ or j/k step through, Home/End jump to the ends; the selected
//!   step is in the URL fragment, so a link can point at one step.
//!
//! The timeline is ordinary HTML, so the file is still readable with scripts disabled.
//! Recorded text is treated as hostile: it is HTML-escaped where it is written into markup,
//! `\u`-escaped inside the embedded JSON, and only ever inserted into the page as text.
//!
//! The file contains whatever the trajectory contains. Redact at record time or
//! [`scrub`](Trajectory::scrub) first if it is going to be shared.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

use cu_core::{Action, Point};
use serde_json::{json, Map, Value};

use crate::codec::encode_png_rgba;
use crate::error::Result;
use crate::event::{Call, EventKind, FrameReason, FrameRef, Outcome, Ret};
use crate::hash::ContentHash;
use crate::report::{base64, describe_call, html_escape, thumbnail};
use crate::stats::fmt_dur;
use crate::trajectory::Trajectory;

/// Settings for [`Trajectory::to_viewer_html`].
#[derive(Debug, Clone)]
pub struct ViewerOptions {
    /// Defaults to the header title.
    pub title: Option<String>,
    /// Screenshots are downscaled so neither side exceeds this many pixels.
    pub max_frame_dimension: u32,
    /// Show observation calls (captures, trees, queries) as timeline rows too.
    pub include_observations: bool,
    /// Stop embedding screenshots once the encoded images reach this many bytes; later steps
    /// say that their frames were left out.
    pub max_embedded_bytes: usize,
}

impl Default for ViewerOptions {
    fn default() -> Self {
        ViewerOptions {
            title: None,
            max_frame_dimension: 960,
            include_observations: false,
            max_embedded_bytes: 64 << 20,
        }
    }
}

/// Escape JSON for embedding in a `<script>` element: nothing in it can close the element,
/// open a comment, or be read as a line terminator by older parsers.
fn json_for_script(v: &Value) -> String {
    let raw = serde_json::to_string(v).unwrap_or_else(|_| "{}".into());
    let mut out = String::with_capacity(raw.len() + 64);
    for c in raw.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn point(p: Point) -> Value {
    // Non-finite coordinates become null, which the page skips.
    json!([p.x, p.y])
}

/// What to draw over the screenshots for a call.
fn overlay(call: &Call) -> Option<Value> {
    let label = describe_call(call);
    // Low-level calls first: `to_action` would drop their detail, and the label has it.
    match call {
        Call::MouseDown { at, .. } | Call::MouseUp { at, .. } => {
            return Some(json!({"type": "click", "points": [point(*at)], "label": label}))
        }
        Call::MouseDragTo { to, .. } => {
            return Some(json!({"type": "move", "points": [point(*to)], "label": label}))
        }
        _ => {}
    }
    Some(match call.to_action()? {
        Action::Click { at: Some(p), .. }
        | Action::MouseDown { at: Some(p), .. }
        | Action::MouseUp { at: Some(p), .. } => {
            json!({"type": "click", "points": [point(p)], "label": label})
        }
        Action::MouseMove { to } => json!({"type": "move", "points": [point(to)], "label": label}),
        Action::Drag { path, .. } => {
            // Long paths are thinned; the ends are what matter.
            let step = path.len().div_ceil(200).max(1);
            let mut points: Vec<Value> = path.iter().step_by(step).map(|p| point(*p)).collect();
            if let (Some(last), true) = (path.last(), path.len() > 1 && (path.len() - 1) % step != 0) {
                points.push(point(*last));
            }
            json!({"type": "drag", "points": points, "label": label})
        }
        Action::Scroll { at, dx, dy } => {
            let points: Vec<Value> = at.into_iter().map(point).collect();
            json!({"type": "scroll", "points": points, "dx": dx, "dy": dy, "label": label})
        }
        Action::TypeText { text } => json!({"type": "text", "label": format!("⌨ {}", clip(&text, 160))}),
        Action::Key { chord } => json!({"type": "text", "label": format!("⌨ {chord}")}),
        Action::KeyDown { key } | Action::KeyUp { key } => {
            json!({"type": "text", "label": format!("⌨ {key}")})
        }
        Action::SetValue { value, .. } => {
            json!({"type": "text", "label": format!("= {}", clip(&value, 160))})
        }
        _ => return None,
    })
}

fn result_text(o: &Outcome) -> String {
    match o {
        Outcome::Ok(Ret::Unit) => "ok".into(),
        Outcome::Ok(Ret::Frame(f)) => format!("{}×{} frame", f.width, f.height),
        Outcome::Ok(Ret::Tree(t)) => format!("{} nodes ({})", t.nodes, t.app_name),
        Outcome::Ok(Ret::Element(e)) => format!("{} {}", e.role, e.label().unwrap_or("")),
        Outcome::Ok(Ret::Text(t)) => format!("{} text regions", t.len()),
        Outcome::Ok(Ret::Pid(p)) => format!("pid {p}"),
        Outcome::Ok(_) => "ok".into(),
        Outcome::Err(e) => format!("{}: {}", e.code, e.message),
    }
}

/// Embeds each distinct frame once, within the size budget.
struct Frames<'a> {
    traj: &'a Trajectory,
    max_dim: u32,
    budget: usize,
    used: usize,
    table: Map<String, Value>,
    failed: HashSet<ContentHash>,
    omitted: usize,
}

impl Frames<'_> {
    /// A reference `{frame, bounds}` for the data model, or a reason there is no image.
    fn embed(&mut self, r: Option<&FrameRef>) -> Value {
        let Some(r) = r else { return json!({"missing": "no frame recorded"}) };
        let Some(hash) = r.hash.filter(|_| r.stored) else { return json!({"missing": "frame not stored"}) };
        let key = hash.to_hex();
        let b = r.bounds;
        let reference = json!({"frame": key, "bounds": [b.x, b.y, b.width, b.height]});
        if self.table.contains_key(&key) {
            return reference;
        }
        if self.failed.contains(&hash) {
            return json!({"missing": "frame could not be decoded"});
        }
        if self.used >= self.budget {
            self.omitted += 1;
            return json!({"missing": "frame omitted (size budget reached)"});
        }
        let Ok(frame) = self.traj.frame(r) else {
            self.failed.insert(hash);
            return json!({"missing": "frame could not be decoded"});
        };
        if frame.width == 0 || frame.height == 0 {
            self.failed.insert(hash);
            return json!({"missing": "empty frame"});
        }
        let (w, h, rgba) = thumbnail(&frame, self.max_dim.max(1));
        let src = format!("data:image/png;base64,{}", base64(&encode_png_rgba(w, h, &rgba)));
        self.used += src.len();
        self.table.insert(key, json!({"w": w, "h": h, "src": src}));
        reference
    }
}

const STYLE: &str = r#"
:root{--bg:#fff;--fg:#1d1d1f;--muted:#6e6e73;--line:#e3e3e8;--card:#f5f5f7;--sel:#e8f0fe;--accent:#0a66d8;--bad:#c62828;--bar:#7aa7e9;--mark:#ff3b30}
@media (prefers-color-scheme:dark){:root{--bg:#1c1c1e;--fg:#f5f5f7;--muted:#a1a1a6;--line:#3a3a3c;--card:#2c2c2e;--sel:#1f3352;--accent:#6ab0ff;--bad:#ff6b6b;--bar:#4f7fc4;--mark:#ff6961}}
*{box-sizing:border-box}
html,body{height:100%;margin:0}
body{background:var(--bg);color:var(--fg);font:13px/1.45 -apple-system,system-ui,sans-serif;display:flex;flex-direction:column}
header{padding:10px 16px;border-bottom:1px solid var(--line)}
h1{font-size:17px;margin:0 0 2px}
h2{font-size:15px;margin:0 0 4px}
.summary,.meta,.hint{color:var(--muted);margin:0}
.bad{color:var(--bad)}
main{flex:1;display:flex;min-height:0}
nav{width:420px;max-width:45%;overflow-y:auto;border-right:1px solid var(--line)}
ol{list-style:none;margin:0;padding:0}
ol:focus{outline:none}
ol:focus-visible .row[aria-selected=true]{outline:2px solid var(--accent);outline-offset:-2px}
.group{font-weight:600;padding:10px 12px 4px;border-top:1px solid var(--line);position:sticky;top:0;background:var(--bg)}
.row{display:grid;grid-template-columns:62px 1fr 64px;gap:2px 8px;padding:5px 12px;cursor:pointer;border-bottom:1px solid var(--line)}
.row:hover{background:var(--card)}
.row[aria-selected=true]{background:var(--sel)}
.row.fail .d{color:var(--bad)}
.row.obs .d{color:var(--muted)}
.t,.dur{font-family:ui-monospace,SFMono-Regular,monospace;font-size:11px;color:var(--muted)}
.dur{text-align:right}
.d{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.bar{grid-column:2/4;height:4px;background:var(--card);border-radius:2px;overflow:hidden}
.bar span{display:block;height:100%;background:var(--bar);min-width:2px}
.row.fail .bar span{background:var(--bad)}
section{flex:1;overflow:auto;padding:14px 18px;min-width:0}
.note{background:var(--card);border-radius:6px;padding:6px 10px;margin:8px 0;white-space:pre-wrap;overflow-wrap:anywhere}
.note b{color:var(--muted);margin-right:6px}
.frames{display:flex;gap:14px;flex-wrap:wrap;margin-top:10px}
figure{flex:1 1 320px;margin:0;min-width:0}
figcaption{color:var(--muted);margin-bottom:4px}
.shot{position:relative;border:1px solid var(--line);border-radius:4px;overflow:hidden;background:var(--card);min-height:48px}
.shot img{display:block;width:100%;height:auto}
.shot svg{position:absolute;inset:0;width:100%;height:100%;pointer-events:none}
.shot .none{padding:16px;color:var(--muted)}
.caption{position:absolute;left:6px;bottom:6px;max-width:calc(100% - 12px);background:rgba(0,0,0,.72);color:#fff;border-radius:4px;padding:2px 7px;font-size:12px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.tpl{display:none}
kbd{font:11px ui-monospace,monospace;border:1px solid var(--line);border-radius:3px;padding:0 4px}
@media (max-width:760px){main{flex-direction:column}nav{width:auto;max-width:none;max-height:40%;border-right:0;border-bottom:1px solid var(--line)}}
"#;

const SCRIPT: &str = r#"
(function(){
'use strict';
var data=JSON.parse(document.getElementById('data').textContent);
var steps=data.steps,list=document.getElementById('steps'),cur=-1;
var tpl=document.getElementById('tpl'),NS=tpl.namespaceURI;
function el(tag,cls,text){var e=document.createElement(tag);if(cls)e.className=cls;if(text!=null)e.textContent=text;return e;}
function svg(tag,attrs){var e=document.createElementNS(NS,tag);for(var k in attrs)e.setAttribute(k,attrs[k]);return e;}
function ok(p){return p&&isFinite(p[0])&&isFinite(p[1]);}
function draw(box,shot,ov){
  box.textContent='';
  var f=shot&&shot.frame?data.frames[shot.frame]:null;
  if(!f){box.appendChild(el('div','none',shot&&shot.missing?shot.missing:'no frame'));return;}
  var img=el('img');img.src=f.src;img.width=f.w;img.height=f.h;img.alt='screenshot';box.appendChild(img);
  if(!ov)return;
  var b=shot.bounds,pts=(ov.points||[]).filter(ok);
  if(pts.length&&b&&b[2]>0&&b[3]>0){
    var s=tpl.cloneNode(false);s.removeAttribute('id');s.setAttribute('class','');
    s.setAttribute('viewBox',b.join(' '));s.setAttribute('preserveAspectRatio','none');
    var u=Math.max(b[2],b[3])/100,mark=getComputedStyle(document.documentElement).getPropertyValue('--mark')||'red';
    var line={fill:'none',stroke:mark,'stroke-width':u*0.35,'stroke-linecap':'round','stroke-linejoin':'round'};
    var p=pts[0],q=pts[pts.length-1];
    if(ov.type==='drag'&&pts.length>1){
      line.points=pts.map(function(x){return x.join(',');}).join(' ');s.appendChild(svg('polyline',line));
      s.appendChild(svg('circle',{cx:p[0],cy:p[1],r:u*0.9,fill:'none',stroke:mark,'stroke-width':u*0.35}));
      s.appendChild(svg('circle',{cx:q[0],cy:q[1],r:u*0.9,fill:mark}));
    }else if(ov.type==='scroll'){
      var n=Math.sqrt(ov.dx*ov.dx+ov.dy*ov.dy)||1,ax=p[0]+ov.dx/n*u*6,ay=p[1]+ov.dy/n*u*6;
      s.appendChild(svg('line',{x1:p[0],y1:p[1],x2:ax,y2:ay,stroke:mark,'stroke-width':u*0.5,'stroke-linecap':'round'}));
      s.appendChild(svg('circle',{cx:ax,cy:ay,r:u*0.9,fill:mark}));
    }else{
      s.appendChild(svg('circle',{cx:p[0],cy:p[1],r:u*1.6,fill:'none',stroke:mark,'stroke-width':u*0.35}));
      s.appendChild(svg('line',{x1:p[0]-u*2.6,y1:p[1],x2:p[0]+u*2.6,y2:p[1],stroke:mark,'stroke-width':u*0.2}));
      s.appendChild(svg('line',{x1:p[0],y1:p[1]-u*2.6,x2:p[0],y2:p[1]+u*2.6,stroke:mark,'stroke-width':u*0.2}));
    }
    box.appendChild(s);
  }
  if(ov.label)box.appendChild(el('div','caption',ov.label));
}
function select(i,scroll){
  if(!steps.length)return;
  i=Math.max(0,Math.min(steps.length-1,i));
  if(cur>=0){var old=document.getElementById('s'+cur);if(old)old.setAttribute('aria-selected','false');}
  cur=i;var row=document.getElementById('s'+i),s=steps[i];
  if(row){row.setAttribute('aria-selected','true');list.setAttribute('aria-activedescendant','s'+i);if(scroll)row.scrollIntoView({block:'nearest'});}
  document.getElementById('d-title').textContent=(i+1)+' / '+steps.length+' · '+s.desc;
  var meta=document.getElementById('d-meta');meta.textContent='';
  meta.appendChild(el('span',null,'at '+s.t+' · took '+s.dur+' · '));
  meta.appendChild(el('span',s.ok?null:'bad',s.result));
  if(s.target)meta.appendChild(el('span',null,' · element '+s.target));
  var notes=document.getElementById('d-notes');notes.textContent='';
  (s.notes||[]).forEach(function(n){var d=el('div','note');d.appendChild(el('b',null,n.kind));d.appendChild(document.createTextNode(n.text));notes.appendChild(d);});
  draw(document.getElementById('before'),s.before,s.overlay);
  draw(document.getElementById('after'),s.after,s.overlay);
  try{history.replaceState(null,'','#s'+i);}catch(e){}
}
list.addEventListener('click',function(e){var r=e.target.closest?e.target.closest('.row'):null;if(r){select(+r.getAttribute('data-i'),false);list.focus();}});
document.addEventListener('keydown',function(e){
  if(e.metaKey||e.ctrlKey||e.altKey)return;
  var k=e.key,to=null;
  if(k==='ArrowRight'||k==='ArrowDown'||k==='j')to=cur+1;
  else if(k==='ArrowLeft'||k==='ArrowUp'||k==='k')to=cur-1;
  else if(k==='Home')to=0;
  else if(k==='End')to=steps.length-1;
  if(to!==null){e.preventDefault();select(to,true);}
});
var m=/^#s(\d+)$/.exec(location.hash);
select(m?+m[1]:0,true);
})();
"#;

impl Trajectory {
    /// Render the interactive viewer described in the [module docs](self) as one HTML file.
    pub fn to_viewer_html(&self, opts: &ViewerOptions) -> String {
        let title = opts
            .title
            .clone()
            .or_else(|| self.header.title.clone())
            .unwrap_or_else(|| "Trajectory".to_string());
        let mut frames = Frames {
            traj: self,
            max_dim: opts.max_frame_dimension,
            budget: opts.max_embedded_bytes,
            used: 0,
            table: Map::new(),
            failed: HashSet::new(),
            omitted: 0,
        };

        // Frames the recorder took around specific calls.
        let mut before_of: HashMap<u64, &FrameRef> = HashMap::new();
        let mut after_of: HashMap<u64, &FrameRef> = HashMap::new();
        // Verdicts of recorder steps, by step number.
        let mut verdicts: HashMap<u64, Option<bool>> = HashMap::new();
        for e in &self.events {
            match &e.kind {
                EventKind::Frame(f) if f.frame.stored => match (f.reason, f.call) {
                    (FrameReason::Before, Some(id)) => {
                        before_of.insert(id, &f.frame);
                    }
                    (FrameReason::After, Some(id)) => {
                        after_of.insert(id, &f.frame);
                    }
                    _ => {}
                },
                EventKind::StepEnd { step, success, .. } => {
                    verdicts.insert(*step, *success);
                }
                _ => {}
            }
        }
        // For each event index, the first stored frame after it and before the next action.
        let mut next_frame: Vec<Option<&FrameRef>> = vec![None; self.events.len()];
        let mut upcoming: Option<&FrameRef> = None;
        for (i, e) in self.events.iter().enumerate().rev() {
            next_frame[i] = upcoming;
            match &e.kind {
                EventKind::Call(c) if c.call.is_action() => upcoming = None,
                EventKind::Call(c) => {
                    if let Outcome::Ok(Ret::Frame(f)) = &c.result {
                        if f.stored {
                            upcoming = Some(f);
                        }
                    }
                }
                EventKind::Frame(f) if f.frame.stored && f.reason != FrameReason::Before => {
                    upcoming = Some(&f.frame)
                }
                _ => {}
            }
        }

        let mut steps: Vec<Value> = Vec::new();
        let mut rows = String::new();
        let mut latest: Option<&FrameRef> = None;
        let mut notes: Vec<Value> = Vec::new();
        let mut group: Option<String> = None;
        let max_dur = self.calls().map(|(_, c)| c.dur_us).max().unwrap_or(0).max(1);
        for (i, e) in self.events.iter().enumerate() {
            match &e.kind {
                EventKind::StepBegin { step, label } => {
                    let mark = match verdicts.get(step) {
                        Some(Some(true)) => " ✓",
                        Some(Some(false)) => " ✗",
                        _ => "",
                    };
                    group = Some(match label {
                        Some(l) => format!("Step {step}: {l}{mark}"),
                        None => format!("Step {step}{mark}"),
                    });
                }
                EventKind::StepEnd { note: Some(n), .. } => notes.push(json!({"kind": "step", "text": n})),
                EventKind::Reasoning { text } => notes.push(json!({"kind": "reasoning", "text": text})),
                EventKind::Note { text, tag } => {
                    notes.push(json!({"kind": tag.as_deref().unwrap_or("note"), "text": text}))
                }
                EventKind::Error { source, error } => notes.push(
                    json!({"kind": "error", "text": format!("{source}: {} {}", error.code, error.message)}),
                ),
                EventKind::Dropped { frames } => {
                    notes.push(json!({"kind": "recorder", "text": format!("dropped {frames} frame(s)")}))
                }
                EventKind::Frame(f) if f.frame.stored => latest = Some(&f.frame),
                EventKind::Call(c) => {
                    let action = c.call.is_action();
                    if action || opts.include_observations {
                        let index = steps.len();
                        let before = before_of.get(&c.id).copied().or(latest);
                        let after = after_of.get(&c.id).copied().or(next_frame[i]);
                        let (desc, result) = (describe_call(&c.call), result_text(&c.result));
                        let (t, dur) = (
                            format!("{:.3}s", e.t_us as f64 / 1e6),
                            fmt_dur(std::time::Duration::from_micros(c.dur_us)),
                        );
                        if let Some(g) = group.take() {
                            let _ = write!(
                                rows,
                                "<li class=\"group\" role=\"presentation\">{}</li>",
                                html_escape(&g)
                            );
                        }
                        let pct = (c.dur_us as f64 / max_dur as f64 * 100.0).clamp(0.0, 100.0);
                        let mut class = String::from("row");
                        if !c.result.is_ok() {
                            class.push_str(" fail");
                        }
                        if !action {
                            class.push_str(" obs");
                        }
                        let _ = write!(
                            rows,
                            "<li class=\"{class}\" role=\"option\" id=\"s{index}\" data-i=\"{index}\" aria-selected=\"false\" aria-label=\"{}\">\
<span class=\"t\">{t}</span><span class=\"d\">{}</span><span class=\"dur\">{dur}</span>\
<span class=\"bar\"><span style=\"width:{pct:.1}%\"></span></span></li>",
                            html_escape(&format!("Step {}: {desc}, {result}, {dur}", index + 1)),
                            html_escape(&desc),
                        );
                        let mut step = json!({
                            "desc": desc,
                            "result": result,
                            "ok": c.result.is_ok(),
                            "t": t,
                            "dur": dur,
                            "dur_us": c.dur_us,
                            "action": action,
                            "notes": std::mem::take(&mut notes),
                            "before": frames.embed(before),
                            "after": frames.embed(after),
                        });
                        if let Some(o) = overlay(&c.call) {
                            step["overlay"] = o;
                        }
                        if let Some(id) = c.call.element_id() {
                            step["target"] = json!(id.as_str());
                        }
                        steps.push(step);
                    }
                    if let Outcome::Ok(Ret::Frame(f)) = &c.result {
                        if f.stored {
                            latest = Some(f);
                        }
                    }
                }
                _ => {}
            }
        }

        let s = self.summary();
        let mut summary = format!(
            "{} · {} calls ({} actions, {} observations) · {} errors · {} steps · {} frames",
            fmt_dur(s.duration),
            s.calls,
            s.actions,
            s.observations,
            s.errors,
            s.steps,
            s.unique_frames
        );
        if frames.omitted > 0 {
            let _ = write!(summary, " · {} left out of this file", frames.omitted);
        }
        let data = json!({
            "title": title,
            "frames": Value::Object(frames.table),
            "steps": steps,
            "trailing": notes,
        });

        let mut h = String::with_capacity(SCRIPT.len() + STYLE.len() + rows.len() + frames.used + 4096);
        let _ = write!(
            h,
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'\">\
<meta name=\"referrer\" content=\"no-referrer\">\
<title>{t}</title><style>{STYLE}</style></head>\n<body>\
<header><h1>{t}</h1><p class=\"summary\">{sum}{end}</p>\
<p class=\"hint\"><kbd>←</kbd> <kbd>→</kbd> or <kbd>j</kbd> <kbd>k</kbd> to step · <kbd>Home</kbd> <kbd>End</kbd> to jump</p></header>\n\
<main><nav aria-label=\"Timeline\"><ol id=\"steps\" role=\"listbox\" tabindex=\"0\" aria-label=\"Steps\">{rows}</ol></nav>\n\
<section aria-live=\"polite\" aria-label=\"Selected step\"><h2 id=\"d-title\">{empty}</h2><p class=\"meta\" id=\"d-meta\"></p><div id=\"d-notes\"></div>\
<div class=\"frames\"><figure><figcaption>Before</figcaption><div class=\"shot\" id=\"before\"></div></figure>\
<figure><figcaption>After</figcaption><div class=\"shot\" id=\"after\"></div></figure></div></section></main>\n\
<svg class=\"tpl\" id=\"tpl\" aria-hidden=\"true\"></svg>\n\
<script type=\"application/json\" id=\"data\">{json}</script>\n<script>{SCRIPT}</script>\n</body></html>\n",
            t = html_escape(&title),
            sum = html_escape(&summary),
            end = if s.clean_end { "" } else { " · <span class=\"bad\">no end marker</span>" },
            empty = if data["steps"].as_array().is_some_and(|a| a.is_empty()) { "No steps recorded" } else { "" },
            json = json_for_script(&data),
        );
        h
    }

    /// Write [`to_viewer_html`](Self::to_viewer_html) to `path` (created `0600` on Unix: the
    /// page embeds the recorded screenshots).
    pub fn write_viewer(&self, path: impl AsRef<Path>, opts: &ViewerOptions) -> Result<()> {
        crate::fsio::write_user(path.as_ref(), self.to_viewer_html(opts).as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{Key, KeyChord, Modifiers, MouseButton};

    #[test]
    fn script_json_cannot_break_out() {
        let v = json!({"a": "</script><script>alert(1)</script>", "b": "x\u{2028}y & <!-- z"});
        let s = json_for_script(&v);
        assert!(!s.contains('<') && !s.contains('>') && !s.contains('&') && !s.contains('\u{2028}'));
        assert_eq!(serde_json::from_str::<Value>(&s).unwrap(), v);
    }

    #[test]
    fn overlays_describe_each_kind_of_action() {
        let p = Point::new(10.0, 20.0);
        let click = Call::Click { at: p, button: MouseButton::Right, count: 2, modifiers: Modifiers::NONE };
        let o = overlay(&click).unwrap();
        assert_eq!((o["type"].as_str(), &o["points"]), (Some("click"), &json!([[10.0, 20.0]])));
        assert_eq!(o["label"], "right double-click at (10, 20)");
        let down =
            Call::MouseDown { at: p, button: MouseButton::Left, click_count: 2, modifiers: Modifiers::CMD };
        assert_eq!(overlay(&down).unwrap()["type"], "click");
        let drag = Call::Drag {
            path: (0..1000).map(|i| Point::new(f64::from(i), 1.0)).collect(),
            button: MouseButton::Left,
            duration_ms: 0,
        };
        let o = overlay(&drag).unwrap();
        let pts = o["points"].as_array().unwrap();
        assert!(pts.len() <= 201 && pts[0] == json!([0.0, 1.0]) && pts[pts.len() - 1] == json!([999.0, 1.0]));
        let scroll = Call::Scroll { at: Some(p), dx: 0.0, dy: 120.0 };
        assert_eq!(overlay(&scroll).unwrap()["dy"], 120.0);
        let typed = Call::TypeText { text: "x".repeat(500) };
        assert!(overlay(&typed).unwrap()["label"].as_str().unwrap().chars().count() < 170);
        let key = Call::KeyChord { chord: KeyChord::new(Key::Char('s'), Modifiers::CMD) };
        assert_eq!(overlay(&key).unwrap()["label"], "⌨ cmd+s");
        assert!(overlay(&Call::Windows).is_none());
        assert!(overlay(&Call::Launch { app: "X".into() }).is_none());
        // Non-finite coordinates serialize as null rather than breaking the JSON.
        let nan = Call::MouseMove { to: Point::new(f64::NAN, 1.0) };
        assert_eq!(overlay(&nan).unwrap()["points"], json!([[null, 1.0]]));
    }
}
