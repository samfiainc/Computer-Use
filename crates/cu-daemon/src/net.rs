//! Socket plumbing shared by the server and the client: one stream type over local and TCP
//! sockets, peer credentials, buffer tuning, the default socket path and the instance lock.
//!
//! The local socket is a Unix-domain socket on every OS: on Windows an `AF_UNIX` socket
//! (Windows 10 1803 and later, see [`crate::sys`]), whose path and file helpers live in
//! `sys::windows`; the Unix versions are here.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(unix)]
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
pub(crate) use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
use std::os::windows::io::AsRawSocket;

#[cfg(windows)]
pub use crate::sys::default_socket_path;
#[cfg(windows)]
pub(crate) use crate::sys::{
    bind_private_socket, prepare_socket_dir, write_private_file, InstanceLock, UnixListener, UnixStream,
};
use crate::sys::{PeerUser, Raw};

/// Environment variable that overrides the default socket path for both daemon and clients.
pub const SOCKET_ENV: &str = "CU_DAEMON_SOCKET";

/// Longest socket path the OS accepts (`sun_path` is 104 bytes on macOS, 108 on Linux,
/// including the terminating NUL).
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 103;

/// Where the daemon listens unless told otherwise:
///
/// 1. `$CU_DAEMON_SOCKET`, if set;
/// 2. `$XDG_RUNTIME_DIR/cu/daemon.sock`, if that variable is set;
/// 3. `$HOME/.cu/run/daemon.sock`;
/// 4. `/tmp/cu-<uid>/daemon.sock` when there is no home directory or the path would be too
///    long for a Unix socket address.
///
/// The directory is created with mode 0700 and the socket with mode 0600.
///
/// On Windows: `%CU_DAEMON_SOCKET%`, else `%LOCALAPPDATA%\cu\run\daemon.sock`, else
/// `%TEMP%\cu\daemon.sock`; a directory the daemon creates there is private to the user.
#[cfg(unix)]
pub fn default_socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os(SOCKET_ENV).filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|p| !p.is_empty()) {
        let path = Path::new(&dir).join("cu").join("daemon.sock");
        if path.as_os_str().len() <= MAX_SOCKET_PATH {
            return path;
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
        let path = Path::new(&home).join(".cu").join("run").join("daemon.sock");
        if path.as_os_str().len() <= MAX_SOCKET_PATH {
            return path;
        }
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/cu-{uid}/daemon.sock"))
}

#[cfg(unix)]
pub(crate) use crate::sys::euid;

#[cfg(unix)]
fn denied(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// Create the socket's parent directory (mode 0700) if it is missing, and refuse to use one
/// that could let another user interfere: the directory itself must not be a symlink (whoever
/// owns the link could re-point it), must belong to this user (or be a root-owned sticky
/// directory such as `/tmp`, where others cannot replace our files), and must not be writable
/// by group or others.
#[cfg(unix)]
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
            // Intermediate directories get 0700 too; the umask can only tighten it.
            fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    check_private_dir(dir)
}

#[cfg(unix)]
fn check_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(dir)?;
    let mode = meta.mode();
    let sticky = mode & 0o1000 != 0;
    let ours = meta.uid() == euid();
    let shared_sticky = meta.uid() == 0 && sticky;
    if meta.file_type().is_symlink() {
        return Err(denied(format!(
            "{} is a symlink; point the socket at the real directory",
            dir.display()
        )));
    }
    if !meta.is_dir() || !(ours || shared_sticky) || (ours && mode & 0o022 != 0) {
        return Err(denied(format!("{} is not a private directory owned by this user", dir.display())));
    }
    Ok(())
}

pub(crate) use crate::sys::random_bytes;

/// A random `u64` from the kernel's CSPRNG.
pub(crate) fn random_u64() -> io::Result<u64> {
    let mut b = [0u8; 8];
    random_bytes(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// Bind the daemon's Unix socket with mode 0600 from the first instant: bind under a random
/// temporary name in the same directory, chmod, then atomically rename over `path`. A stale
/// socket left by a dead daemon is replaced; anything else at `path` (a regular file, a
/// directory, someone else's socket) is refused rather than clobbered.
#[cfg(unix)]
pub(crate) fn bind_private_socket(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_socket() && !meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a socket", path.display()),
            ))
        }
        Ok(meta) if meta.uid() != euid() => {
            return Err(denied(format!("{} belongs to another user", path.display())))
        }
        Ok(_) | Err(_) => {}
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".cu-{:012x}", random_u64()? & 0xFFFF_FFFF_FFFF));
    if tmp.as_os_str().len() > MAX_SOCKET_PATH {
        // No room for a temporary name; the directory is private, so a plain bind is safe.
        let _ = fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        return Ok(listener);
    }
    let listener = UnixListener::bind(&tmp)?;
    let placed =
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = placed {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(listener)
}

/// Write a small bookkeeping file next to the socket: mode 0600, never through a symlink, and
/// only into a regular file of this user's (opening a planted FIFO fails instead of blocking).
#[cfg(unix)]
pub(crate) fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != euid() {
        return Err(denied(format!("{} is not a regular file owned by this user", path.display())));
    }
    file.write_all(contents)
}

/// Read back a bookkeeping file written by [`write_private_file`], at most `max` bytes. Like
/// the writer it never follows a symlink, and it refuses anything but a regular file of this
/// user's: in a shared sticky directory another user could otherwise plant a FIFO (opening
/// it would block the daemon's startup forever) or point it at a file of their choosing.
#[cfg(unix)]
pub(crate) fn read_private_file(path: &Path, max: u64) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != euid() {
        return Err(denied(format!("{} is not a regular file owned by this user", path.display())));
    }
    let mut contents = String::new();
    file.take(max).read_to_string(&mut contents)?;
    Ok(contents)
}

/// Read back a bookkeeping file written by `write_private_file`, at most `max` bytes. The
/// socket directory is private to the user on Windows (see `sys::windows`).
#[cfg(windows)]
pub(crate) fn read_private_file(path: &Path, max: u64) -> io::Result<String> {
    let mut contents = String::new();
    std::fs::File::open(path)?.take(max).read_to_string(&mut contents)?;
    Ok(contents)
}

/// An exclusive advisory lock that makes the daemon single-instance per socket path. Held for
/// as long as the value lives; the kernel releases it if the process dies.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct InstanceLock {
    _file: File,
}

#[cfg(unix)]
impl InstanceLock {
    /// Lock `<socket>.lock`. Fails with `AddrInUse` (naming the holder's pid) if another
    /// daemon has it. The file is opened without following symlinks and must be a regular
    /// file owned by this user, so a planted link cannot make the daemon truncate anything.
    pub(crate) fn acquire(socket: &Path) -> io::Result<InstanceLock> {
        use std::os::unix::fs::MetadataExt;
        let path = sibling(socket, "lock");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            // Non-blocking so that a planted FIFO is refused below rather than waited on.
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != euid() {
            return Err(denied(format!("{} is not a regular file owned by this user", path.display())));
        }
        // SAFETY: flock on a descriptor we own.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::WouldBlock {
                let mut holder = String::new();
                let _ = Read::by_ref(&mut file).take(32).read_to_string(&mut holder);
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("another daemon (pid {}) is already serving {}", holder.trim(), socket.display()),
                ));
            }
            return Err(e);
        }
        file.set_len(0)?;
        write!(file, "{}", std::process::id())?;
        Ok(InstanceLock { _file: file })
    }
}

/// `<socket>.<ext>`, the daemon's bookkeeping files next to the socket.
pub(crate) fn sibling(socket: &Path, ext: &str) -> PathBuf {
    let mut name = socket.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

/// A connected Unix or TCP stream.
#[derive(Debug)]
pub(crate) enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    pub(crate) fn is_unix(&self) -> bool {
        matches!(self, Stream::Unix(_))
    }

    /// The socket handle, for `poll`.
    pub(crate) fn fd(&self) -> Raw {
        match self {
            #[cfg(unix)]
            Stream::Unix(s) => s.as_raw_fd(),
            #[cfg(windows)]
            Stream::Unix(s) => s.raw(),
            #[cfg(unix)]
            Stream::Tcp(s) => s.as_raw_fd(),
            #[cfg(windows)]
            Stream::Tcp(s) => s.as_raw_socket(),
        }
    }

    /// Shut down one or both directions. Unix also wakes a thread blocked reading this
    /// socket (it sees end of stream); Winsock does not, so on Windows the blocked read is
    /// cancelled as well (it fails instead of seeing end of stream, with the same effect).
    pub(crate) fn shutdown(&self, how: Shutdown) {
        self.shutdown_without_cancel(how);
        #[cfg(windows)]
        if how != Shutdown::Write {
            crate::sys::cancel_blocking_io(self.fd());
        }
    }

    /// Shut down one or both directions and nothing more: for the thread that reads this
    /// socket, once it is done with it. No read is in progress then, so there is nothing to
    /// wake, and on Windows cancelling the socket's I/O right after the shutdown can swallow
    /// the end of stream the peer is waiting for.
    pub(crate) fn shutdown_without_cancel(&self, how: Shutdown) {
        let _ = match self {
            Stream::Unix(s) => s.shutdown(how),
            Stream::Tcp(s) => s.shutdown(how),
        };
    }

    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_read_timeout(timeout),
            Stream::Tcp(s) => s.set_read_timeout(timeout),
        }
    }

    pub(crate) fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_write_timeout(timeout),
            Stream::Tcp(s) => s.set_write_timeout(timeout),
        }
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_nonblocking(nonblocking),
            Stream::Tcp(s) => s.set_nonblocking(nonblocking),
        }
    }

    /// Settings every connection wants: blocking mode (accepted sockets inherit the
    /// listener's non-blocking flag on BSD and Windows), no SIGPIPE, no Nagle delay, and
    /// socket buffers large enough that an inline frame does not take thousands of 8 KiB
    /// hand-offs.
    pub(crate) fn tune(&self) -> io::Result<()> {
        self.set_nonblocking(false)?;
        if let Stream::Tcp(s) = self {
            s.set_nodelay(true)?;
        }
        crate::sys::tune_socket(self.fd());
        Ok(())
    }

    /// True when the peer has closed the connection completely, as opposed to merely
    /// shutting down its write side (a half-closed peer still reads its answers). A zero-byte
    /// send tells the two apart without writing anything on Unix; Windows cannot, and answers
    /// true (see `sys::peer_gone`).
    pub(crate) fn peer_gone(&self) -> bool {
        crate::sys::peer_gone(self.fd())
    }

    /// True when the peer has certainly closed or reset the connection (Windows). Writes to
    /// a closed peer succeed there and only the next read fails, so an idle connection is
    /// checked before a request is written to it; on Unix the write itself fails.
    #[cfg(windows)]
    pub(crate) fn closed_by_peer(&self) -> bool {
        crate::sys::peer_closed(self.fd())
    }

    /// The user of the process at the other end of a local socket.
    pub(crate) fn peer_user(&self) -> io::Result<PeerUser> {
        let Stream::Unix(_) = self else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "peer credentials need a local socket"));
        };
        crate::sys::peer_user(self.fd())
    }
}

/// A raw connection to a daemon's local socket — a Unix-domain socket, `AF_UNIX` on Windows —
/// for code that speaks the protocol itself (tests, protocol tools, bridges). [`Client`]
/// is what almost everyone wants instead: it also checks that the daemon runs as this user.
///
/// [`Client`]: crate::Client
#[derive(Debug)]
pub struct LocalStream(UnixStream);

impl LocalStream {
    /// Connect to the socket at `path`.
    pub fn connect(path: impl AsRef<Path>) -> io::Result<LocalStream> {
        UnixStream::connect(path.as_ref()).map(LocalStream)
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_write_timeout(timeout)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        self.0.shutdown(how)
    }
}

impl Read for LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }
}

impl Read for &LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }
}

impl Write for LocalStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&self.0).write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        (&self.0).write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Write for &LocalStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&self.0).write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        (&self.0).write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&mut &*s).read(buf),
            Stream::Tcp(s) => (&mut &*s).read(buf),
        }
    }
}

impl Write for &Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&mut &*s).write(buf),
            Stream::Tcp(s) => (&mut &*s).write(buf),
        }
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&mut &*s).write_vectored(bufs),
            Stream::Tcp(s) => (&mut &*s).write_vectored(bufs),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Compare a presented secret with the expected one. The loop always runs over the expected
/// secret's length and never exits early, so the time taken does not depend on the presented
/// bytes (or their length).
pub(crate) fn constant_time_eq(given: &[u8], expected: &[u8]) -> bool {
    let mut diff = u8::from(given.len() != expected.len());
    for (i, &e) in expected.iter().enumerate() {
        diff |= e ^ given.get(i).copied().unwrap_or(!e);
    }
    std::hint::black_box(diff) == 0
}

/// Write several buffers with as few `writev` calls as the kernel allows: a frame header and
/// its multi-megabyte blob go out in one system call instead of two.
pub(crate) fn write_all_vectored(mut w: impl Write, bufs: &[&[u8]]) -> io::Result<()> {
    let (mut index, mut offset) = (0usize, 0usize);
    while index < bufs.len() {
        if offset == bufs[index].len() {
            index += 1;
            offset = 0;
            continue;
        }
        let mut slices = [io::IoSlice::new(&[]); 4];
        let mut n = 0;
        for (k, buf) in bufs[index..].iter().take(slices.len()).enumerate() {
            slices[k] = io::IoSlice::new(if k == 0 { &buf[offset..] } else { buf });
            n += 1;
        }
        let mut written = match w.write_vectored(&slices[..n]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => written,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        while written > 0 && index < bufs.len() {
            let left = bufs[index].len() - offset;
            if written >= left {
                written -= left;
                index += 1;
                offset = 0;
            } else {
                offset += written;
                written = 0;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A connected pair of local sockets, through a listener at `dir/p.sock`.
    fn connected_pair(dir: &Path) -> (UnixStream, UnixStream) {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("p.sock");
        let listener = bind_private_socket(&path).unwrap();
        let client = UnixStream::connect(&path).unwrap();
        let server = listener.accept().unwrap().0;
        (client, server)
    }

    #[cfg(unix)]
    #[test]
    fn peer_of_a_socketpair_is_us() {
        let (a, _b) = UnixStream::pair().unwrap();
        let stream = Stream::Unix(a);
        stream.tune().unwrap();
        assert_eq!(stream.peer_user().unwrap(), PeerUser::Same);
    }

    #[test]
    fn peer_of_a_local_connection_is_us_on_both_ends() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-peer-{}", std::process::id()));
        let (client, server) = connected_pair(&dir);
        for stream in [Stream::Unix(client), Stream::Unix(server)] {
            stream.tune().unwrap();
            assert_eq!(stream.peer_user().unwrap(), PeerUser::Same);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn instance_lock_is_exclusive_and_released_on_drop() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-lock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("d.sock");
        let first = InstanceLock::acquire(&socket).unwrap();
        let err = InstanceLock::acquire(&socket).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert!(err.to_string().contains(&std::process::id().to_string()), "{err}");
        drop(first);
        // Another test in this process may fork a child (plutil) while `first` is open; the
        // child shares the lock until it execs, so allow a moment for that to pass.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while let Err(e) = InstanceLock::acquire(&socket) {
            assert!(std::time::Instant::now() < deadline, "lock never released: {e}");
            std::thread::sleep(Duration::from_millis(5));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn socket_dir_is_created_private_and_long_paths_are_refused() {
        let root = std::env::temp_dir().join(format!("cu-daemon-dir-{}", std::process::id()));
        let socket = root.join("nested").join("d.sock");
        prepare_socket_dir(&socket).unwrap();
        assert!(fs::metadata(socket.parent().unwrap()).unwrap().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(socket.parent().unwrap()).unwrap().mode() & 0o777, 0o700);
        }
        // The directory is usable: a socket binds and accepts there.
        drop(bind_private_socket(&socket).unwrap());
        let long = root.join("x".repeat(120)).join("d.sock");
        assert_eq!(prepare_socket_dir(&long).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn vectored_writes_survive_short_writes() {
        /// Accepts at most `n` bytes per call, like a full socket buffer.
        struct Short(Vec<u8>, usize);
        impl Write for Short {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let n = buf.len().min(self.1);
                self.0.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let parts: [&[u8]; 5] = [b"head", b"", b"payload", b"x", &[7u8; 1000]];
        let expected: Vec<u8> = parts.concat();
        for n in [1, 3, 5, 64, 4096] {
            let mut w = Short(Vec::new(), n);
            write_all_vectored(&mut w, &parts).unwrap();
            assert_eq!(w.0, expected, "chunk {n}");
        }
    }

    #[test]
    fn socket_is_bound_private_and_replaces_only_stale_sockets() {
        let root = std::env::temp_dir().join(format!("cu-daemon-bind-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("d.sock");
        drop(bind_private_socket(&path).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A stale socket is replaced...
        let listener = bind_private_socket(&path).unwrap();
        UnixStream::connect(&path).unwrap();
        drop(listener);
        // ...but a regular file is not.
        let file = root.join("f.sock");
        fs::write(&file, b"precious").unwrap();
        assert_eq!(bind_private_socket(&file).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&file).unwrap(), b"precious");
        // No temporary names are left behind.
        let names: Vec<_> = fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn planted_symlinks_are_refused() {
        let root = std::env::temp_dir().join(format!("cu-daemon-link-{}", std::process::id()));
        let real = root.join("real");
        fs::create_dir_all(&real).unwrap();
        // A symlinked socket directory is refused...
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = prepare_socket_dir(&link.join("d.sock")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        // ...so is a lock file that is a symlink to something the daemon would truncate...
        let victim = root.join("victim");
        fs::write(&victim, b"keep me").unwrap();
        std::os::unix::fs::symlink(&victim, real.join("d.sock.lock")).unwrap();
        assert!(InstanceLock::acquire(&real.join("d.sock")).is_err());
        // ...and a bookkeeping file that is a symlink.
        std::os::unix::fs::symlink(&victim, real.join("d.sock.shm")).unwrap();
        assert!(write_private_file(&real.join("d.sock.shm"), b"x").is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep me");
        // A group-writable directory of ours is refused too.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&real, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(prepare_socket_dir(&real.join("d.sock")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    /// Bookkeeping files next to a socket in a shared sticky directory can be planted by
    /// another user; a FIFO must be refused promptly, never block the daemon.
    #[cfg(unix)]
    #[test]
    fn planted_fifos_and_links_are_refused_without_blocking() {
        let root = std::env::temp_dir().join(format!("cu-daemon-fifo-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let socket = root.join("d.sock");
        for ext in ["shm", "lock"] {
            let c =
                std::ffi::CString::new(sibling(&socket, ext).into_os_string().into_encoded_bytes()).unwrap();
            // SAFETY: a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = socket.clone();
        std::thread::spawn(move || {
            let note = sibling(&probe, "shm");
            let _ = tx.send((
                read_private_file(&note, 64).is_err(),
                write_private_file(&note, b"/cu-1").is_err(),
                InstanceLock::acquire(&probe).is_err(),
            ));
        });
        let refused = rx.recv_timeout(Duration::from_secs(5)).expect("a planted FIFO blocked the daemon");
        assert_eq!(refused, (true, true, true));
        // A symlinked note is not read through either.
        let victim = root.join("victim");
        fs::write(&victim, b"/cu-1").unwrap();
        let note = root.join("e.sock.shm");
        std::os::unix::fs::symlink(&victim, &note).unwrap();
        assert!(read_private_file(&note, 64).is_err());
        // A real note reads back, bounded.
        let real = root.join("f.sock.shm");
        write_private_file(&real, b"/cu-1-2").unwrap();
        assert_eq!(read_private_file(&real, 64).unwrap(), "/cu-1-2");
        assert_eq!(read_private_file(&real, 3).unwrap(), "/cu");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_closed_peer_is_told_apart_from_a_half_closed_one() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-gone-{}", std::process::id()));
        let (a, b) = connected_pair(&dir);
        let ours = Stream::Unix(a);
        ours.tune().unwrap();
        b.shutdown(Shutdown::Write).unwrap();
        // Windows cannot tell the two apart (see `sys::peer_gone`), so end of stream is taken
        // as gone there.
        assert_eq!(ours.peer_gone(), cfg!(windows), "half-closed peers still read");
        drop(b);
        assert!(ours.peer_gone());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// What a client checks before reusing an idle connection on Windows.
    #[cfg(windows)]
    #[test]
    fn a_peer_that_shut_down_or_closed_is_seen_as_closed() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-closed-{}", std::process::id()));
        for close in [false, true] {
            let (a, b) = connected_pair(&dir);
            let ours = Stream::Unix(a);
            assert!(!ours.closed_by_peer(), "a live peer");
            if close {
                drop(b);
            } else {
                b.shutdown(Shutdown::Both).unwrap();
            }
            let seen = crate::sys::probe(ours.fd());
            assert!(ours.closed_by_peer(), "closed: {close}; {seen}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Ways a server may end a connection after its last answer.
    #[derive(Clone, Copy, Debug)]
    enum Ending {
        /// `Stream::shutdown(Both)`: on Windows the shutdown and then a cancel of the socket's I/O.
        ShutdownAndCancel,
        ShutdownBoth,
        /// Just close the socket.
        CloseOnly,
        ShutdownWrite,
        /// `ShutdownBoth`, without the read timeout set and cleared around the first read.
        ShutdownBothNoReadTimeout,
        /// `ShutdownBoth` on a socket without the daemon's tuning (buffer sizes).
        ShutdownBothUntuned,
    }

    /// After a short exchange — a hello and its answer, then one more message and a last
    /// answer (a fatal, say) — the peer, already waiting for that answer, sees end of stream,
    /// whichever way the server ends the connection.
    #[test]
    fn the_peer_sees_end_of_stream_after_the_last_answer() {
        use std::io::{Read as _, Write as _};
        let dir = std::env::temp_dir().join(format!("cu-daemon-eos-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("e.sock");
        let listener = bind_private_socket(&path).unwrap();
        let endings = [
            Ending::ShutdownAndCancel,
            Ending::ShutdownBoth,
            Ending::CloseOnly,
            Ending::ShutdownWrite,
            Ending::ShutdownBothNoReadTimeout,
            Ending::ShutdownBothUntuned,
        ];
        let mut ok = [0u32; 6];
        let mut lost: Vec<Vec<String>> = vec![Vec::new(); endings.len()];
        for round in 0..2400 {
            let which = round % endings.len();
            let ending = endings[which];
            let client = UnixStream::connect(&path).unwrap();
            let server = Stream::Unix(listener.accept().unwrap().0);
            let worker = std::thread::spawn(move || {
                if !matches!(ending, Ending::ShutdownBothUntuned) {
                    server.tune().unwrap();
                }
                server.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                let timed = !matches!(ending, Ending::ShutdownBothNoReadTimeout);
                let mut buf = [0u8; 16];
                if timed {
                    server.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                }
                (&mut &server).read_exact(&mut buf).unwrap();
                if timed {
                    server.set_read_timeout(None).unwrap();
                }
                (&server).write_all(&[1; 48]).unwrap();
                (&mut &server).read_exact(&mut buf).unwrap();
                (&server).write_all(&[2; 96]).unwrap();
                match ending {
                    Ending::ShutdownAndCancel => server.shutdown(Shutdown::Both),
                    Ending::CloseOnly => {}
                    Ending::ShutdownWrite => server.shutdown_without_cancel(Shutdown::Write),
                    _ => server.shutdown_without_cancel(Shutdown::Both),
                }
                drop(server);
            });
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut answer = [0u8; 96];
            (&client).write_all(&[0; 16]).unwrap();
            (&mut &client).read_exact(&mut answer[..48]).unwrap();
            (&client).write_all(&[0; 16]).unwrap();
            (&mut &client).read_exact(&mut answer).unwrap();
            let started = std::time::Instant::now();
            let mut byte = [0u8; 1];
            let outcome = (&mut &client).read(&mut byte);
            let took = started.elapsed();
            worker.join().unwrap();
            if matches!(outcome, Ok(0)) {
                ok[which] += 1;
                continue;
            }
            let _ = client.set_nonblocking(true);
            let after = (&mut &client).read(&mut byte);
            lost[which].push(format!("round {round}: {outcome:?} after {took:?}, then {after:?}"));
        }
        let _ = fs::remove_dir_all(&dir);
        let report: Vec<String> = endings
            .iter()
            .enumerate()
            .map(|(i, e)| {
                format!(
                    "{e:?}: {} ended, {} did not {:?}",
                    ok[i],
                    lost[i].len(),
                    lost[i].iter().take(3).collect::<Vec<_>>()
                )
            })
            .collect();
        assert!(lost.iter().all(Vec::is_empty), "\n{}", report.join("\n"));
    }

    #[test]
    fn randomness_is_random() {
        let (a, b) = (random_u64().unwrap(), random_u64().unwrap());
        assert_ne!(a, b);
    }

    #[test]
    fn secrets_compare_exactly() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"tokem"));
        assert!(!constant_time_eq(b"token", b"toke"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"tokenX", b"token"));
        assert!(!constant_time_eq(b"", b"token"));
        // A presented byte equal to the complement of the expected one must not match a
        // missing byte.
        assert!(!constant_time_eq(&[!b't'], b"t"));
    }
}
