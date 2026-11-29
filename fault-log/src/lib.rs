//! Host tests for the kernel fault-line layout. The kernel compiles the
//! same file. This crate does not link into the image.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../kernel/src/addr.rs"]
mod addr;

#[path = "../../kernel/src/fault_log.rs"]
mod fault_log;

#[path = "../../kernel/src/crash_rec.rs"]
mod crash_rec;

#[path = "../../kernel/src/boot_rec.rs"]
mod boot_rec;

#[path = "../../kernel/src/board_rev.rs"]
mod board_rev;

#[path = "../../dns-el0/src/failover.rs"]
mod failover;

#[path = "../../dns-el0/src/health.rs"]
mod health;

// Pure decision logic for warm reboot detection - shared between kernel and tests
pub mod hdmi_decision {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BootDecision {
        ColdBoot,
        WarmRebootPort0,
        WarmRebootPort1,
        WarmRebootBoth,
    }

    pub fn decide_boot_action(pwr0: u32, pwr1: u32) -> BootDecision {
        const BAD_POWER: u32 = 0x7ff;
        const MISS: u32 = 0xffff_ffff;

        let port0_bad = pwr0 != MISS && pwr0 == BAD_POWER;
        let port1_bad = pwr1 != MISS && pwr1 == BAD_POWER;

        match (port0_bad, port1_bad) {
            (true, true) => BootDecision::WarmRebootBoth,
            (true, false) => BootDecision::WarmRebootPort0,
            (false, true) => BootDecision::WarmRebootPort1,
            (false, false) => BootDecision::ColdBoot,
        }
    }
}

// Pure block state mapping - shared logic
pub mod block_state {
    pub fn map_state(state: u8) -> &'static str {
        match state {
            1 => "loading",
            2 => "up",
            _ => "down",
        }
    }
}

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
    use super::block_state::map_state;

    #[test]
    fn block_state_down() {
        assert_eq!(map_state(0), "down");
    }

    #[test]
    fn block_state_loading() {
        assert_eq!(map_state(1), "loading");
    }

    #[test]
    fn block_state_up() {
        // Critical: state 2 must map to "up", not "busy"
        assert_eq!(map_state(2), "up");
    }

    #[test]
    fn block_state_unknown_maps_to_down() {
        assert_eq!(map_state(3), "down");
        assert_eq!(map_state(255), "down");
    }
}
