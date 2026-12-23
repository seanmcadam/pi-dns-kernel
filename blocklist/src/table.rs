//! Dynamically allocated DNS block-list halves.
//!
//! One published half answers lookups. A rebuild allocates the other half
//! to the list being built, seals it, then swaps. The previous half stays
//! readable until every in-flight lookup has left it, then that memory
//! returns to the pool. A failed allocation leaves the published half
//! unchanged.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::compact::{
    self, half_bytes, live_append, live_contains_half, live_count_half, live_generation,
    live_install, live_open, live_publish, live_published_half, live_seal, Published,
};
use crate::pool::Pool;

/// Smallest rebuild allocation, in names. Later inserts grow the half.
pub const START_SLOTS: usize = 64;

struct Half {
    ptr: AtomicUsize,
    len: AtomicUsize,
}

impl Half {
    const fn empty() -> Self {
        Self {
            ptr: AtomicUsize::new(0),
            len: AtomicUsize::new(0),
        }
    }
}

struct PoolLock {
    held: AtomicBool,
    pool: UnsafeCell<Pool>,
}

unsafe impl Sync for PoolLock {}

impl PoolLock {
    const fn new() -> Self {
        Self {
            held: AtomicBool::new(false),
            pool: UnsafeCell::new(Pool::empty()),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Pool) -> R) -> R {
        while self
            .held
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let out = f(unsafe { &mut *self.pool.get() });
        self.held.store(false, Ordering::Release);
        out
    }
}

/// Live table over one [`Pool`]. Mutations are serialized by the caller.
/// Lookups only read atomics and the published half.
pub struct LiveTable {
    pool: PoolLock,
    halves: [Half; 2],
    active: AtomicU64,
    readers: AtomicU32,
    retired_ptr: AtomicUsize,
    retired_len: AtomicUsize,
    ready: AtomicU32,
}

unsafe impl Sync for LiveTable {}

impl LiveTable {
    pub const fn empty() -> Self {
        Self {
            pool: PoolLock::new(),
            halves: [Half::empty(), Half::empty()],
            active: AtomicU64::new(0),
            readers: AtomicU32::new(0),
            retired_ptr: AtomicUsize::new(0),
            retired_len: AtomicUsize::new(0),
            ready: AtomicU32::new(0),
        }
    }

    /// Bind the table to `[start, end)`. Safe to call once at boot.
    ///
    /// # Safety
    ///
    /// The range must be writable kernel RAM, unused, and stay mapped.
    pub unsafe fn init(&self, start: *mut u8, end: *mut u8) {
        self.pool.with(|pool| pool.init(start, end));
        self.ready.store(1, Ordering::Release);
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) == 1
    }

    pub fn pool_size(&self) -> usize {
        self.pool.with(|pool| pool.size())
    }

    pub fn pool_used(&self) -> usize {
        self.pool.with(|pool| pool.used())
    }

    pub fn allocated(&self) -> usize {
        let mut n = 0usize;
        for half in &self.halves {
            n = n.saturating_add(half.len.load(Ordering::Acquire));
        }
        n.saturating_add(self.retired_len.load(Ordering::Acquire))
    }

    /// Drop a retired half once no lookup is still inside the table.
    pub fn reclaim(&self) -> bool {
        if self.readers.load(Ordering::SeqCst) != 0 {
            return false;
        }
        let ptr = self.retired_ptr.swap(0, Ordering::SeqCst);
        self.retired_len.store(0, Ordering::SeqCst);
        if ptr == 0 {
            return true;
        }
        self.pool
            .with(|pool| unsafe { pool.dealloc(ptr as *mut u8) });
        true
    }

    fn half_slice(&self, index: u64) -> Option<&[u8]> {
        let slot = &self.halves[(index as usize) & 1];
        let ptr = slot.ptr.load(Ordering::Acquire);
        let len = slot.len.load(Ordering::Acquire);
        if ptr == 0 || len < compact::HALF_HEAD {
            return None;
        }
        Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
    }

    #[allow(clippy::mut_from_ref)]
    fn half_slice_mut(&self, index: u64) -> Option<&mut [u8]> {
        let slot = &self.halves[(index as usize) & 1];
        let ptr = slot.ptr.load(Ordering::Acquire);
        let len = slot.len.load(Ordering::Acquire);
        if ptr == 0 || len < compact::HALF_HEAD {
            return None;
        }
        Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) })
    }

    fn set_half(&self, index: u64, ptr: *mut u8, len: usize) {
        let slot = &self.halves[(index as usize) & 1];
        slot.len.store(len, Ordering::Release);
        slot.ptr.store(ptr as usize, Ordering::Release);
    }

    fn take_half(&self, index: u64) -> (*mut u8, usize) {
        let slot = &self.halves[(index as usize) & 1];
        let ptr = slot.ptr.swap(0, Ordering::SeqCst) as *mut u8;
        let len = slot.len.swap(0, Ordering::SeqCst);
        (ptr, len)
    }

    fn alloc_bytes(&self, bytes: usize) -> Option<*mut u8> {
        self.pool.with(|pool| unsafe { pool.alloc(bytes) })
    }

    fn free_ptr(&self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        self.pool.with(|pool| unsafe { pool.dealloc(ptr) });
    }

    fn replace_half(&self, index: u64, names: usize) -> bool {
        let Some(bytes) = half_bytes(names) else {
            return false;
        };
        let old_len = self.halves[(index as usize) & 1]
            .len
            .load(Ordering::Acquire);
        if old_len >= bytes && old_len != 0 {
            return true;
        }
        let Some(new_ptr) = self.alloc_bytes(bytes) else {
            return false;
        };
        if old_len != 0 {
            let old_ptr = self.halves[(index as usize) & 1]
                .ptr
                .load(Ordering::Acquire) as *const u8;
            if !old_ptr.is_null() {
                unsafe {
                    core::ptr::copy_nonoverlapping(old_ptr, new_ptr, old_len.min(bytes));
                }
            }
        }
        let (old_ptr, _) = self.take_half(index);
        self.set_half(index, new_ptr, bytes);
        self.free_ptr(old_ptr);
        true
    }

    /// Index a rebuild should fill.
    pub fn inactive(&self) -> u64 {
        1 - (self.active.load(Ordering::Acquire) & 1)
    }

    pub fn active_index(&self) -> u64 {
        self.active.load(Ordering::Acquire) & 1
    }

    /// Allocate or reuse the inactive half and open it for appends.
    ///
    /// `false` means the allocation failed or a retired half is still in
    /// use. The published half is not touched.
    pub fn begin(&self, slots: usize) -> bool {
        if !self.ready() {
            return false;
        }
        if !self.reclaim() {
            return false;
        }
        let idx = self.inactive();
        let want = slots.max(START_SLOTS);
        if !self.replace_half(idx, want) {
            return false;
        }
        let Some(half) = self.half_slice_mut(idx) else {
            return false;
        };
        live_open(half)
    }

    /// Grow the open inactive half so one more hash fits. `false` is OOM.
    pub fn grow_inactive(&self) -> bool {
        let idx = self.inactive();
        let Some(half) = self.half_slice(idx) else {
            return false;
        };
        if live_generation(half).is_multiple_of(2) {
            return false;
        }
        let old_slots = compact::half_slots(half.len());
        let new_slots = old_slots.saturating_mul(2).max(old_slots + 1);
        self.replace_half(idx, new_slots)
    }

    /// Size the open half to `slots` when that is larger than it is now.
    pub fn ensure_slots(&self, slots: usize) -> bool {
        let idx = self.inactive();
        let Some(half) = self.half_slice(idx) else {
            return false;
        };
        if live_generation(half).is_multiple_of(2) {
            return false;
        }
        if slots <= compact::half_slots(half.len()) {
            return true;
        }
        self.replace_half(idx, slots)
    }

    pub fn append(&self, hash: u64) -> bool {
        let idx = self.inactive();
        loop {
            let Some(half) = self.half_slice_mut(idx) else {
                return false;
            };
            if live_append(half, hash) {
                return true;
            }
            if live_generation(half).is_multiple_of(2) {
                return false;
            }
            if !self.grow_inactive() {
                return false;
            }
        }
    }

    pub fn open_half(&self) -> Option<&[u8]> {
        self.half_slice(self.inactive())
    }

    #[allow(clippy::mut_from_ref)]
    pub fn open_half_mut(&self) -> Option<&mut [u8]> {
        self.half_slice_mut(self.inactive())
    }

    /// Seal up to `ops` steps. `true` means the half is sorted.
    pub fn seal_step(&self, ops: usize) -> bool {
        let Some(half) = self.open_half_mut() else {
            return true;
        };
        live_seal(half, ops)
    }

    /// Shrink the sealed inactive half to its unique count, then publish
    /// and swap. The previous published half is retired, not freed yet.
    /// The half must already be sealed. A sealed count of zero frees both
    /// halves instead of keeping an empty 40-byte table.
    pub fn finish_publish(&self) -> bool {
        let idx = self.inactive();
        self.shrink_open();
        let Some(half) = self.half_slice(idx) else {
            return false;
        };
        let gen = live_generation(half);
        if gen == 0 || gen.is_multiple_of(2) {
            return false;
        }
        if sealed_count(half) == 0 {
            self.unload();
            return true;
        }
        let Some(half) = self.half_slice_mut(idx) else {
            return false;
        };
        live_publish(half);
        self.swap_to(idx);
        true
    }

    /// Seal fully, then [`Self::finish_publish`]. Host tests use this.
    pub fn publish_open(&self) -> bool {
        loop {
            if self.seal_step(compact::SEAL_OPS) {
                break;
            }
        }
        self.finish_publish()
    }

    fn shrink_open(&self) {
        let idx = self.inactive();
        let Some(half) = self.half_slice(idx) else {
            return;
        };
        let count = sealed_count(half);
        let Some(want) = half_bytes(count) else {
            return;
        };
        if want >= half.len() {
            return;
        }
        let Some(new_ptr) = self.alloc_bytes(want) else {
            return;
        };
        unsafe {
            core::ptr::copy_nonoverlapping(half.as_ptr(), new_ptr, want);
        }
        let (old_ptr, _) = self.take_half(idx);
        self.set_half(idx, new_ptr, want);
        self.free_ptr(old_ptr);
    }

    fn swap_to(&self, idx: u64) {
        let prev = self.active.load(Ordering::Acquire) & 1;
        self.active.store(idx & 1, Ordering::SeqCst);
        if prev != (idx & 1) {
            let (ptr, len) = self.take_half(prev);
            if !ptr.is_null() {
                self.retire(ptr, len);
            }
        }
        let _ = self.reclaim();
    }

    fn retire(&self, ptr: *mut u8, len: usize) {
        while !self.reclaim() {
            core::hint::spin_loop();
        }
        self.retired_len.store(len, Ordering::SeqCst);
        self.retired_ptr.store(ptr as usize, Ordering::SeqCst);
    }

    /// Publish `count` hashes already stored in the open half. Used by boot.
    pub fn install_open(&self, count: u64) -> bool {
        let idx = self.inactive();
        let Some(half) = self.half_slice_mut(idx) else {
            return false;
        };
        if !live_install(half, count) {
            return false;
        }
        if count == 0 {
            self.unload();
            return true;
        }
        self.swap_to(idx);
        true
    }

    /// Allocate the inactive half for a boot image of `count` hashes.
    pub fn boot_prepare(&self, count: u64) -> bool {
        let Ok(slots) = usize::try_from(count) else {
            return false;
        };
        self.begin(slots.max(1))
    }

    #[allow(clippy::mut_from_ref)]
    pub fn boot_body_mut(&self) -> Option<&mut [u8]> {
        let half = self.open_half_mut()?;
        compact::live_body_mut(half)
    }

    /// Drop every published name and free both halves once lookups drain.
    pub fn unload(&self) {
        let active = self.active_index();
        if let Some(half) = self.half_slice_mut(active) {
            if half.len() >= 16 {
                unsafe {
                    core::ptr::write_volatile(half.as_mut_ptr().add(8).cast::<u64>(), 0);
                }
            }
        }
        let inactive = 1 - active;
        let (published, published_len) = self.take_half(active);
        let (other, _) = self.take_half(inactive);
        self.free_ptr(other);
        if !published.is_null() {
            self.retire(published, published_len);
        }
        let _ = self.reclaim();
    }

    pub fn lookup(&self, hash: u64) -> bool {
        if !self.ready() {
            return false;
        }
        self.readers.fetch_add(1, Ordering::SeqCst);
        let active = self.active_index();
        let hit = match self.half_slice(active) {
            Some(half) => live_contains_half(half, hash),
            None => false,
        };
        let still = self.active_index() == active;
        self.readers.fetch_sub(1, Ordering::SeqCst);
        hit && still
    }

    pub fn count(&self) -> u64 {
        if !self.ready() {
            return 0;
        }
        self.readers.fetch_add(1, Ordering::SeqCst);
        let active = self.active_index();
        let n = match self.half_slice(active) {
            Some(half) => live_count_half(half),
            None => 0,
        };
        let still = self.active_index() == active;
        self.readers.fetch_sub(1, Ordering::SeqCst);
        if still {
            n
        } else {
            0
        }
    }

    pub fn published_copy<R>(&self, f: impl FnOnce(Published<'_>) -> R) -> Option<R> {
        if !self.ready() {
            return None;
        }
        self.readers.fetch_add(1, Ordering::SeqCst);
        let active = self.active_index();
        let out = self
            .half_slice(active)
            .and_then(|half| live_published_half(active, half))
            .map(f);
        self.readers.fetch_sub(1, Ordering::SeqCst);
        out
    }

    pub fn published_meta(&self) -> Option<(u64, u64, u64)> {
        self.published_copy(|cur| (cur.index, cur.generation, cur.hashes.len() as u64))
    }

    pub fn active_half_len(&self) -> usize {
        self.halves[self.active_index() as usize]
            .len
            .load(Ordering::Acquire)
    }
}

fn sealed_count(half: &[u8]) -> usize {
    if half.len() < 24 {
        return 0;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&half[16..24]);
    u64::from_le_bytes(buf) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::name_hash;
    use std::vec::Vec;

    fn table(bytes: usize) -> (Vec<u8>, LiveTable) {
        let mut buf = vec![0u8; bytes];
        let table = LiveTable::empty();
        unsafe {
            table.init(buf.as_mut_ptr(), buf.as_mut_ptr().add(buf.len()));
        }
        (buf, table)
    }

    fn fill(table: &LiveTable, names: &[&str]) {
        assert!(table.begin(names.len()));
        for name in names {
            assert!(table.append(name_hash(name)), "{name}");
        }
        assert!(table.publish_open());
        table.reclaim();
    }

    #[test]
    fn empty_table_fails_open_and_uses_no_half() {
        let (_buf, table) = table(64 * 1024);
        assert!(!table.lookup(name_hash("ads.example")));
        assert_eq!(table.count(), 0);
        assert_eq!(table.allocated(), 0);
        assert_eq!(table.pool_used(), 0);
    }

    #[test]
    fn publish_then_lookup_and_reclaim_after_replace() {
        let (_buf, table) = table(64 * 1024);
        fill(&table, &["one.example", "two.example"]);
        assert!(table.lookup(name_hash("one.example")));
        assert!(table.lookup(name_hash("two.example")));
        assert_eq!(table.count(), 2);
        let first = table.pool_used();
        assert!(first > 0);
        fill(&table, &["three.example"]);
        assert!(!table.lookup(name_hash("one.example")));
        assert!(table.lookup(name_hash("three.example")));
        assert_eq!(table.count(), 1);
        table.reclaim();
        assert!(table.pool_used() <= first);
        assert_eq!(table.allocated(), table.active_half_len());
    }

    #[test]
    fn rebuild_keeps_the_published_half_until_the_swap() {
        let (_buf, table) = table(64 * 1024);
        fill(&table, &["one.example", "two.example"]);
        assert!(table.begin(4));
        assert!(table.append(name_hash("three.example")));
        assert!(table.lookup(name_hash("one.example")));
        assert!(!table.lookup(name_hash("three.example")));
        assert_eq!(table.count(), 2);
        assert!(table.publish_open());
        assert!(!table.lookup(name_hash("one.example")));
        assert!(table.lookup(name_hash("three.example")));
        assert_eq!(table.count(), 1);
    }

    #[test]
    fn failed_rebuild_allocation_keeps_the_old_list() {
        let (_buf, table) = table(2048);
        fill(&table, &["keep.example"]);
        assert!(table.lookup(name_hash("keep.example")));
        let used = table.pool_used();
        assert!(!table.begin(10_000));
        assert!(table.lookup(name_hash("keep.example")));
        assert_eq!(table.count(), 1);
        assert_eq!(table.pool_used(), used);
    }

    #[test]
    fn empty_publish_frees_the_half() {
        let (_buf, table) = table(64 * 1024);
        fill(&table, &["gone.example"]);
        assert!(table.begin(1));
        assert!(table.publish_open());
        table.reclaim();
        assert_eq!(table.count(), 0);
        assert!(!table.lookup(name_hash("gone.example")));
        assert_eq!(table.allocated(), 0);
        assert_eq!(table.pool_used(), 0);
    }

    #[test]
    fn unload_reclaims_the_published_half() {
        let (_buf, table) = table(64 * 1024);
        fill(&table, &["gone.example", "also.example"]);
        assert!(table.pool_used() > 0);
        table.unload();
        table.reclaim();
        assert!(!table.lookup(name_hash("gone.example")));
        assert_eq!(table.count(), 0);
        assert_eq!(table.pool_used(), 0);
        assert_eq!(table.allocated(), 0);
    }

    #[test]
    fn grow_on_append_holds_more_than_the_start_size() {
        let (_buf, table) = table(64 * 1024);
        assert!(table.begin(1));
        let mut i = 0;
        while i < 200 {
            let name = std::format!("n{i}.example");
            assert!(table.append(name_hash(&name)), "{name}");
            i += 1;
        }
        assert!(table.publish_open());
        assert_eq!(table.count(), 200);
        assert!(table.lookup(name_hash("n0.example")));
        assert!(table.lookup(name_hash("n199.example")));
    }

    #[test]
    fn boot_install_publishes_checked_hashes() {
        let (_buf, table) = table(64 * 1024);
        let mut hashes = [
            name_hash("ads.example"),
            name_hash("saved.example"),
            name_hash("ok.example"),
        ];
        hashes.sort_unstable();
        assert!(table.boot_prepare(hashes.len() as u64));
        {
            let body = table.boot_body_mut().unwrap();
            for (i, hash) in hashes.iter().enumerate() {
                body[i * 8..i * 8 + 8].copy_from_slice(&hash.to_le_bytes());
            }
        }
        assert!(table.install_open(hashes.len() as u64));
        assert_eq!(table.count(), 3);
        assert!(table.lookup(name_hash("ads.example")));
        assert!(table.lookup(name_hash("saved.example")));
    }

    #[test]
    fn boot_prepare_refuses_a_count_that_does_not_fit() {
        let (_buf, table) = table(2048);
        assert!(!table.boot_prepare(10_000));
        assert_eq!(table.count(), 0);
        assert_eq!(table.pool_used(), 0);
    }

    #[test]
    fn replace_with_a_smaller_list_returns_memory() {
        let (_buf, table) = table(64 * 1024);
        let mut names = Vec::new();
        let mut i = 0;
        while i < 300 {
            names.push(std::format!("h{i}.example"));
            i += 1;
        }
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        fill(&table, &refs);
        let big = table.pool_used();
        fill(&table, &["only.example"]);
        table.reclaim();
        assert!(table.pool_used() < big);
        assert_eq!(table.count(), 1);
    }

    #[test]
    fn append_oom_does_not_drop_the_published_half() {
        let (_buf, table) = table(4096);
        fill(&table, &["keep.example"]);
        assert!(table.begin(1));
        let mut stored = 0usize;
        let mut i = 0u64;
        while i < 10_000 {
            if table.append(i + 1) {
                stored += 1;
            } else {
                break;
            }
            i += 1;
        }
        assert!(stored > 0);
        assert!(table.lookup(name_hash("keep.example")));
        assert_eq!(table.count(), 1);
    }
}
