//! Apps and windows.

use cu_core::{AppInfo, Result, WindowInfo};
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::{rect, Out};
use crate::parse;

fn app_line(a: &AppInfo) -> String {
    let mut s = format!("{:>6}  {}", a.pid, a.name);
    if let Some(b) = &a.bundle_id {
        s.push_str(&format!("  {b}"));
    }
    if a.active {
        s.push_str("  (active)");
    }
    if a.hidden {
        s.push_str("  (hidden)");
    }
    s
}

pub fn apps(ctx: &mut Ctx, _p: &Parsed) -> Result<Out> {
    let apps = ctx.backend()?.apps.running_apps()?;
    let text = apps.iter().map(app_line).collect::<Vec<_>>().join("\n");
    Ok(Out::new(json!({ "apps": apps }), text))
}

fn window_line(w: &WindowInfo) -> String {
    let title = if w.title.is_empty() { "(untitled)".to_string() } else { format!("{:?}", w.title) };
    let mut s = format!("{:>6}  {}  {}  @{}  pid {}", w.id.0, w.app_name, title, rect(&w.bounds), w.pid);
    if w.layer != 0 {
        s.push_str(&format!("  layer {}", w.layer));
    }
    if !w.on_screen {
        s.push_str("  (off-screen)");
    }
    s
}

pub fn windows(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let backend = ctx.backend()?;
    let mut windows = backend.apps.windows()?;
    if !p.has("all") {
        windows.retain(|w| w.layer == 0 && w.on_screen);
    }
    if let Some(app) = p.get("app") {
        let pid = parse::app_pid(&backend, app)?;
        windows.retain(|w| w.pid == pid);
    }
    let text = windows.iter().map(window_line).collect::<Vec<_>>().join("\n");
    Ok(Out::new(json!({ "windows": windows }), text))
}

pub fn launch(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    crate::cmd::act::around(ctx, p, None, |backend| {
        let pid = backend.apps.launch(p.arg(0))?;
        Ok(Out::new(json!({ "pid": pid }), pid.to_string()))
    })
}

/// Run an app-control call on the pid named by the first argument.
fn on_app(
    ctx: &mut Ctx,
    p: &Parsed,
    f: impl FnOnce(&dyn cu_core::AppControl, cu_core::Pid) -> Result<()>,
) -> Result<Out> {
    let backend = ctx.backend()?;
    let pid = parse::app_pid(&backend, p.arg(0))?;
    crate::cmd::act::around(ctx, p, None, |backend| {
        f(backend.apps.as_ref(), pid)?;
        Ok(Out::new(json!({ "pid": pid }), ""))
    })
}

pub fn activate(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    on_app(ctx, p, |a, pid| a.activate(pid))
}

pub fn quit(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    on_app(ctx, p, |a, pid| a.quit(pid))
}

pub fn hide(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    on_app(ctx, p, |a, pid| a.hide(pid))
}

pub fn unhide(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    on_app(ctx, p, |a, pid| a.unhide(pid))
}

pub fn focus_window(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let id = parse::window_id(p.arg(0))?;
    crate::cmd::act::around(ctx, p, None, |backend| {
        backend.apps.focus_window(id)?;
        Ok(Out::new(json!({ "window": id }), ""))
    })
}

pub fn open(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    crate::cmd::act::around(ctx, p, None, |backend| {
        backend.apps.open(p.arg(0))?;
        Ok(Out::new(json!({ "target": p.arg(0) }), ""))
    })
}
