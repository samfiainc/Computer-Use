//! The few OS primitives the transport needs, behind one interface: `poll` over sockets, a
//! wake-up channel a thread can poke to interrupt that poll, a non-blocking read, socket
//! tuning and the peer's identity.
//!
//! * Unix: `poll(2)`, a pipe, `MSG_DONTWAIT`, `getpeereid` / `SO_PEERCRED`.
//! * Windows: `WSAPoll`, a loopback UDP socket connected to itself (`WSAPoll` only waits on
//!   sockets), and `AF_UNIX` stream sockets (Windows 10 1803 and later) whose peer is
//!   identified by process id (`SIO_AF_UNIX_GETPEERPID`) and then by the user SID of that
//!   process's token.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::default_socket_path;
#[cfg(windows)]
pub(crate) use self::windows::*;

/// Who is at the other end of a local socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerUser {
    /// The same user as this process.
    Same,
    /// Someone else, described for an error message (`uid 501`, `S-1-5-21-…`).
    Other(String),
}

/// One entry for [`poll`]: a socket (or wake channel) and the events to wait for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PollFd {
    pub(crate) raw: Option<Raw>,
    pub(crate) events: i16,
    pub(crate) revents: i16,
}

impl PollFd {
    /// Wait for `events` on `raw`; `None` is an unused slot that never becomes ready.
    pub(crate) fn new(raw: Option<Raw>, events: i16) -> PollFd {
        PollFd { raw, events, revents: 0 }
    }

    /// Whether anything at all was reported for this entry.
    pub(crate) fn ready(&self) -> bool {
        self.revents != 0
    }
}

/// Milliseconds for [`poll`]: `None` waits forever.
pub(crate) fn timeout_ms(timeout: Option<std::time::Duration>) -> i32 {
    timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32)
}
