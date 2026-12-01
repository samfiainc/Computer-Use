//! Unix implementation of [`crate::sys`].

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use super::{PeerUser, PollFd};

/// A socket or pipe descriptor.
pub(crate) type Raw = RawFd;

pub(crate) const POLLIN: i16 = libc::POLLIN;
pub(crate) const POLLOUT: i16 = libc::POLLOUT;
pub(crate) const POLLHUP: i16 = libc::POLLHUP;
pub(crate) const POLLERR: i16 = libc::POLLERR;

/// Wait until one of `fds` is ready or `timeout_ms` passes (`-1`: forever). Returns how many
/// entries have events; an interrupted wait is an `Interrupted` error.
pub(crate) fn poll(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
    let mut raw = [libc::pollfd { fd: -1, events: 0, revents: 0 }; 4];
    assert!(fds.len() <= raw.len(), "poll takes at most {} entries", raw.len());
    for (slot, fd) in raw.iter_mut().zip(fds.iter()) {
        // A negative descriptor is ignored by poll.
        *slot = libc::pollfd { fd: fd.raw.unwrap_or(-1), events: fd.events, revents: 0 };
    }
    // SAFETY: `raw` holds `fds.len()` valid pollfd structs.
    let rc = unsafe { libc::poll(raw.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    for (fd, slot) in fds.iter_mut().zip(raw.iter()) {
        fd.revents = slot.revents;
    }
    Ok(rc as usize)
}

/// A self-pipe: [`poke`](Wake::poke) from any thread makes [`raw`](Wake::raw) readable.
#[derive(Debug)]
pub(crate) struct Wake {
    rx: OwnedFd,
    tx: OwnedFd,
}

impl Wake {
    pub(crate) fn new() -> io::Result<Wake> {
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
        Ok(Wake { rx, tx })
    }

    /// The end to poll for readability.
    pub(crate) fn raw(&self) -> Raw {
        self.rx.as_raw_fd()
    }

    pub(crate) fn poke(&self) {
        // SAFETY: writing one byte from a live buffer to a non-blocking pipe we own; a full
        // pipe already guarantees a wake-up.
        unsafe { libc::write(self.tx.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }

    /// Consume every pending poke.
    pub(crate) fn drain(&self) {
        let mut sink = [0u8; 64];
        // SAFETY: reading into a live buffer from a non-blocking pipe we own.
        while unsafe { libc::read(self.rx.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) } > 0 {}
    }
}

/// Read whatever `raw` has ready without blocking: the byte count, 0 at end of stream, or a
/// negative value when nothing is ready (or on error).
pub(crate) fn recv_nonblocking(raw: Raw, buf: &mut [u8]) -> isize {
    // SAFETY: `buf` is a valid, writable region of `buf.len()` bytes for the duration of the
    // call; MSG_DONTWAIT keeps it from blocking.
    unsafe { libc::recv(raw, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) }
}

/// Socket buffer size requested for each direction.
const SOCKET_BUFFER: libc::c_int = 1 << 20;

fn set_opt(fd: RawFd, level: libc::c_int, name: libc::c_int, value: libc::c_int) -> bool {
    // SAFETY: `value` is a live c_int and the length matches it.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    rc == 0
}

/// No SIGPIPE, and socket buffers large enough that an inline frame does not take thousands
/// of 8 KiB hand-offs. Best effort: the kernel clamps or refuses sizes above its limit.
pub(crate) fn tune_socket(fd: Raw) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    set_opt(fd, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1);
    for size in [SOCKET_BUFFER, SOCKET_BUFFER / 4] {
        if set_opt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF, size)
            && set_opt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF, size)
        {
            break;
        }
    }
}

/// True when the peer has closed the connection completely, as opposed to merely shutting
/// down its write side. Linux reports full closure through POLLHUP; a zero-byte send
/// catches broken connections on the other Unix implementations.
pub(crate) fn peer_gone(fd: Raw) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut probe = libc::pollfd { fd, events: 0, revents: 0 };
        // SAFETY: one valid pollfd; a zero timeout never waits or consumes peer data.
        if unsafe { libc::poll(&mut probe, 1, 0) } > 0 && probe.revents & libc::POLLHUP != 0 {
            return true;
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = libc::MSG_DONTWAIT;
    // SAFETY: a zero-length send from a valid (empty) buffer; SO_NOSIGPIPE / MSG_NOSIGNAL
    // keep a dead peer from raising SIGPIPE.
    let rc = unsafe { libc::send(fd, [0u8; 1].as_ptr().cast(), 0, flags) };
    rc < 0
        && matches!(
            io::Error::last_os_error().kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::NotConnected
        )
}

/// This process's effective uid.
pub(crate) fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The user at the other end of a connected Unix socket. The kernel records the
/// credentials the peer had when it called connect(2) or listen(2); the peer cannot forge
/// them.
pub(crate) fn peer_user(fd: Raw) -> io::Result<PeerUser> {
    let uid = peer_uid(fd)?;
    Ok(if uid == euid() { PeerUser::Same } else { PeerUser::Other(format!("uid {uid}")) })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(fd: RawFd) -> io::Result<u32> {
    // SAFETY: ucred is plain data; the kernel fills at most `len` bytes of it.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: valid out-pointers of the advertised size.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn peer_uid(fd: RawFd) -> io::Result<u32> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: valid out-pointers; getpeereid reads the LOCAL_PEERCRED of a connected socket.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// Fill `buf` with bytes from the kernel's CSPRNG.
pub(crate) fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    for chunk in buf.chunks_mut(256) {
        // SAFETY: `chunk` is a valid writable region of at most 256 bytes, getentropy's limit.
        if unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
