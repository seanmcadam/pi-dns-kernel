//! Domain table in the hash region, plus the blocker's syscalls.
//!
//! A lookup reads the published sorted half and does not take the rebuild
//! lock. The other half can be filled and sealed without changing answers.
//! If the blocker is not running, or that half is unpublished, the answer
//! is "not blocked" and DNS keeps going.

use core::sync::atomic::{AtomicU16, AtomicU64, AtomicU8, Ordering};

use blocklist::{self, URL_MAX};
use spin::Mutex;

use crate::block_mem;

const ALLOW_LEN: usize = 253;
const URL_KEEP: usize = 160;
const ERR_KEEP: usize = 48;

static LOCK: Mutex<()> = Mutex::new(());
/// Which half `begin` opened. Inserts and `commit` keep using it. The
/// active half is not touched, so a lookup does not take this lock.
static SCRUB_HALF: AtomicU64 = AtomicU64::new(0);
/// Bumped when a config apply drops the published lists. A scrub that
/// started before the bump must not commit those names back.
static DROP_TICK: AtomicU64 = AtomicU64::new(0);
static SCRUB_TICK: AtomicU64 = AtomicU64::new(0);
static BLOCKED: AtomicU64 = AtomicU64::new(0);
static STATE: AtomicU8 = AtomicU8::new(0);
/// Sidecar entry total for the read stage. Zero until the blocker sums it.
static EXPECT: AtomicU64 = AtomicU64::new(0);
/// Stage code in the low byte, percent in the high byte. One store so a
/// status read cannot pair a new stage with the previous percent.
static PROGRESS: AtomicU16 = AtomicU16::new(0);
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
/// One download-now request. Not the rebuild lock: a status read must not
/// wait on a sort, and a post must not stall a lookup.
static FETCH: Mutex<blocklist::download::Slot> = Mutex::new(blocklist::download::Slot::empty());

const _: () = assert!(crate::task::HTTP_SLOT == blocklist::download::HTTP_SLOT);
const _: () = assert!(crate::task::BLOCK_SLOT == blocklist::download::BLOCK_SLOT_NUM);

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
            blocklist::compact::live_unpublish(mem);
        }
    }
    // The saved image would put those names back on the next boot.
    crate::block_db::cancel();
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
    let start = block_mem::hash_start();
    let size = block_mem::hash_size();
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
    if blocklist::compact::live_contains(mem, blocklist::name_hash(name)) {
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
        if len > 0 && blocklist::compact::allow_covers(bytes, &store[i][..len]) {
            return true;
        }
        i += 1;
    }
    false
}

pub fn call(op: u64, args: [u64; 5]) -> i64 {
    if let Some(gated) = blocklist::gate::block_mutate(op) {
        let caller = crate::percpu::slot();
        if !blocklist::gate::permit(caller, gated) {
            return blocklist::gate::refusal(gated);
        }
    }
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
        13 => set_state(args[0] as u8),
        17 => {
            // The read denominator. A later insert or seal step samples it.
            EXPECT.store(args[0], Ordering::Relaxed);
            refresh_open_progress();
            0
        }
        14 => clear_rows(args[0]),
        15 => file_len(args[0], args[1]),
        16 => i64::from(crate::block_db::boot_loaded()),
        // Address and mask, 4 bytes each, network order. The downloader
        // refuses a cross-host redirect into that subnet.
        18 => write_iface(args[0], args[1]),
        // Download now. Op 19 stores one request (HTTP task). Op 20 takes
        // it (block task). Op 21 clears a running request (block task).
        // Op 22 copies the phase. None of them fetch or write BLOCK.JSN.
        blocklist::download::OP_POST => post_fetch(args[0], args[1], args[2]),
        blocklist::download::OP_TAKE => take_fetch(args[0], args[1]),
        blocklist::download::OP_FINISH => finish_fetch(),
        blocklist::download::OP_READ => read_fetch(args[0], args[1]),
        _ => -22,
    }
}

fn post_fetch(kind: u64, ptr: u64, len: u64) -> i64 {
    let caller = crate::percpu::slot();
    if caller != blocklist::download::HTTP_SLOT {
        return blocklist::download::DENIED;
    }
    let all = match kind {
        0 => true,
        1 => false,
        _ => return blocklist::download::BAD,
    };
    let mut raw = [0u8; blocklist::download::URL_MAX];
    let url = if all {
        if len != 0 {
            return blocklist::download::BAD;
        }
        ""
    } else {
        if len == 0 || len > blocklist::download::URL_MAX as u64 {
            return blocklist::download::BAD;
        }
        let n = copy_in(ptr, len, &mut raw);
        if n != len as usize {
            return blocklist::download::BAD;
        }
        match core::str::from_utf8(&raw[..n]) {
            Ok(text) => text,
            Err(_) => return blocklist::download::BAD,
        }
    };
    FETCH.lock().post(caller, all, url)
}

fn take_fetch(ptr: u64, cap: u64) -> i64 {
    let need = blocklist::download::RECORD_MAX as u64;
    if cap < need || !crate::mmu::user_write_ok(ptr, need) {
        return -14;
    }
    let mut tmp = [0u8; blocklist::download::RECORD_MAX];
    let rc = FETCH.lock().take(crate::percpu::slot(), &mut tmp);
    if rc <= 0 {
        return rc;
    }
    copy_out(ptr, cap, &tmp[..rc as usize])
}

fn finish_fetch() -> i64 {
    FETCH.lock().finish(crate::percpu::slot())
}

fn read_fetch(ptr: u64, cap: u64) -> i64 {
    let mut tmp = [0u8; blocklist::download::RECORD_MAX];
    let n = FETCH.lock().encode_into(&mut tmp);
    copy_out(ptr, cap, &tmp[..n])
}

fn write_iface(ptr: u64, cap: u64) -> i64 {
    if cap < 8 {
        return -22;
    }
    let (ip, mask) = crate::net::iface_net();
    let mut raw = [0u8; 8];
    raw[..4].copy_from_slice(&ip);
    raw[4..].copy_from_slice(&mask);
    copy_out(ptr, cap, &raw)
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
    let idx = blocklist::compact::live_inactive(mem);
    SCRUB_HALF.store(idx, Ordering::Relaxed);
    SCRUB_TICK.store(DROP_TICK.load(Ordering::Acquire), Ordering::Relaxed);
    let Some(half) = blocklist::compact::live_half_mut(mem, idx) else {
        return -5;
    };
    if blocklist::compact::live_open(half) {
        note_progress(half);
        0
    } else {
        -5
    }
}

/// `1` loading, `2` up, `0` down. Anything else is ignored.
///
/// Entering loading starts the label at read 0%. Leaving loading drops the
/// stage so a finished rebuild does not keep the last in-progress sample.
fn set_state(state: u8) -> i64 {
    if state > 2 {
        return 0;
    }
    STATE.store(state, Ordering::Relaxed);
    EXPECT.store(0, Ordering::Relaxed);
    if state == 1 {
        store_progress(blocklist::compact::STAGE_READ, 0);
    } else {
        store_progress(blocklist::compact::STAGE_NONE, 0);
    }
    0
}

fn store_progress(stage: u8, percent: u8) {
    let word = u16::from(stage) | (u16::from(percent) << 8);
    PROGRESS.store(word, Ordering::Relaxed);
}

fn load_progress() -> (u8, u8) {
    let word = PROGRESS.load(Ordering::Relaxed);
    ((word & 0xff) as u8, (word >> 8) as u8)
}

fn note_progress(half: &[u8]) {
    let (stage, percent) =
        blocklist::compact::live_rebuild_progress(half, EXPECT.load(Ordering::Relaxed));
    store_progress(stage, percent);
}

/// Recompute from the open half. A published half is left alone so the
/// sealed sample stored before the flip stays until the state leaves loading.
fn refresh_open_progress() {
    let Some(_guard) = LOCK.try_lock() else {
        return;
    };
    let Some(mem) = region() else {
        return;
    };
    let idx = SCRUB_HALF.load(Ordering::Relaxed);
    let Some(half) = blocklist::compact::live_half(mem, idx) else {
        return;
    };
    let gen = blocklist::compact::live_generation(half);
    if gen == 0 || gen.is_multiple_of(2) {
        return;
    }
    note_progress(half);
}

fn insert(hash: u64) -> i64 {
    let Some(_guard) = LOCK.try_lock() else {
        return -11;
    };
    let Some(mem) = region() else {
        return -5;
    };
    let Some(half) = blocklist::compact::live_half_mut(mem, SCRUB_HALF.load(Ordering::Relaxed))
    else {
        return -5;
    };
    if blocklist::compact::live_append(half, hash) {
        note_progress(half);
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
        return -1;
    }
    let Some(mem) = region() else {
        return -5;
    };
    let idx = SCRUB_HALF.load(Ordering::Relaxed);
    let sealed = {
        let Some(half) = blocklist::compact::live_half_mut(mem, idx) else {
            return -5;
        };
        blocklist::compact::live_seal(half, blocklist::compact::SEAL_OPS)
    };
    // 1 means the sort is still running. The caller yields so the owner
    // can poll DNS. Lookups keep reading the other half.
    if !sealed {
        if let Some(half) = blocklist::compact::live_half(mem, idx) {
            note_progress(half);
        }
        return 1;
    }
    let publish = {
        let Some(half) = blocklist::compact::live_half_mut(mem, idx) else {
            return -5;
        };
        // Sample while the generation is still odd. Publishing makes it
        // even, and that would look like a half that is not open.
        note_progress(half);
        let gen = blocklist::compact::live_generation(half);
        if gen != 0 && !gen.is_multiple_of(2) {
            blocklist::compact::live_publish(half);
            true
        } else {
            false
        }
    };
    if publish {
        blocklist::compact::live_set_active(mem, idx);
        // The boot image is no longer the published half. Save this one.
        crate::block_db::note_published();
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
    // Byte 0 is down, loading, or up. Bytes 1 and 2 are the rebuild stage
    // code and that stage's percent. They stay 0 unless a rebuild is in
    // progress, so a finished rebuild does not keep the last sample.
    out[0] = state;
    if state == 1 {
        let (stage, percent) = load_progress();
        out[1] = stage;
        out[2] = percent.min(100);
    } else {
        out[1] = 0;
        out[2] = 0;
    }
    let (domains, size) = if let Some(mem) = region() {
        (blocklist::compact::live_count(mem), mem.len() as u64)
    } else {
        (0, block_mem::hash_size() as u64)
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
    if name == blocklist::INDEX_NAME || name == blocklist::TEMP_NAME || name == blocklist::CA_NAME {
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
    if name != blocklist::TEMP_NAME && name != blocklist::INDEX_NAME && !name.ends_with(".NFO") {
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
    if from != blocklist::TEMP_NAME {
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
