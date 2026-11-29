//! Read-only resources: the live screen, the focused app's UI tree, and window / app / display
//! lists. Each is only listed when the corresponding tool is enabled, so allow/deny lists and
//! read-only mode cannot be bypassed through resources.

use cu_core::CaptureTarget;
use serde_json::{json, Value};

use crate::engine::Engine;
use crate::jsonrpc::{RpcError, INTERNAL_ERROR, INVALID_PARAMS, RESOURCE_NOT_FOUND_LEGACY};
use crate::protocol::Version;

struct ResourceDef {
    uri: &'static str,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    mime: &'static str,
    /// Tool that must be enabled for this resource to be served.
    requires: &'static str,
}

const RESOURCES: &[ResourceDef] = &[
    ResourceDef {
        uri: "computer://screen",
        name: "screen",
        title: "Main display",
        description: "A fresh screenshot of the main display (registers a coordinate mapping like the screenshot tool).",
        mime: "image/*",
        requires: "screenshot",
    },
    ResourceDef {
        uri: "computer://ui-tree",
        name: "ui-tree",
        title: "Frontmost app UI tree",
        description: "Compact accessibility tree of the frontmost app, with element indices.",
        mime: "text/plain",
        requires: "get_ui_tree",
    },
    ResourceDef {
        uri: "computer://windows",
        name: "windows",
        title: "Windows",
        description: "On-screen windows, front to back, in global points.",
        mime: "application/json",
        requires: "list_windows",
    },
    ResourceDef {
        uri: "computer://apps",
        name: "apps",
        title: "Running apps",
        description: "Running applications.",
        mime: "application/json",
        requires: "list_apps",
    },
    ResourceDef {
        uri: "computer://displays",
        name: "displays",
        title: "Displays",
        description: "Connected displays: bounds in global points and pixel scale.",
        mime: "application/json",
        requires: "screenshot",
    },
];

fn enabled<'a>(engine: &'a Engine) -> impl Iterator<Item = &'static ResourceDef> + 'a {
    RESOURCES.iter().filter(move |r| engine.tool(r.requires).is_some())
}

/// Whether any resource is served (decides the `resources` capability).
pub fn any(engine: &Engine) -> bool {
    enabled(engine).next().is_some()
}

/// Resource templates: per-app UI trees and per-window screenshots.
const APP_TREE: &str = "computer://app/{app}/ui-tree";
const WINDOW_SHOT: &str = "computer://window/{window_id}/screenshot";

pub fn templates(engine: &Engine) -> Vec<Value> {
    let mut out = Vec::new();
    if engine.tool("get_ui_tree").is_some() {
        out.push(json!({
            "uriTemplate": APP_TREE, "name": "app-ui-tree", "title": "App UI tree",
            "description": "Compact accessibility tree of a running app, by name, bundle id or pid.",
            "mimeType": "text/plain"
        }));
    }
    if engine.tool("screenshot").is_some() {
        out.push(json!({
            "uriTemplate": WINDOW_SHOT, "name": "window-screenshot", "title": "Window screenshot",
            "description": "A screenshot of one window, by id (see computer://windows).",
            "mimeType": engine.config.image_format.mime_type()
        }));
    }
    out
}

/// Percent-decode one URI path segment.
fn unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Find a running app by pid, name or bundle id (case-insensitive).
fn find_app(engine: &Engine, app: &str) -> Result<Option<cu_core::Pid>, RpcError> {
    let apps = engine.backend.apps.running_apps().map_err(backend_err)?;
    let wanted = app.to_lowercase();
    Ok(apps
        .iter()
        .find(|a| {
            a.pid.to_string() == app
                || a.name.to_lowercase() == wanted
                || a.bundle_id.as_deref().is_some_and(|b| b.to_lowercase() == wanted)
        })
        .map(|a| a.pid))
}

/// Completion values for a resource template argument: running app names, or window ids.
pub fn complete(
    engine: &Engine,
    uri: &str,
    argument: &str,
    prefix: &str,
) -> Result<Option<Vec<String>>, RpcError> {
    let prefix = prefix.to_lowercase();
    let known = templates(engine).iter().any(|t| t["uriTemplate"] == uri);
    match (known, uri, argument) {
        (true, APP_TREE, "app") => Ok(Some(app_names(engine, &prefix)?)),
        (true, WINDOW_SHOT, "window_id") => {
            let windows = engine.backend.apps.windows().map_err(backend_err)?;
            Ok(Some(
                windows
                    .iter()
                    .filter(|w| w.on_screen)
                    .map(|w| w.id.0.to_string())
                    .filter(|id| id.starts_with(&prefix))
                    .collect(),
            ))
        }
        (true, _, _) => Ok(Some(Vec::new())),
        (false, _, _) => Ok(None),
    }
}

/// Names of running apps starting with `prefix` (lower-case), then those merely containing it.
pub fn app_names(engine: &Engine, prefix: &str) -> Result<Vec<String>, RpcError> {
    let apps = engine.backend.apps.running_apps().map_err(backend_err)?;
    let mut starts = Vec::new();
    let mut contains = Vec::new();
    for a in &apps {
        let name = a.name.to_lowercase();
        if name.starts_with(prefix) {
            starts.push(a.name.clone());
        } else if name.contains(prefix) {
            contains.push(a.name.clone());
        }
    }
    starts.sort();
    contains.sort();
    starts.extend(contains);
    starts.dedup();
    Ok(starts)
}

pub fn list(engine: &Engine) -> Vec<Value> {
    enabled(engine)
        .map(|r| {
            let mime = if r.mime == "image/*" { engine.config.image_format.mime_type() } else { r.mime };
            json!({ "uri": r.uri, "name": r.name, "title": r.title, "description": r.description, "mimeType": mime })
        })
        .collect()
}

fn tool_err(e: crate::tools::ToolError) -> RpcError {
    match e {
        crate::tools::ToolError::Backend(e) => backend_err(e),
        other => RpcError::new(INTERNAL_ERROR, other.message()),
    }
}

fn backend_err(e: cu_core::Error) -> RpcError {
    RpcError::new(INTERNAL_ERROR, e.to_string()).with_data(json!({ "code": e.code() }))
}

/// `-32602` since 2026-07-28; the revisions before it used `-32002` for a missing resource.
fn not_found(uri: &str, version: Version) -> RpcError {
    let code = if version.is_modern() { INVALID_PARAMS } else { RESOURCE_NOT_FOUND_LEGACY };
    RpcError::new(code, "Resource not found").with_data(json!({ "uri": uri }))
}

fn read_template(engine: &Engine, uri: &str, version: Version) -> Result<Option<Value>, RpcError> {
    let Some(rest) = uri.strip_prefix("computer://") else { return Ok(None) };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        ["app", app, "ui-tree"] if engine.tool("get_ui_tree").is_some() => {
            let app = unescape(app).ok_or_else(|| not_found(uri, version))?;
            let pid = find_app(engine, &app)?.ok_or_else(|| not_found(uri, version))?;
            let req =
                crate::observe::TreeRequest { target: cu_core::TreeTarget::App(pid), ..Default::default() };
            let text = crate::observe::tree_now(engine, &req, false).map_err(tool_err)?;
            Ok(Some(json!({ "uri": uri, "mimeType": "text/plain", "text": text })))
        }
        ["window", id, "screenshot"] if engine.tool("screenshot").is_some() => {
            let id: u32 = id.parse().map_err(|_| not_found(uri, version))?;
            let shot = engine
                .screenshot(CaptureTarget::Window(cu_core::WindowId(id)), None, None, None, true)
                .map_err(|e| match e {
                    crate::tools::ToolError::Backend(cu_core::Error::NotFound(_)) => not_found(uri, version),
                    other => tool_err(other),
                })?;
            Ok(Some(json!({
                "uri": uri,
                "mimeType": shot.image.format.mime_type(),
                "blob": crate::base64::encode(&shot.image.data),
                "_meta": { "screenshot_id": shot.mapping.id, "width": shot.mapping.width, "height": shot.mapping.height }
            })))
        }
        _ => Ok(None),
    }
}

pub fn read(engine: &Engine, uri: &str, version: Version) -> Result<Value, RpcError> {
    if uri.len() > 2048 {
        return Err(not_found("(too long)", version));
    }
    if let Some(content) = read_template(engine, uri, version)? {
        return Ok(json!({ "contents": [content] }));
    }
    let def = enabled(engine).find(|r| r.uri == uri).ok_or_else(|| not_found(uri, version))?;
    let to_json = |v: Value| json!({ "uri": uri, "mimeType": def.mime, "text": v.to_string() });
    let content = match def.name {
        "screen" => {
            let shot = engine
                .screenshot(CaptureTarget::MainDisplay, None, None, None, true)
                .map_err(|e| RpcError::new(INTERNAL_ERROR, e.message()))?;
            json!({
                "uri": uri,
                "mimeType": shot.image.format.mime_type(),
                "blob": crate::base64::encode(&shot.image.data),
                "_meta": { "screenshot_id": shot.mapping.id, "width": shot.mapping.width, "height": shot.mapping.height }
            })
        }
        "ui-tree" => {
            let text = crate::observe::tree_now(engine, &Default::default(), false).map_err(tool_err)?;
            json!({ "uri": uri, "mimeType": "text/plain", "text": text })
        }
        "windows" => to_json(json!(engine.backend.apps.windows().map_err(backend_err)?)),
        "apps" => to_json(json!(engine.backend.apps.running_apps().map_err(backend_err)?)),
        _ => to_json(json!(engine.backend.screen.displays().map_err(backend_err)?)),
    };
    Ok(json!({ "contents": [content] }))
}
