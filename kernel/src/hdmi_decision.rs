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

/// Non-handover HPD poll. `wait_hpd` and `wait_for_hpd_recovery` stay at
/// this cap (50 polls of 10 ms). A warm handover uses
/// `display.hdmi_hpd_wait_ms` instead.
pub const HPD_COLD_WAIT_MS: u64 = 500;
pub const HPD_COLD_POLL_MS: u64 = 10;

/// How many `HDMI_HOTPLUG` bit-0 samples count as stable. Linux
/// `vc5_hdmi_hp_detect` (`drivers/gpu/drm/vc4/vc4_hdmi.c`) reads
/// `HDMI_HOTPLUG` and tests `VC4_HDMI_HOTPLUG_CONNECTED` (bit 0,
/// `vc4_regs.h`). Three reads this far apart ignore a KVM that flaps
/// the pin while it boots. The gap is not a register field.
pub const HPD_STABLE_SAMPLES: u8 = 3;
pub const HPD_STABLE_GAP_MS: u64 = 100;

/// Running hot-plug tally. No MMIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HpdTrack {
    pub consecutive: u8,
    pub rose: bool,
}

impl HpdTrack {
    pub const fn new() -> Self {
        Self {
            consecutive: 0,
            rose: false,
        }
    }
}

/// One sample of the warm-handover HPD wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HpdWaitView {
    pub elapsed_ms: u64,
    pub rose: bool,
    /// `consecutive` reached [`HPD_STABLE_SAMPLES`].
    pub stable: bool,
    pub timed_out: bool,
    /// Stable enough for `stop_after`, or the budget is spent.
    pub stop: bool,
}

/// `true` when the next `HDMI_HOTPLUG` sample is due.
/// `last_ms == None` is the first sample and does not wait.
pub fn hpd_sample_due(last_ms: Option<u64>, now_ms: u64) -> bool {
    match last_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= HPD_STABLE_GAP_MS,
    }
}

/// Fold one hot-plug sample into `track`.
///
/// `connected` is `HDMI_HOTPLUG` bit 0 (low or high alias). `elapsed_ms`
/// is milliseconds since the first sample. `stop_after` is 3 on the
/// re-bring-up path and 1 on the legacy warm path. A stable sample wins
/// over a budget that expires on the same read.
pub fn hpd_on_sample(
    mut track: HpdTrack,
    connected: bool,
    elapsed_ms: u64,
    budget_ms: u64,
    stop_after: u8,
) -> (HpdTrack, HpdWaitView) {
    if connected {
        track.rose = true;
        track.consecutive = track.consecutive.saturating_add(1);
    } else {
        track.consecutive = 0;
    }
    let stable = track.consecutive >= HPD_STABLE_SAMPLES;
    let reached = stop_after > 0 && track.consecutive >= stop_after;
    let timed_out = !reached && elapsed_ms >= budget_ms;
    let view = HpdWaitView {
        elapsed_ms,
        rose: track.rose,
        stable,
        timed_out,
        stop: reached || timed_out,
    };
    (track, view)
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

    #[test]
    fn cold_hpd_wait_stays_500ms() {
        assert_eq!(HPD_COLD_WAIT_MS, 500);
        assert_eq!(HPD_COLD_POLL_MS, 10);
        assert_eq!(HPD_COLD_WAIT_MS / HPD_COLD_POLL_MS, 50);
    }

    #[test]
    fn warm_stability_is_three_reads_a_tenth_apart() {
        assert_eq!(HPD_STABLE_SAMPLES, 3);
        assert_eq!(HPD_STABLE_GAP_MS, 100);
        assert!(u64::from(HPD_STABLE_SAMPLES - 1) * HPD_STABLE_GAP_MS < 15_000);
    }

    #[test]
    fn sample_gap_rejects_a_burst() {
        assert!(hpd_sample_due(None, 0));
        assert!(!hpd_sample_due(Some(0), 99));
        assert!(hpd_sample_due(Some(0), 100));
        assert!(hpd_sample_due(Some(1_000), 1_100));
    }

    #[test]
    fn three_highs_stop_stable_before_the_budget() {
        let mut track = HpdTrack::new();
        let mut view = hpd_view_blank();
        for elapsed in [0, 100, 200] {
            let (next, step) = hpd_on_sample(track, true, elapsed, 15_000, HPD_STABLE_SAMPLES);
            track = next;
            view = step;
            if elapsed < 200 {
                assert!(!step.stop);
            }
        }
        assert!(view.stop);
        assert!(view.stable);
        assert!(view.rose);
        assert!(!view.timed_out);
        assert_eq!(view.elapsed_ms, 200);
        assert_eq!(
            hpd_wait_debug(view.elapsed_ms, view.rose, view.stable),
            "hdmi hpd wait=200 rose=1 stable=1"
        );
    }

    #[test]
    fn flap_resets_the_run_of_highs() {
        let mut track = HpdTrack::new();
        let samples = [
            (0, true),
            (100, true),
            (200, false),
            (300, true),
            (400, true),
            (500, true),
        ];
        let mut view = hpd_view_blank();
        for (elapsed, on) in samples {
            let (next, step) = hpd_on_sample(track, on, elapsed, 15_000, HPD_STABLE_SAMPLES);
            track = next;
            view = step;
            if elapsed < 500 {
                assert!(!step.stop, "elapsed {elapsed}");
                assert!(!step.stable);
            }
        }
        assert!(view.stop);
        assert!(view.stable);
        assert!(view.rose);
        assert!(!view.timed_out);
        assert_eq!(view.elapsed_ms, 500);
    }

    #[test]
    fn warm_budget_is_not_capped_at_the_cold_wait() {
        let (_track, early) = hpd_on_sample(
            HpdTrack::new(),
            false,
            HPD_COLD_WAIT_MS,
            15_000,
            HPD_STABLE_SAMPLES,
        );
        assert!(!early.stop);
        assert!(!early.timed_out);
        let (_track, late) =
            hpd_on_sample(HpdTrack::new(), false, 15_000, 15_000, HPD_STABLE_SAMPLES);
        assert!(late.stop);
        assert!(late.timed_out);
        assert!(!late.rose);
        assert!(!late.stable);
        assert_eq!(
            hpd_wait_debug(late.elapsed_ms, late.rose, late.stable),
            "hdmi hpd wait=15000 rose=0 stable=0"
        );
    }

    #[test]
    fn a_single_high_then_the_budget_is_not_stable() {
        let (track, first) = hpd_on_sample(HpdTrack::new(), true, 0, 15_000, HPD_STABLE_SAMPLES);
        assert!(!first.stop);
        assert!(first.rose);
        assert_eq!(track.consecutive, 1);
        let (_track, view) = hpd_on_sample(track, false, 15_000, 15_000, HPD_STABLE_SAMPLES);
        assert!(view.timed_out);
        assert!(view.rose);
        assert!(!view.stable);
        assert_eq!(view.elapsed_ms, 15_000);
    }

    #[test]
    fn legacy_stops_on_the_first_high_without_calling_it_stable() {
        let (track, view) = hpd_on_sample(HpdTrack::new(), true, 80, 15_000, 1);
        assert!(view.stop);
        assert!(view.rose);
        assert!(!view.stable);
        assert!(!view.timed_out);
        assert_eq!(track.consecutive, 1);
        assert_eq!(
            hpd_wait_debug(view.elapsed_ms, view.rose, view.stable),
            "hdmi hpd wait=80 rose=1 stable=0"
        );
    }

    #[test]
    fn stable_sample_wins_when_the_budget_expires_together() {
        let mut track = HpdTrack::new();
        let (next, _) = hpd_on_sample(track, true, 0, 200, HPD_STABLE_SAMPLES);
        track = next;
        let (next, _) = hpd_on_sample(track, true, 100, 200, HPD_STABLE_SAMPLES);
        let (_track, view) = hpd_on_sample(next, true, 200, 200, HPD_STABLE_SAMPLES);
        assert!(view.stop);
        assert!(view.stable);
        assert!(!view.timed_out);
    }

    #[test]
    fn debug_lines_fit_the_logger_cap() {
        let wait = hpd_wait_debug(30_000, false, false);
        let pixel = format!("hdmi pixel hz={} fallback=1", u64::MAX);
        assert!(wait.len() <= 80);
        assert!(pixel.len() <= 80);
        assert_eq!(wait, "hdmi hpd wait=30000 rose=0 stable=0");
    }

    fn hpd_view_blank() -> HpdWaitView {
        HpdWaitView {
            elapsed_ms: 0,
            rose: false,
            stable: false,
            timed_out: false,
            stop: false,
        }
    }

    fn hpd_wait_debug(elapsed_ms: u64, rose: bool, stable: bool) -> String {
        format!(
            "hdmi hpd wait={elapsed_ms} rose={} stable={}",
            u8::from(rose),
            u8::from(stable)
        )
    }
}
