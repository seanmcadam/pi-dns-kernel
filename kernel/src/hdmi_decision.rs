//! Pure decision logic for HDMI warm reboot detection.
//! No dependencies - shared between kernel and fault-log tests.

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

/// A load that faulted. `snapshot` stores this for every register it reads.
pub const REG_MISS: u32 = 0xffff_ffff;

/// PHY power word the firmware leaves on both ports after a warm reboot.
pub const WARM_PWR: u32 = 0x7ff;

/// `HDMI_VID_CTL` (HD `+0x44`) the firmware hands over on that warm boot.
pub const WARM_VID: u32 = 0x001c_0000;

/// Pixel-valve `PV_CONTROL` enable, the bit `snapshot` treats as live.
const PV_ENABLE: u32 = 1;

/// Registers `hdmi_hw::snapshot` already reads. No MMIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoverRegs {
    pub pwr0: u32,
    pub pwr1: u32,
    pub vid: u32,
    /// pixelvalve2 `PV_CONTROL` (HDMI0).
    pub pv2: u32,
    /// pixelvalve4 `PV_CONTROL` (HDMI1).
    pub pv4: u32,
}

/// Firmware warm-boot handover: both PHY power words are `0x7ff`, HDMI0
/// video control is `0x001c0000`, and neither pixel valve is enabled.
/// A faulting read is not this state.
pub fn warm_handover(regs: HandoverRegs) -> bool {
    regs.pwr0 == WARM_PWR
        && regs.pwr1 == WARM_PWR
        && regs.vid == WARM_VID
        && valve_off(regs.pv2)
        && valve_off(regs.pv4)
}

fn valve_off(pv: u32) -> bool {
    pv != REG_MISS && pv & PV_ENABLE == 0
}

#[cfg(test)]
mod handover_tests {
    use super::*;

    fn regs(pwr0: u32, pwr1: u32, vid: u32, pv2: u32, pv4: u32) -> HandoverRegs {
        HandoverRegs {
            pwr0,
            pwr1,
            vid,
            pv2,
            pv4,
        }
    }

    #[test]
    fn firmware_warm_handover() {
        assert!(warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0, 0)));
    }

    #[test]
    fn cold_boot_picture_is_not_handover() {
        assert!(!warm_handover(regs(0x400, 0x400, 0x1818_0000, 1, 0)));
        assert!(!warm_handover(regs(0x400, 0x10, 0x1818_0000, 0, 1)));
    }

    #[test]
    fn power_word_alone_is_not_handover() {
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x1818_0000, 0, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x400, 0x001c_0000, 0, 0)));
        assert!(!warm_handover(regs(0x400, 0x7ff, 0x001c_0000, 0, 0)));
    }

    #[test]
    fn live_pixelvalve_is_not_handover() {
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 1, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0, 1)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0x11, 0)));
    }

    #[test]
    fn faulting_read_is_not_handover() {
        assert!(!warm_handover(regs(REG_MISS, 0x7ff, 0x001c_0000, 0, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, REG_MISS, 0, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, REG_MISS, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0, REG_MISS)));
    }

    #[test]
    fn other_control_bits_still_count_as_off() {
        assert!(warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0x10, 0x20)));
    }
}
