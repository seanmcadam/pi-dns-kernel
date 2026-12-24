//! Early UART output. The board names the PL011 data register. QEMU virt's
//! UART is already enabled. The Pi 4 PL011 and the Pi 5 debug UART are
//! initialised by `early_init` before these writes. The pointer is the high
//! alias: TTBR0 does not map devices.
//!
//! Two cores share the data register. One line is written with IRQs masked
//! on this core so a device IRQ cannot split it, and other cores wait until
//! this line finishes. The wait is bounded: a panic that finds the register
//! busy still writes, instead of spinning forever. `MPIDR_EL1` names the
//! owner because this runs before `TPIDR_EL1` is set.

use core::sync::atomic::{AtomicU32, Ordering};

/// `0` is free. Any other value is `MPIDR` affinity plus one.
static UART_OWNER: AtomicU32 = AtomicU32::new(0);

const UART_SPINS: u32 = 100_000;

pub fn write_str(s: &str) {
    write_serial(s);
    // The Pi 4 HDMI console is a second sink. It does not write the UART.
    #[cfg(feature = "board-pi4")]
    crate::fb_con::push(s);
}

/// One UART critical section for every part, then the HDMI mirror.
/// A log line is several slices (`user: `, the text, the newline). They
/// have to stay contiguous or a second core's line lands in the middle.
pub fn write_parts(parts: &[&str]) {
    with_uart(|| {
        for part in parts {
            write_uart_bytes(part);
        }
    });
    #[cfg(feature = "board-pi4")]
    for part in parts {
        crate::fb_con::push(part);
    }
}

/// UART data register. Does not mirror onto the HDMI console.
pub fn write_serial(s: &str) {
    with_uart(|| write_uart_bytes(s));
}

fn write_uart_bytes(s: &str) {
    let uart = crate::addr::phys_to_virt(crate::board::UART_PHYS) as *mut u32;
    for byte in s.bytes() {
        wait_txff(uart);
        unsafe {
            core::ptr::write_volatile(uart, byte as u32);
        }
    }
}

/// Wait until the PL011 transmit FIFO has room. The flag register sits at
/// offset `0x18`. The wait is bounded so a stuck FIFO cannot hang the core.
pub(crate) fn wait_txff(uart: *mut u32) {
    let fr = unsafe { uart.add(0x18 / 4) };
    let _ = minfmt::wait_txff(minfmt::PL011_TXFF_SPINS, || unsafe {
        core::ptr::read_volatile(fr) & minfmt::PL011_TXFF != 0
    });
}

fn with_uart(write: impl FnOnce()) {
    let token = cpu_token();
    let daif = mask_irq();
    let nested = UART_OWNER.load(Ordering::Relaxed) == token;
    let mut owned = false;
    if !nested {
        let mut spins = 0;
        while spins < UART_SPINS {
            if UART_OWNER
                .compare_exchange(0, token, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                owned = true;
                break;
            }
            if UART_OWNER.load(Ordering::Relaxed) == token {
                break;
            }
            core::hint::spin_loop();
            spins += 1;
        }
    }
    write();
    if owned {
        UART_OWNER.store(0, Ordering::Release);
    }
    restore_daif(daif);
}

fn cpu_token() -> u32 {
    let mpidr: u64;
    unsafe {
        core::arch::asm!(
            "mrs {mpidr}, mpidr_el1",
            mpidr = out(reg) mpidr,
            options(nomem, nostack)
        );
    }
    ((mpidr & 0x00ff_ffff) as u32).wrapping_add(1)
}

fn mask_irq() -> u64 {
    let daif: u64;
    unsafe {
        core::arch::asm!(
            "mrs {daif}, daif",
            "msr daifset, #2",
            daif = out(reg) daif,
            options(nomem, nostack)
        );
    }
    daif
}

fn restore_daif(daif: u64) {
    unsafe {
        core::arch::asm!(
            "msr daif, {daif}",
            daif = in(reg) daif,
            options(nomem, nostack)
        );
    }
}
