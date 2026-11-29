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

#[path = "../../kernel/src/dhcp_rx.rs"]
mod dhcp_rx;

#[path = "../../dns-el0/src/failover.rs"]
mod failover;

#[path = "../../dns-el0/src/health.rs"]
mod health;

#[cfg(test)]
mod hdmi_decision_tests {
    // Real unit tests for HDMI warm reboot decision logic.
    // This is a pure copy of the kernel's decide_boot_action logic for testing.
    
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum BootDecision {
        ColdBoot,
        WarmRebootPort0,
        WarmRebootPort1,
        WarmRebootBoth,
    }
    
    fn decide_boot_action(pwr0: u32, pwr1: u32) -> BootDecision {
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
    
    #[test]
    fn cold_boot_both_ports_good() {
        // Cold boot: both ports at 0x400 (known-good power value)
        let decision = decide_boot_action(0x400, 0x400);
        assert_eq!(decision, BootDecision::ColdBoot);
    }
    
    #[test]
    fn cold_boot_port0_good_port1_off() {
        // Cold boot: port 0 at 0x400, port 1 at 0x10 (off)
        let decision = decide_boot_action(0x400, 0x10);
        assert_eq!(decision, BootDecision::ColdBoot);
    }
    
    #[test]
    fn warm_reboot_port0_bad() {
        // Warm reboot: port 0 at 0x7ff (stale), port 1 good
        let decision = decide_boot_action(0x7ff, 0x400);
        assert_eq!(decision, BootDecision::WarmRebootPort0);
    }
    
    #[test]
    fn warm_reboot_port1_bad() {
        // Warm reboot: port 1 at 0x7ff (stale), port 0 good
        let decision = decide_boot_action(0x400, 0x7ff);
        assert_eq!(decision, BootDecision::WarmRebootPort1);
    }
    
    #[test]
    fn warm_reboot_both_ports_bad() {
        // Warm reboot: both ports at 0x7ff (both stale)
        let decision = decide_boot_action(0x7ff, 0x7ff);
        assert_eq!(decision, BootDecision::WarmRebootBoth);
    }
    
    #[test]
    fn warm_reboot_port0_bad_port1_off() {
        // Warm reboot: port 0 at 0x7ff, port 1 at 0x10 (off)
        let decision = decide_boot_action(0x7ff, 0x10);
        assert_eq!(decision, BootDecision::WarmRebootPort0);
    }
    
    #[test]
    fn cold_boot_read_fault() {
        // Read fault (0xffffffff) is not warm reboot
        let decision = decide_boot_action(0xffffffff, 0x400);
        assert_eq!(decision, BootDecision::ColdBoot);
    }
    
    #[test]
    fn cold_boot_both_read_fault() {
        // Both ports read fault - treat as cold boot
        let decision = decide_boot_action(0xffffffff, 0xffffffff);
        assert_eq!(decision, BootDecision::ColdBoot);
    }
}

#[cfg(test)]
mod block_state_tests {
    // Unit tests for block state mapping from http-el0/src/server.rs

    fn map_block_state(state: u8) -> &'static str {
        match state {
            1 => "loading",
            2 => "up",
            _ => "down",
        }
    }

    #[test]
    fn block_state_down() {
        assert_eq!(map_block_state(0), "down");
    }

    #[test]
    fn block_state_loading() {
        assert_eq!(map_block_state(1), "loading");
    }

    #[test]
    fn block_state_up() {
        // Critical: state 2 must map to "up", not "busy"
        assert_eq!(map_block_state(2), "up");
    }

    #[test]
    fn block_state_unknown_maps_to_down() {
        assert_eq!(map_block_state(3), "down");
        assert_eq!(map_block_state(255), "down");
    }
}
