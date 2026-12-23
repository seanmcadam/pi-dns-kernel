//! Sorted 64-bit domain hashes in caller-provided storage.
//!
//! One name is one `u64`, 8 bytes. Seventeen million distinct names, the
//! deduplicated size this is aimed at, are 136,000,000 bytes. A second
//! copy, so a rebuild can finish before lookups switch, is the same again.
//! Those figures are `count * 8`, not a timed allocation of that many names.
//! The file form adds a 32-byte header.
//!
//! The kernel keeps two separately allocated arrays and answers DNS from
//! the published one. Sealing is resumable, so one call does not sort the
//! whole table. Nothing here allocates, maps RAM, or opens `BLOCK.DB`.
//!
//! `BLOCK.DB` is that image on the card. [`encode`] writes it and [`decode`]
//! reads it back. The kernel streams the same bytes: [`parse_header`],
//! [`checksum_start`] / [`checksum_feed`], and [`scan_hashes`]. A bad header,
//! length, checksum, or hash order is not a table.
//!
//! On-disk header, 32 bytes, little-endian:
//!
//! | Offset | Field |
//! | --- | --- |
//! | 0 | magic `BLKDB1` plus two NULs ([`DB_MAGIC`]) |
//! | 8 | version `u32`, must be [`DB_VERSION`] (1) |
//! | 12 | flags `u32`, must be 0 |
//! | 16 | count `u64`, number of hashes |
//! | 24 | checksum `u64`, FNV-1a 64 of the version, the flags, the count, and the hash bytes |
//!
//! The hashes follow at offset 32. Each is a little-endian `u64`, non-zero,
//! and strictly increasing. The file length is 32 plus `count * 8`.

use core::sync::atomic::{AtomicU64, Ordering};

use super::{fail_open, feed, name_hash, normalize_into};

/// Bytes of one stored hash. A sealed table of `n` names occupies `n` times this.
pub const ENTRY_BYTES: usize = core::mem::size_of::<u64>();

/// Distinct names the sorted table is meant to hold. Tests do not allocate this.
pub const FULL_LIST_NAMES: u64 = 17_000_000;

/// File name of the compiled table. This module does not open a file.
pub const DB_NAME: &str = "BLOCK.DB";

/// Bytes before the first hash.
pub const DB_HEADER_LEN: usize = 32;

/// Layout version stored in the header. A different value is rejected.
pub const DB_VERSION: u32 = 1;

/// Little-endian `BLKDB1` plus two NULs. Not [`HALF_MAGIC`].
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

    /// Parse `text` with [`feed`] (hosts lines, plain domains, `||domain^`) and store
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
/// The DNS path normalizes before hashing. This function includes that
/// step, so a mixed-case name and a trailing dot match the same sealed hash.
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

/// `count` and checksum from a header [`parse_header`] accepted.
///
/// The hash bytes are not checked yet. [`scan_hashes`] and
/// [`checksum_feed`] do that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DbHeader {
    pub count: u64,
    pub checksum: u64,
}

/// Check the 32-byte header against `file_len`.
///
/// `file_len` must be 32 plus `count * 8`. A longer or shorter file is
/// [`DbError::Length`], including a truncated image whose header still
/// fits. The checksum and the hash order are not read here.
pub fn parse_header(header: &[u8], file_len: u64) -> Result<DbHeader, DbError> {
    if header.len() < DB_HEADER_LEN || file_len < DB_HEADER_LEN as u64 {
        return Err(DbError::Short);
    }
    let magic = read_u64(&header[OFF_MAGIC..OFF_MAGIC + 8]);
    if magic != DB_MAGIC {
        return Err(DbError::Magic);
    }
    let version = read_u32(&header[OFF_VERSION..OFF_VERSION + 4]);
    if version != DB_VERSION {
        return Err(DbError::Version);
    }
    let flags = read_u32(&header[OFF_FLAGS..OFF_FLAGS + 4]);
    if flags != 0 {
        return Err(DbError::Flags);
    }
    let count = read_u64(&header[OFF_COUNT..OFF_COUNT + 8]);
    let body = count
        .checked_mul(ENTRY_BYTES as u64)
        .ok_or(DbError::Length)?;
    let total = body
        .checked_add(DB_HEADER_LEN as u64)
        .ok_or(DbError::Length)?;
    if file_len != total {
        return Err(DbError::Length);
    }
    let checksum = read_u64(&header[OFF_CHECKSUM..OFF_CHECKSUM + 8]);
    Ok(DbHeader { count, checksum })
}

/// Write the 32-byte header. `out` shorter than [`DB_HEADER_LEN`] is left
/// unchanged. The caller has already hashed the body with [`checksum_start`].
pub fn write_header(out: &mut [u8], count: u64, checksum: u64) {
    if out.len() < DB_HEADER_LEN {
        return;
    }
    out[OFF_MAGIC..OFF_MAGIC + 8].copy_from_slice(&DB_MAGIC.to_le_bytes());
    out[OFF_VERSION..OFF_VERSION + 4].copy_from_slice(&DB_VERSION.to_le_bytes());
    out[OFF_FLAGS..OFF_FLAGS + 4].copy_from_slice(&0u32.to_le_bytes());
    out[OFF_COUNT..OFF_COUNT + 8].copy_from_slice(&count.to_le_bytes());
    out[OFF_CHECKSUM..OFF_CHECKSUM + 8].copy_from_slice(&checksum.to_le_bytes());
}

/// FNV-1a 64 over the version, the flags (always 0), and `count`.
/// Feed the little-endian hash bytes with [`checksum_feed`].
pub fn checksum_start(count: u64) -> u64 {
    let mut hash = FNV_OFFSET;
    hash = fnv_feed(hash, &DB_VERSION.to_le_bytes());
    hash = fnv_feed(hash, &0u32.to_le_bytes());
    fnv_feed(hash, &count.to_le_bytes())
}

/// Continue a [`checksum_start`] hash over the next hash bytes.
pub fn checksum_feed(hash: u64, bytes: &[u8]) -> u64 {
    fnv_feed(hash, bytes)
}

/// Continue an order check over little-endian hashes.
///
/// `seen == 0` means `prev` is unused. Each hash must be non-zero and
/// greater than the previous one. `bytes` must be a multiple of 8. The
/// return value is the new `(prev, seen)`.
pub fn scan_hashes(bytes: &[u8], prev: u64, seen: u64) -> Result<(u64, u64), DbError> {
    if !bytes.len().is_multiple_of(ENTRY_BYTES) {
        return Err(DbError::Length);
    }
    let mut prev = prev;
    let mut seen = seen;
    let mut i = 0;
    while i < bytes.len() {
        let hash = read_u64(&bytes[i..i + ENTRY_BYTES]);
        if hash == 0 || (seen > 0 && hash <= prev) {
            return Err(DbError::Order);
        }
        prev = hash;
        seen += 1;
        i += ENTRY_BYTES;
    }
    Ok((prev, seen))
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
    let mut sum = checksum_start(entries.len() as u64);
    for entry in entries {
        let bytes = entry.to_le_bytes();
        out[at..at + ENTRY_BYTES].copy_from_slice(&bytes);
        sum = checksum_feed(sum, &bytes);
        at += ENTRY_BYTES;
    }
    write_header(out, entries.len() as u64, sum);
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
    let header = parse_header(input, input.len() as u64)?;
    let count = usize::try_from(header.count).map_err(|_| DbError::Length)?;
    let bytes = &input[OFF_ENTRIES..];
    if checksum_feed(checksum_start(header.count), bytes) != header.checksum {
        return Err(DbError::Checksum);
    }
    let (end_prev, seen) = scan_hashes(bytes, 0, 0)?;
    let _ = end_prev;
    if seen != header.count {
        return Err(DbError::Length);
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

/// FNV-1a 64 of version, flags (always 0), count, then the hash bytes.
#[cfg(test)]
fn checksum_parts(count: u64, body: &[u8]) -> u64 {
    checksum_feed(checksum_start(count), body)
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

/// Bytes before the two halves. The word is the active index, 0 or 1.
pub const LIVE_HEAD: usize = 8;

/// Bytes at the front of one half: magic, generation, count, seal cursor.
pub const HALF_HEAD: usize = 32;

/// Heap steps one [`live_seal`] call will take. The owner polls between calls.
pub const SEAL_OPS: usize = 32 * 1024;

/// Little-endian `BLKHS1` plus two NULs. Not [`DB_MAGIC`].
pub const HALF_MAGIC: u64 = u64::from_le_bytes(*b"BLKHS1\0\0");

/// MMU block. [`region_bytes`] rounds a pair up to this. The live halves
/// are allocated to the list size; this figure is the two-copy ceiling
/// those lists were previously reserved against.
pub const REGION_ALIGN: u64 = 2 * 1024 * 1024;

const PHASE_APPEND: u32 = 0;
const PHASE_HEAPIFY: u32 = 1;
const PHASE_EXTRACT: u32 = 2;
const PHASE_DEDUP: u32 = 3;
const PHASE_SEALED: u32 = 4;

const _: () = assert!(LIVE_HEAD == 8);
const _: () = assert!(HALF_HEAD == 32);
const _: () = assert!(REGION_ALIGN == 0x20_0000);

/// Bytes of one half that can hold `names` hashes. At least one slot, so
/// an empty published half still has a header the lookup path can read.
pub fn half_bytes(names: usize) -> Option<usize> {
    let names = names.max(1);
    HALF_HEAD.checked_add(names.checked_mul(ENTRY_BYTES)?)
}

/// Slots in one allocated half.
pub fn half_slots(half_len: usize) -> usize {
    half_len.saturating_sub(HALF_HEAD) / ENTRY_BYTES
}

/// Bytes for two halves that can each hold `names` hashes, rounded up to
/// [`REGION_ALIGN`]. This is the two-copy size, not a linker reservation.
pub const fn region_bytes(names: u64) -> Option<u64> {
    let hashes = match names.checked_mul(ENTRY_BYTES as u64) {
        Some(n) => n,
        None => return None,
    };
    let body = match (HALF_HEAD as u64).checked_add(hashes) {
        Some(n) => n,
        None => return None,
    };
    let pair = match body.checked_mul(2) {
        Some(n) => n,
        None => return None,
    };
    let raw = match (LIVE_HEAD as u64).checked_add(pair) {
        Some(n) => n,
        None => return None,
    };
    let rounded = match raw.checked_add(REGION_ALIGN - 1) {
        Some(n) => n / REGION_ALIGN * REGION_ALIGN,
        None => return None,
    };
    Some(rounded)
}

/// Names one half of a region of `region_len` bytes can hold.
pub fn live_slots(region_len: usize) -> usize {
    match half_len(region_len) {
        Some(half) => half.saturating_sub(HALF_HEAD) / ENTRY_BYTES,
        None => 0,
    }
}

/// Index of the half a rebuild should fill.
pub fn live_inactive(region: &[u8]) -> u64 {
    1 - load_active(region)
}

pub fn live_half(region: &[u8], index: u64) -> Option<&[u8]> {
    let half = half_len(region.len())?;
    let start = LIVE_HEAD + (index as usize & 1) * half;
    region.get(start..start + half)
}

pub fn live_half_mut(region: &mut [u8], index: u64) -> Option<&mut [u8]> {
    let half = half_len(region.len())?;
    let start = LIVE_HEAD + (index as usize & 1) * half;
    region.get_mut(start..start + half)
}

/// Generation of one half. `0` means the magic is absent or the half was
/// unpublished. An odd value means a rebuild owns the half.
pub fn live_generation(half: &[u8]) -> u64 {
    if load_u64(half, 0) != HALF_MAGIC {
        return 0;
    }
    load_u64(half, 8)
}

/// Mark `half` as the rebuild target and drop its count. The other half
/// is not touched. The generation becomes odd, so a lookup of this half
/// fails open until [`live_publish`].
pub fn live_open(half: &mut [u8]) -> bool {
    if half.len() < HALF_HEAD + ENTRY_BYTES || !(half.as_ptr() as usize).is_multiple_of(8) {
        return false;
    }
    let prev = live_generation(half);
    let next = prev.wrapping_add(1) | 1;
    store_u64(half, 0, HALF_MAGIC);
    store_u64(half, 8, next);
    store_u64(half, 16, 0);
    store_u64(half, 24, pack_phase(PHASE_APPEND, 0));
    true
}

/// Append `hash` to an open half. Zero is stored as 1, matching [`name_hash`].
/// `false` means the half is not open or it has no free slot.
pub fn live_append(half: &mut [u8], hash: u64) -> bool {
    if live_generation(half).is_multiple_of(2) || phase_of(load_u64(half, 24)) != PHASE_APPEND {
        return false;
    }
    let hash = if hash == 0 { 1 } else { hash };
    let count = load_u64(half, 16) as usize;
    let cap = slot_cap(half);
    if count >= cap || u32::try_from(count).is_err() {
        return false;
    }
    let ptr = half.as_mut_ptr();
    unsafe {
        ptr.add(HALF_HEAD)
            .cast::<u64>()
            .add(count)
            .write_volatile(hash);
    }
    store_u64(half, 16, (count + 1) as u64);
    true
}

/// Advance the sort of an open half by at most `ops` steps.
///
/// `true` means the half is sorted and duplicate hashes are gone. A later
/// call on a sealed or published half does not reshuffle it.
pub fn live_seal(half: &mut [u8], ops: usize) -> bool {
    if live_generation(half).is_multiple_of(2) {
        return true;
    }
    let cap = slot_cap(half);
    let aux = load_u64(half, 24);
    let mut phase = phase_of(aux);
    let mut cursor = cursor_of(aux);
    let stored = load_u64(half, 16);
    let (mut count, mut keep) = if phase == PHASE_DEDUP {
        ((stored >> 32) as usize, stored as u32)
    } else {
        (stored as usize, 1)
    };
    if count > cap || u32::try_from(count).is_err() {
        store_u64(half, 16, 0);
        store_u64(half, 24, pack_phase(PHASE_SEALED, 0));
        return true;
    }
    if phase == PHASE_SEALED {
        return true;
    }
    let state = {
        let slots = unsafe {
            core::slice::from_raw_parts_mut(half.as_mut_ptr().add(HALF_HEAD).cast::<u64>(), cap)
        };
        seal_slots(slots, count, phase, keep, cursor, ops)
    };
    phase = state.0;
    keep = state.1;
    cursor = state.2;
    count = state.3;
    if phase == PHASE_DEDUP {
        store_u64(half, 16, ((count as u64) << 32) | u64::from(keep));
    } else {
        store_u64(half, 16, count as u64);
    }
    store_u64(half, 24, pack_phase(phase, cursor));
    phase == PHASE_SEALED
}

/// Make an odd, sealed generation even. A half that is still sorting is
/// left alone, so a lookup cannot observe an unsorted array.
pub fn live_publish(half: &mut [u8]) {
    let gen = live_generation(half);
    if gen == 0 || gen.is_multiple_of(2) {
        return;
    }
    if phase_of(load_u64(half, 24)) != PHASE_SEALED {
        return;
    }
    store_u64(half, 8, gen + 1);
}

pub fn live_set_active(region: &mut [u8], index: u64) {
    if region.len() < LIVE_HEAD || !(region.as_ptr() as usize).is_multiple_of(8) {
        return;
    }
    unsafe {
        (*region.as_mut_ptr().cast::<AtomicU64>()).store(index & 1, Ordering::Release);
    }
}

/// `true` when the published half contains `hash`. A flip or an unpublish
/// during the probe fails open.
pub fn live_contains(region: &[u8], hash: u64) -> bool {
    let active = load_active(region);
    let Some(half) = live_half(region, active) else {
        return false;
    };
    let hit = live_contains_half(half, hash);
    if load_active(region) != active {
        return false;
    }
    hit
}

/// `true` when this published half contains `hash`. An unpublished or
/// odd generation fails open. The caller rechecks the active index.
pub fn live_contains_half(half: &[u8], hash: u64) -> bool {
    let before = live_generation(half);
    if before == 0 || !before.is_multiple_of(2) {
        return false;
    }
    let n = load_u64(half, 16) as usize;
    let Some(slots) = slots_ref(half, n) else {
        return false;
    };
    let hit = contains_hash(slots, hash);
    let after = live_generation(half);
    fail_open(before, after, hit)
}

/// No rebuild is in progress. Status clears this when the state is not loading.
pub const STAGE_NONE: u8 = 0;
/// Names are being copied from complete cache files into the inactive half.
pub const STAGE_READ: u8 = 1;
/// Heap construction. The seal cursor counts down from half the names.
pub const STAGE_HEAPIFY: u8 = 2;
/// Heap extraction. The seal cursor counts down toward 1.
pub const STAGE_EXTRACT: u8 = 3;
/// Duplicate removal. The seal cursor walks forward through the names.
pub const STAGE_DEDUP: u8 = 4;
/// The inactive half is sorted and deduplicated. Publish follows.
pub const STAGE_SEALED: u8 = 5;

/// Percent of the current stage on an open half, plus the stage code.
///
/// `expected` is the sidecar entry total for the read stage. Each stage has
/// its own denominator: reading the card and sorting memory do not share
/// one percentage. The result is an integer 0..=100. A half that is not
/// open reports [`STAGE_NONE`], so a published generation is not described
/// as a new read.
///
/// Read is names appended divided by `expected` (0 when `expected` is 0).
/// Heapify is steps from `n/2` down to the cursor, over `n/2`. Extract is
/// steps from `n` down to the cursor, over `n - 1`. Dedup is steps from 1
/// up to the cursor, over `n - 1`. Sealed is 100.
pub fn live_rebuild_progress(half: &[u8], expected: u64) -> (u8, u8) {
    let gen = live_generation(half);
    if gen == 0 || gen.is_multiple_of(2) {
        return (STAGE_NONE, 0);
    }
    let aux = load_u64(half, 24);
    let phase = phase_of(aux);
    let cursor = cursor_of(aux);
    let stored = load_u64(half, 16);
    match phase {
        PHASE_APPEND => (STAGE_READ, stage_percent(stored, expected)),
        PHASE_HEAPIFY => {
            let Ok(n) = u32::try_from(stored) else {
                return (STAGE_NONE, 0);
            };
            let start = n / 2;
            let done = u64::from(start.saturating_sub(cursor));
            (STAGE_HEAPIFY, stage_percent(done, u64::from(start)))
        }
        PHASE_EXTRACT => {
            let Ok(n) = u32::try_from(stored) else {
                return (STAGE_NONE, 0);
            };
            let done = u64::from(n.saturating_sub(cursor));
            let total = u64::from(n.saturating_sub(1));
            (STAGE_EXTRACT, stage_percent(done, total))
        }
        PHASE_DEDUP => {
            let n = (stored >> 32) as u32;
            let done = u64::from(cursor.saturating_sub(1));
            let total = u64::from(n.saturating_sub(1));
            (STAGE_DEDUP, stage_percent(done, total))
        }
        PHASE_SEALED => (STAGE_SEALED, 100),
        _ => (STAGE_NONE, 0),
    }
}

fn stage_percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let pct = done.saturating_mul(100) / total;
    if pct > 100 {
        100
    } else {
        pct as u8
    }
}

/// Distinct names in the published half. Zero when that half is unpublished.
pub fn live_count(region: &[u8]) -> u64 {
    let active = load_active(region);
    let Some(half) = live_half(region, active) else {
        return 0;
    };
    let n = live_count_half(half);
    if load_active(region) != active {
        return 0;
    }
    n
}

/// Distinct names in this published half. Zero when it is unpublished.
pub fn live_count_half(half: &[u8]) -> u64 {
    let before = live_generation(half);
    if before == 0 || !before.is_multiple_of(2) {
        return 0;
    }
    let n = load_u64(half, 16);
    if live_generation(half) != before {
        return 0;
    }
    n
}

/// Clear the published half's generation. The other half is left alone.
pub fn live_unpublish(region: &mut [u8]) {
    let active = load_active(region);
    let Some(half) = live_half_mut(region, active) else {
        return;
    };
    if half.len() >= 16 {
        store_u64(half, 8, 0);
    }
}

/// Hash bytes of one half, after the 32-byte half header.
pub fn live_body_mut(half: &mut [u8]) -> Option<&mut [u8]> {
    if half.len() < HALF_HEAD || !(half.as_ptr() as usize).is_multiple_of(8) {
        return None;
    }
    Some(&mut half[HALF_HEAD..])
}

/// Publish `count` hashes already stored at the front of this open half.
///
/// The caller has checked the checksum and the order. This does not sort.
/// The half must still be in the append phase [`live_open`] left it in.
/// A half that is not open, or a `count` that does not fit, is left alone.
pub fn live_install(half: &mut [u8], count: u64) -> bool {
    let gen = live_generation(half);
    if gen == 0 || gen.is_multiple_of(2) {
        return false;
    }
    if phase_of(load_u64(half, 24)) != PHASE_APPEND {
        return false;
    }
    let cap = slot_cap(half);
    let count_us = match usize::try_from(count) {
        Ok(n) => n,
        Err(_) => return false,
    };
    if count_us > cap || u32::try_from(count_us).is_err() {
        return false;
    }
    store_u64(half, 16, count);
    store_u64(half, 24, pack_phase(PHASE_SEALED, 0));
    store_u64(half, 8, gen + 1);
    true
}

/// The published half, when its generation is even and non-zero.
pub struct Published<'a> {
    pub index: u64,
    pub generation: u64,
    pub hashes: &'a [u64],
}

/// Hashes in the published half. `None` when that half is unpublished
/// or the count does not fit in it.
pub fn live_published(region: &[u8]) -> Option<Published<'_>> {
    let active = load_active(region);
    let half = live_half(region, active)?;
    let published = live_published_half(active, half)?;
    if load_active(region) != active {
        return None;
    }
    Some(published)
}

/// Hashes in this half when its generation is even and non-zero.
pub fn live_published_half(index: u64, half: &[u8]) -> Option<Published<'_>> {
    let generation = live_generation(half);
    if generation == 0 || !generation.is_multiple_of(2) {
        return None;
    }
    let n = load_u64(half, 16) as usize;
    let hashes = slots_ref(half, n)?;
    if live_generation(half) != generation {
        return None;
    }
    Some(Published {
        index,
        generation,
        hashes,
    })
}

fn half_len(region_len: usize) -> Option<usize> {
    if region_len < LIVE_HEAD + (HALF_HEAD + ENTRY_BYTES) * 2 {
        return None;
    }
    let half = ((region_len - LIVE_HEAD) / 2) & !7;
    if half < HALF_HEAD + ENTRY_BYTES {
        return None;
    }
    Some(half)
}

fn slot_cap(half: &[u8]) -> usize {
    half.len().saturating_sub(HALF_HEAD) / ENTRY_BYTES
}

fn slots_ref(half: &[u8], n: usize) -> Option<&[u64]> {
    if n > slot_cap(half) || !(half.as_ptr() as usize).is_multiple_of(8) {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(half.as_ptr().add(HALF_HEAD).cast::<u64>(), n) })
}

fn load_active(region: &[u8]) -> u64 {
    if region.len() < LIVE_HEAD || !(region.as_ptr() as usize).is_multiple_of(8) {
        return 0;
    }
    unsafe { (*region.as_ptr().cast::<AtomicU64>()).load(Ordering::Acquire) & 1 }
}

fn load_u64(bytes: &[u8], offset: usize) -> u64 {
    if bytes.len() < offset + 8 {
        return 0;
    }
    let ptr = unsafe { bytes.as_ptr().add(offset) };
    if !(ptr as usize).is_multiple_of(8) {
        return read_u64(&bytes[offset..offset + 8]);
    }
    unsafe { core::ptr::read_volatile(ptr.cast::<u64>()) }
}

fn store_u64(bytes: &mut [u8], offset: usize, value: u64) {
    if bytes.len() < offset + 8 {
        return;
    }
    let ptr = unsafe { bytes.as_mut_ptr().add(offset) };
    if (ptr as usize).is_multiple_of(8) {
        unsafe { core::ptr::write_volatile(ptr.cast::<u64>(), value) };
    } else {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
}

fn pack_phase(phase: u32, cursor: u32) -> u64 {
    (u64::from(phase) << 32) | u64::from(cursor)
}

fn phase_of(word: u64) -> u32 {
    (word >> 32) as u32
}

fn cursor_of(word: u64) -> u32 {
    word as u32
}

/// `(phase, keep, cursor, count)`. `keep` matters only while deduplicating.
fn seal_slots(
    slots: &mut [u64],
    count: usize,
    mut phase: u32,
    mut keep: u32,
    mut cursor: u32,
    mut ops: usize,
) -> (u32, u32, u32, usize) {
    let n = count;
    if phase == PHASE_APPEND {
        if n <= 1 {
            return (PHASE_SEALED, 0, 0, n);
        }
        phase = PHASE_HEAPIFY;
        cursor = (n / 2) as u32;
        keep = 0;
    }
    while ops > 0 && phase == PHASE_HEAPIFY {
        if cursor == 0 {
            break;
        }
        cursor -= 1;
        sift_down(slots, cursor as usize, n);
        ops -= 1;
    }
    if phase == PHASE_HEAPIFY && cursor == 0 {
        phase = PHASE_EXTRACT;
        cursor = n as u32;
    }
    while ops > 0 && phase == PHASE_EXTRACT {
        if cursor <= 1 {
            break;
        }
        cursor -= 1;
        let end = cursor as usize;
        slots.swap(0, end);
        sift_down(slots, 0, end);
        ops -= 1;
    }
    if phase == PHASE_EXTRACT && cursor <= 1 {
        phase = PHASE_DEDUP;
        keep = 1;
        cursor = 1;
    }
    while ops > 0 && phase == PHASE_DEDUP {
        let read = cursor as usize;
        let kept = keep as usize;
        if read >= n || kept == 0 || kept > n {
            let unique = kept.min(n);
            return (PHASE_SEALED, 0, 0, unique);
        }
        if slots[read] != slots[kept - 1] {
            slots[kept] = slots[read];
            keep = (kept + 1) as u32;
        }
        cursor = (read + 1) as u32;
        ops -= 1;
    }
    if phase == PHASE_DEDUP && cursor as usize >= n {
        return (PHASE_SEALED, 0, 0, keep as usize);
    }
    (phase, keep, cursor, n)
}

fn sift_down(slots: &mut [u64], mut root: usize, end: usize) {
    loop {
        let left = root * 2 + 1;
        if left >= end {
            break;
        }
        let right = left + 1;
        let child = if right < end && slots[right] > slots[left] {
            right
        } else {
            left
        };
        if slots[root] >= slots[child] {
            break;
        }
        slots.swap(root, child);
        root = child;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{feed, fnv1a64, name_hash, normalize_into};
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
        live_contains(region, name_hash(text))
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
        let mut owned = std::vec::Vec::new();
        feed(text, |name| owned.push(name.to_string()));
        let refs: std::vec::Vec<&str> = owned.iter().map(|name| name.as_str()).collect();
        let slot_count = refs.len().max(1);
        let bytes = LIVE_HEAD + (HALF_HEAD + slot_count * ENTRY_BYTES) * 2;
        let (mut buf, offset) = aligned(bytes);
        {
            let region = &mut buf[offset..offset + bytes];
            publish(region, &refs);
        }
        let mut slots = [0u64; 64];
        let n = {
            let mut builder = Builder::new(&mut slots);
            assert!(builder.push_list(text));
            builder.seal()
        };
        let entries = &slots[..n];
        let region = &buf[offset..offset + bytes];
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
        let one = half_bytes(FULL_LIST_NAMES as usize).unwrap();
        assert_eq!(one, HALF_HEAD + 136_000_000);
        assert!(hashes > 32 * 1024 * 1024);

        let half = HALF_HEAD + 64;
        let bytes = LIVE_HEAD + half * 2;
        assert_eq!(live_slots(bytes), 8);
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        let index = live_inactive(region);
        let half = live_half_mut(region, index).unwrap();
        assert!(live_open(half));
        let mut added = 0;
        let mut i = 0;
        while i < 20 {
            let name = format!("n{i}.example");
            if live_append(half, name_hash(&name)) {
                added += 1;
            }
            i += 1;
        }
        assert_eq!(added, 8);
    }

    #[test]
    fn magic_is_not_the_live_table_magic() {
        assert_eq!(&DB_MAGIC.to_le_bytes(), b"BLKDB1\0\0");
        assert_eq!(&HALF_MAGIC.to_le_bytes(), b"BLKHS1\0\0");
        assert_eq!(DB_NAME, "BLOCK.DB");
        assert_ne!(HALF_MAGIC, DB_MAGIC);
    }

    fn publish(region: &mut [u8], names: &[&str]) {
        let index = live_inactive(region);
        {
            let half = live_half_mut(region, index).unwrap();
            assert!(live_open(half));
            for name in names {
                assert!(live_append(half, name_hash(name)), "{name}");
            }
            let mut steps = 0;
            while !live_seal(half, 1) {
                steps += 1;
                assert!(steps < 100_000, "seal did not finish");
            }
            assert_eq!(live_generation(half) % 2, 1);
            live_publish(half);
            assert_eq!(live_generation(half) % 2, 0);
        }
        live_set_active(region, index);
    }

    fn sorted_unique(hashes: &[u64]) -> std::vec::Vec<u64> {
        let mut out = std::vec::Vec::new();
        for hash in hashes {
            let hash = if *hash == 0 { 1 } else { *hash };
            out.push(hash);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    #[test]
    fn resumable_seal_matches_a_full_sort() {
        let mut hashes = std::vec::Vec::new();
        let mut state = 0x1234_5678_u64;
        let mut i = 0;
        while i < 200 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            hashes.push(state);
            if i % 7 == 0 {
                hashes.push(state);
            }
            if i % 11 == 0 {
                hashes.push(0);
            }
            i += 1;
        }
        let expect = sorted_unique(&hashes);
        let slots = hashes.len() + 8;
        let bytes = LIVE_HEAD + (HALF_HEAD + slots * ENTRY_BYTES) * 2;
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        let index = live_inactive(region);
        {
            let half = live_half_mut(region, index).unwrap();
            assert!(live_open(half));
            for hash in &hashes {
                assert!(live_append(half, *hash));
            }
            let mut guard = 0;
            while !live_seal(half, 3) {
                guard += 1;
                assert!(guard < 100_000);
            }
            live_publish(half);
        }
        live_set_active(region, index);
        let n = live_count(region) as usize;
        assert_eq!(n, expect.len());
        let half = live_half(region, index).unwrap();
        let got = slots_ref(half, n).unwrap();
        assert_eq!(got, expect.as_slice());
        assert!(got.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(live_contains(region, 0));
        assert!(live_contains(region, expect[expect.len() / 2]));
        assert!(!expect.contains(&4));
        assert!(!live_contains(region, 4));
    }

    #[test]
    fn rebuild_keeps_the_published_half_until_the_flip() {
        let bytes = LIVE_HEAD + (HALF_HEAD + 32 * ENTRY_BYTES) * 2;
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        publish(region, &["one.example", "two.example"]);
        assert!(live_contains(region, name_hash("one.example")));
        assert!(live_contains(region, name_hash("two.example")));
        assert_eq!(live_count(region), 2);
        let index = live_inactive(region);
        {
            let half = live_half_mut(region, index).unwrap();
            assert!(live_open(half));
            assert!(live_append(half, name_hash("three.example")));
            assert!(live_append(half, name_hash("four.example")));
            assert!(!live_seal(half, 0));
        }
        assert!(live_contains(region, name_hash("one.example")));
        assert!(!live_contains(region, name_hash("three.example")));
        assert_eq!(live_count(region), 2);
        let mut guard = 0;
        loop {
            let done = {
                let half = live_half_mut(region, index).unwrap();
                let done = live_seal(half, 1);
                if done {
                    live_publish(half);
                }
                done
            };
            if done {
                break;
            }
            guard += 1;
            assert!(guard < 10_000);
            assert!(live_contains(region, name_hash("two.example")));
            assert!(!live_contains(region, name_hash("three.example")));
        }
        live_set_active(region, index);
        assert!(!live_contains(region, name_hash("one.example")));
        assert!(live_contains(region, name_hash("three.example")));
        assert!(live_contains(region, name_hash("four.example")));
        assert_eq!(live_count(region), 2);
        live_unpublish(region);
        assert!(!live_contains(region, name_hash("three.example")));
        assert_eq!(live_count(region), 0);
    }

    /// Same order as the kernel lookup: normalize, allow, then the exact hash.
    fn decide(region: &[u8], name: &str, allow: &[&[u8]]) -> u8 {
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
        if live_contains(region, name_hash(text)) {
            1
        } else {
            0
        }
    }

    #[test]
    fn published_half_keeps_exact_match_and_allow_wins() {
        let bytes = LIVE_HEAD + (HALF_HEAD + 32 * ENTRY_BYTES) * 2;
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        publish(region, &["example.com", "ads.example.com", "localhost"]);
        let allow_parent: [&[u8]; 1] = [b"example.com"];
        let allow_empty: [&[u8]; 1] = [b""];
        let queries = [
            "example.com",
            "EXAMPLE.COM.",
            "www.example.com",
            "a.b.example.com",
            "notexample.com",
            "example.com.evil",
            "ads.example.com",
            "localhost",
            "www.localhost",
            "notlocalhost",
            "not a domain",
            "1.2.3.4",
            "",
        ];
        for query in queries {
            assert_eq!(
                decide(region, query, &[]),
                classify(slots_of(region), query, &[]),
                "{query}"
            );
        }
        assert_eq!(decide(region, "example.com", &allow_parent), 2);
        assert_eq!(decide(region, "www.example.com", &allow_parent), 2);
        assert_eq!(decide(region, "ads.example.com", &allow_parent), 2);
        assert_eq!(decide(region, "notexample.com", &allow_parent), 0);
        assert_eq!(decide(region, "example.com.evil", &allow_parent), 0);
        assert_eq!(decide(region, "example.com", &allow_empty), 1);
        assert_eq!(decide(region, "www.example.com", &[]), 0);
        assert_eq!(decide(region, "not a domain", &allow_parent), 0);
        assert_eq!(classify(slots_of(region), "www.example.com", &[]), 0);
        assert_eq!(classify(slots_of(region), "example.com", &[]), 1);
    }

    fn slots_of(region: &[u8]) -> &[u64] {
        let active = load_active(region);
        let half = live_half(region, active).unwrap();
        let n = live_count(region) as usize;
        slots_ref(half, n).unwrap()
    }

    #[test]
    fn two_copies_of_seventeen_million_fit_each_hash_pool() {
        let hashes = table_bytes(FULL_LIST_NAMES).unwrap();
        let raw = LIVE_HEAD as u64 + 2 * (HALF_HEAD as u64 + hashes);
        let align = REGION_ALIGN;
        let rounded = (raw + align - 1) / align * align;
        assert_eq!(region_bytes(FULL_LIST_NAMES), Some(rounded));
        assert_eq!(rounded, 0x1040_0000);
        assert_eq!(hashes * 2, 272_000_000);
        let one = half_bytes(FULL_LIST_NAMES as usize).unwrap() as u64;
        assert!(one >= hashes);
        let boards = read_boards();
        let pi4_gpu = (1 << 30) - 76 * 1024 * 1024;
        assert_eq!(pi4_gpu, 0x3B40_0000);
        let pi5_low = (1 << 30) - 8 * 1024 * 1024;
        assert_eq!(pi5_low, 0x3F80_0000);
        let virt_end = 0x4000_0000 + 512 * 1024 * 1024;
        assert_eq!(virt_end, 0x6000_0000);
        assert_eq!(boards.pi4.pool.0, 0x0680_0000);
        assert_eq!(boards.pi4.pool.1, pi4_gpu);
        assert_eq!(boards.pi4.hdmi, (0x0600_0000, 0x80_0000));
        assert_eq!(boards.pi4.block, (0x0400_0000, 0x200_0000));
        assert_eq!(boards.pi4.crash, (0x0200_0000, 8192));
        assert_eq!(boards.pi4.pool.0, boards.pi4.hdmi.0 + boards.pi4.hdmi.1);
        assert_eq!(boards.pi4.hdmi.0, boards.pi4.block.0 + boards.pi4.block.1);
        assert!(boards.pi4.pool.0 > boards.pi4.crash.0 + boards.pi4.crash.1);
        assert!(boards.pi4.pool.1 - boards.pi4.pool.0 >= one * 2);
        assert_eq!(boards.pi5.pool.0, 0x0600_0000);
        assert_eq!(boards.pi5.pool.1, pi5_low);
        assert_eq!(boards.pi5.block, (0x0400_0000, 0x200_0000));
        assert_eq!(boards.pi5.crash, (0x0200_0000, 8192));
        assert_eq!(boards.pi5.pool.0, boards.pi5.block.0 + boards.pi5.block.1);
        assert!(boards.pi5.crash.0 >= 0x8_0000);
        assert!(boards.pi5.pool.1 - boards.pi5.pool.0 >= one * 2);
        assert!(boards.pi5.pool.1 < 2 * (1 << 30));
        assert_eq!(boards.virt.pool.0, 0x4400_0000);
        assert_eq!(boards.virt.pool.1, virt_end);
        assert_eq!(boards.virt.block, (0x4300_0000, 0x100_0000));
        assert_eq!(boards.virt.crash, (0x4200_0000, 8192));
        assert_eq!(
            boards.virt.pool.0,
            boards.virt.block.0 + boards.virt.block.1
        );
        assert!(boards.virt.pool.0 > boards.virt.crash.0 + boards.virt.crash.1);
        assert!(boards.virt.pool.1 - boards.virt.pool.0 >= one * 2);
        assert!(no_overlap(boards.pi4.crash, boards.pi4.block));
        assert!(no_overlap(boards.pi4.block, boards.pi4.hdmi));
        assert!(no_overlap(
            boards.pi4.hdmi,
            (boards.pi4.pool.0, boards.pi4.pool.1 - boards.pi4.pool.0)
        ));
        assert!(no_overlap(boards.pi4.crash, (boards.pi4.pool.0, 1)));
        assert!(no_overlap(boards.pi5.crash, (boards.pi5.pool.0, 1)));
        assert!(no_overlap(boards.pi5.block, (boards.pi5.pool.0, 1)));
        assert!(no_overlap(boards.virt.crash, (boards.virt.pool.0, 1)));
        assert!(no_overlap(boards.virt.block, (boards.virt.pool.0, 1)));
    }

    struct Board {
        crash: (u64, u64),
        block: (u64, u64),
        pool: (u64, u64),
        hdmi: (u64, u64),
    }

    struct Boards {
        pi4: Board,
        pi5: Board,
        virt: Board,
    }

    fn pool_bounds(text: &str) -> (u64, u64) {
        let start = assign_symbol(text, "__hash_pool_start");
        let end = assign_symbol(text, "__hash_pool_end");
        (start, end)
    }

    fn assign_symbol(text: &str, name: &str) -> u64 {
        let marker = format!("{name} = ");
        let at = text
            .find(&marker)
            .unwrap_or_else(|| panic!("missing {name}"));
        let rest = text[at + marker.len()..].trim_start();
        if rest.starts_with("__hdmi_fb_end") || rest.starts_with("__block_end") {
            return 0;
        }
        let tok = rest
            .split(|c: char| c == ';' || c.is_whitespace())
            .next()
            .unwrap();
        let addr = u64::from_str_radix(tok.trim_start_matches("0x"), 16).unwrap();
        addr & !0xFFFF_0000_0000_0000
    }

    fn read_boards() -> Boards {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../kernel/src/board");
        let pi4 = std::fs::read_to_string(root.join("pi4/link.ld")).unwrap();
        let pi5 = std::fs::read_to_string(root.join("pi5/link.ld")).unwrap();
        let virt = std::fs::read_to_string(root.join("virt/link.ld")).unwrap();
        let virt_rs = std::fs::read_to_string(root.join("virt/mod.rs")).unwrap();
        assert!(virt_rs.contains("const RAM_START: u64 = 0x4000_0000;"));
        assert!(virt_rs.contains("const RAM_END: u64 = 0x4000_0000 + 512 * 1024 * 1024;"));
        assert!(!pi4.contains(".hashes"));
        assert!(!pi5.contains(".hashes"));
        assert!(!virt.contains(".hashes"));
        assert!(pi4.contains("ASSERT(__hash_pool_start >= __hdmi_fb_end"));
        assert!(pi4.contains("ASSERT(__hash_pool_start > __heap_end"));
        assert!(pi4.contains("ASSERT(__hash_pool_start > __crash_end"));
        assert!(pi4.contains("0xFFFF00003B400000"));
        assert!(pi4.contains("__hash_pool_start = __hdmi_fb_end"));
        assert!(pi5.contains("ASSERT(__hash_pool_start == __block_end"));
        assert!(pi5.contains("ASSERT(__hash_pool_start > __heap_end"));
        assert!(pi5.contains("0xFFFF00003F800000"));
        assert!(virt.contains("ASSERT(__hash_pool_start == __block_end"));
        assert!(virt.contains("ASSERT(__hash_pool_end <= 0xFFFF000060000000"));
        let pi4_hdmi = section(&pi4, ".hdmi_fb");
        let pi4_block = section(&pi4, ".block");
        let pi5_block = section(&pi5, ".block");
        let virt_block = section(&virt, ".block");
        let pi4_pool_end = pool_bounds(&pi4).1;
        let pi5_pool_end = pool_bounds(&pi5).1;
        let virt_pool_end = pool_bounds(&virt).1;
        Boards {
            pi4: Board {
                crash: section(&pi4, ".crash"),
                block: pi4_block,
                pool: (pi4_hdmi.0 + pi4_hdmi.1, pi4_pool_end),
                hdmi: pi4_hdmi,
            },
            pi5: Board {
                crash: section(&pi5, ".crash"),
                block: pi5_block,
                pool: (pi5_block.0 + pi5_block.1, pi5_pool_end),
                hdmi: (0, 0),
            },
            virt: Board {
                crash: section(&virt, ".crash"),
                block: virt_block,
                pool: (virt_block.0 + virt_block.1, virt_pool_end),
                hdmi: (0, 0),
            },
        }
    }

    fn section(text: &str, name: &str) -> (u64, u64) {
        let marker = format!("{name} 0x");
        let at = text
            .find(&marker)
            .unwrap_or_else(|| panic!("missing {name}"));
        let rest = &text[at + name.len() + 1..];
        let addr_tok = rest.split_whitespace().next().unwrap();
        let addr = u64::from_str_radix(addr_tok.trim_start_matches("0x"), 16).unwrap();
        let phys = addr & !0xFFFF_0000_0000_0000;
        let body = &rest[rest.find('{').unwrap()..];
        let end = body.find('}').unwrap();
        let inside = &body[..end];
        let add = inside.find(". += ").unwrap();
        let size_tok = inside[add + 5..]
            .split(|c: char| c == ';' || c.is_whitespace())
            .find(|tok| !tok.is_empty())
            .unwrap();
        let size = if let Some(hex) = size_tok.strip_prefix("0x") {
            u64::from_str_radix(hex, 16).unwrap()
        } else {
            size_tok.parse().unwrap()
        };
        (phys, size)
    }

    #[test]
    fn streamed_image_matches_encode_and_a_bad_one_is_not_installed() {
        let mut slots = [0u64; 8];
        let mut builder = Builder::new(&mut slots);
        assert_eq!(builder.push_name("Ads.Example."), Push::Stored);
        assert_eq!(builder.push_name("saved.example"), Push::Stored);
        assert_eq!(builder.push_name("ok.example"), Push::Stored);
        assert_eq!(builder.push_name("not a domain"), Push::Skip);
        let n = builder.seal();
        assert_eq!(n, 3);
        let mut file = [0u8; 128];
        let wrote = encode(builder.sealed(), &mut file).unwrap();
        assert_eq!(wrote, DB_HEADER_LEN + n * ENTRY_BYTES);
        let header = parse_header(&file[..DB_HEADER_LEN], wrote as u64).unwrap();
        assert_eq!(header.count, n as u64);
        let mut sum = checksum_start(header.count);
        let body = &file[OFF_ENTRIES..wrote];
        // A card read can split a hash. The checksum does not care. The
        // order check runs on the joined, 8-byte-aligned body.
        sum = checksum_feed(sum, &body[..3]);
        sum = checksum_feed(sum, &body[3..11]);
        sum = checksum_feed(sum, &body[11..]);
        assert_eq!(sum, header.checksum);
        let (prev, seen) = scan_hashes(body, 0, 0).unwrap();
        assert_eq!(seen, header.count);
        assert!(prev > 0);

        assert_eq!(
            parse_header(&file[..DB_HEADER_LEN], wrote as u64 - 1),
            Err(DbError::Length)
        );
        assert_eq!(
            parse_header(&file[..DB_HEADER_LEN], (wrote + 8) as u64),
            Err(DbError::Length)
        );
        let mut bad = file;
        bad[0] ^= 0xff;
        assert_eq!(
            parse_header(&bad[..DB_HEADER_LEN], wrote as u64),
            Err(DbError::Magic)
        );
        bad = file;
        bad[OFF_VERSION] = 2;
        assert_eq!(
            parse_header(&bad[..DB_HEADER_LEN], wrote as u64),
            Err(DbError::Version)
        );
        bad = file;
        bad[OFF_CHECKSUM] ^= 0xff;
        let bad_header = parse_header(&bad[..DB_HEADER_LEN], wrote as u64).unwrap();
        assert_ne!(
            checksum_feed(checksum_start(bad_header.count), body),
            bad_header.checksum
        );
        let swapped = [9u64, 2u64];
        let mut raw = [0u8; 16];
        raw[..8].copy_from_slice(&swapped[0].to_le_bytes());
        raw[8..].copy_from_slice(&swapped[1].to_le_bytes());
        assert_eq!(scan_hashes(&raw, 0, 0), Err(DbError::Order));
        assert_eq!(scan_hashes(&raw[..7], 0, 0), Err(DbError::Length));
        assert_eq!(scan_hashes(&[], 0, 0), Ok((0, 0)));

        let bytes = LIVE_HEAD + (HALF_HEAD + 8 * ENTRY_BYTES) * 2;
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        let index = live_inactive(region);
        {
            let half = live_half_mut(region, index).unwrap();
            assert!(live_open(half));
            let dest = live_body_mut(half).unwrap();
            dest[..body.len()].copy_from_slice(body);
            // Still open: the bytes are in the half, and a lookup must miss.
            assert_eq!(live_generation(half) % 2, 1);
        }
        assert!(!live_contains(region, name_hash("ads.example")));
        {
            let half = live_half_mut(region, index).unwrap();
            assert!(live_install(half, header.count));
        }
        live_set_active(region, index);
        let published = live_published(region).unwrap();
        assert_eq!(published.hashes.len(), n);
        assert!(contains_name(published.hashes, "ADS.EXAMPLE"));
        assert!(contains_name(published.hashes, "saved.example"));
        assert!(!contains_name(published.hashes, "www.ads.example"));
        assert!(!contains_name(published.hashes, "not-a-name example"));
        assert_eq!(
            classify(published.hashes, "ok.example", &[b"ok.example".as_slice()]),
            2
        );
        assert_eq!(
            classify(published.hashes, "a.ok.example", &[b"ok.example"]),
            2
        );
        assert_eq!(
            classify(published.hashes, "ads.example", &[b"ok.example"]),
            1
        );
        assert_eq!(
            classify(published.hashes, "www.ads.example", &[b"ok.example"]),
            0
        );
        assert_eq!(classify(published.hashes, "not a domain", &[]), 0);
        assert_eq!(classify(published.hashes, "ads.example", &[b""]), 1);

        // A count past the half is not published. The other half stays live.
        let index = live_inactive(region);
        {
            let half = live_half_mut(region, index).unwrap();
            assert!(live_open(half));
            assert!(!live_install(half, 100));
            assert_eq!(live_generation(half) % 2, 1);
        }
        assert!(live_published(region).is_some());
        assert!(live_contains(region, name_hash("ads.example")));
    }

    fn no_overlap(left: (u64, u64), right: (u64, u64)) -> bool {
        let left_end = left.0 + left.1;
        let right_end = right.0 + right.1;
        left_end <= right.0 || right_end <= left.0
    }

    #[test]
    fn rebuild_progress_follows_one_seal_step() {
        let bytes = LIVE_HEAD + (HALF_HEAD + 8 * ENTRY_BYTES) * 2;
        let (mut buf, offset) = aligned(bytes);
        let region = &mut buf[offset..offset + bytes];
        let index = live_inactive(region);
        let half = live_half_mut(region, index).unwrap();
        assert!(live_open(half));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_READ, 0));
        assert!(live_append(half, 10));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_READ, 25));
        assert!(live_append(half, 20));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_READ, 50));
        assert!(live_append(half, 30));
        assert!(live_append(half, 40));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_READ, 100));
        assert_eq!(live_rebuild_progress(half, 0), (STAGE_READ, 0));
        assert_eq!(live_rebuild_progress(half, 3), (STAGE_READ, 100));

        // Four names: heapify starts at 2, extract walks 4 down to 1, dedup
        // walks 1 up to 4. One seal op is one cursor step.
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_HEAPIFY, 50));
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_EXTRACT, 0));
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_EXTRACT, 33));
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_EXTRACT, 66));
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_DEDUP, 0));
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_DEDUP, 33));
        assert!(!live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_DEDUP, 66));
        assert!(live_seal(half, 1));
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_SEALED, 100));
        live_publish(half);
        assert_eq!(live_rebuild_progress(half, 4), (STAGE_NONE, 0));
    }

    #[test]
    fn rebuild_progress_does_not_go_backwards_inside_a_stage() {
        for names in [0usize, 1, 2, 3, 17] {
            let slots = names.max(1) + 4;
            let bytes = LIVE_HEAD + (HALF_HEAD + slots * ENTRY_BYTES) * 2;
            let (mut buf, offset) = aligned(bytes);
            let region = &mut buf[offset..offset + bytes];
            let index = live_inactive(region);
            let half = live_half_mut(region, index).unwrap();
            assert!(live_open(half));
            let mut i = 0;
            while i < names {
                let hash = if i % 5 == 0 { 7 } else { (i as u64) + 1 };
                assert!(live_append(half, hash));
                i += 1;
            }
            let expected = names as u64;
            let (stage, pct) = live_rebuild_progress(half, expected);
            assert_eq!(stage, STAGE_READ);
            if names == 0 {
                assert_eq!(pct, 0);
            } else {
                assert_eq!(pct, 100);
            }
            let mut last_stage = stage;
            let mut last_pct = pct;
            let mut guard = 0;
            loop {
                let done = live_seal(half, 2);
                let (stage, pct) = live_rebuild_progress(half, expected);
                assert!(pct <= 100);
                assert!(stage >= last_stage);
                if stage == last_stage {
                    assert!(pct >= last_pct);
                }
                last_stage = stage;
                last_pct = pct;
                if done {
                    assert_eq!(stage, STAGE_SEALED);
                    assert_eq!(pct, 100);
                    break;
                }
                guard += 1;
                assert!(guard < 100_000, "seal did not finish");
            }
            live_publish(half);
            assert_eq!(live_rebuild_progress(half, expected), (STAGE_NONE, 0));
        }
    }
}
