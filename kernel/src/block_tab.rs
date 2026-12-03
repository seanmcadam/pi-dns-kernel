//! Domain table in the dedicated block region, plus the blocker's syscalls.
//!
//! A lookup reads the published half and does not take the rebuild lock.
//! If the blocker is not running, or that half is unpublished, the answer
//! is "not blocked" and DNS keeps going.

use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};

use blocklist::{self, URL_MAX};
use spin::Mutex;

use crate::block_mem;

const ALLOW_LEN: usize = 253;
const URL_KEEP: usize = 160;
const ERR_KEEP: usize = 48;

static LOCK: Mutex<()> = Mutex::new(());
/// Slots already zeroed in the inactive half. Zero means the next `begin`
/// opens that half. Cleared when the half is fully zero. The active half
/// is not touched, so a lookup does not take this lock.
static SCRUB_AT: AtomicUsize = AtomicUsize::new(0);
/// Which half `begin` opened. Inserts and `commit` keep using it after
/// `SCRUB_AT` returns to zero.
static SCRUB_HALF: AtomicU64 = AtomicU64::new(0);
/// Bumped when a config apply drops the published lists. A scrub that
/// started before the bump must not commit those names back.
static DROP_TICK: AtomicU64 = AtomicU64::new(0);
static SCRUB_TICK: AtomicU64 = AtomicU64::new(0);
/// 256 KiB per syscall. The owner polls DNS between chunks, and the chunk
/// itself stays short enough that a query is not stuck behind it.
const SCRUB_CHUNK: usize = 32 * 1024;
static BLOCKED: AtomicU64 = AtomicU64::new(0);
static STATE: AtomicU8 = AtomicU8::new(0);
static ALLOW_N: AtomicU8 = AtomicU8::new(0);
static ALLOW: Mutex<[[u8; ALLOW_LEN]; 32]> = Mutex::new([[0; ALLOW_LEN]; 32]);
static ALLOW_L: Mutex<[u8; 32]> = Mutex::new([0; 32]);

struct UrlRow {
    name: [u8; 12],
    url: [u8; URL_KEEP],
    url_len: u8,
    err: [u8; ERR_KEEP],
    err_len: u8,
    entries: u32,
    mtime: i64,
    next: i64,
}

impl UrlRow {
    const fn empty() -> Self {
        Self {
            name: [0; 12],
            url: [0; URL_KEEP],
            url_len: 0,
            err: [0; ERR_KEEP],
            err_len: 0,
            entries: 0,
            mtime: 0,
            next: 0,
        }
    }
}

static ROWS: Mutex<[UrlRow; URL_MAX]> = Mutex::new([const { UrlRow::empty() }; URL_MAX]);

/// Drop the published names now. An empty URL list and turning the
/// feature off both use this, so the status count does not wait for the
/// blocker to finish a download it already started.
pub fn unload() {
    {
        // Held across the tick and the generation clear so a commit on
        // another core cannot flip the old half back in between.
        let _guard = LOCK.lock();
        DROP_TICK.fetch_add(1, Ordering::AcqRel);
        if let Some(mem) = region() {
            blocklist::unpublish_active(mem);
        }
    }
    let _ = clear_rows(0);
}

pub fn set_allow(names: &[alloc::string::String]) {
    let mut store = ALLOW.lock();
    let mut lens = ALLOW_L.lock();
    let mut n = 0u8;
    for name in names {
        if n as usize >= 32 {
            break;
        }
        let bytes = name.as_bytes();
        let len = bytes.len().min(ALLOW_LEN);
        let mut i = 0;
        while i < len {
            store[n as usize][i] = bytes[i].to_ascii_lowercase();
            i += 1;
        }
        lens[n as usize] = len as u8;
        n += 1;
    }
    ALLOW_N.store(n, Ordering::Release);
}

fn region() -> Option<&'static mut [u8]> {
    let start = block_mem::start();
    let size = block_mem::size();
    if start.is_null() || size < 64 || (start as usize) % 8 != 0 {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts_mut(start, size) })
}

fn running() -> bool {
    crate::supervisor::runtime(crate::task::BLOCK_SLOT) == 1
}

/// `0` not blocked, `1` blocked, `2` allow-listed. Anything else fails open.
///
/// The probe does not take the table lock. It reads the half that is
/// already published, so a rebuild of the other half cannot stall it or
/// make a listed name fail open.
pub fn lookup(name: &str) -> u8 {
    if !running() {
        return 0;
    }
    if allowed(name) {
        return 2;
    }
    let Some(mem) = region() else {
        return 0;
    };
    if blocklist::pair_lookup(mem, name) {
        BLOCKED.fetch_add(1, Ordering::Relaxed);
        1
    } else {
        0
    }
}

fn allowed(name: &str) -> bool {
    let n = ALLOW_N.load(Ordering::Acquire) as usize;
    if n == 0 {
        return false;
    }
    let store = ALLOW.lock();
    let lens = ALLOW_L.lock();
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < n {
        let len = lens[i] as usize;
        if len > 0 && suffix(bytes, &store[i][..len]) {
            return true;
        }
        i += 1;
    }
    false
}

fn suffix(name: &[u8], allow: &[u8]) -> bool {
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

pub fn call(op: u64, args: [u64; 5]) -> i64 {
    match op {
        0 => begin(),
        1 => insert(args[0]),
        2 => commit(),
        3 => lookup_user(args[0], args[1]),
        4 => write_stats(args[0], args[1]),
        5 => write_config(args[0], args[1], args[2]),
        6 => note_url(args[0], args[1]),
        7 => read_file(args[0], args[1], args[2], args[3], args[4]),
        8 => write_file(args[0], args[1], args[2], args[3], args[4]),
        9 => swing(args[0], args[1], args[2], args[3]),
        10 => mtime(args[0], args[1]),
        11 => unix_now(),
        12 => read_ca(args[0], args[1]),
        13 => {
            let state = args[0] as u8;
            if state <= 2 {
                STATE.store(state, Ordering::Relaxed);
            }
            0
        }
        14 => clear_rows(args[0]),
        15 => file_len(args[0], args[1]),
        _ => -22,
    }
}

fn clear_rows(from: u64) -> i64 {
    let start = from as usize;
    if start > URL_MAX {
        return -22;
    }
    let mut rows = ROWS.lock();
    let mut i = start;
    while i < URL_MAX {
        rows[i] = UrlRow::empty();
        i += 1;
    }
    0
}

fn begin() -> i64 {
    let Some(_guard) = LOCK.try_lock() else {
        return -11;
    };
    let Some(mem) = region() else {
        return -5;
    };
    let mut at = SCRUB_AT.load(Ordering::Relaxed);
    let idx = if at == 0 {
        let idx = blocklist::pair_inactive(mem);
        SCRUB_HALF.store(idx, Ordering::Relaxed);
        SCRUB_TICK.store(DROP_TICK.load(Ordering::Acquire), Ordering::Relaxed);
        idx
    } else {
        SCRUB_HALF.load(Ordering::Relaxed)
    };
    let Some(half) = blocklist::pair_half_mut(mem, idx) else {
        return -5;
    };
    let len = half.len().saturating_sub(32) / 8;
    if at > len {
        at = 0;
    }
    if at == 0 && !blocklist::open_rebuild(half) {
        return -5;
    }
    let Some((end, slots)) = blocklist::scrub(half, at, SCRUB_CHUNK) else {
        SCRUB_AT.store(0, Ordering::Relaxed);
        return -5;
    };
    if end >= slots {
        SCRUB_AT.store(0, Ordering::Relaxed);
        0
    } else {
        SCRUB_AT.store(end, Ordering::Relaxed);
        1
    }
}

fn insert(hash: u64) -> i64 {
    let Some(_guard) = LOCK.try_lock() else {
        return -11;
    };
    let Some(mem) = region() else {
        return -5;
    };
    let Some(half) = blocklist::pair_half_mut(mem, SCRUB_HALF.load(Ordering::Relaxed)) else {
        return -5;
    };
    if blocklist::insert(half, hash) {
        1
    } else {
        0
    }
}

fn commit() -> i64 {
    let Some(_guard) = LOCK.try_lock() else {
        return -11;
    };
    if DROP_TICK.load(Ordering::Acquire) != SCRUB_TICK.load(Ordering::Relaxed) {
        SCRUB_AT.store(0, Ordering::Relaxed);
        return -1;
    }
    let Some(mem) = region() else {
        return -5;
    };
    let idx = SCRUB_HALF.load(Ordering::Relaxed);
    let gen = {
        let Some(half) = blocklist::pair_half_mut(mem, idx) else {
            return -5;
        };
        let gen = blocklist::generation(half);
        if gen != 0 && gen % 2 == 1 {
            blocklist::commit(half);
        }
        gen
    };
    if gen != 0 && gen % 2 == 1 {
        blocklist::pair_set_active(mem, idx);
    }
    0
}

fn lookup_user(ptr: u64, len: u64) -> i64 {
    let mut buf = [0u8; 253];
    let n = copy_in(ptr, len, &mut buf);
    if n == 0 {
        return 0;
    }
    let Ok(name) = core::str::from_utf8(&buf[..n]) else {
        return 0;
    };
    let mut norm = [0u8; 253];
    let Some(len) = blocklist::normalize_into(name, &mut norm) else {
        return 0;
    };
    let Ok(name) = core::str::from_utf8(&norm[..len]) else {
        return 0;
    };
    i64::from(lookup(name))
}

fn write_stats(ptr: u64, cap: u64) -> i64 {
    let mut buf = [0u8; 2048];
    let n = fill_stats(&mut buf);
    copy_out(ptr, cap, &buf[..n])
}

fn fill_stats(out: &mut [u8]) -> usize {
    if out.len() < 48 {
        return 0;
    }
    let state = if running() {
        STATE.load(Ordering::Relaxed)
    } else {
        0
    };
    out[0] = state;
    let (domains, size) = if let Some(mem) = region() {
        (blocklist::pair_count(mem), mem.len() as u64)
    } else {
        (0, block_mem::size() as u64)
    };
    out[8..16].copy_from_slice(&domains.to_le_bytes());
    out[16..24].copy_from_slice(&BLOCKED.load(Ordering::Relaxed).to_le_bytes());
    let used = domains.saturating_mul(8);
    out[24..32].copy_from_slice(&used.to_le_bytes());
    out[32..40].copy_from_slice(&size.to_le_bytes());
    let rows = ROWS.lock();
    let mut n = 48;
    let mut count = 0u8;
    for row in rows.iter() {
        if row.url_len == 0 {
            continue;
        }
        if n + 36 > out.len() {
            break;
        }
        out[n..n + 12].copy_from_slice(&row.name);
        out[n + 12] = row.url_len;
        out[n + 13] = row.err_len;
        out[n + 16..n + 20].copy_from_slice(&row.entries.to_le_bytes());
        out[n + 20..n + 28].copy_from_slice(&row.mtime.to_le_bytes());
        out[n + 28..n + 36].copy_from_slice(&row.next.to_le_bytes());
        n += 36;
        let ul = row.url_len as usize;
        if n + ul + row.err_len as usize > out.len() {
            break;
        }
        out[n..n + ul].copy_from_slice(&row.url[..ul]);
        n += ul;
        let el = row.err_len as usize;
        out[n..n + el].copy_from_slice(&row.err[..el]);
        n += el;
        count += 1;
    }
    out[40] = count;
    n
}

/// `offset` is how far into the handoff the caller already has. A 2 KiB
/// buffer is not the whole document: the caller loops until a short read.
fn write_config(ptr: u64, cap: u64, offset: u64) -> i64 {
    let text = match crate::config_manager::block_text() {
        Ok(text) => text,
        Err(_) => return -5,
    };
    let bytes = text.as_bytes();
    let start = offset as usize;
    if start >= bytes.len() {
        return 0;
    }
    copy_out(ptr, cap, &bytes[start..])
}

fn note_url(ptr: u64, len: u64) -> i64 {
    let mut buf = [0u8; 256];
    let n = copy_in(ptr, len, &mut buf);
    if n < 36 {
        return -22;
    }
    let index = buf[0] as usize;
    if index >= URL_MAX {
        return -22;
    }
    let mut row = UrlRow::empty();
    row.name.copy_from_slice(&buf[1..13]);
    row.url_len = buf[13].min(URL_KEEP as u8);
    row.err_len = buf[14].min(ERR_KEEP as u8);
    let mut ent = [0u8; 4];
    ent.copy_from_slice(&buf[16..20]);
    row.entries = u32::from_le_bytes(ent);
    let mut wide = [0u8; 8];
    wide.copy_from_slice(&buf[20..28]);
    row.mtime = i64::from_le_bytes(wide);
    wide.copy_from_slice(&buf[28..36]);
    row.next = i64::from_le_bytes(wide);
    let mut at = 36;
    let ul = row.url_len as usize;
    let el = row.err_len as usize;
    if n < at + ul + el {
        return -22;
    }
    row.url[..ul].copy_from_slice(&buf[at..at + ul]);
    at += ul;
    row.err[..el].copy_from_slice(&buf[at..at + el]);
    ROWS.lock()[index] = row;
    0
}

fn file_name(ptr: u64, len: u64) -> Option<[u8; 16]> {
    let mut raw = [0u8; 16];
    let n = copy_in(ptr, len, &mut raw);
    if n == 0 || n > 12 {
        return None;
    }
    let Ok(name) = core::str::from_utf8(&raw[..n]) else {
        return None;
    };
    if !safe_name(name) {
        return None;
    }
    Some(raw)
}

fn safe_name(name: &str) -> bool {
    if name == "BLOCK.IDX" || name == "BLOCK.TMP" || name == "TESTCA.DER" {
        return true;
    }
    let bytes = name.as_bytes();
    bytes.len() == 12
        && bytes[8] == b'.'
        && (&bytes[9..] == b"LST" || &bytes[9..] == b"NFO")
        && bytes[..8]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(byte))
}

fn read_file(name_ptr: u64, name_len: u64, offset: u64, buf: u64, cap: u64) -> i64 {
    let Some(name) = file_name(name_ptr, name_len) else {
        return -22;
    };
    let Ok(name) = core::str::from_utf8(&name) else {
        return -22;
    };
    let name = name.trim_end_matches('\0');
    let mut tmp = [0u8; 1024];
    let cap = (cap as usize).min(tmp.len());
    if cap == 0 || !crate::mmu::user_write_ok(buf, cap as u64) {
        return -14;
    }
    match crate::fs::read_at(name, offset as u32, &mut tmp[..cap]) {
        Ok(n) => copy_out(buf, cap as u64, &tmp[..n]),
        Err(_) => -2,
    }
}

fn write_file(name_ptr: u64, name_len: u64, buf: u64, len: u64, flags: u64) -> i64 {
    let Some(name) = file_name(name_ptr, name_len) else {
        return -22;
    };
    let Ok(name) = core::str::from_utf8(&name) else {
        return -22;
    };
    let name = name.trim_end_matches('\0');
    if name != "BLOCK.TMP" && name != "BLOCK.IDX" && !name.ends_with(".NFO") {
        return -22;
    }
    if len > 1024 || !crate::mmu::user_slice_ok(buf, len) {
        return -14;
    }
    let mut tmp = [0u8; 1024];
    let n = copy_in(buf, len, &mut tmp);
    let result = if flags & 1 != 0 {
        crate::fs::write_new(name, &tmp[..n])
    } else {
        crate::fs::append_bytes(name, &tmp[..n])
    };
    if result.is_ok() {
        n as i64
    } else {
        -5
    }
}

fn swing(from_ptr: u64, from_len: u64, to_ptr: u64, to_len: u64) -> i64 {
    let Some(from) = file_name(from_ptr, from_len) else {
        return -22;
    };
    let Some(to) = file_name(to_ptr, to_len) else {
        return -22;
    };
    let Ok(from) = core::str::from_utf8(&from) else {
        return -22;
    };
    let Ok(to) = core::str::from_utf8(&to) else {
        return -22;
    };
    let from = from.trim_end_matches('\0');
    let to = to.trim_end_matches('\0');
    if from != "BLOCK.TMP" {
        return -22;
    }
    if crate::fs::swing_file(from, to).is_ok() {
        0
    } else {
        -5
    }
}

fn file_len(ptr: u64, len: u64) -> i64 {
    let Some(name) = file_name(ptr, len) else {
        return -22;
    };
    let Ok(name) = core::str::from_utf8(&name) else {
        return -22;
    };
    let name = name.trim_end_matches('\0');
    match crate::fs::file_len(name) {
        Ok(n) => n as i64,
        Err(_) => 0,
    }
}

fn mtime(ptr: u64, len: u64) -> i64 {
    let Some(name) = file_name(ptr, len) else {
        return -22;
    };
    let Ok(name) = core::str::from_utf8(&name) else {
        return -22;
    };
    let name = name.trim_end_matches('\0');
    match crate::fs::file_time(name) {
        Ok(stamp) => fat_unix(stamp),
        Err(_) => 0,
    }
}

fn fat_unix(stamp: embedded_sdmmc::Timestamp) -> i64 {
    let year = 1970 + stamp.year_since_1970 as i64;
    let month = stamp.zero_indexed_month as i64 + 1;
    let day = stamp.zero_indexed_day as i64 + 1;
    let mut y = year;
    let mut m = month;
    if m <= 2 {
        y -= 1;
        m += 12;
    }
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m - 3) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    days * 86400 + stamp.hours as i64 * 3600 + stamp.minutes as i64 * 60 + stamp.seconds as i64
}

fn unix_now() -> i64 {
    crate::clock::unix_secs().unwrap_or(0)
}

fn read_ca(ptr: u64, cap: u64) -> i64 {
    let mut tmp = [0u8; 2048];
    let n = match crate::fs::read_at(blocklist::CA_NAME, 0, &mut tmp) {
        Ok(n) => n,
        Err(_) => return 0,
    };
    copy_out(ptr, cap, &tmp[..n])
}

fn copy_in(ptr: u64, len: u64, out: &mut [u8]) -> usize {
    let n = (len as usize).min(out.len());
    if n == 0 || !crate::mmu::user_slice_ok(ptr, n as u64) {
        return 0;
    }
    crate::mmu::set_pan(false);
    unsafe {
        core::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), n);
    }
    crate::mmu::set_pan(true);
    n
}

fn copy_out(ptr: u64, cap: u64, data: &[u8]) -> i64 {
    let n = data.len().min(cap as usize);
    if n == 0 {
        return 0;
    }
    if !crate::mmu::user_write_ok(ptr, n as u64) {
        return -14;
    }
    crate::mmu::set_pan(false);
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, n);
    }
    crate::mmu::set_pan(true);
    n as i64
}
