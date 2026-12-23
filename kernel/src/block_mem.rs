//! RAM for the blocker's domain table.
//!
//! The kernel heap is 2 MiB and is shared with every other allocation.
//! DNS block-list halves are allocated from a board pool of unused RAM.
//! A rebuild keeps the published half until the new half is sealed, then
//! swaps and returns the old half. `.block` stays where the linker put
//! it, which keeps the Pi 4 HDMI scanout at the same address. Neither
//! the leftover `.block` slot nor the hash pool is handed to the global
//! allocator. The pool is not zeroed at boot.

use blocklist::table::LiveTable;

extern "C" {
    static __block_start: u8;
    static __block_end: u8;
    static __hash_pool_start: u8;
    static __hash_pool_end: u8;
}

static TABLE: LiveTable = LiveTable::empty();

pub fn start() -> *mut u8 {
    unsafe { &__block_start as *const u8 as *mut u8 }
}

pub fn end() -> *mut u8 {
    unsafe { &__block_end as *const u8 as *mut u8 }
}

pub fn size() -> usize {
    (end() as usize).saturating_sub(start() as usize)
}

pub fn pool_start() -> *mut u8 {
    unsafe { &__hash_pool_start as *const u8 as *mut u8 }
}

pub fn pool_end() -> *mut u8 {
    unsafe { &__hash_pool_end as *const u8 as *mut u8 }
}

pub fn hash_size() -> usize {
    TABLE.pool_size()
}

pub fn table() -> &'static LiveTable {
    &TABLE
}

/// Bind the hash pool. Called once after the kernel heap is up.
pub fn init() {
    unsafe {
        TABLE.init(pool_start(), pool_end());
    }
}
