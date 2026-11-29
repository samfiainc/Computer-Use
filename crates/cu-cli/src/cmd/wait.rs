//! `wait`: sleep, or wait (through cu-wait) until something appears, disappears, changes or
//! settles.

use std::time::{Duration, Instant};

use cu_core::{Backend, Error, Rect, Result};
use cu_wait::{
    AppMatch, AppProbe, AppState, ChangeKinds, ElementMatcher, ElementProbe, ElementState, FnProbe,
    FocusChangeProbe, PollPolicy, Probe, ScreenChangeProbe, SettleOptions, SettleOutcome, TextMatch,
    TextProbe, WaitOptions, Waiter, WindowMatch, WindowProbe, WindowState,
};
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;

/// One condition: whether it currently holds.
type Check = Box<dyn FnMut(&Backend) -> Result<bool>>;

fn check_of<P: Probe + 'static>(mut probe: P) -> Check {
    Box::new(move |backend| Ok(probe.check(backend)?.is_some()))
}

/// The conditions of one `wait`, what they listen for, and how to describe them.
struct Conditions {
    checks: Vec<Check>,
    interest: ChangeKinds,
    what: Vec<String>,
}

impl Conditions {
    fn push<P: Probe + 'static>(&mut self, what: String, probe: P) {
        self.interest |= probe.interest();
        self.what.push(what);
        self.checks.push(check_of(probe));
    }
}

fn element_state(p: &Parsed, gone: bool) -> Result<ElementState> {
    if let Some(v) = p.get("value") {
        return Ok(ElementState::Value(TextMatch::contains(v)));
    }
    Ok(match (p.get("state"), gone) {
        (None | Some("exists"), false) => ElementState::Exists,
        (None | Some("exists"), true) => ElementState::Gone,
        (Some("enabled"), _) => ElementState::Enabled,
        (Some("disabled"), _) => ElementState::Disabled,
        (Some("focused"), _) => ElementState::Focused,
        (Some("gone"), _) => ElementState::Gone,
        (Some(other), _) => {
            return Err(Error::InvalidArgument(format!(
                "--state: unknown state {other:?} (exists, enabled, disabled, focused, gone)"
            )))
        }
    })
}

fn conditions(p: &Parsed, gone: bool, region: Option<Rect>) -> Result<Conditions> {
    let mut c = Conditions { checks: Vec::new(), interest: ChangeKinds::NONE, what: Vec::new() };
    if let Some(t) = p.get("text") {
        let probe = TextProbe::new(TextMatch::contains_ignore_case(t), region);
        c.push(format!("text {t:?}"), if gone { probe.gone() } else { probe });
    }
    if let Some(s) = p.get("element") {
        let selector: cu_query::Selector = s
            .parse()
            .map_err(|e: cu_query::ParseError| Error::InvalidArgument(format!("invalid selector: {e}")))?;
        let what = format!("element `{selector}`");
        c.push(what, ElementProbe::new(ElementMatcher::Selector(selector), element_state(p, gone)?));
    } else if p.get("state").is_some() || p.get("value").is_some() {
        return Err(Error::InvalidArgument("--state and --value need --element".into()));
    }
    if let Some(t) = p.get("window") {
        let mut matcher = WindowMatch::titled(TextMatch::contains_ignore_case(t));
        matcher.include_offscreen = true;
        let state = if gone { WindowState::Gone } else { WindowState::Exists };
        c.push(format!("window {t:?}"), WindowProbe { matcher, state });
    }
    if let Some(a) = p.get("app") {
        let mut probe = AppProbe { matcher: AppMatch::named(a), state: AppState::Frontmost };
        c.interest |= probe.interest();
        c.what.push(format!("app {a:?}"));
        // "Gone" for an app means "no longer frontmost", as it always has in this command.
        c.checks.push(Box::new(move |backend| Ok(probe.check(backend)?.is_some() != gone)));
    }
    if p.has("screen-change") {
        c.push("a screen change".into(), ScreenChangeProbe::new(region));
    }
    if p.has("focus-change") {
        c.push("a focus change".into(), FocusChangeProbe::new());
    }
    Ok(c)
}

/// `--stable`: return when the screen has stopped changing.
fn stable(ctx: &mut Ctx, p: &Parsed, timeout: Duration, region: Option<Rect>) -> Result<Out> {
    let mut options = SettleOptions { max_wait: timeout, region, ..SettleOptions::default() };
    if let Some(ms) = p.num::<u64>("quiet-ms")? {
        options.quiet = Duration::from_millis(ms);
    }
    if let Some(ms) = p.num::<u64>("interval")? {
        options.poll = PollPolicy::fixed(Duration::from_millis(ms.max(1)));
    }
    let report = Waiter::new(ctx.backend()?).settle(&options)?;
    if report.outcome != SettleOutcome::Stable {
        return Err(Error::Timeout(report.elapsed, "the screen is still changing".into()));
    }
    let waited = report.elapsed.as_millis() as u64;
    let text = if report.changed {
        format!("stable after {waited} ms")
    } else {
        format!("stable: nothing changed in {waited} ms")
    };
    Ok(Out::new(
        json!({ "waited_ms": waited, "condition": "screen stable", "gone": false,
                "changed": report.changed, "settle": report }),
        if ctx.g.quiet { String::new() } else { text },
    ))
}

pub fn wait(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let gone = p.has("gone");
    let region = p.get("region").map(crate::parse::rect).transpose()?;
    let timeout = Duration::from_millis(p.num::<u64>("timeout")?.unwrap_or(10_000));
    if p.has("stable") {
        return stable(ctx, p, timeout, region);
    }
    let Conditions { mut checks, interest, what } = conditions(p, gone, region)?;
    let started = Instant::now();
    if checks.is_empty() {
        let ms = match p.pos.first() {
            Some(v) => crate::parse::f64_arg("milliseconds", v)?.max(0.0),
            None => {
                return Err(Error::InvalidArgument(
                    "wait needs MS or a condition (--text, --element, --stable, ...)".into(),
                ))
            }
        };
        std::thread::sleep(Duration::from_secs_f64(ms / 1000.0));
        return Ok(Out::new(json!({ "waited_ms": started.elapsed().as_millis() as u64 }), ""));
    }
    // Adaptive polling (8 ms backing off to 64 ms) unless a fixed interval is asked for.
    let poll = match p.num::<u64>("interval")? {
        Some(ms) => PollPolicy::fixed(Duration::from_millis(ms.max(1))),
        None => PollPolicy::default(),
    };
    let what = what.join(" and ");
    let probe = FnProbe {
        description: what.clone(),
        interest,
        check: |backend: &Backend| {
            for check in checks.iter_mut() {
                if !check(backend)? {
                    return Ok(None);
                }
            }
            Ok(Some(()))
        },
    };
    let waited =
        Waiter::new(ctx.backend()?).wait_for(probe, &WaitOptions { timeout, poll }).map_err(|e| match e {
            Error::Timeout(..) => {
                let state = if gone { "still present" } else { "not seen" };
                Error::Timeout(timeout, format!("{what} {state}"))
            }
            other => other,
        })?;
    Ok(Out::new(
        json!({ "waited_ms": waited.elapsed.as_millis() as u64, "condition": what, "gone": gone,
                "polls": waited.polls }),
        "",
    ))
}
