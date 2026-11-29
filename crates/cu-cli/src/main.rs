//! `cu`: see and control this Mac from a shell, a script or an agent harness.
//!
//! See `README.md` next to this crate for usage. Everything below `main` is lazy: the backend
//! (mock, daemon or in-process) is only built by commands that touch the machine.

mod args;
mod cmd;
mod ctx;
mod output;
mod parse;
mod system;

use std::io::Write;
use std::time::Instant;

use args::{Globals, Invocation};
use ctx::Ctx;
use output::Out;

fn main() {
    std::process::exit(real_main());
}

fn real_main() -> i32 {
    let started = Instant::now();
    let argv: Vec<String> = match std::env::args_os().skip(1).map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(bad) => {
            eprintln!("cu: argument is not valid UTF-8: {bad:?}");
            return 2;
        }
    };
    let json_requested = argv.iter().any(|a| a == "--json");
    let invocation = match args::parse(&argv, Globals::from_env()) {
        Ok(i) => i,
        Err(e) => {
            if json_requested {
                let doc = output::envelope("", &Err(e), None);
                let _ = output::write_json_line(&mut std::io::stdout().lock(), &doc);
            } else {
                output::print_error(&e);
            }
            return 2;
        }
    };
    let (globals, parsed) = match invocation {
        Invocation::Help(g, topic) => {
            let text = topic.map_or_else(args::main_help, args::command_help);
            if g.json {
                let doc =
                    output::envelope("help", &Ok(Out::new(serde_json::json!({ "help": text }), "")), None);
                let _ = output::write_json_line(&mut std::io::stdout().lock(), &doc);
            } else {
                print!("{text}");
            }
            return 0;
        }
        Invocation::Version(g) => {
            let mut ctx = Ctx::new(g);
            let result = cmd::setup::version(&mut ctx);
            return finish(&ctx, "version", result, started);
        }
        Invocation::Run(g, p) => (g, p),
    };
    let mut ctx = Ctx::new(globals);
    let result = cmd::dispatch(&mut ctx, &parsed);
    finish(&ctx, parsed.cmd.name, result, started)
}

/// Print a command's outcome and return the exit code.
fn finish(ctx: &Ctx, name: &str, result: cu_core::Result<Out>, started: Instant) -> i32 {
    let code = result.as_ref().err().map_or(0, output::exit_code);
    if ctx.g.timing {
        eprintln!("cu: {name} took {:.3} ms", started.elapsed().as_secs_f64() * 1000.0);
    }
    if ctx.output_done {
        return code;
    }
    let mut stdout = std::io::stdout().lock();
    if ctx.g.json {
        let extra = ctx.take_mock_events().map(|e| ("mock_events", serde_json::json!(e)));
        let doc = output::envelope(name, &result, extra);
        let _ = output::write_json_line(&mut stdout, &doc);
        return code;
    }
    match result {
        Ok(out) => {
            if let Some(raw) = out.raw {
                let _ = stdout.write_all(&raw);
            } else if !ctx.g.quiet && !out.text.is_empty() {
                let _ = writeln!(stdout, "{}", out.text);
            }
            let _ = stdout.flush();
        }
        Err(e) => output::print_error(&e),
    }
    code
}
