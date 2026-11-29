//! Run the daemon: one long-lived process that holds the macOS permissions and the warm
//! capture stream, serving any number of clients over a local socket.
//!
//! ```sh
//! cargo run -p computer-use --example daemon -- --mock            # serve the mock
//! cargo run -p computer-use --example daemon -- --mock --self-test # serve, connect, exit
//! cargo run -p computer-use --example daemon                       # serve this Mac
//! ```
//!
//! Clients connect with `Computer::connect()` (or `Computer::builder().daemon_at(path)`), or
//! from any language using the protocol in `crates/cu-daemon/PROTOCOL.md`.

#[cfg(unix)]
fn main() -> computer_use::Result<()> {
    use computer_use::daemon::ServerConfig;
    use computer_use::Computer;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mock = args.iter().any(|a| a == "--mock");
    let self_test = args.iter().any(|a| a == "--self-test");

    let computer = if mock { Computer::mock() } else { Computer::new()? };
    if let Some(help) = computer.permissions().help() {
        eprintln!("{help}");
    }

    // The self-test uses a private socket so it never collides with a daemon you are running.
    let config = if self_test {
        ServerConfig::at(std::env::temp_dir().join(format!("cu-example-{}.sock", std::process::id())))
    } else {
        ServerConfig::default()
    };
    let server = computer.daemon_server(config)?;
    let socket = server.socket_path().to_path_buf();
    eprintln!("listening on {}", socket.display());

    if !self_test {
        return server.run();
    }

    // Serve in the background and drive it as a client would from another process.
    let running = server.spawn();
    let client = Computer::builder().daemon_at(&socket).build()?;
    let shot = client.screenshot()?;
    eprintln!("client saw a {}x{} screen through the daemon", shot.frame.width, shot.frame.height);
    eprintln!("frontmost app: {}", client.frontmost_app()?.name);
    drop(client);
    running.stop()
}

#[cfg(not(unix))]
fn main() {
    eprintln!("the daemon needs a Unix platform");
}
