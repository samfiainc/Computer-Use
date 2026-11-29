//! Socket plumbing shared by the server and the client: one stream type over Unix and TCP
//! sockets, peer credentials, buffer tuning, the default socket path and the instance lock.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Environment variable that overrides the default socket path for both daemon and clients.
pub const SOCKET_ENV: &str = "CU_DAEMON_SOCKET";

/// Longest socket path the OS accepts (`sun_path` is 104 bytes on macOS, 108 on Linux,
/// including the terminating NUL).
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

/// Create the socket's parent directory (mode 0700) if it is missing, and refuse to use one
/// that belongs to someone else or that other users can write to.
pub(crate) fn prepare_socket_dir(socket: &Path) -> io::Result<()> {
    if socket.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket path is longer than {MAX_SOCKET_PATH} bytes: {}", socket.display()),
        ));
    }
    let Some(dir) = socket.parent().filter(|d| !d.as_os_str().is_empty()) else { return Ok(()) };
    if !dir.exists() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let meta = fs::metadata(dir)?;
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    // A sticky directory such as /tmp is fine: others cannot replace our socket there.
    let others_can_write = meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0;
    if !meta.is_dir() || (meta.uid() != uid && meta.uid() != 0) || others_can_write {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private directory owned by this user", dir.display()),
        ));
    }
    Ok(())
}

/// An exclusive advisory lock that makes the daemon single-instance per socket path. Held for
/// as long as the value lives; the kernel releases it if the process dies.
#[derive(Debug)]
pub(crate) struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Lock `<socket>.lock`. Fails with `AddrInUse` (naming the holder's pid) if another
    /// daemon has it.
    pub(crate) fn acquire(socket: &Path) -> io::Result<InstanceLock> {
        let path = sibling(socket, "lock");
        let mut file =
            OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path)?;
        // SAFETY: flock on a descriptor we own.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::WouldBlock {
                let mut holder = String::new();
                let _ = file.read_to_string(&mut holder);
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

    pub(crate) fn fd(&self) -> RawFd {
        match self {
            Stream::Unix(s) => s.as_raw_fd(),
            Stream::Tcp(s) => s.as_raw_fd(),
        }
    }

    pub(crate) fn shutdown(&self, how: Shutdown) {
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

    /// Settings every connection wants: blocking mode (accepted sockets inherit the
    /// listener's non-blocking flag on BSD), no SIGPIPE, no Nagle delay, and socket buffers
    /// large enough that an inline frame does not take thousands of 8 KiB hand-offs.
    pub(crate) fn tune(&self) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_nonblocking(false)?,
            Stream::Tcp(s) => {
                s.set_nonblocking(false)?;
                s.set_nodelay(true)?;
            }
        }
        let fd = self.fd();
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        set_opt(fd, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1);
        // Best effort: the kernel clamps or refuses sizes above its limit.
        for size in [SOCKET_BUFFER, SOCKET_BUFFER / 4] {
            if set_opt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF, size)
                && set_opt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF, size)
            {
                break;
            }
        }
        Ok(())
    }

    /// The effective uid of the process at the other end of a Unix socket.
    pub(crate) fn peer_uid(&self) -> io::Result<u32> {
        let Stream::Unix(s) = self else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "peer credentials need a Unix socket"));
        };
        peer_uid(s.as_raw_fd())
    }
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

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Compare two secrets without leaking where they differ through timing.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_uid_of_a_socketpair_is_ours() {
        let (a, _b) = UnixStream::pair().unwrap();
        let stream = Stream::Unix(a);
        stream.tune().unwrap();
        // SAFETY: geteuid has no preconditions.
        assert_eq!(stream.peer_uid().unwrap(), unsafe { libc::geteuid() });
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
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("cu-daemon-dir-{}", std::process::id()));
        let socket = root.join("nested").join("d.sock");
        prepare_socket_dir(&socket).unwrap();
        assert_eq!(fs::metadata(socket.parent().unwrap()).unwrap().mode() & 0o777, 0o700);
        let long = root.join("x".repeat(120)).join("d.sock");
        assert_eq!(prepare_socket_dir(&long).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn secrets_compare_exactly() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"tokem"));
        assert!(!constant_time_eq(b"token", b"toke"));
        assert!(constant_time_eq(b"", b""));
    }
}
