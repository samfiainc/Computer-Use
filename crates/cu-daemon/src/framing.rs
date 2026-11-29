//! Message framing: a fixed 12-byte header, an encoded payload, and an optional raw blob.
//!
//! ```text
//! byte 0      magic 0xC5
//! byte 1      payload encoding (1 = JSON, 2 = binary)
//! bytes 2-3   reserved, zero
//! bytes 4-7   payload length, u32 little-endian
//! bytes 8-11  blob length, u32 little-endian
//! ...         payload, then blob
//! ```
//!
//! The blob carries pixel data that would be wasteful to push through an encoder: an inline
//! frame is written straight from the capture buffer and read straight into its destination.

use std::io::{self, Read, Write};
use std::sync::Arc;

use crate::codec::Encoding;

/// First byte of every frame.
pub const MAGIC: u8 = 0xC5;
/// Size of the frame header in bytes.
pub const HEADER_LEN: usize = 12;

/// Size limits applied to incoming frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_payload: u32,
    pub max_blob: u32,
}

impl Limits {
    /// What a server accepts before the handshake completes.
    pub const HANDSHAKE: Limits = Limits { max_payload: 64 * 1024, max_blob: 0 };
    /// Default post-handshake limits: 16 MiB of payload, 256 MiB of blob.
    pub const DEFAULT: Limits = Limits { max_payload: 16 << 20, max_blob: 256 << 20 };
}

/// Why a frame could not be read.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    /// The bytes are not a valid frame (bad magic, unknown encoding, over a limit). The stream
    /// cannot be resynchronised after this.
    Protocol(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "{e}"),
            FrameError::Protocol(m) => write!(f, "protocol error: {m}"),
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        FrameError::Io(e)
    }
}

/// A parsed frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub encoding: Encoding,
    pub payload_len: u32,
    pub blob_len: u32,
}

impl Header {
    pub fn parse(bytes: &[u8; HEADER_LEN], limits: &Limits) -> Result<Header, FrameError> {
        if bytes[0] != MAGIC {
            return Err(FrameError::Protocol(format!("bad magic byte 0x{:02x}", bytes[0])));
        }
        let encoding = Encoding::from_u8(bytes[1])
            .ok_or_else(|| FrameError::Protocol(format!("unknown encoding {}", bytes[1])))?;
        let payload_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let blob_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if payload_len > limits.max_payload {
            return Err(FrameError::Protocol(format!(
                "payload of {payload_len} bytes exceeds the {} byte limit",
                limits.max_payload
            )));
        }
        if blob_len > limits.max_blob {
            return Err(FrameError::Protocol(format!(
                "blob of {blob_len} bytes exceeds the {} byte limit",
                limits.max_blob
            )));
        }
        Ok(Header { encoding, payload_len, blob_len })
    }

    fn total(&self) -> usize {
        HEADER_LEN + self.payload_len as usize + self.blob_len as usize
    }
}

/// Reserve room for a header at the end of `out`; returns where the frame starts. Append the
/// payload, then call [`finish_frame`].
pub fn begin_frame(out: &mut Vec<u8>) -> usize {
    let start = out.len();
    out.extend_from_slice(&[0u8; HEADER_LEN]);
    start
}

/// Fill in the header of the frame started at `start`. The blob itself is written separately,
/// directly after the bytes in `out`.
pub fn finish_frame(out: &mut [u8], start: usize, encoding: Encoding, blob_len: usize) {
    let payload_len = (out.len() - start - HEADER_LEN) as u32;
    let header = &mut out[start..start + HEADER_LEN];
    header[0] = MAGIC;
    header[1] = encoding as u8;
    header[2] = 0;
    header[3] = 0;
    header[4..8].copy_from_slice(&payload_len.to_le_bytes());
    header[8..12].copy_from_slice(&(blob_len as u32).to_le_bytes());
}

/// Write a complete frame with an already-encoded payload. Convenience for tests and simple
/// clients; hot paths build frames in a reused buffer with [`begin_frame`].
pub fn write_frame<W: Write>(
    w: &mut W,
    encoding: Encoding,
    payload: &[u8],
    blob: Option<&[u8]>,
) -> io::Result<()> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    let start = begin_frame(&mut out);
    out.extend_from_slice(payload);
    finish_frame(&mut out, start, encoding, blob.map_or(0, <[u8]>::len));
    w.write_all(&out)?;
    if let Some(blob) = blob {
        w.write_all(blob)?;
    }
    Ok(())
}

/// One frame as returned by [`FrameReader::read_frame`]. The payload borrows the reader's
/// buffer; the blob, if any, is owned.
#[derive(Debug)]
pub struct RawFrame<'a> {
    pub encoding: Encoding,
    pub payload: &'a [u8],
    pub blob: Option<Arc<[u8]>>,
}

/// A buffered frame reader. One read syscall usually yields a whole message (or several, when
/// the peer pipelines); blobs are read directly into their own allocation.
#[derive(Debug)]
pub struct FrameReader {
    buf: Vec<u8>,
    start: usize,
    end: usize,
    /// Everything before this offset has been inspected by [`FrameReader::scan`].
    scanned: usize,
    /// Grow blob buffers as bytes arrive instead of allocating the announced size up front.
    lazy_blobs: bool,
    /// [`scan`](Self::scan) saw the peer's end of stream.
    eof: bool,
}

impl Default for FrameReader {
    fn default() -> Self {
        Self::new()
    }
}

const INITIAL_BUFFER: usize = 16 * 1024;
/// A read buffer larger than this is released once it has been drained.
const SHRINK_ABOVE: usize = 1 << 20;

/// How far [`FrameReader::scan`] lets the look-ahead buffer grow.
#[cfg(unix)]
const MAX_LOOKAHEAD: usize = 1 << 20;

impl FrameReader {
    pub fn new() -> Self {
        FrameReader {
            buf: vec![0; INITIAL_BUFFER],
            start: 0,
            end: 0,
            scanned: 0,
            lazy_blobs: false,
            eof: false,
        }
    }

    /// A reader for an untrusted peer: a blob's memory is committed as its bytes arrive, so a
    /// header that announces 256 MiB and then stalls costs nothing. The price is one extra copy
    /// of each blob, which the server only pays for client uploads (OCR of client frames).
    pub fn for_untrusted_peer() -> Self {
        FrameReader { lazy_blobs: true, ..Self::new() }
    }

    /// Give back a buffer that one large message grew, once it is empty again.
    fn shrink_if_idle(&mut self) {
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
            self.scanned = 0;
            if self.buf.len() > SHRINK_ABOVE {
                self.buf = vec![0; INITIAL_BUFFER];
            }
        }
    }

    fn buffered(&self) -> usize {
        self.end - self.start
    }

    fn compact(&mut self) {
        if self.start > 0 {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.scanned = self.scanned.saturating_sub(self.start);
            self.start = 0;
        }
    }

    /// Make at least `n` bytes available from `start`, reading as needed. `Ok(false)` means the
    /// peer closed the stream before sending any of them.
    fn fill<R: Read>(&mut self, r: &mut R, n: usize) -> io::Result<bool> {
        if self.buffered() >= n {
            return Ok(true);
        }
        if self.start + n > self.buf.len() {
            self.compact();
            if n > self.buf.len() {
                self.buf.resize(n.next_power_of_two(), 0);
            }
        }
        while self.buffered() < n {
            match r.read(&mut self.buf[self.end..]) {
                Ok(0) if self.buffered() == 0 => return Ok(false),
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => self.end += read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn header_at(&self, at: usize, limits: &Limits) -> Result<Header, FrameError> {
        let mut bytes = [0u8; HEADER_LEN];
        bytes.copy_from_slice(&self.buf[at..at + HEADER_LEN]);
        Header::parse(&bytes, limits)
    }

    /// Read the next frame, blocking until it is complete. `Ok(None)` is a clean end of stream
    /// on a frame boundary.
    pub fn read_frame<R: Read>(
        &mut self,
        r: &mut R,
        limits: &Limits,
    ) -> Result<Option<RawFrame<'_>>, FrameError> {
        self.shrink_if_idle();
        if !self.fill(r, HEADER_LEN)? {
            return Ok(None);
        }
        let header = self.header_at(self.start, limits)?;
        let payload_len = header.payload_len as usize;
        let blob_len = header.blob_len as usize;
        if !self.fill(r, HEADER_LEN + payload_len)? {
            return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        let payload_start = self.start + HEADER_LEN;
        self.start = payload_start + payload_len;
        let blob = if blob_len > 0 && self.lazy_blobs {
            let have = self.buffered().min(blob_len);
            let mut blob = Vec::with_capacity(have.max(64 * 1024).min(blob_len));
            blob.extend_from_slice(&self.buf[self.start..self.start + have]);
            self.start += have;
            while blob.len() < blob_len {
                // Grow geometrically, but never past what has actually been received plus
                // one step.
                let want = (blob_len - blob.len()).min(blob.capacity().max(64 * 1024));
                let old = blob.len();
                blob.resize(old + want, 0);
                match r.read(&mut blob[old..]) {
                    Ok(0) => return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into())),
                    Ok(n) => blob.truncate(old + n),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => blob.truncate(old),
                    Err(e) => return Err(FrameError::Io(e)),
                }
            }
            Some(Arc::from(blob))
        } else if blob_len > 0 {
            // Zero-filled so the bytes are initialised before `read` sees them; the kernel
            // would have to touch the pages anyway.
            let mut blob: Arc<[u8]> = std::iter::repeat(0u8).take(blob_len).collect();
            let dst = Arc::get_mut(&mut blob).expect("freshly allocated");
            let have = self.buffered().min(blob_len);
            dst[..have].copy_from_slice(&self.buf[self.start..self.start + have]);
            self.start += have;
            r.read_exact(&mut dst[have..])?;
            Some(blob)
        } else {
            None
        };
        self.scanned = self.scanned.max(self.start);
        Ok(Some(RawFrame {
            encoding: header.encoding,
            payload: &self.buf[payload_start..payload_start + payload_len],
            blob,
        }))
    }

    /// Like [`read_frame`](Self::read_frame), but for a non-blocking stream: the whole frame,
    /// blob included, is accumulated in the reader's buffer before anything is consumed, so a
    /// `WouldBlock` (returned as [`FrameError::Io`]) loses nothing and the call can simply be
    /// repeated when the stream is readable again. The blob is copied out of the buffer.
    pub fn read_frame_nonblocking<R: Read>(
        &mut self,
        r: &mut R,
        limits: &Limits,
    ) -> Result<Option<RawFrame<'_>>, FrameError> {
        self.shrink_if_idle();
        if !self.fill(r, HEADER_LEN)? {
            return Ok(None);
        }
        let header = self.header_at(self.start, limits)?;
        if !self.fill(r, header.total())? {
            return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        let payload_start = self.start + HEADER_LEN;
        let blob_start = payload_start + header.payload_len as usize;
        self.start = blob_start + header.blob_len as usize;
        self.scanned = self.scanned.max(self.start);
        let blob = (header.blob_len > 0).then(|| Arc::from(&self.buf[blob_start..self.start]));
        Ok(Some(RawFrame { encoding: header.encoding, payload: &self.buf[payload_start..blob_start], blob }))
    }

    /// True once [`scan`](Self::scan) has seen the peer finish sending (it may still be
    /// reading: a half-closed peer waits for its answers).
    pub fn peer_finished_sending(&self) -> bool {
        self.eof
    }

    /// True when the next frame can be returned by [`read_frame`](Self::read_frame) without
    /// touching the stream.
    pub fn has_buffered_frame(&self, limits: &Limits) -> bool {
        self.buffered() >= HEADER_LEN
            && self.header_at(self.start, limits).is_ok_and(|h| self.buffered() >= h.total())
    }

    /// Show every complete buffered frame not yet shown to `visit`, leaving them all queued
    /// for [`read_frame`](Self::read_frame). With `fd`, first pull in whatever bytes the
    /// socket has ready, without blocking. Servers use this to notice `cancel` messages that
    /// arrive behind a request that is still running.
    #[cfg(unix)]
    pub fn scan(
        &mut self,
        fd: Option<std::os::fd::RawFd>,
        limits: &Limits,
        mut visit: impl FnMut(Encoding, &[u8]),
    ) {
        while let Some(fd) = fd {
            if self.end == self.buf.len() {
                self.compact();
                if self.end == self.buf.len() {
                    if self.buf.len() >= MAX_LOOKAHEAD {
                        break;
                    }
                    self.buf.resize(self.buf.len() * 2, 0);
                }
            }
            let spare = &mut self.buf[self.end..];
            // SAFETY: `spare` is a valid, writable region of `spare.len()` bytes for the
            // duration of the call; MSG_DONTWAIT keeps it from blocking.
            let n = unsafe { libc::recv(fd, spare.as_mut_ptr().cast(), spare.len(), libc::MSG_DONTWAIT) };
            if n == 0 {
                self.eof = true;
            }
            if n <= 0 {
                break;
            }
            self.end += n as usize;
        }
        let mut at = self.scanned.max(self.start);
        while self.end - at >= HEADER_LEN {
            let Ok(header) = self.header_at(at, limits) else { break };
            if self.end - at < header.total() {
                break;
            }
            let payload = at + HEADER_LEN;
            visit(header.encoding, &self.buf[payload..payload + header.payload_len as usize]);
            at += header.total();
        }
        self.scanned = at;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(payload: &[u8], blob: Option<&[u8]>) -> Vec<u8> {
        let mut out = Vec::new();
        write_frame(&mut out, Encoding::Json, payload, blob).unwrap();
        out
    }

    /// Hands out the bytes a few at a time, like a slow socket.
    struct Trickle<'a>(&'a [u8], usize);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn reads_frames_across_arbitrary_read_boundaries() {
        let big = vec![7u8; 100_000];
        let blob: Vec<u8> = (0..50_000u32).map(|i| i as u8).collect();
        let mut stream = frame(b"{}", None);
        stream.extend(frame(&big, None));
        stream.extend(frame(b"pixels", Some(&blob)));
        stream.extend(frame(b"", None));
        for chunk in [1, 3, 11, 12, 13, 4096, 1 << 20] {
            let mut src = Trickle(&stream, chunk);
            let mut reader = FrameReader::new();
            let f = reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
            assert_eq!((f.payload, f.blob.is_none()), (&b"{}"[..], true));
            let f = reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
            assert_eq!(f.payload, &big[..]);
            let f = reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
            assert_eq!(f.payload, b"pixels");
            assert_eq!(&f.blob.unwrap()[..], &blob[..]);
            let f = reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
            assert!(f.payload.is_empty());
            assert!(reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().is_none());
        }
    }

    #[test]
    fn untrusted_blobs_are_read_incrementally_and_big_buffers_released() {
        let blob: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        let big = vec![1u8; 3 << 20];
        let mut stream = frame(b"x", Some(&blob));
        stream.extend(frame(&big, None));
        stream.extend(frame(b"y", None));
        for chunk in [1000, 70_000, 1 << 22] {
            let mut src = Trickle(&stream, chunk);
            let mut reader = FrameReader::for_untrusted_peer();
            let f = reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
            assert_eq!(&f.blob.unwrap()[..], &blob[..]);
            assert_eq!(
                reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap().payload.len(),
                3 << 20
            );
            assert_eq!(reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap().payload, b"y");
            assert!(reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().is_none());
            assert!(reader.buf.len() <= INITIAL_BUFFER, "buffer released after the big frame");
        }
        // A blob that is announced but never sent is an error, not an allocation.
        let mut header = frame(b"x", None);
        header[8..12].copy_from_slice(&(200u32 << 20).to_le_bytes());
        let err =
            FrameReader::for_untrusted_peer().read_frame(&mut &header[..], &Limits::DEFAULT).unwrap_err();
        assert!(matches!(err, FrameError::Io(_)));
    }

    /// Like `Trickle`, but says `WouldBlock` between chunks.
    struct Stutter<'a>(&'a [u8], usize, bool);

    impl Read for Stutter<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.2 = !self.2;
            if self.2 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn nonblocking_reads_resume_after_would_block() {
        let blob = vec![9u8; 50_000];
        let mut stream = frame(b"first", Some(&blob));
        stream.extend(frame(b"second", None));
        for chunk in [1, 7, 4096] {
            let mut src = Stutter(&stream, chunk, false);
            let mut reader = FrameReader::new();
            let mut got = Vec::new();
            loop {
                match reader.read_frame_nonblocking(&mut src, &Limits::DEFAULT) {
                    Ok(Some(f)) => got.push((f.payload.to_vec(), f.blob.map(|b| b.len()))),
                    Ok(None) => break,
                    Err(FrameError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => panic!("{e}"),
                }
            }
            assert_eq!(got, vec![(b"first".to_vec(), Some(50_000)), (b"second".to_vec(), None)]);
        }
    }

    #[test]
    fn rejects_garbage_and_oversized_frames() {
        let mut reader = FrameReader::new();
        let err = reader.read_frame(&mut &b"GET / HTTP/1.1\r\n\r\n"[..], &Limits::DEFAULT).unwrap_err();
        assert!(matches!(err, FrameError::Protocol(_)), "{err}");

        let mut bad_encoding = frame(b"x", None);
        bad_encoding[1] = 9;
        let err = FrameReader::new().read_frame(&mut &bad_encoding[..], &Limits::DEFAULT).unwrap_err();
        assert!(matches!(err, FrameError::Protocol(_)));

        let too_big = frame(&[0u8; 100], None);
        let limits = Limits { max_payload: 99, max_blob: 0 };
        assert!(matches!(
            FrameReader::new().read_frame(&mut &too_big[..], &limits),
            Err(FrameError::Protocol(_))
        ));
        let with_blob = frame(b"", Some(b"abc"));
        assert!(matches!(
            FrameReader::new().read_frame(&mut &with_blob[..], &limits),
            Err(FrameError::Protocol(_))
        ));

        // A header that promises 4 GiB must be refused before anything is allocated.
        let mut huge = vec![MAGIC, 2, 0, 0];
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            FrameReader::new().read_frame(&mut &huge[..], &Limits::DEFAULT),
            Err(FrameError::Protocol(_))
        ));
    }

    #[test]
    fn truncated_frame_is_an_io_error_not_a_clean_eof() {
        let full = frame(b"hello world", Some(b"blob"));
        for cut in 1..full.len() {
            let err = FrameReader::new().read_frame(&mut &full[..cut], &Limits::DEFAULT).unwrap_err();
            assert!(matches!(err, FrameError::Io(_)), "cut at {cut}: {err}");
        }
    }

    #[test]
    fn has_buffered_frame_sees_pipelined_messages() {
        let mut stream = frame(b"one", None);
        stream.extend(frame(b"two", None));
        stream.extend(&frame(b"three", None)[..5]);
        let mut reader = FrameReader::new();
        let mut src = &stream[..];
        reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
        assert!(reader.has_buffered_frame(&Limits::DEFAULT));
        reader.read_frame(&mut src, &Limits::DEFAULT).unwrap().unwrap();
        assert!(!reader.has_buffered_frame(&Limits::DEFAULT));
    }
}
