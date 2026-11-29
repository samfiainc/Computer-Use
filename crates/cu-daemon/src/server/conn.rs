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
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::codec::{encode, Encoding};
use crate::framing::{begin_frame, finish_frame};
use crate::net::{write_all_vectored, Stream};
use crate::proto::{Event, ServerMessage};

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
    pub(super) wake: OnceLock<(OwnedFd, OwnedFd)>,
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

    pub(super) fn kill(&self) {
        self.stream.shutdown(Shutdown::Both);
    }

    /// The pipe producers poke, created on first use.
    pub(super) fn wake_fd(&self) -> io::Result<RawFd> {
        if let Some((rx, _)) = self.wake.get() {
            return Ok(rx.as_raw_fd());
        }
        let pair = pipe()?;
        // Only the connection thread creates the pipe, so this cannot race with itself.
        let _ = self.wake.set(pair);
        Ok(self.wake.get().map_or(-1, |(rx, _)| rx.as_raw_fd()))
    }

    /// Drain the wake pipe after `poll` said it was readable.
    pub(super) fn clear_wake(&self) {
        if let Some((rx, _)) = self.wake.get() {
            let mut sink = [0u8; 64];
            // SAFETY: reading into a live buffer from a non-blocking pipe we own.
            while unsafe { libc::read(rx.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) } > 0 {}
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

    fn poke(&self) {
        if let Some((_, tx)) = self.wake.get() {
            // SAFETY: writing one byte from a live buffer to a non-blocking pipe we own; a full
            // pipe already guarantees a wake-up.
            unsafe { libc::write(tx.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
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

pub(super) fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` is a valid array of two descriptors for pipe to fill.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created and are owned by nobody else.
    let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&rx, &tx] {
        // SAFETY: fcntl on descriptors we own.
        unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Ok((rx, tx))
}
