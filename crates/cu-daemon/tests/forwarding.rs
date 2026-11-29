//! Every defaulted backend-trait method must reach the daemon's backend through the client and
//! the pool, rather than being answered by the trait's default (`None`, a no-op,
//! `Unsupported`).

mod common;

use std::sync::Arc;

use cu_daemon::{capability, Client, ClientOptions, ClientPool, Server, ServerConfig};
use cu_wait::testing::forwarding::{unforwarded, ForwardingProbe};

fn probe_daemon() -> (Arc<ForwardingProbe>, cu_daemon::RunningServer, std::path::PathBuf) {
    let probe = ForwardingProbe::new();
    let path = common::temp_dir().join("d.sock");
    let mut config = ServerConfig::at(&path);
    config.shm.slot_capacity = 17 << 20;
    let server = Server::bind(probe.backend(), config).unwrap().spawn();
    (probe, server, path)
}

#[test]
fn the_client_forwards_every_defaulted_method() {
    let (probe, server, path) = probe_daemon();
    let client = Client::connect(&path).unwrap();
    assert!(client.has_capability(capability::SCREEN_PERMISSION));
    assert_eq!(unforwarded(&probe, &client.into_backend()), Vec::<&str>::new());
    server.stop().unwrap();
}

#[test]
fn the_pool_forwards_every_defaulted_method() {
    let (probe, server, path) = probe_daemon();
    let pool = Arc::new(ClientPool::new(ClientOptions::unix(&path), 2));
    assert_eq!(unforwarded(&probe, &pool.backend().unwrap()), Vec::<&str>::new());
    server.stop().unwrap();
}

#[test]
fn screen_permission_round_trips_in_both_encodings() {
    use cu_daemon::codec::{decode, encode, Encoding};
    use cu_daemon::{Call, ClientMessage, Reply, ServerMessage};
    for encoding in [Encoding::Json, Encoding::Binary] {
        let request = ClientMessage::Request { id: 9, call: Call::ScreenPermission };
        let mut bytes = Vec::new();
        encode(encoding, &request, &mut bytes);
        assert_eq!(decode::<ClientMessage>(encoding, &bytes).unwrap(), request);
        for answer in [None, Some(true), Some(false)] {
            let reply = ServerMessage::Response { id: 9, reply: Reply::MaybeBool(answer) };
            let mut bytes = Vec::new();
            encode(encoding, &reply, &mut bytes);
            assert_eq!(decode::<ServerMessage>(encoding, &bytes).unwrap(), reply);
        }
    }
}

#[test]
fn permissions_come_back_in_one_call() {
    let (_probe, server, path) = probe_daemon();
    let client = Client::connect(&path).unwrap();
    let p = client.permissions().unwrap();
    assert_eq!((p.screen_recording, p.accessibility), (Some(true), true));
    server.stop().unwrap();
}
