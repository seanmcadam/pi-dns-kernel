//! How a [`crate::hdmi_native_plan::Plan`] is issued on HDMI1.
//!
//! Nothing here touches hardware. The kernel supplies the mailbox and
//! the MMIO, in the order [`apply_items`] returns.

use crate::hdmi_native_plan::{Block, Op, Plan, CLOCK_CORE, DLIST_WORD_BASE, HDMI_SCRAMBLER};

/// Bytes in one HVS5 display-list SRAM (`SCALER_DLIST_SIZE` / 4).
/// `rpi-6.12.y` `vc4_regs.h`.
pub const DLIST_WORDS: u32 = 0x4000 / 4;

/// Word a fresh Linux drm_mm gives the first plane. See [`dlist_base`].
pub const DLIST_LINUX: u16 = DLIST_WORD_BASE;

/// `SCALER_DISPCTRL` bit 31. The other bits of that register stay as they
/// are: the capture word `0xaa0c000e` is a read-modify of IRQ and mux state.
pub const HVS_ENABLE: u32 = 1 << 31;

/// `vc4_hdmi_encoder_post_crtc_enable` waits this long for `HDMI_ACTIVE`.
pub const HDMI_ACTIVE_WAIT_MS: u64 = 1000;
/// `vc4_hdmi_recenter_fifo` sleeps this long between the two recenter pairs.
pub const RECENTER_GAP_MS: u64 = 1;
/// Linux then polls `RECENTER_DONE` for 1 ms and only warns. The apply
/// treats a miss as failure, so the bound is wide enough for a slow FIFO
/// and still finite.
pub const RECENTER_WAIT_MS: u64 = 20;

/// First byte after `.block` in `kernel/src/board/pi4/link.ld`.
///
/// The crash slot is physical `0x0200_0000` (8 KiB). The block table is
/// physical `0x0400_0000` for 32 MiB and ends at this address. Both sit
/// below the GPU split, which the firmware takes from the top of RAM.
/// The scanout is the next reserved object, not a hole inside either one.
/// The hash pool starts at the first byte after this scanout
/// (`0x0680_0000`) and is not part of the framebuffer.
pub const FB_PHYS: u64 = 0x0600_0000;
/// Four 2 MiB blocks. `mmu::map_framebuffer` retargets whole 2 MiB blocks
/// to non-cacheable, and one 1920x1080 XRGB frame is 8,294,400 bytes.
pub const FB_REGION: u64 = 8 << 20;
/// XRGB8888.
pub const XRGB_BPP: u32 = 4;
/// Pi 4 uncached VideoCore alias of the low 1 GiB. The HVS DMA address is
/// the ARM physical address with these bits set (`fb_con` bus alias).
pub const BUS_ALIAS: u64 = 0xC000_0000;

const LINE: usize = 80;

/// `SCALER_DISPSTAT` mode field. Linux treats INIT and RUN as scanning.
pub const DISPSTAT_MODE_SHIFT: u32 = 30;
pub const DISPSTAT_MODE_INIT: u32 = 1;
pub const DISPSTAT_MODE_RUN: u32 = 2;
/// Low 12 bits of `SCALER_DISPSTAT0`. That field is the line counter.
pub const DISPSTAT_LINE_MASK: u32 = 0xfff;
/// Console word `/status` prints as `up`. Same value as the kernel's
/// active-output state. Nothing else in this crate invents a mode.
pub const HDMI_STATE_UP: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DlistProbe {
    /// `SCALER_DISPLIST0`.
    pub displist: u32,
    /// `SCALER_DISPSTAT0` mode is INIT or RUN.
    pub scanning: bool,
}

/// Display-list word for this apply.
///
/// Linux's allocator (`vc4_hvs.c`) starts at word 32 and inserts two
/// 11-word filter kernels, so the next node is word 54. The capture's
/// `hvs_dlist_allocs` is:
///
/// ```text
/// node [00000020 + 0000000b]
/// node [0000002b + 0000000b]
/// node [00000048 + 00000009]
/// ```
///
/// Word 72 (`0x48`) is that third node. Words 54..71 are not allocated
/// and are not stale: an earlier 18-word node was freed and drm_mm did
/// not slide the live plane back. A channel that is not scanning
/// (the warm handover, where the firmware left HDMI1 down) therefore
/// uses 54. A channel that is already scanning a slot at or past 54
/// keeps that slot, so the installed pointer is the one the hardware
/// is on.
pub fn dlist_base(probe: DlistProbe) -> u16 {
    let start = probe.displist;
    let end = start.saturating_add(9);
    let in_range =
        start >= u32::from(DLIST_LINUX) && end <= DLIST_WORDS && start <= u32::from(u16::MAX);
    if probe.scanning && in_range {
        start as u16
    } else {
        DLIST_LINUX
    }
}

/// `Some(updated)` when bit 31 is clear. Already enabled, and the fault
/// word `0xffffffff`, are left alone.
pub fn hvs_global_enable(current: u32) -> Option<u32> {
    if current == 0xffff_ffff || current & HVS_ENABLE != 0 {
        None
    } else {
        Some(current | HVS_ENABLE)
    }
}

pub fn pitch_bytes(width: u32) -> Option<u32> {
    width.checked_mul(XRGB_BPP)
}

pub fn frame_bytes(width: u32, height: u32) -> Option<u64> {
    let pitch = u64::from(pitch_bytes(width)?);
    pitch.checked_mul(u64::from(height))
}

/// Page-rounded frame size, when it fits in [`FB_REGION`].
pub fn map_bytes(width: u32, height: u32) -> Option<u64> {
    let bytes = frame_bytes(width, height)?;
    let rounded = (bytes + 4095) & !4095;
    if rounded == 0 || rounded > FB_REGION {
        None
    } else {
        Some(rounded)
    }
}

/// HVS DMA address for a physical page in the low 1 GiB.
pub fn hvs_bus(phys: u64) -> Option<u32> {
    if phys >= 1 << 30 || !phys.is_multiple_of(4096) {
        return None;
    }
    u32::try_from(phys | BUS_ALIAS).ok()
}

/// One plan write, in the order the kernel should issue it.
///
/// The HVS core clock is first. `vc4_hvs_bind` enables it before
/// `vc4_hvs_hw_init` and `vc4_hvs_cob_init`, and a register write in that
/// clock domain does not start the channel while the clock reads as zero.
/// Linux `vc4_crtc_atomic_enable` then runs HVS channel setup, then
/// `pre_crtc_configure` (HDMI clocks, scrambler, PHY, timings), then the
/// pixel valve, then `pre_crtc_enable` (CSC and the FIFO master), then
/// `post_crtc_enable`. The plane words are copied in
/// `vc4_hvs_atomic_flush`, which returns before the function does.
/// This kernel polls `HDMI_ACTIVE` for up to a second, so the words are
/// stored before the valve is enabled. `SCALER_DISPBKGND_FILL` stays
/// last, which is where the flush ORs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum ApplyStep {
    /// Firmware clock 4, before any HVS MMIO.
    Core = 0,
    /// `vc4_hvs_hw_init`, the PV4 mux, and `vc4_hvs_cob_init`.
    HvsBind = 1,
    Dlist = 2,
    HvsEarly = 3,
    Clock = 4,
    /// Scrambler enable bit. After the HSM clock, before the PHY.
    Scram = 5,
    Resume = 6,
    Phy = 7,
    Timing = 8,
    Pv = 9,
    PvEn = 10,
    Csc = 11,
    PvViden = 12,
    Vid = 13,
    Mode = 14,
    Packet = 15,
    RecenterHi = 16,
    RecenterLo = 17,
    Fill = 18,
}

impl ApplyStep {
    pub fn name(self) -> &'static str {
        match self {
            ApplyStep::Core => "core",
            ApplyStep::HvsBind => "bind",
            ApplyStep::Dlist => "dlist",
            ApplyStep::HvsEarly => "hvs",
            ApplyStep::Clock => "clock",
            ApplyStep::Scram => "scram",
            ApplyStep::Resume => "resume",
            ApplyStep::Phy => "phy",
            ApplyStep::Timing => "timing",
            ApplyStep::Pv => "pv",
            ApplyStep::PvEn => "pven",
            ApplyStep::Csc => "csc",
            ApplyStep::PvViden => "viden",
            ApplyStep::Vid => "vid",
            ApplyStep::Mode => "mode",
            ApplyStep::Packet => "pkt",
            ApplyStep::RecenterHi | ApplyStep::RecenterLo => "fifo",
            ApplyStep::Fill => "fill",
        }
    }
}

const APPLY_MAX: usize = 112;

pub struct ApplySeq {
    items: [(ApplyStep, u16); APPLY_MAX],
    len: usize,
}

impl ApplySeq {
    // Clippy asks for `is_empty` beside `len`. The method was unused.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn get(&self, index: usize) -> Option<(ApplyStep, u16)> {
        if index < self.len {
            Some(self.items[index])
        } else {
            None
        }
    }
}

/// `None` when a write does not belong to a step. Every write the plan
/// builder emits for a sane mode classifies.
pub fn apply_items(plan: &Plan) -> Option<ApplySeq> {
    if plan.len() > APPLY_MAX {
        return None;
    }
    let mut items = [(ApplyStep::Dlist, 0u16); APPLY_MAX];
    let mut fifo = 0u8;
    let mut sched = 0u8;
    let mut i = 0usize;
    while i < plan.len() {
        let write = &plan.writes()[i];
        let step = match write.block {
            Block::Dlist => ApplyStep::Dlist,
            Block::Clock if write.offset == CLOCK_CORE => ApplyStep::Core,
            Block::Clock => ApplyStep::Clock,
            Block::Phy | Block::Rm => ApplyStep::Phy,
            Block::Csc => ApplyStep::Csc,
            Block::Hvs if hvs_bind(write.offset) => ApplyStep::HvsBind,
            Block::Hvs if write.offset == 0x44 && write.op == Op::Or => ApplyStep::Fill,
            Block::Hvs => ApplyStep::HvsEarly,
            Block::Hd if write.offset == 0x0000 => ApplyStep::Resume,
            Block::Hd if write.offset == 0x0030 => ApplyStep::Packet,
            Block::Hd if write.offset == 0x0048 => ApplyStep::Vid,
            Block::Dvp if write.offset == 0x00ec || write.offset == 0x00f0 => ApplyStep::Csc,
            Block::Dvp if write.offset == 0x00bc && write.op == Op::Or => ApplyStep::Resume,
            Block::Dvp if write.offset == 0x00bc => ApplyStep::Timing,
            Block::Hdmi if write.offset == 0x00bc && write.op == Op::Write => ApplyStep::Resume,
            Block::Hdmi if write.offset == 0x00bc => ApplyStep::Packet,
            Block::Hdmi if write.offset == HDMI_SCRAMBLER => ApplyStep::Scram,
            Block::Hdmi if write.offset == 0x00e0 => {
                sched = sched.saturating_add(1);
                if sched == 1 {
                    ApplyStep::Timing
                } else {
                    ApplyStep::Mode
                }
            }
            Block::Hdmi if write.offset == 0x0074 => {
                fifo = fifo.saturating_add(1);
                if fifo == 1 {
                    ApplyStep::Csc
                } else if fifo == 2 {
                    ApplyStep::RecenterHi
                } else {
                    ApplyStep::RecenterLo
                }
            }
            Block::Hdmi => ApplyStep::Timing,
            Block::Pv if write.offset == 0x00 && write.op == Op::Or && write.value == 1 => {
                ApplyStep::PvEn
            }
            Block::Pv if write.offset == 0x04 && write.op == Op::Or && write.value == 1 => {
                ApplyStep::PvViden
            }
            Block::Pv => ApplyStep::Pv,
            Block::Hd | Block::Dvp => return None,
        };
        items[i] = (step, i as u16);
        i += 1;
    }
    sort_steps(&mut items[..i]);
    Some(ApplySeq { items, len: i })
}

/// `vc4_hvs_hw_init`, `vc5_hvs_pv_muxing_commit` for pixelvalve output 5,
/// and `vc4_hvs_cob_init`. Not the per-channel registers at `0x20`/`0x40`.
fn hvs_bind(offset: u16) -> bool {
    matches!(
        offset,
        0x0000 | 0x000c | 0x0014 | 0x0018 | 0x004c | 0x005c | 0x006c
    )
}

/// Stable, and small enough that a scan is fine. `sort_by_key` is not in
/// `core` for this crate.
fn sort_steps(items: &mut [(ApplyStep, u16)]) {
    let mut i = 1;
    while i < items.len() {
        let mut j = i;
        while j > 0 && items[j].0 < items[j - 1].0 {
            items.swap(j, j - 1);
            j -= 1;
        }
        i += 1;
    }
}

/// `hdmi native apply ok=<0|1> step=<name> ms=<elapsed>`. At most 80 bytes.
pub fn format_apply(out: &mut [u8], ok: bool, step: &str, ms: u64) -> usize {
    let mut n = push_str(out, 0, "hdmi native apply ok=");
    n = push_str(out, n, if ok { "1" } else { "0" });
    n = push_str(out, n, " step=");
    n = push_str(out, n, step);
    n = push_str(out, n, " ms=");
    push_dec(out, n, ms)
}

/// Gap between the two `DISPSTAT0` reads in one snapshot. A 1080p line is
/// about 15 µs, so 1 ms moves the line counter when the channel is in RUN.
pub const DISPSTAT_GAP_MS: u64 = 1;
/// Second snapshot. The line and frame counters have to move if channel 0
/// is scanning. The main loop waits until this deadline instead of spinning.
pub const SCAN_AGAIN_MS: u64 = 500;
/// Placeholder in the late `/debug` slots until [`SCAN_AGAIN_MS`] has passed.
pub const SCAN_PENDING: &str = "hdmi sc b pending";

/// One hardware snapshot for the scan lines.
#[derive(Clone, Copy)]
pub struct ScanSnap {
    pub dispctrl: u32,
    pub stat_a: u32,
    pub stat_b: u32,
    pub displist: u32,
    pub pv_stat: u32,
    /// `None` when the HSM clock is off and an HDMI read could stall.
    pub sch: Option<u32>,
    pub phy: Option<u32>,
    pub hpd: Option<u32>,
    pub core_hz: u32,
    /// Display-list word 0, the framebuffer pointer, its pitch, and the end marker.
    pub ctl0: u32,
    pub fb: u32,
    pub pitch: u32,
    pub end_marker: u32,
}

/// `hdmi sc <a|b> dc=<hex> ds=<hex>/<hex> dl=<hex>`. At most 80 bytes.
pub fn format_scan_regs(out: &mut [u8], later: bool, snap: &ScanSnap) -> usize {
    let mut n = push_str(out, 0, "hdmi sc ");
    n = push_str(out, n, if later { "b" } else { "a" });
    n = push_str(out, n, " dc=");
    n = push_hex8(out, n, snap.dispctrl);
    n = push_str(out, n, " ds=");
    n = push_hex8(out, n, snap.stat_a);
    n = push_str(out, n, "/");
    n = push_hex8(out, n, snap.stat_b);
    n = push_str(out, n, " dl=");
    push_hex8(out, n, snap.displist)
}

/// `hdmi sc <a|b> pv=<hex> sch=<hex|held> phy=<hex|held> hpd=<hex|held> clk=<dec>`.
/// At most 80 bytes.
pub fn format_scan_link(out: &mut [u8], later: bool, snap: &ScanSnap) -> usize {
    let mut n = push_str(out, 0, "hdmi sc ");
    n = push_str(out, n, if later { "b" } else { "a" });
    n = push_str(out, n, " pv=");
    n = push_hex8(out, n, snap.pv_stat);
    n = push_str(out, n, " sch=");
    n = push_opt_hex(out, n, snap.sch);
    n = push_str(out, n, " phy=");
    n = push_opt_hex(out, n, snap.phy);
    n = push_str(out, n, " hpd=");
    n = push_opt_hex(out, n, snap.hpd);
    n = push_str(out, n, " clk=");
    push_dec(out, n, u64::from(snap.core_hz))
}

/// `hdmi sc dlist fb=<hex> pitch=<dec> w0=<hex> end=<hex>`. At most 80 bytes.
pub fn format_scan_dlist(out: &mut [u8], snap: &ScanSnap) -> usize {
    let mut n = push_str(out, 0, "hdmi sc dlist fb=");
    n = push_hex8(out, n, snap.fb);
    n = push_str(out, n, " pitch=");
    n = push_dec(out, n, u64::from(snap.pitch));
    n = push_str(out, n, " w0=");
    n = push_hex8(out, n, snap.ctl0);
    n = push_str(out, n, " end=");
    push_hex8(out, n, snap.end_marker)
}

/// Mode field of one `SCALER_DISPSTAT0` word. 2 is RUN.
pub fn dispstat_mode(stat: u32) -> u32 {
    (stat >> DISPSTAT_MODE_SHIFT) & 3
}

/// Line counter of one `SCALER_DISPSTAT0` word.
pub fn dispstat_line(stat: u32) -> u32 {
    stat & DISPSTAT_LINE_MASK
}

/// Both reads are RUN and the line counter moved between them.
pub fn scaler_running(stat_a: u32, stat_b: u32) -> bool {
    dispstat_mode(stat_a) == DISPSTAT_MODE_RUN
        && dispstat_mode(stat_b) == DISPSTAT_MODE_RUN
        && dispstat_line(stat_a) != dispstat_line(stat_b)
}

/// Measured console status after a key-2 apply.
///
/// `width` and `height` are the timing the apply already measured.
/// This does not substitute a mode of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeStatus {
    /// [`HDMI_STATE_UP`] when the late sample shows a running scaler.
    pub state: u32,
    pub width: u32,
    pub height: u32,
}

/// Status the native path may publish from the late `b` sample.
///
/// `Some` only when the apply finished, both `SCALER_DISPSTAT0` reads
/// are RUN, the line counter changed, and the apply measured a non-zero
/// mode. `None` leaves the firmware probe's `hdmi_state` in place: the
/// apply failed, the scaler is not RUN, or there is no measured mode.
pub fn native_status(
    apply_ok: bool,
    stat_a: u32,
    stat_b: u32,
    width: u32,
    height: u32,
) -> Option<NativeStatus> {
    if !apply_ok || width == 0 || height == 0 || !scaler_running(stat_a, stat_b) {
        return None;
    }
    Some(NativeStatus {
        state: HDMI_STATE_UP,
        width,
        height,
    })
}

/// Scheduler, PHY reset, pixel-valve control, and HVS `DISPSTAT0`.
/// At most 80 bytes.
pub fn format_verify(out: &mut [u8], sch: u32, phy: u32, pv: u32, dispstat: u32) -> usize {
    let mut n = push_str(out, 0, "hdmi native verify sch=");
    n = push_hex8(out, n, sch);
    n = push_str(out, n, " phy=");
    n = push_hex8(out, n, phy);
    n = push_str(out, n, " pv=");
    n = push_hex8(out, n, pv);
    n = push_str(out, n, " ds=");
    push_hex8(out, n, dispstat)
}

fn push_str(out: &mut [u8], n: usize, text: &str) -> usize {
    push_bytes(out, n, text.as_bytes())
}

fn push_bytes(out: &mut [u8], mut n: usize, bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() && n < out.len() && n < LINE {
        out[n] = bytes[i];
        n += 1;
        i += 1;
    }
    n
}

fn push_dec(out: &mut [u8], n: usize, mut value: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = 20;
    loop {
        i -= 1;
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    push_bytes(out, n, &tmp[i..])
}

fn push_opt_hex(out: &mut [u8], n: usize, value: Option<u32>) -> usize {
    match value {
        Some(word) => push_hex8(out, n, word),
        None => push_str(out, n, "held"),
    }
}

fn push_hex8(out: &mut [u8], n: usize, value: u32) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut tmp = [0u8; 8];
    let mut i = 0;
    while i < 8 {
        let shift = (7 - i) * 4;
        tmp[i] = HEX[((value >> shift) & 0xf) as usize];
        i += 1;
    }
    push_bytes(out, n, &tmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdmi_native_plan::{plan, Block, Input, Op, Timing, CLOCK_M2MC};

    fn hdmi_1080p(fb: u32) -> Input {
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
            fb_addr: fb,
        }
    }

    fn text(buf: &[u8], n: usize) -> &str {
        core::str::from_utf8(&buf[..n]).unwrap()
    }

    #[test]
    fn framebuffer_sits_after_the_block_table_and_holds_1080p() {
        assert_eq!(FB_PHYS, 0x0400_0000 + 0x0200_0000);
        assert_eq!(FB_REGION, 8 * 1024 * 1024);
        assert_eq!(pitch_bytes(1920), Some(7680));
        let bytes = frame_bytes(1920, 1080).unwrap();
        assert_eq!(bytes, 8_294_400);
        assert_eq!(bytes % 4096, 0);
        assert_eq!(map_bytes(1920, 1080), Some(bytes));
        assert!(bytes <= FB_REGION);
        assert_eq!(hvs_bus(FB_PHYS), Some(0xC600_0000));
        assert!(FB_PHYS + FB_REGION < 1 << 30);
        assert!(map_bytes(4096, 4096).is_none());
        assert!(hvs_bus(1).is_none());
    }

    #[test]
    fn dlist_base_follows_linux_unless_the_channel_is_scanning() {
        // Firmware gave up: channel disabled, pointer zero or the stale 72.
        assert_eq!(
            dlist_base(DlistProbe {
                displist: 0,
                scanning: false,
            }),
            54
        );
        assert_eq!(
            dlist_base(DlistProbe {
                displist: 72,
                scanning: false,
            }),
            54
        );
        assert_eq!(
            dlist_base(DlistProbe {
                displist: 0xffff_ffff,
                scanning: true,
            }),
            54
        );
        // A live list at the capture's word is kept. Bootloader words are not.
        assert_eq!(
            dlist_base(DlistProbe {
                displist: 72,
                scanning: true,
            }),
            72
        );
        assert_eq!(
            dlist_base(DlistProbe {
                displist: 54,
                scanning: true,
            }),
            54
        );
        assert_eq!(
            dlist_base(DlistProbe {
                displist: 32,
                scanning: true,
            }),
            54
        );
        assert_eq!(DLIST_LINUX, 54);
        assert_eq!(hvs_global_enable(0xaa0c_000e), None);
        assert_eq!(hvs_global_enable(0), Some(HVS_ENABLE));
        assert_eq!(hvs_global_enable(0xffff_ffff), None);
    }

    #[test]
    fn retarget_moves_the_list_and_the_pointer_together() {
        let mut built = plan(&hdmi_1080p(0)).unwrap();
        assert!(built.retarget_dlist(54));
        assert_eq!(built.folded(Block::Hvs, 0x20), Some(54));
        assert!(built.retarget_dlist(72));
        assert_eq!(built.folded(Block::Hvs, 0x20), Some(72));
        let words: Vec<u16> = built
            .writes()
            .iter()
            .filter(|w| w.block == Block::Dlist)
            .map(|w| w.offset)
            .collect();
        assert_eq!(words, (72..81).collect::<Vec<_>>());
        assert!(!built.retarget_dlist(4090));
        assert!(!built.retarget_dlist(32));
    }

    #[test]
    fn apply_order_matches_linux_and_preserves_each_register() {
        let fb = hvs_bus(FB_PHYS).unwrap();
        let built = plan(&hdmi_1080p(fb)).unwrap();
        let seq = apply_items(&built).unwrap();
        assert_eq!(seq.len(), built.len());
        let mut prev = ApplyStep::Dlist;
        let mut saw_clock = false;
        let mut saw_pv = false;
        let mut saw_mode = false;
        let mut i = 0;
        while i < seq.len() {
            let (step, index) = seq.get(i).unwrap();
            assert!(step >= prev);
            prev = step;
            let write = &built.writes()[index as usize];
            if step == ApplyStep::Dlist {
                assert_eq!(write.block, Block::Dlist);
                assert!(!saw_pv);
            }
            if step == ApplyStep::Clock {
                saw_clock = true;
            }
            if step == ApplyStep::Phy {
                assert!(saw_clock);
            }
            if step == ApplyStep::PvEn {
                saw_pv = true;
            }
            if step == ApplyStep::Csc {
                assert!(saw_pv);
            }
            if step == ApplyStep::Mode {
                saw_mode = true;
            }
            if step == ApplyStep::Packet {
                assert!(saw_mode);
            }
            i += 1;
        }
        assert_eq!(seq.get(seq.len() - 1).unwrap().0, ApplyStep::Fill);
        // Relative order of writes to one (block, offset) is unchanged.
        for block in [
            Block::Clock,
            Block::Hdmi,
            Block::Hd,
            Block::Dvp,
            Block::Phy,
            Block::Rm,
            Block::Csc,
            Block::Pv,
            Block::Hvs,
            Block::Dlist,
        ] {
            let plan_idx: Vec<usize> = built
                .writes()
                .iter()
                .enumerate()
                .filter(|(_, w)| w.block == block)
                .map(|(n, _)| n)
                .collect();
            let apply_idx: Vec<usize> = (0..seq.len())
                .map(|n| seq.get(n).unwrap().1 as usize)
                .filter(|&n| built.writes()[n].block == block)
                .collect();
            // Within one offset the subsequence matches. Across offsets of
            // the same block, HVS fill is delayed and the FIFO writes split,
            // so compare per offset.
            let mut offsets = [0u16; 32];
            let mut n_off = 0usize;
            for index in &plan_idx {
                let off = built.writes()[*index].offset;
                if !offsets[..n_off].contains(&off) && n_off < offsets.len() {
                    offsets[n_off] = off;
                    n_off += 1;
                }
            }
            let mut o = 0;
            while o < n_off {
                let off = offsets[o];
                let from_plan: Vec<Op> = plan_idx
                    .iter()
                    .map(|&n| &built.writes()[n])
                    .filter(|w| w.offset == off)
                    .map(|w| w.op)
                    .collect();
                let from_apply: Vec<Op> = apply_idx
                    .iter()
                    .map(|&n| &built.writes()[n])
                    .filter(|w| w.offset == off)
                    .map(|w| w.op)
                    .collect();
                // FILL is ORed in the flush, after init_channel's read-modify.
                if block == Block::Hvs && off == 0x44 {
                    assert_eq!(from_plan, vec![Op::Or, Op::Rmw]);
                    assert_eq!(from_apply, vec![Op::Rmw, Op::Or]);
                } else {
                    assert_eq!(from_plan, from_apply, "block {block:?} off {off:#x}");
                }
                o += 1;
            }
        }
        assert_eq!(built.folded(Block::Hvs, 0x20), Some(u32::from(DLIST_LINUX)));
        assert_eq!(built.folded(Block::Dlist, DLIST_LINUX + 5), Some(fb));
    }

    #[test]
    fn log_lines_match_the_documented_shape_and_fit() {
        let mut buf = [0u8; 80];
        let n = format_apply(&mut buf, true, "done", 12);
        assert_eq!(text(&buf, n), "hdmi native apply ok=1 step=done ms=12");
        assert!(n <= 80);
        let n = format_apply(&mut buf, false, "clock", 0);
        assert_eq!(text(&buf, n), "hdmi native apply ok=0 step=clock ms=0");
        let n = format_verify(&mut buf, 0x000c_b00b, 0x30, 0x0010_7001, 0xa014_014d);
        assert_eq!(
            text(&buf, n),
            "hdmi native verify sch=000cb00b phy=00000030 pv=00107001 ds=a014014d"
        );
        assert!(n <= 80);
        let n = format_apply(
            &mut buf,
            false,
            "this-step-name-is-far-too-long-to-keep",
            u64::MAX,
        );
        assert!(n <= 80);
        assert!(text(&buf, n).starts_with("hdmi native apply ok=0 step="));
    }

    fn running() -> ScanSnap {
        ScanSnap {
            dispctrl: 0xaa0c_000e,
            stat_a: 0xa014_014d,
            stat_b: 0xa014_0150,
            displist: 54,
            pv_stat: 0x0000_0c44,
            sch: Some(0x000c_b00b),
            phy: Some(0x30),
            hpd: Some(1),
            core_hz: 200_000_000,
            ctl0: 0x4800_d807,
            fb: 0xc600_0000,
            pitch: 7680,
            end_marker: 0x8000_0000,
        }
    }

    #[test]
    fn scan_lines_name_the_capture_and_fit() {
        let snap = running();
        let mut buf = [0u8; 80];
        let n = format_scan_regs(&mut buf, false, &snap);
        assert_eq!(
            text(&buf, n),
            "hdmi sc a dc=aa0c000e ds=a014014d/a0140150 dl=00000036"
        );
        assert!(n <= 80);
        let n = format_scan_link(&mut buf, false, &snap);
        assert_eq!(
            text(&buf, n),
            "hdmi sc a pv=00000c44 sch=000cb00b phy=00000030 hpd=00000001 clk=200000000"
        );
        assert!(n <= 80);
        let n = format_scan_dlist(&mut buf, &snap);
        assert_eq!(
            text(&buf, n),
            "hdmi sc dlist fb=c6000000 pitch=7680 w0=4800d807 end=80000000"
        );
        assert!(n <= 80);
        let n = format_scan_regs(&mut buf, true, &snap);
        assert!(text(&buf, n).starts_with("hdmi sc b dc="));
        let mut held = snap;
        held.sch = None;
        held.phy = None;
        held.hpd = None;
        held.core_hz = 0;
        let n = format_scan_link(&mut buf, true, &held);
        assert_eq!(
            text(&buf, n),
            "hdmi sc b pv=00000c44 sch=held phy=held hpd=held clk=0"
        );
        assert!(n <= 80);
        let mut wide = snap;
        wide.core_hz = u32::MAX;
        wide.pitch = u32::MAX;
        wide.dispctrl = u32::MAX;
        assert!(format_scan_regs(&mut buf, true, &wide) <= 80);
        assert!(format_scan_link(&mut buf, true, &wide) <= 80);
        assert!(format_scan_dlist(&mut buf, &wide) <= 80);
        assert_eq!(DISPSTAT_GAP_MS, 1);
        assert_eq!(SCAN_AGAIN_MS, 500);
        assert_eq!(SCAN_PENDING, "hdmi sc b pending");
        assert!(SCAN_PENDING.len() <= 80);
    }

    /// Hardware `b` sample: both words are RUN and the line counter moved.
    const LATE_A: u32 = 0xa00f_8070;
    const LATE_B: u32 = 0xa00f_8098;

    #[test]
    fn native_status_uses_the_late_run_sample() {
        assert_eq!(dispstat_mode(LATE_A), DISPSTAT_MODE_RUN);
        assert_eq!(dispstat_mode(LATE_B), DISPSTAT_MODE_RUN);
        assert_ne!(dispstat_line(LATE_A), dispstat_line(LATE_B));
        assert_eq!(dispstat_line(LATE_A), 0x070);
        assert_eq!(dispstat_line(LATE_B), 0x098);
        assert!(scaler_running(LATE_A, LATE_B));
        assert_eq!(
            native_status(true, LATE_A, LATE_B, 1920, 1080),
            Some(NativeStatus {
                state: HDMI_STATE_UP,
                width: 1920,
                height: 1080,
            })
        );
        // The size is the one the apply measured. A different mode is
        // not rewritten, and a missing axis is not filled in.
        assert_eq!(
            native_status(true, LATE_A, LATE_B, 1280, 720),
            Some(NativeStatus {
                state: HDMI_STATE_UP,
                width: 1280,
                height: 720,
            })
        );
        assert_eq!(native_status(true, LATE_A, LATE_B, 0, 1080), None);
        assert_eq!(native_status(true, LATE_A, LATE_B, 1920, 0), None);
        // A failed apply keeps the firmware probe, even when the scaler runs.
        assert_eq!(native_status(false, LATE_A, LATE_B, 1920, 1080), None);
    }

    #[test]
    fn native_status_requires_run_and_a_moving_line() {
        // Same RUN word twice: the line counter did not advance.
        assert!(!scaler_running(LATE_A, LATE_A));
        assert_eq!(native_status(true, LATE_A, LATE_A, 1920, 1080), None);
        // Frame-count bit only (bit 12). The line field is unchanged.
        assert_eq!(
            native_status(true, LATE_A, LATE_A + 0x1000, 1920, 1080),
            None
        );
        // INIT, disabled, and EOF are not RUN, even when the low bits move.
        assert_eq!(
            native_status(true, 0x400f_8070, 0x400f_8098, 1920, 1080),
            None
        );
        assert_eq!(
            native_status(true, 0x000f_8070, 0x000f_8098, 1920, 1080),
            None
        );
        assert_eq!(
            native_status(true, 0xc00f_8070, 0xc00f_8098, 1920, 1080),
            None
        );
        // One RUN read is not a running channel.
        assert_eq!(native_status(true, LATE_A, 0xc00f_8098, 1920, 1080), None);
        // A faulting load is `0xffffffff` (mode 3), not RUN.
        assert_eq!(native_status(true, 0xffff_ffff, LATE_B, 1920, 1080), None);
        // The line counter may wrap. Different low 12 bits still count.
        assert_eq!(
            native_status(true, 0xa00f_8fff, 0xa00f_8000, 640, 480),
            Some(NativeStatus {
                state: HDMI_STATE_UP,
                width: 640,
                height: 480,
            })
        );
        // The single verify word from the same boot is RUN, but one
        // sample has no second line to compare.
        assert_eq!(dispstat_mode(0x800d_8425), DISPSTAT_MODE_RUN);
        assert_eq!(
            native_status(true, 0x800d_8425, 0x800d_8425, 1920, 1080),
            None
        );
    }

    #[test]
    fn scanout_clock_and_bind_run_before_the_channel() {
        let fb = hvs_bus(FB_PHYS).unwrap();
        let mut built = plan(&hdmi_1080p(fb)).unwrap();
        assert!(built.extend_scanout(148_500_000));
        let seq = apply_items(&built).unwrap();
        assert_eq!(seq.len(), built.len());
        let mut core_at = None;
        let mut bind_at = None;
        let mut dlist_at = None;
        let mut channel_at = None;
        let mut hsm_at = None;
        let mut scram_at = None;
        let mut phy_at = None;
        let mut i = 0;
        while i < seq.len() {
            let (step, index) = seq.get(i).unwrap();
            let write = &built.writes()[index as usize];
            if step == ApplyStep::Core && core_at.is_none() {
                assert_eq!(write.offset, CLOCK_CORE);
                assert_eq!(write.value, 200_000_000);
                core_at = Some(i);
            }
            if step == ApplyStep::HvsBind && bind_at.is_none() {
                bind_at = Some(i);
            }
            if step == ApplyStep::Dlist && dlist_at.is_none() {
                dlist_at = Some(i);
            }
            if step == ApplyStep::HvsEarly && channel_at.is_none() {
                channel_at = Some(i);
            }
            if write.block == Block::Clock && write.offset == CLOCK_M2MC {
                hsm_at = Some(i);
            }
            if step == ApplyStep::Scram {
                assert_eq!(write.value, 0);
                scram_at = Some(i);
            }
            if step == ApplyStep::Phy && phy_at.is_none() {
                phy_at = Some(i);
            }
            if i + 1 < seq.len() {
                assert!(seq.get(i + 1).unwrap().0 >= step);
            }
            i += 1;
        }
        let core_at = core_at.unwrap();
        let bind_at = bind_at.unwrap();
        let dlist_at = dlist_at.unwrap();
        let channel_at = channel_at.unwrap();
        let hsm_at = hsm_at.unwrap();
        let scram_at = scram_at.unwrap();
        let phy_at = phy_at.unwrap();
        assert!(core_at < bind_at);
        assert!(bind_at < dlist_at);
        assert!(dlist_at < channel_at);
        assert!(channel_at < hsm_at);
        assert!(hsm_at < scram_at);
        assert!(scram_at < phy_at);
        assert_eq!(seq.get(seq.len() - 1).unwrap().0, ApplyStep::Fill);
        assert_eq!(built.folded(Block::Dlist, DLIST_WORD_BASE + 5), Some(fb));
        assert_eq!(built.folded(Block::Dlist, DLIST_WORD_BASE + 7), Some(7680));
        assert_eq!(
            built.folded(Block::Dlist, DLIST_WORD_BASE + 8),
            Some(0x8000_0000)
        );
    }
}
