//! A Model Context Protocol server over stdio: point any MCP client at this binary and it can
//! see and control the computer.
//!
//! ```sh
//! cargo build -p computer-use --example mcp_stdio --release
//! # then, in an MCP client's configuration:
//! #   { "command": "/path/to/target/release/examples/mcp_stdio" }
//! ```
//!
//! Configuration comes from the `CU_MCP_*` environment variables (see `cu_mcp::Config`). Pass
//! `--mock` to serve the in-memory mock, and `--guarded` to put the default safety policy
//! between the client and the machine.

use computer_use::{Computer, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut builder = Computer::builder();
    if args.iter().any(|a| a == "--mock") {
        builder = builder.mock();
    }
    #[cfg(feature = "safety")]
    if args.iter().any(|a| a == "--guarded") {
        builder = builder.guarded();
    }
    let computer = builder.build()?;

    // stdout belongs to the protocol; anything for a human goes to stderr.
    if let Some(help) = computer.permissions().help() {
        eprintln!("{help}");
    }
    computer.serve_mcp_stdio()
}
