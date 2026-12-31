#![no_std]
#![no_main]

extern crate alloc;

core::arch::global_asm!(include_str!("../../user-common/start.s"));

mod fetch;

use alloc::vec::Vec;
use core::panic::PanicInfo;

mod syscall {
    #![allow(dead_code)]
    include!("../../user-common/syscall.rs");
}

mod heap {
    include!("../../user-common/alloc.rs");
}

use syscall::{sys, time_ms, BLOCK, EXIT, LOG, NET_READY, YIELD};

const INDEX: &str = blocklist::INDEX_NAME;
const TEMP: &str = blocklist::TEMP_NAME;

/// Milliseconds before the downloader tries one list again. The unix
/// timer and the fetch log use the same count in seconds.
const FETCH_RETRY_MS: u64 = 60_000;
const FETCH_RETRY_SECS: u64 = FETCH_RETRY_MS / 1_000;

pub(crate) const HEAP_VA: usize = 0x1_000A_0000;
pub(crate) const ALLOC_SIZE: usize = 1536 * 1024;

#[global_allocator]
static HEAP: heap::Heap = heap::Heap;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    log("block panic\n");
    sys(EXIT, 1, 0, 0, 0, 0, 0);
    loop {}
}

fn log(text: &str) {
    let _ = sys(LOG, text.as_ptr() as u64, text.len() as u64, 0, 0, 0, 0);
}

fn log_fetch(url: &str, reason: Option<&str>) {
    blocklist::fetch_log::write_fetch_log(url, reason, FETCH_RETRY_SECS, log);
}

fn sleep_ms(ms: u64) {
    let end = time_ms().saturating_add(ms);
    while time_ms() < end {
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
}

fn block(op: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    sys(BLOCK, op, a1, a2, a3, a4, a5)
}

fn file_read(name: &str, offset: u64, buf: &mut [u8]) -> i64 {
    block(
        7,
        name.as_ptr() as u64,
        name.len() as u64,
        offset,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
    )
}

fn file_write(name: &str, data: &[u8], truncate: bool) -> bool {
    block(
        8,
        name.as_ptr() as u64,
        name.len() as u64,
        data.as_ptr() as u64,
        data.len() as u64,
        if truncate { 1 } else { 0 },
    ) >= 0
}

fn file_mtime(name: &str) -> i64 {
    block(10, name.as_ptr() as u64, name.len() as u64, 0, 0, 0)
}

fn file_len(name: &str) -> i64 {
    block(15, name.as_ptr() as u64, name.len() as u64, 0, 0, 0)
}

fn unix_now() -> i64 {
    block(11, 0, 0, 0, 0, 0)
}

/// Block op 23. Clean holds the card; this pass retries on the next tick.
fn sd_cleaning() -> bool {
    block(23, 0, 0, 0, 0, 0) == 1
}

/// Block op 24. Marks a list refresh so clean can see it. `false` means
/// clean claimed the card first and this pass should wait.
fn set_refreshing(on: bool) -> bool {
    block(24, u64::from(on), 0, 0, 0, 0) == 1
}

fn refresh_may_start(due: bool) -> bool {
    blocklist::sd_files::refresh_may_start(due, sd_cleaning())
}

const NLIST: usize = blocklist::LIST_CAP;

struct Entry {
    url: alloc::string::String,
    enabled: bool,
}

struct Cfg {
    enabled: bool,
    epoch: u64,
    refresh: i64,
    lists: Vec<Entry>,
    allow: Vec<alloc::string::String>,
}

/// Block handoff (syscall op 5) in 1024-byte slices. A short read is the end, not a silent cut.
fn load_cfg() -> Cfg {
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    let mut off = 0u64;
    loop {
        let n = block(5, buf.as_mut_ptr() as u64, buf.len() as u64, off, 0, 0);
        if n <= 0 {
            break;
        }
        let n = n as usize;
        if n > buf.len() {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        off = off.saturating_add(n as u64);
        if n < buf.len() || raw.len() >= blocklist::HANDOFF_MAX {
            break;
        }
    }
    let text = core::str::from_utf8(&raw).unwrap_or("");
    let parsed = blocklist::decode_handoff(text);
    let mut lists = Vec::new();
    for list in parsed.lists {
        if lists.len() >= NLIST {
            break;
        }
        lists.push(Entry {
            url: list.url,
            enabled: list.enabled,
        });
    }
    Cfg {
        enabled: parsed.enabled,
        epoch: parsed.epoch,
        refresh: parsed.refresh,
        lists,
        allow: parsed.allow,
    }
}

fn active_changed(left: &Cfg, right: &Cfg) -> bool {
    let mut a = left.lists.iter().filter(|list| list.enabled);
    let mut b = right.lists.iter().filter(|list| list.enabled);
    loop {
        match (a.next(), b.next()) {
            (None, None) => return false,
            (Some(left), Some(right)) if left.url == right.url => {}
            _ => return true,
        }
    }
}

fn note(index: u8, name: &str, url: &str, err: &str, entries: u32, mtime: i64, next: i64) {
    let mut buf = [0u8; 256];
    if name.len() > 12 || url.len() > 160 || err.len() > 48 {
        return;
    }
    buf[0] = index;
    buf[1..1 + name.len()].copy_from_slice(name.as_bytes());
    buf[13] = url.len() as u8;
    buf[14] = err.len() as u8;
    buf[16..20].copy_from_slice(&entries.to_le_bytes());
    buf[20..28].copy_from_slice(&mtime.to_le_bytes());
    buf[28..36].copy_from_slice(&next.to_le_bytes());
    let mut n = 36;
    buf[n..n + url.len()].copy_from_slice(url.as_bytes());
    n += url.len();
    buf[n..n + err.len()].copy_from_slice(err.as_bytes());
    n += err.len();
    let _ = block(6, buf.as_ptr() as u64, n as u64, 0, 0, 0);
}

fn resolvers(out: &mut [[u8; 4]]) -> usize {
    let mut buf = [0u8; 320];
    let n = sys(14, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n <= 0 {
        return 0;
    }
    let end = (n as usize).min(buf.len());
    ntp::parse_resolvers(&buf[..end], out)
}

/// Interface address and mask. Block op 18. A short read leaves both zero,
/// so a cross-host redirect still refuses the special ranges and any
/// resolver address, and does not invent a subnet.
fn iface_scope() -> blocklist::redirect::Scope {
    let mut buf = [0u8; 8];
    let n = block(18, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    if n != 8 {
        return blocklist::redirect::Scope {
            own: [0; 4],
            mask: [0; 4],
        };
    }
    let mut own = [0u8; 4];
    let mut mask = [0u8; 4];
    own.copy_from_slice(&buf[..4]);
    mask.copy_from_slice(&buf[4..]);
    blocklist::redirect::Scope { own, mask }
}

fn read_soft(name: &str, off: u64, buf: &mut [u8]) -> i64 {
    let mut tries = 0;
    loop {
        let n = file_read(name, off, buf);
        if n >= 0 || tries >= 4 {
            return n;
        }
        tries += 1;
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
}

fn load_file(name: &str) -> Result<u32, &'static str> {
    let mut off = 0u64;
    let mut chunk = [0u8; 1024];
    let mut split = blocklist::LineSplit::new();
    let mut count = 0u32;
    loop {
        let n = read_soft(name, off, &mut chunk);
        if n < 0 {
            return Err("disk");
        }
        if n == 0 || count >= blocklist::LIST_MAX_ENTRIES as u32 {
            break;
        }
        off += n as u64;
        split.push(&chunk[..n as usize], |line| {
            count = count.saturating_add(feed_line(line));
        });
        if off > blocklist::LIST_MAX_BYTES as u64 {
            break;
        }
        // Back to the owner so a query is not stuck behind the rest of the file.
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
    split.finish(|line| {
        count = count.saturating_add(feed_line(line));
    });
    Ok(count)
}

fn list_name(url: &str) -> alloc::string::String {
    let raw = blocklist::list_file(url);
    alloc::string::String::from(core::str::from_utf8(&raw).unwrap_or("BAD.LST"))
}

fn meta_name(url: &str) -> alloc::string::String {
    let raw = blocklist::meta_file(url);
    alloc::string::String::from(core::str::from_utf8(&raw).unwrap_or("BAD.NFO"))
}

/// Entries in a complete sidecar, when the list file matches it. A short
/// file from an older build has no sidecar and is not loaded.
fn cache_entries(url: &str) -> Option<u32> {
    let list = list_name(url);
    let len = file_len(&list);
    if len <= 0 {
        return None;
    }
    let meta = meta_name(url);
    let mut buf = [0u8; 64];
    let n = file_read(&meta, 0, &mut buf);
    if n <= 0 {
        return None;
    }
    let decoded = blocklist::decode_cache_meta(&buf[..n as usize])?;
    if blocklist::cache_is_complete(Some(decoded), len as u32) {
        Some(decoded.entries)
    } else {
        None
    }
}

fn cache_complete(url: &str) -> bool {
    cache_entries(url).is_some()
}

fn write_meta(url: &str, version: u32, bytes: u32, entries: u32) {
    let name = meta_name(url);
    let mut buf = [0u8; 64];
    let Some(n) = blocklist::encode_cache_meta(
        &blocklist::CacheMeta {
            version,
            bytes,
            entries,
        },
        &mut buf,
    ) else {
        return;
    };
    let _ = file_write(&name, &buf[..n], true);
}

fn feed_line(line: &[u8]) -> u32 {
    let Ok(text) = core::str::from_utf8(line) else {
        return 0;
    };
    let mut added = 0u32;
    blocklist::parse_line(text, |name| {
        if insert_name(name) {
            added += 1;
        }
    });
    added
}

fn insert_name(name: &str) -> bool {
    let hash = blocklist::name_hash(name);
    let mut tries = 0;
    loop {
        match block(1, hash, 0, 0, 0, 0) {
            1 => return true,
            // The lookup path holds the table lock for one probe. Retry
            // instead of dropping the name.
            -11 if tries < 8 => {
                tries += 1;
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
            }
            _ => return false,
        }
    }
}

fn index_lines() -> Vec<(alloc::string::String, alloc::string::String)> {
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    let mut off = 0u64;
    let mut hold = alloc::string::String::new();
    loop {
        let n = file_read(INDEX, off, &mut buf);
        if n <= 0 {
            break;
        }
        off += n as u64;
        hold.push_str(core::str::from_utf8(&buf[..n as usize]).unwrap_or(""));
    }
    for line in hold.split('\n') {
        let mut parts = line.splitn(2, ' ');
        let name = parts.next().unwrap_or("").trim();
        let url = parts.next().unwrap_or("").trim();
        if name.len() == 12 && !url.is_empty() {
            out.push((
                alloc::string::String::from(name),
                alloc::string::String::from(url),
            ));
        }
    }
    out
}

fn publish(cfg: &Cfg) -> Option<[u32; NLIST]> {
    let latest = load_cfg();
    let use_latest =
        latest.epoch != cfg.epoch || latest.enabled != cfg.enabled || active_changed(&latest, cfg);
    let cfg = if use_latest { &latest } else { cfg };
    // begin opens the inactive half. A seal step returns 1 until that half
    // is sorted and published. Yielding between steps lets the owner poll
    // the NIC, so DNS keeps answering from the other half.
    let mut misses = 0;
    loop {
        match block(0, 0, 0, 0, 0, 0) {
            0 => break,
            1 => {
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
            }
            _ => {
                misses += 1;
                if misses >= 8 {
                    // The inactive half is unfinished. Leave the published
                    // half in place and let the caller try again.
                    return None;
                }
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
            }
        }
    }
    let mut counts = [0u32; NLIST];
    let mut active = 0usize;
    let mut ready = 0usize;
    // Read once. The same answer decides whether this pass loads files and
    // whether it returns before commit.
    let boot_image = block(16, 0, 0, 0, 0, 0) == 1;
    if cfg.enabled {
        let cached = index_lines();
        let mut expect = 0u64;
        let mut load = [false; NLIST];
        for (i, list) in cfg.lists.iter().enumerate() {
            if i >= NLIST || !list.enabled {
                continue;
            }
            active += 1;
            let url = list.url.as_str();
            let name = list_name(url);
            // The index only records that a download was attempted. A file
            // without a matching sidecar is a truncated or pre-0.1.90 cache.
            if cached.iter().any(|(file, _)| file == &name) {
                if let Some(entries) = cache_entries(url) {
                    ready += 1;
                    expect = expect.saturating_add(u64::from(entries));
                    load[i] = true;
                }
            }
            // The owner polls the NIC between lists. A sidecar is small, but
            // a full set of them is not one disk read.
            let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
        }
        // Denominator for the read stage, before the first name is inserted.
        let _ = block(17, expect, 0, 0, 0, 0);
        // BLOCK.DB is already the published half. Inserting nothing and then
        // committing would drop those names until a list cache is complete.
        if active == 0 || ready > 0 || !boot_image {
            for (i, list) in cfg.lists.iter().enumerate() {
                if i >= NLIST || !load[i] {
                    continue;
                }
                match load_file(&list_name(&list.url)) {
                    Ok(n) => counts[i] = n,
                    // A short read must not be reported as a full list. The
                    // generation is still committed below so lookups are not
                    // left fail-open until the next refresh.
                    Err(_) => counts[i] = 0,
                }
            }
        }
    }
    if active > 0 && ready == 0 && boot_image {
        let shown = active.min(blocklist::LIST_CAP) as u64;
        let _ = block(14, shown, 0, 0, 0, 0);
        return Some(counts);
    }
    misses = 0;
    loop {
        match block(2, 0, 0, 0, 0, 0) {
            0 => break,
            1 => {
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
            }
            _ => {
                misses += 1;
                if misses >= 8 {
                    return None;
                }
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
            }
        }
    }
    let shown = active.min(blocklist::LIST_CAP) as u64;
    let tail = if cfg.enabled { shown } else { 0 };
    let _ = block(14, tail, 0, 0, 0, 0);
    Some(counts)
}

fn write_index(cfg: &Cfg) {
    let mut body = alloc::string::String::new();
    for list in &cfg.lists {
        if !list.enabled {
            continue;
        }
        body.push_str(&list_name(&list.url));
        body.push(' ');
        body.push_str(&list.url);
        body.push('\n');
    }
    let bytes = body.as_bytes();
    if bytes.is_empty() {
        let _ = file_write(INDEX, b"\n", true);
        return;
    }
    let mut off = 0;
    while off < bytes.len() {
        let end = (off + 1024).min(bytes.len());
        if !file_write(INDEX, &bytes[off..end], off == 0) {
            return;
        }
        off = end;
    }
}

fn fnv(data: &[u8], hash: u64) -> u64 {
    let mut h = hash;
    for byte in data {
        h ^= *byte as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn names_in_temp() -> Result<u32, &'static str> {
    let mut off = 0u64;
    let mut chunk = [0u8; 1024];
    let mut split = blocklist::LineSplit::new();
    let mut count = 0u32;
    let mut failed = false;
    loop {
        let n = read_soft(TEMP, off, &mut chunk);
        if n < 0 {
            return Err("disk");
        }
        if n == 0 {
            break;
        }
        off += n as u64;
        split.push(&chunk[..n as usize], |line| {
            count = count.saturating_add(names_in_line(line));
            if blocklist::list_refusal(0, count).is_some() {
                failed = true;
            }
        });
        if failed {
            return Ok(count);
        }
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
    split.finish(|line| {
        count = count.saturating_add(names_in_line(line));
    });
    Ok(count)
}

fn names_in_line(line: &[u8]) -> u32 {
    let Ok(text) = core::str::from_utf8(line) else {
        return 0;
    };
    let mut n = 0u32;
    blocklist::parse_line(text, |_| n = n.saturating_add(1));
    n
}

fn read_back(expect: u64, len: u64) -> bool {
    let mut check = 0xcbf29ce484222325u64;
    let mut got = 0u64;
    let mut buf = [0u8; 1024];
    while got < len {
        let n = read_soft(TEMP, got, &mut buf);
        if n <= 0 {
            return false;
        }
        let take = (n as u64).min(len - got) as usize;
        check = fnv(&buf[..take], check);
        got += take as u64;
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
    check == expect
}

fn refresh_one(
    url: &str,
    dns: &[[u8; 4]],
    unix: i64,
    scope: blocklist::redirect::Scope,
) -> Result<(), &'static str> {
    let mut total = 0usize;
    let mut hash = 0xcbf29ce484222325u64;
    let mut started = false;
    fetch::download(url, unix, dns, scope, |chunk| {
        if chunk.is_empty() {
            return Ok(());
        }
        if blocklist::list_refusal(total.saturating_add(chunk.len()), 0).is_some() {
            return Err("size");
        }
        if !file_write(TEMP, chunk, !started) {
            return Err("disk");
        }
        started = true;
        hash = fnv(chunk, hash);
        total += chunk.len();
        Ok(())
    })?;
    if total == 0 || !read_back(hash, total as u64) {
        return Err(if total == 0 { "empty" } else { "disk" });
    }
    let names = names_in_temp()?;
    if let Some(err) = blocklist::list_refusal(total, names) {
        return Err(err);
    }
    let name = list_name(url);
    // Drop any previous marker before the file moves, so a crash cannot
    // pair the new bytes with an old length.
    write_meta(url, 0, 0, 0);
    if block(
        9,
        TEMP.as_ptr() as u64,
        TEMP.len() as u64,
        name.as_ptr() as u64,
        name.len() as u64,
        0,
    ) < 0
    {
        return Err("disk");
    }
    write_meta(url, blocklist::CACHE_META_VERSION, total as u32, names);
    Ok(())
}

/// Directory time and sidecar completeness for lists not yet seen.
/// A present file with no complete sidecar is `stale`. Missing files stay
/// at mtime 0 with an empty error. Each list yields so a query is not stuck
/// behind a full set of FAT stats.
fn stat_lists(
    cfg: &Cfg,
    seen: &mut [bool; NLIST],
    fresh: &mut [bool; NLIST],
    stamp: &mut [i64; NLIST],
    errors: &mut [&str; NLIST],
) {
    if !cfg.enabled {
        return;
    }
    for (i, list) in cfg.lists.iter().enumerate() {
        if i >= NLIST || !list.enabled || seen[i] {
            continue;
        }
        let url = list.url.as_str();
        stamp[i] = file_mtime(&list_name(url));
        fresh[i] = cache_complete(url);
        seen[i] = true;
        if stamp[i] > 0 && !fresh[i] && errors[i].is_empty() {
            errors[i] = "stale";
        }
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
}

/// Configured lists, from the cache files, before a table rebuild. Entry
/// counts that the sidecar does not know are 0. mtime and the next due time
/// come from the list file; a missing file stays at 0.
fn note_from_files(cfg: &Cfg) {
    if !cfg.enabled {
        let _ = block(14, 0, 0, 0, 0, 0);
        return;
    }
    let mut slot = 0usize;
    for (i, list) in cfg.lists.iter().enumerate() {
        if i >= NLIST || !list.enabled {
            continue;
        }
        if slot >= blocklist::LIST_CAP {
            break;
        }
        let url = list.url.as_str();
        let name = list_name(url);
        let mtime = file_mtime(&name);
        let entries = cache_entries(url).unwrap_or(0);
        let err = if mtime > 0 && entries == 0 {
            "stale"
        } else {
            ""
        };
        let due = if mtime > 0 {
            mtime.saturating_add(cfg.refresh)
        } else {
            0
        };
        note(slot as u8, &name, url, err, entries, mtime, due);
        slot += 1;
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
    let _ = block(14, slot as u64, 0, 0, 0, 0);
}

fn note_lists(
    cfg: &Cfg,
    counts: &[u32; NLIST],
    errors: &[&str; NLIST],
    retry_at: &[i64; NLIST],
    stamp: &[i64; NLIST],
) {
    if !cfg.enabled {
        let _ = block(14, 0, 0, 0, 0, 0);
        return;
    }
    let mut slot = 0usize;
    for (i, list) in cfg.lists.iter().enumerate() {
        if i >= NLIST || !list.enabled {
            continue;
        }
        if slot >= blocklist::LIST_CAP {
            break;
        }
        let url = list.url.as_str();
        let name = list_name(url);
        let mtime = stamp[i];
        let due = if mtime > 0 {
            mtime.saturating_add(cfg.refresh)
        } else if retry_at[i] != 0 {
            retry_at[i]
        } else {
            0
        };
        note(
            slot as u8,
            &name,
            url,
            errors[i],
            counts[i],
            mtime,
            due,
        );
        slot += 1;
    }
    let _ = block(14, slot as u64, 0, 0, 0, 0);
}

/// The scheduled body. A download-now request calls this too, so the HTTP
/// rules, the redirect check, the TLS draw, the cache, and the retry hold
/// stay the one path. `true` means the list file was replaced.
fn apply_refresh(
    i: usize,
    url: &str,
    servers: &[[u8; 4]],
    unix: i64,
    scope: blocklist::redirect::Scope,
    now: u64,
    errors: &mut [&str; NLIST],
    next: &mut [i64; NLIST],
    hold: &mut [u64; NLIST],
    stamp: &mut [i64; NLIST],
    fresh: &mut [bool; NLIST],
    seen: &mut [bool; NLIST],
) -> bool {
    let name = list_name(url);
    match refresh_one(url, servers, unix, scope) {
        Ok(()) => {
            errors[i] = "";
            next[i] = 0;
            hold[i] = now.saturating_add(FETCH_RETRY_MS);
            stamp[i] = file_mtime(&name);
            fresh[i] = true;
            seen[i] = true;
            log_fetch(url, None);
            true
        }
        Err(err) => {
            errors[i] = err;
            if unix > 0 {
                next[i] = unix.saturating_add(FETCH_RETRY_SECS as i64);
            }
            hold[i] = now.saturating_add(FETCH_RETRY_MS);
            if let Some(line) = blocklist::redirect::log_for(err) {
                log(line);
            } else {
                log_fetch(url, Some(err));
            }
            false
        }
    }
}

fn download_record(op: u64) -> Option<blocklist::download::Asked> {
    let mut buf = [0u8; blocklist::download::RECORD_MAX];
    let n = block(
        op,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    if n < blocklist::download::HEAD as i64 {
        return None;
    }
    blocklist::download::decode(&buf[..n as usize])
}

/// Take one queued download, if the network can run it or the request no
/// longer names an enabled list. A fetch that is already running is left
/// alone. Returns whether a list file changed.
fn manual_download(
    cfg: &Cfg,
    net: bool,
    now: u64,
    unix: i64,
    errors: &mut [&str; NLIST],
    next: &mut [i64; NLIST],
    hold: &mut [u64; NLIST],
    stamp: &mut [i64; NLIST],
    fresh: &mut [bool; NLIST],
    seen: &mut [bool; NLIST],
) -> bool {
    let Some(pending) = download_record(blocklist::download::OP_READ) else {
        return false;
    };
    if pending.phase != blocklist::download::PHASE_QUEUED {
        return false;
    }
    if !refresh_may_start(true) {
        return false;
    }
    let pairs: Vec<(&str, bool)> = cfg
        .lists
        .iter()
        .map(|list| (list.url.as_str(), list.enabled))
        .collect();
    let indexes =
        blocklist::download::download_indexes(cfg.enabled, &pairs, pending.all, &pending.url);
    if !indexes.is_empty() && !net {
        return false;
    }
    if !set_refreshing(true) {
        return false;
    }
    let Some(taken) = download_record(blocklist::download::OP_TAKE) else {
        let _ = set_refreshing(false);
        return false;
    };
    blocklist::fetch_log::write_download_now(taken.all, &taken.url, log);
    let mut changed = false;
    if net {
        let mut servers = [[0u8; 4]; 16];
        let servers_n = resolvers(&mut servers);
        let scope = iface_scope();
        for i in indexes {
            if i >= NLIST || i >= cfg.lists.len() || !cfg.lists[i].enabled {
                continue;
            }
            let url = cfg.lists[i].url.as_str();
            if apply_refresh(
                i,
                url,
                &servers[..servers_n],
                unix,
                scope,
                now,
                errors,
                next,
                hold,
                stamp,
                fresh,
                seen,
            ) {
                changed = true;
            }
        }
    }
    let _ = block(blocklist::download::OP_FINISH, 0, 0, 0, 0, 0);
    let _ = set_refreshing(false);
    changed
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    log("block start\n");
    fetch::ensure_dns();
    // A task that died mid-fetch leaves the slot running. Clearing that
    // here does not drop a request that is still queued.
    let _ = block(blocklist::download::OP_FINISH, 0, 0, 0, 0, 0);
    let _ = set_refreshing(false);
    let _ = block(13, 1, 0, 0, 0, 0);
    let mut cfg = load_cfg();
    let mut applied: Option<u64> = None;
    let mut counts = [0u32; NLIST];
    let mut errors = [""; NLIST];
    let mut next = [0i64; NLIST];
    let mut hold = [0u64; NLIST];
    // Directory time and the sidecar are read once. The steady loop then
    // sleeps, so a DNS query is not queued behind a FAT stat.
    let mut seen = [false; NLIST];
    let mut fresh = [false; NLIST];
    let mut stamp = [0i64; NLIST];
    // A download that could not commit the table has to be published on a
    // later pass. The config epoch does not change for that case.
    let mut pending = false;
    // The cached-table read and sort runs for minutes. Publish the configured
    // rows first so /status is not an empty list for that whole pass.
    note_from_files(&cfg);
    if let Some(published) = publish(&cfg) {
        counts = published;
        applied = Some(cfg.epoch);
        let _ = block(13, 2, 0, 0, 0, 0);
    }
    loop {
        let now = time_ms();
        let unix = unix_now();
        let loaded = load_cfg();
        if loaded.refresh != cfg.refresh || loaded.allow != cfg.allow {
            // The kernel already installed the allow list. Rebuilding the
            // domain table here would unpublish names that did not change.
            cfg.refresh = loaded.refresh;
            cfg.allow = loaded.allow.clone();
        }
        if sd_cleaning() {
            note_lists(&cfg, &counts, &errors, &next, &stamp);
            sleep_ms(1000);
            continue;
        }
        if blocklist::needs_table_reload(
            applied,
            loaded.epoch,
            loaded.enabled != cfg.enabled,
            active_changed(&loaded, &cfg),
        ) {
            let _ = block(13, 1, 0, 0, 0, 0);
            // The index is what `publish` loads from. Write it first so a
            // list that was disabled and then enabled is eligible again.
            if active_changed(&loaded, &cfg) || loaded.enabled != cfg.enabled {
                write_index(&loaded);
            }
            // Same early rows as boot: the rebuild below can take minutes.
            note_from_files(&loaded);
            if let Some(published) = publish(&loaded) {
                cfg = loaded;
                applied = Some(cfg.epoch);
                counts = published;
                let _ = block(13, 2, 0, 0, 0, 0);
                errors = [""; NLIST];
                next = [0; NLIST];
                seen = [false; NLIST];
                fresh = [false; NLIST];
                stamp = [0; NLIST];
                // The retry hold belongs to the previous URL. A new list should
                // download on this pass, not after that timer.
                hold = [0; NLIST];
                pending = false;
            }
        }
        stat_lists(&cfg, &mut seen, &mut fresh, &mut stamp, &mut errors);
        let net = sys(NET_READY, 0, 0, 0, 0, 0, 0) == 1;
        let mut changed = manual_download(
            &cfg,
            net,
            now,
            unix,
            &mut errors,
            &mut next,
            &mut hold,
            &mut stamp,
            &mut fresh,
            &mut seen,
        );
        if cfg.enabled && net {
            let mut servers = [[0u8; 4]; 16];
            let servers_n = resolvers(&mut servers);
            let scope = iface_scope();
            for (i, list) in cfg.lists.iter().enumerate() {
                if i >= NLIST || !list.enabled {
                    continue;
                }
                let url = list.url.as_str();
                let aged =
                    stamp[i] <= 0 || (unix > 0 && unix >= stamp[i].saturating_add(cfg.refresh));
                // A truncated cache is due even when its directory time is
                // still inside the refresh window. HTTPS waits for a clock
                // so the certificate can be checked.
                let due = if url.starts_with("https://") {
                    unix > 0 && (!fresh[i] || aged)
                } else {
                    !fresh[i] || aged
                };
                if !due || (next[i] != 0 && (unix <= 0 || unix < next[i])) || now < hold[i] {
                    continue;
                }
                if !refresh_may_start(true) || !set_refreshing(true) {
                    continue;
                }
                if apply_refresh(
                    i,
                    url,
                    &servers[..servers_n],
                    unix,
                    scope,
                    now,
                    &mut errors,
                    &mut next,
                    &mut hold,
                    &mut stamp,
                    &mut fresh,
                    &mut seen,
                ) {
                    changed = true;
                }
                let _ = set_refreshing(false);
            }
            // A click during the pass waits until that fetch returns, then
            // runs once. It does not start a second fetch beside this one.
            if manual_download(
                &cfg,
                net,
                now,
                unix,
                &mut errors,
                &mut next,
                &mut hold,
                &mut stamp,
                &mut fresh,
                &mut seen,
            ) {
                changed = true;
            }
        }
        if changed {
            cfg = load_cfg();
            write_index(&cfg);
            pending = true;
        }
        if pending {
            if sd_cleaning() {
                note_lists(&cfg, &counts, &errors, &next, &stamp);
                sleep_ms(1000);
                continue;
            }
            let _ = block(13, 1, 0, 0, 0, 0);
            if let Some(next_counts) = publish(&cfg) {
                counts = next_counts;
                applied = Some(cfg.epoch);
                pending = false;
                let _ = block(13, 2, 0, 0, 0, 0);
            }
        }
        note_lists(&cfg, &counts, &errors, &next, &stamp);
        sleep_ms(1000);
    }
}
