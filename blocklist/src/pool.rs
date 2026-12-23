//! First-fit pool for DNS block-list halves.
//!
//! The kernel heap is 2 MiB and cannot hold a compiled list. This pool
//! sits on unused board RAM and returns memory on free. Blocks are
//! 16-byte aligned. A request that does not fit returns `None` and does
//! not change the pool.

const ALIGN: usize = 16;
const HEADER: usize = 16;

/// First-fit range. [`Pool::empty`] is unbound until [`Pool::init`].
pub struct Pool {
    start: usize,
    end: usize,
    free: usize,
    used: usize,
    peak: usize,
}

impl Pool {
    pub const fn empty() -> Self {
        Self {
            start: 0,
            end: 0,
            free: 0,
            used: 0,
            peak: 0,
        }
    }

    /// Bind the pool to `[start, end)`. The range is trimmed to 16 bytes.
    ///
    /// # Safety
    ///
    /// The range must be writable kernel RAM and unused for anything else.
    pub unsafe fn init(&mut self, start: *mut u8, end: *mut u8) {
        let start = align_up(start as usize, ALIGN);
        let end = (end as usize) & !(ALIGN - 1);
        self.used = 0;
        self.peak = 0;
        self.free = 0;
        if end.saturating_sub(start) < HEADER + ALIGN {
            self.start = 0;
            self.end = 0;
            return;
        }
        self.start = start;
        self.end = end;
        write_hdr(start, end - start, 0);
        self.free = start;
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn peak(&self) -> usize {
        self.peak
    }

    pub fn size(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Allocate `bytes` payload bytes. `None` means the request does not fit.
    ///
    /// # Safety
    ///
    /// Only called while this pool exclusively owns the region.
    pub unsafe fn alloc(&mut self, bytes: usize) -> Option<*mut u8> {
        if self.free == 0 {
            return None;
        }
        let need = HEADER + align_up(bytes.max(1), ALIGN);
        let mut prev = 0usize;
        let mut cur = self.free;
        while cur != 0 {
            let (bsize, next) = read_hdr(cur);
            if bsize >= need {
                let leftover = bsize - need;
                let taken = if leftover >= HEADER + ALIGN {
                    let rest = cur + need;
                    write_hdr(rest, leftover, next);
                    rest
                } else {
                    next
                };
                if leftover >= HEADER + ALIGN {
                    write_hdr(cur, need, 0);
                }
                if prev == 0 {
                    self.free = taken;
                } else {
                    let (ps, _) = read_hdr(prev);
                    write_hdr(prev, ps, taken);
                }
                let got = if leftover >= HEADER + ALIGN {
                    need
                } else {
                    bsize
                };
                self.used += got;
                if self.used > self.peak {
                    self.peak = self.used;
                }
                return Some((cur + HEADER) as *mut u8);
            }
            prev = cur;
            cur = next;
        }
        None
    }

    /// Return a block from [`Self::alloc`]. A null pointer is ignored.
    ///
    /// # Safety
    ///
    /// `ptr` came from `alloc` on this pool and has not been freed.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        let block = (ptr as usize).saturating_sub(HEADER);
        if block < self.start || block >= self.end {
            return;
        }
        let (bsize, _) = read_hdr(block);
        if bsize < HEADER || block + bsize > self.end {
            return;
        }
        self.used = self.used.saturating_sub(bsize);
        let mut prev = 0usize;
        let mut cur = self.free;
        while cur != 0 && cur < block {
            prev = cur;
            cur = read_hdr(cur).1;
        }
        write_hdr(block, bsize, cur);
        if prev == 0 {
            self.free = block;
        } else {
            let (ps, _) = read_hdr(prev);
            write_hdr(prev, ps, block);
        }
        self.coalesce(prev, block);
    }

    unsafe fn coalesce(&mut self, prev: usize, block: usize) {
        let mut node = block;
        if prev != 0 {
            let (ps, _) = read_hdr(prev);
            if prev + ps == block {
                let (bs, bn) = read_hdr(block);
                write_hdr(prev, ps + bs, bn);
                node = prev;
            }
        }
        let (ns, next) = read_hdr(node);
        if next != 0 && node + ns == next {
            let (rs, rn) = read_hdr(next);
            write_hdr(node, ns + rs, rn);
        }
    }
}

unsafe fn read_hdr(block: usize) -> (usize, usize) {
    let p = block as *const usize;
    (*p, *p.add(1))
}

unsafe fn write_hdr(block: usize, size: usize, next: usize) {
    let p = block as *mut usize;
    *p = size;
    *p.add(1) = next;
}

fn align_up(addr: usize, align: usize) -> usize {
    (addr + align - 1) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn pool(bytes: usize) -> (Vec<u8>, Pool) {
        let mut buf = vec![0u8; bytes];
        let mut pool = Pool::empty();
        unsafe {
            pool.init(buf.as_mut_ptr(), buf.as_mut_ptr().add(buf.len()));
        }
        (buf, pool)
    }

    #[test]
    fn alloc_and_free_return_to_baseline() {
        let (_buf, mut pool) = pool(64 * 1024);
        assert_eq!(pool.used(), 0);
        let a = unsafe { pool.alloc(1000) }.unwrap();
        let b = unsafe { pool.alloc(2000) }.unwrap();
        assert!(!a.is_null() && !b.is_null());
        assert!(pool.used() > 0);
        unsafe {
            pool.dealloc(a);
            pool.dealloc(b);
        }
        assert_eq!(pool.used(), 0);
        let big = unsafe { pool.alloc(32 * 1024) }.unwrap();
        assert!(!big.is_null());
        unsafe { pool.dealloc(big) };
        assert_eq!(pool.used(), 0);
    }

    #[test]
    fn refuses_when_full_and_keeps_the_live_block() {
        let (_buf, mut pool) = pool(4096);
        let first = unsafe { pool.alloc(3000) }.unwrap();
        assert!(!first.is_null());
        let used = pool.used();
        assert!(unsafe { pool.alloc(3000) }.is_none());
        assert_eq!(pool.used(), used);
        unsafe { pool.dealloc(first) };
        assert_eq!(pool.used(), 0);
        assert!(unsafe { pool.alloc(3000) }.is_some());
    }

    #[test]
    fn two_halves_fit_then_a_third_copy_does_not() {
        let (_buf, mut pool) = pool(8 * 1024);
        let a = unsafe { pool.alloc(3000) }.unwrap();
        let b = unsafe { pool.alloc(3000) }.unwrap();
        assert!(unsafe { pool.alloc(3000) }.is_none());
        unsafe {
            pool.dealloc(a);
            pool.dealloc(b);
        }
        assert_eq!(pool.used(), 0);
    }
}
