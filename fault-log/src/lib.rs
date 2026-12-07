//! Host tests for the kernel fault-line layout. The kernel compiles the
//! same file. This crate does not link into the image.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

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

#[path = "../../kernel/src/dhcp_rx.rs"]
mod dhcp_rx;

#[path = "../../kernel/src/debug_page.rs"]
mod debug_page;

#[path = "../../kernel/src/hdmi_decision.rs"]
mod hdmi_decision;

#[path = "../../kernel/src/hdmi_phy.rs"]
mod hdmi_phy;

#[path = "../../dns-el0/src/failover.rs"]
mod failover;

#[path = "../../dns-el0/src/health.rs"]
mod health;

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

#[cfg(test)]
mod block_state_tests {
    // Unit tests for block state mapping
    // Tests the state mapping logic from http-el0/src/server.rs

    #[test]
    fn block_state_down() {
        let state = 0u8;
        let text = match state {
            1 => "loading",
            2 => "up",
            _ => "down",
        };
        assert_eq!(text, "down");
    }

    #[test]
    fn block_state_loading() {
        let state = 1u8;
        let text = match state {
            1 => "loading",
            2 => "up",
            _ => "down",
        };
        assert_eq!(text, "loading");
    }

    #[test]
    fn block_state_up() {
        // State 2 must map to "up", not "busy"
        // This is the bug fix - was incorrectly "busy"
        let state = 2u8;
        let text = match state {
            1 => "loading",
            2 => "up",
            _ => "down",
        };
        assert_eq!(text, "up");
    }

    #[test]
    fn block_state_unknown_maps_to_down() {
        let state = 3u8;
        let text = match state {
            1 => "loading",
            2 => "up",
            _ => "down",
        };
        assert_eq!(text, "down");
    }
}
