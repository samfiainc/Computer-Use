//! `run`: JSON / JSONL / text scripts, and the stdin session a harness keeps open.
//!
//! A step is any of:
//!
//! * a `cu-core` action object: `{"type":"click","at":{"x":10,"y":20}}`. An `element` given as
//!   a number (or `"[3]"`) is a mark index from the last `tree` / `observe`;
//! * a command object: `{"cmd":"tree","args":["--format","compact"],"id":"t1"}`;
//! * an argv array: `["click","10","20"]`;
//! * a command line: `click 10 20` (in text scripts and sessions; `#` starts a comment).
//!
//! Every step's answer has the same shape as `--json` output, plus the step's `id` (or its
//! 1-based number).

use std::io::{BufRead, Write};

use cu_core::{Action, Error, Result};
use serde_json::{json, Value};

use crate::args::{self, Parsed};
use crate::ctx::Ctx;
use crate::output::{self, Out};

/// One parsed step.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Action { action: Value, id: Option<Value> },
    Argv { argv: Vec<String>, id: Option<Value> },
    Exit,
}

impl Step {
    fn id(&self) -> Option<&Value> {
        match self {
            Step::Action { id, .. } | Step::Argv { id, .. } => id.as_ref(),
            Step::Exit => None,
        }
    }
}

fn strings(v: &[Value]) -> Result<Vec<String>> {
    v.iter()
        .map(|a| match a {
            Value::String(s) => Ok(s.clone()),
            Value::Number(n) => Ok(n.to_string()),
            Value::Bool(b) => Ok(b.to_string()),
            other => Err(Error::InvalidArgument(format!("argument {other} must be a string or number"))),
        })
        .collect()
}

/// Interpret a JSON value as a step.
pub fn step_from_value(v: Value) -> Result<Step> {
    match v {
        Value::String(line) => {
            step_from_line(&line).map(|s| s.unwrap_or(Step::Argv { argv: vec![], id: None }))
        }
        Value::Array(items) => Ok(Step::Argv { argv: strings(&items)?, id: None }),
        Value::Object(mut map) => {
            let id = map.remove("id");
            if map.contains_key("type") {
                return Ok(Step::Action { action: Value::Object(map), id });
            }
            let Some(Value::String(cmd)) = map.remove("cmd") else {
                return Err(Error::InvalidArgument(
                    "a step object needs \"type\" (an action) or \"cmd\" (a command)".into(),
                ));
            };
            if matches!(cmd.as_str(), "exit" | "quit") {
                return Ok(Step::Exit);
            }
            let mut argv = vec![cmd];
            match map.remove("args") {
                None | Some(Value::Null) => {}
                Some(Value::Array(a)) => argv.extend(strings(&a)?),
                Some(Value::String(s)) => argv.extend(args::split_line(&s)?),
                Some(other) => {
                    return Err(Error::InvalidArgument(format!("\"args\" must be an array, got {other}")))
                }
            }
            Ok(Step::Argv { argv, id })
        }
        other => Err(Error::InvalidArgument(format!("not a step: {other}"))),
    }
}

/// Interpret one line; `None` for blank lines and comments.
pub fn step_from_line(line: &str) -> Result<Option<Step>> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return Ok(None);
    }
    if t.starts_with('{') || t.starts_with('[') {
        let v: Value =
            serde_json::from_str(t).map_err(|e| Error::InvalidArgument(format!("invalid JSON step: {e}")))?;
        return step_from_value(v).map(Some);
    }
    let argv = args::split_line(t)?;
    if matches!(argv.first().map(String::as_str), Some("exit" | "quit")) {
        return Ok(Some(Step::Exit));
    }
    Ok(Some(Step::Argv { argv, id: None }))
}

/// Parse a whole script: a JSON array of steps, or one step per line.
pub fn parse_script(text: &str) -> Result<Vec<Step>> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('[') {
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(trimmed) {
            return items.into_iter().map(step_from_value).collect();
        }
    }
    let mut steps = Vec::new();
    for (n, line) in text.lines().enumerate() {
        match step_from_line(line) {
            Ok(Some(s)) => steps.push(s),
            Ok(None) => {}
            Err(e) => return Err(Error::InvalidArgument(format!("line {}: {e}", n + 1))),
        }
    }
    Ok(steps)
}

/// Commands that make no sense inside a script or session.
const NOT_IN_SCRIPTS: &[&str] = &["run", "mcp", "record", "completions", "bench"];

/// Execute one step; returns the command name and its result.
pub fn exec_step(ctx: &mut Ctx, step: &Step) -> (String, Result<Out>) {
    match step {
        Step::Exit => ("exit".into(), Ok(Out::empty())),
        Step::Action { action, .. } => {
            let kind = action.get("type").and_then(Value::as_str).unwrap_or("action").to_string();
            (kind, run_action(ctx, action.clone()))
        }
        Step::Argv { argv, .. } => {
            let name = argv.first().cloned().unwrap_or_default();
            (name, run_argv(ctx, argv))
        }
    }
}

fn run_action(ctx: &mut Ctx, mut action: Value) -> Result<Out> {
    // Mark indices for element actions.
    if let Some(el) = action.get("element").cloned() {
        let index = match &el {
            Value::Number(n) => n.as_u64().map(|n| n.to_string()),
            Value::String(s) if crate::parse::mark_index(s).is_some() => Some(s.clone()),
            _ => None,
        };
        if let Some(index) = index {
            let target = crate::cmd::ui::resolve_target(ctx, &index, None)?;
            let id = target.id.ok_or_else(|| {
                Error::Unsupported(format!("{} has no accessibility handle", target.describe))
            })?;
            action["element"] = json!(id);
        }
    }
    // `"settle": true` / `"observe": "tree"` on an action object, like the flags on a command.
    let after = match action.as_object_mut() {
        Some(map) => crate::cmd::act::After::from_step(ctx, map)?,
        None => None,
    };
    let action: Action =
        serde_json::from_value(action).map_err(|e| Error::InvalidArgument(format!("invalid action: {e}")))?;
    if after.is_none() {
        return crate::cmd::input::perform_all(ctx, vec![action]);
    }
    let actions = [action];
    crate::cmd::act::around_with(ctx, after, Some(&actions), |backend| {
        backend.perform(&actions[0])?;
        Ok(Out::new(json!({ "actions": actions }), ""))
    })
}

fn run_argv(ctx: &mut Ctx, argv: &[String]) -> Result<Out> {
    let Some((name, rest)) = argv.split_first() else {
        return Err(Error::InvalidArgument("empty step".into()));
    };
    let cmd = args::find_command(name)
        .ok_or_else(|| Error::InvalidArgument(format!("unknown command {name:?}")))?;
    if NOT_IN_SCRIPTS.contains(&cmd.name) {
        return Err(Error::InvalidArgument(format!("`{}` cannot run inside a script", cmd.name)));
    }
    // Per-step global flags cannot change the backend mid-session; parse and drop them.
    let mut globals = ctx.g.clone();
    globals.help = false;
    let parsed: Parsed = args::parse_command(cmd, rest, &mut globals)?;
    if globals.help || cmd.name == "help" {
        let topic = if cmd.name == "help" {
            parsed.pos.first().and_then(|n| args::find_command(n))
        } else {
            Some(cmd)
        };
        let text = topic.map_or_else(args::main_help, args::command_help);
        return Ok(Out::new(json!({ "help": text }), text));
    }
    if cmd.name == "version" {
        return crate::cmd::setup::version(ctx);
    }
    crate::cmd::dispatch(ctx, &parsed)
}

fn answer(ctx: &Ctx, name: &str, id: Value, result: &Result<Out>) -> Value {
    let mut doc = output::envelope(name, result, Some(("id", id)));
    if let Some(events) = ctx.take_mock_events() {
        doc["mock_events"] = json!(events);
    }
    doc
}

/// Serve steps from `input` until EOF or `exit`, one JSON answer per step on `out`.
pub fn session(ctx: &mut Ctx, input: impl BufRead, out: &mut impl Write) -> Result<()> {
    ctx.session = true;
    let mut n = 0u64;
    for line in input.lines() {
        let line = line?;
        let step = match step_from_line(&line) {
            Ok(None) => continue,
            Ok(Some(s)) => s,
            Err(e) => {
                n += 1;
                output::write_json_line(out, &answer(ctx, "", json!(n), &Err(e)))?;
                continue;
            }
        };
        if step == Step::Exit {
            break;
        }
        n += 1;
        let id = step.id().cloned().unwrap_or(json!(n));
        let (name, result) = exec_step(ctx, &step);
        output::write_json_line(out, &answer(ctx, &name, id, &result))?;
    }
    Ok(())
}

/// Run a script file. Returns the per-step answers and the first error (if any).
pub fn run_file(ctx: &mut Ctx, steps: &[Step], keep_going: bool) -> (Vec<Value>, Option<Error>, Vec<String>) {
    ctx.session = true;
    let mut answers = Vec::with_capacity(steps.len());
    let mut texts = Vec::new();
    let mut first_error = None;
    for (i, step) in steps.iter().enumerate() {
        if *step == Step::Exit {
            break;
        }
        let id = step.id().cloned().unwrap_or(json!(i + 1));
        let (name, result) = exec_step(ctx, step);
        answers.push(answer(ctx, &name, id, &result));
        match result {
            Ok(out) => {
                if !out.text.is_empty() {
                    texts.push(out.text);
                }
            }
            Err(e) => {
                texts.push(format!("step {} ({name}) failed: {e}", i + 1));
                if first_error.is_none() {
                    first_error = Some(e);
                }
                if !keep_going {
                    break;
                }
            }
        }
    }
    (answers, first_error, texts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_forms() {
        assert_eq!(step_from_line("  # comment").unwrap(), None);
        assert_eq!(
            step_from_line("click 10 20").unwrap(),
            Some(Step::Argv { argv: vec!["click".into(), "10".into(), "20".into()], id: None })
        );
        assert_eq!(step_from_line("exit").unwrap(), Some(Step::Exit));
        assert_eq!(step_from_line(r#"{"cmd":"quit"}"#).unwrap(), Some(Step::Exit));
        let s = step_from_line(r#"{"cmd":"tree","args":["--format","compact"],"id":7}"#).unwrap().unwrap();
        assert_eq!(
            s,
            Step::Argv { argv: vec!["tree".into(), "--format".into(), "compact".into()], id: Some(json!(7)) }
        );
        let s = step_from_line(r#"{"type":"click","at":{"x":1,"y":2},"id":"a"}"#).unwrap().unwrap();
        assert!(matches!(s, Step::Action { id: Some(_), .. }));
        let s = step_from_line(r#"["move", 5, 6]"#).unwrap().unwrap();
        assert_eq!(s, Step::Argv { argv: vec!["move".into(), "5".into(), "6".into()], id: None });
        assert!(step_from_line("{nope").is_err());
        assert!(step_from_line(r#"{"foo":1}"#).is_err());
    }

    #[test]
    fn scripts() {
        let steps =
            parse_script("[{\"type\":\"wait\",\"ms\":0}, \"move 1 2\", [\"key\",\"return\"]]").unwrap();
        assert_eq!(steps.len(), 3);
        let steps = parse_script("move 1 2\n\n# hi\n{\"type\":\"wait\",\"ms\":0}\n").unwrap();
        assert_eq!(steps.len(), 2);
        let err = parse_script("move 1 2\ntype 'oops\n").unwrap_err().to_string();
        assert!(err.contains("line 2"), "{err}");
    }
}
