//! `BLOCK.DB` on the card, and the boot load into `.hashes`.
//!
//! The bytes are the stage 3 image: a 32-byte `BLKDB1` header and then
//! the sorted hashes. A publish writes that image to `BLKDB.TMP` and
//! renames it onto `BLOCK.DB` only after the whole body is on the card.
//! Boot publishes the image only after the header, the length, the
//! checksum, and the hash order all match. A miss, a short file, or a
//! bad checksum leaves the live table unpublished.

use core::sync::atomic::{AtomicBool, Ordering};

use blocklist::compact;
use spin::Mutex;

use crate::boot_rec;

const TMP: &str = "BLKDB.TMP";

static BOOT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Job {
    on: bool,
    index: u64,
    generation: u64,
    count: u64,
    checksum: u64,
    /// 0 while hashing the published half, 1 while writing the body.
    phase: u8,
    cursor: u64,
    fnv: u64,
}

impl Job {
    const fn idle() -> Self {
        Self {
            on: false,
            index: 0,
            generation: 0,
            count: 0,
            checksum: 0,
            phase: 0,
            cursor: 0,
            fnv: 0,
        }
    }
}

static JOB: Mutex<Job> = Mutex::new(Job::idle());

const CHUNK: usize = 4096;

fn region() -> Option<&'static mut [u8]> {
    let start = crate::block_mem::hash_start();
    let size = crate::block_mem::hash_size();
    if start.is_null() || size < 64 || !(start as usize).is_multiple_of(8) {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts_mut(start, size) })
}

/// The boot image is still the published half. A source commit clears it.
pub fn boot_loaded() -> bool {
    BOOT.load(Ordering::Acquire)
}

/// The published half changed. Drop the boot flag and save the new image.
///
/// An empty publish while blocking is off is the block task's idle start.
/// Writing `BLOCK.DB` then races the firmware writer on a card that is not
/// using the table. The file stays absent, which boot treats as unpublished.
pub fn note_published() {
    BOOT.store(false, Ordering::Release);
    if !crate::config_manager::block_wants_table() {
        *JOB.lock() = Job::idle();
        return;
    }
    arm();
}

/// Forget a save and delete the card image. Used when the lists are dropped.
pub fn cancel() {
    *JOB.lock() = Job::idle();
    BOOT.store(false, Ordering::Release);
    let _ = crate::fs::delete_file(TMP);
    let _ = crate::fs::delete_file(compact::DB_NAME);
}

/// One chunk of the save. The main loop calls this between DNS polls.
pub fn poll() {
    let job = *JOB.lock();
    if !job.on {
        return;
    }
    let next = if job.phase == 0 {
        hash_step(&job)
    } else {
        write_step(&job)
    };
    let mut guard = JOB.lock();
    if guard.generation != job.generation || guard.index != job.index {
        return;
    }
    *guard = next;
}

/// Load `BLOCK.DB` into the inactive half and publish it when it checks out.
///
/// Runs before the block task and the DNS task start. A query is not
/// answered during the read. The watchdog is petted between chunks.
pub fn load() {
    if !crate::config_manager::block_wants_table() {
        return;
    }
    match load_file() {
        Load::Idle => {}
        Load::Missing => crate::disklog::line("block db missing"),
        Load::Loaded => {
            BOOT.store(true, Ordering::Release);
            crate::disklog::line("block db loaded");
        }
        Load::Rejected => crate::disklog::line("block db rejected"),
    }
}

enum Load {
    Idle,
    Missing,
    Loaded,
    Rejected,
}

fn load_file() -> Load {
    let len = match crate::fs::file_len(compact::DB_NAME) {
        Ok(n) => n,
        Err(crate::fs::FsError::NotInitialized) => return Load::Idle,
        Err(crate::fs::FsError::Io { detail, .. }) if detail == "NotFound" => {
            return Load::Missing;
        }
        Err(_) => return Load::Rejected,
    };
    if (len as u64) < compact::DB_HEADER_LEN as u64 {
        return Load::Rejected;
    }
    let mut state = Reader {
        len: len as u64,
        got: 0,
        header: [0; compact::DB_HEADER_LEN],
        header_n: 0,
        ready: false,
        bad: false,
        count: 0,
        expect: 0,
        sum: 0,
        prev: 0,
        seen: 0,
        index: 0,
        carry: [0; 8],
        carry_n: 0,
        copied: 0,
    };
    if crate::fs::read_through(compact::DB_NAME, |chunk| state.push(chunk)).is_err() {
        return Load::Rejected;
    }
    if state.bad
        || !state.ready
        || state.got != state.len
        || state.carry_n != 0
        || state.seen != state.count
        || state.sum != state.expect
    {
        return Load::Rejected;
    }
    let Some(mem) = region() else {
        return Load::Rejected;
    };
    let Some(half) = compact::live_half_mut(mem, state.index) else {
        return Load::Rejected;
    };
    if !compact::live_install(half, state.count) {
        return Load::Rejected;
    }
    compact::live_set_active(mem, state.index);
    Load::Loaded
}

struct Reader {
    len: u64,
    got: u64,
    header: [u8; compact::DB_HEADER_LEN],
    header_n: usize,
    ready: bool,
    bad: bool,
    count: u64,
    expect: u64,
    sum: u64,
    prev: u64,
    seen: u64,
    index: u64,
    carry: [u8; 8],
    carry_n: usize,
    copied: usize,
}

impl Reader {
    fn push(&mut self, chunk: &[u8]) -> bool {
        crate::boot::stage(boot_rec::STAGE_FS);
        if self.bad {
            return false;
        }
        let room = self.len.saturating_sub(self.got) as usize;
        if room == 0 {
            return false;
        }
        let take = chunk.len().min(room);
        self.got += take as u64;
        if !self.feed(&chunk[..take]) {
            self.bad = true;
            return false;
        }
        !self.bad && self.got < self.len
    }

    fn feed(&mut self, mut bytes: &[u8]) -> bool {
        if self.header_n < compact::DB_HEADER_LEN {
            let need = compact::DB_HEADER_LEN - self.header_n;
            let take = need.min(bytes.len());
            self.header[self.header_n..self.header_n + take].copy_from_slice(&bytes[..take]);
            self.header_n += take;
            bytes = &bytes[take..];
            if self.header_n < compact::DB_HEADER_LEN {
                return true;
            }
            if !self.open_header() {
                return false;
            }
        }
        if bytes.is_empty() {
            return true;
        }
        self.take_body(bytes)
    }

    fn open_header(&mut self) -> bool {
        let header = match compact::parse_header(&self.header, self.len) {
            Ok(header) => header,
            Err(_) => return false,
        };
        let Some(mem) = region() else {
            return false;
        };
        if header.count > compact::live_slots(mem.len()) as u64 {
            return false;
        }
        let index = compact::live_inactive(mem);
        let Some(half) = compact::live_half_mut(mem, index) else {
            return false;
        };
        if !compact::live_open(half) {
            return false;
        }
        self.count = header.count;
        self.expect = header.checksum;
        self.sum = compact::checksum_start(header.count);
        self.index = index;
        self.ready = true;
        true
    }

    fn take_body(&mut self, mut bytes: &[u8]) -> bool {
        if self.carry_n > 0 {
            let need = 8 - self.carry_n;
            let take = need.min(bytes.len());
            self.carry[self.carry_n..self.carry_n + take].copy_from_slice(&bytes[..take]);
            self.carry_n += take;
            bytes = &bytes[take..];
            if self.carry_n < 8 {
                return true;
            }
            let full = self.carry;
            self.carry_n = 0;
            if !self.accept(&full) {
                return false;
            }
        }
        let aligned = bytes.len() - bytes.len() % 8;
        if aligned > 0 && !self.accept(&bytes[..aligned]) {
            return false;
        }
        let tail = &bytes[aligned..];
        self.carry[..tail.len()].copy_from_slice(tail);
        self.carry_n = tail.len();
        true
    }

    fn accept(&mut self, bytes: &[u8]) -> bool {
        self.sum = compact::checksum_feed(self.sum, bytes);
        match compact::scan_hashes(bytes, self.prev, self.seen) {
            Ok((prev, seen)) => {
                self.prev = prev;
                self.seen = seen;
            }
            Err(_) => return false,
        }
        let at = self.copied;
        let Some(mem) = region() else {
            return false;
        };
        let Some(half) = compact::live_half_mut(mem, self.index) else {
            return false;
        };
        let Some(body) = compact::live_body_mut(half) else {
            return false;
        };
        if at + bytes.len() > body.len() {
            return false;
        }
        body[at..at + bytes.len()].copy_from_slice(bytes);
        self.copied = at + bytes.len();
        true
    }
}

fn arm() {
    let Some(mem) = region() else {
        return;
    };
    let Some(cur) = compact::live_published(mem) else {
        *JOB.lock() = Job::idle();
        return;
    };
    let count = cur.hashes.len() as u64;
    let Some(total) = compact::file_bytes(count) else {
        return;
    };
    if total > u32::MAX as u64 {
        return;
    }
    *JOB.lock() = Job {
        on: true,
        index: cur.index,
        generation: cur.generation,
        count,
        checksum: 0,
        phase: 0,
        cursor: 0,
        fnv: compact::checksum_start(count),
    };
}

fn same(cur: &compact::Published<'_>, job: &Job) -> bool {
    cur.index == job.index
        && cur.generation == job.generation
        && cur.hashes.len() as u64 == job.count
}

fn hash_step(job: &Job) -> Job {
    let mut next = *job;
    {
        let Some(mem) = region() else {
            return Job::idle();
        };
        let Some(cur) = compact::live_published(mem) else {
            return Job::idle();
        };
        if !same(&cur, job) {
            return Job::idle();
        }
        let start = job.cursor as usize;
        let end = (start + CHUNK / 8).min(cur.hashes.len());
        let mut buf = [0u8; CHUNK];
        let mut filled = 0;
        for hash in &cur.hashes[start..end] {
            buf[filled..filled + 8].copy_from_slice(&hash.to_le_bytes());
            filled += 8;
        }
        next.fnv = compact::checksum_feed(job.fnv, &buf[..filled]);
        next.cursor = end as u64;
    }
    if next.cursor != job.count {
        return next;
    }
    next.checksum = next.fnv;
    next.phase = 1;
    next.cursor = 0;
    let mut header = [0u8; compact::DB_HEADER_LEN];
    compact::write_header(&mut header, job.count, next.checksum);
    if crate::fs::write_new(TMP, &header).is_err() {
        fail_save();
        return Job::idle();
    }
    next
}

fn write_step(job: &Job) -> Job {
    let body = job.count.saturating_mul(8);
    if job.cursor >= body {
        return finish(job);
    }
    let mut next = *job;
    let mut buf = [0u8; CHUNK];
    let filled = {
        let Some(mem) = region() else {
            return Job::idle();
        };
        let Some(cur) = compact::live_published(mem) else {
            return Job::idle();
        };
        if !same(&cur, job) {
            return Job::idle();
        }
        let start = (job.cursor as usize) / 8;
        let left = ((body - job.cursor) as usize) / 8;
        let take = left.min(CHUNK / 8);
        let mut n = 0;
        for hash in &cur.hashes[start..start + take] {
            buf[n..n + 8].copy_from_slice(&hash.to_le_bytes());
            n += 8;
        }
        n
    };
    if crate::fs::append_bytes(TMP, &buf[..filled]).is_err() {
        fail_save();
        return Job::idle();
    }
    next.cursor += filled as u64;
    if next.cursor >= body {
        finish(&next)
    } else {
        next
    }
}

fn finish(job: &Job) -> Job {
    let still = {
        let Some(mem) = region() else {
            return Job::idle();
        };
        matches!(compact::live_published(mem), Some(cur) if same(&cur, job))
    };
    if !still {
        let _ = crate::fs::delete_file(TMP);
        return Job::idle();
    }
    let total = compact::DB_HEADER_LEN as u64 + job.count.saturating_mul(8);
    let len = crate::fs::file_len(TMP).ok().map(|n| n as u64);
    if len != Some(total) || crate::fs::swing_file(TMP, compact::DB_NAME).is_err() {
        fail_save();
        return Job::idle();
    }
    crate::disklog::line("block db saved");
    Job::idle()
}

fn fail_save() {
    let _ = crate::fs::delete_file(TMP);
    crate::disklog::line("block db save failed");
}
