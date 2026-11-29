//! Read-only resources: the live screen, the focused app's UI tree, and window / app / display
//! lists. Each is only listed when the corresponding tool is enabled, so allow/deny lists and
//! read-only mode cannot be bypassed through resources.

use cu_core::CaptureTarget;
use serde_json::{json, Value};

use crate::engine::Engine;
use crate::jsonrpc::{RpcError, INTERNAL_ERROR, INVALID_PARAMS};
use crate::tree;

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

pub fn list(engine: &Engine) -> Value {
    let items: Vec<Value> = enabled(engine)
        .map(|r| {
            let mime = if r.mime == "image/*" { engine.config.image_format.mime_type() } else { r.mime };
            json!({ "uri": r.uri, "name": r.name, "title": r.title, "description": r.description, "mimeType": mime })
        })
        .collect();
    json!({ "resources": items })
}

fn backend_err(e: cu_core::Error) -> RpcError {
    RpcError::new(INTERNAL_ERROR, e.to_string()).with_data(json!({ "code": e.code() }))
}

pub fn read(engine: &Engine, uri: &str) -> Result<Value, RpcError> {
    let def = enabled(engine).find(|r| r.uri == uri).ok_or_else(|| {
        RpcError::new(INVALID_PARAMS, "Resource not found").with_data(json!({ "uri": uri }))
    })?;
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
            let t = engine.backend.accessibility.tree(&Default::default()).map_err(backend_err)?;
            let m = engine.mapping(None).map_err(|e| RpcError::new(INTERNAL_ERROR, e.message()))?;
            let (text, table) = tree::render(&t, &m, &engine.coords_label(&m));
            engine.state().elements = table;
            json!({ "uri": uri, "mimeType": "text/plain", "text": text })
        }
        "windows" => to_json(json!(engine.backend.apps.windows().map_err(backend_err)?)),
        "apps" => to_json(json!(engine.backend.apps.running_apps().map_err(backend_err)?)),
        _ => to_json(json!(engine.backend.screen.displays().map_err(backend_err)?)),
    };
    Ok(json!({ "contents": [content] }))
}
