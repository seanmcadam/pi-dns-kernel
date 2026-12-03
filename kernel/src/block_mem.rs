//! RAM for the blocker's domain table.
//!
//! The kernel heap is 2 MiB and is shared with every other allocation.
//! The live table is `.hashes`: two sorted arrays of 64-bit name hashes,
//! so a rebuild can finish before lookups switch. `.block` stays where
//! the linker put it, which keeps the Pi 4 HDMI scanout at the same
//! address. Neither region is handed to the global allocator. A half
//! whose magic is absent is empty, so boot does not zero these sections.

extern "C" {
    static __block_start: u8;
    static __block_end: u8;
    static __hash_start: u8;
    static __hash_end: u8;
}

pub fn start() -> *mut u8 {
    unsafe { &__block_start as *const u8 as *mut u8 }
}

pub fn end() -> *mut u8 {
    unsafe { &__block_end as *const u8 as *mut u8 }
}

pub fn size() -> usize {
    (end() as usize).saturating_sub(start() as usize)
}

pub fn hash_start() -> *mut u8 {
    unsafe { &__hash_start as *const u8 as *mut u8 }
}

pub fn hash_end() -> *mut u8 {
    unsafe { &__hash_end as *const u8 as *mut u8 }
}

pub fn hash_size() -> usize {
    (hash_end() as usize).saturating_sub(hash_start() as usize)
}
