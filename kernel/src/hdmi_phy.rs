//! BCM2711 HDMI clock rates and `vc5_hdmi_phy_init` register words.
//!
//! Pure data from Linux `drivers/gpu/drm/vc4/vc4_hdmi.c` and
//! `drivers/gpu/drm/vc4/vc4_hdmi_phy.c` (raspberrypi linux rpi-6.12.y).
//! No MMIO. The kernel applies the words; tests check them.

/// `HSM_MIN_CLOCK_FREQ` in `vc4_hdmi.c`.
pub const HSM_MIN_HZ: u64 = 120_000_000;

/// `OSCILLATOR_FREQUENCY` in `vc4_hdmi_phy.c`.
const OSCILLATOR_HZ: u64 = 54_000_000;

/// `vc4_hdmi_encoder_pre_crtc_configure`: `max(HSM_MIN, tmds/100*101)`.
pub fn hsm_rate_hz(tmds_hz: u64) -> u64 {
    let scaled = tmds_hz / 100 * 101;
    if scaled > HSM_MIN_HZ {
        scaled
    } else {
        HSM_MIN_HZ
    }
}

/// `vc4_hdmi_encoder_pre_crtc_configure` pixel-BVB minimum.
pub fn bvb_rate_hz(tmds_hz: u64) -> u64 {
    if tmds_hz > 297_000_000 {
        300_000_000
    } else if tmds_hz > 148_500_000 {
        150_000_000
    } else {
        75_000_000
    }
}

/// `phy_get_vco_freq`. `None` when `clock` is 0 or the divider does not
/// fit the 8-bit `HDMI_TX_PHY_CLK_DIV` field.
pub fn vco(clock_hz: u64) -> Option<Vco> {
    if clock_hz == 0 {
        return None;
    }
    let mut vco_freq = clock_hz;
    let mut div = 0u32;
    while vco_freq < 3_000_000_000 {
        div += 1;
        if div > 255 {
            return None;
        }
        vco_freq = clock_hz.saturating_mul(u64::from(div)).saturating_mul(10);
    }
    let sel = if vco_freq > 4_500_000_000 { 1 } else { 0 };
    Some(Vco {
        freq: vco_freq,
        sel,
        div: div as u8,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vco {
    pub freq: u64,
    pub sel: u8,
    pub div: u8,
}

/// `phy_get_cp_current`.
pub fn cp_current(vco_freq: u64) -> u8 {
    if vco_freq < 3_700_000_000 {
        0x1c
    } else {
        0x18
    }
}

/// `phy_get_vco_gain`.
pub fn vco_gain(vco_freq: u64) -> u8 {
    if vco_freq < 3_350_000_000 {
        0xf
    } else if vco_freq < 3_700_000_000 {
        0xc
    } else if vco_freq < 4_050_000_000 {
        0x6
    } else if vco_freq < 4_800_000_000 {
        0x5
    } else if vco_freq < 5_200_000_000 {
        0x7
    } else {
        0x2
    }
}

/// `phy_get_rm_offset`. 9.22 offset, then `offset >>= 2`.
pub fn rm_offset(vco_freq: u64) -> u32 {
    let mut offset = vco_freq.saturating_mul(2);
    offset <<= 22;
    offset /= OSCILLATOR_HZ;
    (offset >> 2) as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bank {
    Phy,
    Rm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhyOp {
    Write {
        bank: Bank,
        off: u16,
        value: u32,
    },
    Modify {
        bank: Bank,
        off: u16,
        clear: u32,
        set: u32,
    },
}

pub const PHY_OPS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhySeq {
    pub ops: [PhyOp; PHY_OPS],
    pub len: u8,
}

impl PhySeq {
    pub fn ops(&self) -> &[PhyOp] {
        &self.ops[..self.len as usize]
    }
}

/// `bcm2711_hdmi0_variant.phy_lane_mapping` in `vc4_hdmi.c`.
pub const HDMI0_LANES: [u8; 4] = [0, 1, 2, 3];
/// `bcm2711_hdmi1_variant.phy_lane_mapping`.
pub const HDMI1_LANES: [u8; 4] = [1, 0, 3, 2];

const LANE_CK: u8 = 3;

/// `vc5_hdmi_phy_init` (which calls `vc5_hdmi_reset_phy` first).
/// `lanes` is the variant's `phy_lane_mapping`. `None` if `tmds_hz` is 0
/// or the VCO divider does not fit.
pub fn phy_init_ops(tmds_hz: u64, lanes: [u8; 4]) -> Option<PhySeq> {
    if lanes.iter().any(|lane| *lane > LANE_CK) {
        return None;
    }
    let vco = vco(tmds_hz)?;
    let mut b = Builder::new();
    // vc5_hdmi_reset_phy
    b.write(Bank::Phy, 0x000, 0x0f);
    b.write(Bank::Phy, 0x004, 1 << 10);
    // vc5_hdmi_phy_init body
    b.write(Bank::Phy, 0x004, 1 << 4);
    b.modify(Bank::Phy, 0x000, 0x0f, 0);
    b.modify(Bank::Rm, 0x000, 0, (1 << 19) | (1 << 17) | (1 << 4));
    b.modify(Bank::Phy, 0x050, 0x0fff_ffff, 0);
    b.modify(Bank::Phy, 0x054, 0x0fff_ffff, 0);
    b.write(Bank::Rm, 0x018, rm_offset(vco.freq) | (1 << 31));
    b.write(Bank::Phy, 0x028, u32::from(vco.div) << 8);
    b.write(Bank::Phy, 0x05c, 0x0e14_e147);
    b.write(
        Bank::Phy,
        0x01c,
        (1 << 5) | (1 << 6) | (1 << 13) | (u32::from(vco.sel) << 9),
    );
    b.modify(
        Bank::Phy,
        0x020,
        0,
        (1 << 13) | (3 << 11) | (1 << 14) | (0x8a << 16),
    );
    b.modify(Bank::Rm, 0x01c, 0, 2 << 24);
    b.modify(Bank::Phy, 0x034, 0, 1);
    let word_sel = if tmds_hz >= 340_000_000 { 3 } else { 0 };
    b.write(Bank::Phy, 0x044, word_sel);
    b.write(
        Bank::Phy,
        0x014,
        u32::from(cp_current(vco.freq)) | (1 << 8) | (1 << 10) | (3 << 6) | (4 << 17) | (6 << 12),
    );
    let c0 = channel(tmds_hz, lanes[0]);
    let c1 = channel(tmds_hz, lanes[1]);
    let c2 = channel(tmds_hz, lanes[2]);
    let ck = channel(tmds_hz, lanes[3]);
    b.write(Bank::Phy, 0x008, ctl0(c0, c1, c2, ck));
    b.modify(Bank::Phy, 0x00c, 0, ctl1_set(c0, c1, c2, ck));
    b.write(Bank::Phy, 0x010, ctl2(c0, c1, c2, ck, vco_gain(vco.freq)));
    b.write(
        Bank::Phy,
        0x04c,
        u32::from(lanes[0])
            | (u32::from(lanes[1]) << 4)
            | (u32::from(lanes[2]) << 8)
            | (u32::from(lanes[3]) << 12),
    );
    b.modify(Bank::Phy, 0x000, (1 << 5) | (1 << 4), 0);
    b.modify(Bank::Phy, 0x000, 0, (1 << 5) | (1 << 4));
    Some(b.finish())
}

#[derive(Clone, Copy)]
struct Lane {
    pre: u8,
    main: u8,
    res: u8,
    term: u8,
}

struct Row {
    min: u64,
    max: u64,
    ch: [Lane; 3],
    ck: Lane,
}

fn lane(pre: u8, main: u8, res: u8, term: u8) -> Lane {
    Lane {
        pre,
        main,
        res,
        term,
    }
}

/// `vc5_hdmi_phy_settings` in `vc4_hdmi_phy.c`.
fn table() -> [Row; 7] {
    let ch = |pre, main, res, term| [lane(pre, main, res, term); 3];
    [
        Row {
            min: 0,
            max: 50_000_000,
            ch: ch(0x0, 0x0a, 0x12, 0x0),
            ck: lane(0x0, 0x0a, 0x18, 0x0),
        },
        Row {
            min: 50_000_001,
            max: 75_000_000,
            ch: ch(0x0, 0x09, 0x12, 0x0),
            ck: lane(0x0, 0x0c, 0x18, 0x3),
        },
        Row {
            min: 75_000_001,
            max: 165_000_000,
            ch: ch(0x0, 0x09, 0x12, 0x0),
            ck: lane(0x0, 0x0c, 0x18, 0x3),
        },
        Row {
            min: 165_000_001,
            max: 250_000_000,
            ch: ch(0x0, 0x0f, 0x12, 0x1),
            ck: lane(0x0, 0x0c, 0x18, 0x3),
        },
        Row {
            min: 250_000_001,
            max: 340_000_000,
            ch: ch(0x2, 0x0d, 0x12, 0x1),
            ck: lane(0x0, 0x0c, 0x18, 0xf),
        },
        Row {
            min: 340_000_001,
            max: 450_000_000,
            ch: ch(0x0, 0x1b, 0x12, 0xf),
            ck: lane(0x0, 0x0a, 0x12, 0xf),
        },
        Row {
            min: 450_000_001,
            max: 600_000_000,
            ch: ch(0x0, 0x1c, 0x12, 0xf),
            ck: lane(0x0, 0x0b, 0x13, 0xf),
        },
    ]
}

/// `phy_get_settings` / `phy_get_channel_settings`.
fn channel(tmds_hz: u64, lane: u8) -> Lane {
    let rows = table();
    let mut row = &rows[rows.len() - 1];
    for candidate in &rows {
        if tmds_hz >= candidate.min && tmds_hz <= candidate.max {
            row = candidate;
            break;
        }
    }
    if lane == LANE_CK {
        row.ck
    } else {
        row.ch[lane as usize]
    }
}

fn field(value: u8, shift: u32) -> u32 {
    u32::from(value) << shift
}

fn ctl0(c0: Lane, c1: Lane, c2: Lane, ck: Lane) -> u32 {
    field(c0.pre, 13)
        | field(c0.main, 8)
        | field(c1.pre, 21)
        | field(c1.main, 16)
        | field(c2.pre, 29)
        | field(c2.main, 24)
        | field(ck.pre, 5)
        | field(ck.main, 0)
}

fn ctl1_set(c0: Lane, c1: Lane, c2: Lane, ck: Lane) -> u32 {
    field(c0.res, 5) | field(c1.res, 10) | field(c2.res, 15) | field(ck.res, 0)
}

fn ctl2(c0: Lane, c1: Lane, c2: Lane, ck: Lane, gain: u8) -> u32 {
    field(c0.term, 4) | field(c1.term, 8) | field(c2.term, 12) | field(ck.term, 0) | field(gain, 16)
}

struct Builder {
    ops: [PhyOp; PHY_OPS],
    len: usize,
}

impl Builder {
    fn new() -> Self {
        Self {
            ops: [PhyOp::Write {
                bank: Bank::Phy,
                off: 0,
                value: 0,
            }; PHY_OPS],
            len: 0,
        }
    }

    fn write(&mut self, bank: Bank, off: u16, value: u32) {
        self.push(PhyOp::Write { bank, off, value });
    }

    fn modify(&mut self, bank: Bank, off: u16, clear: u32, set: u32) {
        self.push(PhyOp::Modify {
            bank,
            off,
            clear,
            set,
        });
    }

    fn push(&mut self, op: PhyOp) {
        self.ops[self.len] = op;
        self.len += 1;
    }

    fn finish(self) -> PhySeq {
        PhySeq {
            ops: self.ops,
            len: self.len as u8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsm_floor_and_one_percent() {
        assert_eq!(hsm_rate_hz(0), HSM_MIN_HZ);
        assert_eq!(hsm_rate_hz(100_000_000), HSM_MIN_HZ);
        assert_eq!(hsm_rate_hz(148_500_000), 149_985_000);
    }

    #[test]
    fn bvb_buckets_match_linux() {
        assert_eq!(bvb_rate_hz(148_500_000), 75_000_000);
        assert_eq!(bvb_rate_hz(148_500_001), 150_000_000);
        assert_eq!(bvb_rate_hz(297_000_000), 150_000_000);
        assert_eq!(bvb_rate_hz(297_000_001), 300_000_000);
    }

    #[test]
    fn vco_for_148_5_mhz() {
        let v = vco(148_500_000).unwrap();
        assert_eq!(v.freq, 4_455_000_000);
        assert_eq!(v.sel, 0);
        assert_eq!(v.div, 3);
        assert_eq!(cp_current(v.freq), 0x18);
        assert_eq!(vco_gain(v.freq), 0x5);
        assert_eq!(rm_offset(v.freq), 0x0a50_0000);
    }

    #[test]
    fn zero_clock_is_rejected() {
        assert!(vco(0).is_none());
        assert!(phy_init_ops(0, HDMI0_LANES).is_none());
    }

    #[test]
    fn phy_init_reset_and_lane_words() {
        let seq = phy_init_ops(148_500_000, HDMI0_LANES).unwrap();
        let ops = seq.ops();
        assert!(matches!(
            ops[0],
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x000,
                value: 0x0f
            }
        ));
        assert!(matches!(
            ops[1],
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x004,
                value: 0x400
            }
        ));
        assert!(matches!(
            ops[2],
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x004,
                value: 0x10
            }
        ));
        assert!(ops.iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x05c,
                value: 0x0e14_e147
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x01c,
                value: 0x2060
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x044,
                value: 0
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Rm,
                off: 0x018,
                value: 0x8a50_0000
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x008,
                value: 0x0909_090c
            }
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x04c,
                value: 0x3210
            }
        )));
        let last = ops[ops.len() - 1];
        assert!(matches!(
            last,
            PhyOp::Modify {
                bank: Bank::Phy,
                off: 0x000,
                clear: 0,
                set: 0x30
            }
        ));
    }

    #[test]
    fn hdmi1_swaps_clock_lane() {
        let seq = phy_init_ops(148_500_000, HDMI1_LANES).unwrap();
        assert!(seq.ops().iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x008,
                value: 0x0c09_0909
            }
        )));
        assert!(seq.ops().iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x04c,
                value: 0x2301
            }
        )));
    }

    #[test]
    fn word_sel_at_340_mhz() {
        let seq = phy_init_ops(340_000_000, HDMI0_LANES).unwrap();
        assert!(seq.ops().iter().any(|op| matches!(
            op,
            PhyOp::Write {
                bank: Bank::Phy,
                off: 0x044,
                value: 3
            }
        )));
    }
}
