//! Log task. Formats queued records, prints them, and appends the ones the
//! kernel marked for the FAT log. Debug lines are dropped. A full queue is
//! the kernel's problem: this task only drains what was kept.

#![no_std]
#![no_main]

core::arch::global_asm!(include_str!("../../user-common/start.s"));

mod syscall {
    #![allow(dead_code)]
    include!("../../user-common/syscall.rs");
}

use syscall::{sys, CLOCK_PREFIX, FILE_WRITE, LOG_DRAIN, LOG_EMIT, LOG_PUBLISH, LOG_RELOAD};

const PERSIST: u8 = 1;

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    run();
}

fn run() -> ! {
    #[cfg(lab_halt)]
    probe_unmapped_heap();
    #[cfg(lab_halt)]
    probe_slot_gate();
    let _ = sys(LOG_RELOAD, 0, 0, 0, 0, 0, 0);
    let mut raw = [0u8; 96];
    let mut persisted = 0u32;
    loop {
        let n = sys(LOG_DRAIN, raw.as_mut_ptr() as u64, raw.len() as u64, 0, 0, 0, 0);
        if n < 2 {
            yield_now();
            continue;
        }
        let level = raw[0];
        let flags = raw[1];
        let msg = &raw[2..n as usize];
        if level == 0 || level >= 4 || msg.is_empty() {
            continue;
        }
        let mut line = [0u8; 96];
        let mut stamp = [0u8; 40];
        let stamp_n = sys(
            CLOCK_PREFIX,
            stamp.as_mut_ptr() as u64,
            stamp.len() as u64,
            0,
            0,
            0,
            0,
        );
        let stamp_n = if stamp_n > 0 {
            stamp_n as usize
        } else {
            0
        };
        let prefix: &[u8] = match level {
            3 => b"[ERROR] ",
            2 => b"[WARN ] ",
            _ => b"[INFO ] ",
        };
        let head = stamp_n.min(40);
        line[..head].copy_from_slice(&stamp[..head]);
        let mut at = head;
        let tag = prefix.len().min(line.len() - at);
        line[at..at + tag].copy_from_slice(&prefix[..tag]);
        at += tag;
        let take = msg.len().min(line.len() - at);
        line[at..at + take].copy_from_slice(&msg[..take]);
        let end = at + take;
        let _ = sys(LOG_EMIT, line.as_ptr() as u64, end as u64, 0, 0, 0, 0);
        let _ = sys(LOG_PUBLISH, line.as_ptr() as u64, end as u64, 0, 0, 0, 0);
        if flags & PERSIST != 0 {
            if persisted % 16 == 0 {
                let _ = sys(LOG_RELOAD, 0, 0, 0, 0, 0, 0);
            }
            persisted = persisted.wrapping_add(1);
            persist(msg);
        }
        yield_now();
    }
}

fn persist(msg: &[u8]) {
    let mut line = [b' '; 73];
    let mut stamp = [0u8; 40];
    let stamp_n = sys(
        CLOCK_PREFIX,
        stamp.as_mut_ptr() as u64,
        stamp.len() as u64,
        0,
        0,
        0,
        0,
    );
    let stamp_n = if stamp_n > 0 { (stamp_n as usize).min(40) } else { 0 };
    line[..stamp_n].copy_from_slice(&stamp[..stamp_n]);
    let take = msg.len().min(72 - stamp_n);
    line[stamp_n..stamp_n + take].copy_from_slice(&msg[..take]);
    line[72] = b'\n';
    let _ = file_write(b"LOG.TXT", &line, true);
}

fn file_write(name: &[u8], data: &[u8], append: bool) -> i64 {
    sys(
        FILE_WRITE,
        name.as_ptr() as u64,
        name.len() as u64,
        data.as_ptr() as u64,
        data.len() as u64,
        if append { 1 } else { 0 },
        0,
    )
}

fn yield_now() {
    syscall::yield_now();
}

/// Lab image only. This task may append `LOG.TXT` and must not write a boot
/// file or `CONFIG.JSN`. Both calls return -4. The card is not opened.
#[cfg(lab_halt)]
fn probe_slot_gate() {
    let body = b"{}";
    let config = sys(
        syscall::CONFIG_WRITE,
        0,
        body.as_ptr() as u64,
        body.len() as u64,
        0,
        0,
        0,
    );
    say(if config == -4 {
        b"gate config -4"
    } else {
        b"gate config bad"
    });
    let file = file_write(b"KERNEL8.IMG", b"x", false);
    say(if file == -4 {
        b"gate file -4"
    } else {
        b"gate file bad"
    });
}

#[cfg(lab_halt)]
fn say(msg: &[u8]) {
    let _ = sys(
        syscall::LOG,
        msg.as_ptr() as u64,
        msg.len() as u64,
        0,
        0,
        0,
        0,
    );
}

/// Lab image only. `USER_HEAP_VA` is inside the DNS window and outside this
/// task's map. The kernel must return -2 and keep running.
#[cfg(lab_halt)]
fn probe_unmapped_heap() {
    const HEAP: u64 = 0x1_000A_0000;
    let rc = sys(syscall::LOG, HEAP, 8, 0, 0, 0, 0);
    let msg: &[u8] = if rc == -2 {
        b"tail pointer -2"
    } else {
        b"tail pointer bad"
    };
    let _ = sys(
        syscall::LOG,
        msg.as_ptr() as u64,
        msg.len() as u64,
        0,
        0,
        0,
        0,
    );
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    panic_rt::stop(b"log", info, panic_rt::Stop::Exit);
}
