//! One client connection: the socket, its write lock, and the outbox through which every
//! other thread hands it events.
//!
//! Only the connection's own thread writes events to the socket. The watcher, the kill switch
//! and anyone else *enqueue* them here and nudge the connection thread through a pipe. That
//! gives three properties the protocol relies on:
//!
//! * a client that stops reading stalls only its own thread (and is disconnected after the
//!   write timeout), never the watcher or other clients;
//! * the outbox is bounded: when a client falls behind, frame events (which supersede each
//!   other) are dropped first, and the gap shows in the per-subscription `seq`;
//! * ordering is decided in one place: an event enqueued after `unsubscribe` deactivated its
//!   subscription is never queued, and events still queued are purged before the answer.

use std::collections::VecDeque;
use std::io::{self, Write as _};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::codec::{encode, Encoding};
use crate::framing::{begin_frame, finish_frame};
use crate::net::{write_all_vectored, Stream};
use crate::proto::{Event, ServerMessage};
use crate::sys::{Raw, Wake};

use super::lock;

/// An encoded event waiting for the connection thread.
pub(super) struct Queued {
    pub(super) subscription: u64,
    /// Frame events are the first to go when the outbox overflows.
    pub(super) droppable: bool,
    /// Header and payload, ready to write.
    pub(super) bytes: Vec<u8>,
    pub(super) blob: Option<Arc<[u8]>>,
}

#[derive(Default)]
pub(super) struct Outbox {
    pub(super) queue: VecDeque<Queued>,
    pub(super) blob_bytes: usize,
}

/// Limits on what may wait in one connection's outbox.
#[derive(Clone, Copy)]
pub(super) struct OutboxLimits {
    pub(super) events: usize,
    pub(super) blob_bytes: usize,
}

pub(super) struct Conn {
    pub(super) id: u64,
    pub(super) stream: Stream,
    /// Guards the socket's write side; the buffer is scratch space for one-off messages.
    pub(super) write: Mutex<Vec<u8>>,
    /// Encoding of the client's hello, used for events.
    pub(super) encoding: AtomicU8,
    pub(super) shm: AtomicBool,
    /// The `events` capability: the client wants the `shutdown` broadcast.
    pub(super) events: AtomicBool,
    pub(super) capabilities: OnceLock<Vec<String>>,
    pub(super) outbox: Mutex<Outbox>,
    /// Read end polled by the connection thread, write end poked by producers. Created when the
    /// connection first subscribes; connections that never do pay nothing.
    pub(super) wake: OnceLock<Wake>,
    pub(super) dropped_events: AtomicU64,
}

/// A subscription's identity and delivery state, shared by the watcher and the connection.
pub(super) struct SubKey<'a> {
    pub(super) id: u64,
    pub(super) seq: &'a AtomicU64,
    pub(super) active: &'a AtomicBool,
}

impl Conn {
    pub(super) fn new(id: u64, stream: Stream) -> Conn {
        Conn {
            id,
            stream,
            write: Mutex::new(Vec::new()),
            encoding: AtomicU8::new(Encoding::Json as u8),
            shm: AtomicBool::new(false),
            events: AtomicBool::new(false),
            capabilities: OnceLock::new(),
            outbox: Mutex::new(Outbox::default()),
            wake: OnceLock::new(),
            dropped_events: AtomicU64::new(0),
        }
    }

    pub(super) fn encoding(&self) -> Encoding {
        Encoding::from_u8(self.encoding.load(Ordering::Relaxed)).unwrap_or(Encoding::Json)
    }

    /// Write pre-framed bytes, then the blob, in one `writev` where possible.
    pub(super) fn write(&self, framed: &[u8], blob: Option<&[u8]>) -> io::Result<()> {
        let _guard = lock(&self.write);
        write_all_vectored(&self.stream, &[framed, blob.unwrap_or_default()])
    }

    /// Encode and write one message from any thread.
    pub(super) fn send(
        &self,
        encoding: Encoding,
        msg: &ServerMessage,
        blob: Option<&[u8]>,
    ) -> io::Result<()> {
        let mut scratch = lock(&self.write);
        scratch.clear();
        let start = begin_frame(&mut scratch);
        encode(encoding, msg, &mut scratch);
        finish_frame(&mut scratch, start, encoding, blob.map_or(0, <[u8]>::len));
        write_all_vectored(&self.stream, &[&scratch, blob.unwrap_or_default()])
    }

    /// End the connection from another thread, waking the connection thread if it is blocked
    /// reading (on Windows by cancelling the read).
    pub(super) fn kill(&self) {
        self.stream.shutdown(Shutdown::Both);
    }

    /// End the connection from its own thread, after its last write: the client sees end of
    /// stream right after whatever it was sent last (a `fatal`, say).
    ///
    /// Unlike [`kill`](Self::kill) this cancels nothing: the connection thread is the socket's
    /// only reader and is not reading. On Windows, cancelling the socket's I/O right after the
    /// shutdown occasionally left the `AF_UNIX` peer waiting for an end of stream that never
    /// came, although the daemon had closed its side.
    pub(super) fn close(&self) {
        self.stream.shutdown_without_cancel(Shutdown::Both);
    }

    /// The channel producers poke, created on first use.
    pub(super) fn wake_fd(&self) -> io::Result<Raw> {
        if let Some(wake) = self.wake.get() {
            return Ok(wake.raw());
        }
        // Only the connection thread creates the channel, so this cannot race with itself.
        let _ = self.wake.set(Wake::new()?);
        self.wake.get().map(Wake::raw).ok_or_else(|| io::Error::other("wake channel missing"))
    }

    /// Drain the wake channel after `poll` said it was readable.
    pub(super) fn clear_wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake.drain();
        }
    }

    /// Queue `event` for subscription `sub`, unless the subscription is no longer active. The
    /// activity check and the sequence number are taken under the outbox lock, which is also
    /// where `unsubscribe` deactivates, so the two cannot interleave.
    pub(super) fn enqueue(
        &self,
        sub: SubKey<'_>,
        event: Event,
        blob: Option<Arc<[u8]>>,
        limits: OutboxLimits,
    ) -> bool {
        let droppable = matches!(event, Event::Frame(_));
        let encoding = self.encoding();
        let mut outbox = lock(&self.outbox);
        if !sub.active.load(Ordering::Acquire) {
            return false;
        }
        let seq = sub.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let msg = ServerMessage::Event { subscription: sub.id, seq, event };
        let mut bytes = Vec::with_capacity(160);
        let start = begin_frame(&mut bytes);
        encode(encoding, &msg, &mut bytes);
        finish_frame(&mut bytes, start, encoding, blob.as_deref().map_or(0, <[u8]>::len));
        let blob_len = blob.as_deref().map_or(0, <[u8]>::len);
        // Make room: superseded frame events go first, then (only if the client is hopelessly
        // behind) the oldest of anything.
        while !outbox.queue.is_empty()
            && (outbox.queue.len() >= limits.events || outbox.blob_bytes + blob_len > limits.blob_bytes)
        {
            let victim = outbox.queue.iter().position(|q| q.droppable).unwrap_or(0);
            if let Some(gone) = outbox.queue.remove(victim) {
                outbox.blob_bytes -= gone.blob.as_deref().map_or(0, <[u8]>::len);
                self.dropped_events.fetch_add(1, Ordering::Relaxed);
            }
        }
        outbox.blob_bytes += blob_len;
        outbox.queue.push_back(Queued { subscription: sub.id, droppable, bytes, blob });
        drop(outbox);
        self.poke();
        true
    }

    /// Wake the connection thread if it waits in `poll` (only once it has subscribed).
    pub(super) fn poke(&self) {
        if let Some(wake) = self.wake.get() {
            wake.poke();
        }
    }

    /// Deactivate a subscription and forget whatever it still had queued. Called by the
    /// connection thread, which is the only writer of events, before it answers `unsubscribe`.
    pub(super) fn deactivate(&self, subscription: u64, active: &AtomicBool) {
        let mut outbox = lock(&self.outbox);
        active.store(false, Ordering::Release);
        let mut freed = 0;
        outbox.queue.retain(|q| {
            let keep = q.subscription != subscription;
            if !keep {
                freed += q.blob.as_deref().map_or(0, <[u8]>::len);
            }
            keep
        });
        outbox.blob_bytes -= freed;
    }

    /// Write `pending` (responses not yet sent) followed by every queued event, coalescing
    /// small messages into as few writes as possible. Only the connection thread calls this.
    pub(super) fn flush_with_events(&self, pending: &mut Vec<u8>) -> io::Result<()> {
        let queued = {
            let mut outbox = lock(&self.outbox);
            outbox.blob_bytes = 0;
            std::mem::take(&mut outbox.queue)
        };
        if pending.is_empty() && queued.is_empty() {
            return Ok(());
        }
        let _guard = lock(&self.write);
        let mut result = Ok(());
        for q in queued {
            if result.is_err() {
                break;
            }
            pending.extend_from_slice(&q.bytes);
            if let Some(blob) = &q.blob {
                result = write_all_vectored(&self.stream, &[pending, blob]);
                pending.clear();
            }
        }
        if result.is_ok() && !pending.is_empty() {
            result = (&self.stream).write_all(pending);
        }
        pending.clear();
        result
    }
}
