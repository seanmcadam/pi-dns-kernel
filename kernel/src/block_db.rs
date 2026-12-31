//! `BLOCK.DB` on the card, and the boot load into an allocated half.
//!
//! The bytes are the 32-byte `BLKDB1` layout and then the sorted hashes.
//! A publish writes that image to `BLKDB.TMP` and
//! renames it onto `BLOCK.DB` only after the whole body is on the card.
//! Boot publishes the image only after the header, the length, the
//! checksum, and the hash order all match. A miss, a short file, or a
//! bad checksum leaves the live table unpublished. An allocation that
//! does not fit the hash pool is the same miss: the kernel stays up.

use core::sync::atomic::{AtomicBool, Ordering};

use blocklist::compact;
use spin::Mutex;

use crate::boot_rec;

const TMP: &str = "BLKDB.TMP";

static BOOT: AtomicBool = AtomicBool::new(false);
/// A publish arrived while SD clean held the card. `poll` arms the save
/// after clean drops the flag.
static DEFER: AtomicBool = AtomicBool::new(false);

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

fn table() -> &'static blocklist::table::LiveTable {
    crate::block_mem::table()
}

/// The boot image is still the published half. A source commit clears it.
pub fn boot_loaded() -> bool {
    BOOT.load(Ordering::Acquire)
}

/// True while `BLOCK.DB` is being hashed or written.
pub fn saving() -> bool {
    JOB.lock().on
}

/// The published half changed. Drop the boot flag and save the new image.
///
/// An empty publish while blocking is off is the block task's idle start.
/// Writing `BLOCK.DB` then races the firmware writer on a card that is not
/// using the table. The file stays absent, which boot treats as unpublished.
pub fn note_published() {
    BOOT.store(false, Ordering::Release);
    if !crate::config_manager::block_wants_table() {
        DEFER.store(false, Ordering::Release);
        *JOB.lock() = Job::idle();
        return;
    }
    if crate::sd_files::cleaning() {
        DEFER.store(true, Ordering::Release);
        return;
    }
    arm();
}

/// Forget a save and delete the card image. Used when the lists are dropped.
pub fn cancel() {
    DEFER.store(false, Ordering::Release);
    *JOB.lock() = Job::idle();
    BOOT.store(false, Ordering::Release);
    let _ = crate::fs::delete_file(TMP);
    let _ = crate::fs::delete_file(compact::DB_NAME);
}

/// One chunk of the save. The main loop calls this between DNS polls.
pub fn poll() {
    crate::block_mem::table().reclaim();
    if crate::sd_files::cleaning() {
        return;
    }
    if DEFER.swap(false, Ordering::AcqRel) {
        if crate::config_manager::block_wants_table() {
            arm();
        }
    }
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
        carry: [0; 8],
        carry_n: 0,
        copied: 0,
    };
    if crate::fs::read_through(compact::DB_NAME, |chunk| state.push(chunk)).is_err() {
        table().unload();
        return Load::Rejected;
    }
    if state.bad
        || !state.ready
        || state.got != state.len
        || state.carry_n != 0
        || state.seen != state.count
        || state.sum != state.expect
    {
        table().unload();
        return Load::Rejected;
    }
    if !table().install_open(state.count) {
        table().unload();
        return Load::Rejected;
    }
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
        if !table().boot_prepare(header.count) {
            return false;
        }
        self.count = header.count;
        self.expect = header.checksum;
        self.sum = compact::checksum_start(header.count);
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
        let Some(body) = table().boot_body_mut() else {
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
    let Some((index, generation, count)) = table().published_meta() else {
        *JOB.lock() = Job::idle();
        return;
    };
    let Some(total) = compact::file_bytes(count) else {
        return;
    };
    if total > u32::MAX as u64 {
        return;
    }
    *JOB.lock() = Job {
        on: true,
        index,
        generation,
        count,
        checksum: 0,
        phase: 0,
        cursor: 0,
        fnv: compact::checksum_start(count),
    };
}

fn same_meta(job: &Job) -> bool {
    matches!(
        table().published_meta(),
        Some((index, generation, count))
            if index == job.index && generation == job.generation && count == job.count
    )
}

fn hash_step(job: &Job) -> Job {
    let mut next = *job;
    {
        if !same_meta(job) {
            return Job::idle();
        }
        let start = job.cursor as usize;
        let hashed = table().published_copy(|cur| {
            let end = (start + CHUNK / 8).min(cur.hashes.len());
            let mut buf = [0u8; CHUNK];
            let mut filled = 0;
            for hash in &cur.hashes[start..end] {
                buf[filled..filled + 8].copy_from_slice(&hash.to_le_bytes());
                filled += 8;
            }
            (end, buf, filled)
        });
        let Some((end, buf, filled)) = hashed else {
            return Job::idle();
        };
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
        if !same_meta(job) {
            return Job::idle();
        }
        let start = (job.cursor as usize) / 8;
        let left = ((body - job.cursor) as usize) / 8;
        let take = left.min(CHUNK / 8);
        let copied = table().published_copy(|cur| {
            let mut n = 0;
            for hash in &cur.hashes[start..start + take] {
                buf[n..n + 8].copy_from_slice(&hash.to_le_bytes());
                n += 8;
            }
            n
        });
        match copied {
            Some(n) => n,
            None => return Job::idle(),
        }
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
    if !same_meta(job) {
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
