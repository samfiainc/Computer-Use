//! The ten-line experience: look at the screen, find something, act on it.
//!
//! By default this drives the in-memory mock, so it is safe to run anywhere:
//!
//! ```sh
//! cargo run -p computer-use --example quick_start
//! ```
//!
//! Pass `--real` to look at (but not touch) your actual Mac: it reports permissions, saves a
//! screenshot under the system temp directory and prints the UI outline. It only clicks and
//! types when you also pass `--act`.

use computer_use::{Computer, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let real = args.iter().any(|a| a == "--real");
    let act = !real || args.iter().any(|a| a == "--act");

    let computer = if real { Computer::new()? } else { Computer::mock() };

    // What is allowed, and exactly how to fix what is not.
    if let Some(help) = computer.permissions().help() {
        eprintln!("{help}\n");
    }

    // See: a frame plus encoded bytes.
    match computer.screenshot() {
        Ok(shot) => {
            let path = std::env::temp_dir().join("computer-use-quick-start.png");
            shot.save(&path)?;
            println!("{}x{} {} -> {}", shot.width(), shot.height(), shot.mime(), path.display());
        }
        Err(e) => eprintln!("no screenshot: {}", computer_use::explain(&e)),
    }

    // Understand: a compact outline with numbered marks.
    println!("{}", computer.describe());

    // Act.
    if act {
        computer.click(r#"textfield[description="Name"]"#)?;
        computer.type_text("Ada Lovelace")?;
        computer.key("return")?;
        if let Some(mock) = computer.mock_computer() {
            println!("input the mock received: {:#?}", mock.events());
        }
    }
    Ok(())
}
