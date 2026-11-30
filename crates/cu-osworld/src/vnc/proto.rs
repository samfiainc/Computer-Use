//! RFB 3.8 wire format: the handshake, the client messages this crate sends and a reader for
//! the server messages it understands. Nothing here owns a socket or a framebuffer.
//!
//! Only what a QEMU display needs is implemented: security type None, a 32-bit true-colour
//! pixel format, Raw rectangles, and the DesktopSize and LED-state pseudo-encodings.

use std::io::{self, Read, Write};

/// What the server announces in ServerInit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInit {
    pub width: u16,
    pub height: u16,
    /// The desktop name; QEMU's starts with `QEMU`.
    pub name: String,
}

/// Raw pixels, 4 bytes each in the format [`handshake`] asks for.
pub const ENCODING_RAW: i32 = 0;
/// Pseudo-encoding: the framebuffer changed size (the rectangle's width and height).
pub const ENCODING_DESKTOP_SIZE: i32 = -223;
/// QEMU pseudo-encoding: one byte of keyboard LED state. Advertising it also switches off
/// QEMU's caps-lock / num-lock "sync" heuristics, which would otherwise press CapsLock when a
/// letter's case disagrees with the shift state it has seen.
pub const ENCODING_LED_STATE: i32 = -261;
/// QEMU pseudo-encoding: audio. Advertised only so the audio-disable message is legal; see
/// [`qemu_kick`].
pub const ENCODING_QEMU_AUDIO: i32 = -259;

/// Pointer button mask bits (RFB buttons 1..=7).
pub mod button {
    pub const LEFT: u8 = 1 << 0;
    pub const MIDDLE: u8 = 1 << 1;
    pub const RIGHT: u8 = 1 << 2;
    pub const WHEEL_UP: u8 = 1 << 3;
    pub const WHEEL_DOWN: u8 = 1 << 4;
    pub const WHEEL_LEFT: u8 = 1 << 5;
    pub const WHEEL_RIGHT: u8 = 1 << 6;
}

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn read_array<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    Ok(u32::from_be_bytes(read_array(r)?))
}

fn read_string(r: &mut impl Read, limit: u32) -> io::Result<String> {
    let len = read_u32(r)?;
    if len > limit {
        return Err(bad(format!("string of {len} bytes from the VNC server")));
    }
    let mut bytes = vec![0u8; len as usize];
    r.read_exact(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The SetPixelFormat message: 32 bits per pixel, depth 24, little-endian, blue in the lowest
/// byte — `B G R x` in memory, QEMU's native layout, so the server converts nothing.
pub const SET_PIXEL_FORMAT: [u8; 20] = [
    0, 0, 0, 0, // message type, padding
    32, 24, 0, 1, // bits per pixel, depth, big-endian, true-colour
    0, 255, 0, 255, 0, 255, // red, green, blue maxima
    16, 8, 0, // red, green, blue shifts
    0, 0, 0,
];

/// A SetEncodings message.
pub fn set_encodings(encodings: &[i32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(4 + encodings.len() * 4);
    m.extend_from_slice(&[2, 0]);
    m.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for e in encodings {
        m.extend_from_slice(&e.to_be_bytes());
    }
    m
}

/// A FramebufferUpdateRequest.
pub fn update_request(incremental: bool, x: u16, y: u16, w: u16, h: u16) -> [u8; 10] {
    let (x, y, w, h) = (x.to_be_bytes(), y.to_be_bytes(), w.to_be_bytes(), h.to_be_bytes());
    [3, u8::from(incremental), x[0], x[1], y[0], y[1], w[0], w[1], h[0], h[1]]
}

/// A KeyEvent for an X11 keysym.
pub fn key_event(keysym: u32, down: bool) -> [u8; 8] {
    let k = keysym.to_be_bytes();
    [4, u8::from(down), 0, 0, k[0], k[1], k[2], k[3]]
}

/// A PointerEvent: position in framebuffer pixels and the mask of held buttons.
pub fn pointer_event(mask: u8, x: u16, y: u16) -> [u8; 6] {
    let (x, y) = (x.to_be_bytes(), y.to_be_bytes());
    [5, mask, x[0], x[1], y[0], y[1]]
}

/// QEMU's "audio disable" client message. It does nothing when no audio capture is running,
/// which is always the case here; its use is that QEMU resets its display refresh timer to
/// the 30 ms base rate on any client message other than the four standard setup / request
/// ones. Without that, an idle display is only looked at every 0.1 to 3 s.
pub const fn qemu_kick() -> [u8; 4] {
    [255, 1, 0, 1]
}

/// Run the client side of the handshake up to and including SetPixelFormat and SetEncodings.
/// Fails with `InvalidData` if the server is not RFB 3.8 or wants authentication.
pub fn handshake<S: Read + Write>(s: &mut S, encodings: &[i32]) -> io::Result<ServerInit> {
    let version: [u8; 12] = read_array(s)?;
    if &version[..4] != b"RFB " || version[11] != b'\n' {
        return Err(bad("not an RFB server"));
    }
    let number = |range: std::ops::Range<usize>| {
        std::str::from_utf8(&version[range]).ok().and_then(|t| t.parse::<u32>().ok())
    };
    match (number(4..7), number(8..11)) {
        (Some(3), Some(minor)) if minor >= 8 => {}
        (Some(major), Some(_)) if major > 3 => {}
        _ => return Err(bad(format!("unsupported RFB version {:?}", String::from_utf8_lossy(&version)))),
    }
    s.write_all(b"RFB 003.008\n")?;

    let [count] = read_array(s)?;
    if count == 0 {
        return Err(bad(format!("VNC server refused the connection: {}", read_string(s, 4096)?)));
    }
    let mut types = vec![0u8; count as usize];
    s.read_exact(&mut types)?;
    if !types.contains(&1) {
        return Err(bad(format!("VNC server requires authentication (security types {types:?})")));
    }
    s.write_all(&[1])?;
    if read_u32(s)? != 0 {
        return Err(bad(format!("VNC security handshake failed: {}", read_string(s, 4096)?)));
    }

    s.write_all(&[1])?; // ClientInit: shared, other viewers stay connected
    let head: [u8; 20] = read_array(s)?; // width, height, the server's pixel format
    let init = ServerInit {
        width: u16::from_be_bytes([head[0], head[1]]),
        height: u16::from_be_bytes([head[2], head[3]]),
        name: read_string(s, 4096)?,
    };
    let mut setup = SET_PIXEL_FORMAT.to_vec();
    setup.extend_from_slice(&set_encodings(encodings));
    s.write_all(&setup)?;
    Ok(init)
}

/// One rectangle of a FramebufferUpdate. `offset` locates a Raw rectangle's pixels in
/// [`Update::pixels`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub encoding: i32,
    pub offset: usize,
}

/// A decoded FramebufferUpdate; the buffers are reused between messages.
#[derive(Debug, Default)]
pub struct Update {
    pub rects: Vec<WireRect>,
    /// The pixel data of every Raw rectangle, back to back.
    pub pixels: Vec<u8>,
}

/// A message from the server.
#[derive(Debug, PartialEq, Eq)]
pub enum ServerMessage {
    /// A FramebufferUpdate; its contents are in the [`Update`] passed to [`read_message`].
    Update,
    /// Bell, colour map entries, clipboard text: read and dropped.
    Other,
}

/// Limit on one update's pixel data: a 8192x8192 screen.
const MAX_UPDATE_BYTES: usize = 8192 * 8192 * 4;

/// Read one server message whose type byte is `kind`. A FramebufferUpdate is decoded into
/// `update` (cleared first).
pub fn read_message(r: &mut impl Read, kind: u8, update: &mut Update) -> io::Result<ServerMessage> {
    match kind {
        0 => {
            let head: [u8; 3] = read_array(r)?;
            let count = u16::from_be_bytes([head[1], head[2]]);
            update.rects.clear();
            update.pixels.clear();
            for _ in 0..count {
                let b: [u8; 12] = read_array(r)?;
                let word = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
                let mut rect = WireRect {
                    x: word(0),
                    y: word(2),
                    w: word(4),
                    h: word(6),
                    encoding: i32::from_be_bytes([b[8], b[9], b[10], b[11]]),
                    offset: update.pixels.len(),
                };
                match rect.encoding {
                    ENCODING_RAW => {
                        let len = rect.w as usize * rect.h as usize * 4;
                        if update.pixels.len() + len > MAX_UPDATE_BYTES {
                            return Err(bad("oversized framebuffer update"));
                        }
                        let start = update.pixels.len();
                        update.pixels.resize(start + len, 0);
                        r.read_exact(&mut update.pixels[start..])?;
                    }
                    ENCODING_DESKTOP_SIZE => {}
                    ENCODING_LED_STATE => {
                        let [_leds] = read_array(r)?;
                        rect.w = 0;
                        rect.h = 0;
                    }
                    other => return Err(bad(format!("unrequested VNC encoding {other}"))),
                }
                update.rects.push(rect);
            }
            Ok(ServerMessage::Update)
        }
        1 => {
            let head: [u8; 5] = read_array(r)?;
            let count = u64::from(u16::from_be_bytes([head[3], head[4]]));
            io::copy(&mut r.take(count * 6), &mut io::sink())?;
            Ok(ServerMessage::Other)
        }
        2 => Ok(ServerMessage::Other),
        3 => {
            let head: [u8; 7] = read_array(r)?;
            let len = u64::from(u32::from_be_bytes([head[3], head[4], head[5], head[6]]));
            io::copy(&mut r.take(len), &mut io::sink())?;
            Ok(ServerMessage::Other)
        }
        other => Err(bad(format!("unknown VNC server message {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A stream that replays `input` and records what is written.
    struct Duplex {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn server_hello(types: &[u8], result: u32) -> Vec<u8> {
        let mut s = b"RFB 003.008\n".to_vec();
        s.push(types.len() as u8);
        s.extend_from_slice(types);
        s.extend_from_slice(&result.to_be_bytes());
        s.extend_from_slice(&1920u16.to_be_bytes());
        s.extend_from_slice(&1080u16.to_be_bytes());
        s.extend_from_slice(&[0; 16]);
        s.extend_from_slice(&4u32.to_be_bytes());
        s.extend_from_slice(b"QEMU");
        s
    }

    #[test]
    fn handshake_without_authentication() {
        let mut d = Duplex { input: Cursor::new(server_hello(&[2, 1], 0)), output: Vec::new() };
        let init = handshake(&mut d, &[ENCODING_RAW, ENCODING_DESKTOP_SIZE]).unwrap();
        assert_eq!(init, ServerInit { width: 1920, height: 1080, name: "QEMU".into() });
        let mut expected = b"RFB 003.008\n".to_vec();
        expected.push(1); // security type None
        expected.push(1); // shared
        expected.extend_from_slice(&SET_PIXEL_FORMAT);
        expected.extend_from_slice(&[2, 0, 0, 2, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x21]);
        assert_eq!(d.output, expected);
    }

    #[test]
    fn handshake_failures_are_reported() {
        let run = |bytes: Vec<u8>| {
            let mut d = Duplex { input: Cursor::new(bytes), output: Vec::new() };
            handshake(&mut d, &[]).unwrap_err().to_string()
        };
        assert!(run(server_hello(&[2], 0)).contains("authentication"));
        assert!(run(b"HTTP/1.1 400\n".to_vec()).contains("not an RFB server"));
        assert!(run(b"RFB 003.003\n".to_vec()).contains("unsupported RFB version"));
        let mut refused = b"RFB 003.008\n\0".to_vec();
        refused.extend_from_slice(&3u32.to_be_bytes());
        refused.extend_from_slice(b"no!");
        assert!(run(refused).contains("no!"));
        let mut failed = b"RFB 003.008\n\x01\x01".to_vec();
        failed.extend_from_slice(&1u32.to_be_bytes());
        failed.extend_from_slice(&4u32.to_be_bytes());
        failed.extend_from_slice(b"full");
        assert!(run(failed).contains("full"));
    }

    #[test]
    fn client_messages() {
        assert_eq!(update_request(true, 1, 2, 0x0780, 0x0438), [3, 1, 0, 1, 0, 2, 7, 0x80, 4, 0x38]);
        assert_eq!(key_event(0xffe1, true), [4, 1, 0, 0, 0, 0, 0xff, 0xe1]);
        assert_eq!(key_event(0x61, false), [4, 0, 0, 0, 0, 0, 0, 0x61]);
        assert_eq!(pointer_event(button::LEFT | button::WHEEL_DOWN, 300, 5), [5, 0x11, 1, 44, 0, 5]);
    }

    #[test]
    fn framebuffer_update_with_every_supported_rectangle() {
        let mut wire = vec![0u8, 0, 3];
        // 2x1 raw
        wire.extend_from_slice(&[0, 5, 0, 6, 0, 2, 0, 1, 0, 0, 0, 0]);
        wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        // LED state
        wire.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 1]);
        wire.extend_from_slice(&ENCODING_LED_STATE.to_be_bytes());
        wire.push(2);
        // resize to 800x600
        wire.extend_from_slice(&[0, 0, 0, 0, 3, 0x20, 2, 0x58]);
        wire.extend_from_slice(&ENCODING_DESKTOP_SIZE.to_be_bytes());
        let mut update = Update::default();
        let mut r = Cursor::new(wire);
        assert_eq!(read_message(&mut r, 0, &mut update).unwrap(), ServerMessage::Update);
        assert_eq!(update.pixels, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(update.rects.len(), 3);
        assert_eq!(update.rects[0], WireRect { x: 5, y: 6, w: 2, h: 1, encoding: 0, offset: 0 });
        assert_eq!((update.rects[1].w, update.rects[1].encoding), (0, ENCODING_LED_STATE));
        assert_eq!((update.rects[2].w, update.rects[2].h), (800, 600));
        assert_eq!(r.position() as usize, r.get_ref().len());
    }

    #[test]
    fn other_messages_are_skipped_whole() {
        let mut update = Update::default();
        // Colour map: 2 entries of 6 bytes.
        let mut r = Cursor::new(vec![0, 0, 0, 0, 2, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 77]);
        assert_eq!(read_message(&mut r, 1, &mut update).unwrap(), ServerMessage::Other);
        assert_eq!(r.position(), 17);
        // Cut text "hey".
        let mut r = Cursor::new(vec![0, 0, 0, 0, 0, 0, 3, b'h', b'e', b'y', 77]);
        assert_eq!(read_message(&mut r, 3, &mut update).unwrap(), ServerMessage::Other);
        assert_eq!(r.position(), 10);
        assert_eq!(read_message(&mut Cursor::new(vec![]), 2, &mut update).unwrap(), ServerMessage::Other);
        assert!(read_message(&mut Cursor::new(vec![]), 9, &mut update).is_err());
        // An encoding that was never requested cannot be skipped: its length is unknown.
        let mut r = Cursor::new(vec![0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 5]);
        assert!(read_message(&mut r, 0, &mut update).is_err());
    }
}
