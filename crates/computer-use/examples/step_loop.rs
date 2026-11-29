//! The agent step: act, wait exactly as long as the UI takes, observe — one call per turn.
//!
//! Runs against the in-memory mock, so it is safe anywhere and touches nothing:
//!
//! ```sh
//! cargo run -p computer-use --example step_loop
//! ```
//!
//! Pass `--real` to *observe* your actual Mac the same way (no input is sent: the steps are
//! empty batches). It prints which change notifications came up and where each step's time
//! went.

use computer_use::{Action, Computer, Delivery, ObserveMode, Point, Result};

fn main() -> Result<()> {
    let real = std::env::args().any(|a| a == "--real");
    let computer = if real { Computer::new()? } else { Computer::mock() };
    if let Some(help) = computer.permissions().help() {
        eprintln!("{help}\n");
    }

    // Turn 1: nothing to compare with, so the text is the whole numbered outline.
    let first = computer.step(&[], ObserveMode::Diff)?;
    let text = first.text.as_ref().map_or("", |t| t.text.as_str());
    println!("-- first turn ({:?})\n{text}", first.effect);
    println!("events: {:?}", computer.event_status());

    // Turn 2: act, settle, and get back only what changed. The mock does not react, which is
    // exactly the case an agent wants called out instead of a second full screen.
    let actions = if real { Vec::new() } else { vec![Action::click(Point::new(340.0, 415.0))] };
    let next = computer.step(&actions, ObserveMode::DiffAndScreenshot)?;
    println!("-- second turn ({:?}, nothing changed: {})", next.effect, next.nothing_changed());
    println!("{}", next.text.as_ref().map_or("", |t| t.text.as_str()));
    println!(
        "event-driven: {}  screenshot: {}  timings: {:?}",
        next.event_driven,
        next.screenshot.as_ref().map_or("none".to_string(), |s| format!("{}x{}", s.width(), s.height())),
        next.timings
    );

    // Non-disruptive mode: one window, elements through accessibility, the cursor left alone.
    // (Mock only here: against a real window this would deliver input.)
    if !real {
        let window = computer.for_window("Mock Window")?;
        let how = window.click(r#"button[title="OK"]"#)?;
        assert_eq!(how, Delivery::Accessibility);
        println!("-- pressed OK in window {} via {how:?}", window.window().id.0);
        println!("refused outside the window: {}", window.click((5.0, 5.0)).unwrap_err());
    }
    Ok(())
}
