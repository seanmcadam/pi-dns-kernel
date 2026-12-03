use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use kalloc::Heap;
use spin::Mutex;

extern "C" {
    static __heap_start: u8;
    static __heap_end: u8;
}

pub struct LockedAllocator(Mutex<Heap>);

impl LockedAllocator {
    pub const fn new() -> Self {
        Self(Mutex::new(Heap::empty()))
    }

    pub unsafe fn init(&self) {
        self.0.lock().init(
            &__heap_start as *const u8 as *mut u8,
            &__heap_end as *const u8 as *mut u8,
        );
        // Publish after the heap words are written. Allocations take this
        // with Acquire, so they see an initialized heap or they refuse.
        READY.store(true, Ordering::Release);
    }

    /// `(used, size)` in bytes. `used` falls when allocations are freed.
    pub fn usage(&self) -> (usize, usize) {
        let (used, _peak, size) = self.stats();
        (used, size)
    }

    /// `(used, peak, size)`. `peak` is the high water of `used`.
    pub fn stats(&self) -> (usize, usize, usize) {
        let heap = self.0.lock();
        (heap.used(), heap.peak(), heap.size())
    }

    /// `(used, peak)` when the heap lock is free. A crash record must not
    /// wait: the fault may already hold this lock.
    pub fn stats_best_effort(&self) -> Option<(usize, usize)> {
        let heap = self.0.try_lock()?;
        Some((heap.used(), heap.peak()))
    }
}

/// Heap `init` has run. The allocation fast path is this one load.
static READY: AtomicBool = AtomicBool::new(false);
/// An allocation ran before [`LockedAllocator::init`].
static PREINIT: AtomicBool = AtomicBool::new(false);
static PREINIT_SIZE: AtomicUsize = AtomicUsize::new(0);
static PREINIT_LR: AtomicUsize = AtomicUsize::new(0);

/// First allocation that ran before the heap was initialized.
///
/// `(requested size, lr)`. `lr` is `x30` in `alloc`, the return address of
/// the caller that asked for memory.
pub(crate) fn preinit_alloc() -> Option<(usize, usize)> {
    if !PREINIT.load(Ordering::Acquire) {
        return None;
    }
    Some((
        PREINIT_SIZE.load(Ordering::Relaxed),
        PREINIT_LR.load(Ordering::Relaxed),
    ))
}

fn note_preinit(size: usize, lr: usize) {
    if PREINIT.load(Ordering::Relaxed) {
        return;
    }
    PREINIT_SIZE.store(size, Ordering::Relaxed);
    PREINIT_LR.store(lr, Ordering::Relaxed);
    PREINIT.store(true, Ordering::Release);
}

unsafe impl GlobalAlloc for LockedAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // One atomic load. The link register is read only on the refusal
        // path, and before any call, so `x30` is still the caller's return.
        if !READY.load(Ordering::Acquire) {
            let lr: usize;
            core::arch::asm!(
                "mov {lr}, x30",
                lr = out(reg) lr,
                options(nomem, nostack, preserves_flags),
            );
            note_preinit(layout.size(), lr);
            #[cfg(feature = "board-pi4")]
            crate::fb_con::emergency("LOCKUP heap");
            return core::ptr::null_mut();
        }
        let ptr = self.0.lock().alloc(layout);
        if ptr.is_null() {
            #[cfg(feature = "board-pi4")]
            crate::fb_con::emergency("LOCKUP heap");
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.0.lock().dealloc(ptr, layout);
    }
}

#[global_allocator]
pub static ALLOCATOR: LockedAllocator = LockedAllocator::new();
