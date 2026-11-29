//! A deflate encoder built for filtered PNG scanlines and nothing else.
//!
//! General-purpose deflate spends most of its time hashing and searching for matches. After a
//! PNG filter, screen content is mostly zeros (flat or repeated rows) plus small residuals, so
//! almost all of the available gain comes from two cheap things:
//!
//! * runs of zero bytes, emitted as distance-1 matches and found eight bytes at a time;
//! * a Huffman code fitted to the actual byte histogram of each strip.
//!
//! That is the idea behind the `fdeflate` crate. This version differs in two ways: the Huffman
//! table is computed per strip instead of being fixed (so it cannot expand unusual data and
//! adapts to each region of the screen), and a strip can end in a sync point so independently
//! compressed strips concatenate into one stream.
//!
//! The output is ordinary deflate: one dynamic-Huffman block, optionally followed by an empty
//! stored block for byte alignment.

/// Longest literal/length code we allow. Four literals then fit one 56-bit write.
const MAX_BITS: usize = 14;
const NUM_SYMBOLS: usize = 286;
const END_OF_BLOCK: usize = 256;

/// Deflate length symbols: `(first length, extra bits)` for symbols 257..=285.
const LENGTH_CODES: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// For each match length 3..=258: `(symbol, extra bit count, extra bits value)`.
const LENGTH_LOOKUP: [(u16, u8, u8); 259] = {
    let mut table = [(0u16, 0u8, 0u8); 259];
    let mut len = 3;
    while len <= 258 {
        let mut i = 28;
        while LENGTH_CODES[i].0 as usize > len {
            i -= 1;
        }
        // Length 258 has its own symbol rather than being the top of the 227.. range.
        table[len] = (257 + i as u16, LENGTH_CODES[i].1, (len - LENGTH_CODES[i].0 as usize) as u8);
        len += 1;
    }
    table
};

/// Receives the token stream; implemented once to count symbols and once to write bits, so
/// the two passes cannot disagree.
trait Sink {
    fn literals(&mut self, bytes: &[u8]);
    fn literals8(&mut self, bytes: &[u8; 8]);
    fn symbol(&mut self, symbol: usize, extra_bits: u8, extra: u8, is_match: bool);

    /// `n` consecutive zero bytes: one literal, then distance-1 matches.
    #[inline]
    fn zero_run(&mut self, n: u32) {
        self.symbol(0, 0, 0, false);
        let mut rest = n - 1;
        while rest >= 258 {
            self.symbol(285, 0, 0, true);
            rest -= 258;
        }
        if rest >= 3 {
            let (symbol, bits, extra) = LENGTH_LOOKUP[rest as usize];
            self.symbol(symbol as usize, bits, extra, true);
        } else {
            for _ in 0..rest {
                self.symbol(0, 0, 0, false);
            }
        }
    }
}

/// Split `data` into literal bytes and zero runs.
#[inline(always)]
fn tokenize<S: Sink>(data: &[u8], sink: &mut S) {
    let mut run = 0u32;
    let mut chunks = data.chunks_exact(8);
    for chunk in &mut chunks {
        let chunk: &[u8; 8] = chunk.try_into().expect("chunks_exact(8)");
        let word = u64::from_le_bytes(*chunk);
        if word == 0 {
            run += 8;
            continue;
        }
        if run > 0 {
            // Zero bytes at the start of this chunk extend the run.
            let head = word.trailing_zeros() / 8;
            sink.zero_run(run + head);
            run = 0;
            if head > 0 {
                run = word.leading_zeros() / 8;
                sink.literals(&chunk[head as usize..8 - run as usize]);
                continue;
            }
        }
        // Zero bytes at the end of this chunk start a new run.
        let tail = word.leading_zeros() / 8;
        if tail > 0 {
            sink.literals(&chunk[..8 - tail as usize]);
            run = tail;
            continue;
        }
        sink.literals8(chunk);
    }
    if run > 0 {
        sink.zero_run(run);
    }
    sink.literals(chunks.remainder());
}

/// Symbol counts. Literals are tallied in four interleaved tables so that consecutive equal
/// bytes (very common in filtered data) do not wait on each other's store.
struct Histogram {
    literals: [[u32; 256]; 4],
    other: [u32; NUM_SYMBOLS],
}

impl Histogram {
    fn new() -> Self {
        Self { literals: [[0; 256]; 4], other: [0; NUM_SYMBOLS] }
    }

    fn counts(&self) -> [u32; NUM_SYMBOLS] {
        let mut counts = self.other;
        for table in &self.literals {
            for (c, &n) in counts.iter_mut().zip(table) {
                *c += n;
            }
        }
        counts
    }
}

impl Sink for Histogram {
    #[inline]
    fn literals(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.other[b as usize] += 1;
        }
    }

    #[inline(always)]
    fn literals8(&mut self, bytes: &[u8; 8]) {
        for (i, &b) in bytes.iter().enumerate() {
            self.literals[i & 3][b as usize] += 1;
        }
    }

    #[inline]
    fn symbol(&mut self, symbol: usize, _extra_bits: u8, _extra: u8, _is_match: bool) {
        self.other[symbol] += 1;
    }
}

/// Optimal prefix-code lengths for `counts`, limited to `MAX_BITS`. Unused symbols get 0.
fn code_lengths(counts: &[u32; NUM_SYMBOLS]) -> [u8; NUM_SYMBOLS] {
    let mut lengths = [0u8; NUM_SYMBOLS];
    let mut used: Vec<(u32, u16)> =
        counts.iter().enumerate().filter(|(_, &c)| c > 0).map(|(s, &c)| (c, s as u16)).collect();
    used.sort_unstable();
    let n = used.len();
    if n == 0 {
        return lengths;
    }
    if n == 1 {
        lengths[used[0].1 as usize] = 1;
        return lengths;
    }
    // Huffman's algorithm with two queues: sorted leaves and (already sorted) internal nodes.
    let mut weight = vec![0u64; 2 * n - 1];
    let mut parent = vec![0usize; 2 * n - 1];
    for (i, &(c, _)) in used.iter().enumerate() {
        weight[i] = c as u64;
    }
    let (mut leaf, mut node) = (0usize, n);
    for next in n..2 * n - 1 {
        let mut take = || {
            let pick_leaf = leaf < n && (node >= next || weight[leaf] <= weight[node]);
            let i = if pick_leaf { leaf } else { node };
            if pick_leaf {
                leaf += 1;
            } else {
                node += 1;
            }
            i
        };
        let (a, b) = (take(), take());
        weight[next] = weight[a] + weight[b];
        parent[a] = next;
        parent[b] = next;
    }
    // Depth of each leaf, tallied per length.
    let root = 2 * n - 2;
    let mut depth = vec![0u8; 2 * n - 1];
    for i in (0..root).rev() {
        depth[i] = depth[parent[i]] + 1;
    }
    let mut per_length = [0u32; 64];
    for &d in &depth[..n] {
        per_length[d as usize] += 1;
    }
    // Enforce the limit (the approach zlib's fast encoders and miniz use): pile over-long
    // codes onto the longest allowed length, then repair the Kraft sum by lengthening the
    // deepest shorter code one step at a time.
    for len in MAX_BITS + 1..64 {
        per_length[MAX_BITS] += per_length[len];
        per_length[len] = 0;
    }
    let mut total: u64 = (1..=MAX_BITS).map(|len| (per_length[len] as u64) << (MAX_BITS - len)).sum();
    while total > 1 << MAX_BITS {
        per_length[MAX_BITS] -= 1;
        for len in (1..MAX_BITS).rev() {
            if per_length[len] > 0 {
                per_length[len] -= 1;
                per_length[len + 1] += 2;
                break;
            }
        }
        total -= 1;
    }
    // Rarest symbols get the longest codes.
    let mut i = 0;
    for len in (1..=MAX_BITS).rev() {
        for _ in 0..per_length[len] {
            lengths[used[i].1 as usize] = len as u8;
            i += 1;
        }
    }
    lengths
}

/// Canonical codes for `lengths`, bit-reversed because deflate sends Huffman codes MSB first
/// inside an LSB-first bit stream.
fn canonical_codes(lengths: &[u8; NUM_SYMBOLS]) -> [u16; NUM_SYMBOLS] {
    let mut per_length = [0u16; MAX_BITS + 2];
    for &l in lengths {
        per_length[l as usize] += 1;
    }
    per_length[0] = 0;
    let mut next = [0u16; MAX_BITS + 2];
    let mut code = 0u16;
    for len in 1..=MAX_BITS {
        code = (code + per_length[len - 1]) << 1;
        next[len] = code;
    }
    let mut codes = [0u16; NUM_SYMBOLS];
    for (s, &l) in lengths.iter().enumerate() {
        if l > 0 {
            codes[s] = next[l as usize].reverse_bits() >> (16 - l);
            next[l as usize] += 1;
        }
    }
    codes
}

/// LSB-first bit writer over the spare capacity of a `Vec<u8>`.
struct Writer {
    /// Start of the output allocation.
    base: *mut u8,
    /// Bytes available at `base`.
    capacity: usize,
    /// Complete bytes written so far.
    pos: usize,
    bits: u64,
    count: u32,
    codes: [u16; NUM_SYMBOLS],
    lengths: [u8; NUM_SYMBOLS],
}

impl Writer {
    /// Append `n` (≤ 56) bits.
    #[inline(always)]
    fn put(&mut self, value: u64, n: u32) {
        debug_assert!(n <= 56 && self.count < 8);
        debug_assert!(self.pos + 8 <= self.capacity, "bit writer overran its buffer");
        self.bits |= value << self.count;
        self.count += n;
        // Store the whole word; only the complete bytes are committed.
        // SAFETY: `compress` reserves `max_compressed_len(input.len())` bytes, which bounds
        // every position this writer can reach plus the 8-byte store (see that function).
        unsafe { (self.base.add(self.pos) as *mut u64).write_unaligned(self.bits.to_le()) };
        let bytes = self.count >> 3;
        self.pos += bytes as usize;
        self.bits >>= bytes * 8;
        self.count &= 7;
    }

    /// Pad with zero bits to a byte boundary.
    fn align(&mut self) {
        if self.count > 0 {
            self.put(0, 8 - self.count);
        }
    }
}

impl Sink for Writer {
    #[inline]
    fn literals(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.put(self.codes[b as usize] as u64, self.lengths[b as usize] as u32);
        }
    }

    #[inline(always)]
    fn literals8(&mut self, bytes: &[u8; 8]) {
        for half in [[bytes[0], bytes[1], bytes[2], bytes[3]], [bytes[4], bytes[5], bytes[6], bytes[7]]] {
            let [a, b, c, d] = half.map(|b| b as usize);
            let (la, lb, lc, ld) = (
                self.lengths[a] as u32,
                self.lengths[b] as u32,
                self.lengths[c] as u32,
                self.lengths[d] as u32,
            );
            let bits = self.codes[a] as u64
                | (self.codes[b] as u64) << la
                | (self.codes[c] as u64) << (la + lb)
                | (self.codes[d] as u64) << (la + lb + lc);
            self.put(bits, la + lb + lc + ld);
        }
    }

    #[inline]
    fn symbol(&mut self, symbol: usize, extra_bits: u8, extra: u8, is_match: bool) {
        let len = self.lengths[symbol] as u32;
        // A match is followed by its extra length bits and the 1-bit code for distance 1 (a 0).
        let bits = self.codes[symbol] as u64 | (extra as u64) << len;
        self.put(bits, len + extra_bits as u32 + is_match as u32);
    }
}

/// Order in which deflate transmits the code-length-code lengths.
const CODE_LENGTH_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// Upper bound on the compressed size of `len` input bytes, including the 8 bytes of slack
/// the bit writer stores ahead of its position.
///
/// Why it holds: a literal costs at most `MAX_BITS` bits; a match costs at most
/// `MAX_BITS + 5 + 1` bits and replaces at least three literals; the block header is
/// 14 + 19 * 3 + 287 * 4 bits (153 bytes), and the end-of-block code plus the trailing empty
/// stored block add at most 7 more bytes. 153 + 7 + 8 < 256.
pub(crate) fn max_compressed_len(len: usize) -> usize {
    (len * MAX_BITS).div_ceil(8) + 256
}

/// Compress `input` into `out` (replacing its contents) as a raw deflate segment.
///
/// With `last` the segment ends the stream. Otherwise it ends byte-aligned at a sync point,
/// ready for another segment to be appended.
pub(crate) fn compress(input: &[u8], out: &mut Vec<u8>, last: bool) {
    let mut histogram = Histogram::new();
    tokenize(input, &mut histogram);
    let mut counts = histogram.counts();
    // The end-of-block symbol is always sent; making sure the zero literal also has a code
    // guarantees at least two codes, i.e. a complete tree every decoder accepts.
    counts[END_OF_BLOCK] = 1;
    counts[0] = counts[0].max(1);
    let lengths = code_lengths(&counts);
    let codes = canonical_codes(&lengths);

    // Write into spare capacity rather than a zero-filled slice: re-zeroing up to 1.75x the
    // input on every call would cost more than the header and trailer put together.
    out.clear();
    out.reserve(max_compressed_len(input.len()));
    let mut w = Writer {
        base: out.as_mut_ptr(),
        capacity: out.capacity(),
        pos: 0,
        bits: 0,
        count: 0,
        codes,
        lengths,
    };
    // Block header: BFINAL, BTYPE = dynamic, HLIT = 286 codes, HDIST = 1 code, HCLEN = 19.
    w.put(last as u64 | 0b10 << 1, 3);
    w.put((NUM_SYMBOLS - 257) as u64, 5);
    w.put(0, 5);
    w.put(15, 4);
    // Code lengths are sent with a flat 4-bit code for the values 0..=15 and no repeat codes:
    // 144 bytes per strip, negligible next to the strip itself.
    for symbol in CODE_LENGTH_ORDER {
        w.put(if symbol < 16 { 4 } else { 0 }, 3);
    }
    let flat = |v: u8| ((v.reverse_bits() >> 4) as u64, 4);
    for l in lengths {
        let (bits, n) = flat(l);
        w.put(bits, n);
    }
    let (bits, n) = flat(1); // the single distance code, for distance 1
    w.put(bits, n);

    tokenize(input, &mut w);
    w.symbol(END_OF_BLOCK, 0, 0, false);
    if last {
        w.align();
    } else {
        // An empty stored block: three header bits, padding to the byte, LEN = 0, NLEN = !0.
        w.put(0, 3);
        w.align();
        w.put(0xFFFF_0000, 32);
    }
    let len = w.pos;
    assert!(len <= out.capacity());
    // SAFETY: the writer initialised bytes `0..len` of the allocation (it only ever advances
    // past bytes it has stored), and `len` is within capacity.
    unsafe { out.set_len(len) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn inflate(segments: &[Vec<u8>], expected_len: usize) -> Vec<u8> {
        let stream: Vec<u8> = segments.concat();
        let mut out = vec![0u8; expected_len + 64];
        let mut z = flate2::Decompress::new(false);
        let status = z.decompress(&stream, &mut out, flate2::FlushDecompress::Finish).expect("valid deflate");
        assert_eq!(status, flate2::Status::StreamEnd);
        assert_eq!(z.total_in() as usize, stream.len(), "trailing bytes");
        out.truncate(z.total_out() as usize);
        out
    }

    fn round_trip(data: &[u8]) -> usize {
        let mut out = Vec::new();
        compress(data, &mut out, true);
        assert!(out.len() <= max_compressed_len(data.len()));
        assert_eq!(inflate(&[out.clone()], data.len()), data);
        out.len()
    }

    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed.max(1);
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 9) as u8
            })
            .collect()
    }

    #[test]
    fn length_table_matches_the_deflate_specification() {
        assert_eq!(LENGTH_LOOKUP[3], (257, 0, 0));
        assert_eq!(LENGTH_LOOKUP[10], (264, 0, 0));
        assert_eq!(LENGTH_LOOKUP[11], (265, 1, 0));
        assert_eq!(LENGTH_LOOKUP[12], (265, 1, 1));
        assert_eq!(LENGTH_LOOKUP[130], (280, 4, 15));
        assert_eq!(LENGTH_LOOKUP[257], (284, 5, 30));
        assert_eq!(LENGTH_LOOKUP[258], (285, 0, 0));
    }

    #[test]
    fn edge_case_inputs_round_trip() {
        assert!(round_trip(&[]) < 200);
        round_trip(&[0]);
        round_trip(&[7]);
        round_trip(&[0, 0]);
        round_trip(&[0; 7]);
        round_trip(&[0; 8]);
        round_trip(&[0; 9]);
        // Every run length around the match-length boundaries, with and without neighbours.
        for n in (1..=20).chain(255..=270).chain(510..=530).chain([1000, 4096, 65_536, 100_003]) {
            let zeros = vec![0u8; n];
            round_trip(&zeros);
            for (pre, post) in [(1usize, 0usize), (0, 1), (3, 5), (8, 8), (9, 7)] {
                let mut v = vec![0xABu8; pre];
                v.extend_from_slice(&zeros);
                v.extend(std::iter::repeat(0xCD).take(post));
                round_trip(&v);
            }
        }
        // Zeros at every alignment inside otherwise non-zero chunks.
        for mask in 0..=255u32 {
            let v: Vec<u8> =
                (0..24).map(|i| if mask >> (i % 8) & 1 == 1 { 0 } else { i as u8 + 1 }).collect();
            round_trip(&v);
        }
        // All byte values.
        let all: Vec<u8> = (0..=255).cycle().take(3000).collect();
        round_trip(&all);
    }

    #[test]
    fn zero_runs_compress_to_almost_nothing_and_noise_does_not_expand() {
        let zeros = round_trip(&vec![0u8; 1 << 20]);
        assert!(zeros < 1200, "1 MiB of zeros took {zeros} bytes");
        let random = noise(1 << 18, 5);
        let size = round_trip(&random);
        assert!(size < random.len() + random.len() / 100 + 200, "noise expanded to {size}");
        // Skewed residuals, like a filtered gradient.
        let skewed: Vec<u8> =
            noise(1 << 18, 9).iter().map(|b| [0u8, 0, 0, 1, 255, 0, 2, 0][(b & 7) as usize]).collect();
        assert!(round_trip(&skewed) < skewed.len() / 3);
    }

    #[test]
    fn extremely_skewed_histograms_respect_the_length_limit() {
        // Fibonacci-like frequencies would produce codes far longer than 14 bits unlimited.
        let mut data = Vec::new();
        let (mut a, mut b) = (1usize, 1usize);
        for sym in 1..=30u8 {
            data.extend(std::iter::repeat(sym).take(a));
            (a, b) = (b, a + b);
        }
        round_trip(&data);
        let mut counts = [0u32; NUM_SYMBOLS];
        let (mut a, mut b) = (1u32, 1u32);
        for c in counts.iter_mut().take(40) {
            *c = a;
            (a, b) = (b, a.saturating_add(b));
        }
        let lengths = code_lengths(&counts);
        assert!(lengths.iter().all(|&l| l as usize <= MAX_BITS));
        let kraft: u64 = lengths.iter().filter(|&&l| l > 0).map(|&l| 1u64 << (MAX_BITS - l as usize)).sum();
        assert_eq!(kraft, 1 << MAX_BITS, "code must be complete");
    }

    #[test]
    fn huffman_lengths_are_optimal_for_a_known_distribution() {
        let mut counts = [0u32; NUM_SYMBOLS];
        counts[..5].copy_from_slice(&[45, 13, 12, 16, 9]);
        counts[5] = 5;
        let l = code_lengths(&counts);
        assert_eq!(&l[..6], &[1, 3, 3, 3, 4, 4]);
        let c = canonical_codes(&l);
        // Canonical: shorter codes first, then by symbol; stored bit-reversed.
        assert_eq!(c[0], 0b0);
        assert_eq!(c[1], 0b001); // 100 reversed
        assert_eq!(c[4], 0b0111); // 1110 reversed
    }

    #[test]
    fn segments_concatenate_at_sync_points() {
        let parts: Vec<Vec<u8>> =
            vec![noise(5000, 1), vec![0u8; 3000], Vec::new(), noise(17, 2), vec![9u8; 40_000], vec![0u8; 1]];
        let mut segments = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            let mut out = Vec::new();
            compress(p, &mut out, i == parts.len() - 1);
            segments.push(out);
        }
        assert_eq!(inflate(&segments, 50_000), parts.concat());
        // A reused output buffer with stale contents gives the same bytes.
        let mut reused = vec![0xEEu8; 100_000];
        compress(&parts[0], &mut reused, false);
        assert_eq!(reused, segments[0]);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(500))]
        /// Length-limited Huffman over arbitrary histograms: every used symbol gets a code of
        /// 1..=14 bits, unused symbols none, and the code is complete (Kraft sum exactly 1),
        /// which is what decoders require of a literal/length table.
        #[test]
        fn code_lengths_are_complete_and_limited(
            spec in proptest::collection::vec((0u8..4, 0u32..32, any::<u32>()), NUM_SYMBOLS)
        ) {
            let mut counts = [0u32; NUM_SYMBOLS];
            for (c, (kind, exp, m)) in counts.iter_mut().zip(spec) {
                // Mostly zeros, otherwise counts spread over 32 octaves (very skewed tables).
                *c = if kind == 0 { 0 } else { (1u32 << exp.min(30)).saturating_add(m % (1 << exp.min(30))) };
            }
            let used = counts.iter().filter(|&&c| c > 0).count();
            let lengths = code_lengths(&counts);
            for (c, l) in counts.iter().zip(&lengths) {
                prop_assert_eq!(*c > 0, *l > 0);
                prop_assert!(*l as usize <= MAX_BITS);
            }
            if used >= 2 {
                let kraft: u64 = lengths.iter().filter(|&&l| l > 0).map(|&l| 1u64 << (MAX_BITS - l as usize)).sum();
                prop_assert_eq!(kraft, 1u64 << MAX_BITS);
            }
            // Canonical codes are prefix-free: no code is a prefix of another.
            let codes = canonical_codes(&lengths);
            let mut seen = std::collections::HashSet::new();
            for (s, &l) in lengths.iter().enumerate() {
                if l > 0 {
                    prop_assert!(seen.insert((codes[s], l)));
                }
            }
        }

        #[test]
        fn skewed_byte_streams_round_trip(
            weights in proptest::collection::vec(0u32..1000, 1..40), len in 0usize..20_000, seed in any::<u32>()
        ) {
            // Bytes drawn from an arbitrary skewed distribution, the shape filtered PNG rows have.
            let total: u32 = weights.iter().sum::<u32>().max(1);
            let r = noise(len * 2, seed);
            let data: Vec<u8> = r
                .chunks_exact(2)
                .map(|c| {
                    let mut x = u16::from_le_bytes([c[0], c[1]]) as u32 % total;
                    for (sym, &w) in weights.iter().enumerate() {
                        if x < w {
                            return (sym as u8).wrapping_mul(37);
                        }
                        x -= w;
                    }
                    0
                })
                .collect();
            round_trip(&data);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]
        #[test]
        fn arbitrary_data_round_trips(
            runs in proptest::collection::vec((any::<bool>(), 1usize..600, any::<u8>()), 0..20), seed in any::<u32>()
        ) {
            let mut data = Vec::new();
            for (zero, n, value) in runs {
                if zero {
                    data.extend(std::iter::repeat(0u8).take(n));
                } else if value % 3 == 0 {
                    data.extend(std::iter::repeat(value).take(n % 40));
                } else {
                    data.extend(noise(n % 64, seed ^ n as u32));
                }
            }
            round_trip(&data);
        }
    }
}
