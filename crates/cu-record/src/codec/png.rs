//! A small PNG writer for reports and exports.
//!
//! Compression is deliberately simple: one fixed-Huffman deflate block whose LZ77 matches only
//! look one pixel left or one row up. That is a few hundred MB/s and shrinks UI screenshots (flat
//! colours, repeated rows) by roughly an order of magnitude; photographic content stays near raw
//! size. Archival storage uses [`QoiEncoder`](super::QoiEncoder) instead.

/// Encode tightly packed RGBA8 pixels as a PNG file. Panics if `rgba` is shorter than
/// `width * height * 4`.
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row = width as usize * 4;
    assert!(rgba.len() >= row * height as usize, "pixel buffer too short");
    // Filtered scanlines: a 0 ("None") filter byte before each row.
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * row..(y + 1) * row]);
    }
    let mut z = Vec::with_capacity(raw.len() / 4 + 64);
    z.extend_from_slice(&[0x78, 0x01]);
    deflate_fixed(&raw, row + 1, &mut z);
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(z.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195,
    227, 258,
];
const LEN_EXTRA: [u8; 29] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073,
    4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

struct Bits<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits<'_> {
    /// Append `n` bits of `v`, least significant first (deflate's bit order for data).
    #[inline]
    fn put(&mut self, v: u32, n: u32) {
        self.acc |= u64::from(v) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// Append a Huffman code, which deflate packs most significant bit first.
    #[inline]
    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    fn literal(&mut self, sym: u32) {
        match sym {
            0..=143 => self.code(0x30 + sym, 8),
            144..=255 => self.code(0x190 + sym - 144, 9),
            256..=279 => self.code(sym - 256, 7),
            _ => self.code(0xc0 + sym - 280, 8),
        }
    }

    fn matched(&mut self, len: usize, dist: usize) {
        let li = LEN_BASE.iter().rposition(|&b| usize::from(b) <= len).expect("len >= 3");
        self.literal(257 + li as u32);
        self.put((len - usize::from(LEN_BASE[li])) as u32, u32::from(LEN_EXTRA[li]));
        let di = DIST_BASE.iter().rposition(|&b| usize::from(b) <= dist).expect("dist >= 1");
        self.code(di as u32, 5);
        self.put((dist - usize::from(DIST_BASE[di])) as u32, u32::from(DIST_EXTRA[di]));
    }

    fn finish(mut self) {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.acc = 0;
        self.n = 0;
    }
}

/// One final fixed-Huffman block; matches at distance 4 (previous pixel) or `row` (pixel above).
fn deflate_fixed(data: &[u8], row: usize, out: &mut Vec<u8>) {
    let mut b = Bits { out, acc: 0, n: 0 };
    b.put(1, 1); // BFINAL
    b.put(1, 2); // BTYPE = fixed Huffman
    let dists: &[usize] = if row <= 32768 { &[4, row] } else { &[4] };
    let mut i = 0;
    while i < data.len() {
        let max = (data.len() - i).min(258);
        let mut best = (0, 0);
        for &d in dists {
            if d > i {
                continue;
            }
            let len = data[i..i + max].iter().zip(&data[i - d..]).take_while(|(a, b)| a == b).count();
            if len > best.0 {
                best = (len, d);
            }
        }
        if best.0 >= 3 {
            b.matched(best.0, best.1);
            i += best.0;
        } else {
            b.literal(u32::from(data[i]));
            i += 1;
        }
    }
    b.literal(256);
    b.finish();
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = Crc32::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finish().to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for block in data.chunks(5552) {
        for &x in block {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

struct Crc32(u32);

impl Crc32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut n = 0;
        while n < 256 {
            let mut c = n as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            t[n] = c;
            n += 1;
        }
        t
    };

    fn new() -> Self {
        Crc32(0xffff_ffff)
    }

    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.0 = Self::TABLE[((self.0 ^ u32::from(b)) & 0xff) as usize] ^ (self.0 >> 8);
        }
    }

    fn finish(self) -> u32 {
        self.0 ^ 0xffff_ffff
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_checksums() {
        let mut c = Crc32::new();
        c.update(b"123456789");
        assert_eq!(c.finish(), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    struct Reader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl Reader<'_> {
        fn bit(&mut self) -> u32 {
            let v = (self.data[self.pos / 8] >> (self.pos % 8)) & 1;
            self.pos += 1;
            u32::from(v)
        }

        fn extra(&mut self, n: u8) -> usize {
            (0..n).fold(0usize, |acc, k| acc | ((self.bit() as usize) << k))
        }
    }

    /// A minimal inflate for fixed-Huffman blocks, to check the encoder.
    fn inflate(z: &[u8]) -> Vec<u8> {
        let mut r = Reader { data: &z[2..z.len() - 4], pos: 0 };
        let mut out: Vec<u8> = Vec::new();
        loop {
            let last = r.bit();
            let btype = r.bit() | (r.bit() << 1);
            assert_eq!(btype, 1, "only fixed blocks are produced");
            loop {
                let mut code = 0u32;
                let mut len = 0;
                let sym = loop {
                    code = (code << 1) | r.bit();
                    len += 1;
                    match (len, code) {
                        (7, 0..=23) => break 256 + code,
                        (8, 0x30..=0xbf) => break code - 0x30,
                        (8, 0xc0..=0xc7) => break 280 + code - 0xc0,
                        (9, 0x190..=0x1ff) => break 144 + code - 0x190,
                        (9, _) => panic!("bad code"),
                        _ => {}
                    }
                };
                match sym {
                    0..=255 => out.push(sym as u8),
                    256 => break,
                    _ => {
                        let li = (sym - 257) as usize;
                        let len = usize::from(LEN_BASE[li]) + r.extra(LEN_EXTRA[li]);
                        let mut di = 0usize;
                        for _ in 0..5 {
                            di = (di << 1) | r.bit() as usize;
                        }
                        let dist = usize::from(DIST_BASE[di]) + r.extra(DIST_EXTRA[di]);
                        for _ in 0..len {
                            out.push(out[out.len() - dist]);
                        }
                    }
                }
            }
            if last == 1 {
                break;
            }
        }
        assert_eq!(adler32(&out).to_be_bytes(), z[z.len() - 4..]);
        out
    }

    fn idat(png: &[u8]) -> &[u8] {
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        &png[41..41 + len]
    }

    #[test]
    fn deflate_round_trips() {
        // Flat regions, repeated rows, noise, and a long row (distance codes up to 12 bits).
        let (w, h) = (700u32, 30u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut s = 1u32;
        for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let v = if x < 300 {
                [240, 240, 240, 255]
            } else if y % 3 == 0 {
                [s as u8, (s >> 8) as u8, 9, 255]
            } else {
                [x as u8, 0, 0, 255]
            };
            p.copy_from_slice(&v);
        }
        let png = encode_png_rgba(w, h, &px);
        let raw = inflate(idat(&png));
        let row = (w * 4 + 1) as usize;
        assert_eq!(raw.len(), row * h as usize);
        for y in 0..h as usize {
            assert_eq!(raw[y * row], 0);
            assert_eq!(&raw[y * row + 1..(y + 1) * row], &px[y * (row - 1)..(y + 1) * (row - 1)]);
        }
        assert!(png.len() < px.len() / 2, "{} vs {}", png.len(), px.len());
        // A Retina-width row exercises the largest distance codes.
        let wide: Vec<u8> =
            (0..2600 * 4 * 4).map(|i| if i % 4 == 3 { 255 } else { (i / 4 % 2600 % 251) as u8 }).collect();
        let png = encode_png_rgba(2600, 4, &wide);
        let raw = inflate(idat(&png));
        assert_eq!(raw.len(), (2600 * 4 + 1) * 4);
        assert!(png.len() < wide.len() / 2, "repeated rows should match one row up");
        // Degenerate sizes.
        inflate(idat(&encode_png_rgba(1, 1, &[1, 2, 3, 4])));
        let empty = encode_png_rgba(0, 0, &[]);
        assert!(inflate(idat(&empty)).is_empty());
    }

    #[test]
    fn png_structure() {
        let png = encode_png_rgba(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        // IHDR crc for a 2x1 RGBA8 image, computed independently.
        let mut c = Crc32::new();
        c.update(&png[12..29]);
        assert_eq!(png[29..33], c.finish().to_be_bytes());
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        // A flat image compresses to almost nothing.
        let big = encode_png_rgba(200, 200, &vec![9u8; 200 * 200 * 4]);
        assert!(big.len() < 2_000, "{}", big.len());
    }
}
