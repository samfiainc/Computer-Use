//! Observe the UI, pick an element by its mark number, click it — the loop an LLM agent runs.
//!
//! ```sh
//! cargo run -p computer-use --example observe_and_click            # mock
//! cargo run -p computer-use --example observe_and_click -- --real 7 # click mark 7 on this Mac
//! ```
//!
//! Without a mark number nothing is clicked on the real machine; the marks are only listed.

use computer_use::observe::{Format, RenderOptions};
use computer_use::{Computer, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let real = args.iter().any(|a| a == "--real");
    let wanted: Option<u32> = args.iter().find_map(|a| a.parse().ok());

    let computer = if real { Computer::new()? } else { Computer::mock() };

    // One observation: pruned accessibility tree + OCR fallback + numbered marks.
    let seen = computer.observe();
    for note in &seen.notes {
        eprintln!("note: {note}");
    }
    println!("{}", seen.render(&RenderOptions::new(Format::Outline)).text);
    println!(
        "{} marks from {} raw nodes in {:.1} ms",
        seen.stats.marks,
        seen.stats.raw_nodes,
        seen.timings.total_us as f64 / 1000.0
    );

    // On the mock, click the OK button; on the real machine, only what was asked for.
    let index = match (wanted, real) {
        (Some(index), _) => index,
        (None, false) => match seen.marks.iter().find(|m| m.label.as_deref() == Some("OK")) {
            Some(mark) => mark.index,
            None => return Ok(()),
        },
        (None, true) => return Ok(()),
    };

    let mark = computer.mark(index)?;
    println!("clicking [{index}] {}", mark.describe());

    // Act, then return the moment the screen is stable again.
    let (_, after) = computer.act(|c| c.click_mark(index))?;
    println!(
        "settled: {} (changed: {}) after {:.1} ms and {} frames",
        after.settled,
        after.changed,
        after.elapsed.as_secs_f64() * 1000.0,
        after.frames
    );

    // The next turn only needs what changed.
    let delta = computer.observe().diff(&seen);
    println!("{delta:?}");
    Ok(())
}
