//! Ping watchdog at EL0.
//!
//! The kernel owns the ICMP socket. This task reads syscall 87 for the live
//! config, sends one echo, and reboots when a matching reply stays missing
//! past `timeout_secs`. Disabled and tryboot stay parked.

#![no_std]
#![no_main]

core::arch::global_asm!(include_str!("../../user-common/start.s"));

#[path = "../../../config/src/watchdog.rs"]
mod watchdog;

mod syscall {
    #![allow(dead_code)]
    include!("../../user-common/syscall.rs");
}

use syscall::{sys, LOG_POST, POWER, TIME_MS, WATCHDOG, YIELD};
use watchdog::{
    read_view, write_status, Machine, Status, Tick, View, IDENT, STATUS_LEN, VIEW_LEN,
};

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    run();
}

fn run() -> ! {
    let mut machine = Machine::new();
    let mut sent_seq = 0u16;
    loop {
        let Some(view) = load_view() else {
            park(time_ms().saturating_add(1_000));
            continue;
        };
        let now = view.uptime_ms;
        let reply = sent_seq != 0 && poll_reply(sent_seq);
        let tick = machine.step(&view, now, reply);
        if reply {
            sent_seq = 0;
        }
        if tick.send && view.net_ready {
            let _ = sys(WATCHDOG, 1, u64::from(IDENT), u64::from(tick.seq), 0, 0, 0);
            sent_seq = tick.seq;
            if poll_reply(sent_seq) {
                let again = machine.step(&view, now, true);
                sent_seq = 0;
                publish(&view, &again);
                if again.reboot {
                    timeout_reboot();
                }
                park(again.park_ms);
                continue;
            }
        }
        if !view.enabled || view.tryboot {
            sent_seq = 0;
        }
        publish(&view, &tick);
        if tick.reboot {
            timeout_reboot();
        }
        park(tick.park_ms);
    }
}

fn load_view() -> Option<View> {
    let mut buf = [0u8; VIEW_LEN];
    let n = sys(
        WATCHDOG,
        0,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    if n != VIEW_LEN as i64 {
        return None;
    }
    read_view(&buf)
}

fn poll_reply(seq: u16) -> bool {
    sys(WATCHDOG, 2, u64::from(IDENT), u64::from(seq), 0, 0, 0) == 1
}

fn publish(view: &View, tick: &Tick) {
    let status = Status {
        enabled: view.enabled,
        ok: tick.ok,
        paused: tick.paused,
        last_reply_ms: tick.last_reply_ms,
        target: view.target,
    };
    let mut buf = [0u8; STATUS_LEN];
    if write_status(&mut buf, &status) {
        let _ = sys(
            WATCHDOG,
            3,
            buf.as_ptr() as u64,
            buf.len() as u64,
            0,
            0,
            0,
        );
    }
}

fn park(deadline_ms: u64) {
    let _ = sys(WATCHDOG, 4, deadline_ms, 0, 0, 0, 0);
    let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
}

fn timeout_reboot() {
    post(b"watchdog timeout, rebooting");
    let _ = sys(POWER, 2, 0, 0, 0, 0, 0);
}

fn post(text: &[u8]) {
    let n = text.len().min(80);
    let _ = sys(LOG_POST, text.as_ptr() as u64, n as u64, 0, 0, 0, 0);
}

fn time_ms() -> u64 {
    sys(TIME_MS, 0, 0, 0, 0, 0, 0) as u64
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    panic_rt::stop(b"watchdog", info, panic_rt::Stop::Exit);
}
