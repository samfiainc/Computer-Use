//! Accessibility trees, observations, selectors and element actions.

use cu_core::{Action, Backend, Element, ElementId, Error, Point, Result, TreeOptions, TreeTarget};
use cu_observe::{observe, Coords, Format, Observation, ObserveOptions, OcrMode, Profile, RenderOptions};
use cu_query::{find_best, ElementPath, Selector};
use serde_json::{json, Value};

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::{rect, Out};
use crate::parse;

const DEFAULT_MAX_NODES: u32 = 2000;

/// Tree options from `--app`, `--window`, `--depth`, `--max-nodes`, `--all`.
fn tree_options(backend: &Backend, p: Option<&Parsed>) -> Result<TreeOptions> {
    let Some(p) = p else {
        return Ok(TreeOptions { max_nodes: Some(DEFAULT_MAX_NODES), ..TreeOptions::default() });
    };
    let target = if let Some(w) = p.get("window") {
        TreeTarget::Window(parse::window_id(w)?)
    } else if let Some(app) = p.get("app") {
        TreeTarget::App(parse::app_pid(backend, app)?)
    } else {
        TreeTarget::FocusedApp
    };
    Ok(TreeOptions {
        target,
        max_depth: p.num("depth").unwrap_or(None),
        max_nodes: Some(p.num("max-nodes").unwrap_or(None).unwrap_or(DEFAULT_MAX_NODES)),
        visible_only: !p.has("all"),
        timeout_ms: 0,
    })
}

fn profile(p: &Parsed) -> Result<Profile> {
    Ok(match p.get("profile") {
        None | Some("balanced") => Profile::Balanced,
        Some("minimal") => Profile::Minimal,
        Some("full") => Profile::Full,
        Some(other) => return Err(Error::InvalidArgument(format!("unknown profile {other:?}"))),
    })
}

fn format(v: Option<&str>) -> Result<Format> {
    Ok(match v {
        None => Format::Outline,
        Some(name) => *Format::ALL
            .iter()
            .find(|f| f.name() == name)
            .ok_or_else(|| Error::InvalidArgument(format!("unknown format {name:?}")))?,
    })
}

fn render_options(p: &Parsed, format: Format) -> Result<RenderOptions> {
    let mut r = RenderOptions::new(format);
    r.coords = match p.get("coords") {
        None | Some("none") => Coords::None,
        Some("point") => Coords::Point,
        Some("frame") => Coords::Frame,
        Some(other) => return Err(Error::InvalidArgument(format!("unknown coords mode {other:?}"))),
    };
    r.token_budget = p.num("budget")?;
    Ok(r)
}

/// Observe with the options `tree` uses by default (no OCR, no screenshot): the numbering
/// one-shot element commands re-derive.
pub fn observe_for_marks(backend: &Backend, p: Option<&Parsed>) -> Result<Observation> {
    let mut o = ObserveOptions::profile(match p {
        Some(p) => profile(p)?,
        None => Profile::Balanced,
    });
    o.tree = tree_options(backend, p)?;
    o.ocr = OcrMode::Off;
    let obs = observe(backend, &o);
    if obs.tree.is_none() && !backend.accessibility.is_trusted() {
        return Err(Error::PermissionDenied(cu_core::Permission::Accessibility));
    }
    Ok(obs)
}

fn observation_out(ctx: &mut Ctx, obs: Observation, p: &Parsed, format: Format) -> Result<Out> {
    let options = render_options(p, format)?;
    // JSON output stays parseable: no text header in front of it.
    let rendered = if format == Format::Json {
        cu_observe::render(obs.tree.as_ref(), &obs.marks, &options)
    } else {
        obs.render(&options)
    };
    let value = json!({
        "text": rendered.text,
        "tokens": rendered.tokens,
        "marks_shown": rendered.marks_shown,
        "marks_total": rendered.marks_total,
        "omitted": rendered.omitted,
        "observation": obs,
    });
    ctx.last_obs = Some(obs);
    Ok(Out::new(value, rendered.text.trim_end().to_string()))
}

pub fn tree(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let backend = ctx.backend()?;
    if p.get("format") == Some("raw") {
        let tree = backend.accessibility.tree(&tree_options(&backend, Some(p))?)?;
        let value = serde_json::to_value(&tree).map_err(|e| Error::other(e.to_string()))?;
        let text = serde_json::to_string_pretty(&value).map_err(|e| Error::other(e.to_string()))?;
        return Ok(Out::new(value, text));
    }
    let format = format(p.get("format"))?;
    let obs = observe_for_marks(&backend, Some(p))?;
    observation_out(ctx, obs, p, format)
}

pub fn observe_cmd(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let backend = ctx.backend()?;
    let format = format(p.get("format"))?;
    let mut o = ObserveOptions::profile(profile(p)?);
    o.tree = tree_options(&backend, Some(p))?;
    o.ocr = match p.get("ocr") {
        None | Some("auto") => OcrMode::Auto,
        Some("off") => OcrMode::Off,
        Some("always") => OcrMode::Always,
        Some(other) => return Err(Error::InvalidArgument(format!("unknown OCR mode {other:?}"))),
    };
    o.screenshot = p.has("screenshot");
    let obs = observe(&backend, &o);
    observation_out(ctx, obs, p, format)
}

fn element_value(e: &Element, path: &ElementPath, score: Option<f32>) -> Value {
    let mut v = json!({
        "path": path.to_string(),
        "role": e.role,
        "label": e.label(),
        "id": e.id,
        "identifier": e.identifier,
        "frame": e.frame,
        "center": e.frame.map(|f| f.center()),
        "enabled": e.enabled,
        "actions": e.actions,
    });
    if let Some(s) = score {
        v["score"] = json!(s);
    }
    v
}

fn element_line(e: &Element, path: &ElementPath) -> String {
    let mut s = format!("{} {}", path, e.role.strip_prefix("AX").unwrap_or(&e.role).to_lowercase());
    if let Some(l) = e.label() {
        s.push_str(&format!(" {l:?}"));
    }
    if let Some(f) = e.frame {
        s.push_str(&format!(" @{}", rect(&f)));
    }
    if let Some(id) = &e.id {
        s.push_str(&format!(" id={id}"));
    }
    s
}

pub fn find(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let backend = ctx.backend()?;
    let tree = backend.accessibility.tree(&tree_options(&backend, Some(p))?)?;
    let query = p.arg(0);
    let limit = p.num::<usize>("limit")?.unwrap_or(usize::MAX);
    let rows: Vec<(Value, String)> = if p.has("fuzzy") {
        find_best(&tree, query)
            .into_iter()
            .take(if p.has("first") || p.has("one") { 1 } else { limit })
            .map(|c| (element_value(c.element, &c.path, Some(c.score)), element_line(c.element, &c.path)))
            .collect()
    } else {
        let selector: Selector = query
            .parse()
            .map_err(|e: cu_query::ParseError| Error::InvalidArgument(format!("invalid selector: {e}")))?;
        let matches = if p.has("one") {
            vec![selector.select_one(&tree).map_err(Error::from)?]
        } else if p.has("first") {
            selector.select_first(&tree).into_iter().collect()
        } else {
            selector.select_all(&tree)
        };
        matches
            .into_iter()
            .take(limit)
            .map(|m| (element_value(m.element, &m.path, None), element_line(m.element, &m.path)))
            .collect()
    };
    if rows.is_empty() {
        return Err(Error::NotFound(format!("no element matches `{query}`")));
    }
    let (values, lines): (Vec<Value>, Vec<String>) = rows.into_iter().unzip();
    Ok(Out::new(json!({ "count": values.len(), "matches": values }), lines.join("\n")))
}

/// An element picked by a command-line TARGET.
#[derive(Debug, Clone)]
pub struct Target {
    pub id: Option<ElementId>,
    pub point: Option<Point>,
    /// What "click this" means for it (press when supported, else a click at its centre).
    pub click: Option<Action>,
    pub describe: String,
}

/// Resolve a TARGET: a mark index, `id:<element id>`, or a selector.
pub fn resolve_target(ctx: &mut Ctx, target: &str, p: Option<&Parsed>) -> Result<Target> {
    let backend = ctx.backend()?;
    if let Some(index) = parse::mark_index(target) {
        if ctx.last_obs.is_none() || p.is_some_and(|p| p.get("app").is_some()) {
            let obs = observe_for_marks(&backend, p)?;
            ctx.last_obs = Some(obs);
        }
        let obs = ctx.last_obs.as_ref().expect("observation present");
        let mark = obs.mark(index).ok_or_else(|| {
            Error::NotFound(format!(
                "no element [{index}] ({} marks; run `cu tree` to see them)",
                obs.marks.len()
            ))
        })?;
        return Ok(Target {
            id: mark.id.clone(),
            point: mark.point,
            click: mark.click_action(),
            describe: format!("[{index}] {}", mark.describe()),
        });
    }
    if let Some(raw) = target.strip_prefix("id:") {
        let id = ElementId::new(raw);
        let el = backend.accessibility.element(&id)?;
        return Ok(target_from_element(&el, Some(id)));
    }
    let tree = backend.accessibility.tree(&tree_options(&backend, p)?)?;
    let m = cu_query::select_one(&tree, target).map_err(Error::from)?;
    Ok(target_from_element(m.element, m.element.id.clone()))
}

fn target_from_element(el: &Element, id: Option<ElementId>) -> Target {
    let point = el.frame.filter(|f| !f.is_empty()).map(|f| f.center());
    let pressable = el.actions.iter().any(|a| a == "AXPress");
    let click = match (&id, point) {
        (Some(id), _) if pressable => Some(Action::Press { element: id.clone(), action: None }),
        (_, Some(p)) => Some(Action::click(p)),
        _ => None,
    };
    let describe = match el.label() {
        Some(l) => format!("{} {l:?}", el.role),
        None => el.role.clone(),
    };
    Target { id, point, click, describe }
}

fn need_id(t: &Target) -> Result<ElementId> {
    t.id.clone().ok_or_else(|| Error::Unsupported(format!("{} has no accessibility handle", t.describe)))
}

fn act(ctx: &mut Ctx, target: &Target, action: Action) -> Result<Out> {
    ctx.backend()?.perform(&action)?;
    Ok(Out::new(json!({ "target": target.describe, "actions": [action] }), ""))
}

pub fn click_element(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let t = resolve_target(ctx, p.arg(0), Some(p))?;
    let action = if p.has("mouse") {
        let at =
            t.point.ok_or_else(|| Error::Unsupported(format!("{} has no on-screen frame", t.describe)))?;
        Action::Click {
            at: Some(at),
            button: parse::button(p.get("button"))?,
            count: p.num::<u8>("count")?.unwrap_or(1).max(1),
            modifiers: cu_core::Modifiers::NONE,
        }
    } else {
        t.click.clone().ok_or_else(|| Error::Unsupported(format!("{} cannot be clicked", t.describe)))?
    };
    act(ctx, &t, action)
}

pub fn press(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let t = resolve_target(ctx, p.arg(0), Some(p))?;
    let action = Action::Press { element: need_id(&t)?, action: p.get("action").map(str::to_string) };
    act(ctx, &t, action)
}

pub fn set_value(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let t = resolve_target(ctx, p.arg(0), Some(p))?;
    let action = Action::SetValue { element: need_id(&t)?, value: p.arg(1).to_string() };
    act(ctx, &t, action)
}

pub fn focus_element(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let t = resolve_target(ctx, p.arg(0), Some(p))?;
    let action = Action::Focus { element: need_id(&t)? };
    act(ctx, &t, action)
}
