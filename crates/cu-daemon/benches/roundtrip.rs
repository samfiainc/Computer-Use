//! Round-trip latency benchmarks (filled in once the server and client exist).

use criterion::{criterion_group, criterion_main, Criterion};
use cu_daemon::codec::{decode, encode, Encoding};
use cu_daemon::{Call, ClientMessage};

fn codec(c: &mut Criterion) {
    let msg = ClientMessage::Request { id: 7, call: Call::Ping };
    let mut buf = Vec::new();
    c.bench_function("codec/ping/binary", |b| {
        b.iter(|| {
            buf.clear();
            encode(Encoding::Binary, &msg, &mut buf);
            decode::<ClientMessage>(Encoding::Binary, &buf).unwrap()
        })
    });
}

criterion_group!(benches, codec);
criterion_main!(benches);
