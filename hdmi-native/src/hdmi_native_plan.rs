//! Ordered HDMI1 modeset for BCM2711, following Linux vc4 (rpi-6.12.y).
//!
//! The target is fixed: HDMI1 (`hdmi@7ef05700`), pixelvalve-4, HVS channel 0.
//! Channel 0 is `ffs(BIT(0)|BIT(1)|BIT(2)) - 1` in `vc4_atomic_check` when
//! HDMI1 is the only output (`bcm2711_pv4_data.hvs_available_channels`).
//! Nothing here is written to hardware.
//!
//! Register offsets are the HDMI1 column of `vc4_hdmi_regs.h`
//! (`vc5_hdmi_hdmi1_fields`) and `vc4_regs.h`. Citations name the Linux
//! function that performs the write.

use crate::hdmi_native_plan::Block::*;

/// Firmware clock id `RPI_FIRMWARE_M2MC_CLK_ID` in
/// `include/soc/bcm2835/raspberrypi-firmware.h`. `bcm2711-rpi.dtsi` passes
/// `<&firmware_clocks 13>` as the HDMI "hdmi" clock. On BCM2711 that clock
/// is both the HSM clock and the pixel clock (`pixel_clock` is never
/// assigned in `vc5_hdmi_init_resources`, and `clk_set_rate(NULL)` is a
/// no-op). `fw-clk-pixel` (id 9) and the debugfs `hsm` clock stay unused.
pub const CLOCK_M2MC: u16 = 13;
/// `RPI_FIRMWARE_PIXEL_BVB_CLK_ID`. Device tree clock `bvb`.
pub const CLOCK_PIXEL_BVB: u16 = 14;
/// `RPI_FIRMWARE_CORE_CLK_ID`. `bcm2711-rpi.dtsi` gives the HVS
/// `<&firmware_clocks 4>`, which is `fw-clk-core` in the capture.
pub const CLOCK_CORE: u16 = 4;
/// Capture `fw-clk-core` `clk_min_rate`. Firmware `GET_MIN_CLOCK_RATE`.
pub const CORE_HZ_MIN: u32 = 200_000_000;
/// Capture `fw-clk-core` `clk_max_rate`. Firmware `GET_MAX_CLOCK_RATE`,
/// stored as `max_core_rate` in `vc4_hvs_bind`.
pub const CORE_HZ_MAX: u32 = 500_000_000;
/// `HDMI_14_MAX_TMDS_CLK`. Scrambling stays off at and below this.
pub const HDMI14_MAX_HZ: u64 = 340_000_000;
/// HDMI1 `HDMI_SCRAMBLER_CTL` in `vc5_hdmi_hdmi1_fields`.
pub const HDMI_SCRAMBLER: u16 = 0x01c4;
/// `VC5_HDMI_SCRAMBLER_CTL_ENABLE`.
pub const SCRAMBLER_ENABLE: u32 = 1;

/// Minimum HVS core rate for one HDMI1 output.
///
/// `vc4_crtc_atomic_check` sets the HDMI1 FIFO load to the pixel clock.
/// A unity plane's HVS load (`(width * height * refresh) >> 2`, then 60%
/// in `vc4_core_clock_atomic_check` for a single output) is below that,
/// so `core_clock_rate` is the pixel clock. `clk-raspberrypi.c` minimizes
/// this id, and the capture's firmware range is 200..=500 MHz, so
/// 148.5 MHz becomes a 200 MHz floor (`fw-clk-core` in `clk_summary`).
/// [`core_raise`] keeps a clock that is already faster.
pub fn core_hz(pixel_hz: u64) -> u32 {
    let hz = u32::try_from(pixel_hz).unwrap_or(CORE_HZ_MAX);
    hz.clamp(CORE_HZ_MIN, CORE_HZ_MAX)
}

/// `clk_set_min_rate` for firmware clock 4.
///
/// `None` when `current` is already at least `minimum`, so the mailbox
/// must not program a slower rate. `Some(minimum)` when the clock is
/// slower, including a read of 0. The value is never below `current`.
pub fn core_raise(current: u32, minimum: u32) -> Option<u32> {
    if minimum == 0 || current >= minimum {
        None
    } else {
        Some(minimum)
    }
}

/// Bits `vc4_hvs_hw_init` sets or clears in `SCALER_DISPCTRL` on HVS5.
pub const fn dispctrl_mask() -> u32 {
    (1 << 31)
        | (3 << 28)
        | (3 << 26)
        | (3 << 24)
        | (3 << 18)
        | (1 << 17)
        | (1 << 16)
        | (1 << 15)
        | (1 << 13)
        | (1 << 12)
        | (1 << 11)
        | (1 << 9)
        | (1 << 8)
        | (1 << 7)
        | (1 << 5)
        | (1 << 4)
        | (1 << 3)
        | (1 << 2)
        | (1 << 1)
        | 1
}

/// Capture `SCALER_DISPCTRL` (`0xaa0c000e`): enable, panic 2, DSP3 mux
/// disabled, and the three display EOF IRQs. The cleared IRQ bits are 0.
pub const fn dispctrl_value() -> u32 {
    (1 << 31) | (2 << 28) | (2 << 26) | (2 << 24) | (3 << 18) | (1 << 3) | (1 << 2) | (1 << 1)
}

const VC5_COB_SIZE: u32 = 44416;
const VC5_COB_LINE: u32 = 4096;
const VC5_COB_LINES: u32 = 3;

/// `vc4_hvs_cob_init` for HVS5. Capture `SCALER_DISPBASE2`.
pub const fn dispbase2() -> u32 {
    (VC5_COB_LINE * VC5_COB_LINES) << 16
}

/// Capture `SCALER_DISPBASE1`.
pub const fn dispbase1() -> u32 {
    let gap = VC5_COB_LINE * VC5_COB_LINES;
    let base = gap + 16;
    let top = base + gap;
    (top << 16) | base
}

/// Capture `SCALER_DISPBASE0`. Channel 0 gets the rest of the 44416-pixel COB.
pub const fn dispbase0() -> u32 {
    let gap = VC5_COB_LINE * VC5_COB_LINES;
    let base1 = gap + 16;
    let top1 = base1 + gap;
    let base0 = top1 + 16;
    (VC5_COB_SIZE << 16) | base0
}

/// HVS channel for HDMI1 alone. See the module docs.
pub const HVS_CHANNEL: u8 = 0;
/// Pixelvalve-4 (`bcm2711_pv4_data`).
pub const PIXELVALVE: u8 = 4;
/// `bcm2711_pv4_data.pixels_per_clock`.
pub const PIXELS_PER_CLOCK: u16 = 2;

/// `HVS_BOOTLOADER_DLIST_END` (32) plus two `VC4_KERNEL_DWORDS` (11)
/// filter kernels uploaded in `vc4_hvs_bind`. This is where a fresh
/// drm_mm node lands. The capture's list at word 72 is a later node
/// after an 18-word hole; [`crate::hdmi_native_apply::dlist_base`]
/// keeps 54 unless the channel is already scanning a later slot.
pub const DLIST_WORD_BASE: u16 = 32 + 11 + 11;

const MAX: usize = 112;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Block {
    /// Mailbox `SET_CLOCK_RATE` (`0x00038002`). `offset` is the firmware
    /// clock id and `value` is the rate in hertz.
    Clock = 1,
    Hdmi = 2,
    Hd = 3,
    Dvp = 4,
    Phy = 5,
    Rm = 6,
    Csc = 7,
    Pv = 8,
    Hvs = 9,
    /// One display-list word. `offset` is the HVS word index.
    Dlist = 10,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    /// Replace the register.
    Write = 1,
    /// OR `value` into the register. `mask` equals `value`.
    Or = 2,
    /// `(reg & !mask) | value`.
    Rmw = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Write {
    pub block: Block,
    pub op: Op,
    pub offset: u16,
    pub value: u32,
    pub mask: u32,
    /// Linux function that issues this write.
    pub cite: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub clock_khz: u32,
    pub h_active: u16,
    pub h_front: u16,
    pub h_sync: u16,
    pub h_back: u16,
    pub v_active: u16,
    pub v_front: u16,
    pub v_sync: u16,
    pub v_back: u16,
    pub hsync_pos: bool,
    pub vsync_pos: bool,
    pub interlace: bool,
}

impl Timing {
    pub fn h_total(self) -> u32 {
        u32::from(self.h_active)
            + u32::from(self.h_front)
            + u32::from(self.h_sync)
            + u32::from(self.h_back)
    }

    pub fn v_total(self) -> u32 {
        u32::from(self.v_active)
            + u32::from(self.v_front)
            + u32::from(self.v_sync)
            + u32::from(self.v_back)
    }

    fn odd_horizontal(self) -> bool {
        let parts = [self.h_active, self.h_front, self.h_sync, self.h_back];
        parts.iter().any(|part| part & 1 != 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Input {
    pub timing: Timing,
    /// HDMI infoframes and `MODE_HDMI`. False is DVI.
    pub hdmi: bool,
    /// Limited-range RGB. Linux uses that for a CEA VIC other than 1.
    pub limited_range: bool,
    /// 32-bit bus address of an XRGB8888 framebuffer. Pitch is `h_active * 4`.
    pub fb_addr: u32,
}

pub struct Plan {
    writes: [Write; MAX],
    len: usize,
}

impl Plan {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn writes(&self) -> &[Write] {
        &self.writes[..self.len]
    }

    pub fn count(&self, block: Block) -> usize {
        self.writes().iter().filter(|w| w.block == block).count()
    }

    /// IEEE CRC-32 of the writes, in order. Each write contributes the
    /// block byte, the op byte, then little-endian offset, value, and mask.
    pub fn crc32(&self) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for write in self.writes() {
            crc = crc_byte(crc, write.block as u8);
            crc = crc_byte(crc, write.op as u8);
            for byte in write.offset.to_le_bytes() {
                crc = crc_byte(crc, byte);
            }
            for byte in write.value.to_le_bytes() {
                crc = crc_byte(crc, byte);
            }
            for byte in write.mask.to_le_bytes() {
                crc = crc_byte(crc, byte);
            }
        }
        !crc
    }

    /// Apply every write to `offset` starting from zero.
    pub fn folded(&self, block: Block, offset: u16) -> Option<u32> {
        let mut reg = 0u32;
        let mut seen = false;
        for write in self.writes() {
            if write.block != block || write.offset != offset {
                continue;
            }
            seen = true;
            reg = match write.op {
                Op::Write => write.value,
                Op::Or => reg | write.value,
                Op::Rmw => (reg & !write.mask) | write.value,
            };
        }
        if seen {
            Some(reg)
        } else {
            None
        }
    }

    /// Move the plane list off [`DLIST_WORD_BASE`]. The display-list word
    /// offsets and the `SCALER_DISPLIST0` value both change. `false` when
    /// the nine words would run past the HVS5 list SRAM.
    pub fn retarget_dlist(&mut self, base: u16) -> bool {
        let words = self.count(Dlist);
        let end = u32::from(base).saturating_add(words as u32);
        if words == 0 || end > crate::hdmi_native_apply::DLIST_WORDS || base < DLIST_WORD_BASE {
            return false;
        }
        let old = DLIST_WORD_BASE;
        let mut i = 0;
        while i < self.len {
            let write = &mut self.writes[i];
            if write.block == Dlist {
                let delta = write.offset.wrapping_sub(old);
                write.offset = base.wrapping_add(delta);
            } else if write.block == Hvs
                && write.offset == displist(HVS_CHANNEL)
                && write.op == Op::Write
            {
                write.value = u32::from(base);
            }
            i += 1;
        }
        true
    }

    /// Key 2. The stage-1 hash does not include these writes.
    ///
    /// Order in the list does not matter: [`crate::hdmi_native_apply::apply_items`]
    /// sorts them. The core clock is issued before any HVS register write.
    /// `false` when the pixel clock is 0 or the list does not fit.
    pub fn extend_scanout(&mut self, pixel_hz: u64) -> bool {
        if pixel_hz == 0 {
            return false;
        }
        let scram = if pixel_hz > HDMI14_MAX_HZ {
            SCRAMBLER_ENABLE
        } else {
            0
        };
        // DSP4 (pixelvalve output 4) stays disconnected. HDMI1 is
        // pixelvalve-4, and `bcm2711_pv4_data.hvs_output` is 5, so the
        // channel is selected in `SCALER_DISPDITHER`, not here.
        self.push(
            Clock,
            CLOCK_CORE,
            core_hz(pixel_hz),
            0xffff_ffff,
            Op::Write,
            "vc4_hvs.c vc4_hvs_bind / vc4_kms.c core clock",
        ) && self.push(
            Hvs,
            0x0000,
            dispctrl_value(),
            dispctrl_mask(),
            Op::Rmw,
            "vc4_hvs.c vc4_hvs_hw_init SCALER_DISPCTRL",
        ) && self.push(
            Hvs,
            0x000c,
            0,
            1 << 31,
            Op::Rmw,
            "vc4_hvs.c vc4_hvs_hw_init SCALER_DISPECTRL DSP2 mux",
        ) && self.push(
            Hvs,
            0x0018,
            3 << 30,
            3 << 30,
            Op::Rmw,
            "vc4_hvs.c vc4_hvs_hw_init SCALER_DISPEOLN DSP4 mux",
        ) && self.push(
            Hvs,
            0x0014,
            0,
            3 << 30,
            Op::Rmw,
            "vc4_kms.c vc5_hvs_pv_muxing_commit SCALER_DISPDITHER DSP5 ch0",
        ) && self.push(
            Hvs,
            0x006c,
            dispbase2(),
            0xffff_ffff,
            Op::Write,
            "vc4_hvs.c vc4_hvs_cob_init SCALER_DISPBASE2",
        ) && self.push(
            Hvs,
            0x005c,
            dispbase1(),
            0xffff_ffff,
            Op::Write,
            "vc4_hvs.c vc4_hvs_cob_init SCALER_DISPBASE1",
        ) && self.push(
            Hvs,
            0x004c,
            dispbase0(),
            0xffff_ffff,
            Op::Write,
            "vc4_hvs.c vc4_hvs_cob_init SCALER_DISPBASE0",
        ) && self.push(
            Hdmi,
            HDMI_SCRAMBLER,
            scram,
            SCRAMBLER_ENABLE,
            Op::Rmw,
            "vc4_hdmi.c vc4_hdmi_enable_scrambling",
        )
    }

    fn push(
        &mut self,
        block: Block,
        offset: u16,
        value: u32,
        mask: u32,
        op: Op,
        cite: &'static str,
    ) -> bool {
        if self.len >= MAX {
            return false;
        }
        self.writes[self.len] = Write {
            block,
            op,
            offset,
            value,
            mask,
            cite,
        };
        self.len += 1;
        true
    }
}

/// `None` when the clock is 0, a horizontal field is odd (BCM2711 HDMI
/// rejects that in `vc4_hdmi_encoder_atomic_check`), or the plan does not
/// fit. Pixel repetition stays 1: the CEA extension's repeat bit is not
/// parsed in this stage.
pub fn plan(input: &Input) -> Option<Plan> {
    let timing = input.timing;
    if timing.clock_khz == 0 || timing.h_active == 0 || timing.v_active == 0 {
        return None;
    }
    if timing.odd_horizontal() {
        return None;
    }
    let tmds = u64::from(timing.clock_khz) * 1000;
    let mut b = Builder::new();
    dlist_and_background(&mut b, timing, input.fb_addr)?;
    hvs_channel(&mut b, timing)?;
    resume_and_clocks(&mut b, tmds)?;
    phy(&mut b, tmds)?;
    hdmi_core(&mut b, timing, input.hdmi, input.limited_range)?;
    pixelvalve(&mut b, timing)?;
    b.finish()
}

fn dlist_and_background(b: &mut Builder, timing: Timing, fb: u32) -> Option<()> {
    // vc4_hvs_atomic_flush copies the plane, then writes SCALER_CTL0_END.
    let words = unity_dlist(7, u32::from(timing.h_active) * 4, fb, timing);
    let mut i = 0u16;
    while (i as usize) < words.len() {
        b.push(
            Dlist,
            DLIST_WORD_BASE + i,
            words[i as usize],
            0xffff_ffff,
            Op::Write,
            "vc4_plane.c vc4_plane_mode_set / vc4_hvs.c vc4_hvs_atomic_flush",
        )?;
        i += 1;
    }
    // Gen 5 always ORs FILL, ignoring needs_bg_fill.
    b.push(
        Hvs,
        dispbkgnd(HVS_CHANNEL),
        1 << 24,
        1 << 24,
        Op::Or,
        "vc4_hvs.c vc4_hvs_atomic_flush SCALER_DISPBKGND_FILL",
    )
}

fn hvs_channel(b: &mut Builder, timing: Timing) -> Option<()> {
    b.push(
        Hvs,
        displist(HVS_CHANNEL),
        u32::from(DLIST_WORD_BASE),
        0xffff_ffff,
        Op::Write,
        "vc4_hvs.c vc4_hvs_install_dlist",
    )?;
    let ctrl = dispctrl(HVS_CHANNEL);
    b.push(
        Hvs,
        ctrl,
        0,
        0xffff_ffff,
        Op::Write,
        "vc4_hvs.c vc4_hvs_init_channel",
    )?;
    b.push(
        Hvs,
        ctrl,
        1 << 30,
        0xffff_ffff,
        Op::Write,
        "vc4_hvs.c vc4_hvs_init_channel SCALER_DISPCTRLX_RESET",
    )?;
    b.push(
        Hvs,
        ctrl,
        0,
        0xffff_ffff,
        Op::Write,
        "vc4_hvs.c vc4_hvs_init_channel",
    )?;
    let programmed = (1 << 31) | (u32::from(timing.h_active) << 16) | u32::from(timing.v_active);
    b.push(
        Hvs,
        ctrl,
        programmed,
        0xffff_ffff,
        Op::Write,
        "vc4_hvs.c vc4_hvs_init_channel SCALER5_DISPCTRLX width/height",
    )?;
    // Clear BCK2BCK, INTERLACE, and GAMMA, then set INTERLACE when asked.
    let clear = (1 << 31) | (1 << 30) | (1 << 29);
    let set = if timing.interlace { 1 << 30 } else { 0 };
    b.push(
        Hvs,
        dispbkgnd(HVS_CHANNEL),
        set,
        clear,
        Op::Rmw,
        "vc4_hvs.c vc4_hvs_init_channel SCALER_DISPBKGND",
    )
}

fn resume_and_clocks(b: &mut Builder, tmds: u64) -> Option<()> {
    // vc5_hdmi_reset, called from vc4_hdmi_runtime_resume.
    b.push(
        Hd,
        0x0000,
        0,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_reset HDMI_DVP_CTL",
    )?;
    b.push(
        Dvp,
        0x00bc,
        1 << 1,
        1 << 1,
        Op::Or,
        "vc4_hdmi.c vc5_hdmi_reset VC4_DVP_HT_CLOCK_STOP_PIXEL",
    )?;
    b.push(
        Hdmi,
        0x00bc,
        1 << 16,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_runtime_resume VC4_HDMI_RAM_PACKET_ENABLE",
    )?;
    // minimize=true on M2MC, so the rate the firmware is given is the
    // HSM minimum, not the raw TMDS rate. 148.5 MHz becomes 149.985 MHz.
    let hsm = u32::try_from(hsm_rate(tmds)).ok()?;
    let bvb = u32::try_from(bvb_rate(tmds)).ok()?;
    b.push(
        Clock,
        CLOCK_M2MC,
        hsm,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c clk_set_min_rate(hsm); clk-raspberrypi.c M2MC minimize",
    )?;
    b.push(
        Clock,
        CLOCK_PIXEL_BVB,
        bvb,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_encoder_pre_crtc_configure pixel bvb",
    )
}

fn hdmi_core(b: &mut Builder, timing: Timing, hdmi: bool, limited: bool) -> Option<()> {
    b.push(
        Hdmi,
        0x00e0,
        (1 << 15) | (1 << 5),
        (1 << 15) | (1 << 5),
        Op::Or,
        "vc4_hdmi.c pre_crtc_configure MANUAL_FORMAT|IGNORE_VSYNC_PREDICTS",
    )?;
    timings(b, timing)?;
    csc(b, limited)?;
    b.push(
        Hdmi,
        0x0074,
        1,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_encoder_pre_crtc_enable FIFO master",
    )?;
    let sync_low = (1 << 28) | (1 << 27);
    let mut vid = (1 << 31) | (1 << 30) | (1 << 29) | (1 << 23) | (1 << 16);
    if !timing.vsync_pos {
        vid |= 1 << 28;
    }
    if !timing.hsync_pos {
        vid |= 1 << 27;
    }
    b.push(
        Hd,
        0x0048,
        vid,
        sync_low | (1 << 31) | (1 << 30) | (1 << 29) | (1 << 23) | (1 << 16),
        Op::Rmw,
        "vc4_hdmi.c vc4_hdmi_encoder_post_crtc_enable HDMI_VID_CTL",
    )?;
    b.push(
        Hd,
        0x0048,
        0,
        1 << 18,
        Op::Rmw,
        "vc4_hdmi.c post_crtc_enable clear VC4_HD_VID_CTL_BLANKPIX",
    )?;
    if hdmi {
        b.push(
            Hdmi,
            0x00e0,
            1,
            1,
            Op::Or,
            "vc4_hdmi.c post_crtc_enable MODE_HDMI",
        )?;
        // AVI is type 0x82 (packet id 2) and SPD is 0x83 (id 3).
        // drm_hdmi_state_helper.c always emits both. HDR and the HDMI
        // vendor frame are not emitted for a plain 1080p mode.
        b.push(
            Hdmi,
            0x00bc,
            (1 << 2) | (1 << 3),
            (1 << 2) | (1 << 3),
            Op::Or,
            "vc4_hdmi.c vc4_hdmi_write_infoframe AVI+SPD",
        )?;
    } else {
        b.push(
            Hdmi,
            0x00e0,
            0,
            1,
            Op::Rmw,
            "vc4_hdmi.c post_crtc_enable clear MODE_HDMI",
        )?;
    }
    // No audio: idle the MAI instead of programming the packet, CRP, or map.
    b.push(
        Hd,
        0x0030,
        1,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_audio_reset MAI reset",
    )?;
    b.push(
        Hd,
        0x0030,
        1 << 1,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_audio_reset MAI error",
    )?;
    b.push(
        Hd,
        0x0030,
        1 << 9,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_audio_reset MAI flush",
    )?;
    // recenter_fifo: two (clear RECENTER, set RECENTER) pairs.
    // The master bit is what pre_crtc_enable stored.
    b.push(
        Hdmi,
        0x0074,
        1,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_recenter_fifo",
    )?;
    b.push(
        Hdmi,
        0x0074,
        1 | (1 << 6),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_recenter_fifo RECENTER",
    )?;
    b.push(
        Hdmi,
        0x0074,
        1,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_recenter_fifo",
    )?;
    b.push(
        Hdmi,
        0x0074,
        1 | (1 << 6),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc4_hdmi_recenter_fifo RECENTER",
    )
}

fn timings(b: &mut Builder, timing: Timing) -> Option<()> {
    let hap = u32::from(timing.h_active);
    let hfp = u32::from(timing.h_front);
    let hbp = u32::from(timing.h_back);
    let hsp = u32::from(timing.h_sync);
    let mut horza = hap | (hfp << 16);
    if timing.vsync_pos {
        horza |= 1 << 15;
    }
    if timing.hsync_pos {
        horza |= 1 << 14;
    }
    b.push(
        Hdmi,
        0x00e4,
        horza,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_HORZA",
    )?;
    b.push(
        Hdmi,
        0x00e8,
        (hbp << 16) | hsp,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_HORZB",
    )?;
    let verta = (u32::from(timing.v_sync) << 24)
        | (u32::from(timing.v_front) << 16)
        | u32::from(timing.v_active);
    b.push(
        Hdmi,
        0x00ec,
        verta,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_VERTA0",
    )?;
    b.push(
        Hdmi,
        0x00f4,
        verta,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_VERTA1",
    )?;
    let vbp = u32::from(timing.v_back);
    b.push(
        Hdmi,
        0x00f0,
        vbp,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_VERTB0",
    )?;
    // VSPO is htotal >> (2 - pixel_rep). pixel_rep is 1, so >> 1.
    let vspo = timing.h_total() >> 1;
    let odd_bp = vbp + u32::from(timing.interlace);
    b.push(
        Hdmi,
        0x00f8,
        (vspo << 16) | odd_bp,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_VERTB1",
    )?;
    // 8 bpc: color depth 0, init pack phase 2.
    b.push(
        Hdmi,
        0x0170,
        2 << 8,
        (0x7 << 8) | 0xf,
        Op::Rmw,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_DEEP_COLOR_CONFIG_1",
    )?;
    b.push(
        Hdmi,
        0x017c,
        1 << 4,
        0xffff,
        Op::Rmw,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_GCP_WORD_1 clear AVMUTE",
    )?;
    b.push(
        Hdmi,
        0x0178,
        1 << 31,
        1 << 31,
        Op::Or,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_GCP_CONFIG",
    )?;
    b.push(
        Hdmi,
        0x0100,
        0,
        0xf,
        Op::Rmw,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_MISC_CONTROL pixel rep",
    )?;
    // HDMI1 CLOCK_STOP is VC5_DVP_REG at 0x0bc, not an HDMI-block register.
    // The write is a full 0, which clears the pixel-stop bit from reset.
    b.push(
        Dvp,
        0x00bc,
        0,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi.c vc5_hdmi_set_timings HDMI_CLOCK_STOP",
    )
}

fn csc(b: &mut Builder, limited: bool) -> Option<()> {
    let (c12, c14, c22, c24, c32, c34) = if limited {
        // vc5_hdmi_csc_full_rgb_to_rgb[1], the 0.8594 / +16 matrix.
        (
            0x0000_1b80,
            0x0400_0000,
            0x1b80_0000,
            0x0400_0000,
            0,
            0x0400_1b80,
        )
    } else {
        (0x0000_2000, 0, 0x2000_0000, 0, 0, 0x0000_2000)
    };
    let cite = "vc4_hdmi.c vc5_hdmi_csc_setup";
    b.push(Csc, 0x004, c12, 0xffff_ffff, Op::Write, cite)?;
    b.push(Csc, 0x008, c14, 0xffff_ffff, Op::Write, cite)?;
    b.push(Csc, 0x00c, c22, 0xffff_ffff, Op::Write, cite)?;
    b.push(Csc, 0x010, c24, 0xffff_ffff, Op::Write, cite)?;
    b.push(Csc, 0x014, c32, 0xffff_ffff, Op::Write, cite)?;
    b.push(Csc, 0x018, c34, 0xffff_ffff, Op::Write, cite)?;
    b.push(Dvp, 0x00ec, 0, 0xffff_ffff, Op::Write, cite)?;
    b.push(Dvp, 0x00f0, 0x0035_4021, 0xffff_ffff, Op::Write, cite)?;
    b.push(Csc, 0x02c, 0, 0xffff_ffff, Op::Write, cite)?;
    // ENABLE is bit 2. MODE_CUSTOM is 3 in bits 1:0.
    b.push(Csc, 0x000, 0x7, 0xffff_ffff, Op::Write, cite)
}

fn pixelvalve(b: &mut Builder, timing: Timing) -> Option<()> {
    let ppc = u32::from(PIXELS_PER_CLOCK);
    let hbp = u32::from(timing.h_back) / ppc;
    let hsync = u32::from(timing.h_sync) / ppc;
    let hfp = u32::from(timing.h_front) / ppc;
    let hact = u32::from(timing.h_active) / ppc;
    b.push(
        Pv,
        0x00,
        0,
        1,
        Op::Rmw,
        "vc4_crtc.c vc4_crtc_pixelvalve_reset clear EN",
    )?;
    b.push(
        Pv,
        0x00,
        1 << 1,
        1 << 1,
        Op::Or,
        "vc4_crtc.c vc4_crtc_pixelvalve_reset FIFO_CLR",
    )?;
    b.push(
        Pv,
        0x0c,
        (hbp << 16) | hsync,
        0xffff_ffff,
        Op::Write,
        "vc4_crtc.c vc4_crtc_config_pv PV_HORZA",
    )?;
    b.push(
        Pv,
        0x10,
        (hfp << 16) | hact,
        0xffff_ffff,
        Op::Write,
        "vc4_crtc.c vc4_crtc_config_pv PV_HORZB",
    )?;
    let vbp = u32::from(timing.v_back);
    let vsync = u32::from(timing.v_sync);
    let vfp = u32::from(timing.v_front);
    let vact = u32::from(timing.v_active);
    if timing.interlace {
        let field_delay = timing.h_total() / (2 * ppc);
        let vbp_odd = vbp + 1;
        b.push(
            Pv,
            0x1c,
            (vbp << 16) | vsync,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_VERTA_EVEN",
        )?;
        b.push(
            Pv,
            0x20,
            (vfp << 16) | vact,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_VERTB_EVEN",
        )?;
        let vcontrol = (1 << 1) | (1 << 4) | (field_delay << 6);
        b.push(
            Pv,
            0x04,
            vcontrol,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_V_CONTROL interlace",
        )?;
        b.push(
            Pv,
            0x08,
            0,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_VSYNCD_EVEN",
        )?;
        b.push(
            Pv,
            0x14,
            (vbp_odd << 16) | vsync,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_VERTA",
        )?;
    } else {
        b.push(
            Pv,
            0x04,
            1 << 1,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_V_CONTROL",
        )?;
        b.push(
            Pv,
            0x08,
            0,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_VSYNCD_EVEN",
        )?;
        b.push(
            Pv,
            0x14,
            (vbp << 16) | vsync,
            0xffff_ffff,
            Op::Write,
            "vc4_crtc.c vc4_crtc_config_pv PV_VERTA",
        )?;
    }
    b.push(
        Pv,
        0x18,
        (vfp << 16) | vact,
        0xffff_ffff,
        Op::Write,
        "vc4_crtc.c vc4_crtc_config_pv PV_VERTB",
    )?;
    // NO_SWAP is 8, shifted by PV_MUX_CFG_RGB_PIXEL_MUX_MODE_SHIFT (2).
    b.push(
        Pv,
        0x34,
        8 << 2,
        0xffff_ffff,
        Op::Write,
        "vc4_crtc.c vc4_crtc_config_pv PV_MUX_CFG",
    )?;
    // fifo full level for pixelvalve-4 (hvs_output 5) is 32, not the
    // generic fifo_depth - 3*6. Format 24, clock select 0, pixel rep 0.
    let control = (1 << 1) | (32 << 15) | (1 << 14) | (1 << 13) | (1 << 12);
    b.push(
        Pv,
        0x00,
        control,
        0xffff_ffff,
        Op::Write,
        "vc4_crtc.c vc4_crtc_config_pv PV_CONTROL",
    )?;
    b.push(
        Pv,
        0x00,
        1,
        1,
        Op::Or,
        "vc4_crtc.c vc4_crtc_atomic_enable PV_CONTROL_EN",
    )?;
    b.push(
        Pv,
        0x04,
        1,
        1,
        Op::Or,
        "vc4_crtc.c vc4_crtc_atomic_enable PV_VCONTROL_VIDEN",
    )
}

/// XRGB8888 (`HVS_PIXEL_FORMAT_RGBA8888` = 7) or another HVS format in the
/// low bits. `order` for XRGB8888 on HVS5 is `HVS_PIXEL_ORDER_ARGB` (2).
fn unity_dlist(format: u32, pitch: u32, fb: u32, timing: Timing) -> [u32; 9] {
    let order = 2u32;
    let mut ctl0 = (1 << 30) | (order << 13) | format | (1 << 15) | (1 << 12) | (1 << 11);
    ctl0 |= 8 << 24;
    let ctl2 = (1 << 30) | (0xfff << 4);
    let pos2 = (u32::from(timing.v_active) << 16) | u32::from(timing.h_active);
    [
        ctl0,
        0,
        ctl2,
        pos2,
        0xc0c0_c0c0,
        fb,
        0xc0c0_c0c0,
        pitch,
        1 << 31,
    ]
}

fn dispctrl(channel: u8) -> u16 {
    0x40 + u16::from(channel) * 0x10
}

fn dispbkgnd(channel: u8) -> u16 {
    0x44 + u16::from(channel) * 0x10
}

fn displist(channel: u8) -> u16 {
    0x20 + u16::from(channel) * 4
}

/// `HSM_MIN_CLOCK_FREQ` in `vc4_hdmi.c`.
pub const HSM_MIN_HZ: u64 = 120_000_000;

/// `vc4_hdmi_encoder_pre_crtc_configure`: `max(HSM_MIN, tmds/100*101)`.
pub fn hsm_rate(tmds: u64) -> u64 {
    let scaled = tmds / 100 * 101;
    if scaled > HSM_MIN_HZ {
        scaled
    } else {
        HSM_MIN_HZ
    }
}

/// `vc4_hdmi_encoder_pre_crtc_configure` pixel-BVB minimum.
pub fn bvb_rate(tmds: u64) -> u64 {
    if tmds > 297_000_000 {
        300_000_000
    } else if tmds > 148_500_000 {
        150_000_000
    } else {
        75_000_000
    }
}

/// `vc5_hdmi_phy_init`, including `vc5_hdmi_reset_phy`.
///
/// `lanes` is the variant `phy_lane_mapping`. `None` when `tmds` is 0,
/// a lane is above the clock lane, or the VCO divider does not fit.
pub fn phy_init(tmds: u64, lanes: [u8; 4]) -> Option<Plan> {
    let mut b = Builder::new();
    phy_lanes(&mut b, tmds, lanes)?;
    b.finish()
}

fn phy(b: &mut Builder, tmds: u64) -> Option<()> {
    // HDMI1 `{1, 0, CK, 2}` (`bcm2711_hdmi1_variant`).
    phy_lanes(b, tmds, [1, 0, 3, 2])
}

fn phy_lanes(b: &mut Builder, tmds: u64, lanes: [u8; 4]) -> Option<()> {
    if lanes.iter().any(|lane| *lane > 3) {
        return None;
    }
    let vco = vco_freq(tmds)?;
    b.push(
        Phy,
        0x000,
        0x0f,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_reset_phy",
    )?;
    b.push(
        Phy,
        0x004,
        1 << 10,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_reset_phy",
    )?;
    b.push(
        Phy,
        0x004,
        1 << 4,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init RNDGEN_PWRDN",
    )?;
    b.push(
        Phy,
        0x000,
        0,
        0x0f,
        Op::Rmw,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init release TX reset",
    )?;
    b.push(
        Rm,
        0x000,
        (1 << 19) | (1 << 17) | (1 << 4),
        (1 << 19) | (1 << 17) | (1 << 4),
        Op::Or,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init HDMI_RM_CONTROL",
    )?;
    b.push(
        Phy,
        0x050,
        0,
        0x0fff_ffff,
        Op::Rmw,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PLL cal config 1",
    )?;
    b.push(
        Phy,
        0x054,
        0,
        0x0fff_ffff,
        Op::Rmw,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PLL cal config 2",
    )?;
    b.push(
        Rm,
        0x018,
        rm_offset(vco.freq) | (1 << 31),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init HDMI_RM_OFFSET",
    )?;
    b.push(
        Phy,
        0x028,
        u32::from(vco.div) << 8,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init HDMI_TX_PHY_CLK_DIV",
    )?;
    b.push(
        Phy,
        0x05c,
        0x0e14_e147,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PLL cal config 4",
    )?;
    b.push(
        Phy,
        0x01c,
        (1 << 5) | (1 << 6) | (1 << 13) | (u32::from(vco.sel) << 9),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PLL_CTL_0",
    )?;
    let pll1 = (1 << 13) | (3 << 11) | (1 << 14) | (0x8a << 16);
    b.push(
        Phy,
        0x020,
        pll1,
        pll1,
        Op::Or,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PLL_CTL_1",
    )?;
    b.push(
        Rm,
        0x01c,
        2 << 24,
        2 << 24,
        Op::Or,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init HDMI_RM_FORMAT",
    )?;
    b.push(
        Phy,
        0x034,
        1,
        1,
        Op::Or,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PLL_CFG PDIV",
    )?;
    let word = if tmds >= 340_000_000 { 3 } else { 0 };
    b.push(
        Phy,
        0x044,
        word,
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init TMDS_CLK_WORD_SEL",
    )?;
    b.push(
        Phy,
        0x014,
        u32::from(cp_current(vco.freq)) | (1 << 8) | (1 << 10) | (3 << 6) | (4 << 17) | (6 << 12),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PHY_CTL_3",
    )?;
    let c0 = lane_settings(tmds, lanes[0]);
    let c1 = lane_settings(tmds, lanes[1]);
    let c2 = lane_settings(tmds, lanes[2]);
    let ck = lane_settings(tmds, lanes[3]);
    b.push(
        Phy,
        0x008,
        ctl0(c0, c1, c2, ck),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PHY_CTL_0",
    )?;
    let ctl1 = ctl1_set(c0, c1, c2, ck);
    b.push(
        Phy,
        0x00c,
        ctl1,
        ctl1,
        Op::Or,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PHY_CTL_1",
    )?;
    b.push(
        Phy,
        0x010,
        ctl2(c0, c1, c2, ck, vco_gain(vco.freq)),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init PHY_CTL_2",
    )?;
    b.push(
        Phy,
        0x04c,
        u32::from(lanes[0])
            | (u32::from(lanes[1]) << 4)
            | (u32::from(lanes[2]) << 8)
            | (u32::from(lanes[3]) << 12),
        0xffff_ffff,
        Op::Write,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init CHANNEL_SWAP",
    )?;
    b.push(
        Phy,
        0x000,
        0,
        (1 << 5) | (1 << 4),
        Op::Rmw,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init hold PLL reset",
    )?;
    b.push(
        Phy,
        0x000,
        (1 << 5) | (1 << 4),
        (1 << 5) | (1 << 4),
        Op::Or,
        "vc4_hdmi_phy.c vc5_hdmi_phy_init release PLL reset",
    )
}

struct Vco {
    freq: u64,
    sel: u8,
    div: u8,
}

fn vco_freq(clock: u64) -> Option<Vco> {
    if clock == 0 {
        return None;
    }
    let mut freq = clock;
    let mut div = 0u32;
    while freq < 3_000_000_000 {
        div += 1;
        if div > 255 {
            return None;
        }
        freq = clock.saturating_mul(u64::from(div)).saturating_mul(10);
    }
    Some(Vco {
        freq,
        sel: if freq > 4_500_000_000 { 1 } else { 0 },
        div: div as u8,
    })
}

fn cp_current(freq: u64) -> u8 {
    if freq < 3_700_000_000 {
        0x1c
    } else {
        0x18
    }
}

fn vco_gain(freq: u64) -> u8 {
    if freq < 3_350_000_000 {
        0xf
    } else if freq < 3_700_000_000 {
        0xc
    } else if freq < 4_050_000_000 {
        0x6
    } else if freq < 4_800_000_000 {
        0x5
    } else if freq < 5_200_000_000 {
        0x7
    } else {
        0x2
    }
}

fn rm_offset(freq: u64) -> u32 {
    let mut offset = freq.saturating_mul(2);
    offset <<= 22;
    offset /= 54_000_000;
    (offset >> 2) as u32
}

#[derive(Clone, Copy)]
struct Lane {
    pre: u8,
    main: u8,
    res: u8,
    term: u8,
}

fn lane_settings(tmds: u64, lane: u8) -> Lane {
    // vc5_hdmi_phy_settings. The 75.000001..=165 MHz row is the 1080p60 row.
    let rows: &[(u64, u64, Lane, Lane)] = &[
        (
            0,
            50_000_000,
            data(0, 0x0a, 0x12, 0),
            clock_lane(0, 0x0a, 0x18, 0),
        ),
        (
            50_000_001,
            75_000_000,
            data(0, 0x09, 0x12, 0),
            clock_lane(0, 0x0c, 0x18, 3),
        ),
        (
            75_000_001,
            165_000_000,
            data(0, 0x09, 0x12, 0),
            clock_lane(0, 0x0c, 0x18, 3),
        ),
        (
            165_000_001,
            250_000_000,
            data(0, 0x0f, 0x12, 1),
            clock_lane(0, 0x0c, 0x18, 3),
        ),
        (
            250_000_001,
            340_000_000,
            data(2, 0x0d, 0x12, 1),
            clock_lane(0, 0x0c, 0x18, 0xf),
        ),
        (
            340_000_001,
            450_000_000,
            data(0, 0x1b, 0x12, 0xf),
            clock_lane(0, 0x0a, 0x12, 0xf),
        ),
        (
            450_000_001,
            600_000_000,
            data(0, 0x1c, 0x12, 0xf),
            clock_lane(0, 0x0b, 0x13, 0xf),
        ),
    ];
    let mut chosen = rows[rows.len() - 1];
    for row in rows {
        if tmds >= row.0 && tmds <= row.1 {
            chosen = *row;
            break;
        }
    }
    if lane == 3 {
        chosen.3
    } else {
        chosen.2
    }
}

fn data(pre: u8, main: u8, res: u8, term: u8) -> Lane {
    Lane {
        pre,
        main,
        res,
        term,
    }
}

fn clock_lane(pre: u8, main: u8, res: u8, term: u8) -> Lane {
    Lane {
        pre,
        main,
        res,
        term,
    }
}

fn field(value: u8, shift: u32) -> u32 {
    u32::from(value) << shift
}

fn ctl0(c0: Lane, c1: Lane, c2: Lane, ck: Lane) -> u32 {
    field(c2.pre, 29)
        | field(c2.main, 24)
        | field(c1.pre, 21)
        | field(c1.main, 16)
        | field(c0.pre, 13)
        | field(c0.main, 8)
        | field(ck.pre, 5)
        | field(ck.main, 0)
}

fn ctl1_set(c0: Lane, c1: Lane, c2: Lane, ck: Lane) -> u32 {
    field(c2.res, 15) | field(c1.res, 10) | field(c0.res, 5) | field(ck.res, 0)
}

fn ctl2(c0: Lane, c1: Lane, c2: Lane, ck: Lane, gain: u8) -> u32 {
    field(gain, 16) | field(c2.term, 12) | field(c1.term, 8) | field(c0.term, 4) | field(ck.term, 0)
}

struct Builder {
    writes: [Write; MAX],
    len: usize,
}

impl Builder {
    fn new() -> Self {
        Self {
            writes: [Write {
                block: Clock,
                op: Op::Write,
                offset: 0,
                value: 0,
                mask: 0,
                cite: "",
            }; MAX],
            len: 0,
        }
    }

    fn push(
        &mut self,
        block: Block,
        offset: u16,
        value: u32,
        mask: u32,
        op: Op,
        cite: &'static str,
    ) -> Option<()> {
        if self.len >= MAX {
            return None;
        }
        self.writes[self.len] = Write {
            block,
            op,
            offset,
            value,
            mask,
            cite,
        };
        self.len += 1;
        Some(())
    }

    fn finish(self) -> Option<Plan> {
        Some(Plan {
            writes: self.writes,
            len: self.len,
        })
    }
}

fn crc_byte(mut crc: u32, byte: u8) -> u32 {
    crc ^= u32::from(byte);
    let mut i = 0;
    while i < 8 {
        let mask = (crc & 1).wrapping_neg();
        crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        i += 1;
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hardware effect of one PHY init op. Kernel `Modify { clear: 0 }` is
    /// the plan's `Op::Or` (`cur | set`, mask equal to that set). A kernel
    /// write is a full replace, so its comparable mask is all-ones.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Step {
        bank: u8,
        off: u16,
        kind: u8,
        value: u32,
        mask: u32,
    }

    const WRITE: u8 = 1;
    const OR: u8 = 2;
    const RMW: u8 = 3;
    const PHY: u8 = 0;
    const RM: u8 = 1;

    impl core::fmt::Debug for Step {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            let bank = if self.bank == PHY { "phy" } else { "rm" };
            let kind = match self.kind {
                WRITE => "write",
                OR => "or",
                _ => "rmw",
            };
            write!(
                f,
                "{kind} {bank}+{:#06x} value={:#010x} mask={:#010x}",
                self.off, self.value, self.mask
            )
        }
    }

    #[derive(Clone, Copy)]
    struct Seq {
        steps: [Step; 24],
        len: usize,
    }

    impl Seq {
        fn steps(&self) -> &[Step] {
            &self.steps[..self.len]
        }
    }

    fn blank_seq() -> Seq {
        Seq {
            steps: [Step {
                bank: 0,
                off: 0,
                kind: 0,
                value: 0,
                mask: 0,
            }; 24],
            len: 0,
        }
    }

    /// `phy_only` keeps Phy and Rm writes and skips the rest of a modeset.
    fn from_writes(writes: &[Write], phy_only: bool) -> Seq {
        let mut out = blank_seq();
        for write in writes {
            let bank = match write.block {
                Block::Phy => PHY,
                Block::Rm => RM,
                _ if phy_only => continue,
                other => panic!("phy sequence pushed {other:?}"),
            };
            let (kind, value, mask) = match write.op {
                Op::Write => (WRITE, write.value, write.mask),
                Op::Or => (OR, write.value, write.mask),
                Op::Rmw => (RMW, write.value, write.mask),
            };
            out.steps[out.len] = Step {
                bank,
                off: write.offset,
                kind,
                value,
                mask,
            };
            out.len += 1;
        }
        out
    }

    fn init_seq(tmds: u64, lanes: [u8; 4]) -> Option<Seq> {
        let built = phy_init(tmds, lanes)?;
        Some(from_writes(built.writes(), false))
    }

    /// `phy`, the helper `plan` pushes. Key 2 writes that list.
    fn native_seq(tmds: u64) -> Option<Seq> {
        let mut b = Builder::new();
        phy(&mut b, tmds)?;
        Some(from_writes(&b.writes[..b.len], false))
    }

    fn plan_phy_seq(khz: u32) -> Option<Seq> {
        let input = Input {
            timing: Timing {
                clock_khz: khz,
                h_active: 1920,
                h_front: 88,
                h_sync: 44,
                h_back: 148,
                v_active: 1080,
                v_front: 4,
                v_sync: 5,
                v_back: 36,
                hsync_pos: true,
                vsync_pos: true,
                interlace: false,
            },
            hdmi: true,
            limited_range: true,
            fb_addr: 0,
        };
        let built = plan(&input)?;
        Some(from_writes(built.writes(), true))
    }

    fn assert_same(tmds: u64, kernel: Option<&Seq>, native: Option<&Seq>, which: &str) {
        match (kernel, native) {
            (None, None) => {}
            (Some(k), Some(n)) => {
                if k.len != n.len {
                    panic!(
                        "{which} at {tmds} Hz: left len {} right len {}",
                        k.len, n.len
                    );
                }
                for i in 0..k.len {
                    if k.steps[i] != n.steps[i] {
                        panic!(
                            "{which} at {tmds} Hz op {i}\n  left {:?}\n  right {:?}",
                            k.steps[i], n.steps[i]
                        );
                    }
                }
            }
            (Some(k), None) => {
                panic!(
                    "{which} at {tmds} Hz: left produced {} ops, right rejected",
                    k.len
                )
            }
            (None, Some(n)) => {
                panic!(
                    "{which} at {tmds} Hz: right produced {} ops, left rejected",
                    n.len
                )
            }
        }
    }

    fn lane_offset(off: u16) -> bool {
        matches!(off, 0x008 | 0x00c | 0x010 | 0x04c)
    }

    fn field(word: u32, shift: u32, width: u32) -> u32 {
        (word >> shift) & ((1u32 << width) - 1)
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct Chan {
        pre: u32,
        main: u32,
        res: u32,
        term: u32,
    }

    struct Packed {
        c0: Chan,
        c1: Chan,
        c2: Chan,
        ck: Chan,
        gain: u32,
        swap: u32,
    }

    fn packed(seq: &Seq) -> Packed {
        let mut ctl0 = None;
        let mut ctl1 = None;
        let mut ctl2 = None;
        let mut swap = None;
        for step in seq.steps() {
            match (step.off, step.kind) {
                (0x008, WRITE) => ctl0 = Some(step.value),
                (0x00c, OR) => ctl1 = Some(step.value),
                (0x010, WRITE) => ctl2 = Some(step.value),
                (0x04c, WRITE) => swap = Some(step.value),
                _ => {}
            }
        }
        let ctl0 = ctl0.expect("PHY_CTL_0");
        let ctl1 = ctl1.expect("PHY_CTL_1");
        let ctl2 = ctl2.expect("PHY_CTL_2");
        let chan = |main_at, pre_at, res_at, term_at| Chan {
            pre: field(ctl0, pre_at, 3),
            main: field(ctl0, main_at, 5),
            res: field(ctl1, res_at, 5),
            term: field(ctl2, term_at, 4),
        };
        Packed {
            ck: chan(0, 5, 0, 0),
            c0: chan(8, 13, 5, 4),
            c1: chan(16, 21, 10, 8),
            c2: chan(24, 29, 15, 12),
            gain: ctl2 >> 16,
            swap: swap.expect("CHANNEL_SWAP"),
        }
    }

    /// HDMI0 uses lanes `{0, 1, 2, CK}`. The native plan hardcodes HDMI1
    /// `{1, 0, CK, 2}`. Data lanes in a row are one setting, so HDMI0 is
    /// that same row with the clock lane in `ck` instead of `c2`.
    fn assert_hdmi0_is_hdmi1_lane_remap(tmds: u64) {
        let hdmi0 = init_seq(tmds, crate::kernel_phy::HDMI0_LANES);
        let hdmi1 = init_seq(tmds, crate::kernel_phy::HDMI1_LANES);
        let (Some(hdmi0), Some(hdmi1)) = (hdmi0, hdmi1) else {
            assert!(
                hdmi0.is_none() && hdmi1.is_none(),
                "reject mismatch at {tmds}"
            );
            return;
        };
        if hdmi0.len != hdmi1.len {
            panic!(
                "HDMI0 len {} vs HDMI1 len {} at {tmds} Hz",
                hdmi0.len, hdmi1.len
            );
        }
        for i in 0..hdmi0.len {
            let a = hdmi0.steps[i];
            let b = hdmi1.steps[i];
            if a.bank != b.bank || a.off != b.off || a.kind != b.kind {
                panic!("HDMI0 op shape {i} at {tmds} Hz\n  hdmi0 {a:?}\n  hdmi1 {b:?}");
            }
            if !lane_offset(a.off) && (a.value != b.value || a.mask != b.mask) {
                panic!("HDMI0 non-lane op {i} at {tmds} Hz\n  hdmi0 {a:?}\n  hdmi1/native {b:?}");
            }
        }
        let p0 = packed(&hdmi0);
        let p1 = packed(&hdmi1);
        if p0.swap != 0x3210 || p1.swap != 0x2301 {
            panic!(
                "channel swap at {tmds} Hz: HDMI0 {:#x} HDMI1 {:#x}",
                p0.swap, p1.swap
            );
        }
        if p0.gain != p1.gain
            || p0.c0 != p1.c0
            || p0.c1 != p1.c1
            || p0.c2 != p1.ck
            || p0.ck != p1.c2
        {
            panic!(
                "HDMI0 lane remap at {tmds} Hz\n  hdmi0 c0={:?} c1={:?} c2={:?} ck={:?} gain={:#x}\n  hdmi1 c0={:?} c1={:?} c2={:?} ck={:?} gain={:#x}",
                p0.c0, p0.c1, p0.c2, p0.ck, p0.gain, p1.c0, p1.c1, p1.c2, p1.ck, p1.gain
            );
        }
        if p0.c0 != p0.c1 || p0.c0 != p0.c2 {
            panic!(
                "HDMI0 data lanes diverge at {tmds} Hz: {:?} {:?} {:?}",
                p0.c0, p0.c1, p0.c2
            );
        }
    }

    fn check_clock(tmds: u64) {
        let kernel = init_seq(tmds, crate::kernel_phy::HDMI1_LANES);
        let native = native_seq(tmds);
        assert_same(tmds, kernel.as_ref(), native.as_ref(), "HDMI1 phy()");
        assert_hdmi0_is_hdmi1_lane_remap(tmds);
    }

    #[test]
    fn phy_sequences_match_for_every_kernel_clock() {
        // Warm path: `phy_init` with the kernel lane maps, at firmware
        // `clock_khz` * 1000 or the pixel clock in Hz. Key 2: `plan` /
        // `phy` on HDMI1, at an EDID clock (a multiple of 10 kHz).
        let mut accepted = 0u32;
        let mut rejected = 0u32;
        let mut hz = 0u64;
        while hz <= 650_000_000 {
            let kernel = init_seq(hz, crate::kernel_phy::HDMI1_LANES);
            if kernel.is_some() {
                accepted += 1;
            } else {
                rejected += 1;
            }
            check_clock(hz);
            hz += 1_000;
        }
        let mut hz = 1u64;
        while hz < 2_000_000 {
            check_clock(hz);
            hz += 1;
        }
        // One 100 kHz window in each lane-table row, at 1 Hz, so an
        // `rm_offset` typo is not hidden by the 1 kHz stride.
        let windows = [
            25_000_000u64,
            60_000_000,
            148_500_000,
            200_000_000,
            300_000_000,
            400_000_000,
            500_000_000,
        ];
        for start in windows {
            let mut hz = start;
            while hz < start + 100_000 {
                check_clock(hz);
                hz += 1;
            }
        }
        // Table edges, the 340 MHz word-select edge, and the VCO
        // divider / gain / charge-pump / sel thresholds for every divider.
        let edges = [
            0u64,
            50_000_000,
            50_000_001,
            75_000_000,
            75_000_001,
            165_000_000,
            165_000_001,
            250_000_000,
            250_000_001,
            339_999_999,
            340_000_000,
            340_000_001,
            450_000_000,
            450_000_001,
            600_000_000,
            600_000_001,
            1_176_470,
            1_176_471,
        ];
        for edge in edges {
            check_clock(edge);
        }
        let thresholds = [
            3_000_000_000u64,
            3_350_000_000,
            3_700_000_000,
            4_050_000_000,
            4_500_000_000,
            4_800_000_000,
            5_200_000_000,
        ];
        let mut div = 1u64;
        while div <= 255 {
            for threshold in thresholds {
                let denom = div * 10;
                let clock = threshold / denom;
                check_clock(clock);
                check_clock(clock.saturating_add(1));
                if clock > 0 {
                    check_clock(clock - 1);
                }
            }
            div += 1;
        }
        // CEA / firmware clocks the two boot paths actually program,
        // checked through `plan` (what key 2 writes) as well as `phy`.
        let modes_khz = [
            25_170u32, 25_180, 25_200, 27_000, 27_027, 54_000, 59_340, 59_400, 74_176, 74_250,
            108_000, 148_352, 148_500, 162_000, 165_000, 198_000, 241_500, 296_703, 297_000,
            593_407, 594_000,
        ];
        for khz in modes_khz {
            let tmds = u64::from(khz) * 1_000;
            let from_plan = plan_phy_seq(khz);
            let direct = native_seq(tmds);
            assert_same(tmds, from_plan.as_ref(), direct.as_ref(), "plan() vs phy()");
            check_clock(tmds);
        }
        // EDID clocks are multiples of 10 kHz. Compare the plan's PHY
        // writes, not only the private helper.
        let mut khz = 10_000u32;
        while khz <= 600_000 {
            let tmds = u64::from(khz) * 1_000;
            let from_plan = plan_phy_seq(khz);
            let kernel = init_seq(tmds, crate::kernel_phy::HDMI1_LANES);
            assert_same(tmds, kernel.as_ref(), from_plan.as_ref(), "HDMI1 plan()");
            khz += 10;
        }
        assert!(rejected > 0, "no clock was rejected");
        assert!(accepted > 1000, "sweep did not accept clocks");
    }

    #[test]
    fn vco_for_148_5_mhz() {
        let v = vco_freq(148_500_000).unwrap();
        assert_eq!(v.freq, 4_455_000_000);
        assert_eq!(v.sel, 0);
        assert_eq!(v.div, 3);
        assert_eq!(cp_current(v.freq), 0x18);
        assert_eq!(vco_gain(v.freq), 0x5);
        assert_eq!(rm_offset(v.freq), 0x0a50_0000);
    }

    #[test]
    fn zero_clock_and_a_bad_lane_are_rejected() {
        assert!(vco_freq(0).is_none());
        assert!(phy_init(0, crate::kernel_phy::HDMI0_LANES).is_none());
        assert!(phy_init(148_500_000, [0, 1, 2, 4]).is_none());
    }

    #[test]
    fn hdmi0_reset_and_lane_words() {
        let seq = phy_init(148_500_000, crate::kernel_phy::HDMI0_LANES).unwrap();
        let ops = seq.writes();
        assert!(matches!(
            ops[0],
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x000,
                value: 0x0f,
                ..
            }
        ));
        assert!(matches!(
            ops[1],
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x004,
                value: 0x400,
                ..
            }
        ));
        assert!(matches!(
            ops[2],
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x004,
                value: 0x10,
                ..
            }
        ));
        assert!(ops.iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x05c,
                value: 0x0e14_e147,
                ..
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x01c,
                value: 0x2060,
                ..
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x044,
                value: 0,
                ..
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            Write {
                block: Block::Rm,
                op: Op::Write,
                offset: 0x018,
                value: 0x8a50_0000,
                ..
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x008,
                value: 0x0909_090c,
                ..
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x04c,
                value: 0x3210,
                ..
            }
        )));
        let last = ops[ops.len() - 1];
        assert!(matches!(
            last,
            Write {
                block: Block::Phy,
                op: Op::Or,
                offset: 0x000,
                value: 0x30,
                mask: 0x30,
                ..
            }
        ));
    }

    #[test]
    fn hdmi1_swaps_clock_lane() {
        let seq = phy_init(148_500_000, crate::kernel_phy::HDMI1_LANES).unwrap();
        assert!(seq.writes().iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x008,
                value: 0x0c09_0909,
                ..
            }
        )));
        assert!(seq.writes().iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x04c,
                value: 0x2301,
                ..
            }
        )));
    }

    #[test]
    fn word_sel_at_340_mhz() {
        let seq = phy_init(340_000_000, crate::kernel_phy::HDMI0_LANES).unwrap();
        assert!(seq.writes().iter().any(|op| matches!(
            op,
            Write {
                block: Block::Phy,
                op: Op::Write,
                offset: 0x044,
                value: 3,
                ..
            }
        )));
    }

    fn hdmi_1080p() -> Input {
        Input {
            timing: Timing {
                clock_khz: 148_500,
                h_active: 1920,
                h_front: 88,
                h_sync: 44,
                h_back: 148,
                v_active: 1080,
                v_front: 4,
                v_sync: 5,
                v_back: 36,
                hsync_pos: true,
                vsync_pos: true,
                interlace: false,
            },
            hdmi: true,
            limited_range: true,
            fb_addr: 0x1111_0000,
        }
    }

    fn built() -> Plan {
        plan(&hdmi_1080p()).expect("1080p plan")
    }

    #[test]
    fn rejects_odd_horizontal_and_a_zero_clock() {
        let mut input = hdmi_1080p();
        input.timing.clock_khz = 0;
        assert!(plan(&input).is_none());
        input = hdmi_1080p();
        input.timing.h_front = 87;
        assert!(plan(&input).is_none());
    }

    #[test]
    fn hsm_floor_and_one_percent() {
        assert_eq!(hsm_rate(0), HSM_MIN_HZ);
        assert_eq!(hsm_rate(100_000_000), HSM_MIN_HZ);
        assert_eq!(hsm_rate(148_500_000), 149_985_000);
    }

    #[test]
    fn bvb_buckets_match_linux() {
        assert_eq!(bvb_rate(148_500_000), 75_000_000);
        assert_eq!(bvb_rate(148_500_001), 150_000_000);
        assert_eq!(bvb_rate(297_000_000), 150_000_000);
        assert_eq!(bvb_rate(297_000_001), 300_000_000);
    }

    #[test]
    fn clocks_match_the_capture_rates() {
        // clk_summary: fw-clk-m2mc 149985000 and fw-clk-pixel-bvb 75000000
        // on fef05700.hdmi. The 15 kHz gap is tmds/100*101, not firmware rounding.
        let plan = built();
        assert_eq!(plan.folded(Clock, CLOCK_M2MC), Some(149_985_000));
        assert_eq!(plan.folded(Clock, CLOCK_PIXEL_BVB), Some(75_000_000));
        assert!(plan
            .writes()
            .iter()
            .all(|w| w.block != Clock || w.offset != 9));
    }

    #[test]
    fn timing_and_pixelvalve_match_the_capture() {
        // hdmi1_regs and crtc4_regs from the Linux capture, 1920x1080@60.
        let plan = built();
        assert_eq!(plan.folded(Hdmi, 0x00e4), Some(0x0058_c780));
        assert_eq!(plan.folded(Hdmi, 0x00e8), Some(0x0094_002c));
        assert_eq!(plan.folded(Hdmi, 0x00ec), Some(0x0504_0438));
        assert_eq!(plan.folded(Hdmi, 0x00f4), Some(0x0504_0438));
        assert_eq!(plan.folded(Hdmi, 0x00f0), Some(0x0000_0024));
        assert_eq!(plan.folded(Hdmi, 0x00f8), Some(0x044c_0024));
        assert_eq!(plan.folded(Hdmi, 0x0170), Some(0x0000_0200));
        assert_eq!(plan.folded(Hdmi, 0x017c), Some(0x0000_0010));
        assert_eq!(plan.folded(Hdmi, 0x0100), Some(0));
        assert_eq!(plan.folded(Pv, 0x0c), Some(0x004a_0016));
        assert_eq!(plan.folded(Pv, 0x10), Some(0x002c_03c0));
        assert_eq!(plan.folded(Pv, 0x14), Some(0x0024_0005));
        assert_eq!(plan.folded(Pv, 0x18), Some(0x0004_0438));
        assert_eq!(plan.folded(Pv, 0x04), Some(0x0000_0003));
        assert_eq!(plan.folded(Pv, 0x08), Some(0));
        assert_eq!(plan.folded(Pv, 0x34), Some(0x20));
        // FIFO_CLR (bit 1) is in the programming write and has cleared by
        // the time crtc4_regs is read (capture PV_CONTROL = 0x00107001).
        let pv = plan.folded(Pv, 0x00).unwrap();
        assert_eq!(pv & !0x2, 0x0010_7001);
        assert_eq!(pv & 0x2, 0x2);
    }

    #[test]
    fn phy_matches_the_capture_where_linux_owns_the_bits() {
        let plan = built();
        assert_eq!(plan.folded(Phy, 0x028), Some(0x0000_0300));
        assert_eq!(plan.folded(Phy, 0x01c), Some(0x0000_2060));
        assert_eq!(plan.folded(Phy, 0x020), Some(0x008a_7800));
        assert_eq!(plan.folded(Phy, 0x05c), Some(0x0e14_e147));
        assert_eq!(plan.folded(Phy, 0x014), Some(0x0008_65d8));
        assert_eq!(plan.folded(Phy, 0x008), Some(0x0c09_0909));
        assert_eq!(plan.folded(Phy, 0x010), Some(0x0005_3000));
        assert_eq!(plan.folded(Phy, 0x04c), Some(0x0000_2301));
        assert_eq!(plan.folded(Phy, 0x044), Some(0));
        assert_eq!(plan.folded(Phy, 0x034), Some(1));
        assert_eq!(plan.folded(Rm, 0x018), Some(0x8a50_0000));
        assert_eq!(plan.folded(Phy, 0x000), Some(0x30));
        assert_eq!(plan.folded(Phy, 0x004), Some(0x10));
        // OR-only. The capture has extra prior bits; every bit Linux sets is present.
        // CTL_1 capture 0x000d4a5a, RM_CONTROL 0x000a0910, RM_FORMAT 0x02002710,
        // cal config 1 0x30000000 (upper nibble is outside the cleared mask).
        assert_eq!(
            plan.folded(Phy, 0x00c).unwrap() & 0x000d_4a5a,
            plan.folded(Phy, 0x00c).unwrap()
        );
        assert_eq!(
            0x000d_4a5a & plan.folded(Phy, 0x00c).unwrap(),
            plan.folded(Phy, 0x00c).unwrap()
        );
        assert_eq!(
            0x000a_0910 & plan.folded(Rm, 0x000).unwrap(),
            plan.folded(Rm, 0x000).unwrap()
        );
        assert_eq!(
            0x0200_2710 & plan.folded(Rm, 0x01c).unwrap(),
            plan.folded(Rm, 0x01c).unwrap()
        );
        assert_eq!(plan.folded(Phy, 0x050), Some(0));
        assert_eq!(plan.folded(Phy, 0x054), Some(0));
    }

    #[test]
    fn hvs_and_xrgb_dlist_match_the_capture_format() {
        let plan = built();
        assert_eq!(plan.folded(Hvs, 0x40), Some(0x8780_0438));
        assert_eq!(plan.folded(Hvs, 0x44), Some(0x0100_0000));
        assert_eq!(plan.folded(Hvs, 0x20), Some(u32::from(DLIST_WORD_BASE)));
        // Capture DISPLIST0 is 0x48 (word 72). The plan uses word 54.
        // See DLIST_WORD_BASE.
        let words: Vec<u32> = plan
            .writes()
            .iter()
            .filter(|w| w.block == Dlist)
            .map(|w| w.value)
            .collect();
        assert_eq!(words.len(), 9);
        // Same control word as the capture's RGB565 list, with format 7
        // instead of 4. Capture word 72 is 0x4800d804.
        assert_eq!(words[0], 0x4800_d807);
        assert_eq!(words[0] & !0x1f, 0x4800_d804 & !0x1f);
        assert_eq!(words[1], 0);
        assert_eq!(words[2], 0x4000_fff0);
        assert_eq!(words[3], 0x0438_0780);
        // Context words are the Linux placeholder. The HVS overwrites them;
        // the capture shows 0x03500000 and 0xcf31b000.
        assert_eq!(words[4], 0xc0c0_c0c0);
        assert_eq!(words[5], 0x1111_0000);
        assert_eq!(words[6], 0xc0c0_c0c0);
        // Capture pitch 0xf00 is RGB565 (1920*2). The plan is XRGB (1920*4).
        assert_eq!(words[7], 1920 * 4);
        assert_eq!(words[8], 0x8000_0000);

        let rgb565 = unity_dlist(4, 1920 * 2, 0xcf00_0000, hdmi_1080p().timing);
        assert_eq!(rgb565[0], 0x4800_d804);
        assert_eq!(rgb565[1], 0);
        assert_eq!(rgb565[2], 0x4000_fff0);
        assert_eq!(rgb565[3], 0x0438_0780);
        assert_eq!(rgb565[7], 0x0000_0f00);
        assert_eq!(rgb565[8], 0x8000_0000);
    }

    #[test]
    fn csc_scheduler_and_packets_for_limited_hdmi() {
        let plan = built();
        assert_eq!(plan.folded(Csc, 0x004), Some(0x0000_1b80));
        assert_eq!(plan.folded(Csc, 0x008), Some(0x0400_0000));
        assert_eq!(plan.folded(Csc, 0x00c), Some(0x1b80_0000));
        assert_eq!(plan.folded(Csc, 0x010), Some(0x0400_0000));
        assert_eq!(plan.folded(Csc, 0x014), Some(0));
        assert_eq!(plan.folded(Csc, 0x018), Some(0x0400_1b80));
        assert_eq!(plan.folded(Csc, 0x000), Some(0x7));
        assert_eq!(plan.folded(Dvp, 0x00f0), Some(0x0035_4021));
        assert_eq!(plan.folded(Dvp, 0x00ec), Some(0));
        // Capture scheduler 0x000cb00b has MODE_HDMI and MANUAL_FORMAT.
        // Bit 5 (IGNORE_VSYNC_PREDICTS) is written and is not in that readback.
        // Bit 1 is HDMI_ACTIVE, which the hardware sets.
        let sched = plan.folded(Hdmi, 0x00e0).unwrap();
        assert_eq!(sched & ((1 << 15) | 1), (1 << 15) | 1);
        assert_ne!(0x000c_b00b & (1 << 5), 1 << 5);
        assert_eq!(sched & (1 << 5), 1 << 5);
        // Capture RAM_PACKET_CONFIG is 0x0001000c: enable plus AVI and SPD.
        assert_eq!(plan.folded(Hdmi, 0x00bc), Some(0x0001_000c));
        // VID_CTL capture is 0xc0000000. Bits 29, 23, and 16 are in the
        // programming write (frame-counter reset, clear-RGB, blank insert)
        // and are not set in the steady-state readback.
        let vid = plan.folded(Hd, 0x0048).unwrap();
        assert_eq!(vid & 0xc000_0000, 0xc000_0000);
        assert_eq!(vid & ((1 << 28) | (1 << 27)), 0);
        // FIFO capture 0x4041 is master | RECENTER | RECENTER_DONE.
        // DONE (bit 14) is status. The last write is master | RECENTER.
        assert_eq!(plan.folded(Hdmi, 0x0074), Some(0x41));
        // GCP enable. Capture 0x80000003 keeps two low bits Linux does not set.
        assert_eq!(plan.folded(Hdmi, 0x0178).unwrap() & (1 << 31), 1 << 31);
    }

    #[test]
    fn dvi_skips_hdmi_packets() {
        let mut input = hdmi_1080p();
        input.hdmi = false;
        input.limited_range = false;
        let plan = plan(&input).unwrap();
        assert_eq!(plan.folded(Hdmi, 0x00e0).unwrap() & 1, 0);
        assert_eq!(plan.folded(Hdmi, 0x00bc), Some(1 << 16));
        assert_eq!(plan.folded(Csc, 0x004), Some(0x2000));
    }

    #[test]
    fn every_write_is_cited_and_the_hash_is_stable() {
        let plan = built();
        assert!(plan.len() > 40);
        assert!(plan.len() < MAX);
        assert!(plan.writes().iter().all(|w| !w.cite.is_empty()));
        assert_eq!(plan.crc32(), 0xc893_1e8a);
        assert_eq!(plan.len(), 89);
        assert!(!plan.is_empty());
        // Stage 1 logs this hash: the same mode with no framebuffer yet.
        let mut unallocated = hdmi_1080p();
        unallocated.fb_addr = 0;
        let logged = super::plan(&unallocated).unwrap();
        assert_eq!(logged.len(), 89);
        assert_eq!(logged.crc32(), 0x9137_32d4);
        assert!(plan.count(Phy) > 0);
        assert!(plan.count(Rm) > 0);
        assert!(plan.count(Hdmi) > 0);
        assert!(plan.count(Pv) > 0);
        assert!(plan.count(Hvs) > 0);
        assert_eq!(plan.count(Dlist), 9);
        assert_eq!(plan.count(Clock), 2);
    }

    #[test]
    fn scanout_extension_matches_the_capture_and_keeps_the_stage1_hash() {
        assert_eq!(dispctrl_value(), 0xaa0c_000e);
        assert_eq!(dispctrl_value() & dispctrl_mask(), dispctrl_value());
        assert_eq!(dispbase2(), 0x3000_0000);
        assert_eq!(dispbase1(), 0x6010_3010);
        assert_eq!(dispbase0(), 0xad80_6020);
        assert_eq!(core_hz(148_500_000), 200_000_000);
        assert_eq!(core_hz(200_000_000), 200_000_000);
        assert_eq!(core_hz(297_000_000), 297_000_000);
        assert_eq!(core_hz(600_000_000), 500_000_000);
        assert_eq!(CLOCK_CORE, 4);
        assert_eq!(core_raise(0, 200_000_000), Some(200_000_000));
        assert_eq!(core_raise(100_000_000, 200_000_000), Some(200_000_000));
        assert_eq!(core_raise(200_000_000, 200_000_000), None);
        assert_eq!(core_raise(500_000_000, 200_000_000), None);
        assert_eq!(core_raise(250_000_000, 400_000_000), Some(400_000_000));
        assert_eq!(core_raise(400_000_000, 0), None);
        let raised = core_raise(150_000_000, 200_000_000).unwrap();
        assert!(raised >= 150_000_000);

        let mut bare = hdmi_1080p();
        bare.fb_addr = 0;
        assert_eq!(plan(&bare).unwrap().crc32(), 0x9137_32d4);

        let mut scan = plan(&hdmi_1080p()).unwrap();
        let before = scan.crc32();
        assert!(scan.extend_scanout(148_500_000));
        assert_ne!(scan.crc32(), before);
        assert_eq!(scan.folded(Clock, CLOCK_CORE), Some(200_000_000));
        assert_eq!(scan.folded(Hvs, 0x0000), Some(0xaa0c_000e));
        assert_eq!(scan.folded(Hvs, 0x000c), Some(0));
        assert_eq!(scan.folded(Hvs, 0x0018), Some(0xc000_0000));
        assert_eq!(scan.folded(Hvs, 0x0014), Some(0));
        assert_eq!(scan.folded(Hvs, 0x006c), Some(0x3000_0000));
        assert_eq!(scan.folded(Hvs, 0x005c), Some(0x6010_3010));
        assert_eq!(scan.folded(Hvs, 0x004c), Some(0xad80_6020));
        assert_eq!(scan.folded(Hdmi, HDMI_SCRAMBLER), Some(0));
        let end = scan
            .writes()
            .iter()
            .filter(|w| w.block == Dlist)
            .map(|w| w.value)
            .last();
        assert_eq!(end, Some(0x8000_0000));
        assert!(!scan.extend_scanout(0));

        let mut fast = plan(&hdmi_1080p()).unwrap();
        assert!(fast.extend_scanout(400_000_000));
        assert_eq!(fast.folded(Hdmi, HDMI_SCRAMBLER), Some(1));
        assert_eq!(fast.folded(Clock, CLOCK_CORE), Some(400_000_000));

        // Prior bits outside the mask survive, which is the Linux read-modify.
        let prior = 0xffff_ffffu32;
        let kept = (prior & !dispctrl_mask()) | dispctrl_value();
        assert_eq!(kept & dispctrl_mask(), dispctrl_value());
        assert_ne!(kept, dispctrl_value());
    }
}
