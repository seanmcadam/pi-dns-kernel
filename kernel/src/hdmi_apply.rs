//! MMIO and mailbox for a native HDMI1 modeset.
//!
//! The write list and its order come from `hdmi-native`. A failed step
//! returns. It does not spin without a tick budget and a spin cap.

use core::ptr::addr_of;

use hdmi_native::hdmi_native_apply::{
    apply_items, hvs_global_enable, ApplyStep, DlistProbe, ScanSnap, DISPSTAT_GAP_MS,
    DISPSTAT_MODE_INIT, DISPSTAT_MODE_RUN, DISPSTAT_MODE_SHIFT, DLIST_WORDS, FB_PHYS, FB_REGION,
    HDMI_ACTIVE_WAIT_MS, RECENTER_GAP_MS, RECENTER_WAIT_MS,
};
use hdmi_native::hdmi_native_plan::{core_raise, Block, Op, Plan, Write, CLOCK_CORE, CLOCK_M2MC};

use crate::exception::read_u32_catching;

/// HDMI1 register file. `bcm2711.dtsi` `hdmi@7ef05700`, low peripheral.
const HDMI1: u64 = 0xFEF0_5700;
/// Shared HD block. HDMI1 video control is `+0x48`.
const HD: u64 = 0xFEF2_0000;
/// HDMI1 DVP. `reg-names` "dvp" at `0x7ef05300`.
const DVP1: u64 = 0xFEF0_5300;
/// HDMI1 PHY at `0x7ef05f00`.
const PHY1: u64 = 0xFEF0_5F00;
/// HDMI1 rate-manager at `0x7ef05f80`.
const RM1: u64 = 0xFEF0_5F80;
/// HDMI1 CSC at `0x7ef00280`.
const CSC1: u64 = 0xFEF0_0280;
/// pixelvalve4.
const PV4: u64 = 0xFE21_6000;
/// HVS. Display-list SRAM starts at `SCALER5_DLIST_START`.
const HVS: u64 = 0xFE40_0000;
const DLIST: u64 = 0x4000;

const HDMI_ACTIVE: u32 = 1 << 1;
const RECENTER_DONE: u32 = 1 << 14;
/// Hard stop if the tick counter does not move.
const SPIN_CAP: u32 = 20_000_000;

pub struct ApplyResult {
    pub ok: bool,
    pub step: &'static str,
    /// Clock 13 was programmed, so an HDMI register read will not stall
    /// on a stopped HSM clock.
    pub hdmi_live: bool,
    /// True once the HVS bind step is reached. A failure before that,
    /// including a core clock that reads back as 0, wrote no HVS register.
    pub hvs_started: bool,
}

/// Linker reservation against [`FB_PHYS`] / [`FB_REGION`].
pub fn region_ok() -> bool {
    extern "C" {
        static __hdmi_fb_start: u8;
        static __hdmi_fb_end: u8;
    }
    let start = crate::addr::virt_to_phys(addr_of!(__hdmi_fb_start) as u64);
    let end = crate::addr::virt_to_phys(addr_of!(__hdmi_fb_end) as u64);
    start == FB_PHYS && end.saturating_sub(start) == FB_REGION
}

/// `SCALER_DISPLIST0` and whether channel 0 is in INIT or RUN.
pub fn probe_dlist() -> DlistProbe {
    let displist = read_ok(HVS + 0x20).unwrap_or(0xffff_ffff);
    let stat = read_ok(HVS + 0x48).unwrap_or(0);
    let mode = (stat >> DISPSTAT_MODE_SHIFT) & 3;
    DlistProbe {
        displist,
        scanning: mode == DISPSTAT_MODE_INIT || mode == DISPSTAT_MODE_RUN,
    }
}

/// Scheduler, PHY reset, pixel-valve control, HVS `DISPSTAT0`.
/// A faulting load is `0xffffffff`.
pub fn sample() -> (u32, u32, u32, u32) {
    (
        read_ok(HDMI1 + 0xe0).unwrap_or(0xffff_ffff),
        read_ok(PHY1).unwrap_or(0xffff_ffff),
        read_ok(PV4).unwrap_or(0xffff_ffff),
        read_ok(HVS + 0x48).unwrap_or(0xffff_ffff),
    )
}

/// Issue `plan` in [`apply_items`] order. `hdmi_mode` selects the
/// `HDMI_ACTIVE` poll (set for HDMI, clear for DVI).
pub fn program(plan: &Plan, hdmi_mode: bool) -> ApplyResult {
    let Some(seq) = apply_items(plan) else {
        return fail("plan", false, false);
    };
    let mut hdmi_live = false;
    let mut hvs_started = false;
    let mut i = 0usize;
    while i < seq.len() {
        let Some((step, _)) = seq.get(i) else {
            return fail("plan", hdmi_live, hvs_started);
        };
        touch();
        if step == ApplyStep::HvsBind {
            hvs_started = true;
        }
        if step == ApplyStep::HvsEarly && !enable_hvs() {
            return fail("hvs", hdmi_live, hvs_started);
        }
        while i < seq.len() {
            let Some((next, index)) = seq.get(i) else {
                break;
            };
            if next != step {
                break;
            }
            let write = &plan.writes()[index as usize];
            let ok = if write.block == Block::Clock {
                let id = u32::from(write.offset);
                let set = set_clock(id, write.value);
                if set && id == u32::from(CLOCK_M2MC) {
                    hdmi_live = true;
                }
                set
            } else {
                apply_mmio(write)
            };
            if !ok {
                return fail(step.name(), hdmi_live, hvs_started);
            }
            i += 1;
        }
        let after = match step {
            ApplyStep::Dlist => {
                if dlist_landed(plan) {
                    Ok(())
                } else {
                    Err("dlist")
                }
            }
            ApplyStep::Mode => {
                if wait_active(hdmi_mode) {
                    Ok(())
                } else {
                    Err("active")
                }
            }
            ApplyStep::RecenterHi => {
                wait_ms(RECENTER_GAP_MS);
                Ok(())
            }
            ApplyStep::RecenterLo => {
                if wait_recenter() {
                    Ok(())
                } else {
                    Err("fifo")
                }
            }
            _ => Ok(()),
        };
        if let Err(name) = after {
            return fail(name, hdmi_live, hvs_started);
        }
    }
    ApplyResult {
        ok: true,
        step: "done",
        hdmi_live,
        hvs_started,
    }
}

fn fail(step: &'static str, hdmi_live: bool, hvs_started: bool) -> ApplyResult {
    ApplyResult {
        ok: false,
        step,
        hdmi_live,
        hvs_started,
    }
}

/// Context words are the `0xc0c0c0c0` placeholder. The HVS replaces them
/// once the channel runs, so a mismatch there is not a missed store.
fn dlist_landed(plan: &Plan) -> bool {
    let mut checked = false;
    for write in plan.writes() {
        if write.block != Block::Dlist || write.value == 0xc0c0_c0c0 {
            continue;
        }
        checked = true;
        let Some(got) = read_ok(HVS + DLIST + u64::from(write.offset) * 4) else {
            return false;
        };
        if got != write.value {
            return false;
        }
    }
    checked
}

/// `SCALER_DISPCTRL`, two `DISPSTAT0` samples, `DISPLIST0`, `PV_STAT`,
/// the HDMI1 scheduler, PHY reset, and hot-plug, plus the core clock.
/// HDMI-block reads are skipped when `hdmi_live` is false.
///
/// The two status reads are [`DISPSTAT_GAP_MS`] apart (1 ms). A 1080p
/// line is about 15 µs, so a back-to-back pair can land on the same line.
/// The wait stops at that deadline, or at [`SPIN_CAP`] if the tick counter
/// is stuck.
pub fn sample_scan(hdmi_live: bool) -> ScanSnap {
    let dispctrl = read_ok(HVS).unwrap_or(0xffff_ffff);
    let stat_a = read_ok(HVS + 0x48).unwrap_or(0xffff_ffff);
    pause_ms(DISPSTAT_GAP_MS);
    let stat_b = read_ok(HVS + 0x48).unwrap_or(0xffff_ffff);
    let displist = read_ok(HVS + 0x20).unwrap_or(0xffff_ffff);
    let pv_stat = read_ok(PV4 + 0x2c).unwrap_or(0xffff_ffff);
    let (sch, phy, hpd) = if hdmi_live {
        (
            Some(read_ok(HDMI1 + 0xe0).unwrap_or(0xffff_ffff)),
            Some(read_ok(PHY1).unwrap_or(0xffff_ffff)),
            Some(read_ok(HDMI1 + 0x1a8).unwrap_or(0xffff_ffff)),
        )
    } else {
        (None, None, None)
    };
    let (ctl0, fb, pitch, end_marker) = dlist_sample(displist);
    ScanSnap {
        dispctrl,
        stat_a,
        stat_b,
        displist,
        pv_stat,
        sch,
        phy,
        hpd,
        core_hz: clock_rate(u32::from(CLOCK_CORE)),
        ctl0,
        fb,
        pitch,
        end_marker,
    }
}

fn dlist_sample(displist: u32) -> (u32, u32, u32, u32) {
    (
        dlist_word(displist, 0),
        dlist_word(displist, 5),
        dlist_word(displist, 7),
        dlist_word(displist, 8),
    )
}

fn dlist_word(base: u32, index: u32) -> u32 {
    let word = base.saturating_add(index);
    if word >= DLIST_WORDS {
        return 0xffff_ffff;
    }
    read_ok(HVS + DLIST + u64::from(word) * 4).unwrap_or(0xffff_ffff)
}

fn clock_rate(id: u32) -> u32 {
    touch();
    let get = crate::fb_con::msg_get_clock_rate(id);
    let (ok, _, rate) = crate::fb_con::mbox_tag(&get);
    if ok {
        rate
    } else {
        0
    }
}

/// Spin until `ms` of timer time has passed. Used for the 1 ms
/// `DISPSTAT0` pair. A stuck tick counter stops at the same cap as the
/// other polls.
pub fn pause_ms(ms: u64) {
    let start = crate::timer::millis();
    let mut spins = 0u32;
    loop {
        let elapsed = crate::timer::millis().saturating_sub(start);
        if elapsed >= ms {
            break;
        }
        if spins >= SPIN_CAP && elapsed == 0 {
            break;
        }
        spins = spins.wrapping_add(1);
        if spins & 0xfff == 0 {
            touch();
        }
        core::hint::spin_loop();
    }
    touch();
}

fn enable_hvs() -> bool {
    let Some(cur) = read_ok(HVS) else {
        return false;
    };
    let Some(next) = hvs_global_enable(cur) else {
        return true;
    };
    store(HVS, next);
    true
}

fn apply_mmio(write: &Write) -> bool {
    if write.block == Block::Dlist && write.op != Op::Write {
        return false;
    }
    let Some(pa) = reg_addr(write) else {
        return false;
    };
    let Some(cur) = read_ok(pa) else {
        return false;
    };
    let next = match write.op {
        Op::Write => write.value,
        Op::Or => cur | write.value,
        Op::Rmw => (cur & !write.mask) | write.value,
    };
    store(pa, next);
    true
}

fn reg_addr(write: &Write) -> Option<u64> {
    let base = match write.block {
        Block::Hdmi => HDMI1,
        Block::Hd => HD,
        Block::Dvp => DVP1,
        Block::Phy => PHY1,
        Block::Rm => RM1,
        Block::Csc => CSC1,
        Block::Pv => PV4,
        Block::Hvs => HVS,
        Block::Dlist => HVS + DLIST + u64::from(write.offset) * 4,
        Block::Clock => return None,
    };
    if write.block == Block::Dlist {
        Some(base)
    } else {
        Some(base + u64::from(write.offset))
    }
}

fn set_clock(id: u32, hz: u32) -> bool {
    touch();
    let state = crate::fb_con::msg_get_clock_state(id);
    let (ok, _, val) = crate::fb_con::mbox_tag(&state);
    if !ok || val & 1 == 0 {
        let on = crate::fb_con::msg_set_clock_state(id, 1);
        let (ok, _, _) = crate::fb_con::mbox_tag(&on);
        if !ok {
            return false;
        }
    }
    touch();
    // Clock 4 is a minimum, matching `clk_set_min_rate` on the HVS core
    // clock. A firmware rate that is already at least `hz` is left alone.
    if id == u32::from(CLOCK_CORE) {
        let current = clock_rate(id);
        if core_raise(current, hz).is_none() {
            return current != 0;
        }
    }
    let set = crate::fb_con::msg_set_clock_rate(id, hz);
    let (ok, _, _) = crate::fb_con::mbox_tag(&set);
    if !ok {
        return false;
    }
    touch();
    let get = crate::fb_con::msg_get_clock_rate(id);
    let (ok, _, rate) = crate::fb_con::mbox_tag(&get);
    ok && rate != 0
}

fn wait_active(hdmi_mode: bool) -> bool {
    poll_ms(HDMI_ACTIVE_WAIT_MS, || {
        let sch = read_ok(HDMI1 + 0xe0)?;
        Some((sch & HDMI_ACTIVE != 0) == hdmi_mode)
    })
}

fn wait_recenter() -> bool {
    poll_ms(RECENTER_WAIT_MS, || {
        let fifo = read_ok(HDMI1 + 0x74)?;
        Some(fifo & RECENTER_DONE != 0)
    })
}

fn poll_ms(limit_ms: u64, mut ready: impl FnMut() -> Option<bool>) -> bool {
    let freq = crate::timer::frequency().max(1);
    let start = crate::timer::get_ticks();
    let budget = (freq / 1000).saturating_mul(limit_ms).max(1);
    let mut spins = 0u32;
    loop {
        if spins >= SPIN_CAP || crate::timer::get_ticks().wrapping_sub(start) > budget {
            return false;
        }
        spins += 1;
        match ready() {
            Some(true) => return true,
            Some(false) => {}
            None => return false,
        }
        if spins & 0x3ff == 0 {
            touch();
        }
        core::hint::spin_loop();
    }
}

fn wait_ms(ms: u64) {
    let freq = crate::timer::frequency().max(1);
    let start = crate::timer::get_ticks();
    let need = (freq / 1000).saturating_mul(ms).max(1);
    let mut spins = 0u32;
    while spins < SPIN_CAP && crate::timer::get_ticks().wrapping_sub(start) < need {
        spins += 1;
        core::hint::spin_loop();
    }
}

fn touch() {
    crate::boot::keepalive();
    crate::act::note_progress(crate::timer::millis());
}

fn read_ok(pa: u64) -> Option<u32> {
    read_u32_catching(reg(pa))
}

fn store(pa: u64, value: u32) {
    unsafe {
        core::ptr::write_volatile(reg(pa), value);
    }
}

fn reg(pa: u64) -> *mut u32 {
    crate::addr::phys_to_virt(pa) as *mut u32
}
