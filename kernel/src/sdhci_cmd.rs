//! SDHCI COMMAND register flags.
//!
//! Bit 3 is CRC check enable. Bit 4 is index check enable. Bit 5 is data
//! present. R3 (ACMD41, command 41) carries the OCR with all-1s in the
//! command index and CRC fields, so neither check bit is set. R2 has a CRC
//! and no index. Every other response has both checks.

const RESP_NONE: u16 = 0;
const RESP_136: u16 = 1;

const CRC_CHECK: u16 = 1 << 3;
const INDEX_CHECK: u16 = 1 << 4;
const DATA_PRESENT: u16 = 1 << 5;

/// Build the 16-bit SDHCI COMMAND word for `index`, response type, and data.
pub fn command_word(index: u32, resp: u16, data: bool) -> u16 {
    let mut cmd = ((index as u16) & 0x3f) << 8;
    cmd |= resp & 3;
    // R3 (ACMD41, command 41) has no CRC and no index. R2 has CRC but
    // no index. Every other response has both.
    if resp != RESP_NONE && index != 41 {
        cmd |= CRC_CHECK;
        if resp != RESP_136 {
            cmd |= INDEX_CHECK;
        }
    }
    if data {
        cmd |= DATA_PRESENT;
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESP_48: u16 = 2;
    const RESP_48_BUSY: u16 = 3;

    fn crc(cmd: u16) -> bool {
        cmd & CRC_CHECK != 0
    }

    fn index_check(cmd: u16) -> bool {
        cmd & INDEX_CHECK != 0
    }

    fn data_present(cmd: u16) -> bool {
        cmd & DATA_PRESENT != 0
    }

    fn resp_type(cmd: u16) -> u16 {
        cmd & 3
    }

    fn cmd_index(cmd: u16) -> u16 {
        (cmd >> 8) & 0x3f
    }

    #[test]
    fn acmd41_r3_skips_crc_and_index_checks() {
        let cmd = command_word(41, RESP_48, false);
        assert_eq!(cmd_index(cmd), 41);
        assert_eq!(resp_type(cmd), RESP_48);
        assert!(!crc(cmd));
        assert!(!index_check(cmd));
        assert!(!data_present(cmd));
        // Index 41, response 48, no check bits: 0x2902.
        assert_eq!(cmd, 0x2902);
    }

    #[test]
    fn cmd0_no_response_has_no_checks() {
        let cmd = command_word(0, RESP_NONE, false);
        assert_eq!(cmd_index(cmd), 0);
        assert_eq!(resp_type(cmd), RESP_NONE);
        assert!(!crc(cmd));
        assert!(!index_check(cmd));
        assert_eq!(cmd, 0x0000);
    }

    #[test]
    fn r1_r6_r7_enable_crc_and_index() {
        // CMD8 is R7, CMD3 is R6, CMD17 is R1. All use a 48-bit response.
        for index in [8u32, 3, 17, 55, 16] {
            let cmd = command_word(index, RESP_48, false);
            assert_eq!(cmd_index(cmd), index as u16);
            assert_eq!(resp_type(cmd), RESP_48);
            assert!(crc(cmd), "index {index}");
            assert!(index_check(cmd), "index {index}");
            assert!(!data_present(cmd), "index {index}");
        }
        // CMD8: index 8, CRC, index check, RESP_48 = 0x081a.
        assert_eq!(command_word(8, RESP_48, false), 0x081a);
    }

    #[test]
    fn r2_enables_crc_and_skips_index() {
        let cmd = command_word(2, RESP_136, false);
        assert_eq!(cmd_index(cmd), 2);
        assert_eq!(resp_type(cmd), RESP_136);
        assert!(crc(cmd));
        assert!(!index_check(cmd));
        // CMD2: index 2, CRC, RESP_136 = 0x0209.
        assert_eq!(cmd, 0x0209);
    }

    #[test]
    fn r1b_busy_enables_crc_and_index() {
        let cmd = command_word(7, RESP_48_BUSY, false);
        assert_eq!(cmd_index(cmd), 7);
        assert_eq!(resp_type(cmd), RESP_48_BUSY);
        assert!(crc(cmd));
        assert!(index_check(cmd));
        // CMD7: index 7, CRC, index check, RESP_48_BUSY = 0x071b.
        assert_eq!(cmd, 0x071b);
    }

    #[test]
    fn data_commands_set_the_data_present_bit() {
        let read = command_word(17, RESP_48, true);
        assert!(crc(read));
        assert!(index_check(read));
        assert!(data_present(read));
        // CMD17 with data: 0x113a.
        assert_eq!(read, 0x113a);

        let write = command_word(24, RESP_48, true);
        assert_eq!(write, 0x183a);
    }

    #[test]
    fn command_index_is_masked_to_six_bits() {
        let cmd = command_word(0x41, RESP_48, false);
        assert_eq!(cmd_index(cmd), 1);
        assert!(crc(cmd));
        assert!(index_check(cmd));
    }
}
