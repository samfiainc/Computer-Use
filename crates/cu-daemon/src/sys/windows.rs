//! Windows implementation of [`crate::sys`], and the Windows halves of [`crate::net`]: the
//! local transport is an `AF_UNIX` stream socket (Windows 10 1803 and later) at a path in the
//! user's profile, so the protocol, the framing and every code path above the socket are the
//! same as on macOS and Linux.
//!
//! Who may connect is decided the same way too: each side asks the kernel for the peer's
//! process id (`SIO_AF_UNIX_GETPEERPID`, recorded at connect time) and compares the user SID
//! of that process's token with its own. The socket's directory is created with a protected
//! DACL granting only this user (and SYSTEM), which keeps other users from even reaching the
//! socket file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, UdpSocket};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket, RawSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Networking::WinSock as ws;
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::Security::{
    GetLengthSid, GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::CreateDirectoryW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::CancelIoEx;

use super::{PeerUser, PollFd};

/// A socket handle.
pub(crate) type Raw = RawSocket;

pub(crate) const POLLIN: i16 = ws::POLLIN.0;
pub(crate) const POLLOUT: i16 = ws::POLLOUT.0;
pub(crate) const POLLHUP: i16 = ws::POLLHUP.0;
pub(crate) const POLLERR: i16 = ws::POLLERR.0;

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_ACCESS_DENIED: i32 = 5;

/// Longest socket path `AF_UNIX` accepts (`sun_path` is 108 bytes including the NUL).
const MAX_SOCKET_PATH: usize = 107;

/// Environment variable that overrides the default socket path for both daemon and clients.
pub(crate) const SOCKET_ENV: &str = "CU_DAEMON_SOCKET";

fn winsock() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let mut data = ws::WSADATA::default();
        // SAFETY: `data` is a valid out-pointer. WSAStartup is reference counted, so this
        // coexists with the standard library's own initialisation; it is never undone.
        unsafe { ws::WSAStartup(0x0202, &mut data) };
    });
}

fn last_wsa_error() -> io::Error {
    // SAFETY: no preconditions.
    io::Error::from_raw_os_error(unsafe { ws::WSAGetLastError() }.0)
}

fn sock(raw: Raw) -> ws::SOCKET {
    ws::SOCKET(raw as usize)
}

fn denied(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// Wait until one of `fds` is ready or `timeout_ms` passes (`-1`: forever). Returns how many
/// entries have events.
pub(crate) fn poll(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
    let mut raw = [ws::WSAPOLLFD::default(); 4];
    assert!(fds.len() <= raw.len(), "poll takes at most {} entries", raw.len());
    // WSAPoll rejects invalid sockets instead of skipping them, so unused slots are left out.
    let mut map = [0usize; 4];
    let mut n = 0;
    for (i, fd) in fds.iter_mut().enumerate() {
        fd.revents = 0;
        if let Some(socket) = fd.raw {
            raw[n] = ws::WSAPOLLFD {
                fd: sock(socket),
                events: ws::WSAPOLL_EVENT_FLAGS(fd.events),
                revents: Default::default(),
            };
            map[n] = i;
            n += 1;
        }
    }
    if n == 0 {
        if timeout_ms < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "poll with nothing to wait for"));
        }
        std::thread::sleep(Duration::from_millis(timeout_ms as u64));
        return Ok(0);
    }
    // SAFETY: `raw` holds `n` initialised WSAPOLLFD structs for sockets the caller owns.
    let rc = unsafe { ws::WSAPoll(raw.as_mut_ptr(), n as u32, timeout_ms) };
    if rc < 0 {
        return Err(last_wsa_error());
    }
    for k in 0..n {
        fds[map[k]].revents = raw[k].revents.0;
    }
    Ok(rc as usize)
}

/// A loopback UDP socket connected to itself: [`poke`](Wake::poke) from any thread makes
/// [`raw`](Wake::raw) readable. `WSAPoll` waits only on sockets, so a pipe will not do.
#[derive(Debug)]
pub(crate) struct Wake {
    socket: UdpSocket,
}

impl Wake {
    pub(crate) fn new() -> io::Result<Wake> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.connect(socket.local_addr()?)?;
        socket.set_nonblocking(true)?;
        Ok(Wake { socket })
    }

    /// The socket to poll for readability.
    pub(crate) fn raw(&self) -> Raw {
        self.socket.as_raw_socket()
    }

    pub(crate) fn poke(&self) {
        // A full receive buffer already guarantees a wake-up.
        let _ = self.socket.send(&[1]);
    }

    /// Consume every pending poke.
    pub(crate) fn drain(&self) {
        let mut sink = [0u8; 16];
        while self.socket.recv(&mut sink).is_ok() {}
    }
}

/// Read whatever `raw` has ready without blocking: the byte count, 0 at end of stream, or a
/// negative value when nothing is ready (or on error). Winsock has no `MSG_DONTWAIT`, so a
/// zero-timeout poll decides whether the read can block.
pub(crate) fn recv_nonblocking(raw: Raw, buf: &mut [u8]) -> isize {
    let mut fd = [PollFd::new(Some(raw), POLLIN)];
    match poll(&mut fd, 0) {
        Ok(n) if n > 0 => {}
        _ => return -1,
    }
    let len = buf.len().min(i32::MAX as usize);
    // SAFETY: `buf[..len]` is a valid writable region; the socket is readable, so recv returns
    // without blocking.
    let n = unsafe { ws::recv(sock(raw), &mut buf[..len], ws::SEND_RECV_FLAGS(0)) as isize };
    // A peer that went away without a clean shutdown surfaces as a reset rather than as end of
    // stream; either way it will send nothing more.
    if n < 0
        && matches!(
            last_wsa_error().kind(),
            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
        )
    {
        return 0;
    }
    n
}

/// Socket buffer size requested for each direction.
const SOCKET_BUFFER: i32 = 1 << 20;

/// Large socket buffers, best effort (`AF_UNIX` sockets may refuse the option).
pub(crate) fn tune_socket(raw: Raw) {
    let size = SOCKET_BUFFER.to_ne_bytes();
    for name in [ws::SO_SNDBUF, ws::SO_RCVBUF] {
        // SAFETY: `size` is a live i32 and the slice length matches it.
        unsafe { ws::setsockopt(sock(raw), ws::SOL_SOCKET, name, Some(&size)) };
    }
}

/// True when the peer may have closed the connection completely. Callers ask only after the
/// peer finished sending, and on Windows an `AF_UNIX` peer that merely shut down its write
/// side looks exactly like one that closed: a zero-byte send succeeds, `WSAPoll` reports
/// `POLLHUP | POLLWRNORM`, a peek reads end of stream and `getpeername`, the peer's pid and
/// `SO_ERROR` are unchanged in both cases. So end of stream counts as gone; a half-closed
/// client's long request is cancelled (it still gets the error reply) rather than holding
/// the input lock for a client that may be gone.
pub(crate) fn peer_gone(_raw: Raw) -> bool {
    true
}

/// True when the connection on `raw` has ended or is ending: the peer closed, reset or shut
/// it down. Unlike Unix, Windows lets a write to a closed `AF_UNIX` peer succeed and reports
/// the loss only on the next read, so a client checks this before reusing an idle connection.
/// The daemon never shuts down its side of a live connection, and anything it sent before
/// going (a goodbye) is of no use to a request about to be written, so `POLLHUP` decides even
/// with unread data waiting.
pub(crate) fn peer_closed(raw: Raw) -> bool {
    // Asking for writability too makes the poll report at once; WSAPoll flags a peer's close
    // (or shutdown) with POLLHUP and does not report end of stream as readable.
    let mut fd = [PollFd::new(Some(raw), POLLIN | POLLOUT)];
    match poll(&mut fd, 0) {
        Ok(0) => return false,
        Ok(_) => {}
        Err(_) => return true,
    }
    if fd[0].revents & (POLLHUP | POLLERR) != 0 {
        return true;
    }
    if fd[0].revents & POLLIN == 0 {
        return false;
    }
    let mut byte = [0u8; 1];
    // SAFETY: `byte` is a valid 1-byte buffer; the socket is readable, so this returns at once.
    let rc = unsafe { ws::recv(sock(raw), &mut byte, ws::MSG_PEEK) };
    rc == 0 || (rc < 0 && last_wsa_error().kind() != io::ErrorKind::WouldBlock)
}

/// What the socket looks like right now, for diagnosing transport behaviour in tests.
#[cfg(test)]
pub(crate) fn probe(raw: Raw) -> String {
    // SAFETY: as in `peer_gone`.
    let zero = unsafe { ws::send(sock(raw), &[], ws::SEND_RECV_FLAGS(0)) };
    let zero_err = if zero < 0 { last_wsa_error().to_string() } else { String::new() };
    let mut fd = [PollFd::new(Some(raw), POLLIN | POLLOUT)];
    let polled = poll(&mut fd, 0).map(|n| (n, fd[0].revents));
    let mut byte = [0u8; 1];
    let _ = set_socket_nonblocking(raw, true);
    // SAFETY: valid 1-byte buffer; the socket is non-blocking for this call.
    let rc = unsafe { ws::recv(sock(raw), &mut byte, ws::MSG_PEEK) };
    let peek = format!("{rc} {}", if rc < 0 { last_wsa_error().to_string() } else { String::new() });
    let _ = set_socket_nonblocking(raw, false);
    let mut addr = ws::SOCKADDR_UN { sun_family: ws::ADDRESS_FAMILY(0), sun_path: [0; 108] };
    let mut len = std::mem::size_of::<ws::SOCKADDR_UN>() as i32;
    // SAFETY: `addr` is a writable SOCKADDR_UN of `len` bytes.
    let rc = unsafe { ws::getpeername(sock(raw), (&mut addr as *mut ws::SOCKADDR_UN).cast(), &mut len) };
    let peername = format!("{rc} {}", if rc < 0 { last_wsa_error().to_string() } else { String::new() });
    let pid = peer_user(raw).map(|_| ()).map_err(|e| e.to_string());
    let mut err = [0u8; 4];
    let mut elen = 4i32;
    // SAFETY: a 4-byte out-buffer for SO_ERROR.
    let rc = unsafe {
        ws::getsockopt(
            sock(raw),
            ws::SOL_SOCKET,
            ws::SO_ERROR,
            windows::core::PSTR(err.as_mut_ptr()),
            &mut elen,
        )
    };
    format!(
        "zero-send {zero} {zero_err}; poll {polled:?}; peek {peek}; getpeername {peername}; peer_user {pid:?}; \
         SO_ERROR {rc} {}",
        i32::from_le_bytes(err)
    )
}

/// Make a read blocked on `raw` in another thread return (with an error). Blocking Winsock
/// calls on an overlapped socket are I/O requests on its handle, which `CancelIoEx` cancels;
/// `shutdown(SD_RECEIVE)` alone leaves them waiting.
pub(crate) fn cancel_blocking_io(raw: Raw) {
    // SAFETY: cancelling I/O on a socket handle the caller owns; no OVERLAPPED is named, so
    // every pending request on the handle is cancelled. Failure (nothing pending) is fine.
    let _ = unsafe { CancelIoEx(HANDLE(raw as usize as *mut core::ffi::c_void), None) };
}

/// Fill `buf` with bytes from the system CSPRNG.
pub(crate) fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    for chunk in buf.chunks_mut(1 << 16) {
        // SAFETY: `chunk` is a valid writable buffer; no algorithm handle is needed with
        // BCRYPT_USE_SYSTEM_PREFERRED_RNG.
        unsafe { BCryptGenRandom(None, chunk, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
            .ok()
            .map_err(io::Error::other)?;
    }
    Ok(())
}

// ---- identity ------------------------------------------------------------------------------

/// A process handle or token closed on drop.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The user SID (as bytes) of the token of `process`.
fn token_user_sid(process: HANDLE) -> io::Result<Vec<u8>> {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a valid out-pointer; `process` is a live handle with query rights.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(io::Error::from)?;
    let token = Handle(token);
    let mut len = 0u32;
    // SAFETY: a size query: no buffer, `len` receives the size needed. It "fails" with
    // ERROR_INSUFFICIENT_BUFFER by design.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 storage keeps TOKEN_USER (pointer-aligned) properly aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` has room for `len` bytes and outlives the call.
    unsafe { GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len) }
        .map_err(io::Error::from)?;
    // SAFETY: GetTokenInformation(TokenUser) wrote a TOKEN_USER at the start of `buf`, whose
    // SID pointer points into `buf`, which is still alive here.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: `sid` is a valid SID inside `buf`.
    let sid_len = unsafe { GetLengthSid(sid) } as usize;
    // SAFETY: the SID occupies `sid_len` readable bytes.
    Ok(unsafe { std::slice::from_raw_parts(sid.0.cast::<u8>(), sid_len) }.to_vec())
}

/// This process's user SID, as bytes.
fn own_sid() -> io::Result<&'static [u8]> {
    static SID: OnceLock<Vec<u8>> = OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid);
    }
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing.
    let sid = token_user_sid(unsafe { GetCurrentProcess() })?;
    Ok(SID.get_or_init(|| sid))
}

/// `S-1-5-21-…` for a SID given as bytes.
fn sid_string(sid: &[u8]) -> String {
    let mut text = PWSTR::null();
    // SAFETY: `sid` holds a valid SID (it came from GetLengthSid's extent); `text` receives a
    // LocalAlloc'd string that is freed below.
    if unsafe { ConvertSidToStringSidW(PSID(sid.as_ptr().cast_mut().cast()), &mut text) }.is_err() {
        return "an unknown SID".into();
    }
    // SAFETY: `text` is a NUL-terminated wide string from ConvertSidToStringSidW.
    let s = unsafe { text.to_string() }.unwrap_or_default();
    // SAFETY: freeing the LocalAlloc'd string exactly once.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    s
}

/// The user at the other end of a connected `AF_UNIX` socket: the kernel records the peer's
/// process id at connect time, and that process's token says whose it is.
pub(crate) fn peer_user(raw: Raw) -> io::Result<PeerUser> {
    let mut pid = 0u32;
    let mut returned = 0u32;
    // SAFETY: `pid` is a valid 4-byte out-buffer; no overlapped I/O.
    let rc = unsafe {
        ws::WSAIoctl(
            sock(raw),
            ws::SIO_AF_UNIX_GETPEERPID,
            None,
            0,
            Some((&mut pid as *mut u32).cast()),
            4,
            &mut returned,
            None,
            None,
        )
    };
    if rc != 0 {
        return Err(last_wsa_error());
    }
    let ours = own_sid()?;
    if pid == std::process::id() {
        return Ok(PeerUser::Same);
    }
    // SAFETY: plain call; the handle is closed by `Handle`.
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => Handle(h),
        Err(e) if io::Error::from(e.clone()).raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
            return Ok(PeerUser::Other(format!("process {pid}, which this user may not inspect")))
        }
        Err(e) => return Err(e.into()),
    };
    match token_user_sid(process.0) {
        Ok(sid) if sid == ours => Ok(PeerUser::Same),
        Ok(sid) => Ok(PeerUser::Other(sid_string(&sid))),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
            Ok(PeerUser::Other(format!("process {pid}, which this user may not inspect")))
        }
        Err(e) => Err(e),
    }
}

// ---- AF_UNIX sockets -----------------------------------------------------------------------

fn sockaddr(path: &Path) -> io::Result<ws::SOCKADDR_UN> {
    let bytes = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket path is not valid Unicode"))?
        .as_bytes();
    let mut addr = ws::SOCKADDR_UN { sun_family: ws::ADDRESS_FAMILY(ws::AF_UNIX), sun_path: [0; 108] };
    if bytes.len() > MAX_SOCKET_PATH || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket path is longer than {MAX_SOCKET_PATH} bytes: {}", path.display()),
        ));
    }
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = src as i8;
    }
    Ok(addr)
}

fn new_socket() -> io::Result<OwnedSocket> {
    winsock();
    // SAFETY: plain call; the socket is owned by the returned OwnedSocket.
    let s = unsafe {
        ws::WSASocketW(
            i32::from(ws::AF_UNIX),
            ws::SOCK_STREAM.0,
            0,
            None,
            0,
            ws::WSA_FLAG_OVERLAPPED | ws::WSA_FLAG_NO_HANDLE_INHERIT,
        )
    }
    .map_err(|_| last_wsa_error())?;
    // SAFETY: `s` is a fresh, valid socket nobody else owns.
    Ok(unsafe { OwnedSocket::from_raw_socket(s.0 as RawSocket) })
}

fn set_socket_nonblocking(raw: Raw, nonblocking: bool) -> io::Result<()> {
    let mut arg = u32::from(nonblocking);
    // SAFETY: FIONBIO takes a pointer to a u32 flag.
    if unsafe { ws::ioctlsocket(sock(raw), ws::FIONBIO, &mut arg) } != 0 {
        return Err(last_wsa_error());
    }
    Ok(())
}

/// A listening `AF_UNIX` socket.
#[derive(Debug)]
pub(crate) struct UnixListener {
    socket: OwnedSocket,
}

impl UnixListener {
    pub(crate) fn bind(path: &Path) -> io::Result<UnixListener> {
        let addr = sockaddr(path)?;
        let socket = new_socket()?;
        let raw = sock(socket.as_raw_socket());
        // SAFETY: `addr` is a valid SOCKADDR_UN of the given size.
        if unsafe {
            ws::bind(
                raw,
                (&addr as *const ws::SOCKADDR_UN).cast(),
                std::mem::size_of::<ws::SOCKADDR_UN>() as i32,
            )
        } != 0
        {
            return Err(last_wsa_error());
        }
        // SAFETY: a bound socket we own.
        if unsafe { ws::listen(raw, 128) } != 0 {
            return Err(last_wsa_error());
        }
        Ok(UnixListener { socket })
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        set_socket_nonblocking(self.socket.as_raw_socket(), nonblocking)
    }

    pub(crate) fn accept(&self) -> io::Result<(UnixStream, ())> {
        // SAFETY: accept on a listening socket we own; the peer address is not wanted.
        let s = unsafe { ws::accept(sock(self.socket.as_raw_socket()), None, None) }
            .map_err(|_| last_wsa_error())?;
        // SAFETY: `s` is a fresh, valid socket nobody else owns.
        let owned = unsafe { OwnedSocket::from_raw_socket(s.0 as RawSocket) };
        Ok((UnixStream::new(TcpStream::from(owned)), ()))
    }

    pub(crate) fn raw(&self) -> Raw {
        self.socket.as_raw_socket()
    }
}

/// How long a blocking read waits on the socket before it looks again (see `UnixStream`).
const READ_RECHECK: Duration = Duration::from_millis(100);

/// `WSAETIMEDOUT`, what a blocking `recv` fails with when `SO_RCVTIMEO` passes.
const WSAETIMEDOUT: i32 = 10060;

/// A connected `AF_UNIX` stream socket.
///
/// The socket lives in a `std::net::TcpStream`, which on Windows is a thin wrapper over a
/// Winsock `SOCKET`: `recv`, `send`, `WSASend`, `shutdown`, `SO_RCVTIMEO` / `SO_SNDTIMEO` and
/// `FIONBIO` behave identically for `AF_UNIX`. Nothing TCP-specific (addresses, Nagle) is
/// ever called on it.
///
/// Reads do not trust a blocked `recv` to wake up when the peer closes. Now and then (one
/// connection in a few hundred to a few thousand on CI runners) Windows records the peer's end
/// of stream on the socket, so that the next `recv` returns it at once, yet never wakes the
/// `recv` already waiting: that sleeps until `SO_RCVTIMEO` passes, or forever. A blocking
/// read therefore waits in `WSAPoll`, which looks at the socket's current state, for at most
/// `READ_RECHECK` at a time, and calls `recv` only once the socket is readable or hung up.
/// The read timeout and the blocking mode are mirrored here for that wait.
#[derive(Debug)]
pub(crate) struct UnixStream {
    socket: TcpStream,
    /// The read timeout in nanoseconds, `u64::MAX` for none.
    read_timeout: AtomicU64,
    nonblocking: AtomicBool,
    /// This side's read direction was shut down: a read returns at once (end of stream).
    /// `WSAPoll` does not report a local shutdown.
    read_shut: AtomicBool,
}

impl UnixStream {
    fn new(socket: TcpStream) -> UnixStream {
        UnixStream {
            socket,
            read_timeout: AtomicU64::new(u64::MAX),
            nonblocking: AtomicBool::new(false),
            read_shut: AtomicBool::new(false),
        }
    }

    pub(crate) fn connect(path: &Path) -> io::Result<UnixStream> {
        let addr = sockaddr(path)?;
        let socket = new_socket()?;
        // SAFETY: `addr` is a valid SOCKADDR_UN of the given size.
        if unsafe {
            ws::connect(
                sock(socket.as_raw_socket()),
                (&addr as *const ws::SOCKADDR_UN).cast(),
                std::mem::size_of::<ws::SOCKADDR_UN>() as i32,
            )
        } != 0
        {
            return Err(last_wsa_error());
        }
        Ok(UnixStream::new(TcpStream::from(socket)))
    }

    pub(crate) fn raw(&self) -> Raw {
        self.socket.as_raw_socket()
    }

    pub(crate) fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        if how != Shutdown::Write {
            self.read_shut.store(true, Ordering::Release);
        }
        self.socket.shutdown(how)
    }

    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        // Also set on the socket: std validates the value, and the `recv` that follows a
        // successful wait is bounded too.
        self.socket.set_read_timeout(timeout)?;
        let nanos = timeout.map_or(u64::MAX, |t| u64::try_from(t.as_nanos()).unwrap_or(u64::MAX - 1));
        self.read_timeout.store(nanos, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.socket.set_write_timeout(timeout)
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.socket.set_nonblocking(nonblocking)?;
        self.nonblocking.store(nonblocking, Ordering::Relaxed);
        Ok(())
    }

    /// Wait until `recv` will not block — data, end of stream, a hang-up or an error is there,
    /// or this side's reads were shut down — or fail with `WSAETIMEDOUT` once the read timeout
    /// passes.
    fn wait_readable(&self) -> io::Result<()> {
        let timeout = match self.read_timeout.load(Ordering::Relaxed) {
            u64::MAX => None,
            nanos => Some(Duration::from_nanos(nanos)),
        };
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            if self.read_shut.load(Ordering::Acquire) {
                return Ok(());
            }
            let wait = match deadline {
                None => READ_RECHECK,
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(io::Error::from_raw_os_error(WSAETIMEDOUT));
                    }
                    left.min(READ_RECHECK)
                }
            };
            // Rounded up, so that a deadline is not polled for in zero-length spins.
            let ms = wait.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
            let mut fd = [PollFd::new(Some(self.raw()), POLLIN)];
            match poll(&mut fd, ms) {
                Ok(0) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Ready, or the poll itself failed: let `recv` report what is there.
                _ => return Ok(()),
            }
        }
    }
}

impl Read for &UnixStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.nonblocking.load(Ordering::Relaxed) {
            self.wait_readable()?;
        }
        (&self.socket).read(buf)
    }
}

impl Write for &UnixStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&self.socket).write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        (&self.socket).write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for UnixStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for UnixStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        (&*self).write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// ---- paths and files -----------------------------------------------------------------------

/// Where the daemon listens unless told otherwise:
///
/// 1. `%CU_DAEMON_SOCKET%`, if set;
/// 2. `%LOCALAPPDATA%\cu\run\daemon.sock`;
/// 3. `%TEMP%\cu\daemon.sock` (a per-user directory) when there is no `LOCALAPPDATA` or the
///    path would be too long for an `AF_UNIX` address.
///
/// A directory the daemon creates gets a protected DACL that grants only this user and SYSTEM.
pub fn default_socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os(SOCKET_ENV).filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) {
        let path = Path::new(&dir).join("cu").join("run").join("daemon.sock");
        if path.as_os_str().len() <= MAX_SOCKET_PATH {
            return path;
        }
    }
    std::env::temp_dir().join("cu").join("daemon.sock")
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Security attributes with a protected DACL: full control for this user and SYSTEM,
/// nothing inherited. Used for the socket directory and the shared-memory section.
pub(crate) struct PrivateSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

impl PrivateSecurity {
    pub(crate) fn new() -> io::Result<PrivateSecurity> {
        let sddl = format!("D:P(A;OICI;GA;;;{})(A;OICI;GA;;;SY)", sid_string(own_sid()?));
        let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` receives a LocalAlloc'd descriptor
        // that Drop frees.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(io::Error::from)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        Ok(PrivateSecurity { descriptor, attributes })
    }

    /// Valid while `self` lives.
    pub(crate) fn as_ptr(&self) -> *const SECURITY_ATTRIBUTES {
        &self.attributes
    }
}

impl Drop for PrivateSecurity {
    fn drop(&mut self) {
        // SAFETY: freeing the LocalAlloc'd descriptor exactly once.
        unsafe { LocalFree(Some(HLOCAL(self.descriptor.0))) };
    }
}

/// Create `dir` with [`PrivateSecurity`]. An existing directory is left alone.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    let security = PrivateSecurity::new()?;
    let path = wide(dir);
    // SAFETY: `path` is NUL-terminated and `security` outlives the call.
    match unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(security.as_ptr())) } {
        Ok(()) => Ok(()),
        Err(e) => {
            let e = io::Error::from(e);
            if e.kind() == io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Create the socket's parent directory (private to this user) if it is missing, and refuse
/// one that is a symlink or junction (whoever owns the link could re-point it).
pub(crate) fn prepare_socket_dir(socket: &Path) -> io::Result<()> {
    if socket.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket path is longer than {MAX_SOCKET_PATH} bytes: {}", socket.display()),
        ));
    }
    let Some(dir) = socket.parent().filter(|d| !d.as_os_str().is_empty()) else { return Ok(()) };
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            create_private_dir(dir)?;
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let meta = fs::symlink_metadata(dir)?;
    if is_reparse_point(&meta) {
        return Err(denied(format!(
            "{} is a symlink or junction; point the socket at the real directory",
            dir.display()
        )));
    }
    if !meta.is_dir() {
        return Err(denied(format!("{} is not a directory", dir.display())));
    }
    Ok(())
}

/// Bind the daemon's socket. A stale socket left by a dead daemon is replaced (the caller
/// holds the instance lock, so nobody else serves it); anything else at `path` (a regular
/// file, a directory) is refused rather than clobbered.
pub(crate) fn bind_private_socket(path: &Path) -> io::Result<UnixListener> {
    match fs::symlink_metadata(path) {
        // An AF_UNIX socket file is a reparse point; a regular file or directory is not.
        Ok(meta) if meta.is_dir() || !is_reparse_point(&meta) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a socket", path.display()),
            ))
        }
        Ok(_) => fs::remove_file(path)?,
        Err(_) => {}
    }
    UnixListener::bind(path)
}

/// Open `path` for writing without following a symlink, and refuse anything but a regular
/// file.
fn open_private(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let file = options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse_point(&meta) {
        return Err(denied(format!("{} is not a regular file", path.display())));
    }
    Ok(file)
}

/// Write a small bookkeeping file next to the socket, never through a symlink. It inherits
/// the socket directory's private DACL.
pub(crate) fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| is_reparse_point(&m)) {
        return Err(denied(format!("{} is a symlink", path.display())));
    }
    let mut file = open_private(path, OpenOptions::new().write(true).create(true).truncate(true))?;
    file.write_all(contents)
}

/// Makes the daemon single-instance per socket path: `<socket>.lock` held open without write
/// sharing. The OS closes it if the process dies.
#[derive(Debug)]
pub(crate) struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Open `<socket>.lock` exclusively for writing. Fails with `AddrInUse` (naming the
    /// holder's pid) if another daemon has it.
    pub(crate) fn acquire(socket: &Path) -> io::Result<InstanceLock> {
        let path = crate::net::sibling(socket, "lock");
        if fs::symlink_metadata(&path).is_ok_and(|m| is_reparse_point(&m)) {
            return Err(denied(format!("{} is a symlink", path.display())));
        }
        let opened = open_private(
            &path,
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(FILE_SHARE_READ),
        );
        let mut file = match opened {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                let mut holder = String::new();
                if let Ok(f) =
                    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path)
                {
                    let _ = f.take(32).read_to_string(&mut holder);
                }
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("another daemon (pid {}) is already serving {}", holder.trim(), socket.display()),
                ));
            }
            Err(e) => return Err(e),
        };
        file.set_len(0)?;
        write!(file, "{}", std::process::id())?;
        Ok(InstanceLock { _file: file })
    }
}
