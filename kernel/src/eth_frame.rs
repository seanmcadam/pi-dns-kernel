//! Ethernet frame classification for the ARP and IPv4 counters.
//!
//! The counters look at the bytes. They never rewrite a frame. smoltcp
//! poll and the NIC DMA path stay in `net` and the board drivers.
//!
//! Host `cargo test --lib` does not compile the kernel binary. `fault-log`
//! includes this file so the host tests run.

/// What the RX/TX counters do with one Ethernet frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    ArpRequest,
    ArpReply,
    Ipv4Unicast,
    Other,
}

/// Classify one Ethernet frame for the ARP request, ARP reply, and IPv4
/// unicast counters. Frames shorter than 14 bytes, VLAN-tagged frames, and
/// unknown ethertypes are [`FrameKind::Other`]. A gratuitous ARP request
/// (target protocol address equals sender) is also `Other`.
pub fn classify_eth(frame: &[u8]) -> FrameKind {
    if frame.len() >= 42 && frame[12] == 0x08 && frame[13] == 0x06 {
        let spa = [frame[28], frame[29], frame[30], frame[31]];
        let tpa = [frame[38], frame[39], frame[40], frame[41]];
        if frame[20] == 0 && frame[21] == 1 && tpa != spa {
            return FrameKind::ArpRequest;
        }
        if frame[20] == 0 && frame[21] == 2 {
            return FrameKind::ArpReply;
        }
        return FrameKind::Other;
    }
    if frame.len() >= 14 && frame[12] == 0x08 && frame[13] == 0x00 && unicast_mac(&frame[..6]) {
        return FrameKind::Ipv4Unicast;
    }
    FrameKind::Other
}

/// True when `mac` is a six-byte unicast address. The group bit rejects
/// broadcast and multicast. A slice that is not six bytes is not unicast.
pub fn unicast_mac(mac: &[u8]) -> bool {
    mac.len() == 6 && mac[0] & 1 == 0 && mac != [0xff; 6]
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNICAST: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    const SRC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
    const BCAST: [u8; 6] = [0xff; 6];
    const MCAST: [u8; 6] = [0x01, 0x00, 0x5e, 0x00, 0x00, 0x01];
    const SPA: [u8; 4] = [10, 0, 2, 2];
    const TPA: [u8; 4] = [10, 0, 2, 15];

    fn eth(dst: [u8; 6], ethertype: [u8; 2], payload: usize) -> std::vec::Vec<u8> {
        let mut frame = std::vec![0u8; 14 + payload];
        frame[..6].copy_from_slice(&dst);
        frame[6..12].copy_from_slice(&SRC);
        frame[12] = ethertype[0];
        frame[13] = ethertype[1];
        frame
    }

    fn arp(opcode: u16, spa: [u8; 4], tpa: [u8; 4]) -> [u8; 42] {
        let mut frame = [0u8; 42];
        frame[..6].copy_from_slice(&BCAST);
        frame[6..12].copy_from_slice(&SRC);
        frame[12] = 0x08;
        frame[13] = 0x06;
        frame[20] = (opcode >> 8) as u8;
        frame[21] = opcode as u8;
        frame[28..32].copy_from_slice(&spa);
        frame[38..42].copy_from_slice(&tpa);
        frame
    }

    #[test]
    fn empty_and_short_frames_are_other() {
        assert_eq!(classify_eth(&[]), FrameKind::Other);
        assert_eq!(classify_eth(&[0u8; 1]), FrameKind::Other);
        assert_eq!(classify_eth(&[0u8; 13]), FrameKind::Other);
        let mut almost = eth(UNICAST, [0x08, 0x00], 0);
        almost.pop();
        assert_eq!(almost.len(), 13);
        assert_eq!(classify_eth(&almost), FrameKind::Other);
    }

    #[test]
    fn a_fourteen_byte_ipv4_unicast_is_counted() {
        let frame = eth(UNICAST, [0x08, 0x00], 0);
        assert_eq!(frame.len(), 14);
        assert_eq!(classify_eth(&frame), FrameKind::Ipv4Unicast);
    }

    #[test]
    fn vlan_tagged_frames_are_other() {
        let mut tagged = eth(UNICAST, [0x81, 0x00], 4);
        tagged[14] = 0x00;
        tagged[15] = 0x01;
        tagged[16] = 0x08;
        tagged[17] = 0x00;
        assert_eq!(classify_eth(&tagged), FrameKind::Other);
        let mut vlan_arp = [0u8; 46];
        vlan_arp[..6].copy_from_slice(&BCAST);
        vlan_arp[6..12].copy_from_slice(&SRC);
        vlan_arp[12] = 0x81;
        vlan_arp[13] = 0x00;
        vlan_arp[16] = 0x08;
        vlan_arp[17] = 0x06;
        assert_eq!(classify_eth(&vlan_arp), FrameKind::Other);
    }

    #[test]
    fn arp_ipv4_ipv6_and_unknown_ethertypes() {
        assert_eq!(classify_eth(&arp(1, SPA, TPA)), FrameKind::ArpRequest);
        assert_eq!(classify_eth(&arp(2, SPA, TPA)), FrameKind::ArpReply);
        assert_eq!(
            classify_eth(&eth(UNICAST, [0x08, 0x00], 20)),
            FrameKind::Ipv4Unicast
        );
        assert_eq!(
            classify_eth(&eth(UNICAST, [0x86, 0xdd], 20)),
            FrameKind::Other
        );
        assert_eq!(
            classify_eth(&eth(UNICAST, [0x88, 0xb5], 20)),
            FrameKind::Other
        );
        let mut short_arp = arp(1, SPA, TPA).to_vec();
        short_arp.truncate(41);
        assert_eq!(classify_eth(&short_arp), FrameKind::Other);
        assert_eq!(classify_eth(&arp(1, SPA, SPA)), FrameKind::Other);
        assert_eq!(classify_eth(&arp(3, SPA, TPA)), FrameKind::Other);
        let mut bad_opcode_hi = arp(1, SPA, TPA);
        bad_opcode_hi[20] = 1;
        assert_eq!(classify_eth(&bad_opcode_hi), FrameKind::Other);
    }

    #[test]
    fn ipv4_broadcast_and_multicast_destinations_are_other() {
        assert_eq!(classify_eth(&eth(BCAST, [0x08, 0x00], 0)), FrameKind::Other);
        assert_eq!(classify_eth(&eth(MCAST, [0x08, 0x00], 0)), FrameKind::Other);
        assert_eq!(
            classify_eth(&eth(UNICAST, [0x08, 0x00], 0)),
            FrameKind::Ipv4Unicast
        );
        let zero = [0u8; 6];
        assert_eq!(
            classify_eth(&eth(zero, [0x08, 0x00], 0)),
            FrameKind::Ipv4Unicast
        );
    }

    #[test]
    fn unicast_mac_checks_length_group_bit_and_broadcast() {
        assert!(unicast_mac(&UNICAST));
        assert!(unicast_mac(&[0, 0, 0, 0, 0, 0]));
        assert!(!unicast_mac(&BCAST));
        assert!(!unicast_mac(&MCAST));
        assert!(!unicast_mac(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00]));
        assert!(!unicast_mac(&UNICAST[..5]));
        assert!(!unicast_mac(&[]));
        let mut long = [0u8; 7];
        long[..6].copy_from_slice(&UNICAST);
        assert!(!unicast_mac(&long));
    }
}
