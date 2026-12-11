//! One download-now request from the block page to `block-el0`.
//!
//! The HTTP task posts. The block task takes the request and fetches with
//! the same path as a scheduled refresh. A second post while one request
//! is queued or running does not store another. The slot is kernel memory,
//! so the page can return before the fetch starts.

use alloc::string::String;
use alloc::vec::Vec;

use super::random::BLOCK_SLOT;

/// Supervisor slot of the HTTP task. Matches `kernel` `task::HTTP_SLOT`.
pub const HTTP_SLOT: usize = 1;
/// Supervisor slot of the block-list task.
pub const BLOCK_SLOT_NUM: usize = BLOCK_SLOT;

/// Wrong task. The slot is not changed. Same value as [`crate::gate::DENIED`].
pub const DENIED: i64 = -4;
/// The request does not fit the slot.
pub const BAD: i64 = -22;
/// Stored. The block task has not taken it yet.
pub const POST_QUEUED: i64 = 0;
/// A request is already queued or running. This post stored nothing.
pub const POST_BUSY: i64 = 1;

pub const PHASE_IDLE: u8 = 0;
pub const PHASE_QUEUED: u8 = 1;
pub const PHASE_RUNNING: u8 = 2;
pub const KIND_ALL: u8 = 0;
pub const KIND_ONE: u8 = 1;

/// `config::BLOCK_URL_LEN`. A list URL is not longer than this.
pub const URL_MAX: usize = 160;
pub const HEAD: usize = 4;
pub const RECORD_MAX: usize = HEAD + URL_MAX;

/// Block syscall ops. 19 posts, 20 takes, 21 finishes, 22 copies.
pub const OP_POST: u64 = 19;
pub const OP_TAKE: u64 = 20;
pub const OP_FINISH: u64 = 21;
pub const OP_READ: u64 = 22;

const _: () = assert!(BLOCK_SLOT_NUM == 7);
const _: () = assert!(HTTP_SLOT == 1);
const _: () = assert!(RECORD_MAX == 164);

/// The one outstanding download-now request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    phase: u8,
    all: bool,
    url: [u8; URL_MAX],
    url_len: u8,
}

impl Slot {
    pub const fn empty() -> Self {
        Self {
            phase: PHASE_IDLE,
            all: true,
            url: [0; URL_MAX],
            url_len: 0,
        }
    }

    /// HTTP task only. `all` ignores `url` and requires it to be empty.
    /// A one-list request stores `url` and does not replace a busy slot.
    pub fn post(&mut self, caller: usize, all: bool, url: &str) -> i64 {
        if !super::gate::permit(caller, super::gate::Op::BlockPost) {
            return DENIED;
        }
        if all {
            if !url.is_empty() {
                return BAD;
            }
        } else if url.is_empty() || url.len() > URL_MAX || !url.is_ascii() {
            return BAD;
        }
        if self.phase != PHASE_IDLE {
            return POST_BUSY;
        }
        self.all = all;
        self.url = [0; URL_MAX];
        let bytes = url.as_bytes();
        self.url[..bytes.len()].copy_from_slice(bytes);
        self.url_len = bytes.len() as u8;
        self.phase = PHASE_QUEUED;
        POST_QUEUED
    }

    /// Block task only. Copies the record with phase running, then marks
    /// the slot running. A short `out` leaves the slot queued.
    pub fn take(&mut self, caller: usize, out: &mut [u8]) -> i64 {
        if !super::gate::permit(caller, super::gate::Op::BlockTake) {
            return DENIED;
        }
        if self.phase != PHASE_QUEUED {
            return 0;
        }
        let n = self.encode(PHASE_RUNNING, out);
        if n == 0 {
            return BAD;
        }
        self.phase = PHASE_RUNNING;
        n as i64
    }

    /// Block task only. Clears a running request. A queued request stays,
    /// so a restart does not drop a click that has not started.
    pub fn finish(&mut self, caller: usize) -> i64 {
        if !super::gate::permit(caller, super::gate::Op::BlockFinish) {
            return DENIED;
        }
        if self.phase == PHASE_RUNNING {
            *self = Self::empty();
        }
        0
    }

    /// Phase, kind, and URL. Any task. Does not change the slot.
    pub fn encode_into(&self, out: &mut [u8]) -> usize {
        self.encode(self.phase, out)
    }

    fn encode(&self, phase: u8, out: &mut [u8]) -> usize {
        let ul = self.url_len as usize;
        if out.len() < HEAD + ul {
            return 0;
        }
        out[0] = phase;
        out[1] = if self.all { KIND_ALL } else { KIND_ONE };
        out[2] = self.url_len;
        out[3] = 0;
        out[HEAD..HEAD + ul].copy_from_slice(&self.url[..ul]);
        HEAD + ul
    }
}

/// What [`decode`] read from a take or a status copy.
pub struct Asked {
    pub phase: u8,
    pub all: bool,
    pub url: String,
}

pub fn decode(bytes: &[u8]) -> Option<Asked> {
    if bytes.len() < HEAD {
        return None;
    }
    let phase = bytes[0];
    if phase > PHASE_RUNNING {
        return None;
    }
    let kind = bytes[1];
    if kind > KIND_ONE {
        return None;
    }
    let n = bytes[2] as usize;
    if bytes.len() < HEAD + n {
        return None;
    }
    let url = core::str::from_utf8(&bytes[HEAD..HEAD + n]).ok()?;
    Some(Asked {
        phase,
        all: kind == KIND_ALL,
        url: String::from(url),
    })
}

/// Indexes this request should fetch. Blocking off, a missing URL, and a
/// disabled URL fetch nothing. `All` is every enabled list, in order.
pub fn download_indexes(enabled: bool, lists: &[(&str, bool)], all: bool, url: &str) -> Vec<usize> {
    if !enabled {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (index, (list_url, on)) in lists.iter().enumerate() {
        if !on {
            continue;
        }
        if all || *list_url == url {
            out.push(index);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(slot: &Slot) -> Asked {
        let mut buf = [0u8; RECORD_MAX];
        let n = slot.encode_into(&mut buf);
        decode(&buf[..n]).unwrap()
    }

    #[test]
    fn a_post_queues_once_and_a_second_post_does_not_replace_it() {
        let mut slot = Slot::empty();
        assert_eq!(slot.post(BLOCK_SLOT_NUM, true, ""), DENIED);
        assert_eq!(view(&slot).phase, PHASE_IDLE);

        assert_eq!(slot.post(HTTP_SLOT, false, ""), BAD);
        assert_eq!(slot.post(HTTP_SLOT, true, "http://example.com/a"), BAD);
        assert_eq!(slot.post(HTTP_SLOT, false, "not ascii é"), BAD);
        assert_eq!(slot.post(HTTP_SLOT, false, &"u".repeat(URL_MAX + 1)), BAD);
        assert_eq!(view(&slot).phase, PHASE_IDLE);

        let url = "http://10.0.2.2/a.txt?x=1";
        assert_eq!(slot.post(HTTP_SLOT, false, url), POST_QUEUED);
        let queued = view(&slot);
        assert_eq!(queued.phase, PHASE_QUEUED);
        assert!(!queued.all);
        assert_eq!(queued.url, url);

        assert_eq!(slot.post(HTTP_SLOT, true, ""), POST_BUSY);
        assert_eq!(
            slot.post(HTTP_SLOT, false, "http://10.0.2.2/b.txt"),
            POST_BUSY
        );
        let still = view(&slot);
        assert_eq!(still.phase, PHASE_QUEUED);
        assert_eq!(still.url, url);
    }

    #[test]
    fn take_marks_running_and_finish_clears_only_that() {
        let mut slot = Slot::empty();
        assert_eq!(slot.post(HTTP_SLOT, true, ""), POST_QUEUED);
        let mut tiny = [0u8; 3];
        assert_eq!(slot.take(BLOCK_SLOT_NUM, &mut tiny), BAD);
        assert_eq!(view(&slot).phase, PHASE_QUEUED);

        assert_eq!(slot.take(HTTP_SLOT, &mut [0u8; RECORD_MAX]), DENIED);
        let mut out = [0u8; RECORD_MAX];
        let n = slot.take(BLOCK_SLOT_NUM, &mut out);
        assert!(n >= HEAD as i64);
        let taken = decode(&out[..n as usize]).unwrap();
        assert_eq!(taken.phase, PHASE_RUNNING);
        assert!(taken.all);
        assert_eq!(view(&slot).phase, PHASE_RUNNING);
        assert_eq!(slot.take(BLOCK_SLOT_NUM, &mut out), 0);
        assert_eq!(
            slot.post(HTTP_SLOT, false, "http://10.0.2.2/c.txt"),
            POST_BUSY
        );
        assert!(view(&slot).all);

        assert_eq!(slot.finish(HTTP_SLOT), DENIED);
        assert_eq!(view(&slot).phase, PHASE_RUNNING);
        assert_eq!(slot.finish(BLOCK_SLOT_NUM), 0);
        assert_eq!(view(&slot).phase, PHASE_IDLE);
        assert_eq!(slot.finish(BLOCK_SLOT_NUM), 0);

        assert_eq!(
            slot.post(HTTP_SLOT, false, "http://10.0.2.2/c.txt"),
            POST_QUEUED
        );
        assert_eq!(slot.finish(BLOCK_SLOT_NUM), 0);
        assert_eq!(view(&slot).phase, PHASE_QUEUED);
        assert_eq!(view(&slot).url, "http://10.0.2.2/c.txt");
    }

    #[test]
    fn indexes_skip_a_disabled_feature_and_a_disabled_list() {
        let lists = [
            ("http://example.com/a", true),
            ("http://example.com/off", false),
            ("http://example.com/b", true),
        ];
        assert!(download_indexes(false, &lists, true, "").is_empty());
        assert_eq!(download_indexes(true, &lists, true, ""), vec![0, 2]);
        assert_eq!(
            download_indexes(true, &lists, false, "http://example.com/b"),
            vec![2]
        );
        assert!(download_indexes(true, &lists, false, "http://example.com/off").is_empty());
        assert!(download_indexes(true, &lists, false, "http://example.com/missing").is_empty());
        assert_eq!(
            download_indexes(true, &lists, false, "http://example.com/a"),
            vec![0]
        );
    }
}
