//! From an API key to a running agent.
//!
//! This example drives `MockComputer`, so it is safe to run anywhere: the model's actions are
//! recorded, not injected. Swap `computer.backend()` for a real macOS backend from the
//! platform crates to control an actual machine.
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run -p cu-agent --features http --example anthropic_agent -- "Click the OK button"
//! ```

use cu_agent::{anthropic, http, Limits};
use cu_core::mock::MockComputer;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("ANTHROPIC_API_KEY")?;
    let task =
        std::env::args().nth(1).unwrap_or_else(|| "Click the OK button, then tell me what you did.".into());

    let computer = MockComputer::new();
    // The fast loop: streamed replies whose calls run as they arrive, scripted `act` turns,
    // a prompt that asks for few large turns. `http::anthropic_agent` is the plain one.
    let mut agent = http::fast_anthropic_agent(computer.backend(), key, anthropic::DEFAULT_MODEL)
        .with_limits(Limits { max_steps: 10, ..Limits::default() })
        .on_step(|step| {
            let calls: Vec<String> =
                step.turn.calls.iter().map(|c| format!("{} {}", c.name(), c.input())).collect();
            println!("step {}: {} {calls:?}", step.step, step.turn.text.trim());
        });
    let outcome = agent.run(&task)?;

    println!(
        "{:?} after {} steps, {} tokens: {}",
        outcome.stop,
        outcome.steps,
        outcome.usage.total(),
        outcome.final_text
    );
    println!("input that would have been injected: {:#?}", computer.events());
    Ok(())
}
