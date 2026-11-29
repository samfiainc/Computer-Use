//! A daemon backed by the in-memory mock computer: nothing on this machine is captured or
//! touched. Handy for developing a client in another language.
//!
//! ```sh
//! cargo run -p cu-daemon --example mock_daemon -- /tmp/cu-mock.sock &
//! python3 crates/cu-daemon/examples/client.py /tmp/cu-mock.sock
//! ```

#[cfg(unix)]
fn main() -> cu_core::Result<()> {
    unix::main()
}

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod unix {
    use std::time::Duration;

    use cu_core::mock::MockComputer;
    use cu_daemon::{default_socket_path, Server, ServerConfig};

    pub(super) fn main() -> cu_core::Result<()> {
        let path = std::env::args_os().nth(1).map_or_else(default_socket_path, Into::into);
        let mut config = ServerConfig::at(&path);
        // Go away by itself once nobody has been connected for a minute.
        config.idle_timeout = Some(Duration::from_secs(60));
        let server = Server::bind(MockComputer::new().backend(), config)?;
        eprintln!("mock daemon listening on {}", server.socket_path().display());
        server.run()
    }
}
