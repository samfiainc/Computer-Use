//! Tool handlers.

use std::time::{Duration, Instant};

use cu_core::{
    Action, CaptureOptions, CaptureTarget, DisplayId, Key, KeyChord, Modifiers, MouseButton, Point, Rect,
    TreeOptions, TreeTarget, WindowId,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::target::{Need, TargetArg};
use super::{image_block, text_block, ElementRef, ToolError, ToolOutput, BATCHABLE, OBSERVING};
use crate::config::ObserveMode;
use crate::coords::Mapping;
use crate::engine::{Ctx, Engine, Shot};
use crate::gate::Intent;
use crate::image::ImageFormat;
use crate::log::LogLevel;
use crate::observe::{self, SettleSpec, TreeRequest, UNTRUSTED_NOTE};
use crate::tree::Query;

/// Points scrolled per wheel notch.
pub const NOTCH_POINTS: f64 = 40.0;
/// Maximum steps in one `batch`.
pub const MAX_BATCH: usize = 50;
/// Longest text `type_text` accepts, in characters.
pub const MAX_TYPE_CHARS: usize = 20_000;
/// Longest value `set_value` accepts, in characters.
pub const MAX_VALUE_CHARS: usize = 100_000;
/// Longest URL `open_url` accepts, in bytes.
pub const MAX_URL_CHARS: usize = 8192;
/// Longest app name / bundle id / path, in bytes.
pub const MAX_NAME_CHARS: usize = 1024;
/// Longest search text, in bytes.
pub const MAX_QUERY_CHARS: usize = 1000;
/// Most key presses one call makes (`press_key` repeats, keys of a `computer` `key` action).
pub const MAX_KEY_PRESSES: usize = 100;

type R = Result<ToolOutput, ToolError>;

/// Run a tool. Returns `None` when the request was cancelled (no response must be sent).
/// Input-producing tools hold the engine's action lock for their whole duration.
pub(crate) fn call(engine: &Engine, name: &str, args: Option<&Value>, ctx: &Ctx<'_>) -> Option<ToolOutput> {
    let empty = Value::Object(Map::new());
    let args = match args {
        None | Some(Value::Null) => &empty,
        Some(a) => a,
    };
    let read_only = engine.tool(name).is_none_or(|t| t.annotations.read_only);
    let _guard = (!read_only).then(|| engine.lock_actions());
    let started = Instant::now();
    let result = run(engine, name, args, ctx);
    engine.logger.log(
        LogLevel::Debug,
        "tool",
        json!({ "tool": name, "us": started.elapsed().as_micros() as u64, "ok": matches!(&result, Ok(o) if !o.is_error) }),
    );
    match result {
        Ok(out) => Some(out),
        Err(ToolError::Cancelled) => None,
        Err(e) => Some(ToolOutput::error(e.message())),
    }
}

pub(super) fn too_long(what: &str, len: usize, max: usize) -> Result<(), ToolError> {
    if len > max {
        return Err(ToolError::Invalid(format!("{what} is too long ({len} > {max})")));
    }
    Ok(())
}

/// Run a tool, then append the post-action observation it asked for (or the server default).
fn run(engine: &Engine, name: &str, args: &Value, ctx: &Ctx<'_>) -> R {
    // The gate is told which tool acts; a batch step reports its own name.
    let tool = engine.tool(name).map_or("", |t| t.name);
    let outer = ctx.tool.replace(tool);
    let result = run_observing(engine, name, args, ctx);
    ctx.tool.set(outer);
    result
}

/// The `settle` argument: `false` skips the settle, `true` asks for one, an object changes its
/// timings for this call.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SettleArg {
    Flag(bool),
    Times(SettleTimes),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettleTimes {
    react_ms: Option<u32>,
    quiet_ms: Option<u32>,
    max_ms: Option<u32>,
}

/// Whether and how a call settles: its `settle` argument over the server's configuration.
/// Without the argument a call settles when the server settles every action, or when it
/// returns an observation (which must show the settled UI).
fn settle_spec(
    engine: &Engine,
    arg: Option<&Value>,
    observes: bool,
) -> Result<Option<SettleSpec>, ToolError> {
    let c = &engine.config;
    let configured = SettleSpec::from_config(c);
    let Some(arg) = arg else {
        return Ok((c.settle_ms > 0 && (c.settle_actions || observes)).then_some(configured));
    };
    let invalid = || ToolError::Invalid("settle must be true, false or {react_ms, quiet_ms, max_ms}".into());
    Ok(match SettleArg::deserialize(arg).map_err(|_| invalid())? {
        SettleArg::Flag(false) => None,
        SettleArg::Flag(true) => Some(configured),
        SettleArg::Times(t) => {
            let ms = |v: Option<u32>, default: Duration| {
                v.map_or(default, |v| Duration::from_millis(u64::from(v.min(c.max_wait_ms))))
            };
            let spec = SettleSpec {
                reaction: ms(t.react_ms, configured.reaction),
                quiet: ms(t.quiet_ms, configured.quiet),
                max: ms(t.max_ms, configured.max),
            };
            (!spec.max.is_zero()).then_some(spec)
        }
    })
}

fn run_observing(engine: &Engine, name: &str, args: &Value, ctx: &Ctx<'_>) -> R {
    if !OBSERVING.contains(&name) {
        // Time passes while a read runs: the previous step's frame is no longer "before".
        ctx.carry.take();
        return run_tool(engine, name, args, ctx);
    }
    // `wait` only observes on request: it is read-only and often used as a plain pause.
    let waits = name == "wait" || name == "wait_for";
    let mut rest: Option<Map<String, Value>> = None;
    let mut take = |key: &str| match args.get(key) {
        None | Some(Value::Null) => None,
        Some(_) => rest.get_or_insert_with(|| args.as_object().cloned().unwrap_or_default()).remove(key),
    };
    let mode = match take("observe") {
        None => None,
        Some(v) => Some(v.as_str().and_then(ObserveMode::parse).ok_or_else(|| {
            ToolError::Invalid("observe must be one of none, tree, diff, screenshot".into())
        })?),
    };
    let (settle, condition) = if waits { (None, None) } else { (take("settle"), take("wait_for")) };
    let stripped = rest.map(Value::Object);
    let mode =
        mode.unwrap_or(if waits || ctx.in_batch.get() { ObserveMode::None } else { engine.config.observe });
    let spec = if waits { None } else { settle_spec(engine, settle.as_ref(), mode != ObserveMode::None)? };
    // A malformed condition is refused before the action runs.
    let plan = match &condition {
        Some(c) => Some(super::wait::plan(engine, parse(c)?)?),
        None => None,
    };
    if spec.is_none() {
        ctx.carry.take();
    }
    // The screen right before the action, so the settle can say whether it changed anything.
    ctx.baseline.take();
    ctx.want_baseline.set(spec.is_some());
    let result = run_tool(engine, name, stripped.as_ref().unwrap_or(args), ctx);
    ctx.want_baseline.set(false);
    let baseline = ctx.baseline.take();
    let mut out = result?;
    if out.is_error || ctx.input_required.borrow().is_some() {
        return Ok(out);
    }
    let mut settled = None;
    if let Some(plan) = plan {
        // The condition says when the action has taken effect; then let the screen go quiet.
        let waited = super::wait::execute(engine, plan, ctx)?;
        let words = waited.content.first().and_then(|b| b["text"].as_str()).unwrap_or_default();
        observe::note(&mut out, words);
        if waited.is_error {
            out.is_error = true;
            return Ok(out);
        }
        if let Some(spec) = spec {
            settled = observe::settle_screen(engine, ctx, None, None, spec)?;
        }
    } else if let (Some(spec), Some(baseline)) = (spec, baseline) {
        settled = observe::settle_screen(engine, ctx, Some(baseline), None, spec)?;
        if let Some(s) = &settled {
            observe::note(&mut out, &s.text());
        }
    }
    observe::append(engine, ctx, mode, &mut out, settled.as_ref())?;
    if ctx.in_batch.get() {
        *ctx.carry.borrow_mut() = settled.as_ref().filter(|s| s.calm()).and_then(|s| s.frame.clone());
        *ctx.step_settled.borrow_mut() = settled;
    }
    Ok(out)
}

fn run_tool(engine: &Engine, name: &str, args: &Value, ctx: &Ctx<'_>) -> R {
    ctx.check_cancelled()?;
    match name {
        "screenshot" => screenshot(engine, parse(args)?),
        "click" => click(engine, parse(args)?, ctx),
        "move_mouse" => move_mouse(engine, parse(args)?, ctx),
        "drag" => drag(engine, parse(args)?, ctx),
        "scroll" => scroll(engine, parse(args)?, ctx),
        "type_text" => type_text(engine, parse(args)?, ctx),
        "press_key" => press_key(engine, parse(args)?, ctx),
        "get_ui_tree" => get_ui_tree(engine, parse(args)?),
        "find_elements" => find_elements(engine, parse(args)?),
        "press_element" => press_element(engine, parse(args)?, ctx),
        "set_value" => set_value(engine, parse(args)?, ctx),
        "focus_element" => focus_element(engine, parse(args)?, ctx),
        "list_apps" => list_apps(engine, parse(args)?),
        "list_windows" => list_windows(engine, parse(args)?),
        "launch_app" => launch_app(engine, parse(args)?, ctx),
        "activate_app" => activate_app(engine, parse(args)?, ctx),
        "focus_window" => focus_window(engine, parse(args)?, ctx),
        "open_url" => open_url(engine, parse(args)?, ctx),
        "find_text" => find_text(engine, parse(args)?),
        "wait" => wait(engine, parse(args)?, ctx),
        "wait_for" => super::wait::wait_for(engine, parse(args)?, ctx),
        "batch" => batch(engine, parse(args)?, ctx),
        "computer" => super::computer::run(engine, parse(args)?, ctx),
        other => Err(ToolError::Invalid(format!("unknown tool {other:?}"))),
    }
}

pub(super) fn parse<T: DeserializeOwned>(v: &Value) -> Result<T, ToolError> {
    T::deserialize(v).map_err(|e| ToolError::Invalid(format!("invalid arguments: {e}")))
}

/// Format a coordinate compactly: integers without decimals, otherwise one decimal.
pub(super) fn num(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

// ---------------------------------------------------------------------------------------------
// Argument types

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RectArg {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl RectArg {
    fn rect(self) -> Result<Rect, ToolError> {
        if self.width <= 0.0
            || self.height <= 0.0
            || ![self.x, self.y, self.width, self.height].iter().all(|v| v.is_finite())
        {
            return Err(ToolError::Invalid("region needs finite x/y and positive width/height".into()));
        }
        Ok(Rect::new(self.x, self.y, self.width, self.height))
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub(super) enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

impl From<Button> for MouseButton {
    fn from(b: Button) -> Self {
        match b {
            Button::Left => MouseButton::Left,
            Button::Right => MouseButton::Right,
            Button::Middle => MouseButton::Middle,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Modifier {
    #[serde(alias = "command", alias = "super", alias = "meta")]
    Cmd,
    Shift,
    #[serde(alias = "option", alias = "opt")]
    Alt,
    #[serde(alias = "control")]
    Ctrl,
    Fn,
}

pub(super) fn modifiers(list: &[Modifier]) -> Modifiers {
    list.iter().fold(Modifiers::NONE, |m, k| {
        m.union(match k {
            Modifier::Cmd => Modifiers::CMD,
            Modifier::Shift => Modifiers::SHIFT,
            Modifier::Alt => Modifiers::ALT,
            Modifier::Ctrl => Modifiers::CTRL,
            Modifier::Fn => Modifiers { function: true, ..Modifiers::NONE },
        })
    })
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    /// Scroll delta in points for `notches` (positive dy reveals content further down).
    pub(super) fn delta(self, notches: f64) -> (f64, f64) {
        let d = notches * NOTCH_POINTS;
        match self {
            Direction::Up => (0.0, -d),
            Direction::Down => (0.0, d),
            Direction::Left => (-d, 0.0),
            Direction::Right => (d, 0.0),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotArgs {
    window_id: Option<u32>,
    display_id: Option<u32>,
    region: Option<RectArg>,
    max_dimension: Option<u32>,
    format: Option<ImageFormat>,
    quality: Option<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClickArgs {
    x: Option<f64>,
    y: Option<f64>,
    element: Option<ElementRef>,
    target: Option<TargetArg>,
    screenshot_id: Option<u64>,
    #[serde(default)]
    button: Button,
    count: Option<u8>,
    #[serde(default)]
    modifiers: Vec<Modifier>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PointArgs {
    x: Option<f64>,
    y: Option<f64>,
    element: Option<ElementRef>,
    target: Option<TargetArg>,
    screenshot_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DragArgs {
    from: [f64; 2],
    to: [f64; 2],
    #[serde(default)]
    button: Button,
    duration_ms: Option<u32>,
    screenshot_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScrollArgs {
    x: Option<f64>,
    y: Option<f64>,
    element: Option<ElementRef>,
    target: Option<TargetArg>,
    screenshot_id: Option<u64>,
    direction: Direction,
    amount: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeArgs {
    text: String,
    target: Option<TargetArg>,
    #[serde(default)]
    submit: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyArgs {
    key: String,
    repeat: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeArgs {
    pid: Option<i32>,
    window_id: Option<u32>,
    max_depth: Option<u32>,
    max_nodes: Option<u32>,
    #[serde(default)]
    include_offscreen: bool,
    #[serde(default)]
    diff: bool,
    detail: Option<Detail>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Detail {
    Compact,
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FindArgs {
    text: Option<String>,
    role: Option<String>,
    selector: Option<String>,
    pid: Option<i32>,
    window_id: Option<u32>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PressArgs {
    element: Option<ElementRef>,
    target: Option<TargetArg>,
    action: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetValueArgs {
    element: Option<ElementRef>,
    target: Option<TargetArg>,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElementArgs {
    element: Option<ElementRef>,
    target: Option<TargetArg>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListWindowsArgs {
    pid: Option<i32>,
    #[serde(default)]
    include_offscreen: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchArgs {
    app: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivateArgs {
    pid: Option<i32>,
    app: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FocusWindowArgs {
    window_id: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenArgs {
    url: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FindTextArgs {
    text: Option<String>,
    window_id: Option<u32>,
    region: Option<RectArg>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    ms: Option<u32>,
    text: Option<String>,
    element_text: Option<String>,
    element_role: Option<String>,
    #[serde(default)]
    gone: bool,
    timeout_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Observe {
    Screenshot,
    #[serde(alias = "ui_tree")]
    Tree,
    Diff,
    None,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchArgs {
    actions: Vec<Value>,
    observe: Option<Observe>,
    settle: Option<Value>,
    stop_on_error: Option<bool>,
    #[serde(default)]
    pause_ms: u32,
    max_dimension: Option<u32>,
    format: Option<ImageFormat>,
}

// ---------------------------------------------------------------------------------------------
// Shared helpers

/// Resolve x/y (in the active coordinate space), an element or a late-bound target to a global
/// point, plus a short description for the result text. `None` means "where the pointer is".
fn target(
    engine: &Engine,
    ctx: &Ctx<'_>,
    x: Option<f64>,
    y: Option<f64>,
    element: Option<&ElementRef>,
    late: Option<TargetArg>,
    screenshot_id: Option<u64>,
) -> Result<Option<(Point, String)>, ToolError> {
    if let Some(late) = late {
        if x.is_some() || y.is_some() || element.is_some() {
            return Err(ToolError::Invalid("give one of x/y, element or target".into()));
        }
        let found = super::target::resolve(engine, ctx, late, Need::Point)?;
        let point = found
            .point
            .ok_or_else(|| ToolError::Invalid(format!("target {} has no position on screen", found.what)))?;
        return Ok(Some((point, found.what)));
    }
    match (x, y, element) {
        (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => {
            Err(ToolError::Invalid("give either x/y or element, not both".into()))
        }
        (None, None, Some(el)) => {
            let (what, p) = engine.element_center(el)?;
            Ok(Some((p, format!("element {what}"))))
        }
        (Some(x), Some(y), None) => {
            let m = engine.mapping(screenshot_id)?;
            let p = engine.to_point(&m, x, y)?;
            Ok(Some((p, format!("({}, {})", num(x), num(y)))))
        }
        (None, None, None) => Ok(None),
        _ => Err(ToolError::Invalid("x and y must be given together".into())),
    }
}

/// The accessibility handle an element tool acts on: an `element` reference or a late-bound
/// `target`.
fn handle(
    engine: &Engine,
    ctx: &Ctx<'_>,
    element: Option<&ElementRef>,
    late: Option<TargetArg>,
) -> Result<cu_core::ElementId, ToolError> {
    match (element, late) {
        (Some(el), None) => engine.resolve_id(el),
        (None, Some(late)) => {
            let found = super::target::resolve(engine, ctx, late, Need::Handle)?;
            found.id.ok_or_else(|| ToolError::Invalid(format!("target {} has no handle", found.what)))
        }
        _ => Err(ToolError::Invalid("give exactly one of element or target".into())),
    }
}

/// Map a model-space rectangle to global points.
fn region_to_points(engine: &Engine, r: RectArg) -> Result<Rect, ToolError> {
    let m = engine.mapping(None)?;
    Ok(m.rect_to_points(&r.rect()?))
}

/// The image + metadata result for a screenshot.
pub(super) fn screenshot_output(engine: &Engine, shot: &Shot) -> ToolOutput {
    let m = &shot.mapping;
    let b = shot.frame_bounds;
    let note = if engine.config.coordinates == crate::config::CoordinateSpace::Points {
        "coordinates for other tools are global screen points: point = bounds.origin + pixel * points_per_pixel".to_string()
    } else {
        format!("x/y you pass to other tools are pixels of this {}x{} image", m.width, m.height)
    };
    let structured = json!({
        "screenshot_id": m.id,
        "width": m.width,
        "height": m.height,
        "format": shot.image.format.as_str(),
        "bounds": { "x": b.x, "y": b.y, "width": b.width, "height": b.height },
        "points_per_pixel": (m.sx() * 1e4).round() / 1e4,
        "note": note,
    });
    let image = image_block(shot);
    ToolOutput {
        content: vec![image, text_block(structured.to_string())],
        structured: Some(structured),
        is_error: false,
    }
}

fn capture_target(
    engine: &Engine,
    window_id: Option<u32>,
    display_id: Option<u32>,
    region: Option<RectArg>,
) -> Result<CaptureTarget, ToolError> {
    match (window_id, display_id, region) {
        (None, None, None) => Ok(CaptureTarget::MainDisplay),
        (Some(w), None, None) => Ok(CaptureTarget::Window(WindowId(w))),
        (None, Some(d), None) => Ok(CaptureTarget::Display(DisplayId(d))),
        (None, None, Some(r)) => Ok(CaptureTarget::Region(region_to_points(engine, r)?)),
        _ => Err(ToolError::Invalid("give at most one of window_id, display_id, region".into())),
    }
}

/// Normalize an accessibility action name: `press` → `AXPress`, `show_menu` → `AXShowMenu`.
pub(super) fn ax_action(name: &str) -> String {
    let name = name.trim();
    if name.starts_with("AX") {
        return name.to_string();
    }
    let mut out = String::from("AX");
    for word in name.split(['_', '-', ' ']).filter(|w| !w.is_empty()) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(&chars.as_str().to_ascii_lowercase());
        }
    }
    out
}

fn tree_target(pid: Option<i32>, window_id: Option<u32>) -> Result<TreeTarget, ToolError> {
    match (pid, window_id) {
        (None, None) => Ok(TreeTarget::FocusedApp),
        (Some(p), None) => Ok(TreeTarget::App(p)),
        (None, Some(w)) => Ok(TreeTarget::Window(WindowId(w))),
        _ => Err(ToolError::Invalid("give pid or window_id, not both".into())),
    }
}

// ---------------------------------------------------------------------------------------------
// Handlers

fn screenshot(engine: &Engine, a: ScreenshotArgs) -> R {
    let target = capture_target(engine, a.window_id, a.display_id, a.region)?;
    let shot = engine.screenshot(target, a.max_dimension, a.format, a.quality, true)?;
    Ok(screenshot_output(engine, &shot))
}

fn click(engine: &Engine, a: ClickArgs, ctx: &Ctx<'_>) -> R {
    let count = a.count.unwrap_or(1);
    if !(1..=3).contains(&count) {
        return Err(ToolError::Invalid("count must be 1, 2 or 3".into()));
    }
    let t = target(engine, ctx, a.x, a.y, a.element.as_ref(), a.target, a.screenshot_id)?;
    let action = Action::Click {
        at: t.as_ref().map(|(p, _)| *p),
        button: a.button.into(),
        count,
        modifiers: modifiers(&a.modifiers),
    };
    engine.perform(ctx, &action)?;
    let verb = match (count, a.button) {
        (1, Button::Left) => "clicked",
        (2, _) => "double-clicked",
        (3, _) => "triple-clicked",
        (_, Button::Right) => "right-clicked",
        _ => "middle-clicked",
    };
    Ok(ToolOutput::text(match t {
        Some((p, d)) => format!("{verb} {d} = ({}, {}) pt", num(p.x), num(p.y)),
        None => format!("{verb} at the pointer"),
    }))
}

fn move_mouse(engine: &Engine, a: PointArgs, ctx: &Ctx<'_>) -> R {
    let (p, d) = target(engine, ctx, a.x, a.y, a.element.as_ref(), a.target, a.screenshot_id)?
        .ok_or_else(|| ToolError::Invalid("give x/y, element or target".into()))?;
    engine.perform(ctx, &Action::MouseMove { to: p })?;
    Ok(ToolOutput::text(format!("pointer moved to {d}")))
}

fn drag(engine: &Engine, a: DragArgs, ctx: &Ctx<'_>) -> R {
    let m = engine.mapping(a.screenshot_id)?;
    let from = engine.to_point(&m, a.from[0], a.from[1])?;
    let to = engine.to_point(&m, a.to[0], a.to[1])?;
    let duration_ms = a.duration_ms.unwrap_or(0).min(10_000);
    // Intermediate points make drags register in apps that ignore a single jump.
    let steps = 8;
    let path: Vec<Point> = (0..=steps).map(|i| from.lerp(to, f64::from(i) / f64::from(steps))).collect();
    engine.perform(ctx, &Action::Drag { path, button: a.button.into(), duration_ms })?;
    Ok(ToolOutput::text(format!(
        "dragged ({}, {}) -> ({}, {})",
        num(a.from[0]),
        num(a.from[1]),
        num(a.to[0]),
        num(a.to[1])
    )))
}

fn scroll(engine: &Engine, a: ScrollArgs, ctx: &Ctx<'_>) -> R {
    let amount = a.amount.unwrap_or(3.0);
    if !(amount > 0.0 && amount <= 100.0) {
        return Err(ToolError::Invalid("amount must be in (0, 100]".into()));
    }
    let t = target(engine, ctx, a.x, a.y, a.element.as_ref(), a.target, a.screenshot_id)?;
    let (dx, dy) = a.direction.delta(amount);
    engine.perform(ctx, &Action::Scroll { at: t.as_ref().map(|(p, _)| *p), dx, dy })?;
    let place = t.map(|(_, d)| format!(" at {d}")).unwrap_or_default();
    Ok(ToolOutput::text(format!("scrolled {:?} {} notches{place}", a.direction, num(amount)).to_lowercase()))
}

fn type_text(engine: &Engine, a: TypeArgs, ctx: &Ctx<'_>) -> R {
    too_long("text", a.text.chars().count(), MAX_TYPE_CHARS)?;
    // A target is the field to type into: click it first.
    let field = match a.target {
        Some(late) => {
            let (point, what) = target(engine, ctx, None, None, None, Some(late), None)?
                .ok_or_else(|| ToolError::Invalid("target has no position on screen".into()))?;
            engine.perform(ctx, &Action::click(point))?;
            format!(" into {what}")
        }
        None => String::new(),
    };
    if !a.text.is_empty() {
        engine.perform(ctx, &Action::TypeText { text: a.text.clone() })?;
    }
    if a.submit {
        engine.perform(ctx, &Action::key(Key::Return))?;
    }
    Ok(ToolOutput::text(format!(
        "typed {} characters{field}{}",
        a.text.chars().count(),
        if a.submit { " and pressed return" } else { "" }
    )))
}

/// Press one parsed chord, holding the Windows key around it when it names one (Windows
/// only). The release is never gated: refusing it would leave the key down.
pub(crate) fn press(engine: &Engine, ctx: &Ctx<'_>, press: crate::keys::Press) -> Result<(), ToolError> {
    if !press.windows_key {
        return engine.perform(ctx, &Action::Key { chord: press.chord });
    }
    let win = crate::keys::WINDOWS_KEY;
    engine.perform(ctx, &Action::KeyDown { key: win })?;
    let pressed = engine.perform(ctx, &Action::Key { chord: press.chord });
    let released = engine.backend.input.key_up(win, Modifiers::NONE);
    pressed?;
    released.map_err(ToolError::from)
}

fn press_key(engine: &Engine, a: KeyArgs, ctx: &Ctx<'_>) -> R {
    too_long("key", a.key.len(), 64)?;
    let parsed = crate::keys::parse_press(&a.key).map_err(|e| ToolError::Invalid(e.to_string()))?;
    let chord: KeyChord = parsed.chord;
    let repeat = a.repeat.unwrap_or(1).clamp(1, MAX_KEY_PRESSES as u32);
    for _ in 0..repeat {
        ctx.check_cancelled()?;
        press(engine, ctx, parsed)?;
    }
    Ok(ToolOutput::text(if repeat == 1 {
        format!("pressed {chord}")
    } else {
        format!("pressed {chord} x{repeat}")
    }))
}

fn read_tree(
    engine: &Engine,
    target: TreeTarget,
    max_depth: Option<u32>,
    max_nodes: u32,
    include_offscreen: bool,
) -> Result<cu_core::Tree, ToolError> {
    let opts = TreeOptions {
        target,
        max_depth,
        max_nodes: Some(max_nodes),
        visible_only: !include_offscreen,
        timeout_ms: 3000,
    };
    Ok(engine.backend.accessibility.tree(&opts)?)
}

fn get_ui_tree(engine: &Engine, a: TreeArgs) -> R {
    let req = TreeRequest {
        target: tree_target(a.pid, a.window_id)?,
        max_depth: a.max_depth,
        max_nodes: a.max_nodes,
        include_offscreen: a.include_offscreen,
        full: a.detail == Some(Detail::Full),
    };
    Ok(ToolOutput::text(observe::tree_now(engine, &req, a.diff)?))
}

fn find_elements(engine: &Engine, a: FindArgs) -> R {
    if a.text.is_none() && a.role.is_none() && a.selector.is_none() {
        return Err(ToolError::Invalid("give text and/or role (or a selector)".into()));
    }
    too_long("text", a.text.as_deref().map_or(0, str::len), MAX_QUERY_CHARS)?;
    too_long("role", a.role.as_deref().map_or(0, str::len), 64)?;
    too_long("selector", a.selector.as_deref().map_or(0, str::len), super::MAX_SELECTOR_CHARS)?;
    let target = tree_target(a.pid, a.window_id)?;
    let t = read_tree(
        engine,
        target,
        None,
        engine.config.tree_max_nodes.saturating_mul(5).clamp(1, 20_000),
        false,
    )?;
    let limit = a.limit.unwrap_or(20).clamp(1, 200);
    let q = Query { text: a.text.as_deref(), role: a.role.as_deref() };
    let selected = match &a.selector {
        None => None,
        Some(sel) => Some(select(&t, sel)?),
    };
    let (lines, n, coords) = observe::find(engine, &t, limit, &|e| {
        selected.as_ref().is_none_or(|ids| ids.iter().any(|p| std::ptr::eq(*p, e))) && q.matches(e)
    })?;
    if n == 0 {
        return Ok(ToolOutput::text(format!("no elements match in pid {}", t.pid)));
    }
    let shown = if n > limit { format!(" (showing {limit})") } else { String::new() };
    Ok(ToolOutput::text(observe::fence(&format!(
        "{n} match{}{shown} in {} (pid {}); coordinates are {coords}\n{lines}",
        if n == 1 { "" } else { "es" },
        t.app_name,
        t.pid,
    ))))
}

/// The elements of `tree` a selector matches, by address.
#[cfg(feature = "query")]
fn select(tree: &cu_core::Tree, selector: &str) -> Result<Vec<*const cu_core::Element>, ToolError> {
    let sel = cu_query::Selector::parse(selector)
        .map_err(|e| ToolError::Invalid(format!("invalid selector: {e}")))?;
    Ok(sel.select_all(tree).into_iter().map(|m| m.element as *const _).collect())
}

#[cfg(not(feature = "query"))]
fn select(_tree: &cu_core::Tree, _selector: &str) -> Result<Vec<*const cu_core::Element>, ToolError> {
    Err(ToolError::Invalid("selectors are not available in this build; use text and/or role".into()))
}

fn press_element(engine: &Engine, a: PressArgs, ctx: &Ctx<'_>) -> R {
    let id = handle(engine, ctx, a.element.as_ref(), a.target)?;
    too_long("action", a.action.as_deref().map_or(0, str::len), 64)?;
    let action = ax_action(a.action.as_deref().unwrap_or("press"));
    engine.perform(ctx, &Action::Press { element: id.clone(), action: Some(action.clone()) })?;
    Ok(ToolOutput::text(format!("performed {action} on {id}")))
}

fn set_value(engine: &Engine, a: SetValueArgs, ctx: &Ctx<'_>) -> R {
    let id = handle(engine, ctx, a.element.as_ref(), a.target)?;
    too_long("value", a.value.chars().count(), MAX_VALUE_CHARS)?;
    engine.perform(ctx, &Action::SetValue { element: id.clone(), value: a.value })?;
    Ok(ToolOutput::text(format!("set value of {id}")))
}

fn focus_element(engine: &Engine, a: ElementArgs, ctx: &Ctx<'_>) -> R {
    let id = handle(engine, ctx, a.element.as_ref(), a.target)?;
    engine.perform(ctx, &Action::Focus { element: id.clone() })?;
    Ok(ToolOutput::text(format!("focused {id}")))
}

fn list_apps(engine: &Engine, _: NoArgs) -> R {
    let apps = engine.backend.apps.running_apps()?;
    let apps: Vec<Value> = apps
        .iter()
        .map(|a| {
            let mut v = json!({ "pid": a.pid, "name": a.name, "active": a.active });
            if let Some(b) = &a.bundle_id {
                v["bundle_id"] = b.as_str().into();
            }
            if a.hidden {
                v["hidden"] = true.into();
            }
            v
        })
        .collect();
    Ok(ToolOutput::json(json!({ "apps": apps, "note": UNTRUSTED_NOTE })))
}

fn rect_json(m: &Mapping, r: &Rect) -> Value {
    let p = m.rect_to_pixels(r);
    json!({ "x": p.x.round(), "y": p.y.round(), "width": p.width.round(), "height": p.height.round() })
}

fn list_windows(engine: &Engine, a: ListWindowsArgs) -> R {
    let m = engine.mapping(None)?;
    let windows: Vec<Value> = engine
        .backend
        .apps
        .windows()?
        .iter()
        .filter(|w| a.pid.is_none_or(|p| w.pid == p) && (a.include_offscreen || w.on_screen))
        .map(|w| {
            json!({ "id": w.id.0, "pid": w.pid, "app": w.app_name, "title": w.title, "bounds": rect_json(&m, &w.bounds), "on_screen": w.on_screen })
        })
        .collect();
    Ok(ToolOutput::json(
        json!({ "windows": windows, "coordinates": engine.coords_label(&m), "note": UNTRUSTED_NOTE }),
    ))
}

/// Check an app reference: a name, a bundle id, or an absolute path to a `.app` bundle.
/// Other paths are refused, since launching an arbitrary file can run arbitrary code.
pub(super) fn check_app(app: &str) -> Result<&str, ToolError> {
    let app = app.trim();
    too_long("app", app.len(), MAX_NAME_CHARS)?;
    if app.is_empty() || app.chars().any(char::is_control) {
        return Err(ToolError::Invalid("app must be a non-empty single line".into()));
    }
    if app.contains('/') {
        let path = app.trim_end_matches('/');
        let ok = path.starts_with('/')
            && path.ends_with(".app")
            && !path.split('/').any(|part| part == ".." || part == ".");
        if !ok {
            return Err(ToolError::Invalid(
                "app paths must be absolute paths to a .app bundle without `..`; or give a name or bundle id"
                    .into(),
            ));
        }
    }
    Ok(app)
}

/// The scheme of a URL (`https` in `https://x`), or `None` for a plain path or relative text.
fn url_scheme(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once(':')?;
    let mut chars = scheme.chars();
    let valid = scheme.len() >= 2
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    valid.then_some(scheme)
}

/// Apply the `open_url_schemes` policy.
pub(super) fn check_url<'a>(allowed: &[String], url: &'a str) -> Result<&'a str, ToolError> {
    let url = url.trim();
    too_long("url", url.len(), MAX_URL_CHARS)?;
    if url.is_empty() || url.chars().any(char::is_control) {
        return Err(ToolError::Invalid("url must be a single non-empty line".into()));
    }
    if allowed.iter().any(|s| s == "*") {
        return Ok(url);
    }
    let scheme = url_scheme(url).map(str::to_ascii_lowercase);
    // No scheme means a file path, which is what the `file` scheme stands for.
    let wanted = scheme.as_deref().unwrap_or("file");
    if allowed.iter().any(|s| s.eq_ignore_ascii_case(wanted)) {
        return Ok(url);
    }
    Err(ToolError::Invalid(format!(
        "this server only opens {} URLs ({} is not allowed; the operator can change CU_MCP_OPEN_URL_SCHEMES)",
        allowed.join(", "),
        if scheme.is_some() { format!("scheme {wanted:?}") } else { "a file path".to_string() },
    )))
}

fn launch_app(engine: &Engine, a: LaunchArgs, ctx: &Ctx<'_>) -> R {
    let app = check_app(&a.app)?;
    let pid = engine.act(ctx, Intent::Launch(app.to_string()), || engine.backend.apps.launch(app))?;
    Ok(ToolOutput::json(json!({ "pid": pid })))
}

fn activate_app(engine: &Engine, a: ActivateArgs, ctx: &Ctx<'_>) -> R {
    let pid = match (a.pid, a.app) {
        (Some(p), None) => p,
        (None, Some(name)) => {
            too_long("app", name.len(), MAX_NAME_CHARS)?;
            let n = name.trim().to_lowercase();
            engine
                .backend
                .apps
                .running_apps()?
                .into_iter()
                .find(|x| {
                    x.name.to_lowercase() == n
                        || x.bundle_id.as_deref().is_some_and(|b| b.to_lowercase() == n)
                })
                .map(|x| x.pid)
                .ok_or_else(|| {
                    ToolError::Invalid(format!("no running app named {name:?}; use launch_app or list_apps"))
                })?
        }
        _ => return Err(ToolError::Invalid("give exactly one of pid or app".into())),
    };
    engine.act(ctx, Intent::Activate(pid), || engine.backend.apps.activate(pid))?;
    Ok(ToolOutput::text(format!("activated pid {pid}")))
}

fn focus_window(engine: &Engine, a: FocusWindowArgs, ctx: &Ctx<'_>) -> R {
    let id = WindowId(a.window_id);
    engine.act(ctx, Intent::FocusWindow(id), || engine.backend.apps.focus_window(id))?;
    Ok(ToolOutput::text(format!("focused window {}", a.window_id)))
}

fn open_url(engine: &Engine, a: OpenArgs, ctx: &Ctx<'_>) -> R {
    let url = check_url(&engine.config.open_url_schemes, &a.url)?;
    engine.act(ctx, Intent::Open(url.to_string()), || engine.backend.apps.open(url))?;
    Ok(ToolOutput::text(format!("opened {url}")))
}

fn find_text(engine: &Engine, a: FindTextArgs) -> R {
    too_long("text", a.text.as_deref().map_or(0, str::len), MAX_QUERY_CHARS)?;
    let target = capture_target(engine, a.window_id, None, a.region)?;
    let frame = engine.backend.screen.capture(&CaptureOptions::target(target))?;
    let regions = engine.backend.recognize_text(&frame)?;
    let m = engine.mapping(None)?;
    let needle = a.text.as_deref().map(str::to_lowercase);
    let limit = a.limit.unwrap_or(50).clamp(1, 500);
    let matches: Vec<Value> = regions
        .iter()
        .filter(|r| needle.as_ref().is_none_or(|n| r.text.to_lowercase().contains(n.as_str())))
        .take(limit)
        .map(|r| {
            let b = m.rect_to_pixels(&r.bounds);
            json!({
                "text": r.text,
                "x": b.x.round(), "y": b.y.round(), "width": b.width.round(), "height": b.height.round(),
                "center": [b.center().x.round(), b.center().y.round()],
                "confidence": (f64::from(r.confidence) * 100.0).round() / 100.0,
            })
        })
        .collect();
    Ok(ToolOutput::json(
        json!({ "matches": matches, "coordinates": engine.coords_label(&m), "note": UNTRUSTED_NOTE }),
    ))
}

fn wait(engine: &Engine, a: WaitArgs, ctx: &Ctx<'_>) -> R {
    use super::wait::{Condition, Target};
    let max = engine.config.max_wait_ms;
    for t in [&a.text, &a.element_text, &a.element_role] {
        too_long("text", t.as_deref().map_or(0, str::len), MAX_QUERY_CHARS)?;
    }
    let has_element = a.element_text.is_some() || a.element_role.is_some();
    if a.text.is_none() && !has_element {
        let ms =
            a.ms.ok_or_else(|| ToolError::Invalid("give ms, text, or element_text/element_role".into()))?
                .min(max);
        if !ctx.cancel.sleep(Duration::from_millis(u64::from(ms))) {
            return Err(ToolError::Cancelled);
        }
        return Ok(ToolOutput::text(format!("waited {ms} ms")));
    }
    let timeout = Duration::from_millis(u64::from(a.timeout_ms.unwrap_or(10_000).min(max)));
    // Present-together semantics: with `gone`, both must be absent at once.
    let mut all = Vec::new();
    if let Some(text) = &a.text {
        all.push(Condition::Text {
            needle: text.to_lowercase(),
            gone: a.gone,
            seen: None,
            max_nodes: super::wait::search_nodes(engine),
        });
    }
    if has_element {
        all.push(Condition::Element {
            target: Target::Query { text: a.element_text.clone(), role: a.element_role.clone() },
            state: super::wait::State::Exists,
            value: None,
            gone: a.gone,
            max_nodes: engine.config.tree_max_nodes.saturating_mul(5),
        });
    }
    let condition = if all.len() == 1 { all.remove(0) } else { Condition::All(all) };
    let what = match (&a.text, has_element) {
        (Some(t), false) => format!("text {t:?}"),
        (None, true) => "element".to_string(),
        _ => "text and element".to_string(),
    };
    Ok(match super::wait::run(engine, ctx, condition, timeout)? {
        super::wait::Waited::Met(elapsed) => ToolOutput::text(format!(
            "{what} {} after {} ms",
            if a.gone { "gone" } else { "found" },
            elapsed.as_millis()
        )),
        super::wait::Waited::TimedOut(_) => ToolOutput::error(format!(
            "timed out after {} ms waiting for {what} to {}",
            timeout.as_millis(),
            if a.gone { "disappear" } else { "appear" }
        )),
    })
}

fn batch(engine: &Engine, a: BatchArgs, ctx: &Ctx<'_>) -> R {
    let n = a.actions.len();
    if n == 0 || n > MAX_BATCH {
        return Err(ToolError::Invalid(format!("actions must have 1 to {MAX_BATCH} steps")));
    }
    if let Some(settle) = &a.settle {
        settle_spec(engine, Some(settle), false)?;
    }
    let observe = a.observe.unwrap_or_else(|| default_batch_observe(engine));
    let stop_on_error = a.stop_on_error.unwrap_or(true);
    let pause = Duration::from_millis(u64::from(a.pause_ms.min(5000)));
    let shot_size = if observe == Observe::Screenshot { a.max_dimension } else { None };
    // The screen before the batch: the first step's "before" picture and, when the last step
    // does not settle, what the final observation's settle compares against.
    let baseline = (observe != Observe::None && engine.config.settle_ms > 0)
        .then(|| observe::before(engine, shot_size))
        .flatten();
    if shot_size.is_none() {
        ctx.carry.replace(baseline.clone());
    }
    let started = Instant::now();
    let mut summary = String::new();
    let mut times: Vec<u128> = Vec::with_capacity(n);
    let mut failures: Vec<(usize, String)> = Vec::new();
    // The settle of the last step that ran, if it settled.
    let mut last_settled: Option<observe::Settled> = None;
    for (i, step) in a.actions.iter().enumerate() {
        ctx.check_cancelled()?;
        if ctx.input_required.borrow().is_some() {
            // The call is answered with a request for confirmation; it will be retried whole.
            ctx.carry.take();
            return Ok(ToolOutput::error(summary));
        }
        let step_started = Instant::now();
        ctx.step_settled.take();
        let (name, line, ok) = match step {
            Value::Object(obj) => {
                let mut args = obj.clone();
                match args.remove("tool") {
                    Some(Value::String(name)) if !BATCHABLE.contains(&name.as_str()) => {
                        let line = format!("ERROR: {name:?} cannot run inside batch");
                        (name, line, false)
                    }
                    Some(Value::String(name)) if engine.tool(&name).is_none() => {
                        let line = format!("ERROR: tool {name:?} is not enabled on this server");
                        (name, line, false)
                    }
                    Some(Value::String(name)) => {
                        ctx.progress(i as f64, Some(n as f64 + 1.0), &format!("step {}/{n}: {name}", i + 1));
                        // The batch's `settle` applies to every acting step without its own.
                        let settles =
                            OBSERVING.contains(&name.as_str()) && name != "wait" && name != "wait_for";
                        if let (true, Some(settle)) = (settles, &a.settle) {
                            args.entry("settle").or_insert_with(|| settle.clone());
                        }
                        ctx.in_batch.set(true);
                        let result = run(engine, &name, &Value::Object(args), ctx);
                        ctx.in_batch.set(false);
                        // A person's answer covers the step it was asked for, whose action the
                        // prompt described, and not later steps: once a step has acted, the next
                        // action that needs confirmation is asked about on its own (or, when
                        // the protocol cannot ask mid-call, decided by the host).
                        if ctx.performed.get() {
                            ctx.confirmation.set(None);
                        }
                        match result {
                            Ok(out) => {
                                let text = out
                                    .content
                                    .iter()
                                    .filter_map(|c| c["text"].as_str())
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                let ok = !out.is_error;
                                (name, if ok { text } else { format!("ERROR: {text}") }, ok)
                            }
                            Err(ToolError::Cancelled) => {
                                ctx.carry.take();
                                return Err(ToolError::Cancelled);
                            }
                            Err(e) => (name, format!("ERROR: {}", e.message()), false),
                        }
                    }
                    _ => ("?".to_string(), "ERROR: step needs a string \"tool\" field".to_string(), false),
                }
            }
            _ => ("?".to_string(), "ERROR: each step must be an object".to_string(), false),
        };
        times.push(step_started.elapsed().as_millis());
        last_settled = ctx.step_settled.take();
        ctx.log(LogLevel::Info, json!({ "step": i + 1, "tool": name, "ok": ok }));
        summary.push_str(&format!("{}. {name}: {}\n", i + 1, line.trim_end()));
        if !ok {
            failures.push((i + 1, name));
            if stop_on_error {
                let (step, name) = &failures[0];
                summary.push_str(&format!("step {step} ({name}) failed"));
                if i + 1 < n {
                    summary.push_str(&format!(": stopped; {} remaining step(s) skipped", n - i - 1));
                }
                summary.push('\n');
                break;
            }
        }
        if i + 1 < n && !pause.is_zero() {
            ctx.carry.take();
            if !ctx.cancel.sleep(pause) {
                return Err(ToolError::Cancelled);
            }
        }
    }
    ctx.carry.take();
    ctx.check_cancelled()?;
    if ctx.input_required.borrow().is_some() {
        return Ok(ToolOutput::error(summary));
    }
    if !stop_on_error && !failures.is_empty() {
        let steps: Vec<String> = failures.iter().map(|(step, _)| step.to_string()).collect();
        summary.push_str(&format!("failed steps: {}\n", steps.join(", ")));
    }
    if n > 1 {
        let each: Vec<String> = times.iter().map(u128::to_string).collect();
        summary.push_str(&format!("step ms: {}; total {}\n", each.join(" "), started.elapsed().as_millis()));
    }
    ctx.progress(n as f64, Some(n as f64 + 1.0), "observing");
    let mut content = Vec::new();
    if observe != Observe::None {
        // The last step's settle already calmed the screen; otherwise settle now, against the
        // screen as it was before the batch.
        let stepwise = last_settled.is_some();
        let settled = match (last_settled, baseline) {
            (Some(last), _) => Ok(Some(last)),
            (None, Some(baseline)) => observe::settle_screen(
                engine,
                ctx,
                Some(baseline),
                shot_size,
                SettleSpec::from_config(&engine.config),
            ),
            (None, None) => Ok(None),
        };
        let observed = settled.and_then(|settled| {
            // Steps that settled said so on their own lines.
            if let (Some(s), false) = (&settled, stepwise) {
                summary.push_str(&format!("effect: {}\n", s.effect.text()));
            }
            match observe {
                Observe::Screenshot => {
                    let shot = observe::settled_screenshot(
                        engine,
                        ctx,
                        a.max_dimension,
                        a.format,
                        settled.as_ref(),
                    )?;
                    summary.push_str(&format!(
                        "observation: screenshot #{} ({}x{}); coordinates now refer to it\n",
                        shot.mapping.id, shot.mapping.width, shot.mapping.height
                    ));
                    Ok(image_block(&shot))
                }
                _ => Ok(text_block(observe::settled_tree(
                    engine,
                    ctx,
                    observe == Observe::Diff,
                    settled.as_ref(),
                )?)),
            }
        });
        match observed {
            Ok(block) => content.push(block),
            Err(ToolError::Cancelled) => return Err(ToolError::Cancelled),
            Err(e) => summary.push_str(&format!("observation failed: {}\n", e.message())),
        }
    }
    content.insert(0, text_block(summary));
    Ok(ToolOutput { content, structured: None, is_error: !failures.is_empty() })
}

/// The name of the default batch observation, for the tool description.
pub(super) fn default_batch_observe_name(config: &crate::config::Config) -> &'static str {
    match config.observe {
        ObserveMode::None | ObserveMode::Screenshot => "screenshot",
        ObserveMode::Tree => "tree",
        ObserveMode::Diff => "diff",
    }
}

/// What a batch returns when it does not say: the server's configured `observe` mode, or a
/// screenshot when none is configured.
fn default_batch_observe(engine: &Engine) -> Observe {
    match engine.config.observe {
        ObserveMode::None | ObserveMode::Screenshot => Observe::Screenshot,
        ObserveMode::Tree => Observe::Tree,
        ObserveMode::Diff => Observe::Diff,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(ax_action("press"), "AXPress");
        assert_eq!(ax_action("show_menu"), "AXShowMenu");
        assert_eq!(ax_action("AXRaise"), "AXRaise");
        assert_eq!(num(3.0), "3");
        assert_eq!(num(3.25), "3.2");
        assert_eq!(Direction::Down.delta(2.0), (0.0, 80.0));
        let m = modifiers(&[Modifier::Cmd, Modifier::Shift]);
        assert!(m.cmd && m.shift && !m.alt);
    }

    #[test]
    fn url_and_app_policy() {
        let web: Vec<String> = ["http", "https", "mailto"].map(String::from).to_vec();
        assert_eq!(check_url(&web, " https://example.com/a?b=c ").unwrap(), "https://example.com/a?b=c");
        assert!(check_url(&web, "HTTPS://example.com").is_ok());
        assert!(check_url(&web, "mailto:a@example.com").is_ok());
        for bad in [
            "file:///etc/passwd",
            "/Users/me/run.command",
            "~/x.app",
            "javascript:alert(1)",
            "x-apple.systempreferences:com.apple.preference.security",
            "ssh://host",
            "",
            "https://a\nb",
        ] {
            assert!(check_url(&web, bad).is_err(), "{bad:?}");
        }
        let files: Vec<String> = vec!["file".into()];
        assert!(check_url(&files, "/tmp/a.txt").is_ok() && check_url(&files, "file:///tmp/a.txt").is_ok());
        assert!(check_url(&files, "https://example.com").is_err());
        assert!(check_url(&["*".to_string()], "anything:goes").is_ok());
        assert!(check_url(&["*".to_string()], &"a".repeat(MAX_URL_CHARS + 1)).is_err());

        assert_eq!(check_app(" Safari ").unwrap(), "Safari");
        assert!(check_app("com.apple.Safari").is_ok());
        assert!(
            check_app("/Applications/Safari.app").is_ok() && check_app("/Applications/Safari.app/").is_ok()
        );
        for bad in
            ["/tmp/evil.command", "../Evil.app", "/Applications/../tmp/Evil.app", "rel/Evil.app", "", "a\nb"]
        {
            assert!(check_app(bad).is_err(), "{bad:?}");
        }
    }
}
