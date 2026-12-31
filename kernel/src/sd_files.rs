//! Inventory and cleanup of reclaimable FAT root files.
//!
//! Classification lives in [`blocklist::sd_files`]. This module builds the
//! live refs, lists the root, and deletes only after a fresh classify under
//! the volume lock. User space never names a file.

use alloc::string::String;
use alloc::vec::Vec;
use blocklist::sd_files::{self, CleanGate, Refs};

const EBUSY: i64 = -16;
const EINVAL: i64 = -4;
const EIO: i64 = -5;
const EFAULT: i64 = -2;

/// Card exclusion shared with the writers `busy()` already watched.
/// Clean holds `cleaning` for the whole delete pass. The block task
/// sets `refreshing` around a list download.
static GATE: CleanGate = CleanGate::new();

/// True while `clean()` is deleting. Writers retry on a later tick.
pub fn cleaning() -> bool {
    GATE.cleaning()
}

/// Block task only. Marks a scheduled or manual list refresh.
pub fn set_refreshing(on: bool) -> bool {
    if on {
        GATE.try_begin_refresh()
    } else {
        GATE.end_refresh();
        true
    }
}

/// HTTP-only. Op 0 copies inventory text at an offset. Op 1 deletes the
/// categories in `mask` and returns the count removed.
pub fn syscall(args: [u64; 6]) -> i64 {
    if !blocklist::gate::permit(crate::percpu::slot(), blocklist::gate::Op::SdFiles) {
        return blocklist::gate::refusal(blocklist::gate::Op::SdFiles);
    }
    match args[0] {
        0 => inventory_copy(args[1], args[2], args[3]),
        1 => clean(args[1] as u32),
        _ => EINVAL,
    }
}

fn writers_busy() -> bool {
    !crate::fw::idle()
        || crate::block_db::saving()
        || crate::block_tab::loading()
        || !crate::block_tab::fetch_idle()
        || crate::config_manager::net_look()
        || GATE.refreshing()
}

fn busy() -> bool {
    cleaning() || writers_busy()
}

fn inventory_copy(ptr: u64, cap: u64, offset: u64) -> i64 {
    if cap == 0 || cap > 4096 || !crate::mmu::user_write_ok(ptr, cap) {
        return EFAULT;
    }
    let text = inventory_text();
    let start = offset as usize;
    if start >= text.len() {
        return 0;
    }
    let end = (start + cap as usize).min(text.len());
    let slice = &text.as_bytes()[start..end];
    if write_user(ptr, slice) {
        slice.len() as i64
    } else {
        EFAULT
    }
}

fn inventory_text() -> String {
    let mut out = String::new();
    if busy() {
        out.push_str("busy 1\n");
    } else {
        out.push_str("busy 0\n");
    }
    out.push_str("crash count ");
    push_u32(&mut out, crash_count());
    out.push('\n');

    let mut rows: Vec<(String, u32, bool)> = Vec::new();
    let mut config_jsn = false;
    let mut log_jsn = false;
    let mut block_jsn = false;
    let _ = crate::fs::list_root(|name, size, is_dir| {
        if !is_dir {
            if name.eq_ignore_ascii_case(crate::fs::CONFIG_NAME) {
                config_jsn = true;
            } else if name.eq_ignore_ascii_case(crate::fs::LOG_CONFIG_NAME) {
                log_jsn = true;
            } else if name.eq_ignore_ascii_case(crate::fs::BLOCK_CONFIG_NAME) {
                block_jsn = true;
            }
        }
        rows.push((String::from(name), size, is_dir));
    });
    let urls = url_list();
    let stems = stems_of(&urls);
    let refs = Refs {
        stems: &stems,
        log_archives: crate::config_manager::log_limits().1,
        config_jsn,
        log_jsn,
        block_jsn,
    };
    for (name, size, is_dir) in rows {
        let class = sd_files::classify(&name, is_dir, &refs);
        out.push_str(class.label());
        out.push(' ');
        out.push_str(&name);
        out.push(' ');
        push_u32(&mut out, size);
        out.push('\n');
    }
    out
}

fn clean(mask: u32) -> i64 {
    if mask == 0 || mask & !sd_files::MASK_ALL != 0 {
        return EINVAL;
    }
    let Some(_hold) = GATE.try_begin_clean(writers_busy) else {
        return EBUSY;
    };
    let mut names: Vec<String> = Vec::new();
    let text = inventory_text();
    for line in text.lines() {
        let mut parts = line.split(' ');
        let Some(category) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let bit = match category {
            "scratch" => sd_files::MASK_SCRATCH,
            "orphan" => sd_files::MASK_ORPHAN,
            "oldlog" => sd_files::MASK_OLDLOG,
            _ => 0,
        };
        if bit & mask != 0 {
            names.push(String::from(name));
        }
    }
    let mut deleted = 0i64;
    for name in names {
        if writers_busy() {
            return EBUSY;
        }
        match delete_one(&name, mask) {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(_) => return EIO,
        }
    }
    deleted
}

fn delete_one(name: &str, mask: u32) -> Result<bool, crate::fs::FsError> {
    let urls = url_list();
    let stems = stems_of(&urls);
    let archives = crate::config_manager::log_limits().1;
    crate::fs::delete_root_if(name, |listed, _, is_dir, config_jsn, log_jsn, block_jsn| {
        let refs = Refs {
            stems: &stems,
            log_archives: archives,
            config_jsn,
            log_jsn,
            block_jsn,
        };
        sd_files::classify(listed, is_dir, &refs).bit() & mask != 0
    })
    .map(|got| got.is_some())
}

fn url_list() -> Vec<String> {
    let mut urls = Vec::new();
    crate::config_manager::block_urls(&mut urls);
    urls
}

fn stems_of(urls: &[String]) -> Vec<[u8; 8]> {
    urls.iter().map(|url| sd_files::stem_of_url(url)).collect()
}

fn crash_count() -> u32 {
    let mut n = 0u32;
    let mut seq = 0u32;
    while seq < 8 {
        if crate::fs::crash_exists(crash_name(seq)) {
            n += 1;
        }
        seq += 1;
    }
    n
}

fn crash_name(seq: u32) -> &'static str {
    match seq {
        0 => "CRASH000.TXT",
        1 => "CRASH001.TXT",
        2 => "CRASH002.TXT",
        3 => "CRASH003.TXT",
        4 => "CRASH004.TXT",
        5 => "CRASH005.TXT",
        6 => "CRASH006.TXT",
        _ => "CRASH007.TXT",
    }
}

fn push_u32(out: &mut String, mut value: u32) {
    if value == 0 {
        out.push('0');
        return;
    }
    let mut digits = [0u8; 10];
    let mut n = 0usize;
    while value > 0 {
        digits[n] = b'0' + (value % 10) as u8;
        value /= 10;
        n += 1;
    }
    while n > 0 {
        n -= 1;
        out.push(digits[n] as char);
    }
}

fn write_user(ptr: u64, src: &[u8]) -> bool {
    if !crate::mmu::user_write_ok(ptr, src.len() as u64) {
        return false;
    }
    crate::mmu::set_pan(false);
    unsafe {
        core::ptr::copy_nonoverlapping(src.as_ptr(), ptr as *mut u8, src.len());
    }
    crate::mmu::set_pan(true);
    true
}
