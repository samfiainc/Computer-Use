//! Acting, then waiting until the UI is actually stable, then looking: `--settle` and
//! `--observe MODE` on every acting command, and background delivery (`--window`, `--app`) on
//! the input commands.
//!
//! Without those flags an acting command performs its actions and prints nothing, exactly as
//! before. With them, one invocation acts, waits through cu-wait until the screen has gone
//! quiet (or it is clear that nothing is going to happen), and reports what happened:
//! `settled`, `unsettled` (still changing at the deadline) or `no_change`.

use std::time::{Duration, Instant};

use cu_core::{Action, Backend, CaptureOptions, Error, Frame, Result};
use cu_observe::{DeltaRenderOptions, Format, RenderOptions};
use cu_wait::{SettleOptions, SettleOutcome, Waiter};
use serde_json::{json, Value};

use crate::args::Parsed;
use crate::ctx::{Background, Ctx};
use crate::output::Out;

/// What to print about the screen once it has settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ObserveMode {
    #[default]
    None,
    /// The indexed outline of the frontmost app, as `cu tree` prints it.
    Tree,
    /// What changed in that outline since before the action.
    Diff,
    /// A PNG of the settled screen.
    Screenshot,
}

impl ObserveMode {
    pub fn parse(v: &str) -> Result<Self> {
        Ok(match v {
            "none" => ObserveMode::None,
            "tree" | "ui_tree" => ObserveMode::Tree,
            "diff" => ObserveMode::Diff,
            "screenshot" => ObserveMode::Screenshot,
            other => {
                return Err(Error::InvalidArgument(format!(
                    "--observe: unknown mode {other:?} (none, tree, diff, screenshot)"
                )))
            }
        })
    }
}

/// What an acting command does after its actions.
#[derive(Debug, Clone, PartialEq)]
pub struct After {
    pub observe: ObserveMode,
    /// Give up waiting for stability after this long (the result then says `unsettled`).
    pub max_wait: Duration,
    /// How long the screen must stay unchanged to count as stable.
    pub quiet: Option<Duration>,
    /// Where `--observe screenshot` writes its PNG.
    pub output: Option<String>,
}

impl After {
    const DEFAULT: After =
        After { observe: ObserveMode::None, max_wait: Duration::from_secs(3), quiet: None, output: None };

    /// From the `settle`, `observe`, `settle_timeout_ms` and `settle_quiet_ms` keys of a JSON
    /// action step (removing them from `step`), falling back to the session default.
    pub fn from_step(ctx: &Ctx, step: &mut serde_json::Map<String, Value>) -> Result<Option<After>> {
        let settle = step.remove("settle").and_then(|v| v.as_bool()).unwrap_or(false);
        let observe = match step.remove("observe") {
            None | Some(Value::Null) => None,
            Some(Value::String(mode)) => Some(ObserveMode::parse(&mode)?),
            Some(other) => {
                return Err(Error::InvalidArgument(format!("\"observe\" must be a string, got {other}")))
            }
        };
        let ms = |v: Option<Value>| v.and_then(|v| v.as_u64()).map(Duration::from_millis);
        let (timeout, quiet) = (ms(step.remove("settle_timeout_ms")), ms(step.remove("settle_quiet_ms")));
        let asked = settle || observe.is_some_and(|o| o != ObserveMode::None);
        let mut after = match (&ctx.default_after, asked) {
            (Some(default), _) if asked || observe.is_none() => default.clone(),
            (None, true) => After::DEFAULT,
            _ => return Ok(None),
        };
        if let Some(o) = observe {
            after.observe = o;
        }
        if let Some(t) = timeout {
            after.max_wait = t;
        }
        after.quiet = quiet.or(after.quiet);
        Ok(Some(after))
    }

    /// From `--settle`, `--observe`, `--settle-timeout`, `--settle-quiet`, `--observe-output`,
    /// falling back to the session-wide default of `run --settle`. `None`: just act.
    pub fn from_args(ctx: &Ctx, p: &Parsed) -> Result<Option<After>> {
        let observe = p.get("observe").map(ObserveMode::parse).transpose()?;
        let asked = p.has("settle") || observe.is_some_and(|o| o != ObserveMode::None);
        let mut after = match (&ctx.default_after, asked) {
            (Some(default), _) if asked || observe.is_none() => default.clone(),
            (None, true) => After::DEFAULT,
            // Nothing asked for, or `--observe none` switching a session default off.
            _ => return Ok(None),
        };
        if let Some(o) = observe {
            after.observe = o;
        }
        if let Some(ms) = p.num::<u64>("settle-timeout")? {
            after.max_wait = Duration::from_millis(ms);
        }
        if let Some(ms) = p.num::<u64>("settle-quiet")? {
            after.quiet = Some(Duration::from_millis(ms));
        }
        if let Some(path) = p.get("observe-output") {
            after.output = Some(path.to_string());
        }
        Ok(Some(after))
    }
}

/// How the screen reacted, as cu-wait's `ActEffect` spells it.
fn effect(changed: bool, stable: bool) -> &'static str {
    match (changed, stable) {
        (false, _) => "no_change",
        (true, true) => "settled",
        (true, false) => "unsettled",
    }
}

fn headline(effect: &str, elapsed_ms: f64, fraction: Option<f64>) -> String {
    match effect {
        "no_change" => format!("nothing changed (waited {elapsed_ms:.0} ms)"),
        "settled" => match fraction {
            Some(f) => format!("settled after {elapsed_ms:.0} ms ({:.1}% of the screen changed)", f * 100.0),
            None => format!("settled after {elapsed_ms:.0} ms"),
        },
        _ => format!("still changing after {elapsed_ms:.0} ms"),
    }
}

/// The outcome of the wait, however it was run.
struct Settled {
    value: Value,
    text: String,
    frame: Option<Frame>,
}

fn settled(
    changed: bool,
    stable: bool,
    elapsed: Duration,
    via: &str,
    mut detail: Value,
    frame: Option<Frame>,
) -> Settled {
    let effect = effect(changed, stable);
    let elapsed_ms = elapsed.as_secs_f64() * 1e3;
    let fraction = detail.get("changed_fraction").and_then(Value::as_f64).filter(|_| changed);
    let mut value = json!({
        "effect": effect,
        "changed": changed,
        "nothing_changed": !changed,
        "stable": stable,
        "elapsed_ms": elapsed_ms,
        "via": via,
    });
    if let (Some(map), Some(extra)) = (value.as_object_mut(), detail.as_object_mut()) {
        for (k, v) in std::mem::take(extra) {
            map.entry(k).or_insert(v);
        }
    }
    Settled { value, text: headline(effect, elapsed_ms, fraction), frame }
}

/// Local path: capture a baseline, act, then let cu-wait watch the screen.
fn settle_locally(
    backend: &Backend,
    after: &After,
    act: impl FnOnce(&Backend) -> Result<Out>,
) -> Result<(Out, Settled)> {
    // The baseline comes first: if the screen cannot be watched (no Screen Recording
    // permission) the command fails before anything was performed.
    let capture = CaptureOptions::default();
    let baseline = backend.screen.capture(&capture)?;
    let started = Instant::now();
    let out = act(backend)?;
    let mut options = SettleOptions { max_wait: after.max_wait, capture, ..SettleOptions::after_action() };
    if let Some(quiet) = after.quiet {
        options.quiet = quiet;
    }
    options.baseline = Some(baseline);
    let mut report = Waiter::new(backend.clone()).settle(&options)?;
    let frame = report.frame.take();
    let stable = report.outcome == SettleOutcome::Stable;
    let detail = serde_json::to_value(&report).map_err(|e| Error::other(e.to_string()))?;
    Ok((out, settled(report.changed, stable, started.elapsed(), "local", detail, frame)))
}

/// Daemon path: actions, the wait for stability and the capture are one round trip
/// (`act_and_observe`). "Did anything change" is judged against the previous settled frame of
/// this session, or against one extra baseline capture.
#[cfg(any(unix, windows))]
fn settle_through_daemon(
    ctx: &mut Ctx,
    client: &cu_daemon::Client,
    after: &After,
    actions: &[Action],
) -> Result<Settled> {
    use cu_daemon::{ActAndObserve, Condition, Transport};
    use cu_wait::{DiffScope, FrameDiffer, SampledDiffer};

    let capture = CaptureOptions::default();
    let baseline = match ctx.settled_frame.take() {
        Some(frame) => frame,
        None => client
            .capture_view(&capture)?
            .to_frame()?
            .ok_or_else(|| Error::other("baseline frame was recycled"))?,
    };
    let quiet = after.quiet.unwrap_or(Duration::from_millis(200));
    let step = ActAndObserve {
        actions: actions.to_vec(),
        stop_on_error: true,
        until: Some(Condition::FrameStable { quiet_ms: quiet.as_millis() as u32, capture }),
        timeout_ms: (after.max_wait.as_millis() as u32).max(1),
        poll_ms: 0,
        capture: Some(capture),
        transport: Transport::Auto,
    };
    let started = Instant::now();
    let (observation, view) = client.act_and_observe(step)?;
    if let Some((index, error)) = observation.batch.first_error() {
        let error = error.clone().into_error();
        return Err(if actions.len() > 1 {
            Error::other(format!("action {} of {} failed: {error}", index + 1, actions.len()))
        } else {
            error
        });
    }
    if let Some(why) = &observation.batch.aborted {
        return Err(Error::Cancelled(format!("the daemon stopped the actions: {why}")));
    }
    let frame = match view {
        Some(view) => view.to_frame()?,
        None => None,
    };
    let stable = observation.wait.is_some_and(|w| w.met);
    let delta = frame
        .as_ref()
        .map(|f| SampledDiffer::default().diff(&baseline, f, &DiffScope { region: None, masks: &[] }));
    let changed = delta.as_ref().is_some_and(|d| !d.is_empty());
    let area = baseline.bounds.width * baseline.bounds.height;
    let detail = json!({
        "changed_bounds": delta.as_ref().and_then(|d| d.bounds()),
        "changed_fraction": match &delta {
            Some(d) if changed && area > 0.0 => (d.area() / area).clamp(0.0, 1.0),
            _ => 0.0,
        },
        "daemon_wait": observation.wait,
    });
    Ok(settled(changed, stable, started.elapsed(), "daemon", detail, frame))
}

/// The observation printed after settling. Updates the session's numbering for tree modes.
fn observation(
    ctx: &mut Ctx,
    backend: &Backend,
    after: &After,
    before: Option<cu_observe::Observation>,
    frame: Option<&Frame>,
) -> Result<(Value, String)> {
    match after.observe {
        ObserveMode::None => Ok((Value::Null, String::new())),
        ObserveMode::Tree => {
            let obs = crate::cmd::ui::observe_for_marks(backend, None)?;
            let rendered = obs.render(&RenderOptions::new(Format::Outline));
            let value = json!({
                "mode": "tree",
                "text": rendered.text,
                "tokens": rendered.tokens,
                "marks_total": rendered.marks_total,
            });
            ctx.last_obs = Some(obs);
            Ok((value, rendered.text.trim_end().to_string()))
        }
        ObserveMode::Diff => {
            let obs = crate::cmd::ui::observe_for_marks(backend, None)?;
            let value;
            let text;
            match &before {
                Some(before) => {
                    let delta = obs.diff(before);
                    text = delta.render(&DeltaRenderOptions::default()).trim_end().to_string();
                    value = json!({ "mode": "diff", "text": text, "empty": delta.is_empty(),
                                    "changes": delta.len(), "delta": delta });
                }
                None => {
                    // Nothing to compare with (the tree could not be read before): show it all.
                    let rendered = obs.render(&RenderOptions::new(Format::Outline));
                    text = rendered.text.trim_end().to_string();
                    value = json!({ "mode": "tree", "text": rendered.text, "tokens": rendered.tokens,
                                    "marks_total": rendered.marks_total });
                }
            }
            ctx.last_obs = Some(obs);
            Ok((value, text))
        }
        ObserveMode::Screenshot => {
            let owned;
            let frame = match frame {
                Some(f) => f,
                None => {
                    owned = backend.screen.capture(&CaptureOptions::default())?;
                    &owned
                }
            };
            let mut encoder = cu_image::Encoder::new();
            let encoded = encoder.encode(frame, &cu_image::EncodeOptions::png())?;
            let info = encoded.info;
            let mut value = json!({
                "mode": "screenshot",
                "format": info.format.mime(),
                "width": info.width,
                "height": info.height,
                "bytes": encoded.bytes.len(),
                "bounds": info.bounds,
            });
            let text = match &after.output {
                Some(path) => {
                    crate::output::write_private(path, encoded.bytes)?;
                    value["path"] = json!(path);
                    format!("{path}: {}x{} {}", info.width, info.height, info.format.mime())
                }
                None => {
                    value["base64"] = json!(cu_image::base64::encode(encoded.bytes));
                    String::new()
                }
            };
            Ok((value, text))
        }
    }
}

/// Run `act`, and when the command asked for it (`--settle`, `--observe`), wait for the UI to
/// settle and append what happened to the command's own result: `changed`, `settle` and
/// `observation` in JSON, a headline plus the observation in text.
///
/// `actions` are the cu-core actions `act` is about to perform, when it performs nothing
/// else: they let the daemon do the whole step in one round trip.
pub fn around(
    ctx: &mut Ctx,
    p: &Parsed,
    actions: Option<&[Action]>,
    act: impl FnOnce(&Backend) -> Result<Out>,
) -> Result<Out> {
    let after = After::from_args(ctx, p)?;
    around_with(ctx, after, actions, act)
}

/// [`around`] with the post-action behaviour already decided (`None`: just act).
pub fn around_with(
    ctx: &mut Ctx,
    after: Option<After>,
    actions: Option<&[Action]>,
    act: impl FnOnce(&Backend) -> Result<Out>,
) -> Result<Out> {
    let backend = ctx.backend()?;
    let Some(after) = after else {
        return act(&backend);
    };
    if after.observe == ObserveMode::Screenshot && after.output.is_none() && !ctx.g.json && !ctx.session {
        return Err(Error::InvalidArgument(
            "--observe screenshot needs --observe-output PATH (or --json for base64)".into(),
        ));
    }
    // The tree before the action, for `diff`: the session's last observation when there is
    // one (what the caller last saw), else a fresh read.
    let before = match after.observe {
        ObserveMode::Diff => match ctx.last_obs.take() {
            Some(obs) => Some(obs),
            None => crate::cmd::ui::observe_for_marks(&backend, None).ok(),
        },
        _ => None,
    };

    #[cfg(any(unix, windows))]
    let via_daemon = match (actions, ctx.daemon_client().cloned()) {
        (Some(actions), Some(client))
            if ctx.unwrapped() && client.has_capability(cu_daemon::capability::ACT_AND_OBSERVE) =>
        {
            Some((actions, client))
        }
        _ => None,
    };
    #[cfg(any(unix, windows))]
    let (mut out, settled) = match via_daemon {
        Some((actions, client)) => {
            let settled = settle_through_daemon(ctx, &client, &after, actions)?;
            // The command's own result is what it would have reported after performing.
            (Out::new(json!({ "actions": actions }), ""), settled)
        }
        None => settle_locally(&backend, &after, act)?,
    };
    #[cfg(not(any(unix, windows)))]
    let (mut out, settled) = {
        let _ = actions;
        settle_locally(&backend, &after, act)?
    };

    let (observed, observed_text) = observation(ctx, &backend, &after, before, settled.frame.as_ref())?;
    ctx.settled_frame = settled.frame;
    if !out.value.is_object() {
        out.value = json!({});
    }
    out.value["changed"] = settled.value["changed"].clone();
    out.value["settle"] = settled.value;
    if !observed.is_null() {
        out.value["observation"] = observed;
    }
    let mut lines = Vec::new();
    if !out.text.is_empty() {
        lines.push(std::mem::take(&mut out.text));
    }
    lines.push(settled.text);
    if !observed_text.is_empty() {
        lines.push(observed_text);
    }
    out.text = lines.join("\n");
    out.raw = None;
    Ok(out)
}

/// Perform `actions` in order and report them (`{"actions": [...]}` plus `extra`'s fields),
/// honouring `--settle` / `--observe`.
pub fn perform(ctx: &mut Ctx, p: &Parsed, actions: Vec<Action>, extra: Value) -> Result<Out> {
    perform_to(ctx, p, actions, extra, None)
}

/// [`perform`] for the pointer and keyboard commands, which also take `--window` / `--app`
/// to deliver their input in the background.
pub fn perform_input(ctx: &mut Ctx, p: &Parsed, actions: Vec<Action>) -> Result<Out> {
    let background = background_target(ctx, p)?;
    perform_to(ctx, p, actions, Value::Null, background)
}

fn perform_to(
    ctx: &mut Ctx,
    p: &Parsed,
    actions: Vec<Action>,
    extra: Value,
    background: Option<Background>,
) -> Result<Out> {
    if let Some(target) = &background {
        refuse_outside(target, &actions)?;
        ctx.set_background(Some(target))?;
    }
    // Background delivery is in-process only, so it never takes the daemon shortcut.
    let fast = if background.is_none() { Some(actions.as_slice()) } else { None };
    let result = around(ctx, p, fast, |backend| {
        for a in &actions {
            backend.perform(a)?;
        }
        Ok(Out::new(json!({ "actions": actions }), ""))
    });
    if background.is_some() {
        ctx.set_background(None)?;
    }
    let mut out = result?;
    if let (Some(map), Value::Object(extra)) = (out.value.as_object_mut(), extra) {
        for (k, v) in extra {
            map.insert(k, v);
        }
    }
    if let Some(t) = &background {
        out.value["delivery"] = json!({
            "mode": "background",
            "pid": t.pid,
            "app": t.app,
            "window": t.window,
            "bounds": t.bounds,
        });
    }
    Ok(out)
}

/// The background target named by `--window ID` or `--app NAME` on an input command.
fn background_target(ctx: &mut Ctx, p: &Parsed) -> Result<Option<Background>> {
    let (window, app) = (p.get("window"), p.get("app"));
    if window.is_none() && app.is_none() {
        return Ok(None);
    }
    let backend = ctx.backend()?;
    if let Some(w) = window {
        let id = crate::parse::window_id(w)?;
        let info = backend
            .apps
            .windows()?
            .into_iter()
            .find(|i| i.id == id)
            .ok_or_else(|| Error::NotFound(format!("no window {} (see `cu windows --all`)", id.0)))?;
        if let Some(app) = app {
            let pid = crate::parse::app_pid(&backend, app)?;
            if pid != info.pid {
                return Err(Error::InvalidArgument(format!(
                    "window {} belongs to {} (pid {}), not to {app:?}",
                    id.0, info.app_name, info.pid
                )));
            }
        }
        return Ok(Some(Background {
            pid: info.pid,
            app: info.app_name,
            window: Some(info.id),
            bounds: Some(info.bounds),
        }));
    }
    let app = crate::parse::find_app(&backend.apps.running_apps()?, app.unwrap_or_default())?;
    Ok(Some(Background { pid: app.pid, app: app.name, window: None, bounds: None }))
}

/// Refuse rather than misdeliver: a located action outside the target window's frame would
/// land in another window (cu-input enforces the same rule per event; checking here fails
/// before the first event of a multi-action command).
fn refuse_outside(target: &Background, actions: &[Action]) -> Result<()> {
    let Some(bounds) = target.bounds else { return Ok(()) };
    let mut points = Vec::new();
    for a in actions {
        match a {
            Action::MouseMove { to } => points.push(*to),
            Action::Click { at: Some(at), .. }
            | Action::MouseDown { at: Some(at), .. }
            | Action::Scroll { at: Some(at), .. } => points.push(*at),
            Action::Drag { path, .. } => points.extend(path.iter().copied()),
            _ => {}
        }
    }
    match points.into_iter().find(|p| !bounds.contains(*p)) {
        Some(p) => Err(Error::Blocked(format!(
            "{},{} is outside window {} of {} ({}); background input is refused rather than misdelivered",
            crate::output::num(p.x),
            crate::output::num(p.y),
            target.window.map_or(0, |w| w.0),
            target.app,
            crate::output::rect(&bounds),
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{Point, Rect, WindowId};

    #[test]
    fn effects_and_headlines() {
        assert_eq!(effect(false, true), "no_change");
        assert_eq!(effect(false, false), "no_change");
        assert_eq!(effect(true, true), "settled");
        assert_eq!(effect(true, false), "unsettled");
        assert!(headline("no_change", 250.0, None).starts_with("nothing changed"));
        assert_eq!(
            headline("settled", 120.4, Some(0.125)),
            "settled after 120 ms (12.5% of the screen changed)"
        );
        assert!(headline("unsettled", 3000.0, None).starts_with("still changing"));
        let s = settled(false, true, Duration::from_millis(250), "local", json!({ "samples": 3 }), None);
        assert_eq!(s.value["nothing_changed"], true);
        assert_eq!(s.value["effect"], "no_change");
        assert_eq!(s.value["samples"], 3);
        assert!(ObserveMode::parse("screenshot").is_ok() && ObserveMode::parse("video").is_err());
    }

    #[test]
    fn background_points_must_be_inside_the_window() {
        let target = Background {
            pid: 1,
            app: "App".into(),
            window: Some(WindowId(7)),
            bounds: Some(Rect::new(100.0, 100.0, 200.0, 100.0)),
        };
        assert!(refuse_outside(&target, &[Action::click(Point::new(150.0, 150.0))]).is_ok());
        let err = refuse_outside(&target, &[Action::click(Point::new(10.0, 10.0))]).unwrap_err();
        assert!(matches!(err, Error::Blocked(_)), "{err}");
        // Keys and whole-app targets have no location to check.
        assert!(refuse_outside(&target, &[Action::TypeText { text: "x".into() }]).is_ok());
        let app = Background { window: None, bounds: None, ..target };
        assert!(refuse_outside(&app, &[Action::click(Point::new(10.0, 10.0))]).is_ok());
    }
}
