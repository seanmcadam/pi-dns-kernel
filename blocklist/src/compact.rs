//! Sorted 64-bit domain hashes in caller-provided storage.
//!
//! The live table in the parent module is an open-addressed map of `u64`
//! slots kept at half load, double-buffered in a fixed region (32 MiB on
//! Pi 4 and Pi 5, 16 MiB on virt). One published half of the 32 MiB region
//! holds 1,048,573 names. This module is a different layout for lists that
//! do not fit there: one sorted `u64` per distinct name, 8 bytes each.
//! Seventeen million names, the deduplicated size of the list this is
//! aimed at, are 136,000,000 bytes of hashes. A second copy is the same
//! again. Those figures are `count * 8`, not a timed allocation of that
//! many names. The file form adds a 32-byte header.
//!
//! The slice is the whole table. Nothing here reads the kernel block
//! region, allocates, or answers a DNS query. The live lookup path is
//! unchanged.

use super::{feed, name_hash, normalize_into};

/// Bytes of one stored hash. A sealed table of `n` names occupies `n` times this.
pub const ENTRY_BYTES: usize = core::mem::size_of::<u64>();

/// Distinct names the sorted table is meant to hold. Tests do not allocate this.
pub const FULL_LIST_NAMES: u64 = 17_000_000;

/// File name a later stage can persist. This module does not open a file.
pub const DB_NAME: &str = "BLOCK.DB";

/// Bytes before the first hash.
pub const DB_HEADER_LEN: usize = 32;

/// Layout version stored in the header. A different value is rejected.
pub const DB_VERSION: u32 = 1;

/// Little-endian `BLKDB1` plus two NULs. The live table magic is `BLKBTH1`.
pub const DB_MAGIC: u64 = u64::from_le_bytes(*b"BLKDB1\0\0");

pub const OFF_MAGIC: usize = 0;
pub const OFF_VERSION: usize = 8;
pub const OFF_FLAGS: usize = 12;
pub const OFF_COUNT: usize = 16;
pub const OFF_CHECKSUM: usize = 24;
pub const OFF_ENTRIES: usize = 32;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const _: () = assert!(DB_HEADER_LEN == OFF_ENTRIES);
const _: () = assert!(OFF_CHECKSUM + 8 == OFF_ENTRIES);
const _: () = assert!(ENTRY_BYTES == 8);

/// Bytes of the hash array for `count` names. This is `count * 8`.
pub const fn table_bytes(count: u64) -> Option<u64> {
    count.checked_mul(ENTRY_BYTES as u64)
}

/// Bytes of a `BLOCK.DB` image: the header plus [`table_bytes`].
pub const fn file_bytes(count: u64) -> Option<u64> {
    match table_bytes(count) {
        Some(n) => n.checked_add(DB_HEADER_LEN as u64),
        None => None,
    }
}

/// Bytes occupied by `count` hashes plus the header, as a buffer length.
pub fn encoded_len(count: usize) -> Option<usize> {
    count.checked_mul(ENTRY_BYTES)?.checked_add(DB_HEADER_LEN)
}

/// Result of pushing one name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    /// The hash is in the buffer. A duplicate of an already sealed hash
    /// does not take another slot.
    Stored,
    /// [`normalize_into`] rejected the name.
    Skip,
    /// The name was not already sealed, and the buffer has no free slot.
    Full,
}

/// Fill a caller-owned hash buffer, then [`Builder::seal`] it.
///
/// Slots must hold every hash pushed since the last seal, including
/// duplicates that are still in the unsorted tail. A hash that is already
/// in the sealed prefix is not stored again. [`Builder::seal`] sorts that
/// tail and drops duplicates.
pub struct Builder<'a> {
    slots: &'a mut [u64],
    /// Sorted unique prefix. Zero until the first seal.
    sealed: usize,
    /// Prefix plus the unsorted tail.
    filled: usize,
}

impl<'a> Builder<'a> {
    pub fn new(slots: &'a mut [u64]) -> Self {
        Self {
            slots,
            sealed: 0,
            filled: 0,
        }
    }

    /// Hashes occupied, including names not yet sealed.
    pub fn filled(&self) -> usize {
        self.filled
    }

    /// Sorted unique prefix. Empty until [`Self::seal`].
    pub fn sealed(&self) -> &[u64] {
        &self.slots[..self.sealed]
    }

    /// Store `hash`. Zero is stored as 1, the same as [`name_hash`].
    /// `false` means the hash is new and the buffer is full.
    pub fn push_hash(&mut self, hash: u64) -> bool {
        let hash = if hash == 0 { 1 } else { hash };
        if self.slots[..self.sealed].binary_search(&hash).is_ok() {
            return true;
        }
        if self.filled >= self.slots.len() {
            return false;
        }
        self.slots[self.filled] = hash;
        self.filled += 1;
        true
    }

    /// Normalize `name` with [`normalize_into`] and store its hash.
    pub fn push_name(&mut self, name: &str) -> Push {
        let mut buf = [0u8; 253];
        let Some(len) = normalize_into(name, &mut buf) else {
            return Push::Skip;
        };
        let Ok(text) = core::str::from_utf8(&buf[..len]) else {
            return Push::Skip;
        };
        if self.push_hash(name_hash(text)) {
            Push::Stored
        } else {
            Push::Full
        }
    }

    /// Parse `text` with [`feed`] (hosts lines and plain domains) and store
    /// every name. `false` means a name did not fit; earlier names stay.
    pub fn push_list(&mut self, text: &str) -> bool {
        let mut fit = true;
        feed(text, |name| {
            if fit && !self.push_hash(name_hash(name)) {
                fit = false;
            }
        });
        fit
    }

    /// Sort the buffer and drop duplicate hashes. The return value is the
    /// sealed length. [`Self::sealed`] is then strictly increasing.
    pub fn seal(&mut self) -> usize {
        let keep = dedup_sorted(&mut self.slots[..self.filled]);
        self.filled = keep;
        self.sealed = keep;
        keep
    }
}

/// `true` when `entries` contains `hash`. `entries` must be a sealed table.
/// Zero is looked up as 1, matching [`Builder::push_hash`].
pub fn contains_hash(entries: &[u64], hash: u64) -> bool {
    let hash = if hash == 0 { 1 } else { hash };
    entries.binary_search(&hash).is_ok()
}

/// Normalize `name`, then binary-search its hash.
///
/// The live [`super::lookup`] hashes the bytes it is given. The DNS path
/// normalizes first. This function includes that step, so a mixed-case
/// name and a trailing dot match the same sealed hash.
pub fn contains_name(entries: &[u64], name: &str) -> bool {
    let mut buf = [0u8; 253];
    let Some(len) = normalize_into(name, &mut buf) else {
        return false;
    };
    let Ok(text) = core::str::from_utf8(&buf[..len]) else {
        return false;
    };
    contains_hash(entries, name_hash(text))
}

/// Kernel allow rule: exact match, or a dot and then `allow` at the end.
///
/// `example.com` covers `a.example.com` and `a.b.example.com`. It does not
/// cover `notexample.com` or `example.com.evil`. Comparison ignores ASCII
/// case. An empty `allow` is not special here; the caller skips it.
pub fn allow_covers(name: &[u8], allow: &[u8]) -> bool {
    if name.len() == allow.len() {
        return name.eq_ignore_ascii_case(allow);
    }
    if name.len() > allow.len() + 1
        && name[name.len() - allow.len() - 1] == b'.'
        && name[name.len() - allow.len()..].eq_ignore_ascii_case(allow)
    {
        return true;
    }
    false
}

/// `2` when a non-empty allow entry covers `name`, `1` when the sealed
/// table contains the name, `0` otherwise.
///
/// Allow is checked first, so an allow entry wins over a block hit. A
/// blocked parent does not cover a child: the table stores the names that
/// were listed, and a lookup hashes the query itself. A name [`normalize_into`]
/// rejects is `0`, including when an allow entry would have matched the raw
/// text. That is the same order as the kernel lookup syscall.
pub fn classify(entries: &[u64], name: &str, allow: &[&[u8]]) -> u8 {
    let mut buf = [0u8; 253];
    let Some(len) = normalize_into(name, &mut buf) else {
        return 0;
    };
    let bytes = &buf[..len];
    let mut i = 0;
    while i < allow.len() {
        if !allow[i].is_empty() && allow_covers(bytes, allow[i]) {
            return 2;
        }
        i += 1;
    }
    let Ok(text) = core::str::from_utf8(bytes) else {
        return 0;
    };
    if contains_hash(entries, name_hash(text)) {
        1
    } else {
        0
    }
}

/// Why [`decode`] refused a buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbError {
    /// Fewer than [`DB_HEADER_LEN`] bytes.
    Short,
    /// Magic is not [`DB_MAGIC`].
    Magic,
    /// Version is not [`DB_VERSION`].
    Version,
    /// The flags word is not zero.
    Flags,
    /// `count` does not match the buffer length.
    Length,
    /// FNV-1a of the header fields and the hashes does not match.
    Checksum,
    /// A hash is zero, duplicated, or not strictly increasing.
    Order,
    /// The destination slice is shorter than `count`.
    Capacity,
}

/// Write a `BLOCK.DB` image of a sealed table. `None` means `entries` is
/// not strictly increasing, a hash is zero, or `out` is shorter than
/// [`encoded_len`]. A refused call leaves `out` unchanged.
pub fn encode(entries: &[u64], out: &mut [u8]) -> Option<usize> {
    if !in_order(entries) {
        return None;
    }
    let total = encoded_len(entries.len())?;
    if out.len() < total {
        return None;
    }
    let mut at = OFF_ENTRIES;
    for entry in entries {
        out[at..at + ENTRY_BYTES].copy_from_slice(&entry.to_le_bytes());
        at += ENTRY_BYTES;
    }
    let sum = checksum_parts(entries.len() as u64, &out[OFF_ENTRIES..at]);
    out[OFF_MAGIC..OFF_MAGIC + 8].copy_from_slice(&DB_MAGIC.to_le_bytes());
    out[OFF_VERSION..OFF_VERSION + 4].copy_from_slice(&DB_VERSION.to_le_bytes());
    out[OFF_FLAGS..OFF_FLAGS + 4].copy_from_slice(&0u32.to_le_bytes());
    out[OFF_COUNT..OFF_COUNT + 8].copy_from_slice(&(entries.len() as u64).to_le_bytes());
    out[OFF_CHECKSUM..OFF_CHECKSUM + 8].copy_from_slice(&sum.to_le_bytes());
    Some(total)
}

/// Check a `BLOCK.DB` image and copy its hashes into `slots`.
///
/// The copy happens only after the header, the checksum, and the hash
/// order have all been accepted. `slots` is left unchanged on error.
pub fn decode(input: &[u8], slots: &mut [u64]) -> Result<usize, DbError> {
    if input.len() < DB_HEADER_LEN {
        return Err(DbError::Short);
    }
    let magic = read_u64(&input[OFF_MAGIC..OFF_MAGIC + 8]);
    if magic != DB_MAGIC {
        return Err(DbError::Magic);
    }
    let version = read_u32(&input[OFF_VERSION..OFF_VERSION + 4]);
    if version != DB_VERSION {
        return Err(DbError::Version);
    }
    let flags = read_u32(&input[OFF_FLAGS..OFF_FLAGS + 4]);
    if flags != 0 {
        return Err(DbError::Flags);
    }
    let count_u = read_u64(&input[OFF_COUNT..OFF_COUNT + 8]);
    let count = usize::try_from(count_u).map_err(|_| DbError::Length)?;
    let body = count.checked_mul(ENTRY_BYTES).ok_or(DbError::Length)?;
    let total = body.checked_add(DB_HEADER_LEN).ok_or(DbError::Length)?;
    if input.len() != total {
        return Err(DbError::Length);
    }
    let bytes = &input[OFF_ENTRIES..];
    let stored = read_u64(&input[OFF_CHECKSUM..OFF_CHECKSUM + 8]);
    if stored != checksum_parts(count_u, bytes) {
        return Err(DbError::Checksum);
    }
    if !bytes_in_order(bytes) {
        return Err(DbError::Order);
    }
    if slots.len() < count {
        return Err(DbError::Capacity);
    }
    let mut i = 0;
    while i < count {
        let at = i * ENTRY_BYTES;
        slots[i] = read_u64(&bytes[at..at + ENTRY_BYTES]);
        i += 1;
    }
    Ok(count)
}

fn dedup_sorted(slots: &mut [u64]) -> usize {
    if slots.is_empty() {
        return 0;
    }
    // In-place. `sort` would allocate a merge buffer; this must not.
    slots.sort_unstable();
    let mut keep = 1usize;
    let mut read = 1usize;
    while read < slots.len() {
        if slots[read] != slots[keep - 1] {
            slots[keep] = slots[read];
            keep += 1;
        }
        read += 1;
    }
    let mut i = keep;
    while i < slots.len() {
        slots[i] = 0;
        i += 1;
    }
    keep
}

fn in_order(entries: &[u64]) -> bool {
    let mut i = 0;
    let mut prev = 0u64;
    while i < entries.len() {
        let hash = entries[i];
        if hash == 0 || (i > 0 && hash <= prev) {
            return false;
        }
        prev = hash;
        i += 1;
    }
    true
}

fn bytes_in_order(body: &[u8]) -> bool {
    let mut i = 0;
    let mut prev = 0u64;
    let mut seen = false;
    while i + ENTRY_BYTES <= body.len() {
        let hash = read_u64(&body[i..i + ENTRY_BYTES]);
        if hash == 0 || (seen && hash <= prev) {
            return false;
        }
        prev = hash;
        seen = true;
        i += ENTRY_BYTES;
    }
    true
}

/// FNV-1a 64 of version, flags (always 0), count, then the hash bytes.
fn checksum_parts(count: u64, body: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    hash = fnv_feed(hash, &DB_VERSION.to_le_bytes());
    hash = fnv_feed(hash, &0u32.to_le_bytes());
    hash = fnv_feed(hash, &count.to_le_bytes());
    fnv_feed(hash, body)
}

fn fnv_feed(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn read_u32(bytes: &[u8]) -> u32 {
    let mut buf = [0u8; 4];
    buf.copy_from_slice(bytes);
    u32::from_le_bytes(buf)
}

fn read_u64(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(bytes);
    u64::from_le_bytes(buf)
}

#[cfg(test)]
mod tests {
    use super::super::{
        begin, commit, feed, fnv1a64, insert, lookup, name_hash, normalize_into, pair_half_mut,
        pair_inactive, PAIR_HEAD,
    };
    use super::*;

    fn aligned(bytes: usize) -> (std::vec::Vec<u8>, usize) {
        let mut buf = std::vec![0u8; bytes + 16];
        let addr = buf.as_mut_ptr() as usize;
        let aligned = (addr + 7) & !7;
        (buf, aligned - addr)
    }

    fn live_hit(region: &[u8], query: &str) -> bool {
        let mut buf = [0u8; 253];
        let Some(len) = normalize_into(query, &mut buf) else {
            return false;
        };
        let Ok(text) = core::str::from_utf8(&buf[..len]) else {
            return false;
        };
        lookup(region, text)
    }

    /// Same half-load cap as the live pair: header, then slots kept at 50%.
    fn live_pair_cap(region_len: usize) -> usize {
        const HALF_HEAD: usize = 32;
        if region_len < PAIR_HEAD + (HALF_HEAD + 8) * 2 {
            return 0;
        }
        let half = ((region_len - PAIR_HEAD) / 2) & !7;
        if half < HALF_HEAD + 8 {
            return 0;
        }
        let slots = (half - HALF_HEAD) / 8;
        slots / 2
    }

    #[test]
    fn insert_dedup_and_sorted_order() {
        let mut slots = [0u64; 8];
        let mut builder = Builder::new(&mut slots);
        assert!(builder.sealed().is_empty());
        assert_eq!(builder.push_hash(5), true);
        assert_eq!(builder.push_hash(1), true);
        assert_eq!(builder.push_hash(5), true);
        assert_eq!(builder.push_hash(3), true);
        assert_eq!(builder.push_hash(0), true);
        assert_eq!(builder.push_name("not a domain"), Push::Skip);
        assert_eq!(builder.push_name("Ads.Example."), Push::Stored);
        assert_eq!(builder.filled(), 6);
        // 5 and 0 collapse (0 is stored as 1), leaving 1, 3, 5, and the name.
        let n = builder.seal();
        assert_eq!(n, 4);
        assert!(builder.sealed().windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(builder.sealed()[0], 1);
        assert!(contains_hash(builder.sealed(), 0));
        assert!(contains_hash(builder.sealed(), 1));
        assert!(contains_hash(builder.sealed(), 3));
        assert!(contains_hash(builder.sealed(), 5));
        assert!(contains_name(builder.sealed(), "ADS.EXAMPLE"));
        assert!(!contains_name(builder.sealed(), "missing.example"));
        let again = builder.push_name("ads.example");
        assert_eq!(again, Push::Stored);
        assert_eq!(builder.filled(), n);
        assert_eq!(builder.seal(), n);
    }

    #[test]
    fn a_full_buffer_keeps_the_names_already_stored() {
        let mut slots = [0u64; 1];
        let mut builder = Builder::new(&mut slots);
        assert_eq!(builder.push_name("one.example"), Push::Stored);
        assert_eq!(builder.push_name("two.example"), Push::Full);
        assert!(!builder.push_list("three.example\n"));
        assert_eq!(builder.seal(), 1);
        assert!(contains_name(builder.sealed(), "one.example"));
        assert!(!contains_name(builder.sealed(), "two.example"));
        assert_eq!(builder.push_name("one.example"), Push::Stored);
        assert_eq!(builder.filled(), 1);
        assert_eq!(builder.push_name("two.example"), Push::Full);
    }

    #[test]
    fn hits_match_the_live_table_including_parents() {
        let text = "\
# comment\r
0.0.0.0 Ads.Example.com extra.test
127.0.0.1 localhost
255.255.255.255 sink.example
::1 bad.example.
::0 also.example
0 zero.example
plain.example.com
not a domain line
1.2.3.4
example.com
";
        let len = 32 + 4096;
        let (mut buf, offset) = aligned(len);
        {
            let region = &mut buf[offset..offset + len];
            assert!(begin(region));
            let mut missed = false;
            feed(text, |name| {
                if !insert(region, name_hash(name)) {
                    missed = true;
                }
            });
            assert!(!missed);
            commit(region);
        }
        let mut slots = [0u64; 64];
        let n = {
            let mut builder = Builder::new(&mut slots);
            assert!(builder.push_list(text));
            builder.seal()
        };
        let entries = &slots[..n];
        let region = &buf[offset..offset + len];
        let queries = [
            "ads.example.com",
            "ADS.EXAMPLE.COM.",
            "extra.test",
            "localhost",
            "sink.example",
            "bad.example",
            "also.example",
            "zero.example",
            "plain.example.com",
            "example.com",
            "www.example.com",
            "a.b.example.com",
            "notexample.com",
            "example.com.evil",
            "1.2.3.4",
            "not a domain",
            "",
        ];
        for query in queries {
            assert_eq!(
                contains_name(entries, query),
                live_hit(region, query),
                "{query}"
            );
        }
        assert!(contains_name(entries, "example.com"));
        assert!(!contains_name(entries, "www.example.com"));
        assert!(!live_hit(region, "www.example.com"));
        assert!(live_hit(region, "ads.example.com"));
    }

    #[test]
    fn allow_parent_wins_over_a_block() {
        let mut slots = [0u64; 8];
        let n = {
            let mut builder = Builder::new(&mut slots);
            assert!(builder.push_list("example.com\nads.example.com\n"));
            builder.seal()
        };
        let entries = &slots[..n];
        let allow_parent: [&[u8]; 1] = [b"example.com"];
        let allow_other: [&[u8]; 1] = [b"ok.example"];
        let allow_empty: [&[u8]; 1] = [b""];
        assert_eq!(classify(entries, "www.example.com", &[]), 0);
        assert_eq!(classify(entries, "ads.example.com", &[]), 1);
        assert_eq!(classify(entries, "ADS.example.com", &allow_parent), 2);
        assert_eq!(classify(entries, "example.com", &allow_parent), 2);
        assert_eq!(classify(entries, "a.b.example.com", &allow_parent), 2);
        assert_eq!(classify(entries, "notexample.com", &allow_parent), 0);
        assert_eq!(classify(entries, "example.com.evil", &allow_parent), 0);
        assert_eq!(classify(entries, "notok.example", &allow_other), 0);
        assert_eq!(classify(entries, "www.ok.example", &allow_other), 2);
        // An empty allow entry does not cover the name, so the block still hits.
        assert_eq!(classify(entries, "example.com.", &allow_empty), 1);
        assert_eq!(classify(entries, "other.example", &allow_empty), 0);
        assert_eq!(classify(entries, "not a domain", &allow_parent), 0);
        assert_eq!(classify(entries, "1.2.3.4", &allow_parent), 0);
        assert!(allow_covers(b"Ads.Example.COM", b"example.com"));
        assert!(allow_covers(b"example.com", b"Example.COM"));
        assert!(!allow_covers(b"notexample.com", b"example.com"));
        assert!(!allow_covers(b"example.com.evil", b"example.com"));
        assert!(allow_covers(b"www.localhost", b"localhost"));
        assert!(!allow_covers(b"notlocalhost", b"localhost"));
    }

    #[test]
    fn serialization_round_trip() {
        let mut slots = [0u64; 16];
        let n = {
            let mut builder = Builder::new(&mut slots);
            assert_eq!(builder.push_name("zeta.example"), Push::Stored);
            assert_eq!(builder.push_name("alpha.example"), Push::Stored);
            assert_eq!(builder.push_name("ALPHA.example."), Push::Stored);
            assert!(builder.push_list("0.0.0.0 mid.example\n"));
            builder.seal()
        };
        assert_eq!(n, 3);
        let entries = &slots[..n];
        let mut file = [0u8; 128];
        let wrote = encode(entries, &mut file).unwrap();
        assert_eq!(wrote, encoded_len(n).unwrap());
        assert_eq!(file_bytes(n as u64).unwrap() as usize, wrote);
        assert_eq!(&file[..8], b"BLKDB1\0\0");
        assert_eq!(read_u32(&file[OFF_VERSION..OFF_VERSION + 4]), DB_VERSION);
        assert_eq!(read_u64(&file[OFF_COUNT..OFF_COUNT + 8]), n as u64);
        let mut raw = std::vec::Vec::new();
        raw.extend_from_slice(&DB_VERSION.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(n as u64).to_le_bytes());
        raw.extend_from_slice(&file[OFF_ENTRIES..wrote]);
        assert_eq!(
            read_u64(&file[OFF_CHECKSUM..OFF_CHECKSUM + 8]),
            fnv1a64(&raw)
        );
        let mut got = [0u64; 8];
        let mut shifted = std::vec![0u8; wrote + 1];
        shifted[1..1 + wrote].copy_from_slice(&file[..wrote]);
        assert_eq!(decode(&shifted[1..1 + wrote], &mut got), Ok(n));
        assert_eq!(&got[..n], entries);
        assert!(contains_name(&got[..n], "alpha.example"));
        assert!(contains_name(&got[..n], "mid.example"));
        assert!(!contains_name(&got[..n], "missing.example"));
        let mut empty_out = [0u8; 32];
        assert_eq!(encode(&[], &mut empty_out), Some(32));
        let mut none = [9u64; 1];
        assert_eq!(decode(&empty_out, &mut none), Ok(0));
        assert_eq!(none[0], 9);
    }

    #[test]
    fn corrupt_header_and_checksum_are_rejected() {
        let entries = {
            let mut slots = [0u64; 4];
            let n = {
                let mut builder = Builder::new(&mut slots);
                assert_eq!(builder.push_hash(2), true);
                assert_eq!(builder.push_hash(9), true);
                builder.seal()
            };
            let mut out = [0u8; 64];
            let n = encode(&slots[..n], &mut out).unwrap();
            (slots, out, n)
        };
        let (good_slots, good, len) = entries;
        let mut dest = [0u64; 4];
        assert_eq!(decode(&good[..len], &mut dest), Ok(2));

        assert_eq!(decode(&[], &mut dest), Err(DbError::Short));
        assert_eq!(decode(&[0u8; 31], &mut dest), Err(DbError::Short));

        let mut bad = good;
        bad[0] ^= 0xff;
        assert_eq!(decode(&bad[..len], &mut dest), Err(DbError::Magic));

        let mut bad = good;
        bad[OFF_VERSION] = 99;
        assert_eq!(decode(&bad[..len], &mut dest), Err(DbError::Version));

        let mut bad = good;
        bad[OFF_FLAGS] = 1;
        assert_eq!(decode(&bad[..len], &mut dest), Err(DbError::Flags));

        let mut bad = good;
        bad[len - 1] ^= 0xff;
        assert_eq!(decode(&bad[..len], &mut dest), Err(DbError::Checksum));

        let mut bad = good[..len].to_vec();
        bad.push(0);
        assert_eq!(decode(&bad, &mut dest), Err(DbError::Length));
        assert_eq!(decode(&good[..len - 1], &mut dest), Err(DbError::Length));

        let mut bad = good;
        bad[OFF_COUNT..OFF_COUNT + 8].copy_from_slice(&5u64.to_le_bytes());
        assert_eq!(decode(&bad[..len], &mut dest), Err(DbError::Length));

        let mut swapped = [0u8; 48];
        let body = [9u64, 2u64];
        let mut at = OFF_ENTRIES;
        for hash in body {
            swapped[at..at + 8].copy_from_slice(&hash.to_le_bytes());
            at += 8;
        }
        let sum = checksum_parts(2, &swapped[OFF_ENTRIES..at]);
        swapped[OFF_MAGIC..8].copy_from_slice(&DB_MAGIC.to_le_bytes());
        swapped[OFF_VERSION..OFF_VERSION + 4].copy_from_slice(&DB_VERSION.to_le_bytes());
        swapped[OFF_COUNT..OFF_COUNT + 8].copy_from_slice(&2u64.to_le_bytes());
        swapped[OFF_CHECKSUM..OFF_CHECKSUM + 8].copy_from_slice(&sum.to_le_bytes());
        dest = [7u64; 4];
        assert_eq!(decode(&swapped[..at], &mut dest), Err(DbError::Order));
        assert_eq!(dest, [7u64; 4]);

        let mut zeroed = swapped;
        zeroed[OFF_ENTRIES..OFF_ENTRIES + 8].copy_from_slice(&0u64.to_le_bytes());
        zeroed[OFF_ENTRIES + 8..OFF_ENTRIES + 16].copy_from_slice(&2u64.to_le_bytes());
        let sum = checksum_parts(2, &zeroed[OFF_ENTRIES..at]);
        zeroed[OFF_CHECKSUM..OFF_CHECKSUM + 8].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(decode(&zeroed[..at], &mut dest), Err(DbError::Order));

        let mut tiny = [0u64; 0];
        assert_eq!(decode(&good[..len], &mut tiny), Err(DbError::Capacity));

        let mut dirty = [0xAAu8; 64];
        assert!(encode(&[5, 1], &mut dirty).is_none());
        assert!(dirty.iter().all(|byte| *byte == 0xAA));
        assert!(encode(&good_slots[..1], &mut [0u8; 16]).is_none());
    }

    #[test]
    fn measured_bytes_per_entry_is_eight() {
        const N: usize = 4096;
        // One extra slot for each repeated name, which stays until seal.
        let mut slots = std::vec![0u64; N + N / 17 + 1];
        let n = {
            let mut builder = Builder::new(&mut slots);
            let mut i = N;
            while i > 0 {
                i -= 1;
                let name = format!("h{i}.example");
                assert_eq!(builder.push_name(&name), Push::Stored);
                if i % 17 == 0 {
                    assert_eq!(builder.push_name(&name), Push::Stored);
                }
            }
            assert!(builder.filled() > N);
            builder.seal()
        };
        assert_eq!(n, N);
        let entries = &slots[..n];
        assert!(entries.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(contains_name(entries, "h0.example"));
        assert!(contains_name(entries, "h4095.example"));
        assert!(!contains_name(entries, "h4096.example"));
        let used = n * core::mem::size_of::<u64>();
        assert_eq!(used, n * ENTRY_BYTES);
        assert_eq!(table_bytes(n as u64).unwrap(), used as u64);
        let mut file = std::vec![0u8; file_bytes(n as u64).unwrap() as usize];
        let wrote = encode(entries, &mut file).unwrap();
        assert_eq!(wrote - DB_HEADER_LEN, used);
        let mut back = std::vec![0u64; n];
        assert_eq!(decode(&file[..wrote], &mut back), Ok(n));
        assert_eq!(&back[..], entries);
    }

    #[test]
    fn seventeen_million_names_are_136_megabytes() {
        // Computed from the entry size. This test does not allocate them.
        let hashes = table_bytes(FULL_LIST_NAMES).unwrap();
        assert_eq!(hashes, 136_000_000);
        assert_eq!(file_bytes(FULL_LIST_NAMES).unwrap(), 136_000_032);
        assert_eq!(hashes.checked_mul(2).unwrap(), 272_000_000);
        let pi = 32 * 1024 * 1024;
        let virt = 16 * 1024 * 1024;
        assert_eq!(live_pair_cap(pi), 1_048_573);
        assert_eq!(live_pair_cap(virt), 524_285);
        assert_eq!(pi / live_pair_cap(pi), 32);
        assert!(hashes > pi as u64);
        assert!(FULL_LIST_NAMES > live_pair_cap(pi) as u64);

        let half = 32 + 64;
        let bytes = PAIR_HEAD + half * 2;
        assert_eq!(live_pair_cap(bytes), 4);
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        let inactive = pair_inactive(region);
        let half = pair_half_mut(region, inactive).unwrap();
        assert!(begin(half));
        let mut added = 0;
        let mut i = 0;
        while i < 20 {
            let name = format!("n{i}.example");
            if insert(half, name_hash(&name)) {
                added += 1;
            }
            i += 1;
        }
        assert_eq!(added, 4);
    }

    #[test]
    fn magic_is_not_the_live_table_magic() {
        assert_eq!(&DB_MAGIC.to_le_bytes(), b"BLKDB1\0\0");
        assert_eq!(DB_NAME, "BLOCK.DB");
        assert_ne!(DB_MAGIC, super::super::MAGIC);
    }
}
