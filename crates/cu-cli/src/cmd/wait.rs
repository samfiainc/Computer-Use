//! `wait`: sleep, or poll until something appears or disappears.

use std::time::{Duration, Instant};

use cu_core::{Backend, CaptureOptions, Error, Result, TreeOptions};
use cu_query::Selector;
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;

enum Condition {
    Text(String),
    Element(Box<Selector>),
    Window(String),
    App(String),
}

impl Condition {
    fn describe(&self) -> String {
        match self {
            Condition::Text(t) => format!("text {t:?}"),
            Condition::Element(s) => format!("element `{s}`"),
            Condition::Window(t) => format!("window {t:?}"),
            Condition::App(a) => format!("app {a:?}"),
        }
    }

    fn holds(&self, backend: &Backend) -> Result<bool> {
        Ok(match self {
            Condition::Text(t) => {
                let frame = backend
                    .screen
                    .capture(&CaptureOptions { max_age_ms: 50, ..CaptureOptions::default() })?;
                let regions = backend.recognize_text(&frame)?;
                !crate::cmd::screen::match_text(&regions, t, false, false).is_empty()
            }
            Condition::Element(sel) => {
                let tree = backend.accessibility.tree(&TreeOptions::default())?;
                sel.count(&tree) > 0
            }
            Condition::Window(t) => {
                let t = t.to_lowercase();
                backend.apps.windows()?.iter().any(|w| w.title.to_lowercase().contains(&t))
            }
            Condition::App(a) => {
                let front = backend.apps.frontmost_app()?;
                front.name.eq_ignore_ascii_case(a) || front.bundle_id.as_deref() == Some(a.as_str())
            }
        })
    }
}

pub fn wait(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let mut conditions = Vec::new();
    if let Some(t) = p.get("text") {
        conditions.push(Condition::Text(t.to_string()));
    }
    if let Some(s) = p.get("element") {
        let sel: Selector = s
            .parse()
            .map_err(|e: cu_query::ParseError| Error::InvalidArgument(format!("invalid selector: {e}")))?;
        conditions.push(Condition::Element(Box::new(sel)));
    }
    if let Some(t) = p.get("window") {
        conditions.push(Condition::Window(t.to_string()));
    }
    if let Some(a) = p.get("app") {
        conditions.push(Condition::App(a.to_string()));
    }
    let started = Instant::now();
    if conditions.is_empty() {
        let ms = match p.pos.first() {
            Some(v) => crate::parse::f64_arg("milliseconds", v)?.max(0.0),
            None => {
                return Err(Error::InvalidArgument(
                    "wait needs MS or a condition (--text, --element, ...)".into(),
                ))
            }
        };
        std::thread::sleep(Duration::from_secs_f64(ms / 1000.0));
        return Ok(Out::new(json!({ "waited_ms": started.elapsed().as_millis() as u64 }), ""));
    }
    let timeout = Duration::from_millis(p.num::<u64>("timeout")?.unwrap_or(10_000));
    let interval = Duration::from_millis(p.num::<u64>("interval")?.unwrap_or(100).max(1));
    let gone = p.has("gone");
    let backend = ctx.backend()?;
    let what = conditions.iter().map(Condition::describe).collect::<Vec<_>>().join(" and ");
    loop {
        let mut all = true;
        for c in &conditions {
            if c.holds(&backend)? == gone {
                all = false;
                break;
            }
        }
        if all {
            let waited = started.elapsed().as_millis() as u64;
            return Ok(Out::new(json!({ "waited_ms": waited, "condition": what, "gone": gone }), ""));
        }
        if started.elapsed() >= timeout {
            let state = if gone { "still present" } else { "not seen" };
            return Err(Error::Timeout(timeout, format!("{what} {state}")));
        }
        std::thread::sleep(interval.min(timeout.saturating_sub(started.elapsed())));
    }
}
