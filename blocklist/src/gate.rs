//! Which EL0 slot may change the machine.
//!
//! The kernel calls [`permit`] before a syscall writes the card, arms
//! power or a fault, or installs a clock sample. The allowed slot is the
//! task that already makes that call. Any other slot gets [`refusal`] and
//! the kernel does not start the write.
//!
//! Slot numbers match `kernel` `task`. Host tests live here because
//! `cargo test --lib` does not compile the kernel binary.

/// Supervisor slot of the DNS task.
pub const DNS: usize = 0;
/// Supervisor slot of the HTTP task.
pub const HTTP: usize = 1;
/// Supervisor slot of the spinner. It has no state-changing call.
pub const SPIN: usize = 2;
/// Supervisor slot of the log task.
pub const LOG: usize = 3;
/// Supervisor slot of the telnet task.
pub const TELNET: usize = 4;
/// Supervisor slot of the VNC task.
pub const VNC: usize = 5;
/// Supervisor slot of the HDMI task.
pub const HDMI: usize = 6;
/// Supervisor slot of the block-list task.
pub const BLOCK: usize = 7;
/// Supervisor slot of the NTP task.
pub const NTP: usize = 8;
/// Supervisor slot of the ping-watchdog task.
pub const WATCHDOG: usize = 9;
/// How many supervisor slots there are.
pub const SLOTS: usize = 10;

/// Live-flag for `slot`. `live` is in slot order: DNS, HTTP, spin, log,
/// telnet, VNC, HDMI, block, NTP, watchdog. An unknown slot is not live.
/// `BLOCK` reads `live[BLOCK]`, including when `live[HTTP]` is false.
pub fn slot_is_live(slot: usize, live: [bool; SLOTS]) -> bool {
    match slot {
        DNS | HTTP | SPIN | LOG | TELNET | VNC | HDMI | BLOCK | NTP | WATCHDOG => live[slot],
        _ => false,
    }
}

/// `resume` enters a slot only when that slot's live flag is set and its
/// main thread is not blocked on a socket.
pub fn resume_ready(slot: usize, live: [bool; SLOTS], blocked: bool) -> bool {
    !blocked && slot_is_live(slot, live)
}

/// Wrong task for a call that already refused with `-4`
/// (`ntp` op 1, `http_hold`, `log_publish`, `random`).
pub const DENIED: i64 = -4;

const _: () = assert!(DNS == super::random::DNS_SLOT);
const _: () = assert!(BLOCK == super::random::BLOCK_SLOT);
const _: () = assert!(HTTP == super::download::HTTP_SLOT);
const _: () = assert!(BLOCK == super::download::BLOCK_SLOT_NUM);
const _: () = assert!(SLOTS == 10);

/// One gated operation. The names are the syscall, or one op of a syscall
/// whose other ops are reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Syscall 67. `http-el0` `firmware.rs` is the only caller, including
    /// status and read-back. Staging, tryboot, promote, and rollback are
    /// this syscall.
    Fw,
    /// Syscall 47, including `which == 2` (`BLOCK.JSN`). `http-el0`
    /// `server.rs` `store_config`, `write_block_text`, and `config_save`.
    ConfigWrite,
    /// Syscall 19. `http-el0` `add_record_from_body`.
    ConfigAdd,
    /// Syscall 20. `http-el0` `delete_record_from_body`.
    ConfigRemove,
    /// Syscall 49. `http-el0` `handle_dns_config`. Rewrites `CONFIG.JSN`.
    ConfigSetCache,
    /// Syscall 56. `http-el0` display form. Rewrites `CONFIG.JSN`.
    DisplaySet,
    /// Syscall 75. `http-el0` `config_save` after a confirmed reboot.
    /// Writes `NET.PND`.
    NetArm,
    /// Syscall 48. `http-el0` `handle_log_fill`. Appends `LOG.TXT` directly.
    LogFill,
    /// Syscall 54 op 0. `http-el0` `handle_cache_plant`.
    CachePlant,
    /// Syscall 23. Lab build. `http-el0` `/debug/fault/guard`.
    FaultGuard,
    /// Syscall 24. Lab build. `http-el0` `/debug/fault/text`.
    FaultText,
    /// Syscall 27. Lab build. `http-el0` `/debug/spin`.
    DebugSpin,
    /// Syscall 43. Lab build. `http-el0` `/debug/crash/...`.
    DebugCrash,
    /// Syscall 58. `http-el0` power form, and firmware reboot (syscall 67
    /// op 6) which runs on that same task. Already refused other slots
    /// with `-3`.
    Power,
    /// Syscall 72 op 0. `http-el0` `/debug/boot`. Op 1 is a read and is
    /// not this op. Already refused other slots with `-3`.
    BootArm,
    /// Syscall 71 op 0. `http-el0` crash arm. Already `-3`.
    CrashArm,
    /// Syscall 71 op 4. `http-el0` deletes `CRASH000.TXT` through
    /// `CRASH007.TXT`. Already `-3`.
    CrashClear,
    /// Syscall 59. `http-el0` start and stop. Already `-3`.
    VncCtrl,
    /// Syscall 82. `http-el0` lab hold of a closing socket. Already `-4`.
    HttpHold,
    /// Syscall 80 op 19. `http-el0` queues one download. Already `-4`.
    BlockPost,
    /// Syscall 33. `log-el0` appends `LOG.TXT` and nothing else.
    FileWrite,
    /// Syscall 45. `log-el0` reloads `LOG.JSN` and may write the default.
    LogReload,
    /// Syscall 30. `log-el0` prints a line and stores it in the recent buffer.
    LogEmit,
    /// Syscall 39. `log-el0` publishes one line. Already `-4`.
    LogPublish,
    /// Syscall 85 op 1. `ntp-el0` installs one sample. Already `-4`.
    NtpSet,
    /// Syscall 85 op 2. `ntp-el0` asks not to be entered until a deadline.
    /// Already `-4`.
    NtpWake,
    /// Syscall 55 ops 0 through 3. `hdmi-el0` mailbox and framebuffer.
    /// Already `-3`. Ops 4 through 7 are reads.
    HdmiIo,
    /// Syscall 54 op 1. `dns-el0` takes the planted request.
    CacheTake,
    /// Syscall 53. `dns-el0` publishes cache counters.
    SetCacheStats,
    /// Syscall 57. `dns-el0` publishes the top-N blob. Already `-4`.
    DnsTop,
    /// Syscall 65. `dns-el0` publishes load counters. Already `-4`.
    DnsLoad,
    /// Syscall 60. `dns-el0` publishes upstream health. Already `-4`.
    UpstreamHealth,
    /// Syscall 83 op 1. `dns-el0` publishes the query book. Already `-4`.
    /// Op 0 is a read.
    PanelPublish,
    /// Syscall 80 ops that rebuild the table or write list files:
    /// 0, 1, 2, 6, 8, 9, 13, 14, 17. `block-el0` only. Op 8 already
    /// limits names to `BLOCK.TMP`, `BLOCK.IDX`, and `XXXXXXXX.NFO`.
    BlockMutate,
    /// Syscall 80 op 20. `block-el0` takes the queued download. Already `-4`.
    BlockTake,
    /// Syscall 80 op 21. `block-el0` clears a running download. Already `-4`.
    BlockFinish,
    /// Syscall 84. DNS transaction ids and the block task's TLS bytes.
    /// Already `-4` for every other slot.
    Random,
    /// Syscall 17. No EL0 task calls it. The DNS task publishes the live
    /// count through syscall 53. Refused for every slot.
    SetCacheEntries,
    /// Syscall 87 ops 0–4. `watchdog-el0` reads the view, sends and polls
    /// ICMP, publishes status, and parks. Already `-4`.
    Watchdog,
    /// Syscall 88. `http-el0` inventories reclaimable SD files and deletes
    /// a category mask. No file name crosses from user space.
    SdFiles,
    /// Syscall 58 action 2 from slot 9, or syscall 87 op 6. Watchdog
    /// timeout reboot. Shutdown and tryboot stay HTTP-only.
    WatchdogReboot,
}

/// `true` when `slot` is one of the tasks that call `op` today.
pub const fn permit(slot: usize, op: Op) -> bool {
    slot < SLOTS && (allow_mask(op) & (1u16 << (slot as u32))) != 0
}

/// What a refused slot gets. No side effect has happened yet.
///
/// Power, boot arm, crash arm, crash clear, VNC control, and the HDMI
/// mailbox already returned `-3`. Every other gated op returns [`DENIED`].
pub const fn refusal(op: Op) -> i64 {
    match op {
        Op::Power | Op::BootArm | Op::CrashArm | Op::CrashClear | Op::VncCtrl | Op::HdmiIo => -3,
        _ => DENIED,
    }
}

const fn bit(slot: usize) -> u16 {
    1u16 << (slot as u32)
}

const fn allow_mask(op: Op) -> u16 {
    match op {
        Op::Fw
        | Op::ConfigWrite
        | Op::ConfigAdd
        | Op::ConfigRemove
        | Op::ConfigSetCache
        | Op::DisplaySet
        | Op::NetArm
        | Op::LogFill
        | Op::CachePlant
        | Op::FaultGuard
        | Op::FaultText
        | Op::DebugSpin
        | Op::DebugCrash
        | Op::Power
        | Op::BootArm
        | Op::CrashArm
        | Op::CrashClear
        | Op::VncCtrl
        | Op::HttpHold
        | Op::BlockPost
        | Op::SdFiles => bit(HTTP),
        Op::FileWrite | Op::LogReload | Op::LogEmit | Op::LogPublish => bit(LOG),
        Op::NtpSet | Op::NtpWake => bit(NTP),
        Op::Watchdog | Op::WatchdogReboot => bit(WATCHDOG),
        Op::HdmiIo => bit(HDMI),
        Op::CacheTake
        | Op::SetCacheStats
        | Op::DnsTop
        | Op::DnsLoad
        | Op::UpstreamHealth
        | Op::PanelPublish => bit(DNS),
        Op::BlockMutate | Op::BlockTake | Op::BlockFinish => bit(BLOCK),
        Op::Random => bit(DNS) | bit(BLOCK),
        Op::SetCacheEntries => 0,
    }
}

/// Block syscall ops that write. `None` is a read (lookup, status, handoff,
/// file read, length, mtime, clock, CA, boot image, interface, fetch phase)
/// and stays open so DNS op 3 and HTTP ops 4 and 22 keep working.
pub const fn block_mutate(op: u64) -> Option<Op> {
    match op {
        0 | 1 | 2 | 6 | 8 | 9 | 13 | 14 | 17 | 24 => Some(Op::BlockMutate),
        19 => Some(Op::BlockPost),
        20 => Some(Op::BlockTake),
        21 => Some(Op::BlockFinish),
        _ => None,
    }
}

/// `file_write` may create or append only `LOG.TXT`.
///
/// That is the only name `log-el0` passes. `http-el0` does not call
/// `file_write`. Firmware staging uses syscall 67. Config saves use
/// syscall 47. The block task uses syscall 80. A boot, firmware, config,
/// crash, HDMI, or block-list name is refused even though the allow list
/// is already just `LOG.TXT`. The compare is case-insensitive, so
/// `kernel8.img` and `KERNEL8.IMG` are the same file. `LOG.TXT` itself
/// must be those exact bytes, which is what the log task sends.
pub fn file_write_name(name: &str) -> bool {
    if owned_name(name) {
        return false;
    }
    name == "LOG.TXT"
}

/// Files the firmware, config, crash, HDMI, and block paths own.
/// Not a `file_write` target.
fn owned_name(name: &str) -> bool {
    if eq_ci(name, "kernel_2712.img") || crash_file(name) {
        return true;
    }
    OWNED.iter().any(|item| eq_ci(name, item))
}

fn crash_file(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 12
        && eq_ci(&name[..5], "CRASH")
        && bytes[5].is_ascii_digit()
        && bytes[6].is_ascii_digit()
        && bytes[7].is_ascii_digit()
        && eq_ci(&name[8..], ".TXT")
}

fn eq_ci(name: &str, upper: &str) -> bool {
    let left = name.as_bytes();
    let right = upper.as_bytes();
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(byte, want)| byte.to_ascii_uppercase() == *want)
}

/// Uppercase FAT names. `file_write` refuses these in any case.
const OWNED: &[&str] = &[
    "KERNEL8.IMG",
    "KERNEL8.NEW",
    "KERNEL8.BAK",
    "KN8.TMP",
    "KN8.OLD",
    "KN8B.TMP",
    "KN8B.OLD",
    "TRYBOOT.TXT",
    "TRYB.TMP",
    "TRYB.OLD",
    "K2712.IMG",
    "K2712.NEW",
    "K2712.BAK",
    "K2712.TMP",
    "K2712.OLD",
    "FWTEST.BIN",
    "FWTEST.TMP",
    "FW.OLD",
    "FWRES.TXT",
    "KSTAT.TXT",
    "BSTAT.TXT",
    "CONFIG.TXT",
    "CONFIG.JSN",
    "CONFIG.BAK",
    "CFG.TMP",
    "CFG.OLD",
    "LOG.JSN",
    "LOGC.TMP",
    "LOGC.OLD",
    "BLOCK.JSN",
    "BLK.TMP",
    "BLK.OLD",
    "NET.PND",
    "BLOCK.IDX",
    "BLOCK.TMP",
    "BLOCK.DB",
    "BLKDB.TMP",
    "TESTCA.DER",
    "HDMISHUT.TXT",
    "VCLOG.TXT",
    "VCLOGPRE.TXT",
    "LOG1.TXT",
    "LOG2.TXT",
    "LOG3.TXT",
    "LOG4.TXT",
    "LOG5.TXT",
    "LOG6.TXT",
    "LOG7.TXT",
    "LOG8.TXT",
    "LOG9.TXT",
    "LOG10.TXT",
    "LOG11.TXT",
    "LOG12.TXT",
    "LOG13.TXT",
    "LOG14.TXT",
    "LOG15.TXT",
    "LOG16.TXT",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn callers(op: Op) -> &'static [usize] {
        match op {
            Op::Fw
            | Op::ConfigWrite
            | Op::ConfigAdd
            | Op::ConfigRemove
            | Op::ConfigSetCache
            | Op::DisplaySet
            | Op::NetArm
            | Op::LogFill
            | Op::CachePlant
            | Op::FaultGuard
            | Op::FaultText
            | Op::DebugSpin
            | Op::DebugCrash
            | Op::Power
            | Op::BootArm
            | Op::CrashArm
            | Op::CrashClear
            | Op::VncCtrl
            | Op::HttpHold
            | Op::BlockPost
            | Op::SdFiles => &[HTTP],
            Op::FileWrite | Op::LogReload | Op::LogEmit | Op::LogPublish => &[LOG],
            Op::NtpSet | Op::NtpWake => &[NTP],
            Op::Watchdog | Op::WatchdogReboot => &[WATCHDOG],
            Op::HdmiIo => &[HDMI],
            Op::CacheTake
            | Op::SetCacheStats
            | Op::DnsTop
            | Op::DnsLoad
            | Op::UpstreamHealth
            | Op::PanelPublish => &[DNS],
            Op::BlockMutate | Op::BlockTake | Op::BlockFinish => &[BLOCK],
            Op::Random => &[DNS, BLOCK],
            Op::SetCacheEntries => &[],
        }
    }

    fn all_ops() -> [Op; 41] {
        [
            Op::Fw,
            Op::ConfigWrite,
            Op::ConfigAdd,
            Op::ConfigRemove,
            Op::ConfigSetCache,
            Op::DisplaySet,
            Op::NetArm,
            Op::LogFill,
            Op::CachePlant,
            Op::FaultGuard,
            Op::FaultText,
            Op::DebugSpin,
            Op::DebugCrash,
            Op::Power,
            Op::BootArm,
            Op::CrashArm,
            Op::CrashClear,
            Op::VncCtrl,
            Op::HttpHold,
            Op::BlockPost,
            Op::FileWrite,
            Op::LogReload,
            Op::LogEmit,
            Op::LogPublish,
            Op::NtpSet,
            Op::NtpWake,
            Op::HdmiIo,
            Op::CacheTake,
            Op::SetCacheStats,
            Op::DnsTop,
            Op::DnsLoad,
            Op::UpstreamHealth,
            Op::PanelPublish,
            Op::BlockMutate,
            Op::BlockTake,
            Op::BlockFinish,
            Op::Random,
            Op::SetCacheEntries,
            Op::Watchdog,
            Op::WatchdogReboot,
            Op::SdFiles,
        ]
    }

    #[test]
    fn each_op_accepts_only_its_callers() {
        assert_eq!(all_ops().len(), 41);
        for op in all_ops() {
            let allow = callers(op);
            for slot in 0..SLOTS {
                let ok = permit(slot, op);
                assert_eq!(
                    ok,
                    allow.contains(&slot),
                    "{op:?} slot {slot} allow {allow:?}"
                );
            }
            assert!(!permit(SLOTS, op), "{op:?} past the last slot");
            assert!(!permit(usize::MAX, op), "{op:?} huge slot");
        }
    }

    #[test]
    fn refusal_keeps_the_existing_codes() {
        for op in [
            Op::Power,
            Op::BootArm,
            Op::CrashArm,
            Op::CrashClear,
            Op::VncCtrl,
            Op::HdmiIo,
        ] {
            assert_eq!(refusal(op), -3, "{op:?}");
        }
        for op in all_ops() {
            let code = refusal(op);
            if matches!(
                op,
                Op::Power | Op::BootArm | Op::CrashArm | Op::CrashClear | Op::VncCtrl | Op::HdmiIo
            ) {
                assert_eq!(code, -3);
            } else {
                assert_eq!(code, DENIED, "{op:?}");
            }
        }
    }

    #[test]
    fn block_writes_are_gated_and_reads_are_not() {
        for op in [0, 1, 2, 6, 8, 9, 13, 14, 17, 24] {
            assert_eq!(block_mutate(op), Some(Op::BlockMutate), "op {op}");
        }
        assert_eq!(block_mutate(19), Some(Op::BlockPost));
        assert_eq!(block_mutate(20), Some(Op::BlockTake));
        assert_eq!(block_mutate(21), Some(Op::BlockFinish));
        for op in [3, 4, 5, 7, 10, 11, 12, 15, 16, 18, 22, 23, 99] {
            assert_eq!(block_mutate(op), None, "op {op}");
        }
        assert!(permit(BLOCK, Op::BlockMutate));
        assert!(!permit(HTTP, Op::BlockMutate));
        assert!(!permit(DNS, Op::BlockMutate));
        assert!(permit(HTTP, Op::BlockPost));
        assert!(!permit(BLOCK, Op::BlockPost));
        assert!(permit(DNS, Op::Random));
        assert!(permit(BLOCK, Op::Random));
        assert!(!permit(HTTP, Op::Random));
        assert!(permit(WATCHDOG, Op::Watchdog));
        assert!(permit(WATCHDOG, Op::WatchdogReboot));
        assert!(!permit(HTTP, Op::Watchdog));
        assert!(!permit(HTTP, Op::WatchdogReboot));
        assert!(!permit(WATCHDOG, Op::Power));
        assert!(permit(HTTP, Op::Power));
    }

    #[test]
    fn file_write_accepts_the_log_and_refuses_boot_names() {
        assert!(file_write_name("LOG.TXT"));
        let refused = [
            "kernel8.img",
            "KERNEL8.IMG",
            "Kernel8.Img",
            "kernel8.new",
            "KERNEL8.NEW",
            "KERNEL8.BAK",
            "kernel8.bak",
            "config.txt",
            "CONFIG.TXT",
            "CONFIG.JSN",
            "CONFIG.BAK",
            "TRYBOOT.TXT",
            "tryboot.txt",
            "K2712.IMG",
            "K2712.NEW",
            "K2712.BAK",
            "K2712.TMP",
            "kernel_2712.img",
            "FWTEST.BIN",
            "FWTEST.TMP",
            "KN8.TMP",
            "NET.PND",
            "LOG.JSN",
            "BLOCK.JSN",
            "BLOCK.IDX",
            "BLOCK.TMP",
            "TESTCA.DER",
            "CRASH000.TXT",
            "crash007.txt",
            "LOG1.TXT",
            "LOG16.TXT",
            "log.txt",
            "FOO.TXT",
            "HDMISHUT.TXT",
        ];
        for name in refused {
            assert!(!file_write_name(name), "{name}");
        }
    }

    fn flags_only(slot: usize) -> [bool; SLOTS] {
        let mut live = [false; SLOTS];
        live[slot] = true;
        live
    }

    #[test]
    fn each_slot_reads_its_own_live_flag() {
        for slot in 0..SLOTS {
            let live = flags_only(slot);
            assert!(slot_is_live(slot, live), "slot {slot} live");
            assert!(resume_ready(slot, live, false), "slot {slot} ready");
            assert!(!resume_ready(slot, live, true), "slot {slot} blocked");
            for other in 0..SLOTS {
                if other != slot {
                    assert!(
                        !slot_is_live(other, live),
                        "slot {other} stayed live from {slot}"
                    );
                    assert!(!resume_ready(other, live, false), "slot {other} resumed");
                }
            }
        }
        let dead = [false; SLOTS];
        for slot in 0..SLOTS {
            assert!(!slot_is_live(slot, dead), "dead slot {slot}");
            assert!(!resume_ready(slot, dead, false), "dead slot {slot} resumed");
        }
        assert!(!slot_is_live(SLOTS, [true; SLOTS]));
        assert!(!resume_ready(usize::MAX, [true; SLOTS], false));
    }

    #[test]
    fn block_slot_ignores_http_live() {
        let mut live = [false; SLOTS];
        live[HTTP] = true;
        assert!(slot_is_live(HTTP, live));
        assert!(!slot_is_live(BLOCK, live));
        assert!(!resume_ready(BLOCK, live, false));

        live[HTTP] = false;
        live[BLOCK] = true;
        assert!(slot_is_live(BLOCK, live));
        assert!(resume_ready(BLOCK, live, false));
        assert!(!slot_is_live(HTTP, live));
        assert!(!resume_ready(HTTP, live, false));
        assert!(!resume_ready(BLOCK, live, true));
    }

    #[test]
    fn kernel_resume_selects_the_live_flag_by_slot() {
        let src = include_str!("../../kernel/src/task.rs");
        let live = src.split("#[cfg(test)]").next().unwrap();
        assert!(live.contains("fn resume(slot: usize, task: *mut Task)"));
        assert!(!live.contains("fn resume(slot: usize, task: *mut Task, dns: bool)"));
        assert!(live.contains("blocklist::gate::slot_is_live"));
        assert!(live.contains("resume(DNS_SLOT, addr_of_mut!(TASK))"));
        assert!(live.contains("resume(HTTP_SLOT, addr_of_mut!(HTTP_TASK))"));
        assert!(live.contains("resume(BLOCK_SLOT, addr_of_mut!(BLOCK_TASK))"));
        assert!(live.contains("WATCHDOG_SLOT"));
        assert!(!live.contains("resume(BLOCK_SLOT, addr_of_mut!(BLOCK_TASK), false)"));
        assert!(!live.contains("resume(HTTP_SLOT, addr_of_mut!(HTTP_TASK), false)"));
        assert!(live.contains("BLOCK_LIVE"));
    }
}
