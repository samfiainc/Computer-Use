//! What the scripting layer itself costs: the settle after an action, looking up a late-bound
//! target, and a whole scripted task. Everything runs on a virtual clock, so the waits take no
//! wall time and what is measured is the server's own work (captures, comparisons, tree
//! walks, JSON) — the overhead a step pays on top of the time the UI really needs.

#[path = "../tests/common/app.rs"]
mod app;

use std::sync::Arc;
use std::time::Duration;

use app::{browser, element, save_as_pdf, tree, App, Input};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use cu_core::Rect;
use cu_mcp::{Config, Connection, Server};
use serde_json::{json, Value};

const MS: Duration = Duration::from_millis(1);

fn connect(app: &Arc<App>) -> Connection {
    let backend = app.backend();
    let waiter = Server::default_waiter(backend.clone()).with_clock(Arc::new(app.clock.clone()));
    let config = Config { log_level: None, max_dimension: 320, ..Config::default() };
    Server::new(backend, config).with_waiter(waiter).connection()
}

fn request(tool: &str, arguments: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {} },
        "name": tool, "arguments": arguments } })
    .to_string()
}

fn call(conn: &Connection, line: &str) -> Value {
    let reply: Value = serde_json::from_str(&conn.handle_line(line).expect("a reply")).expect("JSON");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    reply
}

fn settle(c: &mut Criterion) {
    let mut group = c.benchmark_group("settle");
    // An action nothing reacts to: the reaction window (250 virtual ms) of polling an idle
    // screen whose frame sequence does not move.
    let idle = App::new();
    let conn = connect(&idle);
    let off = request("press_key", json!({ "key": "tab", "settle": false }));
    let on = request("press_key", json!({ "key": "tab" }));
    group.bench_function("off", |b| b.iter(|| call(&conn, &off)));
    group.bench_function("idle_250ms", |b| b.iter(|| call(&conn, &on)));
    let before = idle.captures();
    call(&conn, &on);
    eprintln!("settle/idle_250ms: {} captures per settle", idle.captures() - before);
    // An action the screen answers 30 ms and 70 ms later: 170 virtual ms.
    let reacting = App::new();
    reacting.on_input(|app, input| {
        if matches!(input, Input::MouseDown(_)) {
            app.later(30 * MS, |a| a.repaint(Rect::new(0.0, 0.0, 100.0, 50.0), 200));
            app.later(70 * MS, |a| a.repaint(Rect::new(0.0, 0.0, 100.0, 50.0), 100));
        }
    });
    let conn = connect(&reacting);
    let click = request("click", json!({ "x": 10, "y": 10 }));
    group.bench_function("reacting_170ms", |b| b.iter(|| call(&conn, &click)));
    group.finish();
}

fn target(c: &mut Criterion) {
    let mut group = c.benchmark_group("target");
    for elements in [4usize, 400] {
        let app = App::new();
        let mut children: Vec<_> = (0..elements - 1)
            .map(|i| {
                let y = (i % 180) as f64;
                element("AXButton", &format!("Item {i}"), Rect::new(10.0, y, 60.0, 10.0))
            })
            .collect();
        children.push(element("AXButton", "Save", Rect::new(200.0, 150.0, 60.0, 20.0)));
        app.mock.set_tree(tree(children));
        let conn = connect(&app);
        let by_point = request("click", json!({ "x": 230, "y": 160, "settle": false }));
        let by_name =
            request("click", json!({ "target": { "text": "Save", "role": "button" }, "settle": false }));
        group.bench_function(format!("click_xy/{elements}"), |b| b.iter(|| call(&conn, &by_point)));
        group.bench_function(format!("click_target/{elements}"), |b| b.iter(|| call(&conn, &by_name)));
    }
    group.finish();
}

fn script(c: &mut Criterion) {
    // Print a page to PDF in one batch: four steps, three dialogs' worth of waiting (1.32
    // virtual seconds), one diff observation.
    let line = request("batch", json!({ "actions": save_as_pdf(), "observe": "diff" }));
    c.bench_function("script/save_as_pdf", |b| {
        b.iter_batched(
            || {
                let (app, _) = browser();
                (connect(&app), app)
            },
            |(conn, app)| {
                call(&conn, &line);
                app
            },
            BatchSize::SmallInput,
        )
    });
}

criterion_group!(benches, settle, target, script);
criterion_main!(benches);
