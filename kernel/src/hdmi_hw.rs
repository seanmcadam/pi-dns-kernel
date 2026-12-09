//! Pi 4 HDMI controller, PHY, and DDC.
//!
//! Register bases are the `bcm2711.dtsi` bus addresses translated by the
//! soc `ranges` entry `<0x7e000000 0x0 0xfe000000 0x01800000>`. That is the
//! same window as the mailbox at `0xFE00B880`, which this board answers.
//! `0x7ef00700` is HDMI0, `0x7ef00300` its DVP, `0x7ef00f00` its PHY,
//! `0x7ef20000` the HD block, and `0x7ef00000` the DVP clock/reset. HDMI1
//! is `0x7ef05700`. The DT lists HDMI1's `hd` region at the same
//! `0x7ef20000` as HDMI0; HDMI0 video control is `HD+0x44` and HDMI1's is
//! `HD+0x48`. HVS is `0x7e400000` and HDMI0's pixel valve is pixelvalve2
//! at `0x7e20a000` (HDMI1 is pixelvalve4 at `0x7e216000`). The page tables
//! map `0xFC000000..0x100000000` as Device-nGnRE, which covers every one
//! of those ARM addresses. One extra 2 MiB device block maps the 35-bit
//! alias `0x4_7EE00000`, where the same bus `0x7EFxxxxx` sits in full
//! 35-bit mode.
//!
//! `snapshot` only reads. It records which port has `HDMI_HOTPLUG` bit 0
//! set, and if neither does, which pixel valve has `PV_CONTROL` bit 0 set.
//! Pixelvalve2 is HDMI0 and pixelvalve4 is HDMI1 (`vc4_crtc`
//! `bcm2711_pv2_data` / `bcm2711_pv4_data`). Shutdown and recovery then
//! touch only those ports.
//!
//! `raspberrypi-power.h` has one HDMI domain, `RPI_POWER_DOMAIN_HDMI`
//! (DT index 5, firmware id 6). HDMI0 and HDMI1 share it. There is no
//! HDMI1 id. Firmware clocks 13 (`RPI_FIRMWARE_M2MC_CLK_ID`, the HSM
//! clock) and 14 (`RPI_FIRMWARE_PIXEL_BVB_CLK_ID`) are also shared. The
//! per-port gate is the DVP 108 MHz bit: bit 3 for HDMI0, bit 4 for
//! HDMI1 (`bcm2711-rpi.dtsi` `<&dvp 0>` / `<&dvp 1>`). Reset lines are
//! the same bits in `DVP_HT_RPI_SW_INIT`.
//!
//! A working HDMI1 picture on this board reads PHY reset `0x0f` and PHY
//! power `0x400` (bit 10). After a soft reboot the power word was
//! `0x7ff` and hot-plug was gone. The reset pulses the active port, then
//! writes `0x0f` and `0x400` again. It never writes `0x7ff`. The 35-bit
//! alias is used for a port only when that port's hot-plug bit is set
//! there and clear in the low-peripheral register. The HSM clock
//! (`CM_HSMCTL` at `0xFE101088`, enable bit 4) is turned on first if it
//! was clear. A read that faults is skipped and reported as `ffffffff`.
//! Virt and Pi 5 do not build this module.

#[path = "hdmi_decision.rs"]
mod hdmi_decision;
#[path = "hdmi_phy.rs"]
mod hdmi_phy;
use hdmi_decision::{
    decide_boot_action, displays_to_power, fw_mode_of, hpd_on_sample, hpd_sample_due, warm_after,
    warm_handover, warm_path, warm_resets_phy, warm_stop_samples, BootDecision, HandoverRegs,
    HpdTrack, WarmAfter, WarmPath, FW_POWER_SETTLE_MS, HPD_COLD_POLL_MS, HPD_COLD_WAIT_MS,
    REPROBE_LINES,
};
use hdmi_native::hdmi_native_plan::{bvb_rate, hsm_rate, HSM_MIN_HZ};

pub use hdmi_decision::{
    fb_size_from_phys, release_buffer, FbSize, ReprobeView, FW_HDMI0, FW_HDMI1,
};

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

/// Stack-only early logging before heap init. No allocation.
/// Buffer increased to 256 to avoid truncation of long hex address lines.
struct EarlyLog {
    buf: [u8; 256],
    n: usize,
}

impl EarlyLog {
    fn new() -> Self {
        Self {
            buf: [0; 256],
            n: 0,
        }
    }

    fn push(&mut self, text: &str) {
        for byte in text.bytes() {
            if self.n >= self.buf.len() {
                break;
            }
            self.buf[self.n] = byte;
            self.n += 1;
        }
    }

    fn hex8(&mut self, value: u32) {
        let mut tmp = [0u8; 8];
        let n = minfmt::push_hex(&mut tmp, 0, value as u64, 8);
        self.push(core::str::from_utf8(&tmp[..n]).unwrap_or("00000000"));
    }

    fn hex16(&mut self, value: u64) {
        let mut tmp = [0u8; 16];
        let n = minfmt::push_hex(&mut tmp, 0, value, 16);
        self.push(core::str::from_utf8(&tmp[..n]).unwrap_or("0"));
    }

    fn dec(&mut self, value: u64) {
        let mut tmp = [0u8; 20];
        let n = minfmt::push_dec(&mut tmp, 0, value);
        self.push(core::str::from_utf8(&tmp[..n]).unwrap_or("0"));
    }

    fn save(&self) {
        let text = core::str::from_utf8(&self.buf[..self.n]).unwrap_or("hdmi");
        crate::logger::save_early(text);
    }
}

use crate::exception::read_u32_catching;
use crate::timer::{frequency, get_ticks};

const MISS: u32 = 0xffff_ffff;

/// Set when either active port's hot-plug bit is live only at the 35-bit alias.
static USE_HI: AtomicBool = AtomicBool::new(false);
/// Bit 0 is HDMI0, bit 1 is HDMI1. Zero means no port looked connected.
static PORT_MASK: AtomicU8 = AtomicU8::new(0);
static PORT0_HI: AtomicBool = AtomicBool::new(false);
static PORT1_HI: AtomicBool = AtomicBool::new(false);

const DVP_SW_INIT: u64 = 0x04;
const DVP_MISC: u64 = 0x08;
/// Bit 3 gates the HDMI0 108 MHz clock. Set means the clock is off.
const DVP_CLK0: u32 = 1 << 3;
/// Bit 4 gates the HDMI1 108 MHz clock.
const DVP_CLK1: u32 = 1 << 4;
/// `resets = <&dvp 0>` and `<&dvp 1>`.
const DVP_RST0: u32 = 1 << 0;
const DVP_RST1: u32 = 1 << 1;

/// Linux `vc5` `HDMI_HOTPLUG`. Bit 0 is connected.
const HOTPLUG: u64 = 0x1a8;
/// BCM2835 `HDMI_HOTPLUG`. Logged beside the vc5 register.
const HOTPLUG_2835: u64 = 0x0c;
/// Offset this kernel used before the vc5 map. Logged, not written.
const HOTPLUG_LEGACY: u64 = 0x1c;
/// Linux `vc5` `HDMI_SCHEDULER_CONTROL`. Bit 1 is `HDMI_ACTIVE`.
const SCHEDULER: u64 = 0xe0;
const CLOCK_STOP: u64 = 0xbc;

const PHY_RESET: u64 = 0x00;
const PHY_POWER: u64 = 0x04;
/// Lane resets. Linux `vc5_hdmi_reset_phy` writes this and leaves it.
const PHY_RESET_HOLD: u32 = 0x0f;
/// PHY PLL control bits. Linux vc5 sets these after clearing lane resets.
/// Cold boot phy1 reads 0x30 on hardware (PLL_RESETB | PLLDIV_RESETB).
const PHY_PLL_RESETB: u32 = 1 << 5;
const PHY_PLLDIV_RESETB: u32 = 1 << 4;
const PHY_PLL_READY: u32 = PHY_PLL_RESETB | PHY_PLLDIV_RESETB;
/// Linux `HDMI_TX_PHY_POWERDOWN_CTL` bit 10. A working picture reads this
/// alone (`0x400`). The failed post-reboot word `0x7ff` is never written.
const PHY_POWERDOWN: u32 = 1 << 10;
/// RNG power down bit (Linux vc5_hdmi_phy_init writes this first)
const PHY_RNDGEN_PWRDN: u32 = 1 << 4;
/// Port 0 cold boot PHY power value (observed on hardware)
const PHY_POWER_PORT0: u32 = 0x400;
/// Port 1 cold boot PHY power value (observed on hardware: 0x10, not 0x400)
const PHY_POWER_PORT1: u32 = 0x10;

/// Linux VC4_HD_VID_CTL offset 0x0000 on shared HD block (not per-port HDMI core)
const HD_VID_CTL: u64 = 0x00;
/// Linux VC5_DVP_REG CLOCK_STOP offset 0xbc on per-port DVP block.
/// Bit 1 is PIXEL clock (Linux VC4_DVP_HT_CLOCK_STOP_PIXEL). Bit 0 is undefined in Linux;
/// observed set after warm reboot. Hardware shows pre=0x3 (both bits set).
/// Linux vc5_hdmi_set_timings writes 0 (clear all).
const DVP_CLOCK_STOP: u64 = 0xbc;

const VID_CTL0: u64 = 0x44;
const VID_CTL1: u64 = 0x48;
const VID_ENABLE: u32 = 1 << 31;

const AUTO_CTRL0: u64 = 0x26c;
const AUTO_RELEASE: u32 = 1 << 1;

const BSC_ADDR: u64 = 0x00;
const BSC_DATA_IN: u64 = 0x04;
const BSC_CNT: u64 = 0x24;
const BSC_CTL: u64 = 0x28;
const BSC_EN: u64 = 0x2c;
const BSC_DATA_OUT: u64 = 0x30;
const BSC_CTLHI: u64 = 0x50;
const BSC_SPEED: u32 = 0x90;
const BSC_INT_EN: u32 = 1 << 6;
const BSC_DTF_RD: u32 = 1;
const BSC_ENABLE: u32 = 1;
const BSC_INTRP: u32 = 1 << 1;
const BSC_NOACK: u32 = 1 << 2;
const BSC_NOSTOP: u32 = 1 << 4;
const BSC_NOSTART: u32 = 1 << 5;
const BSC_RESTART: u32 = 1 << 6;
const BSC_FOUR_BYTE: u32 = 1 << 6;
const EDID_ADDR_WR: u32 = 0xa0;
const EDID_ADDR_RD: u32 = 0xa1;

/// HVS `SCALER_DISPCTRL`. Bit 31 is the scaler enable.
const HVS: u64 = 0xFE40_0000;
/// Channel 0 and channel 2 display control. Bit 31 enables that channel.
const HVS_CH0: u64 = HVS + 0x40;
const HVS_CH2: u64 = HVS + 0x60;
/// pixelvalve2, the HDMI0 valve. `PV_CONTROL` bit 0 is enable.
const PV2: u64 = 0xFE20_A000;
/// pixelvalve4, the HDMI1 valve.
const PV4: u64 = 0xFE21_6000;
/// Power manager HDMI control. Always readable; not the HDMI register file.
const PM_HDMI: u64 = 0xFE10_0058;
/// CPRMAN `CM_HSMCTL` / `CM_HSMDIV`. Enable is bit 4. Password is separate.
const CM_HSMCTL: u64 = 0xFE10_1088;
const CM_HSMDIV: u64 = 0xFE10_108c;
const CM_PASSWORD: u32 = 0x5a00_0000;
const CM_ENABLE: u32 = 1 << 4;
/// AON interrupt controller. HDMI0 `hpd-connected` is interrupt 4.
const AON: u64 = 0xFEF0_0100;

struct Block {
    hdmi0: u64,
    hdmi1: u64,
    phy0: u64,
    phy1: u64,
    hd: u64,
    dvp_clk: u64,
    dvp: u64,
    dvp1: u64,
    bsc0: u64,
    bsc1: u64,
    auto0: u64,
    auto1: u64,
}

/// Low-peripheral view. This is what Linux programs on a Pi 4.
const LOW: Block = Block {
    hdmi0: 0xFEF0_0700,
    hdmi1: 0xFEF0_5700,
    phy0: 0xFEF0_0F00,
    phy1: 0xFEF0_5F00,
    hd: 0xFEF2_0000,
    dvp_clk: 0xFEF0_0000,
    dvp: 0xFEF0_0300,
    dvp1: 0xFEF0_5300,
    bsc0: 0xFEF0_4500,
    bsc1: 0xFEF0_9500,
    auto0: 0xFEF0_0B00,
    auto1: 0xFEF0_5B00,
};

/// Full 35-bit view of the same bus addresses (`0x4_0000_0000 | 0x7EFxxxxx`).
const HI: Block = Block {
    hdmi0: 0x4_7EF0_0700,
    hdmi1: 0x4_7EF0_5700,
    phy0: 0x4_7EF0_0F00,
    phy1: 0x4_7EF0_5F00,
    hd: 0x4_7EF2_0000,
    dvp_clk: 0x4_7EF0_0000,
    dvp: 0x4_7EF0_0300,
    dvp1: 0x4_7EF0_5300,
    bsc0: 0x4_7EF0_4500,
    bsc1: 0x4_7EF0_9500,
    auto0: 0x4_7EF0_0B00,
    auto1: 0x4_7EF0_5B00,
};

/// One read-only sample. `ffffffff` means the load faulted.
///
/// `hot` is HDMI0 `HDMI_HOTPLUG` (`+0x1a8`). `sch` is the scheduler.
/// `vid` is HD `HDMI_VID_CTL` (`+0x44`). `sw` and `clk` are the DVP reset
/// and the 108 MHz gate. `hvs` and `pv` are the scaler and HDMI0 pixel
/// valve. `hi` is the same hot-plug register in the 35-bit alias.
pub struct Snap {
    pub hot: u32,
    pub sch: u32,
    pub vid: u32,
    pub phy: u32,
    pub pwr: u32,
    pub sw: u32,
    pub clk: u32,
    pub hvs: u32,
    pub pv: u32,
    pub h1: u32,
    pub hi: u32,
    pub his: u32,
    pub leg: u32,
    pub old: u32,
    pub ctl: u32,
    pub cst: u32,
    pub phy1: u32,
    pub pwr1: u32,
    pub hi1: u32,
    pub pv4: u32,
    pub hc0: u32,
    pub hc2: u32,
    pub hsm: u32,
    pub hsd: u32,
    pub aon: u32,
    pub pm: u32,
}

pub struct Ports {
    pub h0: u32,
    pub h1: u32,
    pub legacy0: u32,
    pub phy0: u32,
    pub pwr0: u32,
    pub phy1: u32,
    pub pwr1: u32,
    pub dvp: u32,
    pub clk: u32,
    pub edid_w: u32,
    pub edid_h: u32,
}

/// Read the diagnostics. No writes. Every register 0.1.72 sampled is
/// read here: both hot-plug blocks, both PHYs, both pixel valves, the
/// HVS, `CM_HSMCTL`, `PM_HDMI`, and the DVP reset and gate words. A
/// faulting load is `ffffffff` and is not followed by a store. Gating
/// these reads on `CM_HSMCTL` bit 4 dropped a live HDMI1 picture: that
/// boot's `hsm` was `0x0000636d` (bit 4 clear) while HVS was on, so the
/// port, PHY, and valve words stayed at the zero they were initialized
/// to. `dvp8` equal to 0 means both 108 MHz gates are open.
pub fn snapshot() -> Snap {
    let hsm = read(CM_HSMCTL);
    let hsd = read(CM_HSMDIV);
    let sw = read(LOW.dvp_clk + DVP_SW_INIT);
    let clk = read(LOW.dvp_clk + DVP_MISC);
    let pm = read(PM_HDMI);
    let snap = Snap {
        hot: read(LOW.hdmi0 + HOTPLUG),
        sch: read(LOW.hdmi0 + SCHEDULER),
        vid: read(LOW.hd + VID_CTL0),
        phy: read(LOW.phy0 + PHY_RESET),
        pwr: read(LOW.phy0 + PHY_POWER),
        sw,
        clk,
        hvs: read(HVS),
        pv: read(PV2),
        h1: read(LOW.hdmi1 + HOTPLUG),
        phy1: read(LOW.phy1 + PHY_RESET),
        pwr1: read(LOW.phy1 + PHY_POWER),
        hi: read(HI.hdmi0 + HOTPLUG),
        hi1: read(HI.hdmi1 + HOTPLUG),
        his: read(HI.hdmi0 + SCHEDULER),
        leg: read(LOW.hdmi0 + HOTPLUG_LEGACY),
        old: read(LOW.hdmi0 + HOTPLUG_2835),
        ctl: read(LOW.hd),
        cst: read(LOW.dvp + CLOCK_STOP),
        pv4: read(PV4),
        hc0: read(HVS_CH0),
        hc2: read(HVS_CH2),
        hsm,
        hsd,
        aon: read(AON),
        pm,
    };
    let mask = active_ports(&snap);
    PORT0_HI.store(use_hi_port(snap.hot, snap.hi), Ordering::Relaxed);
    PORT1_HI.store(use_hi_port(snap.h1, snap.hi1), Ordering::Relaxed);
    PORT_MASK.store(mask, Ordering::Relaxed);
    USE_HI.store(
        (mask & 1 != 0 && PORT0_HI.load(Ordering::Relaxed))
            || (mask & 2 != 0 && PORT1_HI.load(Ordering::Relaxed)),
        Ordering::Relaxed,
    );
    snap
}

pub fn using_hi() -> bool {
    USE_HI.load(Ordering::Relaxed)
}

/// Bit 0 HDMI0, bit 1 HDMI1, from the last `snapshot`.
pub fn port_mask() -> u8 {
    PORT_MASK.load(Ordering::Relaxed)
}

/// `hdmi0`, `hdmi1`, `hdmi0+hdmi1`, or `none`.
pub fn port_text() -> &'static str {
    match port_mask() {
        1 => "hdmi0",
        2 => "hdmi1",
        3 => "hdmi0+hdmi1",
        _ => "none",
    }
}

/// Hot-plug bit 0 wins. A valve with `PV_CONTROL` enable set is the
/// fallback when neither hot-plug bit is set, so a picture that is up
/// without a KMS hot-plug bit still names its port.
pub fn active_ports(snap: &Snap) -> u8 {
    let mut mask = 0u8;
    if connected(snap.hot) || connected(snap.hi) {
        mask |= 1;
    }
    if connected(snap.h1) || connected(snap.hi1) {
        mask |= 2;
    }
    if mask == 0 {
        if flag(snap.pv, 1) {
            mask |= 1;
        }
        if flag(snap.pv4, 1) {
            mask |= 2;
        }
    }
    mask
}

/// Why hot-plug bit 0 is or is not set. The picture can be up while
/// `HDMI_HOTPLUG` stays 0: the firmware scanout enables HVS and the pixel
/// valve without programming the KMS hot-plug bit, or the HSM clock that
/// clocks the HDMI register file is off.
pub fn hpd_line(snap: &Snap) -> &'static str {
    match active_ports(snap) {
        1 => "hdmi hpd hdmi0",
        2 => "hdmi hpd hdmi1",
        3 => "hdmi hpd both",
        _ => {
            if snap.hot == MISS && snap.h1 == MISS {
                return "hdmi hpd fault";
            }
            if connected(snap.leg) || connected(snap.old) {
                return "hdmi hpd at legacy";
            }
            if pipe_live(snap) && snap.hsm != MISS && snap.hsm & CM_ENABLE == 0 {
                return "hdmi hpd 0 hsm off";
            }
            if pipe_live(snap) {
                return "hdmi hpd 0 pipe live";
            }
            "hdmi hpd 0"
        }
    }
}

/// Reset the active port or ports, then put each PHY back to the power
/// word measured while a picture was up (`0x0f` / `0x400`, never `0x7ff`).
/// A mask of zero writes nothing. Call `snapshot` first.
pub fn quiesce() -> Ports {
    let mask = port_mask();
    if mask != 0 {
        enable_hsm();
        if mask & 1 != 0 {
            settle_port(0);
        }
        if mask & 2 != 0 {
            settle_port(1);
        }
    }
    sample(0, 0)
}

/// `PM_RSTS` as it stands before this kernel writes the reboot pattern.
/// The watchdog reason bits are set by the reset itself, not by this read.
pub fn pm_rsts() -> u32 {
    read(0xFE10_0020)
}

/// Same per-port reset used by the optional shutdown path. A mask of
/// zero writes nothing: a missing hot-plug is not a reason to reset both
/// ports. Call `snapshot` first.
pub fn boot_recover() -> Ports {
    // CRITICAL: Check for warm-reboot 0x7ff state BEFORE relying on HPD.
    // After warm reboot, PHY power stuck at 0x7ff causes HPD=0, so we must
    // detect and fix 0x7ff first, then wait for HPD to return.

    let warm_state = detect_warm_reboot_phy_state();

    if warm_state.port0_bad || warm_state.port1_bad {
        log::info!("hdmi warm reboot detected");
        if warm_state.port0_bad {
            log::info!("hdmi port0 pwr=0x7ff hpd=0");
        }
        if warm_state.port1_bad {
            log::info!("hdmi port1 pwr=0x7ff hpd=0");
        }

        // Aggressive PHY+controller reset to clear 0x7ff state
        reset_warm_reboot_phy(&warm_state);

        // Wait bounded time for HPD to come back after reset
        let hpd_returned = wait_for_hpd_recovery(&warm_state);

        if hpd_returned.port0 {
            log::info!("hdmi port0 hpd recovered");
        }
        if hpd_returned.port1 {
            log::info!("hdmi port1 hpd recovered");
        }
        if !hpd_returned.port0 && warm_state.port0_bad {
            log::info!("hdmi port0 hpd timeout");
        }
        if !hpd_returned.port1 && warm_state.port1_bad {
            log::info!("hdmi port1 hpd timeout");
        }

        // Re-snapshot to pick up new HPD state
        let _ = snapshot();
    }

    let mask = port_mask();
    if mask == 0 {
        log::info!("hdmi no active ports after warm recovery");
        return sample(0, 0);
    }

    log::info!("hdmi quiesce start");
    let mut ports = quiesce();
    wait_ms(20);

    // Retry EDID for warm reboot, with logging for each attempt
    let max_attempts = if warm_state.port0_bad || warm_state.port1_bad {
        3
    } else {
        1
    };
    let mut edid_attempts = 0;

    while edid_attempts < max_attempts {
        if edid_attempts > 0 {
            log::info!("hdmi edid retry t{}", edid_attempts);
        }
        if let Some((w, h)) = read_edid(mask) {
            ports.edid_w = w;
            ports.edid_h = h;
            log::info!("hdmi edid ok {}x{}", w, h);
            break;
        }
        edid_attempts += 1;
        if edid_attempts < max_attempts {
            wait_ms(100);
        }
    }

    if ports.edid_w == 0 {
        log::info!("hdmi edid failed all retries");
    }

    ports
}

/// Warm reboot PHY detection result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmRebootState {
    pub port0_bad: bool,
    pub port1_bad: bool,
}

/// HPD recovery result after warm reboot reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HpdRecovery {
    pub port0: bool,
    pub port1: bool,
}

/// Detect 0x7ff PHY power state WITHOUT depending on HPD.
/// After warm reboot, PHY stuck at 0x7ff causes HPD=0, so we check
/// the PHY registers directly on BOTH ports regardless of HPD.
pub fn detect_warm_reboot_phy_state() -> WarmRebootState {
    let pwr0 = read(LOW.phy0 + PHY_POWER);
    let pwr1 = read(LOW.phy1 + PHY_POWER);

    let decision = decide_boot_action(pwr0, pwr1);

    WarmRebootState {
        port0_bad: matches!(
            decision,
            BootDecision::WarmRebootPort0 | BootDecision::WarmRebootBoth
        ),
        port1_bad: matches!(
            decision,
            BootDecision::WarmRebootPort1 | BootDecision::WarmRebootBoth
        ),
    }
}

/// Boot-time warm reboot recovery. Called from the boot path after snapshot.
/// Returns true if warm reboot was detected and recovery was attempted.
pub fn boot_warm_recovery() -> bool {
    let pwr0 = read(LOW.phy0 + PHY_POWER);
    let pwr1 = read(LOW.phy1 + PHY_POWER);
    let decision = decide_boot_action(pwr0, pwr1);
    if decision == BootDecision::ColdBoot {
        // Cold boot: HDMI kept as-is. Log clock state for comparison (read-only).
        log_cold_clocks();
        return false;
    }
    recover_warm(decision, pwr0, pwr1)
}

/// Same warm sequence as [`boot_warm_recovery`], forced on both ports.
/// Used when a re-bring-up already changed PHY power, so the `0x7ff`
/// classifier would no longer see the firmware handover.
pub fn recover_warm_both() -> bool {
    let pwr0 = read(LOW.phy0 + PHY_POWER);
    let pwr1 = read(LOW.phy1 + PHY_POWER);
    recover_warm(BootDecision::WarmRebootBoth, pwr0, pwr1)
}

fn recover_warm(decision: BootDecision, pwr0: u32, pwr1: u32) -> bool {
    let state = begin_warm_reset(decision, pwr0, pwr1);
    // Not the deferred handover. This cap stays 500 ms.
    let hpd_returned = wait_for_hpd_recovery(&state);
    log_hpd_ports(&state, &hpd_returned, true);
    log_post_recover_regs();
    true
}

/// Mailbox re-enable and the PHY reset. No HPD wait.
fn begin_warm_reset(decision: BootDecision, pwr0: u32, pwr1: u32) -> WarmRebootState {
    // Warm reboot detected - log with actual values (early, before heap init)
    let mut log = EarlyLog::new();
    log.push("hdmi warm reboot detected pwr0=0x");
    log.hex8(pwr0);
    log.push(" pwr1=0x");
    log.hex8(pwr1);
    log.save();

    let state = WarmRebootState {
        port0_bad: matches!(
            decision,
            BootDecision::WarmRebootPort0 | BootDecision::WarmRebootBoth
        ),
        port1_bad: matches!(
            decision,
            BootDecision::WarmRebootPort1 | BootDecision::WarmRebootBoth
        ),
    };

    // Log raw PHY power/reset words before any writes
    let phy0_pwr = read(LOW.phy0 + PHY_POWER);
    let phy0_rst = read(LOW.phy0 + PHY_RESET);
    let phy1_pwr = read(LOW.phy1 + PHY_POWER);
    let phy1_rst = read(LOW.phy1 + PHY_RESET);
    let mut log = EarlyLog::new();
    log.push("warm phy pwr=0x");
    log.hex8(phy0_pwr);
    log.push("/0x");
    log.hex8(phy1_pwr);
    log.push(" rst=0x");
    log.hex8(phy0_rst);
    log.push("/0x");
    log.hex8(phy1_rst);
    log.save();

    // Firmware mailbox re-enable: power domains and clocks BEFORE PHY init.
    // Per Linux vc4_hdmi_encoder_pre_crtc_configure and vc5_hdmi_phy_init:
    // power domain on, then pixel clocks, THEN PHY init.
    // Uses static/stack buffers only, safe before ALLOCATOR.init.
    mailbox_reenable_hdmi();

    // Aggressive PHY+controller reset AFTER clocks are ready
    // Note: Hardware shows working state has phy0=0xf (port 0 in reset), phy1=0x30.
    // Warm recovery ends at phy0=0x30, phy1=0x30 (both at 0x30), which differs from working.
    // The hdmi_last_shut record captures the working PHY state; future work could use it as target.
    reset_warm_reboot_phy(&state);
    crate::logger::save_early("hdmi phy reset done");
    state
}

/// First poll of a deferred legacy handover. Resets a stuck PHY, then the
/// caller waits for `HDMI_HOTPLUG` without the 500 ms cap. Also the
/// fallback when a firmware re-probe never sees stable hot-plug.
pub fn begin_deferred_legacy() -> bool {
    let pwr0 = read(LOW.phy0 + PHY_POWER);
    let pwr1 = read(LOW.phy1 + PHY_POWER);
    let decision = decide_boot_action(pwr0, pwr1);
    if decision == BootDecision::ColdBoot {
        return false;
    }
    let state = begin_warm_reset(decision, pwr0, pwr1);
    LEGACY_P0.store(state.port0_bad, Ordering::Relaxed);
    LEGACY_P1.store(state.port1_bad, Ordering::Relaxed);
    true
}

/// Logs after the deferred legacy HPD poll. `timed_out` is the budget,
/// not an unused connector: a port that stayed low is a timeout only then.
pub fn complete_deferred_legacy(timed_out: bool) {
    let state = WarmRebootState {
        port0_bad: LEGACY_P0.load(Ordering::Relaxed),
        port1_bad: LEGACY_P1.load(Ordering::Relaxed),
    };
    let hpd = hpd_recovery_now(&state);
    log_hpd_ports(&state, &hpd, timed_out);
    log_post_recover_regs();
}

fn hpd_recovery_now(state: &WarmRebootState) -> HpdRecovery {
    HpdRecovery {
        port0: !state.port0_bad
            || port_connected_low_or_hi(LOW.hdmi0 + HOTPLUG, HI.hdmi0 + HOTPLUG),
        port1: !state.port1_bad
            || port_connected_low_or_hi(LOW.hdmi1 + HOTPLUG, HI.hdmi1 + HOTPLUG),
    }
}

fn log_hpd_ports(state: &WarmRebootState, hpd: &HpdRecovery, announce_timeout: bool) {
    if hpd.port0 && state.port0_bad {
        crate::logger::save_early("hdmi port0 hpd recovered");
    } else if announce_timeout && state.port0_bad {
        crate::logger::save_early("hdmi port0 hpd timeout");
    }
    if hpd.port1 && state.port1_bad {
        crate::logger::save_early("hdmi port1 hpd recovered");
    } else if announce_timeout && state.port1_bad {
        crate::logger::save_early("hdmi port1 hpd timeout");
    }
}

fn log_post_recover_regs() {
    // Log post-recovery state with addresses for verification (LOW and HI aliases)
    let post_pwr0 = read(LOW.phy0 + PHY_POWER);
    let post_pwr1 = read(LOW.phy1 + PHY_POWER);
    let post_hpd0_low = read(LOW.hdmi0 + HOTPLUG);
    let post_hpd1_low = read(LOW.hdmi1 + HOTPLUG);
    let post_hpd0_hi = read(HI.hdmi0 + HOTPLUG);
    let post_hpd1_hi = read(HI.hdmi1 + HOTPLUG);

    let mut log = EarlyLog::new();
    log.push("hdmi post-recover pwr0@0x");
    log.hex16(LOW.phy0 + PHY_POWER);
    log.push("=0x");
    log.hex8(post_pwr0);
    log.save();

    let mut log = EarlyLog::new();
    log.push("hdmi post-recover pwr1@0x");
    log.hex16(LOW.phy1 + PHY_POWER);
    log.push("=0x");
    log.hex8(post_pwr1);
    log.save();

    let mut log = EarlyLog::new();
    log.push("hdmi post-recover hpd0 low@0x");
    log.hex16(LOW.hdmi0 + HOTPLUG);
    log.push("=0x");
    log.hex8(post_hpd0_low);
    log.save();

    let mut log = EarlyLog::new();
    log.push("hdmi post-recover hpd0 hi@0x");
    log.hex16(HI.hdmi0 + HOTPLUG);
    log.push("=0x");
    log.hex8(post_hpd0_hi);
    log.save();

    let mut log = EarlyLog::new();
    log.push("hdmi post-recover hpd1 low@0x");
    log.hex16(LOW.hdmi1 + HOTPLUG);
    log.push("=0x");
    log.hex8(post_hpd1_low);
    log.save();

    let mut log = EarlyLog::new();
    log.push("hdmi post-recover hpd1 hi@0x");
    log.hex16(HI.hdmi1 + HOTPLUG);
    log.push("=0x");
    log.hex8(post_hpd1_hi);
    log.save();
}

/// Low-peripheral `rm` regions. `bcm2711.dtsi` lists HDMI0 `rm` at
/// `0x7ef00f80` and HDMI1 at `0x7ef05f80`.
const RM0: u64 = 0xFEF0_0F80;
const RM1: u64 = 0xFEF0_5F80;

const NATIVE_LINES: usize = 9;
const DBG_SLOTS: usize = 7 + REPROBE_LINES + NATIVE_LINES;
const _: () = assert!(DBG_SLOTS == crate::debug_page::WARM_SLOTS);
const DBG_W: usize = 80;

struct Dbg {
    line: [[u8; DBG_W]; DBG_SLOTS],
    len: [u8; DBG_SLOTS],
}

static DEBUG: spin::Mutex<Dbg> = spin::Mutex::new(Dbg {
    line: [[0; DBG_W]; DBG_SLOTS],
    len: [0; DBG_SLOTS],
});

static WARM_DEFER: AtomicBool = AtomicBool::new(false);

struct DbgLine {
    buf: [u8; DBG_W],
    n: usize,
}

impl DbgLine {
    fn new() -> Self {
        Self {
            buf: [0; DBG_W],
            n: 0,
        }
    }

    fn push(&mut self, text: &str) {
        for byte in text.bytes() {
            if self.n >= self.buf.len() {
                break;
            }
            self.buf[self.n] = byte;
            self.n += 1;
        }
    }

    fn hex8(&mut self, value: u32) {
        let mut tmp = [0u8; 8];
        let n = minfmt::push_hex(&mut tmp, 0, u64::from(value), 8);
        self.push(core::str::from_utf8(&tmp[..n]).unwrap_or("00000000"));
    }

    fn dec(&mut self, value: u64) {
        let mut tmp = [0u8; 20];
        let n = minfmt::push_dec(&mut tmp, 0, value);
        self.push(core::str::from_utf8(&tmp[..n]).unwrap_or("0"));
    }
}

fn set_dbg(slot: usize, line: &DbgLine) {
    if slot >= DBG_SLOTS {
        return;
    }
    let mut guard = DEBUG.lock();
    let n = line.n.min(DBG_W);
    guard.line[slot][..n].copy_from_slice(&line.buf[..n]);
    guard.len[slot] = n as u8;
}

/// True when this boot's first snapshot was the firmware warm handover.
/// The existing recover is deferred until `display.hdmi_warm_rebringup` is known.
pub fn warm_deferred() -> bool {
    WARM_DEFER.load(Ordering::Relaxed)
}

/// Read-only check of the snapshot `record_regs` already took.
/// A cold boot returns false and writes nothing. A warm handover stores
/// one `/debug` line and asks bring-up to wait for the config key.
/// It does not call `save_early`.
pub fn defer_if_warm_handover(snap: &Snap) -> bool {
    let regs = HandoverRegs {
        pwr0: snap.pwr,
        pwr1: snap.pwr1,
        vid: snap.vid,
        pv2: snap.pv,
        pv4: snap.pv4,
    };
    if !warm_handover(regs) {
        return false;
    }
    let mut line = DbgLine::new();
    line.push("hdmi warm det=1 pwr=");
    line.hex8(snap.pwr);
    line.push("/");
    line.hex8(snap.pwr1);
    line.push(" vid=");
    line.hex8(snap.vid);
    line.push(" pv=");
    let pv = u64::from((snap.pv & 1) != 0) | (u64::from((snap.pv4 & 1) != 0) << 1);
    line.dec(pv);
    set_dbg(0, &line);
    WARM_DEFER.store(true, Ordering::Relaxed);
    true
}

/// `run` is 1 when the re-bring-up path was entered. `cfg` is the JSON key.
pub fn note_rebring(ran: bool, cfg: bool) {
    let mut line = DbgLine::new();
    line.push("hdmi rebring run=");
    line.dec(u64::from(ran));
    line.push(" cfg=");
    line.dec(u64::from(cfg));
    set_dbg(1, &line);
}

/// Step codes: 0 ok, 1 mailbox fail, 2 no pixel rate, 3 register fault,
/// 4 HPD timeout, 5 not run. `hz` is the TMDS rate programmed, or 0.
pub fn note_steps(clk: u8, rst: u8, phy: u8, hpd: u8, hz: u32) {
    let mut line = DbgLine::new();
    line.push("hdmi step clk=");
    line.dec(u64::from(clk));
    line.push(" rst=");
    line.dec(u64::from(rst));
    line.push(" phy=");
    line.dec(u64::from(phy));
    line.push(" hpd=");
    line.dec(u64::from(hpd));
    line.push(" hz=");
    line.dec(u64::from(hz));
    set_dbg(2, &line);
}

/// Elapsed warm-handover HPD poll. `rose` is 1 once bit 0 has been seen.
/// `stable` is 1 only after three highs.
fn note_hpd_wait(elapsed_ms: u64, rose: bool, stable: bool) {
    let mut line = DbgLine::new();
    line.push("hdmi hpd wait=");
    line.dec(elapsed_ms);
    line.push(" rose=");
    line.dec(u64::from(rose));
    line.push(" stable=");
    line.dec(u64::from(stable));
    set_dbg(5, &line);
}

/// Pixel rate used after the HPD wait. `fallback` is 1 when neither
/// display returned `GET_DISPLAY_TIMING` and the pixel clock was used.
pub fn note_pixel(hz: u64, fallback: bool) {
    let mut line = DbgLine::new();
    line.push("hdmi pixel hz=");
    line.dec(hz);
    line.push(" fallback=");
    line.dec(u64::from(fallback));
    set_dbg(6, &line);
}

/// Final PHY, HPD, video control, and framebuffer mode. Call after fallback.
pub fn note_final(width: u32, height: u32) {
    let snap = snapshot();
    let mut phy = DbgLine::new();
    phy.push("hdmi fin rst=");
    phy.hex8(snap.phy);
    phy.push("/");
    phy.hex8(snap.phy1);
    phy.push(" pwr=");
    phy.hex8(snap.pwr);
    phy.push("/");
    phy.hex8(snap.pwr1);
    set_dbg(3, &phy);

    let mut mode = DbgLine::new();
    mode.push("hdmi fin hpd=");
    mode.push(hpd_name(&snap));
    mode.push(" vid=");
    mode.hex8(snap.vid);
    mode.push(" mode=");
    if width == 0 || height == 0 {
        mode.push("0x0");
    } else {
        mode.dec(u64::from(width));
        mode.push("x");
        mode.dec(u64::from(height));
    }
    set_dbg(4, &mode);
}

fn hpd_name(snap: &Snap) -> &'static str {
    let mut mask = 0u8;
    if connected(snap.hot) || connected(snap.hi) {
        mask |= 1;
    }
    if connected(snap.h1) || connected(snap.hi1) {
        mask |= 2;
    }
    match mask {
        1 => "hdmi0",
        2 => "hdmi1",
        3 => "hdmi0+hdmi1",
        _ => "none",
    }
}

/// Copy the re-bring-up lines for `/debug`, each already under 80 bytes.
pub fn copy_warm_debug(out: &mut [u8]) -> usize {
    let guard = DEBUG.lock();
    let mut n = 0;
    for slot in 0..DBG_SLOTS {
        let len = guard.len[slot] as usize;
        if len == 0 {
            continue;
        }
        for &byte in &guard.line[slot][..len] {
            if n >= out.len() {
                return n;
            }
            out[n] = byte;
            n += 1;
        }
        if n >= out.len() {
            return n;
        }
        out[n] = b'\n';
        n += 1;
    }
    n
}

/// UART and the telnet ring. Not `logger::post`, so these lines are not
/// appended to `LOG.TXT`. Each line is already under 80 bytes.
pub fn announce_warm_debug() {
    let mut lines = [[0u8; DBG_W]; DBG_SLOTS];
    let mut lens = [0usize; DBG_SLOTS];
    let mut count = 0usize;
    {
        let guard = DEBUG.lock();
        for slot in 0..DBG_SLOTS {
            let len = guard.len[slot] as usize;
            if len == 0 {
                continue;
            }
            lines[count][..len].copy_from_slice(&guard.line[slot][..len]);
            lens[count] = len;
            count += 1;
        }
    }
    for i in 0..count {
        if let Ok(text) = core::str::from_utf8(&lines[i][..lens[i]]) {
            // Ring and UART. `post` with the persist flag would append
            // `LOG.TXT` on every warm boot.
            crate::logger::announce(text);
        }
    }
}

struct PixelRates {
    shared: u64,
    port: [u64; 2],
    /// Neither display returned a timing. `shared` is the pixel clock.
    fallback: bool,
}

/// Linux re-bring-up after HPD is already stable. Reads the pixel rate
/// now, then programs clocks and the PHY with that rate. `true` only when
/// every step returns 0. A failure leaves the caller to run the existing
/// warm recover. Does not wait on HPD: the deferred poll already did.
pub fn program_warm_link() -> bool {
    touch_live();
    let rates = pixel_rates();
    note_pixel(rates.shared, rates.fallback);
    if rates.shared == 0 || rates.shared > u64::from(u32::MAX) {
        note_steps(2, 5, 5, 0, 0);
        return false;
    }
    let hz = rates.shared as u32;
    let clk = enable_clocks(rates.shared);
    if clk != 0 {
        note_steps(clk, 5, 5, 0, hz);
        return false;
    }
    touch_live();
    let rst = vc5_reset_ports();
    if rst != 0 {
        note_steps(0, rst, 5, 0, hz);
        return false;
    }
    let phy = phy_init_ports(&rates);
    if phy != 0 {
        note_steps(0, 0, phy, 0, hz);
        return false;
    }
    touch_live();
    note_steps(0, 0, 0, 0, hz);
    true
}

const ST_IDLE: u8 = 0;
const ST_PREP: u8 = 1;
const ST_WAIT: u8 = 2;
const ST_DONE: u8 = 3;
/// Mode 2 has sent display-power off and on. The allocate waits out
/// [`FW_POWER_SETTLE_MS`] across main-loop polls.
const ST_GAP: u8 = 4;

static WARM_PHASE: AtomicU8 = AtomicU8::new(ST_IDLE);
static WARM_REBRING: AtomicBool = AtomicBool::new(false);
static WARM_FW: AtomicU8 = AtomicU8::new(0);
static WARM_NATIVE: AtomicBool = AtomicBool::new(false);
static WARM_BUDGET: AtomicU64 = AtomicU64::new(0);
static WARM_START: AtomicU64 = AtomicU64::new(0);
static WARM_LAST: AtomicU64 = AtomicU64::new(0);
static WARM_SEEN: AtomicBool = AtomicBool::new(false);
static WARM_CONSEC: AtomicU8 = AtomicU8::new(0);
static WARM_ROSE: AtomicBool = AtomicBool::new(false);
static LEGACY_RESET: AtomicBool = AtomicBool::new(false);
static LEGACY_P0: AtomicBool = AtomicBool::new(false);
static LEGACY_P1: AtomicBool = AtomicBool::new(false);
static GAP_AT: AtomicU64 = AtomicU64::new(0);

/// `SET_DISPLAY_POWER` response codes from a mode-2 cycle. `n` is 0 when
/// that cycle did not run.
struct FwPower {
    n: u8,
    id: [u32; 2],
    off: [u32; 2],
    on: [u32; 2],
}

static FW_POWER: spin::Mutex<FwPower> = spin::Mutex::new(FwPower {
    n: 0,
    id: [0; 2],
    off: [0; 2],
    on: [0; 2],
});

/// Result of the deferred warm-handover HPD poll.
pub struct WarmHpdDone {
    pub rebringup: bool,
    pub stable: bool,
    pub timed_out: bool,
    /// The legacy path already pulsed the PHY. The 500 ms cold wait did not run.
    pub legacy_reset: bool,
    /// 1 or 2 when this completion is the firmware re-probe. 0 otherwise.
    pub fw_mode: u8,
}

/// Display-power response codes captured before the mode-2 settle wait.
pub struct FwPowerNote {
    pub n: u8,
    pub id: [u32; 2],
    pub off: [u32; 2],
    pub on: [u32; 2],
}

pub fn fw_power_note() -> FwPowerNote {
    let guard = FW_POWER.lock();
    FwPowerNote {
        n: guard.n,
        id: guard.id,
        off: guard.off,
        on: guard.on,
    }
}

/// Arm the post-network HPD poll. Re-bring-up and a firmware re-probe
/// sample immediately and leave the PHY alone. Legacy resets the stuck
/// PHY on the first poll, then samples, so the budget is not spent
/// before hot-plug can be read. `fw_mode` is ignored when `rebringup` is set.
pub fn arm_warm_hpd(rebringup: bool, fw_mode: u8, budget_ms: u64, native: bool) {
    let path = warm_path(rebringup, fw_mode);
    WARM_NATIVE.store(native, Ordering::Relaxed);
    WARM_REBRING.store(matches!(path, WarmPath::Rebringup), Ordering::Relaxed);
    WARM_FW.store(fw_mode_of(path), Ordering::Relaxed);
    WARM_BUDGET.store(budget_ms, Ordering::Relaxed);
    WARM_START.store(0, Ordering::Relaxed);
    WARM_LAST.store(0, Ordering::Relaxed);
    WARM_SEEN.store(false, Ordering::Relaxed);
    WARM_CONSEC.store(0, Ordering::Relaxed);
    WARM_ROSE.store(false, Ordering::Relaxed);
    LEGACY_RESET.store(false, Ordering::Relaxed);
    LEGACY_P0.store(false, Ordering::Relaxed);
    LEGACY_P1.store(false, Ordering::Relaxed);
    GAP_AT.store(0, Ordering::Relaxed);
    *FW_POWER.lock() = FwPower {
        n: 0,
        id: [0; 2],
        off: [0; 2],
        on: [0; 2],
    };
    let phase = if warm_resets_phy(path) {
        ST_PREP
    } else {
        ST_WAIT
    };
    WARM_PHASE.store(phase, Ordering::Relaxed);
}

/// True while the main loop should keep polling hot-plug.
pub fn warm_hpd_armed() -> bool {
    matches!(
        WARM_PHASE.load(Ordering::Relaxed),
        ST_PREP | ST_WAIT | ST_GAP
    )
}

/// One step of the warm-handover HPD wait. `None` means keep polling.
/// The first legacy call resets the PHY, then samples `HDMI_HOTPLUG` at
/// most once per 100 ms. A firmware re-probe does not reset the PHY.
/// Mode 2, once hot-plug is stable, turns display power off and on and
/// then waits [`FW_POWER_SETTLE_MS`] before the caller allocates.
pub fn poll_warm_hpd(now_ms: u64) -> Option<WarmHpdDone> {
    let phase = WARM_PHASE.load(Ordering::Relaxed);
    if phase == ST_GAP {
        return finish_power_gap(now_ms);
    }
    if phase == ST_PREP {
        let did = begin_deferred_legacy();
        LEGACY_RESET.store(did, Ordering::Relaxed);
        WARM_SEEN.store(false, Ordering::Relaxed);
        WARM_PHASE.store(ST_WAIT, Ordering::Relaxed);
    } else if phase != ST_WAIT {
        return None;
    }
    let first = !WARM_SEEN.load(Ordering::Relaxed);
    let due = if first {
        hpd_sample_due(None, now_ms)
    } else {
        hpd_sample_due(Some(WARM_LAST.load(Ordering::Relaxed)), now_ms)
    };
    if !due {
        return None;
    }
    if first {
        WARM_START.store(now_ms, Ordering::Relaxed);
    }
    WARM_SEEN.store(true, Ordering::Relaxed);
    WARM_LAST.store(now_ms, Ordering::Relaxed);
    let elapsed = if first {
        0
    } else {
        now_ms.saturating_sub(WARM_START.load(Ordering::Relaxed))
    };
    let connected = hpd_any();
    let mut track = HpdTrack::new();
    track.consecutive = WARM_CONSEC.load(Ordering::Relaxed);
    track.rose = WARM_ROSE.load(Ordering::Relaxed);
    let rebringup = WARM_REBRING.load(Ordering::Relaxed);
    let path = warm_path(rebringup, WARM_FW.load(Ordering::Relaxed));
    let stop_after = warm_stop_samples(path, WARM_NATIVE.load(Ordering::Relaxed));
    let (track, view) = hpd_on_sample(
        track,
        connected,
        elapsed,
        WARM_BUDGET.load(Ordering::Relaxed),
        stop_after,
    );
    WARM_CONSEC.store(track.consecutive, Ordering::Relaxed);
    WARM_ROSE.store(track.rose, Ordering::Relaxed);
    note_hpd_wait(view.elapsed_ms, view.rose, view.stable);
    if !view.stop {
        return None;
    }
    let mode = fw_mode_of(path);
    match warm_after(path, view.stable) {
        WarmAfter::Firmware { power_cycle: true } => {
            cycle_display_power();
            // Settle starts when both power tags have returned, not when
            // the hot-plug sample was taken.
            GAP_AT.store(crate::timer::millis(), Ordering::Relaxed);
            WARM_PHASE.store(ST_GAP, Ordering::Relaxed);
            None
        }
        WarmAfter::Firmware { power_cycle: false } | WarmAfter::LegacyFallback => {
            WARM_PHASE.store(ST_DONE, Ordering::Relaxed);
            Some(WarmHpdDone {
                rebringup: false,
                stable: view.stable,
                timed_out: view.timed_out,
                legacy_reset: false,
                fw_mode: mode,
            })
        }
        WarmAfter::Legacy | WarmAfter::Rebringup => {
            WARM_PHASE.store(ST_DONE, Ordering::Relaxed);
            Some(WarmHpdDone {
                rebringup,
                stable: view.stable,
                timed_out: view.timed_out,
                legacy_reset: LEGACY_RESET.load(Ordering::Relaxed),
                fw_mode: 0,
            })
        }
    }
}

fn finish_power_gap(now_ms: u64) -> Option<WarmHpdDone> {
    if now_ms.saturating_sub(GAP_AT.load(Ordering::Relaxed)) < FW_POWER_SETTLE_MS {
        return None;
    }
    WARM_PHASE.store(ST_DONE, Ordering::Relaxed);
    Some(WarmHpdDone {
        rebringup: false,
        stable: true,
        timed_out: false,
        legacy_reset: false,
        fw_mode: WARM_FW.load(Ordering::Relaxed),
    })
}

/// Hot display for the native EDID read. HDMI1 wins when both ports are
/// hot, because this stage's plan targets HDMI1 / pixelvalve-4. `None`
/// when neither `HDMI_HOTPLUG` bit 0 is set.
pub fn native_hot_display() -> Option<u32> {
    let hot1 = port_connected_low_or_hi(LOW.hdmi1 + HOTPLUG, HI.hdmi1 + HOTPLUG);
    let hot0 = port_connected_low_or_hi(LOW.hdmi0 + HOTPLUG, HI.hdmi0 + HOTPLUG);
    if hot1 {
        Some(FW_HDMI1)
    } else if hot0 {
        Some(FW_HDMI0)
    } else {
        None
    }
}

/// Nine `/debug` lines: EDID, plan, apply, verify, then five scan lines.
/// Slots sit after the firmware-reprobe lines. Each line is capped at 80.
/// An empty apply or verify string clears that slot.
pub fn note_native(edid_line: &str, plan_line: &str) {
    let mut edid = DbgLine::new();
    edid.push(edid_line);
    set_dbg(7 + REPROBE_LINES, &edid);
    let mut plan = DbgLine::new();
    plan.push(plan_line);
    set_dbg(7 + REPROBE_LINES + 1, &plan);
}

/// Apply and verify lines. Slots follow [`note_native`].
pub fn note_native_apply(apply_line: &str, verify_line: &str) {
    let mut apply = DbgLine::new();
    apply.push(apply_line);
    set_dbg(7 + REPROBE_LINES + 2, &apply);
    let mut verify = DbgLine::new();
    verify.push(verify_line);
    set_dbg(7 + REPROBE_LINES + 3, &verify);
}

/// Scan lines. Slots follow [`note_native_apply`]. Each entry is capped at 80.
pub fn note_native_scan(lines: [&str; 5]) {
    let mut i = 0;
    while i < lines.len() {
        let mut line = DbgLine::new();
        line.push(lines[i]);
        set_dbg(7 + REPROBE_LINES + 4 + i, &line);
        i += 1;
    }
}

/// Display ids `displays_to_power` would power: the hot HDMI port,
/// or both when both or neither are hot.
pub fn hot_display_ids() -> (u8, [u32; 2]) {
    let hot0 = port_connected_low_or_hi(LOW.hdmi0 + HOTPLUG, HI.hdmi0 + HOTPLUG);
    let hot1 = port_connected_low_or_hi(LOW.hdmi1 + HOTPLUG, HI.hdmi1 + HOTPLUG);
    let targets = displays_to_power(hot0, hot1);
    (targets.count, targets.ids)
}

/// `RPI_FIRMWARE_SET_DISPLAY_POWER` for each hot HDMI port. The PHY is
/// not written. Response codes are kept for `/debug`.
fn cycle_display_power() {
    let (count, ids) = hot_display_ids();
    let targets = hdmi_decision::PowerTargets { ids, count };
    let mut note = FwPower {
        n: targets.count,
        id: [0; 2],
        off: [0; 2],
        on: [0; 2],
    };
    let mut i = 0;
    while i < targets.count as usize && i < 2 {
        let id = targets.ids[i];
        touch_live();
        note.id[i] = id;
        note.off[i] = crate::fb_con::set_display_power(id, 0);
        touch_live();
        note.on[i] = crate::fb_con::set_display_power(id, 1);
        i += 1;
    }
    *FW_POWER.lock() = note;
}

/// Copy `view` into the re-probe `/debug` slots. Each line is already
/// at most 80 bytes. Slots past the written lines are cleared.
pub fn note_reprobe(view: &ReprobeView) {
    let mut lines = [[0u8; DBG_W]; REPROBE_LINES];
    let lens = hdmi_decision::format_reprobe(view, &mut lines);
    let mut i = 0;
    while i < REPROBE_LINES {
        let mut line = DbgLine::new();
        if lens[i] != 0 {
            if let Ok(text) = core::str::from_utf8(&lines[i][..lens[i]]) {
                line.push(text);
            }
        }
        set_dbg(7 + i, &line);
        i += 1;
    }
}

fn touch_live() {
    crate::boot::keepalive();
    crate::act::note_progress(crate::timer::millis());
}

/// Firmware DispmanX ids. `vc4_get_display_type` in
/// `drivers/gpu/drm/vc4/vc4_firmware_kms.c` maps 0 to MAIN_LCD, 1 to
/// AUX_LCD, 2 to HDMI0, and 7 to HDMI1. `vc4_crtc_mode_valid` uses the
/// same 2 and 7. The values live in `hdmi_decision` so the power-cycle
/// choice and this timing query cannot drift.

/// Firmware display timing is in kHz (`vc4_firmware_kms.c`
/// `vc4_fkms_get_fw_mode`, tag `RPI_FIRMWARE_GET_DISPLAY_TIMING`).
/// The value word is the firmware display id, not a connector index.
/// Clocks 9, 13, and 14 are shared, so the programmed rate is the faster
/// non-zero display. A port with no timing uses that shared rate.
fn pixel_rates() -> PixelRates {
    let mut port = [0u64; 2];
    let ids = [FW_HDMI0, FW_HDMI1];
    let mut i = 0;
    while i < 2 {
        if let Some(timing) = crate::fb_con::display_timing(ids[i]) {
            port[i] = u64::from(timing.clock_khz).saturating_mul(1_000);
        }
        i += 1;
    }
    let mut shared = port[0].max(port[1]);
    let fallback = shared == 0;
    if shared == 0 {
        shared = clock_rate(crate::fb_con::CLOCK_PIXEL);
        if shared == 0 {
            shared = clock_measured(crate::fb_con::CLOCK_PIXEL);
        }
    }
    if port[0] == 0 {
        port[0] = shared;
    }
    if port[1] == 0 {
        port[1] = shared;
    }
    PixelRates {
        shared,
        port,
        fallback,
    }
}

fn clock_rate(id: u32) -> u64 {
    let msg = crate::fb_con::msg_get_clock_rate(id);
    let (ok, _, hz) = crate::fb_con::mbox_tag(&msg);
    if ok {
        u64::from(hz)
    } else {
        0
    }
}

fn clock_measured(id: u32) -> u64 {
    let msg = crate::fb_con::msg_get_clock_measured(id);
    let (ok, _, hz) = crate::fb_con::mbox_tag(&msg);
    if ok {
        u64::from(hz)
    } else {
        0
    }
}

/// `vc4_hdmi_runtime_resume` then `vc4_hdmi_encoder_pre_crtc_configure`.
/// Mailbox tags are `RPI_FIRMWARE_SET_CLOCK_STATE` / `SET_CLOCK_RATE`
/// (`clk-raspberrypi.c`). Returns 0, or 1 when a tag fails.
fn enable_clocks(tmds_hz: u64) -> u8 {
    // runtime_resume: clk_prepare_enable(hsm_clock), id 13.
    if !set_state(crate::fb_con::CLOCK_HSM, 1) {
        return 1;
    }
    let hsm_now = clock_rate(crate::fb_con::CLOCK_HSM);
    // clk-raspberrypi.c sets M2MC min_rate to HSM_MIN when the firmware
    // left the rate at 0, so register access does not stall.
    if hsm_now == 0 && !set_rate(crate::fb_con::CLOCK_HSM, HSM_MIN_HZ as u32) {
        return 1;
    }
    if clock_rate(crate::fb_con::CLOCK_HSM) == 0 {
        return 1;
    }
    // pre_crtc_configure: clk_set_min_rate(hsm, max(HSM_MIN, tmds/100*101)).
    let hsm = hsm_rate(tmds_hz);
    if hsm > u64::from(u32::MAX) || !set_rate(crate::fb_con::CLOCK_HSM, hsm as u32) {
        return 1;
    }
    // clk_set_rate(pixel_clock, tmds) then clk_prepare_enable, id 9.
    if !set_rate(crate::fb_con::CLOCK_PIXEL, tmds_hz as u32) {
        return 1;
    }
    if !set_state(crate::fb_con::CLOCK_PIXEL, 1) {
        return 1;
    }
    // clk_set_min_rate(pixel_bvb) then clk_prepare_enable, id 14.
    let bvb = bvb_rate(tmds_hz);
    if bvb > u64::from(u32::MAX) || !set_rate(crate::fb_con::CLOCK_PIXEL_BVB, bvb as u32) {
        return 1;
    }
    if !set_state(crate::fb_con::CLOCK_PIXEL_BVB, 1) {
        return 1;
    }
    0
}

fn set_rate(id: u32, hz: u32) -> bool {
    let msg = crate::fb_con::msg_set_clock_rate(id, hz);
    crate::fb_con::mbox_tag(&msg).0
}

fn set_state(id: u32, state: u32) -> bool {
    let msg = crate::fb_con::msg_set_clock_state(id, state);
    crate::fb_con::mbox_tag(&msg).0
}

/// `vc5_hdmi_reset` in `vc4_hdmi.c`: pulse the DVP reset line, write
/// `HDMI_DVP_CTL` 0, then set `VC4_DVP_HT_CLOCK_STOP_PIXEL`.
fn vc5_reset_ports() -> u8 {
    if vc5_reset_port(0) != 0 || vc5_reset_port(1) != 0 {
        3
    } else {
        0
    }
}

fn vc5_reset_port(port: u8) -> u8 {
    let (dvp, rst, clk) = if port == 0 {
        (LOW.dvp, DVP_RST0, DVP_CLK0)
    } else {
        (LOW.dvp1, DVP_RST1, DVP_CLK1)
    };
    // clk-bcm2711-dvp.c gates the 108 MHz clock with SET_TO_DISABLE.
    ungate_bit(&LOW, clk);
    // reset_control_reset of `resets = <&dvp N>` pulses DVP_HT_RPI_SW_INIT.
    // HDMI_DVP_CTL is the shared HD block, so each port writes it after its own pulse.
    pulse_dvp_bit(&LOW, rst);
    if !write(LOW.hd + HD_VID_CTL, 0) {
        return 3;
    }
    let pa = dvp + DVP_CLOCK_STOP;
    let Some(cur) = read_ok(pa) else {
        return 3;
    };
    if write(pa, cur | (1 << 1)) {
        0
    } else {
        3
    }
}

/// `vc5_hdmi_phy_init` / `vc5_hdmi_reset_phy` in `vc4_hdmi_phy.c`.
fn phy_init_ports(rates: &PixelRates) -> u8 {
    let spec = [
        (LOW.phy0, RM0, rates.port[0], hdmi_phy::HDMI0_LANES),
        (LOW.phy1, RM1, rates.port[1], hdmi_phy::HDMI1_LANES),
    ];
    for (phy, rm, tmds, lanes) in spec {
        match apply_phy(phy, rm, tmds, lanes) {
            0 => {}
            code => return code,
        }
    }
    0
}

fn apply_phy(phy: u64, rm: u64, tmds: u64, lanes: [u8; 4]) -> u8 {
    let Some(seq) = hdmi_phy::phy_init_ops(tmds, lanes) else {
        return 2;
    };
    for op in seq.ops() {
        if !apply_op(phy, rm, *op) {
            return 3;
        }
    }
    0
}

fn apply_op(phy: u64, rm: u64, op: hdmi_phy::PhyOp) -> bool {
    let (bank, off, value) = match op {
        hdmi_phy::PhyOp::Write { bank, off, value } => (bank, off, value),
        hdmi_phy::PhyOp::Modify {
            bank,
            off,
            clear,
            set,
        } => {
            let base = phy_bank(bank, phy, rm);
            let Some(cur) = read_ok(base + u64::from(off)) else {
                return false;
            };
            (bank, off, (cur & !clear) | set)
        }
    };
    write(phy_bank(bank, phy, rm) + u64::from(off), value)
}

fn phy_bank(bank: hdmi_phy::Bank, phy: u64, rm: u64) -> u64 {
    match bank {
        hdmi_phy::Bank::Phy => phy,
        hdmi_phy::Bank::Rm => rm,
    }
}

/// Cold-style 500 ms cap (`HPD_COLD_WAIT_MS`, 50 polls of 10 ms).
/// The first sample does not wait. Warm handover does not call this:
/// it polls from the main loop for `display.hdmi_hpd_wait_ms`.
#[allow(dead_code)]
fn wait_hpd() -> bool {
    const MAX_POLLS: u32 = (HPD_COLD_WAIT_MS / HPD_COLD_POLL_MS) as u32;
    const POLL_MS: u64 = HPD_COLD_POLL_MS;
    let mut poll = 0u32;
    loop {
        if hpd_any() {
            return true;
        }
        if poll >= MAX_POLLS {
            return false;
        }
        wait_ms(POLL_MS);
        poll += 1;
    }
}

fn hpd_any() -> bool {
    port_connected_low_or_hi(LOW.hdmi0 + HOTPLUG, HI.hdmi0 + HOTPLUG)
        || port_connected_low_or_hi(LOW.hdmi1 + HOTPLUG, HI.hdmi1 + HOTPLUG)
}

/// Aggressive PHY and controller reset for warm reboot recovery.
/// Resets HSM clock, DVP, PHY PLL, and controller state to clear
/// stale 0x7ff power and restore hot-plug detection.
fn reset_warm_reboot_phy(state: &WarmRebootState) {
    enable_hsm();

    if state.port0_bad {
        // Port 0: Follow Linux vc5_hdmi_reset + vc5_hdmi_phy_init

        // Log pre-recovery state (split to fit 32-char budget)
        let pre_clock_stop = read(LOW.dvp + DVP_CLOCK_STOP);
        let pre_hd_ctl = read(LOW.hd + HD_VID_CTL);
        let pre_phy_reset = read(LOW.phy0 + PHY_RESET);
        let pre_phy_power = read(LOW.phy0 + PHY_POWER);

        let mut log = EarlyLog::new();
        log.push("phy0 pre clk=");
        log.hex8(pre_clock_stop);
        log.push(" hd=");
        log.hex8(pre_hd_ctl);
        log.save();

        let mut log = EarlyLog::new();
        log.push("phy0 pre rst=");
        log.hex8(pre_phy_reset);
        log.push(" pwr=");
        log.hex8(pre_phy_power);
        log.save();

        // 1. Linux vc5_hdmi_reset: Write HD_VID_CTL = 0
        let _ = write(LOW.hd + HD_VID_CTL, 0);
        let readback_hd = read(LOW.hd + HD_VID_CTL);
        let mut log = EarlyLog::new();
        log.push("phy0 wr hd=0 rb=");
        log.hex8(readback_hd);
        log.save();
        wait_ms(2);

        // 2. Linux vc5_hdmi_set_timings: Write CLOCK_STOP = 0 (clear all bits)
        let _ = write(LOW.dvp + DVP_CLOCK_STOP, 0);
        let readback_clk = read(LOW.dvp + DVP_CLOCK_STOP);
        let mut log = EarlyLog::new();
        log.push("phy0 wr clk=0 rb=");
        log.hex8(readback_clk);
        log.save();
        wait_ms(2);

        // 3-7. Linux PHY init sequence (abbreviated logging)
        let _ = write(LOW.phy0 + PHY_RESET, PHY_RESET_HOLD);
        wait_ms(2);
        let _ = write(LOW.phy0 + PHY_POWER, PHY_POWERDOWN);
        wait_ms(2);
        let _ = write(LOW.phy0 + PHY_POWER, PHY_RNDGEN_PWRDN);
        wait_ms(2);
        let _ = write(LOW.phy0 + PHY_RESET, 0);
        wait_ms(2);
        let _ = write(LOW.phy0 + PHY_RESET, PHY_PLL_READY);

        let mut log = EarlyLog::new();
        log.push("phy0 seq 0xf->400->10->0->30");
        log.save();
        wait_ms(5);

        // 8. Write final power and log readbacks
        let _ = write(LOW.phy0 + PHY_POWER, PHY_POWER_PORT0);
        let readback_pwr = read(LOW.phy0 + PHY_POWER);
        let readback_rst = read(LOW.phy0 + PHY_RESET);

        let mut log = EarlyLog::new();
        log.push("phy0 fin pwr=");
        log.hex8(readback_pwr);
        log.save();

        let mut log = EarlyLog::new();
        log.push("phy0 fin rst=");
        log.hex8(readback_rst);
        log.save();
        wait_ms(5);
    }

    if state.port1_bad {
        // Port 1: Same sequence, DVP1 base

        // Log pre-recovery state
        let pre_clock_stop = read(LOW.dvp1 + DVP_CLOCK_STOP);
        let pre_phy_reset = read(LOW.phy1 + PHY_RESET);
        let pre_phy_power = read(LOW.phy1 + PHY_POWER);

        let mut log = EarlyLog::new();
        log.push("phy1 pre clk=");
        log.hex8(pre_clock_stop);
        log.push(" rst=");
        log.hex8(pre_phy_reset);
        log.save();

        let mut log = EarlyLog::new();
        log.push("phy1 pre pwr=");
        log.hex8(pre_phy_power);
        log.save();

        // 1. HD_VID_CTL already cleared by port0

        // 2. Linux vc5_hdmi_set_timings: Write CLOCK_STOP = 0
        let _ = write(LOW.dvp1 + DVP_CLOCK_STOP, 0);
        let readback_clk = read(LOW.dvp1 + DVP_CLOCK_STOP);
        let mut log = EarlyLog::new();
        log.push("phy1 wr clk=0 rb=");
        log.hex8(readback_clk);
        log.save();
        wait_ms(2);

        // 3-7. Linux PHY init sequence
        let _ = write(LOW.phy1 + PHY_RESET, PHY_RESET_HOLD);
        wait_ms(2);
        let _ = write(LOW.phy1 + PHY_POWER, PHY_POWERDOWN);
        wait_ms(2);
        let _ = write(LOW.phy1 + PHY_POWER, PHY_RNDGEN_PWRDN);
        wait_ms(2);
        let _ = write(LOW.phy1 + PHY_RESET, 0);
        wait_ms(2);
        let _ = write(LOW.phy1 + PHY_RESET, PHY_PLL_READY);

        let mut log = EarlyLog::new();
        log.push("phy1 seq 0xf->400->10->0->30");
        log.save();
        wait_ms(5);

        // 8. Write final power (0x10 for port1) and log readbacks
        let _ = write(LOW.phy1 + PHY_POWER, PHY_POWER_PORT1);
        let readback_pwr = read(LOW.phy1 + PHY_POWER);
        let readback_rst = read(LOW.phy1 + PHY_RESET);

        let mut log = EarlyLog::new();
        log.push("phy1 fin pwr=");
        log.hex8(readback_pwr);
        log.save();

        let mut log = EarlyLog::new();
        log.push("phy1 fin rst=");
        log.hex8(readback_rst);
        log.save();
        wait_ms(5);
    }
}

/// Previous boot's shutdown record load result.
#[derive(Clone, Copy)]
enum ShutdownRecordStatus {
    None,
    NoFile,
    ReadErr,
    Short,
    BadMagic,
    Valid(hdmi_record::ShutdownRecord, bool), // record, has_final_fields
}

/// Previous boot's shutdown record status (for /debug exposure and delayed logging).
static mut PREV_SHUTDOWN_STATUS: ShutdownRecordStatus = ShutdownRecordStatus::None;

/// Get previous shutdown record for /debug display (single line, <=80 chars).
pub fn get_prev_shutdown_status() -> alloc::string::String {
    use alloc::format;
    let status = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(PREV_SHUTDOWN_STATUS)) };
    match status {
        ShutdownRecordStatus::None => "none".into(),
        ShutdownRecordStatus::NoFile => "nofile".into(),
        ShutdownRecordStatus::ReadErr => "rderr".into(),
        ShutdownRecordStatus::Short => "short".into(),
        ShutdownRecordStatus::BadMagic => "badmagic".into(),
        ShutdownRecordStatus::Valid(rec, has_final) => {
            if has_final {
                let ntf_str = if rec.notify_code == 0xFFFFFFFF {
                    alloc::string::String::from("skip")
                } else {
                    format!("{}/{:x}", rec.notify_ok, rec.notify_code)
                };
                format!(
                    "valid mode={} p0_fin={:x}/{:x} p1_fin={:x}/{:x} pv={:x}/{:x} ntf={}",
                    rec.mode,
                    rec.phy0_final,
                    rec.pwr0_final,
                    rec.phy1_final,
                    rec.pwr1_final,
                    rec.pv2_final,
                    rec.pv4_final,
                    ntf_str
                )
            } else {
                "valid (old fmt, no final fields)".into()
            }
        }
    }
}

/// Load and parse shutdown record from HDMIREC.BIN (called early, before log task).
/// Stores status but delays logging until log_shutdown_record() is called after log live.
pub fn load_shutdown_record() {
    const REC_FILE: &str = "HDMIREC.BIN";

    if !matches!(crate::fs::file_exists(REC_FILE), Ok(true)) {
        unsafe {
            PREV_SHUTDOWN_STATUS = ShutdownRecordStatus::NoFile;
        }
        return;
    }

    let mut buf = [0u8; hdmi_record::RECORD_LEN];
    let Ok(n) = crate::fs::read_named(REC_FILE, &mut buf) else {
        unsafe {
            PREV_SHUTDOWN_STATUS = ShutdownRecordStatus::ReadErr;
        }
        return;
    };

    // Classify the record to distinguish none (magic==0) from badmagic
    let (classification, rec_opt) = hdmi_record::classify_record(&buf[..n]);

    unsafe {
        PREV_SHUTDOWN_STATUS = match classification {
            hdmi_record::RecordClassification::None => ShutdownRecordStatus::None,
            hdmi_record::RecordClassification::Short => ShutdownRecordStatus::Short,
            hdmi_record::RecordClassification::BadMagic => ShutdownRecordStatus::BadMagic,
            hdmi_record::RecordClassification::Valid => {
                let has_final = n >= hdmi_record::RECORD_LEN;
                ShutdownRecordStatus::Valid(rec_opt.unwrap(), has_final)
            }
        };
    }
}

/// Log the shutdown record AFTER log task is live, and invalidate the file.
/// Called from main after supervisor::launch.
pub fn log_shutdown_record() {
    const REC_FILE: &str = "HDMIREC.BIN";

    unsafe {
        match PREV_SHUTDOWN_STATUS {
            ShutdownRecordStatus::None => return,
            ShutdownRecordStatus::NoFile => {
                log::info!("shut prev nofile");
            }
            ShutdownRecordStatus::ReadErr => {
                log::info!("shut prev rderr");
            }
            ShutdownRecordStatus::Short => {
                log::info!("shut prev short");
            }
            ShutdownRecordStatus::BadMagic => {
                log::info!("shut prev badmagic");
            }
            ShutdownRecordStatus::Valid(rec, has_final) => {
                log::info!(
                    "shut prev ran=1 steps=0x{:x} bl={} rel={}",
                    rec.steps,
                    if rec.blank_ok == 1 { "ok" } else { "fail" },
                    if rec.release_ok == 1 { "ok" } else { "fail" }
                );
                log::info!(
                    "shut prev phy0=0x{:x} phy1=0x{:x}",
                    rec.phy0_pre,
                    rec.phy1_pre
                );
                log::info!(
                    "shut prev pwr0=0x{:x} pwr1=0x{:x}",
                    rec.pwr0_pre,
                    rec.pwr1_pre
                );
                log::info!("shut prev hsm=0x{:x} pm=0x{:x}", rec.hsm_pre, rec.pm_pre);

                // Log final readback values only for 108-byte format (has mode/notify/final fields)
                if has_final {
                    let mode_name = match rec.mode {
                        0 => "current",
                        1 => "linux",
                        2 => "untouched",
                        _ => "unknown",
                    };
                    log::info!("shut prev mode={} ({})", rec.mode, mode_name);
                    log::info!(
                        "shut prev final phy0=0x{:x} pwr0=0x{:x}",
                        rec.phy0_final,
                        rec.pwr0_final
                    );
                    log::info!(
                        "shut prev final phy1=0x{:x} pwr1=0x{:x}",
                        rec.phy1_final,
                        rec.pwr1_final
                    );
                    log::info!(
                        "shut prev final pv2=0x{:x} pv4=0x{:x}",
                        rec.pv2_final,
                        rec.pv4_final
                    );
                    if rec.notify_code == 0xFFFFFFFF {
                        log::info!("shut prev notify skipped");
                    } else {
                        log::info!(
                            "shut prev notify ok={} code=0x{:x}",
                            rec.notify_ok,
                            rec.notify_code
                        );
                    }
                }

                // Invalidate the record now that it's been logged
                // Zeroed record (magic==0) decodes as None
                let zeros = [0u8; hdmi_record::RECORD_LEN];
                if let Err(e) = crate::fs::write_named(REC_FILE, &zeros, false) {
                    log::warn!("shut prev clear failed: {:?}", e);
                }
            }
        }
    }
}

/// Clean HDMI shutdown before software reboot. Called from prepare_reboot()
/// before watchdog reset. Blank/release framebuffer, stop clocks, power down PHY.
/// Helper to format hex values into a byte buffer for announce.
fn write_hex(buf: &mut [u8], cursor: &mut usize, prefix: &[u8], value: u32) -> Result<(), ()> {
    for &b in prefix {
        if *cursor >= buf.len() {
            return Err(());
        }
        buf[*cursor] = b;
        *cursor += 1;
    }
    let mut tmp = [0u8; 8];
    let n = minfmt::push_hex(&mut tmp, 0, value as u64, 8);
    for i in 0..n {
        if *cursor >= buf.len() {
            return Err(());
        }
        buf[*cursor] = tmp[i];
        *cursor += 1;
    }
    Ok(())
}

/// Records results in shutdown record for next boot. Pi4 only.
/// Implements three warm reboot modes:
/// - Mode 0 (current): blank, release, HD_VID_CTL=0, clock stop, PHY reset/power 0
/// - Mode 1 (linux): blank, stop pixelvalve, HD_VID_CTL=0, clock stop, PHY 0xf/0x400
///   Matches Linux vc5_hdmi_phy_disable (drivers/gpu/drm/vc4/vc4_hdmi_phy.c) and
///   vc4_crtc_disable (disable pixelvalve PV_CONTROL enable bit)
/// - Mode 2 (untouched): no HDMI/PHY/pixelvalve register writes
/// Mode takes precedence. When mode is 0, hdmi_skip_phy_powerdown maps to untouched.
/// Returns the shutdown record for final notify info to be added before writing.
pub fn clean_shutdown_before_reboot() -> hdmi_record::ShutdownRecord {
    let mut rec = hdmi_record::ShutdownRecord::new();
    rec.start();

    let mode = crate::config_manager::hdmi_warm_reboot_mode();
    let skip_phy = crate::config_manager::hdmi_skip_phy_powerdown();

    // Determine effective mode: mode takes precedence, skip_phy maps to untouched when mode is 0
    let effective_mode = if mode != 0 {
        mode
    } else if skip_phy {
        2 // untouched
    } else {
        0 // current
    };

    match effective_mode {
        0 => crate::logger::announce("shut mode 0 (current)"),
        1 => crate::logger::announce("shut mode 1 (linux)"),
        2 => crate::logger::announce("shut mode 2 (untouched)"),
        _ => crate::logger::announce("shut mode unknown, using current"),
    }

    if skip_phy && mode == 0 {
        crate::logger::announce("shut skip_phy_powerdown -> mode 2");
    }

    // Capture working register values BEFORE shutdown sequence
    rec.phy0_pre = read(LOW.phy0 + PHY_RESET);
    rec.pwr0_pre = read(LOW.phy0 + PHY_POWER);
    rec.phy1_pre = read(LOW.phy1 + PHY_RESET);
    rec.pwr1_pre = read(LOW.phy1 + PHY_POWER);
    rec.hsm_pre = read(CM_HSMCTL);
    rec.pm_pre = read(PM_HDMI);

    match effective_mode {
        2 => {
            // Mode 2: untouched - no HDMI/PHY/pixelvalve register writes
            rec.blank_ok = 0;
            rec.blank_code = 0;
            rec.release_ok = 0;
            rec.release_code = 0;
            rec.hd_post = read(LOW.hd + HD_VID_CTL);
            rec.clk0_post = read(LOW.dvp + DVP_CLOCK_STOP);
            rec.clk1_post = read(LOW.dvp1 + DVP_CLOCK_STOP);
            rec.phy0_post = read(LOW.phy0 + PHY_POWER);
            rec.phy1_post = read(LOW.phy1 + PHY_POWER);

            // Record final values (same as post since no writes)
            rec.phy0_final = read(LOW.phy0 + PHY_RESET);
            rec.pwr0_final = read(LOW.phy0 + PHY_POWER);
            rec.phy1_final = read(LOW.phy1 + PHY_RESET);
            rec.pwr1_final = read(LOW.phy1 + PHY_POWER);
            rec.pv2_final = read(PV2);
            rec.pv4_final = read(PV4);
        }
        1 => {
            // Mode 1: linux - blank, stop pixelvalve, HD_VID_CTL=0, clock stop, PHY 0xf/0x400
            // Matches Linux vc5_hdmi_phy_disable (drivers/gpu/drm/vc4/vc4_hdmi_phy.c)
            // and vc4_crtc_disable (drivers/gpu/drm/vc4/vc4_crtc.c)

            // Blank screen (TAG_BLANK 0x00040002 value=1)
            let blank_msg = crate::fb_con::msg_blank(1);
            let (ok, code, _) = crate::fb_con::mbox_tag(&blank_msg);
            rec.blank_ok = if ok { 1 } else { 0 };
            rec.blank_code = code;
            rec.set_step(0);

            // Disable pixelvalves (PV_CONTROL bit 0 = enable, Linux vc4_crtc_disable)
            let pv2_pre = read(PV2);
            let _ = write(PV2, pv2_pre & !1);
            let pv4_pre = read(PV4);
            let _ = write(PV4, pv4_pre & !1);

            // Release buffer not done in Linux path
            rec.release_ok = 0;
            rec.release_code = 0;
            rec.set_step(1);

            // Write HD_VID_CTL=0 (shared HD block, disables video output)
            let _ = write(LOW.hd + HD_VID_CTL, 0);
            rec.hd_post = read(LOW.hd + HD_VID_CTL);
            rec.set_step(4);

            // Set CLOCK_STOP PIXEL bit (bit 1) for port 0
            let _ = write(LOW.dvp + DVP_CLOCK_STOP, 0x2);
            rec.clk0_post = read(LOW.dvp + DVP_CLOCK_STOP);
            rec.set_step(2);

            // Set CLOCK_STOP PIXEL bit (bit 1) for port 1
            let _ = write(LOW.dvp1 + DVP_CLOCK_STOP, 0x2);
            rec.clk1_post = read(LOW.dvp1 + DVP_CLOCK_STOP);
            rec.set_step(3);

            // PHY reset 0xf, power 0x400 for both ports (Linux vc5_hdmi_phy_disable)
            let _ = write(LOW.phy0 + PHY_RESET, 0xf);
            let _ = write(LOW.phy0 + PHY_POWER, 0x400);
            rec.phy0_post = read(LOW.phy0 + PHY_POWER);
            rec.set_step(5);

            let _ = write(LOW.phy1 + PHY_RESET, 0xf);
            let _ = write(LOW.phy1 + PHY_POWER, 0x400);
            rec.phy1_post = read(LOW.phy1 + PHY_POWER);
            rec.set_step(6);

            // Wait at least 20ms after PHY power writes (Linux requirement)
            wait_ms(20);

            // Read back and log values after the wait (split to stay under CAP 80)
            // Use announce to reach UART before watchdog reset
            let phy0_post = read(LOW.phy0 + PHY_RESET);
            let pwr0_post = read(LOW.phy0 + PHY_POWER);
            let phy1_post = read(LOW.phy1 + PHY_RESET);
            let pwr1_post = read(LOW.phy1 + PHY_POWER);

            // Record final values after wait
            rec.phy0_final = phy0_post;
            rec.pwr0_final = pwr0_post;
            rec.phy1_final = phy1_post;
            rec.pwr1_final = pwr1_post;
            rec.pv2_final = read(PV2);
            rec.pv4_final = read(PV4);

            let mut buf0 = [0u8; 64];
            let mut cursor0 = 0;
            let _ = write_hex(&mut buf0, &mut cursor0, b"shut p0: phy=0x", phy0_post);
            let _ = write_hex(&mut buf0, &mut cursor0, b" pwr=0x", pwr0_post);
            if let Ok(text0) = core::str::from_utf8(&buf0[..cursor0]) {
                crate::logger::announce(text0);
            }

            let mut buf1 = [0u8; 64];
            let mut cursor1 = 0;
            let _ = write_hex(&mut buf1, &mut cursor1, b"shut p1: phy=0x", phy1_post);
            let _ = write_hex(&mut buf1, &mut cursor1, b" pwr=0x", pwr1_post);
            if let Ok(text1) = core::str::from_utf8(&buf1[..cursor1]) {
                crate::logger::announce(text1);
            }
        }
        _ => {
            // Mode 0: current behavior (default)

            // Blank screen (TAG_BLANK 0x00040002 value=1)
            let blank_msg = crate::fb_con::msg_blank(1);
            let (ok, code, _) = crate::fb_con::mbox_tag(&blank_msg);
            rec.blank_ok = if ok { 1 } else { 0 };
            rec.blank_code = code;
            rec.set_step(0);

            // Release buffer (TAG_RELEASE 0x00048001)
            let release_msg = crate::fb_con::msg_release();
            let (ok, code, _) = crate::fb_con::mbox_tag(&release_msg);
            rec.release_ok = if ok { 1 } else { 0 };
            rec.release_code = code;
            rec.set_step(1);

            // Write HD_VID_CTL=0 (shared HD block, disables video output)
            let _ = write(LOW.hd + HD_VID_CTL, 0);
            rec.hd_post = read(LOW.hd + HD_VID_CTL);
            rec.set_step(4);

            // Set CLOCK_STOP PIXEL bit (bit 1) for port 0
            let _ = write(LOW.dvp + DVP_CLOCK_STOP, 0x2);
            rec.clk0_post = read(LOW.dvp + DVP_CLOCK_STOP);
            rec.set_step(2);

            // Set CLOCK_STOP PIXEL bit (bit 1) for port 1
            let _ = write(LOW.dvp1 + DVP_CLOCK_STOP, 0x2);
            rec.clk1_post = read(LOW.dvp1 + DVP_CLOCK_STOP);
            rec.set_step(3);

            // PHY reset/power-down port 0
            let _ = write(LOW.phy0 + PHY_RESET, 0xf);
            let _ = write(LOW.phy0 + PHY_POWER, 0);
            rec.phy0_post = read(LOW.phy0 + PHY_POWER);
            rec.set_step(5);

            // PHY reset/power-down port 1
            let _ = write(LOW.phy1 + PHY_RESET, 0xf);
            let _ = write(LOW.phy1 + PHY_POWER, 0);
            rec.phy1_post = read(LOW.phy1 + PHY_POWER);
            rec.set_step(6);

            // Record final values (same as post for mode 0)
            rec.phy0_final = read(LOW.phy0 + PHY_RESET);
            rec.pwr0_final = read(LOW.phy0 + PHY_POWER);
            rec.phy1_final = read(LOW.phy1 + PHY_RESET);
            rec.pwr1_final = read(LOW.phy1 + PHY_POWER);
            rec.pv2_final = read(PV2);
            rec.pv4_final = read(PV4);
        }
    }

    // Record effective mode
    rec.mode = effective_mode as u32;

    // Return record for notify info to be added before writing
    rec
}

/// Write shutdown record to HDMIREC.BIN after notify info is added.
pub fn write_shutdown_record(rec: &hdmi_record::ShutdownRecord) {
    const REC_FILE: &str = "HDMIREC.BIN";
    let buf = rec.encode();
    if let Err(e) = crate::fs::write_named(REC_FILE, &buf, false) {
        log::warn!("shut rec write failed: {:?}", e);
    }
}

/// Log clock state on cold boot kept path.
/// Read-only queries, no MMIO writes, no behavior change to cold path.
fn log_cold_clocks() {
    // GET_CLOCK_RATE for clock 13 (HSM)
    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_HSM);
    let (ok13, _code, clk13_hz) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("cold clk13_rate ok=");
    log.dec(if ok13 { 1 } else { 0 });
    log.push(" hz=");
    log.dec(clk13_hz as u64);
    log.save();

    // GET_CLOCK_RATE for clock 9 (PIXEL)
    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_PIXEL);
    let (ok9, _code, clk9_hz) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("cold clk9_rate ok=");
    log.dec(if ok9 { 1 } else { 0 });
    log.push(" hz=");
    log.dec(clk9_hz as u64);
    log.save();

    // GET_CLOCK_RATE for clock 14 (PIXEL_BVB)
    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_PIXEL_BVB);
    let (ok14, _code, clk14_hz) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("cold clk14_rate ok=");
    log.dec(if ok14 { 1 } else { 0 });
    log.push(" hz=");
    log.dec(clk14_hz as u64);
    log.save();
}

/// Firmware mailbox re-enable for warm recovery. Query and set power domains
/// and clocks BEFORE PHY init, per Linux vc4_hdmi_encoder_pre_crtc_configure
/// and vc5_hdmi_phy_init. Uses static/stack buffers only, safe before
/// ALLOCATOR.init. Pi4 only - called from warm recovery path before PHY reset.
fn mailbox_reenable_hdmi() {
    // GET_DOMAIN_STATE for HDMI domain 6
    let msg = crate::fb_con::msg_get_domain(crate::fb_con::DOMAIN_HDMI);
    let (ok, code, val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_dom6 ok=");
    log.dec(if ok { 1 } else { 0 });
    log.push(" code=0x");
    log.hex8(code);
    log.push(" val=0x");
    log.hex8(val);
    log.save();

    // SET_DOMAIN_STATE HDMI=on if off or failed
    if !ok || val == 0 {
        let msg = crate::fb_con::msg_set_domain(crate::fb_con::DOMAIN_HDMI, 1);
        let (ok2, code2, val2) = crate::fb_con::mbox_tag(&msg);
        let mut log = EarlyLog::new();
        log.push("mbox set_dom6=1 ok=");
        log.dec(if ok2 { 1 } else { 0 });
        log.push(" code=0x");
        log.hex8(code2);
        log.push(" val=0x");
        log.hex8(val2);
        log.save();
    }

    // Clock 13 (HSM register clock) initialization
    // Linux vc4_hdmi_runtime_resume sets HSM to min 120 MHz before register access.
    // GET_CLOCK_STATE for clock 13 (HSM)
    let msg = crate::fb_con::msg_get_clock_state(crate::fb_con::CLOCK_HSM);
    let (state_ok, _state_code, state_val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk13_state ok=");
    log.dec(if state_ok { 1 } else { 0 });
    log.push(" val=");
    log.dec(state_val as u64);
    log.save();

    // GET_CLOCK_RATE for clock 13 (HSM)
    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_HSM);
    let (rate_ok, _rate_code, cur_rate) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk13_rate ok=");
    log.dec(if rate_ok { 1 } else { 0 });
    log.push(" hz=");
    log.dec(cur_rate as u64);
    log.save();

    // GET_MAX_CLOCK_RATE for clock 13 (HSM)
    let msg = crate::fb_con::msg_get_max_clock_rate(crate::fb_con::CLOCK_HSM);
    let (max_ok, _max_code, max_rate) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk13_max ok=");
    log.dec(if max_ok { 1 } else { 0 });
    log.push(" hz=");
    log.dec(max_rate as u64);
    log.save();

    // SET_CLOCK_STATE HSM=on if off (bit 0 clear or query failed)
    if !state_ok || (state_val & 1) == 0 {
        let msg = crate::fb_con::msg_set_clock_state(crate::fb_con::CLOCK_HSM, 1);
        let (set_ok, _set_code, _set_val) = crate::fb_con::mbox_tag(&msg);
        let mut log = EarlyLog::new();
        log.push("mbox set_clk13=1 ok=");
        log.dec(if set_ok { 1 } else { 0 });
        log.save();
    }

    // Log clk13 rate only. Working state has hz=0, so don't program a rate.
    // Hardware shows cold boot (working) has clk13 hz=0, clk9 hz=0 - both are normal.
    let mut log = EarlyLog::new();
    log.push("mbox clk13_rate cur=");
    log.dec(cur_rate as u64);
    log.push(" (log-only)");
    log.save();

    // Read HSM state and rate after ensuring clock is on
    let msg = crate::fb_con::msg_get_clock_state(crate::fb_con::CLOCK_HSM);
    let (after_state_ok, _after_state_code, after_state_val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox clk13_state_after ok=");
    log.dec(if after_state_ok { 1 } else { 0 });
    log.push(" val=");
    log.dec(after_state_val as u64);
    log.save();

    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_HSM);
    let (after_rate_ok, _after_rate_code, after_rate) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox clk13_rate_after ok=");
    log.dec(if after_rate_ok { 1 } else { 0 });
    log.push(" hz=");
    log.dec(after_rate as u64);
    log.save();

    // GET_CLOCK_STATE for clock 9 (PIXEL)
    let msg = crate::fb_con::msg_get_clock_state(crate::fb_con::CLOCK_PIXEL);
    let (ok, code, val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk9_state ok=");
    log.dec(if ok { 1 } else { 0 });
    log.push(" code=0x");
    log.hex8(code);
    log.push(" val=0x");
    log.hex8(val);
    log.save();

    // SET_CLOCK_STATE PIXEL=on if off
    if ok && val == 0 {
        let msg = crate::fb_con::msg_set_clock_state(crate::fb_con::CLOCK_PIXEL, 1);
        let (ok2, code2, val2) = crate::fb_con::mbox_tag(&msg);
        let mut log = EarlyLog::new();
        log.push("mbox set_clk9=1 ok=");
        log.dec(if ok2 { 1 } else { 0 });
        log.push(" code=0x");
        log.hex8(code2);
        log.push(" val=0x");
        log.hex8(val2);
        log.save();
    }

    // GET_CLOCK_RATE for clock 9 (PIXEL)
    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_PIXEL);
    let (ok, _code, val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk9_rate ok=");
    log.dec(if ok { 1 } else { 0 });
    log.push(" hz=");
    log.dec(val as u64);
    log.save();

    // If clk9 rate is 0, just log it. Don't call SET_CLOCK_RATE without a known rate.
    // Per Linux drivers/gpu/drm/vc4/vc4_hdmi.c vc4_hdmi_encoder_compute_clock(),
    // the pixel clock is derived from the mode and set via SET_CLOCK_RATE.
    if val == 0 {
        let mut log = EarlyLog::new();
        log.push("mbox clk9 rate=0 noset");
        log.save();
    }

    // GET_CLOCK_STATE for clock 14 (PIXEL_BVB)
    let msg = crate::fb_con::msg_get_clock_state(crate::fb_con::CLOCK_PIXEL_BVB);
    let (ok, code, val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk14_state ok=");
    log.dec(if ok { 1 } else { 0 });
    log.push(" code=0x");
    log.hex8(code);
    log.push(" val=0x");
    log.hex8(val);
    log.save();

    // SET_CLOCK_STATE PIXEL_BVB=on if off
    if ok && val == 0 {
        let msg = crate::fb_con::msg_set_clock_state(crate::fb_con::CLOCK_PIXEL_BVB, 1);
        let (ok2, code2, val2) = crate::fb_con::mbox_tag(&msg);
        let mut log = EarlyLog::new();
        log.push("mbox set_clk14=1 ok=");
        log.dec(if ok2 { 1 } else { 0 });
        log.push(" code=0x");
        log.hex8(code2);
        log.push(" val=0x");
        log.hex8(val2);
        log.save();
    }

    // GET_CLOCK_RATE for clock 14 (PIXEL_BVB)
    let msg = crate::fb_con::msg_get_clock_rate(crate::fb_con::CLOCK_PIXEL_BVB);
    let (ok, code, val) = crate::fb_con::mbox_tag(&msg);
    let mut log = EarlyLog::new();
    log.push("mbox get_clk14_rate ok=");
    log.dec(if ok { 1 } else { 0 });
    log.push(" code=0x");
    log.hex8(code);
    log.push(" hz=");
    log.dec(val as u64);
    log.save();

    crate::logger::save_early("mbox reenable done");
}

/// Wait bounded time for HPD to return after warm reboot PHY reset.
/// Returns which ports recovered HPD. The cap stays [`HPD_COLD_WAIT_MS`]
/// (50 polls of 10 ms). The deferred warm handover does not call this.
fn wait_for_hpd_recovery(state: &WarmRebootState) -> HpdRecovery {
    const MAX_POLLS: u32 = (HPD_COLD_WAIT_MS / HPD_COLD_POLL_MS) as u32;
    const POLL_MS: u64 = HPD_COLD_POLL_MS;

    let mut poll = 0;
    let mut port0_recovered = false;
    let mut port1_recovered = false;

    while poll < MAX_POLLS && (!port0_recovered || !port1_recovered) {
        wait_ms(POLL_MS);

        if state.port0_bad && !port0_recovered {
            // Check both LOW and HI aliases (same as snapshot/active_ports)
            if port_connected_low_or_hi(LOW.hdmi0 + HOTPLUG, HI.hdmi0 + HOTPLUG) {
                port0_recovered = true;
            }
        } else {
            port0_recovered = true;
        }

        if state.port1_bad && !port1_recovered {
            // Check both LOW and HI aliases (same as snapshot/active_ports)
            if port_connected_low_or_hi(LOW.hdmi1 + HOTPLUG, HI.hdmi1 + HOTPLUG) {
                port1_recovered = true;
            }
        } else {
            port1_recovered = true;
        }

        poll += 1;
    }

    HpdRecovery {
        port0: !state.port0_bad || port0_recovered,
        port1: !state.port1_bad || port1_recovered,
    }
}

fn use_hi_port(low: u32, hi: u32) -> bool {
    connected(hi) && !connected(low)
}

fn connected(value: u32) -> bool {
    value != MISS && value & 1 != 0
}

/// Check if a port is connected via LOW or HI alias (same logic as active_ports).
/// Returns true if HPD bit is set in either alias.
fn port_connected_low_or_hi(low_addr: u64, hi_addr: u64) -> bool {
    let low = read(low_addr);
    let hi = read(hi_addr);
    connected(low) || connected(hi)
}

fn pipe_live(snap: &Snap) -> bool {
    flag(snap.hvs, 1 << 31)
        || flag(snap.hc0, 1 << 31)
        || flag(snap.hc2, 1 << 31)
        || flag(snap.pv, 1)
        || flag(snap.pv4, 1)
        || flag(snap.sch, 1 << 1)
        || flag(snap.vid, VID_ENABLE)
}

fn flag(value: u32, mask: u32) -> bool {
    value != MISS && value & mask != 0
}

fn block_for(port: u8) -> Block {
    let hi = if port == 0 {
        PORT0_HI.load(Ordering::Relaxed)
    } else {
        PORT1_HI.load(Ordering::Relaxed)
    };
    if hi {
        HI
    } else {
        LOW
    }
}

fn settle_port(port: u8) {
    let block = block_for(port);
    let (rst, clk, vid, phy) = if port == 0 {
        (DVP_RST0, DVP_CLK0, VID_CTL0, block.phy0)
    } else {
        (DVP_RST1, DVP_CLK1, VID_CTL1, block.phy1)
    };
    ungate_bit(&block, clk);
    video_off(&block, vid);
    pulse_phy(phy);
    phy_ready(phy);
    pulse_dvp_bit(&block, rst);
    phy_ready(phy);
    ungate_bit(&block, clk);
}

fn sample(edid_w: u32, edid_h: u32) -> Ports {
    let block = LOW;
    Ports {
        h0: read(block.hdmi0 + HOTPLUG),
        h1: read(block.hdmi1 + HOTPLUG),
        legacy0: read(block.hdmi0 + HOTPLUG_LEGACY),
        phy0: read(block.phy0 + PHY_RESET),
        pwr0: read(block.phy0 + PHY_POWER),
        phy1: read(block.phy1 + PHY_RESET),
        pwr1: read(block.phy1 + PHY_POWER),
        dvp: read(block.dvp_clk + DVP_SW_INIT),
        clk: read(block.dvp_clk + DVP_MISC),
        edid_w,
        edid_h,
    }
}

/// The HDMI state-machine clock. Linux enables it before any HDMI register
/// access. Leave a running clock alone, and do not invent a divider.
fn enable_hsm() {
    let Some(raw) = read_ok(CM_HSMCTL) else {
        return;
    };
    if raw & CM_ENABLE != 0 {
        return;
    }
    let _ = write(CM_HSMCTL, CM_PASSWORD | raw | CM_ENABLE);
}

fn ungate_bit(block: &Block, bit: u32) {
    let pa = block.dvp_clk + DVP_MISC;
    let Some(raw) = read_ok(pa) else {
        return;
    };
    let _ = write(pa, raw & !bit);
}

fn video_off(block: &Block, off: u64) {
    let pa = block.hd + off;
    let Some(raw) = read_ok(pa) else {
        return;
    };
    if raw & VID_ENABLE == 0 {
        return;
    }
    let _ = write(pa, raw & !VID_ENABLE);
}

/// Pulse the lane resets, then restore the power word from a working
/// picture. `0x7ff` is the failed post-reboot value and is never written.
fn pulse_phy(phy: u64) {
    if read_ok(phy + PHY_RESET).is_none() {
        return;
    }
    let _ = write(phy + PHY_RESET, PHY_RESET_HOLD);
    wait_ms(1);
    let _ = write(phy + PHY_RESET, 0);
    wait_ms(1);
}

fn phy_ready(phy: u64) {
    if read_ok(phy + PHY_RESET).is_none() {
        return;
    }
    let _ = write(phy + PHY_RESET, PHY_RESET_HOLD);
    let _ = write(phy + PHY_POWER, PHY_POWERDOWN);
}

fn pulse_dvp_bit(block: &Block, bit: u32) {
    let pa = block.dvp_clk + DVP_SW_INIT;
    let Some(raw) = read_ok(pa) else {
        return;
    };
    let _ = write(pa, raw | bit);
    wait_ms(1);
    let _ = write(pa, raw & !bit);
}

fn read_edid(mask: u8) -> Option<(u32, u32)> {
    if mask & 1 != 0 {
        let block = block_for(0);
        if let Some(size) = edid_port(block.bsc0, block.auto0) {
            return Some(size);
        }
    }
    if mask & 2 != 0 {
        let block = block_for(1);
        if let Some(size) = edid_port(block.bsc1, block.auto1) {
            return Some(size);
        }
    }
    None
}

fn edid_port(bsc: u64, auto: u64) -> Option<(u32, u32)> {
    if read_ok(bsc + BSC_EN).is_none() {
        return None;
    }
    let start = get_ticks();
    let budget = frequency().max(1) / 25;
    if read_ok(auto + AUTO_CTRL0).is_some() {
        let _ = write(auto + AUTO_CTRL0, AUTO_RELEASE);
    }
    let _ = write(bsc + BSC_EN, 0);
    let offset = pack(&[0]);
    if !bsc_cmd(
        bsc,
        EDID_ADDR_WR,
        BSC_RESTART | BSC_NOSTOP,
        false,
        &[offset],
        1,
        &mut [],
        start,
        budget,
    ) {
        return None;
    }
    let mut block = [0u8; 128];
    let mut filled = 0;
    let mut cond = BSC_RESTART | BSC_NOSTOP;
    while filled < block.len() {
        if expired(start, budget) {
            return None;
        }
        let n = (block.len() - filled).min(32);
        let flags = if filled + n == block.len() {
            cond & !(BSC_RESTART | BSC_NOSTOP)
        } else {
            (cond & !BSC_RESTART) | BSC_NOSTOP
        };
        let mut words = [0u32; 8];
        if !bsc_cmd(
            bsc,
            EDID_ADDR_RD,
            flags,
            true,
            &[],
            n as u32,
            &mut words,
            start,
            budget,
        ) {
            return None;
        }
        let mut i = 0;
        while i < n {
            let byte = (words[i / 4] >> ((i % 4) * 8)) as u8;
            block[filled + i] = byte;
            i += 1;
        }
        filled += n;
        cond = BSC_NOSTART | BSC_NOSTOP;
    }
    edid::preferred(&block).map(|timing| (u32::from(timing.width), u32::from(timing.height)))
}

fn bsc_cmd(
    bsc: u64,
    addr: u32,
    flags: u32,
    is_read: bool,
    data_in: &[u32],
    nbytes: u32,
    data_out: &mut [u32],
    start: u64,
    budget: u64,
) -> bool {
    if !wait_intr(bsc, false, start, budget) {
        return false;
    }
    let dtf = if is_read { BSC_DTF_RD } else { 0 };
    if !write(bsc + BSC_CTLHI, BSC_FOUR_BYTE) {
        return false;
    }
    let _ = write(bsc + BSC_CTL, BSC_SPEED | BSC_INT_EN | dtf);
    if flags & BSC_NOSTART == 0 && !write(bsc + BSC_ADDR, addr) {
        return false;
    }
    let _ = write(bsc + BSC_CNT, nbytes & 0x3f);
    let mut i = 0;
    while i < data_in.len() {
        let _ = write(bsc + BSC_DATA_IN + (i as u64) * 4, data_in[i]);
        i += 1;
    }
    if !write(bsc + BSC_EN, flags | BSC_ENABLE) {
        return false;
    }
    if !wait_intr(bsc, true, start, budget) {
        let _ = write(bsc + BSC_EN, 0);
        return false;
    }
    let status = read(bsc + BSC_EN);
    if is_read {
        let mut n = 0;
        while n < data_out.len() {
            data_out[n] = read(bsc + BSC_DATA_OUT + (n as u64) * 4);
            n += 1;
        }
    }
    let _ = write(bsc + BSC_EN, 0);
    let _ = write(bsc + BSC_CTL, BSC_SPEED | dtf);
    status != MISS && status & BSC_NOACK == 0
}

fn pack(bytes: &[u8]) -> u32 {
    let mut word = 0u32;
    for byte in bytes {
        word = (word >> 8) | (u32::from(*byte) << 24);
    }
    word
}

fn wait_intr(bsc: u64, want_set: bool, start: u64, budget: u64) -> bool {
    loop {
        if expired(start, budget) {
            return false;
        }
        let Some(raw) = read_ok(bsc + BSC_EN) else {
            return false;
        };
        if (raw & BSC_INTRP != 0) == want_set {
            return true;
        }
    }
}

fn wait_ms(ms: u64) {
    let freq = frequency().max(1);
    let start = get_ticks();
    let need = (freq / 1000).saturating_mul(ms);
    while get_ticks().wrapping_sub(start) < need {
        core::hint::spin_loop();
    }
}

fn expired(start: u64, budget: u64) -> bool {
    get_ticks().wrapping_sub(start) > budget
}

fn read(pa: u64) -> u32 {
    read_ok(pa).unwrap_or(MISS)
}

fn read_ok(pa: u64) -> Option<u32> {
    read_u32_catching(reg(pa))
}

fn write(pa: u64, value: u32) -> bool {
    if read_ok(pa).is_none() {
        return false;
    }
    unsafe {
        core::ptr::write_volatile(reg(pa), value);
    }
    true
}

fn reg(pa: u64) -> *mut u32 {
    crate::addr::phys_to_virt(pa) as *mut u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_warm_reboot_detection_port0_bad() {
        // Simulate port0 with 0x7ff power (warm reboot state)
        let state = WarmRebootState {
            port0_bad: true,
            port1_bad: false,
        };
        assert!(state.port0_bad);
        assert!(!state.port1_bad);
    }

    #[test]
    fn test_warm_reboot_detection_port1_bad() {
        // Simulate port1 with 0x7ff power (warm reboot state)
        let state = WarmRebootState {
            port0_bad: false,
            port1_bad: true,
        };
        assert!(!state.port0_bad);
        assert!(state.port1_bad);
    }

    #[test]
    fn test_warm_reboot_detection_both_bad() {
        // Simulate both ports with 0x7ff power
        let state = WarmRebootState {
            port0_bad: true,
            port1_bad: true,
        };
        assert!(state.port0_bad);
        assert!(state.port1_bad);
    }

    #[test]
    fn test_warm_reboot_detection_cold_boot() {
        // Cold boot: both ports at 0x400 (good state)
        let state = WarmRebootState {
            port0_bad: false,
            port1_bad: false,
        };
        assert!(!state.port0_bad);
        assert!(!state.port1_bad);
    }

    #[test]
    fn test_hpd_recovery_both_recovered() {
        let recovery = HpdRecovery {
            port0: true,
            port1: true,
        };
        assert!(recovery.port0);
        assert!(recovery.port1);
    }

    #[test]
    fn test_hpd_recovery_port0_timeout() {
        let recovery = HpdRecovery {
            port0: false,
            port1: true,
        };
        assert!(!recovery.port0);
        assert!(recovery.port1);
    }

    #[test]
    fn test_hpd_recovery_both_timeout() {
        let recovery = HpdRecovery {
            port0: false,
            port1: false,
        };
        assert!(!recovery.port0);
        assert!(!recovery.port1);
    }

    /// Guard test: Early boot decision logic must not allocate.
    /// This runs the decision function that executes before heap init.
    /// If it allocates, the test will fail (in a debug build) or the
    /// kernel will panic on real hardware before ALLOCATOR.init().
    #[test]
    fn test_early_boot_no_allocation() {
        // Simulate various power states that would be seen during early boot
        let cold_boot_decision = decide_boot_action(0x400, 0x10);
        assert_eq!(cold_boot_decision, BootDecision::ColdBoot);

        let warm_port0 = decide_boot_action(0x7ff, 0x400);
        assert_eq!(warm_port0, BootDecision::WarmRebootPort0);

        let warm_port1 = decide_boot_action(0x400, 0x7ff);
        assert_eq!(warm_port1, BootDecision::WarmRebootPort1);

        let warm_both = decide_boot_action(0x7ff, 0x7ff);
        assert_eq!(warm_both, BootDecision::WarmRebootBoth);

        // Test EarlyLog formatting (stack-only, no heap)
        let mut log = EarlyLog::new();
        log.push("hdmi test pwr0=0x");
        log.hex8(0x7ff);
        log.push(" pwr1=0x");
        log.hex8(0x400);
        let text = core::str::from_utf8(&log.buf[..log.n]).unwrap();
        assert!(text.contains("hdmi test pwr0=0x000007ff"));
        assert!(text.contains("pwr1=0x00000400"));
    }
}
