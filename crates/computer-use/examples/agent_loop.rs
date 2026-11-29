//! An agent loop: a model asks for actions, the executor runs them against the computer and
//! sends back results with screenshots, until the model is done.
//!
//! This example is offline. The "model" is a scripted [`ModelClient`] that asks for one click
//! and then finishes, and the computer is the mock, so nothing leaves the process and nothing
//! is injected:
//!
//! ```sh
//! cargo run -p computer-use --example agent_loop
//! ```
//!
//! For a real provider, enable the `agent-http` feature and build the client with
//! `computer_use::agent::http` (see `crates/cu-agent/examples/anthropic_agent.rs`), then pass
//! it to `Computer::agent` exactly as below.

use computer_use::agent::{
    anthropic, AgentError, Decision, Limits, ModelClient, ModelTurn, ToolCall, TurnInput, TurnStop, Usage,
};
use computer_use::Computer;

/// Stands in for a provider: turn 1 asks for a click on the OK button, turn 2 ends the run.
/// Coordinates are pixels of the screenshot the model was sent (1280x800 for the mock).
struct ScriptedModel {
    turn: u32,
}

impl ModelClient for ScriptedModel {
    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError> {
        self.turn += 1;
        match (&input, self.turn) {
            (TurnInput::User { text, screenshot }, 1) => {
                println!("model received the task {text:?} (screenshot attached: {})", screenshot.is_some());
                // A tool call exactly as the Anthropic Messages API returns it.
                let call: anthropic::ToolUse = serde_json::from_value(serde_json::json!({
                    "type": "tool_use", "id": "toolu_1", "name": "left_click",
                    "toolset_name": "computer", "input": {"coordinate": [340, 415]}
                }))
                .expect("a well-formed tool call");
                Ok(ModelTurn {
                    text: "Clicking OK.".into(),
                    calls: vec![ToolCall::Anthropic(call)],
                    usage: Usage::default(),
                    stop: TurnStop::ToolUse,
                    raw: serde_json::Value::Null,
                })
            }
            _ => Ok(ModelTurn {
                text: "Done: I clicked the OK button.".into(),
                calls: Vec::new(),
                usage: Usage::default(),
                stop: TurnStop::EndTurn,
                raw: serde_json::Value::Null,
            }),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let computer = Computer::mock();

    let mut agent = computer
        .agent(ScriptedModel { turn: 0 })
        .with_limits(Limits { max_steps: 5, ..Limits::default() })
        // The place for "confirm before consequential actions".
        .approve_with(|call| {
            println!("approving {} {}", call.name(), call.input());
            Decision::Allow
        })
        .on_step(|step| {
            println!("step {}: {}", step.step, step.turn.text);
            for output in step.outputs {
                match &output.error {
                    Some(error) => println!("  tool error: {error}"),
                    None => println!("  tool ok (screenshot attached: {})", output.observation.is_some()),
                }
            }
        });

    let outcome = agent.run("Click the OK button.")?;
    println!("{:?} after {} steps: {}", outcome.stop, outcome.steps, outcome.final_text);
    println!("input the mock received: {:#?}", computer.mock_computer().map(|m| m.events()));
    Ok(())
}
