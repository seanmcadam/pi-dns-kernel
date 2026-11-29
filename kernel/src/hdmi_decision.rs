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
