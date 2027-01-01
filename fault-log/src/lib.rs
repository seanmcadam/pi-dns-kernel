//! Host tests for the kernel fault-line layout. The kernel compiles the
//! same file. This crate does not link into the image.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

#[path = "../../kernel/src/addr.rs"]
mod addr;

#[path = "../../kernel/src/fault_log.rs"]
mod fault_log;

#[path = "../../kernel/src/log_text.rs"]
mod log_text;

#[path = "../../kernel/src/crash_rec.rs"]
mod crash_rec;

#[path = "../../kernel/src/boot_rec.rs"]
mod boot_rec;

#[path = "../../kernel/src/board_rev.rs"]
mod board_rev;

#[path = "../../kernel/src/dhcp_lease.rs"]
mod dhcp_lease;

#[path = "../../kernel/src/dhcp_rx.rs"]
mod dhcp_rx;

#[path = "../../kernel/src/debug_page.rs"]
mod debug_page;

#[cfg(test)]
#[path = "../../kernel/src/futex_link.rs"]
mod futex_link;

#[cfg(test)]
#[path = "../../kernel/src/pool_sched.rs"]
mod pool_sched;

#[cfg(test)]
#[path = "../../kernel/src/probe_slot.rs"]
mod probe_slot;

#[cfg(test)]
#[path = "../../kernel/src/clock_seq.rs"]
mod clock_seq;

#[cfg(test)]
#[path = "../../kernel/src/sdhci_cmd.rs"]
mod sdhci_cmd;

#[cfg(test)]
#[path = "../../kernel/src/fd_scope.rs"]
mod fd_scope;

#[path = "../../kernel/src/eth_frame.rs"]
mod eth_frame;

#[path = "../../kernel/src/fd_reap.rs"]
mod fd_reap;

#[allow(unexpected_cfgs)]
#[path = "../../kernel/src/net/rearm.rs"]
mod rearm;

#[path = "../../kernel/src/hdmi_decision.rs"]
mod hdmi_decision;

#[path = "../../kernel/src/hdmi_phy.rs"]
mod hdmi_phy;

#[path = "../../el0/dns/src/failover.rs"]
mod failover;

#[path = "../../el0/dns/src/health.rs"]
mod health;

#[path = "../../el0/dns/src/tcp.rs"]
mod tcp;

#[cfg(test)]
mod early_boot;

#[cfg(test)]
mod hdmi_decision_tests {
    use super::hdmi_decision::{decide_boot_action, BootDecision};

    #[test]
    fn cold_boot_both_ports_good() {
        let decision = decide_boot_action(0x400, 0x400);
        assert_eq!(decision, BootDecision::ColdBoot);
    }

    #[test]
    fn cold_boot_port0_good_port1_off() {
        let decision = decide_boot_action(0x400, 0x10);
        assert_eq!(decision, BootDecision::ColdBoot);
    }

    #[test]
    fn warm_reboot_port0_bad() {
        let decision = decide_boot_action(0x7ff, 0x400);
        assert_eq!(decision, BootDecision::WarmRebootPort0);
    }

    #[test]
    fn warm_reboot_port1_bad() {
        let decision = decide_boot_action(0x400, 0x7ff);
        assert_eq!(decision, BootDecision::WarmRebootPort1);
    }

    #[test]
    fn warm_reboot_both_ports_bad() {
        let decision = decide_boot_action(0x7ff, 0x7ff);
        assert_eq!(decision, BootDecision::WarmRebootBoth);
    }

    #[test]
    fn warm_reboot_port0_bad_port1_off() {
        let decision = decide_boot_action(0x7ff, 0x10);
        assert_eq!(decision, BootDecision::WarmRebootPort0);
    }

    #[test]
    fn cold_boot_read_fault() {
        let decision = decide_boot_action(0xffffffff, 0x400);
        assert_eq!(decision, BootDecision::ColdBoot);
    }

    #[test]
    fn cold_boot_both_read_fault() {
        let decision = decide_boot_action(0xffffffff, 0xffffffff);
        assert_eq!(decision, BootDecision::ColdBoot);
    }
}
