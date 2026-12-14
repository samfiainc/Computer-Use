//! Command implementations and the dispatcher.

pub mod act;
pub mod apps;
pub mod completions;
pub mod daemon;
pub mod input;
pub mod mcp;
pub mod policy;
pub mod record;
pub mod replay_gate;
pub mod screen;
pub mod script;
pub mod setup;
pub mod ui;
pub mod wait;

use cu_core::{Error, Result};
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;

/// Run one parsed command.
pub fn dispatch(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    match p.cmd.name {
        "screenshot" => screen::screenshot(ctx, p),
        "displays" => screen::displays(ctx, p),
        "ocr" => screen::ocr(ctx, p),
        "find-text" => screen::find_text(ctx, p),
        "tree" => ui::tree(ctx, p),
        "observe" => ui::observe_cmd(ctx, p),
        "find" => ui::find(ctx, p),
        "click-element" => ui::click_element(ctx, p),
        "press" => ui::press(ctx, p),
        "set-value" => ui::set_value(ctx, p),
        "focus-element" => ui::focus_element(ctx, p),
        "click" => input::click(ctx, p),
        "move" => input::mouse_move(ctx, p),
        "drag" => input::drag(ctx, p),
        "scroll" => input::scroll(ctx, p),
        "type" => input::type_text(ctx, p),
        "key" => input::key(ctx, p),
        "apps" => apps::apps(ctx, p),
        "windows" => apps::windows(ctx, p),
        "launch" => apps::launch(ctx, p),
        "activate" => apps::activate(ctx, p),
        "quit" => apps::quit(ctx, p),
        "hide" => apps::hide(ctx, p),
        "unhide" => apps::unhide(ctx, p),
        "focus-window" => apps::focus_window(ctx, p),
        "open" => apps::open(ctx, p),
        "wait" => wait::wait(ctx, p),
        "run" => run(ctx, p),
        "permissions" => setup::permissions(ctx, p),
        "doctor" => setup::doctor(ctx, p),
        "version" => setup::version(ctx),
        "mcp" => mcp::mcp(ctx, p),
        "daemon" => daemon::daemon(ctx, p),
        "record" => record::record(ctx, p),
        "replay" => record::replay(ctx, p),
        "report" => record::report(ctx, p),
        "policy" => policy::policy(p),
        "trajectory" => record::trajectory(ctx, p),
        "bench" => setup::bench(p),
        "completions" => completions::completions(p.arg(0)),
        other => Err(Error::InvalidArgument(format!("`{other}` is not runnable here"))),
    }
}

/// `run SCRIPT` executes a file; `run` / `run -` serves a stdin session.
fn run(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let path = p.pos.first().map(String::as_str).unwrap_or("-");
    // `run --settle` / `run --observe MODE`: the default for every acting step.
    ctx.default_after = act::After::from_args(ctx, p)?;
    if path == "-" {
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout().lock();
        script::session(ctx, stdin.lock(), &mut stdout)?;
        // Each step already answered; nothing more to print.
        ctx.output_done = true;
        return Ok(Out::empty());
    }
    let text = std::fs::read_to_string(path)?;
    let steps = script::parse_script(&text)?;
    let (answers, error, texts) = script::run_file(ctx, &steps, p.has("keep-going"));
    let failed = answers.iter().filter(|a| a["ok"] == false).count();
    let value = json!({ "steps": answers, "total": steps.len(), "ran": answers.len(), "failed": failed });
    match error {
        // Text mode shows what ran before the failure; JSON mode keeps every answer.
        Some(e) if !ctx.g.json => {
            let shown: Vec<String> = texts.into_iter().take_while(|t| !t.starts_with("step ")).collect();
            if !shown.is_empty() && !ctx.g.quiet {
                println!("{}", shown.join("\n"));
            }
            Err(e)
        }
        Some(e) => {
            // Keep the step answers on stdout, then report failure through the exit code.
            crate::output::write_json_line(
                &mut std::io::stdout().lock(),
                &json!({ "ok": false, "command": "run", "result": value, "error": crate::output::error_value(&e) }),
            )?;
            ctx.output_done = true;
            Err(e)
        }
        None => Ok(Out::new(value, texts.join("\n"))),
    }
}
