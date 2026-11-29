//! Condition waits: `wait_for` (and the conditional form of `wait`) block until something is
//! true of the UI, with a deadline and cancellation. With the `wait` feature they run on
//! cu-wait's adaptive poller — event-driven for the kinds of change a host's `ChangeHub`
//! pushes — and `stable` is a cu-wait settle; without it, a fixed 150 ms poll.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use cu_core::{Backend, CaptureOptions, Element, ElementId, Error, Frame, Result, TreeOptions, TreeTarget};
use serde::Deserialize;

use super::{ElementRef, ToolError, ToolOutput};
use crate::engine::{Ctx, Engine};
use crate::tree::Query;

/// Poll interval without the `wait` feature.
#[cfg(not(feature = "wait"))]
const POLL: Duration = Duration::from_millis(150);
/// Default `wait_for` deadline.
pub const DEFAULT_TIMEOUT_MS: u32 = 5000;

/// The state an element wait waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    #[default]
    Exists,
    Enabled,
    Disabled,
    Focused,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitForArgs {
    element: Option<ElementRef>,
    state: Option<State>,
    value: Option<String>,
    text: Option<String>,
    app: Option<String>,
    window: Option<String>,
    #[serde(default)]
    stable: bool,
    #[serde(default)]
    gone: bool,
    timeout_ms: Option<u32>,
}

/// Which elements an element condition is about.
pub(super) enum Target {
    /// A backend handle (from an element index): one element is re-read per poll.
    Id(ElementId),
    /// Visible text and/or role, as `find_elements` matches them.
    Query { text: Option<String>, role: Option<String> },
    #[cfg(feature = "query")]
    Selector(cu_query::Selector),
}

impl Target {
    fn describe(&self) -> String {
        match self {
            Target::Id(id) => format!("element {id}"),
            Target::Query { text, role } => match (text, role) {
                (Some(t), Some(r)) => format!("{r} {t:?}"),
                (Some(t), None) => format!("element {t:?}"),
                (None, Some(r)) => format!("a {r}"),
                (None, None) => "an element".into(),
            },
            #[cfg(feature = "query")]
            Target::Selector(s) => format!("selector `{s}`"),
        }
    }
}

/// Something that can become true of the UI.
pub(super) enum Condition {
    Element {
        target: Target,
        state: State,
        value: Option<String>,
        gone: bool,
        max_nodes: u32,
    },
    /// Text recognised on the main display contains `needle` (lower-case).
    Text {
        needle: String,
        gone: bool,
        seen: Option<u64>,
    },
    /// The frontmost application's name or bundle id is `app`.
    App {
        app: String,
        gone: bool,
    },
    /// The frontmost window's title (or owning app) contains `title`.
    Window {
        title: String,
        gone: bool,
    },
    /// Every one of these at once.
    All(Vec<Condition>),
}

fn absent(e: &Error) -> bool {
    matches!(e, Error::NotFound(_) | Error::StaleElement(_))
}

fn element_line(e: &Element) -> String {
    let role = e.role.strip_prefix("AX").unwrap_or(&e.role).to_lowercase();
    match e.label() {
        Some(label) => format!("{role} {:?}", label.chars().take(80).collect::<String>()),
        None => role,
    }
}

/// A cheap fingerprint of a frame's pixels (every 8th row), to skip OCR on an unchanged screen.
fn frame_signature(f: &Frame) -> u64 {
    let mut h = DefaultHasher::new();
    (f.width, f.height).hash(&mut h);
    for y in (0..f.height).step_by(8) {
        f.row(y).hash(&mut h);
    }
    h.finish()
}

impl Condition {
    /// Check once. `Ok(Some(what))` when the condition holds, describing what was found.
    pub(super) fn check(&mut self, backend: &Backend) -> Result<Option<String>> {
        match self {
            Condition::Element { target, state, value, gone, max_nodes } => {
                let holds = |e: &Element| {
                    let state_ok = match state {
                        State::Exists => true,
                        State::Enabled => e.enabled,
                        State::Disabled => !e.enabled,
                        State::Focused => e.focused,
                    };
                    let value_ok = value.as_deref().is_none_or(|want| {
                        e.value.as_deref().is_some_and(|v| v.to_lowercase().contains(want))
                    });
                    state_ok && value_ok
                };
                // Some(found): a matching element satisfies the state; None: none does.
                let found: Option<String> = match target {
                    Target::Id(id) => match backend.accessibility.element(id) {
                        Ok(e) => holds(&e).then(|| element_line(&e)),
                        Err(e) if absent(&e) => None,
                        Err(e) => return Err(e),
                    },
                    _ => {
                        let options = TreeOptions {
                            target: TreeTarget::FocusedApp,
                            max_nodes: Some(*max_nodes),
                            visible_only: true,
                            timeout_ms: 3000,
                            ..TreeOptions::default()
                        };
                        let tree = match backend.accessibility.tree(&options) {
                            Ok(tree) => tree,
                            Err(e) if absent(&e) => return Ok(gone.then(|| "gone".into())),
                            Err(e) => return Err(e),
                        };
                        match target {
                            Target::Query { text, role } => {
                                let q = Query { text: text.as_deref(), role: role.as_deref() };
                                tree.root
                                    .iter()
                                    .map(|(e, _)| e)
                                    .find(|e| q.matches(e) && holds(e))
                                    .map(element_line)
                            }
                            #[cfg(feature = "query")]
                            Target::Selector(selector) => selector
                                .select_all(&tree)
                                .into_iter()
                                .map(|m| m.element)
                                .find(|e| holds(e))
                                .map(element_line),
                            Target::Id(_) => unreachable!("handled above"),
                        }
                    }
                };
                Ok(match (*gone, found) {
                    (false, found) => found,
                    (true, None) => Some("gone".into()),
                    (true, Some(_)) => None,
                })
            }
            Condition::Text { needle, gone, seen } => {
                if backend.ocr.is_none() {
                    return Err(Error::Unsupported("no text recognizer configured".into()));
                }
                let frame = backend.screen.capture(&CaptureOptions::default())?;
                // OCR is the expensive step: skip it while the screen is unchanged.
                let signature = frame_signature(&frame);
                if *seen == Some(signature) {
                    return Ok(None);
                }
                let hit = backend
                    .recognize_text(&frame)?
                    .into_iter()
                    .find(|r| r.text.to_lowercase().contains(&*needle));
                *seen = Some(signature);
                Ok(match (*gone, hit) {
                    (false, Some(r)) => Some(format!("{:?}", r.text)),
                    (true, None) => Some("gone".into()),
                    _ => None,
                })
            }
            Condition::App { app, gone } => {
                let front = match backend.apps.frontmost_app() {
                    Ok(a) => Some(a),
                    Err(e) if absent(&e) => None,
                    Err(e) => return Err(e),
                };
                let is = front.as_ref().is_some_and(|a| {
                    a.name.eq_ignore_ascii_case(app)
                        || a.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(app))
                });
                Ok((is != *gone).then(|| {
                    front.map_or_else(|| "no app".into(), |a| format!("{} (pid {})", a.name, a.pid))
                }))
            }
            Condition::Window { title, gone } => {
                let windows = backend.apps.windows()?;
                let front = windows.iter().find(|w| w.layer == 0 && w.on_screen);
                let is = front.is_some_and(|w| {
                    w.title.to_lowercase().contains(&*title) || w.app_name.to_lowercase().contains(&*title)
                });
                Ok((is != *gone).then(|| {
                    front.map_or_else(|| "no window".into(), |w| format!("window {} {:?}", w.id.0, w.title))
                }))
            }
            Condition::All(all) => {
                let mut found = Vec::with_capacity(all.len());
                for c in all.iter_mut() {
                    match c.check(backend)? {
                        Some(f) => found.push(f),
                        None => return Ok(None),
                    }
                }
                Ok(Some(found.join(", ")))
            }
        }
    }

    pub(super) fn describe(&self) -> String {
        match self {
            Condition::Element { target, state, value, gone, .. } => {
                let what = target.describe();
                if *gone {
                    return format!("{what} to disappear");
                }
                let mut s = match state {
                    State::Exists => format!("{what} to appear"),
                    State::Enabled => format!("{what} to be enabled"),
                    State::Disabled => format!("{what} to be disabled"),
                    State::Focused => format!("{what} to be focused"),
                };
                if let Some(v) = value {
                    s.push_str(&format!(" with value containing {v:?}"));
                }
                s
            }
            Condition::Text { needle, gone, .. } => {
                format!(
                    "text {needle:?} {}",
                    if *gone { "to leave the screen" } else { "to appear on screen" }
                )
            }
            Condition::App { app, gone } => {
                format!("{app} {}", if *gone { "to stop being frontmost" } else { "to be frontmost" })
            }
            Condition::Window { title, gone } => {
                format!(
                    "a window {title:?} {}",
                    if *gone { "to stop being frontmost" } else { "to be frontmost" }
                )
            }
            Condition::All(all) => all.iter().map(Condition::describe).collect::<Vec<_>>().join(" and "),
        }
    }

    /// The kinds of change that can make the condition true (event-driven waits).
    #[cfg(feature = "wait")]
    fn interest(&self) -> cu_wait::ChangeKinds {
        use cu_wait::ChangeKinds as K;
        match self {
            Condition::Element { state: State::Focused, .. } => K::ACCESSIBILITY | K::FOCUS,
            Condition::Element { .. } => K::ACCESSIBILITY,
            Condition::Text { .. } => K::SCREEN,
            Condition::App { .. } => K::FRONTMOST_APP,
            Condition::Window { .. } => K::WINDOWS | K::FRONTMOST_APP,
            Condition::All(all) => all.iter().fold(K::NONE, |k, c| k | c.interest()),
        }
    }
}

/// How a condition wait ended, short of an error.
pub(super) enum Waited {
    /// It held, after this long.
    Met(Duration),
    /// The deadline passed.
    TimedOut(Duration),
}

/// Wait for `condition` with cu-wait's poller (event-driven with a host's hub).
#[cfg(feature = "wait")]
pub(super) fn run(
    engine: &Engine,
    ctx: &Ctx<'_>,
    mut condition: Condition,
    timeout: Duration,
) -> std::result::Result<Waited, ToolError> {
    let description = condition.describe();
    let interest = condition.interest();
    let started = Instant::now();
    let total = timeout.as_millis() as f64;
    let probe = cu_wait::FnProbe {
        description,
        interest,
        check: |backend: &Backend| {
            ctx.progress(started.elapsed().as_millis() as f64, Some(total), "waiting");
            condition.check(backend)
        },
    };
    match engine.waiter(ctx.cancel).wait_for(probe, &cu_wait::WaitOptions::timeout(timeout)) {
        Ok(w) => Ok(Waited::Met(w.elapsed)),
        Err(Error::Timeout(elapsed, _)) => Ok(Waited::TimedOut(elapsed)),
        Err(Error::Cancelled(_)) => Err(ToolError::Cancelled),
        Err(e) => Err(e.into()),
    }
}

/// Wait for `condition` by polling every 150 ms.
#[cfg(not(feature = "wait"))]
pub(super) fn run(
    engine: &Engine,
    ctx: &Ctx<'_>,
    mut condition: Condition,
    timeout: Duration,
) -> std::result::Result<Waited, ToolError> {
    let started = Instant::now();
    loop {
        ctx.check_cancelled()?;
        if condition.check(&engine.backend)?.is_some() {
            return Ok(Waited::Met(started.elapsed()));
        }
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return Ok(Waited::TimedOut(elapsed));
        }
        ctx.progress(elapsed.as_millis() as f64, Some(timeout.as_millis() as f64), "waiting");
        if !ctx.cancel.sleep(POLL.min(timeout - elapsed)) {
            return Err(ToolError::Cancelled);
        }
    }
}

/// Wait for the screen to stop changing, for at most `timeout`. Returns whether it did and
/// how long that took.
fn stable(
    engine: &Engine,
    ctx: &Ctx<'_>,
    timeout: Duration,
) -> std::result::Result<(bool, Duration), ToolError> {
    let started = Instant::now();
    #[cfg(feature = "wait")]
    {
        let options = cu_wait::SettleOptions {
            quiet: Duration::from_millis(u64::from(engine.config.settle_quiet_ms)),
            max_wait: timeout,
            capture: CaptureOptions {
                max_dimension: Some(engine.config.max_dimension.clamp(16, 8192)),
                ..CaptureOptions::default()
            },
            ..cu_wait::SettleOptions::default()
        };
        let report = match engine.waiter(ctx.cancel).settle(&options) {
            Ok(r) => r,
            Err(Error::Cancelled(_)) => return Err(ToolError::Cancelled),
            Err(e) => return Err(e.into()),
        };
        match report.outcome {
            cu_wait::SettleOutcome::Cancelled => Err(ToolError::Cancelled),
            outcome => Ok((outcome == cu_wait::SettleOutcome::Stable, started.elapsed())),
        }
    }
    #[cfg(not(feature = "wait"))]
    {
        // Two identical captures one poll apart.
        let options = CaptureOptions {
            max_dimension: Some(engine.config.max_dimension.clamp(16, 8192)),
            ..CaptureOptions::default()
        };
        let mut last = frame_signature(&engine.backend.screen.capture(&options)?);
        loop {
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                return Ok((false, elapsed));
            }
            if !ctx.cancel.sleep(POLL.min(timeout - elapsed)) {
                return Err(ToolError::Cancelled);
            }
            let next = frame_signature(&engine.backend.screen.capture(&options)?);
            if next == last {
                return Ok((true, started.elapsed()));
            }
            last = next;
        }
    }
}

fn text_arg(what: &str, s: &Option<String>) -> std::result::Result<(), ToolError> {
    let len = s.as_deref().map_or(0, str::len);
    if len > super::exec::MAX_QUERY_CHARS {
        return Err(ToolError::Invalid(format!(
            "{what} is too long ({len} > {})",
            super::exec::MAX_QUERY_CHARS
        )));
    }
    if what != "value" && s.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Err(ToolError::Invalid(format!("{what} must not be empty")));
    }
    Ok(())
}

/// The element target an `element` argument names: an index or handle, a selector (with the
/// `query` feature), or visible text.
fn target(engine: &Engine, r: &ElementRef) -> std::result::Result<Target, ToolError> {
    if let ElementRef::Id(s) = r {
        if s.len() > super::MAX_SELECTOR_CHARS {
            return Err(ToolError::Invalid("element is too long".into()));
        }
        let trimmed = s.trim().trim_start_matches('[').trim_end_matches(']');
        let is_index = trimmed.parse::<u64>().is_ok();
        let known = engine.state().table.knows(&ElementId::new(s.clone()));
        if !is_index && !known {
            // Plain words are a label ("Save As" is not a descendant selector); selector syntax
            // makes it a selector.
            #[cfg(feature = "query")]
            if s.contains(['[', ']', ':', '>', '#', '=']) {
                return cu_query::Selector::parse(s)
                    .map(Target::Selector)
                    .map_err(|e| ToolError::Invalid(format!("invalid selector: {e}")));
            }
            return Ok(Target::Query { text: Some(s.trim().to_string()), role: None });
        }
    }
    Ok(Target::Id(engine.resolve_id(r)?))
}

/// `wait_for`: wait for exactly one kind of condition.
pub(super) fn wait_for(
    engine: &Engine,
    a: WaitForArgs,
    ctx: &Ctx<'_>,
) -> std::result::Result<ToolOutput, ToolError> {
    for (what, s) in [("value", &a.value), ("text", &a.text), ("app", &a.app), ("window", &a.window)] {
        text_arg(what, s)?;
    }
    let max = engine.config.max_wait_ms;
    let timeout = Duration::from_millis(u64::from(a.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).min(max)));
    let given = [a.element.is_some(), a.text.is_some(), a.app.is_some(), a.window.is_some(), a.stable];
    if given.iter().filter(|g| **g).count() != 1 {
        return Err(ToolError::Invalid("give exactly one of element, text, app, window or stable".into()));
    }
    if (a.state.is_some() || a.value.is_some()) && a.element.is_none() {
        return Err(ToolError::Invalid("state and value apply to element".into()));
    }
    if a.stable {
        let (settled, elapsed) = stable(engine, ctx, timeout)?;
        let ms = elapsed.as_millis();
        return Ok(if settled {
            ToolOutput::text(format!("screen stable after {ms} ms"))
        } else {
            ToolOutput::error(format!("timed out after {ms} ms: the screen kept changing"))
        });
    }
    let condition = if let Some(r) = &a.element {
        Condition::Element {
            target: target(engine, r)?,
            state: a.state.unwrap_or_default(),
            value: a.value.map(|v| v.to_lowercase()),
            gone: a.gone,
            max_nodes: engine.config.tree_max_nodes.saturating_mul(5).clamp(1, 20_000),
        }
    } else if let Some(t) = a.text {
        Condition::Text { needle: t.to_lowercase(), gone: a.gone, seen: None }
    } else if let Some(app) = a.app {
        Condition::App { app: app.trim().to_string(), gone: a.gone }
    } else {
        Condition::Window { title: a.window.unwrap_or_default().to_lowercase(), gone: a.gone }
    };
    Ok(outcome_within(&condition.describe(), run(engine, ctx, condition, timeout)?, timeout))
}

/// The tool result for a finished condition wait.
pub(super) fn outcome(description: &str, waited: Waited) -> ToolOutput {
    match waited {
        // What was found is screen content; the description is the model's own request.
        Waited::Met(elapsed) => {
            ToolOutput::text(format!("ok: {description} after {} ms", elapsed.as_millis()))
        }
        Waited::TimedOut(elapsed) => {
            ToolOutput::error(format!("timed out after {} ms waiting for {description}", elapsed.as_millis()))
        }
    }
}

/// [`outcome`] with the deadline itself as the reported wait on timeout (a poll can overrun it
/// by a few milliseconds).
pub(super) fn outcome_within(description: &str, waited: Waited, timeout: Duration) -> ToolOutput {
    match waited {
        Waited::TimedOut(_) => outcome(description, Waited::TimedOut(timeout)),
        met => outcome(description, met),
    }
}
