#![no_std]

use core::option::Option::{None, Some};

/// Shutdown record for clean_shutdown_before_reboot results.
/// 60-byte binary structure written to HDMIREC.BIN.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownRecord {
    pub magic: u32, // 0x53485554 'SHUT'
    pub ran: u32,   // 1 if clean shutdown ran
    pub steps: u32, // bitmask: 0=blank 1=release 2=clk0 3=clk1 4=hd 5=phy0 6=phy1
    pub blank_ok: u32,
    pub blank_code: u32,
    pub release_ok: u32,
    pub release_code: u32,
    pub clk0_post: u32,
    pub clk1_post: u32,
    pub hd_post: u32,
    pub phy0_post: u32,
    pub phy1_post: u32,
    // Last-known-good clock rates from when HDMI was up (for warm recovery)
    pub clk13_hz: u32, // HSM clock rate
    pub clk9_hz: u32,  // PIXEL clock rate
    pub clk14_hz: u32, // PIXEL_BVB clock rate
}

impl Default for ShutdownRecord {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownRecord {
    pub const MAGIC: u32 = 0x5348_5554; // 'SHUT'

    pub const fn new() -> Self {
        Self {
            magic: 0,
            ran: 0,
            steps: 0,
            blank_ok: 0,
            blank_code: 0,
            release_ok: 0,
            release_code: 0,
            clk0_post: 0,
            clk1_post: 0,
            hd_post: 0,
            phy0_post: 0,
            phy1_post: 0,
            clk13_hz: 0,
            clk9_hz: 0,
            clk14_hz: 0,
        }
    }

    pub fn start(&mut self) {
        self.magic = Self::MAGIC;
        self.ran = 1;
        self.steps = 0;
    }

    pub fn set_step(&mut self, bit: u32) {
        self.steps |= 1 << bit;
    }

    /// Encode to 60-byte buffer.
    pub fn encode(&self) -> [u8; 60] {
        let mut buf = [0u8; 60];
        buf[0..4].copy_from_slice(&self.magic.to_le_bytes());
        buf[4..8].copy_from_slice(&self.ran.to_le_bytes());
        buf[8..12].copy_from_slice(&self.steps.to_le_bytes());
        buf[12..16].copy_from_slice(&self.blank_ok.to_le_bytes());
        buf[16..20].copy_from_slice(&self.blank_code.to_le_bytes());
        buf[20..24].copy_from_slice(&self.release_ok.to_le_bytes());
        buf[24..28].copy_from_slice(&self.release_code.to_le_bytes());
        buf[28..32].copy_from_slice(&self.clk0_post.to_le_bytes());
        buf[32..36].copy_from_slice(&self.clk1_post.to_le_bytes());
        buf[36..40].copy_from_slice(&self.hd_post.to_le_bytes());
        buf[40..44].copy_from_slice(&self.phy0_post.to_le_bytes());
        buf[44..48].copy_from_slice(&self.phy1_post.to_le_bytes());
        buf[48..52].copy_from_slice(&self.clk13_hz.to_le_bytes());
        buf[52..56].copy_from_slice(&self.clk9_hz.to_le_bytes());
        buf[56..60].copy_from_slice(&self.clk14_hz.to_le_bytes());
        buf
    }

    /// Decode from buffer. Returns None if buffer too short or invalid magic.
    /// Accepts both old 48-byte format (clock rates default to 0) and new 60-byte format.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < 48 {
            return None;
        }
        let mut rec = Self {
            magic: u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
            ran: u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
            steps: u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]),
            blank_ok: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
            blank_code: u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]),
            release_ok: u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]),
            release_code: u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]),
            clk0_post: u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]),
            clk1_post: u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]),
            hd_post: u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]),
            phy0_post: u32::from_le_bytes([buf[40], buf[41], buf[42], buf[43]]),
            phy1_post: u32::from_le_bytes([buf[44], buf[45], buf[46], buf[47]]),
            clk13_hz: 0,
            clk9_hz: 0,
            clk14_hz: 0,
        };
        // New format includes clock rates (60 bytes total)
        if buf.len() >= 60 {
            rec.clk13_hz = u32::from_le_bytes([buf[48], buf[49], buf[50], buf[51]]);
            rec.clk9_hz = u32::from_le_bytes([buf[52], buf[53], buf[54], buf[55]]);
            rec.clk14_hz = u32::from_le_bytes([buf[56], buf[57], buf[58], buf[59]]);
        }
        if rec.magic != Self::MAGIC {
            return None;
        }
        Some(rec)
    }
}

/// Clock rate decision: whether to set a new rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockRateDecision {
    NoChange,
    SetRate(u32),
    Skip, // No known rate to set
}

/// Decide HSM clock rate: if cur >= 120 MHz, leave alone; else set to 120 MHz capped at max.
pub fn decide_hsm_clock_rate(current_hz: u32, max_hz: u32) -> ClockRateDecision {
    const HSM_MIN: u32 = 120_000_000;

    if current_hz >= HSM_MIN {
        return ClockRateDecision::NoChange;
    }

    let target = if max_hz > 0 && max_hz < HSM_MIN {
        max_hz
    } else {
        HSM_MIN
    };

    ClockRateDecision::SetRate(target)
}

/// Decide pixel clock 9 target rate from persisted last-known-good value.
/// If rate is 0 or unknown, return Skip (never invent a value).
pub fn decide_pixel_clock_rate(current_hz: u32, last_known_hz: u32) -> ClockRateDecision {
    if current_hz != 0 {
        return ClockRateDecision::NoChange;
    }

    if last_known_hz == 0 {
        return ClockRateDecision::Skip;
    }

    ClockRateDecision::SetRate(last_known_hz)
}

/// Decide whether to update last_shut snapshot: only when HDMI is up (port_mask != 0).
/// Returns true if should update, false if should skip to preserve good snapshot.
pub fn should_update_last_shut(port_mask: u8) -> bool {
    port_mask != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_record_encode_decode() {
        let mut rec = ShutdownRecord::new();
        rec.start();
        rec.blank_ok = 1;
        rec.blank_code = 0x80000000;
        rec.release_ok = 1;
        rec.release_code = 0x80000000;
        rec.set_step(0);
        rec.set_step(1);
        rec.clk0_post = 0x2;
        rec.clk1_post = 0x2;
        rec.hd_post = 0;
        rec.phy0_post = 0;
        rec.phy1_post = 0;
        rec.set_step(2);
        rec.set_step(3);
        rec.set_step(4);
        rec.set_step(5);
        rec.set_step(6);
        rec.clk13_hz = 120_000_000;
        rec.clk9_hz = 163_000_000;
        rec.clk14_hz = 75_000_000;

        assert_eq!(rec.magic, ShutdownRecord::MAGIC);
        assert_eq!(rec.ran, 1);
        assert_eq!(rec.steps, 0x7f);
        assert_eq!(rec.blank_ok, 1);
        assert_eq!(rec.release_ok, 1);

        let buf = rec.encode();
        assert_eq!(buf.len(), 60);

        let decoded = ShutdownRecord::decode(&buf).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn shutdown_record_step_bits() {
        let mut rec = ShutdownRecord::new();
        rec.start();

        for bit in 0..7 {
            rec.set_step(bit);
            assert_eq!(rec.steps & (1 << bit), 1 << bit);
        }

        assert_eq!(rec.steps, 0x7f);
    }

    #[test]
    fn shutdown_record_bad_magic_rejected() {
        let mut buf = [0u8; 48];
        buf[0..4].copy_from_slice(&0x12345678u32.to_le_bytes());
        assert!(ShutdownRecord::decode(&buf).is_none());
    }

    #[test]
    fn shutdown_record_short_buffer_rejected() {
        let buf = [0u8; 47];
        assert!(ShutdownRecord::decode(&buf).is_none());
    }

    #[test]
    fn clock_rate_cur_already_above_min() {
        let decision = decide_hsm_clock_rate(163_000_000, 200_000_000);
        assert_eq!(decision, ClockRateDecision::NoChange);
    }

    #[test]
    fn clock_rate_cur_zero_max_zero() {
        let decision = decide_hsm_clock_rate(0, 0);
        assert_eq!(decision, ClockRateDecision::SetRate(120_000_000));
    }

    #[test]
    fn clock_rate_cur_below_min_max_below_min() {
        let decision = decide_hsm_clock_rate(50_000_000, 100_000_000);
        assert_eq!(decision, ClockRateDecision::SetRate(100_000_000));
    }

    #[test]
    fn clock_rate_cur_zero_max_above_min() {
        let decision = decide_hsm_clock_rate(0, 200_000_000);
        assert_eq!(decision, ClockRateDecision::SetRate(120_000_000));
    }

    #[test]
    fn pixel_clock_known_rate_used() {
        let decision = decide_pixel_clock_rate(0, 163_000_000);
        assert_eq!(decision, ClockRateDecision::SetRate(163_000_000));
    }

    #[test]
    fn pixel_clock_unknown_means_skip() {
        let decision = decide_pixel_clock_rate(0, 0);
        assert_eq!(decision, ClockRateDecision::Skip);
    }

    #[test]
    fn pixel_clock_already_set_no_change() {
        let decision = decide_pixel_clock_rate(163_000_000, 163_000_000);
        assert_eq!(decision, ClockRateDecision::NoChange);
    }

    #[test]
    fn shutdown_record_old_format_accepted() {
        // Old 48-byte format without clock rates
        let _old_buf = [0u8; 48];
        let mut old_rec = ShutdownRecord::new();
        old_rec.magic = ShutdownRecord::MAGIC;
        old_rec.ran = 1;

        let mut buf = [0u8; 48];
        buf[0..4].copy_from_slice(&old_rec.magic.to_le_bytes());
        buf[4..8].copy_from_slice(&old_rec.ran.to_le_bytes());

        let decoded = ShutdownRecord::decode(&buf);
        assert!(decoded.is_some());
        let rec = decoded.unwrap();
        assert_eq!(rec.magic, ShutdownRecord::MAGIC);
        assert_eq!(rec.clk13_hz, 0); // defaults to 0 for old format
    }

    #[test]
    fn should_update_when_up() {
        assert!(should_update_last_shut(1));
        assert!(should_update_last_shut(0xff));
    }

    #[test]
    fn should_not_update_when_down() {
        assert!(!should_update_last_shut(0));
    }
}
