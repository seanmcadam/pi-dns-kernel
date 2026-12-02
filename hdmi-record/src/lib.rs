#![no_std]

use core::option::Option::{None, Some};

/// Current shutdown record binary length (bytes).
/// Used for encode(), kernel load buffer, and invalidation.
pub const RECORD_LEN: usize = 108;

/// Shutdown record for clean_shutdown_before_reboot results.
/// 108-byte binary structure written to HDMIREC.BIN.
/// Stores both pre-shutdown working values (phy0_pre, pwr0_pre, etc.) and post-shutdown results.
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
    // Pre-shutdown working values (captured before blank/release/power-down)
    pub phy0_pre: u32, // PHY_RESET port 0 before shutdown
    pub pwr0_pre: u32, // PHY_POWER port 0 before shutdown
    pub phy1_pre: u32, // PHY_RESET port 1 before shutdown
    pub pwr1_pre: u32, // PHY_POWER port 1 before shutdown
    pub hsm_pre: u32,  // CM_HSMCTL before shutdown
    pub pm_pre: u32,   // PM_HDMI before shutdown
    // Final readback values (after mode sequence, wait, and readback)
    pub phy0_final: u32,  // PHY_RESET port 0 final readback
    pub pwr0_final: u32,  // PHY_POWER port 0 final readback
    pub phy1_final: u32,  // PHY_RESET port 1 final readback
    pub pwr1_final: u32,  // PHY_POWER port 1 final readback
    pub pv2_final: u32,   // PV2 (pixelvalve2) PV_CONTROL final
    pub pv4_final: u32,   // PV4 (pixelvalve4) PV_CONTROL final
    pub mode: u32,        // Effective warm reboot mode (0/1/2)
    pub notify_ok: u32,   // Mailbox notify result: 1=ok, 0=err
    pub notify_code: u32, // Mailbox notify code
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
            phy0_pre: 0,
            pwr0_pre: 0,
            phy1_pre: 0,
            pwr1_pre: 0,
            hsm_pre: 0,
            pm_pre: 0,
            phy0_final: 0,
            pwr0_final: 0,
            phy1_final: 0,
            pwr1_final: 0,
            pv2_final: 0,
            pv4_final: 0,
            mode: 0,
            notify_ok: 0,
            notify_code: 0,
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

    /// Encode to RECORD_LEN-byte buffer.
    pub fn encode(&self) -> [u8; RECORD_LEN] {
        let mut buf = [0u8; RECORD_LEN];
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
        buf[48..52].copy_from_slice(&self.phy0_pre.to_le_bytes());
        buf[52..56].copy_from_slice(&self.pwr0_pre.to_le_bytes());
        buf[56..60].copy_from_slice(&self.phy1_pre.to_le_bytes());
        buf[60..64].copy_from_slice(&self.pwr1_pre.to_le_bytes());
        buf[64..68].copy_from_slice(&self.hsm_pre.to_le_bytes());
        buf[68..72].copy_from_slice(&self.pm_pre.to_le_bytes());
        buf[72..76].copy_from_slice(&self.phy0_final.to_le_bytes());
        buf[76..80].copy_from_slice(&self.pwr0_final.to_le_bytes());
        buf[80..84].copy_from_slice(&self.phy1_final.to_le_bytes());
        buf[84..88].copy_from_slice(&self.pwr1_final.to_le_bytes());
        buf[88..92].copy_from_slice(&self.pv2_final.to_le_bytes());
        buf[92..96].copy_from_slice(&self.pv4_final.to_le_bytes());
        buf[96..100].copy_from_slice(&self.mode.to_le_bytes());
        buf[100..104].copy_from_slice(&self.notify_ok.to_le_bytes());
        buf[104..108].copy_from_slice(&self.notify_code.to_le_bytes());
        buf
    }

    /// Decode from buffer. Returns None if buffer too short, magic is 0, or invalid magic.
    /// Treats magic==0 as none (for invalidated/zeroed records).
    /// Accepts old 48-byte format (pre fields default to 0), 72-byte format, and new 108-byte format.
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
            phy0_pre: 0,
            pwr0_pre: 0,
            phy1_pre: 0,
            pwr1_pre: 0,
            hsm_pre: 0,
            pm_pre: 0,
            phy0_final: 0,
            pwr0_final: 0,
            phy1_final: 0,
            pwr1_final: 0,
            pv2_final: 0,
            pv4_final: 0,
            mode: 0,
            notify_ok: 0,
            notify_code: 0,
        };
        // 72-byte format includes pre-shutdown working values
        if buf.len() >= 72 {
            rec.phy0_pre = u32::from_le_bytes([buf[48], buf[49], buf[50], buf[51]]);
            rec.pwr0_pre = u32::from_le_bytes([buf[52], buf[53], buf[54], buf[55]]);
            rec.phy1_pre = u32::from_le_bytes([buf[56], buf[57], buf[58], buf[59]]);
            rec.pwr1_pre = u32::from_le_bytes([buf[60], buf[61], buf[62], buf[63]]);
            rec.hsm_pre = u32::from_le_bytes([buf[64], buf[65], buf[66], buf[67]]);
            rec.pm_pre = u32::from_le_bytes([buf[68], buf[69], buf[70], buf[71]]);
        }
        // 108-byte format includes final readback values and mode/notify info
        if buf.len() >= RECORD_LEN {
            rec.phy0_final = u32::from_le_bytes([buf[72], buf[73], buf[74], buf[75]]);
            rec.pwr0_final = u32::from_le_bytes([buf[76], buf[77], buf[78], buf[79]]);
            rec.phy1_final = u32::from_le_bytes([buf[80], buf[81], buf[82], buf[83]]);
            rec.pwr1_final = u32::from_le_bytes([buf[84], buf[85], buf[86], buf[87]]);
            rec.pv2_final = u32::from_le_bytes([buf[88], buf[89], buf[90], buf[91]]);
            rec.pv4_final = u32::from_le_bytes([buf[92], buf[93], buf[94], buf[95]]);
            rec.mode = u32::from_le_bytes([buf[96], buf[97], buf[98], buf[99]]);
            rec.notify_ok = u32::from_le_bytes([buf[100], buf[101], buf[102], buf[103]]);
            rec.notify_code = u32::from_le_bytes([buf[104], buf[105], buf[106], buf[107]]);
        }
        // Treat magic==0 as none (invalidated record)
        if rec.magic == 0 || rec.magic != Self::MAGIC {
            return None;
        }
        Some(rec)
    }
}

/// Classification result for shutdown record buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordClassification {
    None,     // Magic is 0 (invalidated/zeroed record)
    Short,    // Buffer < 48 bytes
    BadMagic, // Magic is nonzero but not SHUT
    Valid,    // Valid record with correct magic
}

/// Classify a shutdown record buffer without full decode.
/// Returns classification and optional decoded record.
pub fn classify_record(buf: &[u8]) -> (RecordClassification, Option<ShutdownRecord>) {
    if buf.len() < 48 {
        return (RecordClassification::Short, None);
    }

    let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);

    if magic == 0 {
        return (RecordClassification::None, None);
    }

    if magic != ShutdownRecord::MAGIC {
        return (RecordClassification::BadMagic, None);
    }

    // Valid magic, decode the full record
    match ShutdownRecord::decode(buf) {
        Some(rec) => (RecordClassification::Valid, Some(rec)),
        None => (RecordClassification::BadMagic, None), // Shouldn't happen if magic is correct
    }
}

/// Clock rate decision: whether to set a new rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockRateDecision {
    NoChange,
    SetRate(u32),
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

/// Check if HOTPLUG register shows connected display.
/// Bit 0 indicates connected, but 0xffffffff (MISS) is a faulting read.
fn hpd(v: u32) -> bool {
    v != 0xffff_ffff && (v & 1) != 0
}

/// Decide whether to update last_shut snapshot from live HOTPLUG register values (LOW and HI aliases).
/// Returns true if should update (at least one port has HPD), false if should skip to preserve good snapshot.
/// Uses HPD-only decision (no pixel-valve fallback) to avoid updating from stale pv bit 0 when HPD is gone.
pub fn should_update_last_shut_from_hotplug(hot0: u32, hot1: u32, hi0: u32, hi1: u32) -> bool {
    hpd(hot0) || hpd(hot1) || hpd(hi0) || hpd(hi1)
}

/// Legacy: decide whether to update last_shut snapshot from cached port_mask.
/// Returns true if should update, false if should skip to preserve good snapshot.
/// DEPRECATED: Use should_update_last_shut_from_hotplug() instead - port_mask is a boot-time cache.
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

        assert_eq!(rec.magic, ShutdownRecord::MAGIC);
        assert_eq!(rec.ran, 1);
        assert_eq!(rec.steps, 0x7f);
        assert_eq!(rec.blank_ok, 1);
        assert_eq!(rec.release_ok, 1);

        rec.phy0_pre = 0xf;
        rec.pwr0_pre = 0x400;
        rec.phy1_pre = 0x30;
        rec.pwr1_pre = 0x10;
        rec.hsm_pre = 0x636d;
        rec.pm_pre = 0x706d;
        rec.phy0_final = 0xf;
        rec.pwr0_final = 0x400;
        rec.phy1_final = 0xf;
        rec.pwr1_final = 0x400;
        rec.pv2_final = 0;
        rec.pv4_final = 0;
        rec.mode = 1;
        rec.notify_ok = 1;
        rec.notify_code = 0x80000000;

        let buf = rec.encode();
        assert_eq!(buf.len(), 108);

        let decoded = ShutdownRecord::decode(&buf).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn shutdown_record_old_48byte_format() {
        // Old 48-byte format should decode with pre fields defaulting to 0
        let mut old_buf = [0u8; 48];
        old_buf[0..4].copy_from_slice(&ShutdownRecord::MAGIC.to_le_bytes());
        old_buf[4..8].copy_from_slice(&1u32.to_le_bytes());

        let decoded = ShutdownRecord::decode(&old_buf);
        assert!(decoded.is_some());
        let rec = decoded.unwrap();
        assert_eq!(rec.magic, ShutdownRecord::MAGIC);
        assert_eq!(rec.phy0_pre, 0); // defaults to 0 for old format
    }

    #[test]
    fn shutdown_record_buffer_preserves_pre_and_final_values() {
        // Test that a RECORD_LEN-byte record loaded into a RECORD_LEN buffer preserves *_pre and *_final fields.
        // This catches buffer size mismatches in the kernel load path.
        let mut rec = ShutdownRecord::new();
        rec.start();
        rec.phy0_pre = 0xf;
        rec.pwr0_pre = 0x400;
        rec.phy1_pre = 0x30;
        rec.pwr1_pre = 0x10;
        rec.hsm_pre = 0x636d;
        rec.pm_pre = 0x706d;
        rec.phy0_final = 0xf;
        rec.pwr0_final = 0x400;
        rec.phy1_final = 0xf;
        rec.pwr1_final = 0x400;
        rec.pv2_final = 0;
        rec.pv4_final = 0;
        rec.mode = 1;
        rec.notify_ok = 1;
        rec.notify_code = 0x80000000;

        let encoded = rec.encode();
        assert_eq!(encoded.len(), RECORD_LEN);

        // Simulate load_shutdown_record(): read into a buffer matching kernel size
        let mut buf = [0u8; RECORD_LEN];
        buf[..RECORD_LEN].copy_from_slice(&encoded);

        let decoded = ShutdownRecord::decode(&buf).unwrap();
        assert_eq!(decoded.phy0_pre, 0xf);
        assert_eq!(decoded.pwr0_pre, 0x400);
        assert_eq!(decoded.phy1_pre, 0x30);
        assert_eq!(decoded.pwr1_pre, 0x10);
        assert_eq!(decoded.hsm_pre, 0x636d);
        assert_eq!(decoded.pm_pre, 0x706d);
        assert_eq!(decoded.phy0_final, 0xf);
        assert_eq!(decoded.pwr0_final, 0x400);
        assert_eq!(decoded.phy1_final, 0xf);
        assert_eq!(decoded.pwr1_final, 0x400);
        assert_eq!(decoded.pv2_final, 0);
        assert_eq!(decoded.pv4_final, 0);
        assert_eq!(decoded.mode, 1);
        assert_eq!(decoded.notify_ok, 1);
        assert_eq!(decoded.notify_code, 0x80000000);
    }
    
    #[test]
    fn shutdown_record_encode_decode_skipped_notify() {
        // Test encode/decode with notify skipped (0xFFFFFFFF marker)
        let mut rec = ShutdownRecord::new();
        rec.magic = ShutdownRecord::MAGIC;
        rec.ran = 1;
        rec.steps = 0x7f;
        rec.phy0_final = 0xf;
        rec.pwr0_final = 0x400;
        rec.phy1_final = 0xf;
        rec.pwr1_final = 0x400;
        rec.mode = 1;
        rec.notify_ok = 0;
        rec.notify_code = 0xFFFFFFFF; // skipped marker
        
        let encoded = rec.encode();
        let decoded = ShutdownRecord::decode(&encoded).unwrap();
        
        assert_eq!(decoded.magic, ShutdownRecord::MAGIC);
        assert_eq!(decoded.ran, 1);
        assert_eq!(decoded.phy0_final, 0xf);
        assert_eq!(decoded.pwr0_final, 0x400);
        assert_eq!(decoded.mode, 1);
        assert_eq!(decoded.notify_ok, 0);
        assert_eq!(decoded.notify_code, 0xFFFFFFFF);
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
    fn shutdown_record_zeroed_reads_as_none() {
        // Zeroed/invalidated record should decode as None (magic==0)
        let buf = [0u8; 48];
        assert!(ShutdownRecord::decode(&buf).is_none());
    }

    #[test]
    fn classify_zeroed_48_bytes_as_none() {
        let buf = [0u8; 48];
        let (classification, rec) = classify_record(&buf);
        assert_eq!(classification, RecordClassification::None);
        assert!(rec.is_none());
    }

    #[test]
    fn classify_zeroed_60_bytes_as_none() {
        let buf = [0u8; 60];
        let (classification, rec) = classify_record(&buf);
        assert_eq!(classification, RecordClassification::None);
        assert!(rec.is_none());
    }

    #[test]
    fn classify_garbage_magic_as_badmagic() {
        let mut buf = [0u8; 48];
        buf[0..4].copy_from_slice(&0x12345678u32.to_le_bytes());
        let (classification, rec) = classify_record(&buf);
        assert_eq!(classification, RecordClassification::BadMagic);
        assert!(rec.is_none());
    }

    #[test]
    fn classify_short_buffer_as_short() {
        let buf = [0u8; 47];
        let (classification, rec) = classify_record(&buf);
        assert_eq!(classification, RecordClassification::Short);
        assert!(rec.is_none());
    }

    #[test]
    fn classify_valid_buffer_as_valid() {
        let mut rec = ShutdownRecord::new();
        rec.start();
        rec.blank_ok = 1;
        rec.release_ok = 1;
        let buf = rec.encode();
        let (classification, rec_opt) = classify_record(&buf);
        assert_eq!(classification, RecordClassification::Valid);
        assert!(rec_opt.is_some());
        let decoded = rec_opt.unwrap();
        assert_eq!(decoded.magic, ShutdownRecord::MAGIC);
        assert_eq!(decoded.ran, 1);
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

    #[test]
    fn should_update_from_hotplug_port0_low_connected() {
        // Port 0 LOW has HPD (bit 0 set)
        assert!(should_update_last_shut_from_hotplug(
            0x0000_0001,
            0x0000_0000,
            0x0000_0000,
            0x0000_0000
        ));
    }

    #[test]
    fn should_update_from_hotplug_port1_low_connected() {
        // Port 1 LOW has HPD (bit 0 set)
        assert!(should_update_last_shut_from_hotplug(
            0x0000_0000,
            0x0000_0001,
            0x0000_0000,
            0x0000_0000
        ));
    }

    #[test]
    fn should_update_from_hotplug_port0_hi_only() {
        // Port 0 HI has HPD, LOW is 0 (some boards only show HPD on HI alias)
        assert!(should_update_last_shut_from_hotplug(
            0x0000_0000,
            0x0000_0000,
            0x0000_0001,
            0x0000_0000
        ));
    }

    #[test]
    fn should_update_from_hotplug_port1_hi_only() {
        // Port 1 HI has HPD, LOW is 0
        assert!(should_update_last_shut_from_hotplug(
            0x0000_0000,
            0x0000_0000,
            0x0000_0000,
            0x0000_0001
        ));
    }

    #[test]
    fn should_not_update_from_hotplug_all_down() {
        // All four windows show no HPD (bit 0 clear)
        assert!(!should_update_last_shut_from_hotplug(
            0x0000_0000,
            0x0000_0000,
            0x0000_0000,
            0x0000_0000
        ));
    }

    #[test]
    fn should_not_update_from_hotplug_other_bits_set() {
        // Other bits set but not bit 0 (HPD)
        assert!(!should_update_last_shut_from_hotplug(
            0xFFFF_FFFE,
            0xFFFF_FFFE,
            0xFFFF_FFFE,
            0xFFFF_FFFE
        ));
    }

    #[test]
    fn should_not_update_from_hotplug_miss_low() {
        // MISS (0xffffffff) on LOW windows - faulting read, not connected
        assert!(!should_update_last_shut_from_hotplug(
            0xFFFF_FFFF,
            0xFFFF_FFFF,
            0x0000_0000,
            0x0000_0000
        ));
    }

    #[test]
    fn should_not_update_from_hotplug_miss_hi() {
        // MISS (0xffffffff) on HI windows - faulting read, not connected
        assert!(!should_update_last_shut_from_hotplug(
            0x0000_0000,
            0x0000_0000,
            0xFFFF_FFFF,
            0xFFFF_FFFF
        ));
    }

    #[test]
    fn should_not_update_from_hotplug_miss_all() {
        // MISS (0xffffffff) on all windows - all faulting reads
        assert!(!should_update_last_shut_from_hotplug(
            0xFFFF_FFFF,
            0xFFFF_FFFF,
            0xFFFF_FFFF,
            0xFFFF_FFFF
        ));
    }
}
