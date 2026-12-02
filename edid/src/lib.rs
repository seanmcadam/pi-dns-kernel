//! A small EDID 1.3 reader.
//!
//! The block is 128 bytes. The header is `00 FF FF FF FF FF FF 00`. Byte 127
//! makes the sum of the block zero modulo 256. The preferred timing is the
//! first detailed descriptor (offset 54) when its pixel clock is not zero.

#![cfg_attr(not(test), no_std)]

const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub width: u16,
    pub height: u16,
}

/// Preferred detailed timing. Pixel clock is in kilohertz. Porch fields
/// are the blanking split from the 18-byte descriptor at offset 54.
/// `interlace` is descriptor byte 17 bit 7. Polarity is valid when
/// `separate_sync` is set (byte 17 bit 4, digital separate sync): bit 2
/// is horizontal and bit 3 is vertical, 1 meaning positive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetailedTiming {
    pub pixel_clock_khz: u32,
    pub h_active: u16,
    pub h_blank: u16,
    pub h_front: u16,
    pub h_sync: u16,
    pub h_back: u16,
    pub v_active: u16,
    pub v_blank: u16,
    pub v_front: u16,
    pub v_sync: u16,
    pub v_back: u16,
    pub hsync_positive: bool,
    pub vsync_positive: bool,
    pub separate_sync: bool,
    pub interlace: bool,
}

impl DetailedTiming {
    pub fn h_total(self) -> u32 {
        u32::from(self.h_active) + u32::from(self.h_blank)
    }

    pub fn v_total(self) -> u32 {
        u32::from(self.v_active) + u32::from(self.v_blank)
    }

    /// Nearest integer refresh. Interlace doubles the field rate.
    pub fn refresh_hz(self) -> u32 {
        let ht = u64::from(self.h_total());
        let vt = u64::from(self.v_total());
        if ht == 0 || vt == 0 {
            return 0;
        }
        let mut num = u64::from(self.pixel_clock_khz) * 1000;
        if self.interlace {
            num = num.saturating_mul(2);
        }
        let den = ht * vt;
        ((num + den / 2) / den) as u32
    }
}

/// What [`parse`] decided about one EDID image (block 0, and block 1
/// when the caller passed it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub header_ok: bool,
    pub block0_csum_ok: bool,
    /// Extension count from byte 126. `None` when block 1 was not in `bytes`.
    pub block1_csum_ok: Option<bool>,
    pub timing: Option<DetailedTiming>,
    /// A sane descriptor was kept even though a present block failed its sum.
    pub kept_bad_csum: bool,
}

impl Report {
    pub fn ok(self) -> bool {
        self.timing.is_some()
    }

    /// `ok` when every present block sums to 0, otherwise `bad`.
    pub fn csum_tag(self) -> &'static str {
        let block1_ok = self.block1_csum_ok.unwrap_or(true);
        if self.block0_csum_ok && block1_ok {
            "ok"
        } else {
            "bad"
        }
    }
}

/// Read blocks 0 and, when `bytes` is at least 256 and byte 126 is non-zero,
/// block 1. A bad checksum is reported and does not hide a sane preferred
/// descriptor. A bad header or a display descriptor (pixel clock 0) yields
/// no timing.
pub fn parse(bytes: &[u8]) -> Report {
    if bytes.len() < 128 {
        return Report {
            header_ok: false,
            block0_csum_ok: false,
            block1_csum_ok: None,
            timing: None,
            kept_bad_csum: false,
        };
    }
    let header_ok = bytes[..8] == HEADER;
    let block0_csum_ok = block_sums_to_zero(&bytes[..128]);
    let extensions = bytes[126];
    let block1_csum_ok = if extensions == 0 {
        None
    } else if bytes.len() >= 256 {
        Some(block_sums_to_zero(&bytes[128..256]))
    } else {
        Some(false)
    };
    let timing = if header_ok {
        detailed(&bytes[54..72])
    } else {
        None
    };
    let csum_bad = !block0_csum_ok || block1_csum_ok == Some(false);
    Report {
        header_ok,
        block0_csum_ok,
        block1_csum_ok,
        kept_bad_csum: timing.is_some() && csum_bad,
        timing,
    }
}

fn block_sums_to_zero(block: &[u8]) -> bool {
    let mut sum = 0u16;
    let mut i = 0;
    while i < 128 && i < block.len() {
        sum = sum.wrapping_add(u16::from(block[i]));
        i += 1;
    }
    sum & 0xFF == 0
}

/// VESA detailed timing descriptor. `None` when the pixel clock is 0
/// (a monitor descriptor) or the blanking does not cover the sync.
fn detailed(d: &[u8]) -> Option<DetailedTiming> {
    if d.len() < 18 || (d[0] == 0 && d[1] == 0) {
        return None;
    }
    let clock_10khz = u32::from(d[0]) | (u32::from(d[1]) << 8);
    if clock_10khz == 0 {
        return None;
    }
    let h_active = u16::from(d[2]) | ((u16::from(d[4]) & 0xF0) << 4);
    let h_blank = u16::from(d[3]) | ((u16::from(d[4]) & 0x0F) << 8);
    let v_active = u16::from(d[5]) | ((u16::from(d[7]) & 0xF0) << 4);
    let v_blank = u16::from(d[6]) | ((u16::from(d[7]) & 0x0F) << 8);
    let h_front = u16::from(d[8]) | ((u16::from(d[11]) & 0xC0) << 2);
    let h_sync = u16::from(d[9]) | ((u16::from(d[11]) & 0x30) << 4);
    let v_front = u16::from(d[10] >> 4) | ((u16::from(d[11]) & 0x0C) << 2);
    let v_sync = u16::from(d[10] & 0x0F) | ((u16::from(d[11]) & 0x03) << 4);
    if h_active == 0 || v_active == 0 {
        return None;
    }
    let h_sync_span = h_front.checked_add(h_sync)?;
    let v_sync_span = v_front.checked_add(v_sync)?;
    if h_blank < h_sync_span || v_blank < v_sync_span {
        return None;
    }
    let flags = d[17];
    let separate_sync = flags & 0x10 != 0;
    Some(DetailedTiming {
        pixel_clock_khz: clock_10khz.saturating_mul(10),
        h_active,
        h_blank,
        h_front,
        h_sync,
        h_back: h_blank - h_sync_span,
        v_active,
        v_blank,
        v_front,
        v_sync,
        v_back: v_blank - v_sync_span,
        hsync_positive: separate_sync && flags & 0x02 != 0,
        vsync_positive: separate_sync && flags & 0x04 != 0,
        separate_sync,
        interlace: flags & 0x80 != 0,
    })
}

/// Preferred width and height, or `None` when the block is not a timing.
pub fn preferred(block: &[u8]) -> Option<Timing> {
    if block.len() < 128 {
        return None;
    }
    if block[..8] != HEADER {
        return None;
    }
    let mut sum = 0u16;
    let mut i = 0;
    while i < 128 {
        sum = sum.wrapping_add(block[i] as u16);
        i += 1;
    }
    if sum & 0xFF != 0 {
        return None;
    }
    let d = &block[54..72];
    // A zero pixel clock marks a display descriptor, not a video mode.
    if d[0] == 0 && d[1] == 0 {
        return None;
    }
    let width = (((d[4] as u16) & 0xF0) << 4) | d[2] as u16;
    let height = (((d[7] as u16) & 0xF0) << 4) | d[5] as u16;
    if width == 0 || height == 0 {
        return None;
    }
    Some(Timing { width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width_lo: u8, width_hi: u8, height_lo: u8, height_hi: u8) -> [u8; 128] {
        let mut block = [0u8; 128];
        block[..8].copy_from_slice(&HEADER);
        block[54] = 0xD0;
        block[55] = 0x1E;
        block[56] = width_lo;
        block[58] = width_hi;
        block[59] = height_lo;
        block[61] = height_hi;
        let mut sum = 0u16;
        let mut i = 0;
        while i < 127 {
            sum = sum.wrapping_add(block[i] as u16);
            i += 1;
        }
        block[127] = (0u16.wrapping_sub(sum) & 0xFF) as u8;
        block
    }

    #[test]
    fn reads_640x480() {
        // byte2 = 0x80 and the high nibble of byte4 = 2 -> 0x280.
        // byte5 = 0xE0 and the high nibble of byte7 = 1 -> 0x1E0.
        let block = sample(0x80, 0x20, 0xE0, 0x10);
        assert_eq!(
            preferred(&block),
            Some(Timing {
                width: 640,
                height: 480
            })
        );
    }

    #[test]
    fn rejects_a_bad_checksum() {
        let mut block = sample(0x80, 0x20, 0xE0, 0x10);
        block[127] ^= 0xFF;
        assert_eq!(preferred(&block), None);
    }

    #[test]
    fn rejects_a_bad_header_and_a_display_descriptor() {
        let mut block = sample(0x80, 0x20, 0xE0, 0x10);
        block[1] = 0;
        let sum_fix = {
            let mut sum = 0u16;
            for byte in &block[..127] {
                sum = sum.wrapping_add(*byte as u16);
            }
            (0u16.wrapping_sub(sum) & 0xFF) as u8
        };
        block[127] = sum_fix;
        assert_eq!(preferred(&block), None);
        let mut desc = sample(0x80, 0x20, 0xE0, 0x10);
        desc[54] = 0;
        desc[55] = 0;
        let mut sum = 0u16;
        for byte in &desc[..127] {
            sum = sum.wrapping_add(*byte as u16);
        }
        desc[127] = (0u16.wrapping_sub(sum) & 0xFF) as u8;
        assert_eq!(preferred(&desc), None);
    }

    /// `edid/edid.bin` from the Linux vc4 capture (HDMI-A-2, warm reboot).
    /// Not the raw dump: the 256 bytes are the fixture this test checks.
    const CAPTURED_EDID: [u8; 256] = [
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x28, 0xB4, 0x01, 0x00, 0x01, 0xEE, 0xFF,
        0xC0, 0x30, 0x23, 0x01, 0x03, 0x80, 0x47, 0x28, 0x78, 0x56, 0xEE, 0x91, 0xA3, 0x54, 0x4C,
        0x99, 0x26, 0x0F, 0x50, 0x54, 0x00, 0x00, 0x00, 0xD1, 0xC0, 0x81, 0xC0, 0x31, 0x80, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x02, 0x3A, 0x80, 0x18, 0x71, 0x38,
        0x2D, 0x40, 0x58, 0x2C, 0x45, 0x00, 0xC4, 0x8E, 0x21, 0x00, 0x00, 0x1E, 0x77, 0x33, 0x00,
        0xA0, 0x50, 0xD0, 0x2B, 0x20, 0x30, 0x20, 0x35, 0x00, 0x12, 0x2C, 0x21, 0x00, 0x00, 0x1A,
        0x00, 0x00, 0x00, 0xFD, 0x00, 0x17, 0x4C, 0x0F, 0x51, 0x11, 0x00, 0x0A, 0x20, 0x20, 0x20,
        0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0xFC, 0x00, 0x4A, 0x65, 0x74, 0x4B, 0x56, 0x4D, 0x20,
        0x76, 0x31, 0x0A, 0x20, 0x20, 0x20, 0x01, 0xD5, 0x02, 0x03, 0x22, 0xD1, 0x43, 0x10, 0x04,
        0x01, 0x23, 0x09, 0x07, 0x07, 0x83, 0x01, 0x00, 0x00, 0xE2, 0x00, 0xCF, 0xE4, 0x0D, 0x10,
        0x04, 0x01, 0xE3, 0x05, 0x00, 0x00, 0x65, 0x03, 0x0C, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xCF,
    ];

    #[test]
    fn captured_edid_is_1080p60() {
        let report = parse(&CAPTURED_EDID);
        assert!(report.header_ok);
        assert!(report.block0_csum_ok);
        assert_eq!(report.block1_csum_ok, Some(true));
        assert!(!report.kept_bad_csum);
        assert_eq!(report.csum_tag(), "ok");
        assert_eq!(
            report.timing,
            Some(DetailedTiming {
                pixel_clock_khz: 148_500,
                h_active: 1920,
                h_blank: 280,
                h_front: 88,
                h_sync: 44,
                h_back: 148,
                v_active: 1080,
                v_blank: 45,
                v_front: 4,
                v_sync: 5,
                v_back: 36,
                hsync_positive: true,
                vsync_positive: true,
                separate_sync: true,
                interlace: false,
            })
        );
        let timing = report.timing.unwrap();
        assert_eq!(timing.refresh_hz(), 60);
        assert_eq!(timing.h_total(), 2200);
        assert_eq!(timing.v_total(), 1125);
    }

    #[test]
    fn a_bad_checksum_still_parses_a_sane_descriptor() {
        let mut block = sample(0x80, 0x20, 0xE0, 0x10);
        block[127] ^= 0xFF;
        let report = parse(&block);
        assert!(!report.block0_csum_ok);
        assert!(report.kept_bad_csum);
        assert_eq!(report.csum_tag(), "bad");
        let timing = report.timing.expect("sane dtd");
        assert_eq!(timing.h_active, 640);
        assert_eq!(timing.v_active, 480);
        assert_eq!(preferred(&block), None);
    }

    #[test]
    fn malformed_inputs_have_no_timing() {
        assert!(!parse(&[]).header_ok);
        assert!(parse(&[0u8; 40]).timing.is_none());
        let mut bad_header = sample(0x80, 0x20, 0xE0, 0x10);
        bad_header[1] = 0;
        let mut sum = 0u16;
        for byte in &bad_header[..127] {
            sum = sum.wrapping_add(u16::from(*byte));
        }
        bad_header[127] = (0u16.wrapping_sub(sum) & 0xFF) as u8;
        let report = parse(&bad_header);
        assert!(!report.header_ok);
        assert!(report.block0_csum_ok);
        assert!(report.timing.is_none());
        assert!(!report.kept_bad_csum);

        let mut desc = sample(0x80, 0x20, 0xE0, 0x10);
        desc[54] = 0;
        desc[55] = 0;
        let mut sum = 0u16;
        for byte in &desc[..127] {
            sum = sum.wrapping_add(u16::from(*byte));
        }
        desc[127] = (0u16.wrapping_sub(sum) & 0xFF) as u8;
        assert!(parse(&desc).timing.is_none());

        let mut overflow = sample(0x80, 0x20, 0xE0, 0x10);
        // Front porch larger than the blanking interval.
        overflow[56] = 0x80;
        overflow[58] = 0x20;
        overflow[57] = 0x01;
        overflow[59] = 0;
        overflow[62] = 0x10;
        let mut sum = 0u16;
        for byte in &overflow[..127] {
            sum = sum.wrapping_add(u16::from(*byte));
        }
        overflow[127] = (0u16.wrapping_sub(sum) & 0xFF) as u8;
        assert!(parse(&overflow).timing.is_none());
    }
}
