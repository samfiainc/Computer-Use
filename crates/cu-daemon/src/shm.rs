//! Frames out-of-band: a shared-memory ring of frame slots.
//!
//! The daemon owns one shared-memory object (`shm_open` + `mmap` on Unix; a named,
//! pagefile-backed file mapping in the session's `Local\` namespace on Windows, with a DACL
//! that grants only this user) holding a small ring of
//! fixed-capacity slots. To deliver a frame it copies the pixels into the next slot and sends
//! the client a [`ShmRef`] — a few dozen bytes — instead of megabytes through the socket.
//! Clients map the object read-only; a "screenshot" is then a pointer into that mapping.
//!
//! Each slot has a sequence number that works as a seqlock: the writer makes it odd, writes,
//! then makes it even. A reader holding a [`ShmRef`] checks that the slot still shows the
//! referenced sequence number before *and after* using the bytes; if not, the slot has been
//! recycled and the frame must be fetched again.
//!
//! Layout (all integers little-endian; see `PROTOCOL.md`):
//!
//! ```text
//! 0    u64  magic "CUSHM\0\0\x01"
//! 8    u32  layout version (1)
//! 12   u32  slot count
//! 16   u64  slot capacity in bytes
//! 24   u64  offset of slot 0's pixel data
//! 32   u64  distance between consecutive slots' pixel data
//! 40   u64  total frames published
//! 64   slot headers, 64 bytes each:
//!        0  u64 sequence   8  u64 frame_id   16 u64 byte length
//!        24 u32 width      28 u32 height     32 u32 stride      36 u32 pixel format (0 BGRA, 1 RGBA)
//! ...  pixel data, page-aligned
//! ```

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use cu_core::{Frame, PixelFormat};

use crate::proto::ShmRef;

/// Magic number at offset 0 of the shared-memory object.
pub const SHM_MAGIC: u64 = u64::from_le_bytes(*b"CUSHM\0\0\x01");
/// Layout version at offset 8.
pub const SHM_VERSION: u32 = 1;

const HEADER_LEN: usize = 64;
const SLOT_HEADER_LEN: usize = 64;
/// Pixel data is aligned to the largest page size in use on macOS (Apple silicon).
const ALIGN: usize = 16 * 1024;

fn align_up(n: usize) -> usize {
    n.div_ceil(ALIGN) * ALIGN
}

/// A mapped view of the shared-memory object, unmapped on drop.
struct Mapping {
    ptr: *mut u8,
    len: usize,
    /// The section handle (Windows), kept open so the name stays valid for readers.
    #[cfg(windows)]
    section: windows::Win32::Foundation::HANDLE,
}

// SAFETY: the mapping is plain shared memory; all access goes through raw pointers and
// atomics, coordinated by the slot seqlock (and, for writers, the ring mutex).
unsafe impl Send for Mapping {}
// SAFETY: as above.
unsafe impl Sync for Mapping {}

impl Mapping {
    /// The atomic u64 at `offset`.
    fn atomic(&self, offset: usize) -> &AtomicU64 {
        assert!(offset.is_multiple_of(8) && offset + 8 <= self.len);
        // SAFETY: in bounds and 8-aligned (the mapping is page-aligned); AtomicU64 has the
        // layout of u64 and tolerates concurrent access from other processes.
        unsafe { &*self.ptr.add(offset).cast::<AtomicU64>() }
    }

    fn read_u64(&self, offset: usize) -> u64 {
        self.atomic(offset).load(Ordering::Acquire)
    }

    fn read_u32(&self, offset: usize) -> u32 {
        assert!(offset.is_multiple_of(4) && offset + 4 <= self.len);
        // SAFETY: in bounds and aligned; a racy read of plain bytes, validated by the caller
        // through the seqlock where it matters.
        unsafe { self.ptr.add(offset).cast::<u32>().read_volatile() }
    }

    fn write_u32(&self, offset: usize, value: u32) {
        assert!(offset.is_multiple_of(4) && offset + 4 <= self.len);
        // SAFETY: in bounds and aligned; only called on a writable mapping by the ring owner.
        unsafe { self.ptr.add(offset).cast::<u32>().write_volatile(value) }
    }
}

pub use os::unlink;

#[cfg(unix)]
mod os {
    use std::ffi::CString;
    use std::io;

    use super::Mapping;

    fn map(fd: libc::c_int, len: usize, writable: bool) -> io::Result<Mapping> {
        let prot = if writable { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
        // SAFETY: mapping a file descriptor we own at a kernel-chosen address; the result is
        // checked against MAP_FAILED before use.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0) };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Mapping { ptr: ptr.cast(), len })
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: `ptr`/`len` describe a mapping created by `mmap` and not yet unmapped.
            unsafe { libc::munmap(self.ptr.cast(), self.len) };
        }
    }

    fn close(fd: libc::c_int) {
        // SAFETY: closing a descriptor this module opened.
        unsafe { libc::close(fd) };
    }

    /// Remove a shared-memory object by name. Missing objects are not an error.
    pub fn unlink(name: &str) {
        if let Ok(c) = CString::new(name) {
            // SAFETY: `c` is a valid NUL-terminated string.
            unsafe { libc::shm_unlink(c.as_ptr()) };
        }
    }

    /// A fresh object name: names are limited to 31 bytes on macOS.
    pub(super) fn ring_name(random: u64) -> String {
        format!("/cu-{}-{random:016x}", std::process::id())
    }

    /// Fail unless `fd` belongs to this user and grants nothing to group or others.
    fn check_private(fd: libc::c_int) -> io::Result<libc::stat> {
        // SAFETY: `stat` is plain data, fully written by a successful fstat.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is open and `stat` is a valid out-pointer.
        if unsafe { libc::fstat(fd, &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if stat.st_uid != crate::net::euid() || u32::from(stat.st_mode) & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared-memory object is not a private object owned by this user",
            ));
        }
        Ok(stat)
    }

    /// Create the object `name` (which must not exist) with `len` bytes and map it writable.
    /// `Ok(None)` when the name is taken.
    pub(super) fn create(name: &str, len: usize) -> io::Result<Option<Mapping>> {
        let c_name = CString::new(name).expect("no NUL in name");
        // SAFETY: valid C string; flags and mode are plain integers. O_EXCL makes sure the
        // object is ours and new, and mode 0600 keeps other users out.
        let fd = unsafe {
            libc::shm_open(
                c_name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::AlreadyExists { Ok(None) } else { Err(e) };
        }
        // Belt and braces: the object must be ours and private whatever the umask did.
        if let Err(e) = check_private(fd) {
            close(fd);
            unlink(name);
            return Err(e);
        }
        // SAFETY: `fd` is the descriptor just opened.
        if unsafe { libc::ftruncate(fd, len as libc::off_t) } != 0 {
            let e = io::Error::last_os_error();
            close(fd);
            unlink(name);
            return Err(e);
        }
        let mapped = map(fd, len, true);
        close(fd);
        mapped.inspect_err(|_| unlink(name)).map(Some)
    }

    /// Map the existing object `name` read-only. Only an object that belongs to this user and
    /// that nobody else can open is mapped: a ring another user could write would let them
    /// feed us pixels.
    pub(super) fn open(name: &str) -> io::Result<Mapping> {
        let c_name = CString::new(name).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, format!("shm {name}: name contains NUL"))
        })?;
        // SAFETY: valid C string; read-only open of an existing object.
        let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0 as libc::c_uint) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stat = match check_private(fd) {
            Ok(stat) => stat,
            Err(e) => {
                close(fd);
                return Err(io::Error::new(e.kind(), format!("shm {name}: {e}")));
            }
        };
        let mapped = map(fd, stat.st_size as usize, false);
        close(fd);
        mapped
    }

    /// Make `len` bytes at `offset` writable. POSIX shared memory is committed on touch.
    pub(super) fn commit(_map: &Mapping, _offset: usize, _len: usize) -> bool {
        true
    }
}

#[cfg(windows)]
mod os {
    use std::io;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualAlloc, VirtualQuery,
        FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT,
        PAGE_READWRITE, SEC_RESERVE,
    };

    use super::Mapping;

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: `ptr` is the base of a view mapped by MapViewOfFile and not yet
            // unmapped; the section handle (if any) is ours and closed exactly once.
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr.cast() });
                if !self.section.is_invalid() {
                    let _ = CloseHandle(self.section);
                }
            }
        }
    }

    /// Nothing to do: a section disappears with its last handle and view.
    pub fn unlink(_name: &str) {}

    /// A fresh object name in this logon session's namespace.
    pub(super) fn ring_name(random: u64) -> String {
        format!("Local\\cu-{}-{random:016x}", std::process::id())
    }

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(Some(0)).collect()
    }

    /// Create the section `name` (which must not exist) with `len` bytes of reserved (not
    /// yet committed) pagefile-backed memory, readable and writable only by this user, and
    /// map it writable. `Ok(None)` when the name is taken.
    pub(super) fn create(name: &str, len: usize) -> io::Result<Option<Mapping>> {
        let attributes = crate::sys::PrivateSecurity::new()?;
        let wname = wide(name);
        let size = len as u64;
        // SAFETY: the name is NUL-terminated and the security attributes live across the call.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(attributes.as_ptr()),
                PAGE_READWRITE | SEC_RESERVE,
                (size >> 32) as u32,
                size as u32,
                PCWSTR(wname.as_ptr()),
            )
        }
        .map_err(io::Error::from)?;
        // SAFETY: no preconditions; the wrapper above leaves the last error of the call.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // Someone else's object: never use it.
            // SAFETY: closing the handle just returned.
            let _ = unsafe { CloseHandle(section) };
            return Ok(None);
        }
        // SAFETY: mapping the section just created, whole.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, len) };
        if view.Value.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: closing the handle just returned.
            let _ = unsafe { CloseHandle(section) };
            return Err(e);
        }
        Ok(Some(Mapping { ptr: view.Value.cast(), len, section }))
    }

    /// Map the existing section `name` read-only. The name came from the daemon, which the
    /// client has already verified runs as this user, and the daemon refuses names that
    /// already existed, so the section is the daemon's.
    pub(super) fn open(name: &str) -> io::Result<Mapping> {
        let wname = wide(name);
        // SAFETY: the name is NUL-terminated.
        let section = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wname.as_ptr())) }
            .map_err(io::Error::from)?;
        // SAFETY: mapping a section we just opened, whole.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_READ, 0, 0, 0) };
        // A view keeps the section alive; the handle is not needed any more.
        // SAFETY: closing the handle just returned, once.
        let _ = unsafe { CloseHandle(section) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut map = Mapping { ptr: view.Value.cast(), len: 0, section: Default::default() };
        map.len = view_len(map.ptr)?;
        Ok(map)
    }

    /// The size of the view based at `base`. `VirtualQuery` describes one run of pages with
    /// the same state, and a reserved section's view is a committed header followed by
    /// reserved (and later committed) slots, so the runs that share the view's allocation
    /// base are added up.
    fn view_len(base: *const u8) -> io::Result<usize> {
        let mut len = 0usize;
        loop {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: `info` is a valid out-buffer of the size given; querying an address
            // has no other preconditions.
            let got = unsafe {
                VirtualQuery(
                    Some(base.wrapping_add(len).cast()),
                    &mut info,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if got == 0 {
                if len == 0 {
                    return Err(io::Error::last_os_error());
                }
                return Ok(len);
            }
            if info.AllocationBase.cast_const() != base.cast() || info.RegionSize == 0 {
                return Ok(len);
            }
            len += info.RegionSize;
        }
    }

    /// Commit `len` bytes at `offset` of a writable view (sections are created reserved so
    /// that a generous capacity costs address space, not commit charge).
    pub(super) fn commit(map: &Mapping, offset: usize, len: usize) -> bool {
        // SAFETY: the range lies inside the view (callers pass slot regions); committing
        // already-committed pages is a no-op.
        !unsafe {
            VirtualAlloc(Some(map.ptr.add(offset).cast_const().cast()), len, MEM_COMMIT, PAGE_READWRITE)
        }
        .is_null()
    }
}
/// What identifies a frame already sitting in a slot.
#[derive(Clone, Copy, PartialEq)]
struct SlotKey {
    data: usize,
    len: usize,
    sequence: u64,
    captured_at: SystemTime,
}

#[derive(Clone, Copy)]
struct Occupant {
    key: SlotKey,
    frame_id: u64,
    seq: u64,
}

struct RingState {
    next: usize,
    occupants: Vec<Option<Occupant>>,
}

/// The result of [`ShmRing::publish`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub shm: ShmRef,
    /// The id the frame carries in the ring (the id it was first published under).
    pub frame_id: u64,
    /// True when the frame was already in a slot and nothing was copied.
    pub reused: bool,
}

/// The daemon side: owns the shared-memory object and writes frames into it.
pub struct ShmRing {
    map: Mapping,
    name: String,
    slots: usize,
    capacity: usize,
    data_offset: usize,
    stride: usize,
    state: Mutex<RingState>,
}

impl std::fmt::Debug for ShmRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmRing")
            .field("name", &self.name)
            .field("slots", &self.slots)
            .field("capacity", &self.capacity)
            .finish()
    }
}

impl ShmRing {
    /// Create a ring of `slots` slots of `slot_capacity` bytes each under a fresh name. Pages
    /// are only committed once a frame touches them, so a generous capacity costs address
    /// space, not memory.
    pub fn create(slots: usize, slot_capacity: usize) -> io::Result<ShmRing> {
        if slots == 0 || slot_capacity == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "shm ring needs slots and capacity"));
        }
        let data_offset = align_up(HEADER_LEN + SLOT_HEADER_LEN * slots);
        let stride = align_up(slot_capacity);
        let total = stride
            .checked_mul(slots)
            .and_then(|n| n.checked_add(data_offset))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "shm ring too large"))?;

        // 64 random bits from the kernel make the name unguessable, so nobody can pre-create
        // it to make the daemon fail or to read frames; creation fails if the name exists.
        for _ in 0..8 {
            let name = os::ring_name(crate::net::random_u64()?);
            let Some(map) = os::create(&name, total)? else { continue };
            // The ring header and the slot headers.
            if !os::commit(&map, 0, data_offset) {
                return Err(io::Error::last_os_error());
            }
            map.write_u32(8, SHM_VERSION);
            map.write_u32(12, slots as u32);
            map.atomic(16).store(slot_capacity as u64, Ordering::Release);
            map.atomic(24).store(data_offset as u64, Ordering::Release);
            map.atomic(32).store(stride as u64, Ordering::Release);
            map.atomic(40).store(0, Ordering::Release);
            // The magic goes in last: a reader that sees it sees a complete header.
            map.atomic(0).store(SHM_MAGIC, Ordering::Release);
            return Ok(ShmRing {
                map,
                name,
                slots,
                capacity: slot_capacity,
                data_offset,
                stride,
                state: Mutex::new(RingState { next: 0, occupants: vec![None; slots] }),
            });
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    }

    /// The object's name, as passed to `shm_open` (Unix) or `OpenFileMappingW` (Windows).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Largest frame, in bytes, a slot can hold.
    pub fn slot_capacity(&self) -> usize {
        self.capacity
    }

    pub fn slot_count(&self) -> usize {
        self.slots
    }

    fn slot_header(&self, slot: usize) -> usize {
        HEADER_LEN + SLOT_HEADER_LEN * slot
    }

    fn shm_ref(&self, slot: usize, seq: u64, len: usize) -> ShmRef {
        ShmRef {
            name: self.name.clone(),
            slot: slot as u32,
            seq,
            offset: (self.data_offset + self.stride * slot) as u64,
            len: len as u64,
        }
    }

    /// Put `frame` in the ring and return where it is, or `None` if it does not fit a slot.
    /// A frame that is already in a slot (same buffer, sequence number and capture time) is
    /// not copied again. `frame_id` is the id to record if a new slot is written.
    pub fn publish(&self, frame: &Frame, frame_id: u64) -> Option<Published> {
        let len = frame.data.len();
        if len > self.capacity {
            return None;
        }
        let key = SlotKey {
            data: frame.data.as_ptr() as usize,
            len,
            sequence: frame.sequence,
            captured_at: frame.captured_at,
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((slot, hit)) =
            state.occupants.iter().enumerate().find_map(|(i, o)| o.filter(|o| o.key == key).map(|o| (i, o)))
        {
            return Some(Published {
                shm: self.shm_ref(slot, hit.seq, len),
                frame_id: hit.frame_id,
                reused: true,
            });
        }

        let slot = state.next;
        if !os::commit(&self.map, self.data_offset + self.stride * slot, len) {
            return None;
        }
        state.next = (slot + 1) % self.slots;
        let header = self.slot_header(slot);
        let seq_cell = self.map.atomic(header);
        let seq = seq_cell.load(Ordering::Relaxed);
        seq_cell.store(seq + 1, Ordering::SeqCst); // odd: being written
        self.map.atomic(header + 8).store(frame_id, Ordering::Relaxed);
        self.map.atomic(header + 16).store(len as u64, Ordering::Relaxed);
        self.map.write_u32(header + 24, frame.width);
        self.map.write_u32(header + 28, frame.height);
        self.map.write_u32(header + 32, frame.stride as u32);
        self.map.write_u32(
            header + 36,
            match frame.format {
                PixelFormat::Bgra8 => 0,
                PixelFormat::Rgba8 => 1,
            },
        );
        // SAFETY: the slot's data region is `capacity >= len` bytes inside the mapping, and
        // the ring mutex makes this the only writer; the source is a live slice.
        unsafe {
            std::ptr::copy_nonoverlapping(
                frame.data.as_ptr(),
                self.map.ptr.add(self.data_offset + self.stride * slot),
                len,
            );
        }
        let seq = seq + 2;
        seq_cell.store(seq, Ordering::SeqCst); // even: stable
        self.map.atomic(40).fetch_add(1, Ordering::Relaxed);
        state.occupants[slot] = Some(Occupant { key, frame_id, seq });
        Some(Published { shm: self.shm_ref(slot, seq, len), frame_id, reused: false })
    }
}

impl Drop for ShmRing {
    fn drop(&mut self) {
        unlink(&self.name);
    }
}

/// The client side: a read-only mapping of a daemon's ring.
pub struct ShmReader {
    map: Mapping,
    slots: usize,
    capacity: usize,
    data_offset: usize,
    stride: usize,
}

impl std::fmt::Debug for ShmReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmReader").field("slots", &self.slots).field("capacity", &self.capacity).finish()
    }
}

impl ShmReader {
    /// Map the shared-memory object `name` read-only and validate its header.
    pub fn open(name: &str) -> io::Result<ShmReader> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("shm {name}: {what}"));
        let map = os::open(name)?;
        let len = map.len;
        if len < HEADER_LEN + SLOT_HEADER_LEN {
            return Err(bad("too small"));
        }
        if map.read_u64(0) != SHM_MAGIC {
            return Err(bad("bad magic"));
        }
        if map.read_u32(8) != SHM_VERSION {
            return Err(bad("unsupported layout version"));
        }
        let slots = map.read_u32(12) as usize;
        let capacity = map.read_u64(16) as usize;
        let data_offset = map.read_u64(24) as usize;
        let stride = map.read_u64(32) as usize;
        let end = slots
            .checked_sub(1)
            .and_then(|last| stride.checked_mul(last))
            .and_then(|n| n.checked_add(data_offset))
            .and_then(|n| n.checked_add(capacity));
        let headers_end = HEADER_LEN + SLOT_HEADER_LEN.saturating_mul(slots);
        if capacity > stride || headers_end > data_offset || !end.is_some_and(|end| end <= len) {
            return Err(bad("inconsistent header"));
        }
        Ok(ShmReader { map, slots, capacity, data_offset, stride })
    }

    /// The pixel region `r` points at, if `r` is consistent with this ring's geometry.
    fn region(&self, r: &ShmRef) -> Option<(*const u8, usize, &AtomicU64)> {
        let slot = r.slot as usize;
        let len = usize::try_from(r.len).ok()?;
        if slot >= self.slots || len > self.capacity {
            return None;
        }
        let offset = self.data_offset + self.stride * slot;
        if r.offset != offset as u64 {
            return None;
        }
        // SAFETY: `offset + len` lies inside the mapping (validated in `open`).
        let ptr = unsafe { self.map.ptr.add(offset).cast_const() };
        Some((ptr, len, self.map.atomic(HEADER_LEN + SLOT_HEADER_LEN * slot)))
    }

    /// True while the slot still holds the frame `r` refers to.
    pub fn is_current(&self, r: &ShmRef) -> bool {
        self.region(r).is_some_and(|(_, _, seq)| seq.load(Ordering::SeqCst) == r.seq)
    }

    /// Copy the frame into `dst` (which must be exactly `r.len` bytes). Returns false, with
    /// `dst` in an unspecified state, if the slot was recycled before or during the copy.
    pub fn copy_to(&self, r: &ShmRef, dst: &mut [u8]) -> bool {
        let Some((ptr, len, seq)) = self.region(r) else { return false };
        if dst.len() != len || seq.load(Ordering::SeqCst) != r.seq {
            return false;
        }
        // SAFETY: source is `len` readable bytes inside the mapping, destination is a
        // distinct slice of the same length. The copy may race with the daemon recycling the
        // slot; the sequence check below detects that and the caller discards the bytes.
        unsafe { std::ptr::copy_nonoverlapping(ptr, dst.as_mut_ptr(), len) };
        seq.load(Ordering::SeqCst) == r.seq
    }

    /// Run `f` directly on the shared pixels, without copying. Returns `None` if the slot was
    /// recycled before or while `f` ran — in which case whatever `f` computed came from torn
    /// data and has been discarded.
    pub fn with_bytes<R>(&self, r: &ShmRef, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let (ptr, len, seq) = self.region(r)?;
        if seq.load(Ordering::SeqCst) != r.seq {
            return None;
        }
        // SAFETY: `len` readable bytes inside a mapping that outlives the borrow. The daemon
        // may overwrite them concurrently (the usual seqlock caveat); `f` only sees plain
        // bytes and its result is thrown away when the sequence check fails.
        let out = f(unsafe { std::slice::from_raw_parts(ptr, len) });
        (seq.load(Ordering::SeqCst) == r.seq).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::Rect;

    fn pattern(w: u32, h: u32, sequence: u64) -> Frame {
        let mut f = MockComputer::test_pattern(w, h, Rect::new(0.0, 0.0, w as f64, h as f64));
        f.sequence = sequence;
        f
    }

    #[test]
    fn publish_and_read_back() {
        let ring = ShmRing::create(3, 64 * 1024).unwrap();
        #[cfg(unix)]
        assert!(ring.name().len() <= 31, "{}", ring.name());
        let other = ShmRing::create(1, 4096).unwrap();
        let suffix = |n: &str| n.rsplit('-').next().unwrap().to_string();
        assert_ne!(suffix(ring.name()), suffix(other.name()), "names are random");
        assert_eq!(suffix(ring.name()).len(), 16);
        let reader = ShmReader::open(ring.name()).unwrap();
        let frame = pattern(100, 50, 1);
        let p = ring.publish(&frame, 11).unwrap();
        assert!(!p.reused);
        assert_eq!((p.frame_id, p.shm.len), (11, 20_000));
        let mut copy = vec![0u8; 20_000];
        assert!(reader.copy_to(&p.shm, &mut copy));
        assert_eq!(&copy[..], &frame.data[..]);
        let sum = reader.with_bytes(&p.shm, |b| b.iter().map(|&x| x as u64).sum::<u64>()).unwrap();
        assert_eq!(sum, frame.data.iter().map(|&x| x as u64).sum::<u64>());
    }

    #[test]
    fn identical_frame_is_not_copied_twice() {
        let ring = ShmRing::create(2, 64 * 1024).unwrap();
        let frame = pattern(10, 10, 5);
        let first = ring.publish(&frame, 1).unwrap();
        let again = ring.publish(&frame.clone(), 2).unwrap();
        assert!(again.reused);
        assert_eq!((again.frame_id, &again.shm), (1, &first.shm));
        // Same buffer but a new sequence number is a new frame.
        let mut newer = frame.clone();
        newer.sequence = 6;
        assert!(!ring.publish(&newer, 3).unwrap().reused);
    }

    #[test]
    fn recycled_slot_is_detected() {
        let ring = ShmRing::create(2, 64 * 1024).unwrap();
        let reader = ShmReader::open(ring.name()).unwrap();
        let first = ring.publish(&pattern(10, 10, 1), 1).unwrap();
        assert!(reader.is_current(&first.shm));
        ring.publish(&pattern(10, 10, 2), 2).unwrap();
        assert!(reader.is_current(&first.shm), "one more frame fits the second slot");
        ring.publish(&pattern(10, 10, 3), 3).unwrap();
        assert!(!reader.is_current(&first.shm));
        assert!(!reader.copy_to(&first.shm, &mut [0u8; 400]));
        assert!(reader.with_bytes(&first.shm, |_| ()).is_none());
    }

    #[test]
    fn oversized_frames_and_bogus_refs_are_refused() {
        let ring = ShmRing::create(1, 1000).unwrap();
        let reader = ShmReader::open(ring.name()).unwrap();
        assert!(ring.publish(&pattern(100, 100, 1), 1).is_none());
        let good = ring.publish(&pattern(10, 10, 1), 1).unwrap().shm;
        let mut buf = vec![0u8; 400];
        assert!(reader.copy_to(&good, &mut buf));
        for bad in [
            ShmRef { slot: 1, ..good.clone() },
            ShmRef { len: 1 << 40, ..good.clone() },
            ShmRef { offset: good.offset + 8, ..good.clone() },
            ShmRef { seq: good.seq + 2, ..good.clone() },
        ] {
            assert!(!reader.copy_to(&bad, &mut buf), "{bad:?}");
            assert!(reader.with_bytes(&bad, |_| ()).is_none());
        }
        assert!(!reader.copy_to(&good, &mut [0u8; 399]), "wrong destination length");
    }

    #[test]
    fn object_is_unlinked_on_drop() {
        let ring = ShmRing::create(1, 4096).unwrap();
        let name = ring.name().to_string();
        let reader = ShmReader::open(&name).unwrap();
        let p = ring.publish(&pattern(4, 4, 1), 1).unwrap();
        drop(ring);
        // A Windows section (and its name) lives as long as any view of it, so only POSIX
        // objects disappear by name while a reader still maps them.
        #[cfg(unix)]
        assert!(ShmReader::open(&name).is_err(), "name is gone");
        // An existing mapping stays valid after the unlink.
        assert!(reader.is_current(&p.shm));
        // ...and once the last view goes, so does the Windows section.
        #[cfg(windows)]
        {
            drop(reader);
            assert!(ShmReader::open(&name).is_err(), "section is gone with its last view");
        }
        assert!(ShmReader::open("/cu-no-such-object").is_err());
    }

    #[test]
    fn concurrent_reader_never_accepts_a_torn_frame() {
        let ring = std::sync::Arc::new(ShmRing::create(2, 256 * 1024).unwrap());
        let reader = ShmReader::open(ring.name()).unwrap();
        // Every frame is one repeated byte, so a torn read shows up as mixed bytes.
        let frames: Vec<Frame> = (0..8u8)
            .map(|v| {
                let mut f = Frame::new(
                    256,
                    200,
                    1024,
                    PixelFormat::Bgra8,
                    Rect::new(0.0, 0.0, 256.0, 200.0),
                    vec![v; 256 * 200 * 4],
                );
                f.sequence = v as u64 + 1;
                f
            })
            .collect();
        let (tx, rx) = std::sync::mpsc::channel::<ShmRef>();
        let writer = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                for i in 0..4000u64 {
                    let mut f = frames[(i % 8) as usize].clone();
                    f.sequence = i + 1;
                    let p = ring.publish(&f, i).unwrap();
                    if tx.send(p.shm).is_err() {
                        break;
                    }
                }
            })
        };
        let mut buf = vec![0u8; 256 * 200 * 4];
        let (mut good, mut stale) = (0, 0);
        for r in rx {
            if reader.copy_to(&r, &mut buf) {
                assert!(buf.iter().all(|&b| b == buf[0]), "torn frame accepted");
                good += 1;
            } else {
                stale += 1;
            }
        }
        writer.join().unwrap();
        assert!(good + stale == 4000 && good > 0, "good {good} stale {stale}");
    }
}
