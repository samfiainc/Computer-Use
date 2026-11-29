//! Content hashes used to deduplicate frames and trees.

use std::fmt;
use std::str::FromStr;

use cu_core::{Frame, PixelFormat};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::Xxh3;

use crate::error::RecordError;

/// A 128-bit XXH3 content hash, written as 32 lowercase hex digits.
///
/// Frames hash their visible pixels (row padding excluded) plus dimensions and pixel format, so
/// two captures with identical pixels share one stored blob regardless of stride or timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentHash(pub u128);

impl ContentHash {
    /// Hash arbitrary bytes.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        ContentHash(xxhash_rust::xxh3::xxh3_128(bytes))
    }

    /// Hash a frame's pixels, dimensions, and format (not its bounds, sequence, or timestamp).
    pub fn of_frame(frame: &Frame) -> Self {
        let mut h = Xxh3::new();
        h.update(b"frame\0");
        h.update(&frame.width.to_le_bytes());
        h.update(&frame.height.to_le_bytes());
        h.update(&[match frame.format {
            PixelFormat::Bgra8 => 0,
            PixelFormat::Rgba8 => 1,
        }]);
        let row = frame.width as usize * 4;
        if frame.stride == row {
            h.update(&frame.data[..row * frame.height as usize]);
        } else {
            for y in 0..frame.height {
                h.update(frame.row(y));
            }
        }
        ContentHash(h.digest128())
    }

    /// The hex form used in file names and JSON.
    pub fn to_hex(&self) -> String {
        format!("{:032x}", self.0)
    }

    /// Big-endian bytes, as stored in packed files.
    pub fn to_bytes(&self) -> [u8; 16] {
        self.0.to_be_bytes()
    }

    /// Inverse of [`to_bytes`](Self::to_bytes).
    pub fn from_bytes(b: [u8; 16]) -> Self {
        ContentHash(u128::from_be_bytes(b))
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl FromStr for ContentHash {
    type Err = RecordError;

    fn from_str(s: &str) -> Result<Self, RecordError> {
        if s.len() != 32 {
            return Err(RecordError::InvalidArgument(format!("bad content hash {s:?}")));
        }
        u128::from_str_radix(s, 16)
            .map(ContentHash)
            .map_err(|_| RecordError::InvalidArgument(format!("bad content hash {s:?}")))
    }
}

impl Serialize for ContentHash {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// A 32-bit checksum for packed-file chunk integrity.
pub(crate) fn checksum(parts: &[&[u8]]) -> u32 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    for p in parts {
        h.update(p);
    }
    h.digest() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;

    #[test]
    fn frame_hash_ignores_padding_and_metadata() {
        let tight = cu_core::mock::MockComputer::test_pattern(8, 4, Rect::new(0.0, 0.0, 8.0, 4.0));
        let mut padded = vec![0xEEu8; 40 * 4];
        for y in 0..4 {
            padded[y * 40..y * 40 + 32].copy_from_slice(tight.row(y as u32));
        }
        let mut p = Frame::new(8, 4, 40, PixelFormat::Bgra8, Rect::new(5.0, 5.0, 4.0, 2.0), padded);
        p.sequence = 99;
        assert_eq!(ContentHash::of_frame(&tight), ContentHash::of_frame(&p));
        let other = Frame { format: PixelFormat::Rgba8, ..tight.clone() };
        assert_ne!(ContentHash::of_frame(&tight), ContentHash::of_frame(&other));
    }

    #[test]
    fn hex_round_trip() {
        let h = ContentHash::of_bytes(b"hello");
        let s = serde_json::to_string(&h).unwrap();
        assert_eq!(s.len(), 34);
        assert_eq!(serde_json::from_str::<ContentHash>(&s).unwrap(), h);
        assert_eq!(ContentHash::from_bytes(h.to_bytes()), h);
        assert!("xyz".parse::<ContentHash>().is_err());
    }
}
