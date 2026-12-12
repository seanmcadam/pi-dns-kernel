//! Kernel randomness for syscall 84 and for the HTTPS block-list handshake.
//!
//! The generator itself lives in the kernel. This module is the decision
//! the syscall runs, and the copy the TLS client uses, so both can be
//! tested on the host. `block-el0` calls [`fill_tls`] from its `RngCore`
//! implementation. The kernel calls [`read`] before it touches the generator.
//!
//! Slots match `kernel` `task::DNS_SLOT` and `task::BLOCK_SLOT`. The DNS
//! task draws upstream transaction ids. The block task draws the TLS client
//! random and the P-256 ephemeral key. Any other slot is refused before
//! the generator is read, so it cannot drain the device or advance the
//! stream those two tasks share.

/// Supervisor slot of the DNS task.
pub const DNS_SLOT: usize = 0;
/// Supervisor slot of the block-list task.
pub const BLOCK_SLOT: usize = 7;
/// Most bytes one `random` syscall returns.
pub const RANDOM_CAP: usize = 32;
/// Bad slot or bad length. The generator is not read.
pub const DENIED: i64 = -4;
/// The caller buffer cannot be written. The generator is not read.
pub const FAULT: i64 = -2;

/// One `random` syscall.
///
/// `writable` runs only after the slot and the length are accepted, and a
/// `false` result returns [`FAULT`] without calling `fill`. A refused slot
/// returns [`DENIED`] and calls neither `writable` nor `fill`. `fill` is
/// given `cap` bytes at the front of `dest`.
pub fn read(
    slot: usize,
    cap: u64,
    mut writable: impl FnMut(usize) -> bool,
    dest: &mut [u8],
    mut fill: impl FnMut(&mut [u8]),
) -> i64 {
    if !super::gate::permit(slot, super::gate::Op::Random) {
        return DENIED;
    }
    if cap == 0 || cap > RANDOM_CAP as u64 {
        return DENIED;
    }
    let n = cap as usize;
    if dest.len() < n || !writable(n) {
        return FAULT;
    }
    fill(&mut dest[..n]);
    n as i64
}

/// Copy one TLS draw from the kernel generator into `dest`.
///
/// `draw` is given a slice of at most [`RANDOM_CAP`] bytes, writes that
/// many kernel bytes, and returns how many it wrote. Those bytes are the
/// handshake bytes. A short write fails. The clock is not an argument, and
/// a failure does not fill the rest of `dest`.
pub fn fill_tls(dest: &mut [u8], mut draw: impl FnMut(&mut [u8]) -> usize) -> bool {
    let mut off = 0;
    while off < dest.len() {
        let n = (dest.len() - off).min(RANDOM_CAP);
        let wrote = draw(&mut dest[off..off + n]);
        if wrote != n {
            return false;
        }
        off += n;
    }
    true
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    /// The 0.5.10 client seeded an xorshift from `time_ms` mixed with this
    /// constant. The handshake no longer does that.
    const OLD_MIX: u64 = 0x51ed_2701_d4c1;

    fn old_xorshift(time_ms: u64, dest: &mut [u8]) {
        let mut x = time_ms ^ OLD_MIX;
        for chunk in dest.chunks_mut(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if x == 0 {
                x = 0x9e37_79b9_7f4a_7c15;
            }
            let next = x.to_le_bytes();
            chunk.copy_from_slice(&next[..chunk.len()]);
        }
    }

    fn pattern(buf: &mut [u8], stamp: &mut u8) {
        for byte in buf.iter_mut() {
            *stamp = stamp.wrapping_add(1);
            *byte = *stamp;
        }
    }

    #[test]
    fn handshake_bytes_are_the_kernel_draw() {
        let time_ms = 1_700_000_123_456u64;
        let mut stamp = 0u8;
        let mut got = [0u8; 64];
        let mut draws = Vec::new();
        assert!(fill_tls(&mut got, |buf| {
            draws.push(buf.len());
            pattern(buf, &mut stamp);
            let _clock = time_ms;
            buf.len()
        }));
        assert_eq!(draws, [32, 32]);
        let mut expect = [0u8; 64];
        for (i, byte) in expect.iter_mut().enumerate() {
            *byte = (i as u8).wrapping_add(1);
        }
        assert_eq!(got, expect);

        let mut again = [0u8; 64];
        let mut stamp = 0u8;
        let other_time = time_ms.wrapping_add(50);
        assert!(fill_tls(&mut again, |buf| {
            pattern(buf, &mut stamp);
            let _clock = other_time;
            buf.len()
        }));
        assert_eq!(again, got);

        let mut old = [0u8; 64];
        old_xorshift(time_ms, &mut old);
        assert_ne!(got, old);
        let mut old_later = [0u8; 64];
        old_xorshift(other_time, &mut old_later);
        assert_ne!(old, old_later);
    }

    #[test]
    fn client_random_is_one_syscall_and_the_key_is_the_next() {
        let mut lens = Vec::new();
        let mut client_random = [0u8; 32];
        let mut ephemeral = [0u8; 32];
        let mut draw = |buf: &mut [u8]| {
            lens.push(buf.len());
            buf.fill(lens.len() as u8);
            buf.len()
        };
        assert!(fill_tls(&mut client_random, &mut draw));
        assert!(fill_tls(&mut ephemeral, &mut draw));
        assert_eq!(lens, [32, 32]);
        assert_eq!(client_random, [1u8; 32]);
        assert_eq!(ephemeral, [2u8; 32]);
        assert_ne!(client_random, ephemeral);
    }

    #[test]
    fn a_short_draw_does_not_invent_the_rest_from_the_clock() {
        let time_ms = 99u64;
        let mut dest = [0xAAu8; 40];
        let mut calls = 0u32;
        let ok = fill_tls(&mut dest, |buf| {
            calls += 1;
            let _clock = time_ms;
            if calls == 1 {
                assert_eq!(buf.len(), 32);
                buf.fill(0x01);
                buf.len()
            } else {
                0
            }
        });
        assert!(!ok);
        assert_eq!(calls, 2);
        assert_eq!(&dest[..32], &[0x01u8; 32]);
        assert_eq!(&dest[32..], &[0xAAu8; 8]);
        let mut old = [0u8; 40];
        old_xorshift(time_ms, &mut old);
        assert_ne!(dest, old);
    }

    #[test]
    fn draws_longer_than_one_syscall_are_split() {
        let mut lens = Vec::new();
        let mut dest = [0u8; 40];
        assert!(fill_tls(&mut dest, |buf| {
            lens.push(buf.len());
            assert!(buf.len() <= RANDOM_CAP);
            buf.fill(3);
            buf.len()
        }));
        assert_eq!(lens, [32, 8]);
        assert_eq!(dest, [3u8; 40]);
    }

    fn take(slot: usize, cap: u64) -> (i64, u32, u32, [u8; 32]) {
        let mut checks = 0u32;
        let mut reads = 0u32;
        let mut buf = [0u8; 32];
        let rc = read(
            slot,
            cap,
            |_| {
                checks += 1;
                true
            },
            &mut buf,
            |out| {
                reads += 1;
                out.fill(0x5a);
            },
        );
        (rc, checks, reads, buf)
    }

    #[test]
    fn dns_and_block_read_the_generator() {
        for slot in [DNS_SLOT, BLOCK_SLOT] {
            let (rc, checks, reads, buf) = take(slot, 16);
            assert_eq!(rc, 16);
            assert_eq!(checks, 1);
            assert_eq!(reads, 1);
            assert_eq!(&buf[..16], &[0x5a; 16]);
            assert_eq!(&buf[16..], &[0u8; 16]);
        }
    }

    #[test]
    fn other_tasks_do_not_read_the_generator() {
        let slots = [1usize, 2, 3, 4, 5, 6, 8, 9, 15, 100];
        for slot in slots {
            let (rc, checks, reads, buf) = take(slot, 16);
            assert_eq!(rc, DENIED, "slot {slot}");
            assert_eq!(checks, 0, "slot {slot}");
            assert_eq!(reads, 0, "slot {slot}");
            assert_eq!(buf, [0u8; 32], "slot {slot}");
        }
    }

    #[test]
    fn a_bad_length_does_not_read_the_generator() {
        for cap in [0u64, 33, 64] {
            for slot in [DNS_SLOT, BLOCK_SLOT] {
                let (rc, checks, reads, buf) = take(slot, cap);
                assert_eq!(rc, DENIED);
                assert_eq!(checks, 0);
                assert_eq!(reads, 0);
                assert_eq!(buf, [0u8; 32]);
            }
        }
    }

    #[test]
    fn a_bad_pointer_does_not_read_the_generator() {
        let mut reads = 0u32;
        let mut buf = [0x11u8; 32];
        let rc = read(
            BLOCK_SLOT,
            8,
            |_| false,
            &mut buf,
            |_| {
                reads += 1;
            },
        );
        assert_eq!(rc, FAULT);
        assert_eq!(reads, 0);
        assert_eq!(buf, [0x11u8; 32]);
    }
}
