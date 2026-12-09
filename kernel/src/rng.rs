//! Entropy for the CSRF token, DNS upstream transaction ids, and the
//! block task's TLS client random and ephemeral key.
//!
//! Syscall 84 is how those two tasks read this generator. The DNS task
//! draws upstream ids. The block task draws a fresh slice for each TLS
//! fill, which is the client random and then the ephemeral key. Any other
//! task is refused before [`fill`] runs.
//!
//! Pi 4 and Pi 5 both have a Broadcom RNG200 block, compatible
//! `brcm,bcm2711-rng200`. The register sequence is the one Linux uses for
//! that compatible string (`bcm2711_rng200_init` / `bcm2711_rng200_read` in
//! `drivers/char/hw_random/iproc-rng200.c`, rpi-6.12.y), not the generic
//! iProc enable of bit 0 alone.
//!
//! Pi 4: physical `0xFE104000`. The device tree child is `0x7e104000`, and
//! the low-peripheral window adds `0xFE000000 - 0x7E000000`.
//! Pi 5: physical `0x107d208000`. The bcm2712 child is `0x7d208000`, and the
//! SoC `ranges` add `0x10_0000_0000` (same translation as the debug UART).
//! Both addresses sit in the board's existing device window, so the pages
//! are already mapped.
//!
//! Virt has neither block. The CPU in that image is a Cortex-A72, which has
//! no `FEAT_RNG` (`RNDR` / `RNDRRS`), and the QEMU command line does not
//! attach virtio-rng. The fallback is a ChaCha20 stream (RFC 8439). Its key
//! is 32 bytes mixed from `CNTPCT_EL0` samples taken across a short
//! data-dependent delay, and its nonce is the counter at seeding. That is
//! the entropy this machine actually exposes: it is not a hardware TRNG, a
//! guest that can read the timer can narrow it, and a remote attacker
//! cannot. It is not a constant and not a counter. The same stream is used
//! on a Pi only when the RNG200 block never yields a word.
//!
//! `init` runs on the boot core before secondaries start, so a missing
//! register can fault once and be caught. Later reads of a block that
//! already produced a word are ordinary device loads.

use core::cell::UnsafeCell;

use crate::spin::Spin;

const CTRL: u64 = 0x00;
const BIT_COUNT: u64 = 0x0c;
const THRESHOLD: u64 = 0x10;
const FIFO_DATA: u64 = 0x20;
const FIFO_COUNT: u64 = 0x24;
/// Low 13 bits are the RNG200 enable field. Linux writes the whole mask.
const RBGEN_MASK: u32 = 0x1fff;
/// Sample-rate divider 3, from the bcm2711 init ("1 MHz").
const ENABLE: u32 = (0x3 << 13) | RBGEN_MASK;
const INIT_MS: u64 = 1_000;
const FILL_MS: u64 = 10;

struct Inner {
    base: u64,
    hw: bool,
    key: [u32; 8],
    nonce: [u32; 3],
    counter: u32,
    block: [u8; 64],
    index: usize,
}

impl Inner {
    const fn new() -> Self {
        Self {
            base: 0,
            hw: false,
            key: [0; 8],
            nonce: [0; 3],
            counter: 0,
            block: [0; 64],
            index: 64,
        }
    }
}

struct Engine {
    lock: Spin,
    inner: UnsafeCell<Inner>,
}

// SAFETY: `inner` is accessed only while `lock` is held. `init` runs before
// other cores, and the lock is not taken from an interrupt handler.
unsafe impl Sync for Engine {}

static ENGINE: Engine = Engine {
    lock: Spin::new(),
    inner: UnsafeCell::new(Inner::new()),
};

fn with_inner<R>(body: impl FnOnce(&mut Inner) -> R) -> R {
    let _guard = ENGINE.lock.lock();
    body(unsafe { &mut *ENGINE.inner.get() })
}

/// Probe the board RNG, and seed the timer fallback either way.
///
/// Call this after the timer is running and before other cores start.
pub fn init() {
    with_inner(|inner| {
        seed_fallback(inner);
        if let Some(base) = crate::board::rng_phys() {
            if hw_bringup(base) {
                inner.base = base;
                inner.hw = true;
                log::info!("rng hardware");
                return;
            }
        }
        log::info!("rng timer");
    });
}

/// Fill `out` from RNG200 when that block produced a word at boot, and from
/// the timer ChaCha20 stream otherwise. A later stall of a live block uses
/// the stream for that call only.
pub fn fill(out: &mut [u8]) {
    if out.is_empty() {
        return;
    }
    with_inner(|inner| {
        if inner.hw {
            let mut tmp = [0u8; 32];
            let mut off = 0;
            while off < out.len() {
                let n = (out.len() - off).min(tmp.len());
                if !hw_read(inner, &mut tmp[..n]) {
                    chacha_fill(inner, out);
                    return;
                }
                out[off..off + n].copy_from_slice(&tmp[..n]);
                off += n;
            }
            return;
        }
        chacha_fill(inner, out);
    });
}

fn reg(base: u64, off: u64) -> *mut u32 {
    crate::addr::phys_to_virt(base.wrapping_add(off)) as *mut u32
}

fn hw_bringup(base: u64) -> bool {
    let Some(ctrl) = crate::exception::read_u32_catching(reg(base, CTRL)) else {
        return false;
    };
    // An absent window often reads as all ones. A real control word does not.
    if ctrl == u32::MAX {
        return false;
    }
    if ctrl & RBGEN_MASK == 0 {
        if !crate::exception::write_u32_catching(reg(base, THRESHOLD), 0x4_0000) {
            return false;
        }
        if !crate::exception::write_u32_catching(reg(base, FIFO_COUNT), 2 << 8) {
            return false;
        }
        if !crate::exception::write_u32_catching(reg(base, CTRL), ENABLE) {
            return false;
        }
        dsb();
    }
    let start = crate::timer::get_ticks();
    let budget = ticks_for_ms(INIT_MS);
    loop {
        let Some(bits) = crate::exception::read_u32_catching(reg(base, BIT_COUNT)) else {
            return false;
        };
        if bits == u32::MAX {
            return false;
        }
        if bits > 16 {
            break;
        }
        if expired(start, budget) {
            return false;
        }
        core::hint::spin_loop();
    }
    loop {
        let Some(count) = crate::exception::read_u32_catching(reg(base, FIFO_COUNT)) else {
            return false;
        };
        if count & 0xff != 0 {
            break;
        }
        if expired(start, budget) {
            return false;
        }
        core::hint::spin_loop();
    }
    // The first word is the warmup sample. Callers do not see it.
    crate::exception::read_u32_catching(reg(base, FIFO_DATA)).is_some()
}

fn hw_read(inner: &Inner, out: &mut [u8]) -> bool {
    if !inner.hw || inner.base == 0 || out.is_empty() {
        return false;
    }
    let start = crate::timer::get_ticks();
    let budget = ticks_for_ms(FILL_MS);
    let mut off = 0;
    while off < out.len() {
        loop {
            let count = vol_read(inner.base, FIFO_COUNT) & 0xff;
            if count != 0 {
                break;
            }
            if expired(start, budget) {
                return false;
            }
            core::hint::spin_loop();
        }
        let word = vol_read(inner.base, FIFO_DATA).to_le_bytes();
        let n = (out.len() - off).min(4);
        out[off..off + n].copy_from_slice(&word[..n]);
        off += n;
    }
    true
}

fn vol_read(base: u64, off: u64) -> u32 {
    unsafe { core::ptr::read_volatile(reg(base, off)) }
}

fn dsb() {
    unsafe {
        core::arch::asm!("dsb sy", options(nostack));
    }
}

fn ticks_for_ms(ms: u64) -> u64 {
    let freq = crate::timer::frequency();
    let ticks = if freq == 0 {
        ms.saturating_mul(1_000)
    } else {
        freq.saturating_mul(ms) / 1_000
    };
    if ticks == 0 {
        1
    } else {
        ticks
    }
}

fn expired(start: u64, budget: u64) -> bool {
    crate::timer::get_ticks().wrapping_sub(start) >= budget
}

fn seed_fallback(inner: &mut Inner) {
    let mut raw = [0u8; 32];
    let mut i = 0;
    while i < raw.len() {
        raw[i] = jitter_byte(i as u32);
        i += 1;
    }
    let mut w = 0;
    while w < 8 {
        let o = w * 4;
        inner.key[w] = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
        w += 1;
    }
    let ticks = crate::timer::get_ticks();
    inner.nonce = [ticks as u32, (ticks >> 32) as u32, jitter_byte(32) as u32];
    inner.counter = 0;
    inner.index = 64;
}

/// One byte from the timer. `salt` is the byte index, so a stuck counter
/// still does not repeat one value across the key. The delta between the
/// two `CNTPCT` reads is whatever the pipeline (or QEMU) actually took.
fn jitter_byte(salt: u32) -> u8 {
    let start = crate::timer::get_ticks();
    let mut mixed = start ^ u64::from(salt);
    let mut round = 0u32;
    while round < 16 {
        let now = crate::timer::get_ticks();
        mixed = mixed.wrapping_add(now).rotate_left((round & 31) + 1);
        let mut spin = (now as u32 ^ salt ^ round) & 7;
        while spin > 0 {
            core::hint::spin_loop();
            spin -= 1;
        }
        round += 1;
    }
    let end = crate::timer::get_ticks();
    let delta = end.wrapping_sub(start);
    (mixed ^ delta ^ delta.rotate_left(13)) as u8
}

fn chacha_fill(inner: &mut Inner, out: &mut [u8]) {
    let mut off = 0;
    while off < out.len() {
        if inner.index >= 64 {
            chacha20_block(&inner.key, inner.counter, &inner.nonce, &mut inner.block);
            inner.counter = inner.counter.wrapping_add(1);
            inner.index = 0;
        }
        let n = (out.len() - off).min(64 - inner.index);
        out[off..off + n].copy_from_slice(&inner.block[inner.index..inner.index + n]);
        inner.index += n;
        off += n;
    }
}

/// One ChaCha20 block. The four constants are the RFC 8439 expansion of
/// "expand 32-byte k", not a seed.
fn chacha20_block(key: &[u32; 8], counter: u32, nonce: &[u32; 3], out: &mut [u8; 64]) {
    let mut s = [
        0x6170_7865,
        0x3320_646e,
        0x7962_2d32,
        0x6b20_6574,
        key[0],
        key[1],
        key[2],
        key[3],
        key[4],
        key[5],
        key[6],
        key[7],
        counter,
        nonce[0],
        nonce[1],
        nonce[2],
    ];
    let init = s;
    let mut round = 0;
    while round < 10 {
        quarter(&mut s, 0, 4, 8, 12);
        quarter(&mut s, 1, 5, 9, 13);
        quarter(&mut s, 2, 6, 10, 14);
        quarter(&mut s, 3, 7, 11, 15);
        quarter(&mut s, 0, 5, 10, 15);
        quarter(&mut s, 1, 6, 11, 12);
        quarter(&mut s, 2, 7, 8, 13);
        quarter(&mut s, 3, 4, 9, 14);
        round += 1;
    }
    let mut i = 0;
    while i < 16 {
        let word = s[i].wrapping_add(init[i]);
        let bytes = word.to_le_bytes();
        let o = i * 4;
        out[o] = bytes[0];
        out[o + 1] = bytes[1];
        out[o + 2] = bytes[2];
        out[o + 3] = bytes[3];
        i += 1;
    }
}

fn quarter(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(7);
}
