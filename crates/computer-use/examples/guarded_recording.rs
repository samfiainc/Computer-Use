//! Safety and recording layered around a computer: a policy that refuses dangerous actions, a
//! kill switch, and a trajectory of everything that was attempted.
//!
//! ```sh
//! cargo run -p computer-use --example guarded_recording
//! ```
//!
//! Runs against the mock. The same builder calls wrap `Computer::new()`.

use computer_use::record::Sink;
use computer_use::safety::Policy;
use computer_use::{Computer, Error, Result};

fn main() -> Result<()> {
    let policy = Policy::from_toml_str(
        r#"
        [keys]
        deny_chords = ["cmd+q", "cmd+w"]

        [[regions.deny]]   # keep off the menu bar
        x = 0.0
        y = 0.0
        width = 1280.0
        height = 30.0

        [limits]
        max_text_len = 200
        "#,
    )?;

    let computer = Computer::builder().mock().policy(policy).record_to(Sink::Memory).build()?;

    computer.reasoning("Fill in the name and confirm.");
    computer.click(r#"textfield[description="Name"]"#)?;
    computer.type_text("Ada")?;

    // The policy answers before anything reaches the machine.
    for attempt in [computer.key("cmd+q"), computer.click((640.0, 10.0))] {
        match attempt {
            Err(Error::Blocked(why)) => println!("blocked: {why}"),
            other => println!("unexpected: {other:?}"),
        }
    }

    // The kill switch: every further action fails fast, held keys are released.
    computer.abort("user took over");
    println!("after abort: {:?}", computer.click((640.0, 400.0)).map_err(|e| e.to_string()));

    if let Some(guard) = computer.guard() {
        println!("{:?}", guard.stats());
    }
    if let Some(summary) = computer.finish_recording()? {
        if let Some(trajectory) = summary.trajectory {
            println!("{}", trajectory.to_markdown(&Default::default()));
        }
    }
    Ok(())
}
