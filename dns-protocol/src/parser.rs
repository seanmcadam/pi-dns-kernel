use crate::packet::*;

#[cfg(not(feature = "std"))]
use alloc::{string::String, vec::Vec};

#[derive(Debug)]
pub enum ParseError {
    TooShort,
    InvalidFormat,
    UnsupportedType,
}

impl DnsPacket {
    pub fn parse(data: &[u8]) -> Result<Self, ParseError> {
        if data.len() < 12 {
            return Err(ParseError::TooShort);
        }

        let header = parse_header(data)?;
        let mut offset = 12;

        let mut questions = Vec::new();
        for _ in 0..header.qdcount {
            let (question, new_offset) = parse_question(data, offset)?;
            questions.push(question);
            offset = new_offset;
        }

        let mut answers = Vec::new();
        for _ in 0..header.ancount {
            let (rr, new_offset) = parse_resource_record(data, offset)?;
            answers.push(rr);
            offset = new_offset;
        }

        let mut authority = Vec::new();
        for _ in 0..header.nscount {
            let (rr, new_offset) = parse_resource_record(data, offset)?;
            authority.push(rr);
            offset = new_offset;
        }

        let mut additional = Vec::new();
        for _ in 0..header.arcount {
            // dig (and most resolvers) append an EDNS OPT pseudo-RR. Its type
            // and class are not a normal record, so skip anything we don't
            // understand instead of failing the whole query.
            let start = offset;
            match parse_resource_record(data, offset) {
                Ok((rr, new_offset)) => {
                    additional.push(rr);
                    offset = new_offset;
                }
                Err(ParseError::UnsupportedType) => {
                    offset = skip_resource_record(data, start)?;
                }
                Err(e) => return Err(e),
            }
        }

        Ok(DnsPacket {
            header,
            questions,
            answers,
            authority,
            additional,
        })
    }
}

fn parse_header(data: &[u8]) -> Result<Header, ParseError> {
    if data.len() < 12 {
        return Err(ParseError::TooShort);
    }

    let id = u16::from_be_bytes([data[0], data[1]]);
    let flags = u16::from_be_bytes([data[2], data[3]]);

    Ok(Header {
        id,
        qr: (flags & 0x8000) != 0,
        opcode: ((flags >> 11) & 0x0F) as u8,
        aa: (flags & 0x0400) != 0,
        tc: (flags & 0x0200) != 0,
        rd: (flags & 0x0100) != 0,
        ra: (flags & 0x0080) != 0,
        z: ((flags >> 4) & 0x07) as u8,
        rcode: (flags & 0x0F) as u8,
        qdcount: u16::from_be_bytes([data[4], data[5]]),
        ancount: u16::from_be_bytes([data[6], data[7]]),
        nscount: u16::from_be_bytes([data[8], data[9]]),
        arcount: u16::from_be_bytes([data[10], data[11]]),
    })
}

fn parse_name(data: &[u8], mut offset: usize) -> Result<(String, usize), ParseError> {
    let mut name = String::new();
    let mut jumped = false;
    let mut jump_offset = 0;
    let mut hops = 0u32;
    // RFC 1035: a domain name is at most 255 octets on the wire, including
    // the length bytes and the terminating zero. Count the expanded name so
    // a compression pointer cannot hide an oversized target.
    let mut wire_len = 1usize;

    loop {
        if offset >= data.len() {
            return Err(ParseError::TooShort);
        }

        let len = data[offset];

        if len == 0 {
            offset += 1;
            break;
        }

        if (len & 0xC0) == 0xC0 {
            // Compression pointer. A pointer that does not move backward,
            // or a chain longer than a name, loops forever and pins the
            // task. Garbage frames on a live LAN do this.
            if offset + 1 >= data.len() {
                return Err(ParseError::TooShort);
            }
            hops += 1;
            if hops > 16 {
                return Err(ParseError::InvalidFormat);
            }

            if !jumped {
                jump_offset = offset + 2;
            }

            let pointer = u16::from_be_bytes([len & 0x3F, data[offset + 1]]) as usize;
            if pointer >= offset {
                return Err(ParseError::InvalidFormat);
            }
            offset = pointer;
            jumped = true;
            continue;
        }

        if len > 63 {
            return Err(ParseError::InvalidFormat);
        }

        offset += 1;

        if offset + (len as usize) > data.len() {
            return Err(ParseError::TooShort);
        }

        wire_len += 1 + len as usize;
        if wire_len > 255 {
            return Err(ParseError::InvalidFormat);
        }

        if !name.is_empty() {
            name.push('.');
        }

        let label = core::str::from_utf8(&data[offset..offset + len as usize])
            .map_err(|_| ParseError::InvalidFormat)?;
        name.push_str(label);

        offset += len as usize;
    }

    let final_offset = if jumped { jump_offset } else { offset };
    Ok((name, final_offset))
}

fn parse_question(data: &[u8], offset: usize) -> Result<(Question, usize), ParseError> {
    let (name, mut offset) = parse_name(data, offset)?;

    if offset + 4 > data.len() {
        return Err(ParseError::TooShort);
    }

    let qtype = u16::from_be_bytes([data[offset], data[offset + 1]]);
    let qclass = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
    offset += 4;

    let qtype = QueryType::from_u16(qtype).ok_or(ParseError::UnsupportedType)?;
    let qclass = QueryClass::from_u16(qclass).ok_or(ParseError::UnsupportedType)?;

    Ok((
        Question {
            name,
            qtype,
            qclass,
        },
        offset,
    ))
}

/// First question as raw type and class. Answers are not parsed, so an
/// unfamiliar record later in the packet does not hide the question.
pub(crate) fn read_question(data: &[u8]) -> Result<(String, u16, u16), ParseError> {
    if data.len() < 12 {
        return Err(ParseError::TooShort);
    }
    let qdcount = u16::from_be_bytes([data[4], data[5]]);
    if qdcount == 0 {
        return Err(ParseError::InvalidFormat);
    }
    let (name, offset) = parse_name(data, 12)?;
    if offset + 4 > data.len() {
        return Err(ParseError::TooShort);
    }
    let qtype = u16::from_be_bytes([data[offset], data[offset + 1]]);
    let qclass = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
    Ok((name, qtype, qclass))
}

fn skip_resource_record(data: &[u8], offset: usize) -> Result<usize, ParseError> {
    let (_, mut offset) = parse_name(data, offset)?;
    if offset + 10 > data.len() {
        return Err(ParseError::TooShort);
    }
    let rdlength = u16::from_be_bytes([data[offset + 8], data[offset + 9]]) as usize;
    offset += 10;
    if offset + rdlength > data.len() {
        return Err(ParseError::TooShort);
    }
    Ok(offset + rdlength)
}

fn parse_resource_record(
    data: &[u8],
    offset: usize,
) -> Result<(ResourceRecord, usize), ParseError> {
    let (name, mut offset) = parse_name(data, offset)?;

    if offset + 10 > data.len() {
        return Err(ParseError::TooShort);
    }

    let rtype = u16::from_be_bytes([data[offset], data[offset + 1]]);
    let rclass = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
    let ttl = u32::from_be_bytes([
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ]);
    let rdlength = u16::from_be_bytes([data[offset + 8], data[offset + 9]]) as usize;
    offset += 10;

    if offset + rdlength > data.len() {
        return Err(ParseError::TooShort);
    }

    let rtype = RecordType::from_u16(rtype).ok_or(ParseError::UnsupportedType)?;
    let rclass = RecordClass::from_u16(rclass).ok_or(ParseError::UnsupportedType)?;

    let rdata = match rtype {
        RecordType::A => {
            if rdlength != 4 {
                return Err(ParseError::InvalidFormat);
            }
            let mut addr = [0u8; 4];
            addr.copy_from_slice(&data[offset..offset + 4]);
            RData::A(addr)
        }
        RecordType::AAAA => {
            if rdlength != 16 {
                return Err(ParseError::InvalidFormat);
            }
            let mut addr = [0u8; 16];
            addr.copy_from_slice(&data[offset..offset + 16]);
            RData::AAAA(addr)
        }
        RecordType::CNAME | RecordType::PTR | RecordType::NS => {
            let rdata_end = offset + rdlength;
            let (target, end) = match parse_name(&data[..rdata_end], offset) {
                Ok(parsed) => parsed,
                Err(ParseError::TooShort) => return Err(ParseError::InvalidFormat),
                Err(e) => return Err(e),
            };
            if end != rdata_end {
                return Err(ParseError::InvalidFormat);
            }
            match rtype {
                RecordType::CNAME => RData::CNAME(target),
                RecordType::PTR => RData::PTR(target),
                RecordType::NS => RData::NS(target),
                _ => unreachable!(),
            }
        }
        RecordType::MX => {
            if rdlength < 2 {
                return Err(ParseError::InvalidFormat);
            }
            let priority = u16::from_be_bytes([data[offset], data[offset + 1]]);
            let rdata_end = offset + rdlength;
            let (exchange, end) = match parse_name(&data[..rdata_end], offset + 2) {
                Ok(parsed) => parsed,
                Err(ParseError::TooShort) => return Err(ParseError::InvalidFormat),
                Err(e) => return Err(e),
            };
            if end != rdata_end {
                return Err(ParseError::InvalidFormat);
            }
            RData::MX { priority, exchange }
        }
        _ => {
            let mut rdata_bytes = Vec::new();
            rdata_bytes.extend_from_slice(&data[offset..offset + rdlength]);
            RData::Unknown(rdata_bytes)
        }
    };

    offset += rdlength;

    Ok((
        ResourceRecord {
            name,
            rtype,
            rclass,
            ttl,
            rdata,
        },
        offset,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.') {
            if label.is_empty() {
                continue;
            }
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn query_with_qname(qname: &[u8]) -> Vec<u8> {
        let mut query = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        query.extend_from_slice(qname);
        query.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        query
    }

    fn question_packet(name: &str, qtype: u16, qclass: u16) -> Vec<u8> {
        let mut query = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        query.extend_from_slice(&encode_name(name));
        query.extend_from_slice(&qtype.to_be_bytes());
        query.extend_from_slice(&qclass.to_be_bytes());
        query
    }

    fn response_with_answer(rtype: u16, rclass: u16, rdata: &[u8]) -> Vec<u8> {
        let mut packet = vec![
            0x12, 0x34, 0x80, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        packet.extend_from_slice(&encode_name("example.com"));
        packet.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        packet.extend_from_slice(&[0xC0, 0x0C]);
        packet.extend_from_slice(&rtype.to_be_bytes());
        packet.extend_from_slice(&rclass.to_be_bytes());
        packet.extend_from_slice(&300u32.to_be_bytes());
        packet.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        packet.extend_from_slice(rdata);
        packet
    }

    fn max_wire_name(extra_last: usize) -> String {
        format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61 + extra_last)
        )
    }

    #[test]
    fn empty_and_truncated_headers_are_too_short() {
        assert!(matches!(DnsPacket::parse(&[]), Err(ParseError::TooShort)));
        assert!(matches!(
            DnsPacket::parse(&[0; 11]),
            Err(ParseError::TooShort)
        ));
        assert!(matches!(
            DnsPacket::parse(&[0; 1]),
            Err(ParseError::TooShort)
        ));
    }

    #[test]
    fn header_only_packets_parse_when_counts_are_zero() {
        let packet = DnsPacket::parse(&[0; 12]).expect("header only");
        assert_eq!(packet.header.id, 0);
        assert!(packet.questions.is_empty());
        assert!(packet.answers.is_empty());
        assert!(packet.authority.is_empty());
        assert!(packet.additional.is_empty());
    }

    #[test]
    fn header_flags_round_trip_every_bit_group() {
        let mut raw = question_packet("example.com", 1, 1);
        raw[2] = 0xFF;
        raw[3] = 0xFF;
        let packet = DnsPacket::parse(&raw).expect("flags");
        assert!(packet.header.qr);
        assert_eq!(packet.header.opcode, 15);
        assert!(packet.header.aa);
        assert!(packet.header.tc);
        assert!(packet.header.rd);
        assert!(packet.header.ra);
        assert_eq!(packet.header.z, 7);
        assert_eq!(packet.header.rcode, 15);

        let rebuilt = packet.to_bytes().expect("rebuild flags");
        assert_eq!(&rebuilt[2..4], &[0xFF, 0xFF]);
    }

    #[test]
    fn section_counts_that_overrun_the_packet_are_too_short() {
        let mut qd = question_packet("example.com", 1, 1);
        qd[5] = 2;
        assert!(matches!(DnsPacket::parse(&qd), Err(ParseError::TooShort)));

        let mut an = question_packet("example.com", 1, 1);
        an[7] = 1;
        assert!(matches!(DnsPacket::parse(&an), Err(ParseError::TooShort)));

        let mut ns = question_packet("example.com", 1, 1);
        ns[9] = 1;
        assert!(matches!(DnsPacket::parse(&ns), Err(ParseError::TooShort)));

        let mut ar = question_packet("example.com", 1, 1);
        ar[11] = 1;
        assert!(matches!(DnsPacket::parse(&ar), Err(ParseError::TooShort)));

        let mut header = [0u8; 12];
        header[5] = 1;
        assert!(matches!(
            DnsPacket::parse(&header),
            Err(ParseError::TooShort)
        ));
    }

    #[test]
    fn extra_question_bytes_are_ignored_when_qdcount_is_zero() {
        let mut raw = question_packet("example.com", 1, 1);
        raw[5] = 0;
        let packet = DnsPacket::parse(&raw).expect("qdcount 0");
        assert!(packet.questions.is_empty());
    }

    #[test]
    fn question_truncated_before_type_or_class_is_too_short() {
        let mut raw = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        raw.extend_from_slice(&encode_name("a"));
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));
        raw.extend_from_slice(&[0x00, 0x01]);
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));
    }

    #[test]
    fn every_supported_query_type_and_class_in_parses() {
        for qtype in [1u16, 2, 5, 6, 12, 15, 16, 28, 255] {
            let packet = DnsPacket::parse(&question_packet("example.com", qtype, 1))
                .expect("supported qtype");
            assert_eq!(packet.questions[0].qtype as u16, qtype);
            assert_eq!(packet.questions[0].qclass, QueryClass::IN);
        }
        assert!(matches!(
            DnsPacket::parse(&question_packet("example.com", 99, 1)),
            Err(ParseError::UnsupportedType)
        ));
        assert!(matches!(
            DnsPacket::parse(&question_packet("example.com", 1, 3)),
            Err(ParseError::UnsupportedType)
        ));
        assert!(matches!(
            DnsPacket::parse(&question_packet("example.com", 1, 255)),
            Err(ParseError::UnsupportedType)
        ));
    }

    #[test]
    fn mixed_case_names_are_preserved() {
        let packet = DnsPacket::parse(&question_packet("ExAmPlE.CoM", 1, 1)).expect("mixed case");
        assert_eq!(packet.questions[0].name, "ExAmPlE.CoM");
    }

    #[test]
    fn root_name_parses_as_empty() {
        let packet = DnsPacket::parse(&query_with_qname(&encode_name(""))).expect("root");
        assert_eq!(packet.questions[0].name, "");
    }

    #[test]
    fn label_truncated_before_its_bytes_is_too_short() {
        assert!(matches!(
            DnsPacket::parse(&query_with_qname(&[5, b'a', b'b'])),
            Err(ParseError::TooShort)
        ));
        assert!(matches!(
            DnsPacket::parse(&query_with_qname(&[1])),
            Err(ParseError::TooShort)
        ));
    }

    #[test]
    fn name_wire_length_255_parses_and_256_is_rejected() {
        let ok = max_wire_name(0);
        assert_eq!(encode_name(&ok).len(), 255);
        let packet = DnsPacket::parse(&question_packet(&ok, 1, 1)).expect("255-octet name");
        assert_eq!(packet.questions[0].name, ok);

        let too_long = max_wire_name(1);
        assert_eq!(encode_name(&too_long).len(), 256);
        assert!(matches!(
            DnsPacket::parse(&question_packet(&too_long, 1, 1)),
            Err(ParseError::InvalidFormat)
        ));

        let longer = max_wire_name(2);
        assert_eq!(encode_name(&longer).len(), 257);
        assert!(matches!(
            DnsPacket::parse(&question_packet(&longer, 1, 1)),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn compression_pointer_forward_self_and_truncated_are_rejected() {
        let mut forward = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        forward.extend_from_slice(&[0xC0, 0x0E, 0x00, 0x01, 0x00, 0x01]);
        assert!(matches!(
            DnsPacket::parse(&forward),
            Err(ParseError::InvalidFormat)
        ));

        let mut self_ptr = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        self_ptr.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        assert!(matches!(
            DnsPacket::parse(&self_ptr),
            Err(ParseError::InvalidFormat)
        ));

        let truncated = [
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0,
        ];
        assert!(matches!(
            DnsPacket::parse(&truncated),
            Err(ParseError::TooShort)
        ));
    }

    #[test]
    fn pointer_into_the_header_that_runs_off_the_packet_is_too_short() {
        let mut raw = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        raw.extend_from_slice(&[0xC0, 0x00, 0x00, 0x01, 0x00, 0x01]);
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));
    }

    #[test]
    fn suffix_pointer_loop_and_mutual_loop_are_rejected() {
        let mut looped = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        looped.extend_from_slice(&[1, b'a', 0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        assert!(matches!(
            DnsPacket::parse(&looped),
            Err(ParseError::InvalidFormat)
        ));

        let mutual = vec![
            0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, b'x',
            0xC0, 16, 0xC0, 18, 0xC0, 16, 0x00, 0x01, 0x00, 0x01,
        ];
        assert!(matches!(
            DnsPacket::parse(&mutual),
            Err(ParseError::InvalidFormat)
        ));
    }

    fn hop_answers(count: u16) -> Vec<u8> {
        let mut packet = vec![0x12, 0x34, 0x80, 0x00, 0x00, 0x01];
        packet.extend_from_slice(&count.to_be_bytes());
        packet.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        packet.extend_from_slice(&encode_name("example.com"));
        packet.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        let mut prev = 12u16;
        for _ in 0..count {
            let at = packet.len() as u16;
            packet.extend_from_slice(&(0xC000 | prev).to_be_bytes());
            packet.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
            packet.extend_from_slice(&1u32.to_be_bytes());
            packet.extend_from_slice(&4u16.to_be_bytes());
            packet.extend_from_slice(&[1, 2, 3, 4]);
            prev = at;
        }
        packet
    }

    #[test]
    fn compression_pointer_chain_of_16_hops_parses_and_17_fails() {
        let ok = DnsPacket::parse(&hop_answers(16)).expect("16 hops");
        assert_eq!(ok.answers.len(), 16);
        assert_eq!(ok.answers[15].name, "example.com");

        assert!(matches!(
            DnsPacket::parse(&hop_answers(17)),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn compressed_name_that_expands_past_255_octets_is_rejected() {
        let long = max_wire_name(1);
        let mut packet = vec![
            0x12, 0x34, 0x80, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        packet.extend_from_slice(&encode_name("example.com"));
        packet.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        packet.extend_from_slice(&encode_name(&long));
        packet.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        packet.extend_from_slice(&1u32.to_be_bytes());
        packet.extend_from_slice(&4u16.to_be_bytes());
        packet.extend_from_slice(&[1, 2, 3, 4]);
        assert!(matches!(
            DnsPacket::parse(&packet),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn udp_512_and_edns_sized_packets_parse() {
        let mut raw = question_packet("example.com", 1, 1);
        raw.resize(512, 0);
        let packet = DnsPacket::parse(&raw).expect("512");
        assert_eq!(packet.questions[0].name, "example.com");

        raw.resize(1232, 0);
        DnsPacket::parse(&raw).expect("1232");
        raw.resize(4096, 0);
        DnsPacket::parse(&raw).expect("4096");
    }

    #[test]
    fn every_answer_type_the_parser_understands() {
        let a = DnsPacket::parse(&response_with_answer(1, 1, &[9, 9, 9, 9])).expect("A");
        assert_eq!(a.answers[0].rdata, RData::A([9, 9, 9, 9]));

        let aaaa_bytes = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let aaaa = DnsPacket::parse(&response_with_answer(28, 1, &aaaa_bytes)).expect("AAAA");
        assert_eq!(aaaa.answers[0].rdata, RData::AAAA(aaaa_bytes));

        let cname = DnsPacket::parse(&response_with_answer(
            5,
            1,
            &encode_name("alias.example.com"),
        ))
        .expect("CNAME");
        assert_eq!(
            cname.answers[0].rdata,
            RData::CNAME("alias.example.com".into())
        );

        let ptr = DnsPacket::parse(&response_with_answer(
            12,
            1,
            &encode_name("ptr.example.com"),
        ))
        .expect("PTR");
        assert_eq!(ptr.answers[0].rdata, RData::PTR("ptr.example.com".into()));

        let ns = DnsPacket::parse(&response_with_answer(2, 1, &encode_name("ns.example.com")))
            .expect("NS");
        assert_eq!(ns.answers[0].rdata, RData::NS("ns.example.com".into()));

        let mut mx_rdata = vec![0x00, 0x0A];
        mx_rdata.extend_from_slice(&encode_name("mx.example.com"));
        let mx = DnsPacket::parse(&response_with_answer(15, 1, &mx_rdata)).expect("MX");
        assert_eq!(
            mx.answers[0].rdata,
            RData::MX {
                priority: 10,
                exchange: "mx.example.com".into(),
            }
        );

        let txt = DnsPacket::parse(&response_with_answer(
            16,
            1,
            &[5, b'h', b'e', b'l', b'l', b'o'],
        ))
        .expect("TXT");
        assert_eq!(
            txt.answers[0].rdata,
            RData::Unknown(vec![5, b'h', b'e', b'l', b'l', b'o'])
        );

        let soa = DnsPacket::parse(&response_with_answer(6, 1, &[1, 2, 3])).expect("SOA");
        assert_eq!(soa.answers[0].rdata, RData::Unknown(vec![1, 2, 3]));

        let any = DnsPacket::parse(&response_with_answer(255, 1, &[])).expect("ANY");
        assert_eq!(any.answers[0].rdata, RData::Unknown(vec![]));
    }

    #[test]
    fn answer_type_class_and_rdata_errors() {
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(41, 1, &[])),
            Err(ParseError::UnsupportedType)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(1, 3, &[1, 2, 3, 4])),
            Err(ParseError::UnsupportedType)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(1, 1, &[1, 2, 3])),
            Err(ParseError::InvalidFormat)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(28, 1, &[1, 2, 3, 4])),
            Err(ParseError::InvalidFormat)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(15, 1, &[0])),
            Err(ParseError::InvalidFormat)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(5, 1, &[1, b'a'])),
            Err(ParseError::InvalidFormat)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(5, 1, &[1, 0x80, 0])),
            Err(ParseError::InvalidFormat)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(15, 1, &[0, 10, 1, 0x80, 0])),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn truncated_resource_record_header_or_rdata_is_too_short() {
        let mut raw = question_packet("example.com", 1, 1);
        raw[2] = 0x80;
        raw[7] = 1;
        raw.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01]);
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));

        let mut raw = response_with_answer(1, 1, &[1, 2, 3, 4]);
        raw.truncate(raw.len() - 2);
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));
    }

    #[test]
    fn authority_and_additional_records_parse() {
        let mut packet = DnsPacket::new(7);
        packet.header.qr = true;
        packet.questions.push(Question {
            name: "example.com".into(),
            qtype: QueryType::A,
            qclass: QueryClass::IN,
        });
        packet.authority.push(ResourceRecord {
            name: "example.com".into(),
            rtype: RecordType::NS,
            rclass: RecordClass::IN,
            ttl: 30,
            rdata: RData::NS("ns.example.com".into()),
        });
        packet.additional.push(ResourceRecord {
            name: "ns.example.com".into(),
            rtype: RecordType::A,
            rclass: RecordClass::IN,
            ttl: 30,
            rdata: RData::A([8, 8, 8, 8]),
        });
        packet.additional.push(ResourceRecord {
            name: "ns.example.com".into(),
            rtype: RecordType::AAAA,
            rclass: RecordClass::IN,
            ttl: 30,
            rdata: RData::AAAA([1; 16]),
        });
        let bytes = packet.to_bytes().expect("build");
        let parsed = DnsPacket::parse(&bytes).expect("parse");
        assert_eq!(parsed.authority.len(), 1);
        assert_eq!(parsed.additional.len(), 2);
        assert_eq!(
            parsed.authority[0].rdata,
            RData::NS("ns.example.com".into())
        );
        assert_eq!(parsed.additional[0].rdata, RData::A([8, 8, 8, 8]));
        assert_eq!(parsed.additional[1].rdata, RData::AAAA([1; 16]));
    }

    #[test]
    fn additional_opt_is_skipped_and_later_records_still_parse() {
        let mut raw = question_packet("example.com", 1, 1);
        raw[11] = 2;
        raw.extend_from_slice(&[
            0x00, 0x00, 41, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ]);
        raw.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        raw.extend_from_slice(&30u32.to_be_bytes());
        raw.extend_from_slice(&4u16.to_be_bytes());
        raw.extend_from_slice(&[4, 3, 2, 1]);
        let packet = DnsPacket::parse(&raw).expect("OPT then A");
        assert_eq!(packet.additional.len(), 1);
        assert_eq!(packet.additional[0].rdata, RData::A([4, 3, 2, 1]));
    }

    #[test]
    fn additional_known_type_with_bad_class_is_skipped() {
        let mut raw = question_packet("example.com", 1, 1);
        raw[11] = 1;
        raw.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x03]);
        raw.extend_from_slice(&30u32.to_be_bytes());
        raw.extend_from_slice(&4u16.to_be_bytes());
        raw.extend_from_slice(&[4, 3, 2, 1]);
        let packet = DnsPacket::parse(&raw).expect("skip CH A");
        assert!(packet.additional.is_empty());
    }

    #[test]
    fn truncated_or_invalid_additional_records_fail() {
        let mut raw = question_packet("example.com", 1, 1);
        raw[11] = 1;
        raw.extend_from_slice(&[0x00, 0x00, 41]);
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));

        let mut raw = question_packet("example.com", 1, 1);
        raw[11] = 1;
        raw.extend_from_slice(&[
            0x00, 0x00, 41, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 1, 2,
        ]);
        assert!(matches!(DnsPacket::parse(&raw), Err(ParseError::TooShort)));

        let mut raw = question_packet("example.com", 1, 1);
        raw[11] = 1;
        raw.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        raw.extend_from_slice(&30u32.to_be_bytes());
        raw.extend_from_slice(&1u16.to_be_bytes());
        raw.push(9);
        assert!(matches!(
            DnsPacket::parse(&raw),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn nscount_mismatch_is_too_short() {
        let mut packet = DnsPacket::new(1);
        packet.header.qr = true;
        packet.questions.push(Question {
            name: "example.com".into(),
            qtype: QueryType::A,
            qclass: QueryClass::IN,
        });
        packet.authority.push(ResourceRecord {
            name: "example.com".into(),
            rtype: RecordType::NS,
            rclass: RecordClass::IN,
            ttl: 1,
            rdata: RData::NS("ns.example.com".into()),
        });
        let mut bytes = packet.to_bytes().expect("build");
        bytes[9] = 2;
        assert!(matches!(
            DnsPacket::parse(&bytes),
            Err(ParseError::TooShort)
        ));
    }

    #[test]
    fn read_question_rejects_short_headers_and_missing_type_bytes() {
        assert!(matches!(read_question(&[]), Err(ParseError::TooShort)));
        assert!(matches!(read_question(&[0; 11]), Err(ParseError::TooShort)));
        let mut raw = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 1, b'a', 0,
        ];
        assert!(matches!(read_question(&raw), Err(ParseError::TooShort)));
        raw.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        let (name, qtype, qclass) = read_question(&raw).expect("question");
        assert_eq!(name, "a");
        assert_eq!(qtype, 1);
        assert_eq!(qclass, 1);
    }

    #[test]
    fn mx_rdata_with_a_truncated_exchange_is_invalid() {
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(15, 1, &[0, 10, 1])),
            Err(ParseError::InvalidFormat)
        ));
        assert!(matches!(
            DnsPacket::parse(&response_with_answer(15, 1, &[0, 10, 0xC0])),
            Err(ParseError::InvalidFormat)
        ));
    }
}
