//! SIMD base64 (standard alphabet, padded) and `data:` URLs.
//!
//! Encoding uses NEON / AVX2 / SSE4.1 via `base64-simd` and, for payloads large enough to
//! matter, splits the work across the thread pool — the output position of every input chunk
//! is known up front, so chunks encode independently.

use std::mem::MaybeUninit;

use base64_simd::{Out, STANDARD};
use cu_core::{Error, Result};
use rayon::prelude::*;

/// Input bytes per parallel chunk. Must be a multiple of 3 so only the last chunk pads.
const CHUNK_IN: usize = 3 * 16 * 1024;
const CHUNK_OUT: usize = CHUNK_IN / 3 * 4;
/// Below this many input bytes a single thread is faster than waking the pool.
const PAR_MIN: usize = 4 * CHUNK_IN;

/// Length of the base64 text for `n` input bytes.
#[inline]
pub const fn encoded_len(n: usize) -> usize {
    n.div_ceil(3) * 4
}

fn encode_into_spare(bytes: &[u8], spare: &mut [MaybeUninit<u8>]) {
    debug_assert_eq!(spare.len(), encoded_len(bytes.len()));
    if bytes.len() >= PAR_MIN {
        spare.par_chunks_mut(CHUNK_OUT).zip(bytes.par_chunks(CHUNK_IN)).for_each(|(dst, src)| {
            let _ = STANDARD.encode(src, Out::from_uninit_slice(dst));
        });
    } else {
        let _ = STANDARD.encode(bytes, Out::from_uninit_slice(spare));
    }
}

/// Append the base64 encoding of `bytes` to `out`.
pub fn append(bytes: &[u8], out: &mut String) {
    let n = encoded_len(bytes.len());
    out.reserve(n);
    // SAFETY: we write exactly `n` bytes of ASCII (the base64 alphabet and `=`) into reserved
    // spare capacity, then extend the length over them; the String stays valid UTF-8.
    unsafe {
        let v = out.as_mut_vec();
        let len = v.len();
        encode_into_spare(bytes, &mut v.spare_capacity_mut()[..n]);
        v.set_len(len + n);
    }
}

/// The base64 encoding of `bytes`.
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    append(bytes, &mut out);
    out
}

/// Replace the contents of `out` with the base64 encoding of `bytes`, reusing its allocation.
pub fn encode_into(bytes: &[u8], out: &mut String) {
    out.clear();
    append(bytes, out);
}

/// Decode standard padded base64.
pub fn decode(text: &str) -> Result<Vec<u8>> {
    STANDARD.decode_to_vec(text).map_err(|_| Error::InvalidArgument("invalid base64".into()))
}

/// `data:<mime>;base64,<payload>` — the form browsers and most LLM APIs accept inline.
pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    let mut out = String::new();
    data_url_into(mime, bytes, &mut out);
    out
}

/// Like [`data_url`], replacing the contents of `out` and reusing its allocation.
pub fn data_url_into(mime: &str, bytes: &[u8], out: &mut String) {
    out.clear();
    out.reserve(13 + mime.len() + encoded_len(bytes.len()));
    out.push_str("data:");
    out.push_str(mime);
    out.push_str(";base64,");
    append(bytes, out);
}

/// Split a `data:` URL into its MIME type and decoded payload.
pub fn parse_data_url(url: &str) -> Result<(&str, Vec<u8>)> {
    let bad = || Error::InvalidArgument("not a base64 data URL".into());
    let rest = url.strip_prefix("data:").ok_or_else(bad)?;
    let (mime, payload) = rest.split_once(";base64,").ok_or_else(bad)?;
    Ok((mime, decode(payload)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Textbook implementation to check the SIMD and chunked paths against.
    fn reference(bytes: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n =
                (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            out.push(A[(n >> 18) as usize & 63] as char);
            out.push(A[(n >> 12) as usize & 63] as char);
            out.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
            out.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
        }
        out
    }

    #[test]
    fn rfc4648_vectors() {
        for (plain, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(plain.as_bytes()), enc);
            assert_eq!(decode(enc).unwrap(), plain.as_bytes());
            assert_eq!(encoded_len(plain.len()), enc.len());
        }
        assert!(decode("not base64!").is_err());
    }

    #[test]
    fn chunked_parallel_path_matches_reference_at_every_boundary() {
        let data: Vec<u8> = (0..PAR_MIN + CHUNK_IN + 5).map(|i| (i * 31 + i / 7) as u8).collect();
        for len in [PAR_MIN - 1, PAR_MIN, PAR_MIN + 1, PAR_MIN + 2, PAR_MIN + CHUNK_IN, data.len()] {
            let enc = encode(&data[..len]);
            assert_eq!(enc, reference(&data[..len]), "len={len}");
            assert_eq!(decode(&enc).unwrap(), &data[..len]);
        }
    }

    #[test]
    fn data_urls_and_buffer_reuse() {
        let url = data_url("image/png", b"hello");
        assert_eq!(url, "data:image/png;base64,aGVsbG8=");
        assert_eq!(parse_data_url(&url).unwrap(), ("image/png", b"hello".to_vec()));
        assert!(parse_data_url("data:image/png,xyz").is_err());
        assert!(parse_data_url("http://x").is_err());

        let mut s = String::from("stale contents that must disappear");
        encode_into(b"foo", &mut s);
        assert_eq!(s, "Zm9v");
        append(b"bar", &mut s);
        assert_eq!(s, "Zm9vYmFy");
        data_url_into("image/jpeg", b"", &mut s);
        assert_eq!(s, "data:image/jpeg;base64,");
    }

    proptest! {
        #[test]
        fn matches_reference_and_round_trips(data in proptest::collection::vec(any::<u8>(), 0..600)) {
            let enc = encode(&data);
            prop_assert_eq!(&enc, &reference(&data));
            prop_assert_eq!(decode(&enc).unwrap(), data);
        }
    }
}
