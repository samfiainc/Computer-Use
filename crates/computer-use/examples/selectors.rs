//! Selector-driven automation: find elements the way Playwright finds DOM nodes, wait for
//! them, and act through the mouse or straight through accessibility.
//!
//! ```sh
//! cargo run -p computer-use --example selectors
//! ```
//!
//! Runs against the mock. The same calls work on `Computer::new()`.

use std::time::Duration;

use computer_use::{Computer, Error, Result, Target};

fn main() -> Result<()> {
    let computer = Computer::mock();

    // Wait for the UI to be there, then query it.
    computer.wait_for("window[title~=\"mock\"]", Duration::from_secs(2))?;
    for found in computer.find_all("window *")? {
        println!("{:8} {}", found.path.to_string(), found.describe());
    }

    // Fill a field through accessibility (no keystrokes), then check it took.
    let field = r#"textfield[description="Name"]"#;
    computer.set_value(field, "Grace Hopper")?;
    println!("value is now {:?}", computer.find(field)?.element.value);

    // Click with the mouse at the element's centre...
    computer.click(r#"button[title="OK"]:enabled"#)?;
    // ...or press it without moving the pointer.
    computer.press(r#"button[title="OK"]"#)?;

    // Loose descriptions are ranked instead of matched.
    for (found, score) in computer.find_like("ok button")? {
        println!("{score:.2} {}", found.describe());
    }

    // Text on screen is a target too (OCR).
    computer.click(Target::text("OK"))?;

    // Mistakes come back with something to act on.
    match computer.click("buton") {
        Err(e @ (Error::NotFound(_) | Error::InvalidArgument(_))) => println!("as expected: {e}"),
        other => println!("unexpected: {other:?}"),
    }
    match computer.click("window *") {
        Err(e) => println!("as expected: {e}"),
        Ok(()) => println!("unexpected: an ambiguous selector was clicked"),
    }

    println!("input the mock received: {:#?}", computer.mock_computer().map(|m| m.events()));
    Ok(())
}
