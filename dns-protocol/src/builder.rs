use crate::packet::*;

use alloc::collections::BTreeMap;

#[cfg(not(feature = "std"))]
use alloc::{
    string::{String, ToString},
    vec::Vec,
};

#[derive(Debug)]
pub enum BuildError {
    InvalidData,
}

impl DnsPacket {
    pub fn to_bytes(&self) -> Result<Vec<u8>, BuildError> {
        let mut buffer = Vec::new();
        let mut name_map = BTreeMap::new();

        // Write header
        write_header(&mut buffer, self)?;

        // Write questions
        for question in &self.questions {
            write_question(&mut buffer, question, &mut name_map)?;
        }

        // Write answers
        for answer in &self.answers {
            write_resource_record(&mut buffer, answer, &mut name_map)?;
        }

        // Write authority
        for auth in &self.authority {
            write_resource_record(&mut buffer, auth, &mut name_map)?;
        }

        // Write additional
        for add in &self.additional {
            write_resource_record(&mut buffer, add, &mut name_map)?;
        }

        Ok(buffer)
    }
}

fn write_header(buffer: &mut Vec<u8>, packet: &DnsPacket) -> Result<(), BuildError> {
    let header = &packet.header;

    if packet.questions.len() > u16::MAX as usize
        || packet.answers.len() > u16::MAX as usize
        || packet.authority.len() > u16::MAX as usize
        || packet.additional.len() > u16::MAX as usize
    {
        return Err(BuildError::InvalidData);
    }

    buffer.extend_from_slice(&header.id.to_be_bytes());

    let mut flags: u16 = 0;
    if header.qr {
        flags |= 0x8000;
    }
    flags |= ((header.opcode as u16) & 0x0F) << 11;
    if header.aa {
        flags |= 0x0400;
    }
    if header.tc {
        flags |= 0x0200;
    }
    if header.rd {
        flags |= 0x0100;
    }
    if header.ra {
        flags |= 0x0080;
    }
    flags |= ((header.z as u16) & 0x07) << 4;
    flags |= (header.rcode as u16) & 0x0F;

    buffer.extend_from_slice(&flags.to_be_bytes());
    buffer.extend_from_slice(&(packet.questions.len() as u16).to_be_bytes());
    buffer.extend_from_slice(&(packet.answers.len() as u16).to_be_bytes());
    buffer.extend_from_slice(&(packet.authority.len() as u16).to_be_bytes());
    buffer.extend_from_slice(&(packet.additional.len() as u16).to_be_bytes());

    Ok(())
}

/// Split a presentation name into labels.
///
/// One trailing dot is the FQDN form and is dropped. The empty name and
/// `"."` are the root. Any other empty label is rejected: a zero length
/// on the wire terminates the name, so `"foo..bar"` would otherwise emit
/// a packet that does not parse back.
fn name_labels(name: &str) -> Result<Vec<&str>, BuildError> {
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let parts: Vec<&str> = trimmed.split('.').collect();
    let mut wire_len = 1usize;
    for label in &parts {
        if label.is_empty() || label.len() > 63 {
            return Err(BuildError::InvalidData);
        }
        wire_len += 1 + label.len();
        if wire_len > 255 {
            return Err(BuildError::InvalidData);
        }
    }
    Ok(parts)
}

fn write_name(
    buffer: &mut Vec<u8>,
    name: &str,
    name_map: &mut BTreeMap<String, u16>,
) -> Result<(), BuildError> {
    let parts = name_labels(name)?;
    let canonical = parts.join(".");

    // Check for compression opportunity
    if let Some(&offset) = name_map.get(&canonical) {
        let pointer = 0xC000 | offset;
        buffer.extend_from_slice(&pointer.to_be_bytes());
        return Ok(());
    }

    // Try to compress suffix
    for i in 1..parts.len() {
        let suffix = parts[i..].join(".");
        if let Some(&offset) = name_map.get(&suffix) {
            // Write uncompressed prefix
            for part in parts.iter().take(i) {
                buffer.push(part.len() as u8);
                buffer.extend_from_slice(part.as_bytes());
            }
            // Write compression pointer
            let pointer = 0xC000 | offset;
            buffer.extend_from_slice(&pointer.to_be_bytes());
            return Ok(());
        }
    }

    // No compression, write full name. Compression pointers are 14 bits,
    // so a name that starts past offset 16383 cannot be a later target.
    let offset = buffer.len();
    if offset <= 0x3FFF {
        name_map.insert(canonical, offset as u16);
    }

    for label in parts {
        buffer.push(label.len() as u8);
        buffer.extend_from_slice(label.as_bytes());
    }
    buffer.push(0);

    Ok(())
}

fn write_question(
    buffer: &mut Vec<u8>,
    question: &Question,
    name_map: &mut BTreeMap<String, u16>,
) -> Result<(), BuildError> {
    write_name(buffer, &question.name, name_map)?;
    buffer.extend_from_slice(&(question.qtype as u16).to_be_bytes());
    buffer.extend_from_slice(&(question.qclass as u16).to_be_bytes());
    Ok(())
}

fn write_resource_record(
    buffer: &mut Vec<u8>,
    rr: &ResourceRecord,
    name_map: &mut BTreeMap<String, u16>,
) -> Result<(), BuildError> {
    write_name(buffer, &rr.name, name_map)?;
    buffer.extend_from_slice(&(rr.rtype as u16).to_be_bytes());
    buffer.extend_from_slice(&(rr.rclass as u16).to_be_bytes());
    buffer.extend_from_slice(&rr.ttl.to_be_bytes());

    // Write rdata
    let rdata_start = buffer.len();
    buffer.extend_from_slice(&[0, 0]); // Placeholder for length

    match &rr.rdata {
        RData::A(addr) => {
            buffer.extend_from_slice(addr);
        }
        RData::AAAA(addr) => {
            buffer.extend_from_slice(addr);
        }
        RData::CNAME(target) | RData::PTR(target) | RData::NS(target) => {
            write_name(buffer, target, name_map)?;
        }
        RData::MX { priority, exchange } => {
            buffer.extend_from_slice(&priority.to_be_bytes());
            write_name(buffer, exchange, name_map)?;
        }
        RData::TXT(text) => {
            if text.is_empty() {
                buffer.push(0u8);
            } else {
                for chunk in text.as_bytes().chunks(255) {
                    buffer.push(chunk.len() as u8);
                    buffer.extend_from_slice(chunk);
                }
            }
        }
        RData::Unknown(data) => {
            buffer.extend_from_slice(data);
        }
    }

    let rdata_len = buffer.len() - rdata_start - 2;
    if rdata_len > u16::MAX as usize {
        return Err(BuildError::InvalidData);
    }
    buffer[rdata_start] = (rdata_len >> 8) as u8;
    buffer[rdata_start + 1] = rdata_len as u8;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(name: &str) -> Question {
        Question {
            name: name.into(),
            qtype: QueryType::A,
            qclass: QueryClass::IN,
        }
    }

    fn record(name: &str, rtype: RecordType, rdata: RData) -> ResourceRecord {
        ResourceRecord {
            name: name.into(),
            rtype,
            rclass: RecordClass::IN,
            ttl: 60,
            rdata,
        }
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
    fn empty_packet_builds_a_twelve_byte_header() {
        let packet = DnsPacket::new(0xABCD);
        let bytes = packet.to_bytes().expect("empty");
        assert_eq!(bytes.len(), 12);
        assert_eq!(&bytes[0..2], &[0xAB, 0xCD]);
        let parsed = DnsPacket::parse(&bytes).expect("parse empty");
        assert_eq!(parsed.header.id, 0xABCD);
        assert!(parsed.header.rd);
        assert!(!parsed.header.qr);
    }

    #[test]
    fn header_flag_bits_are_written() {
        let mut packet = DnsPacket::new(1);
        packet.header.qr = true;
        packet.header.opcode = 2;
        packet.header.aa = true;
        packet.header.tc = true;
        packet.header.rd = true;
        packet.header.ra = true;
        packet.header.z = 5;
        packet.header.rcode = 3;
        let bytes = packet.to_bytes().expect("flags");
        let parsed = DnsPacket::parse(&bytes).expect("parse flags");
        assert!(parsed.header.qr);
        assert_eq!(parsed.header.opcode, 2);
        assert!(parsed.header.aa);
        assert!(parsed.header.tc);
        assert!(parsed.header.rd);
        assert!(parsed.header.ra);
        assert_eq!(parsed.header.z, 5);
        assert_eq!(parsed.header.rcode, 3);
    }

    #[test]
    fn opcode_z_and_rcode_are_masked_to_their_field_widths() {
        let mut packet = DnsPacket::new(1);
        packet.header.opcode = 16;
        packet.header.z = 8;
        packet.header.rcode = 16;
        packet.header.rd = false;
        let bytes = packet.to_bytes().expect("mask");
        assert_eq!(bytes[2], 0);
        assert_eq!(bytes[3], 0);
    }

    #[test]
    fn every_record_type_and_class_in_round_trips() {
        let cases = [
            (RecordType::A, RData::A([1, 2, 3, 4])),
            (RecordType::AAAA, RData::AAAA([7; 16])),
            (RecordType::CNAME, RData::CNAME("cname.example.com".into())),
            (RecordType::PTR, RData::PTR("ptr.example.com".into())),
            (RecordType::NS, RData::NS("ns.example.com".into())),
            (
                RecordType::MX,
                RData::MX {
                    priority: 20,
                    exchange: "mx.example.com".into(),
                },
            ),
            (RecordType::TXT, RData::TXT("hello".into())),
            (RecordType::SOA, RData::Unknown(vec![9, 9, 9])),
            (RecordType::ANY, RData::Unknown(vec![])),
        ];
        for (rtype, rdata) in cases {
            let mut packet = DnsPacket::new(3);
            packet.header.qr = true;
            packet.questions.push(question("example.com"));
            packet
                .answers
                .push(record("example.com", rtype, rdata.clone()));
            packet.authority.push(record(
                "example.com",
                RecordType::NS,
                RData::NS("ns.example.com".into()),
            ));
            packet.additional.push(record(
                "ns.example.com",
                RecordType::A,
                RData::A([5, 5, 5, 5]),
            ));
            let bytes = packet.to_bytes().expect("record type");
            let parsed = DnsPacket::parse(&bytes).expect("parse record type");
            assert_eq!(parsed.answers[0].rtype, rtype);
            assert_eq!(parsed.answers[0].rclass, RecordClass::IN);
            match (&rdata, &parsed.answers[0].rdata) {
                (RData::TXT(text), RData::Unknown(raw)) => {
                    assert_eq!(raw[0] as usize, text.len());
                    assert_eq!(&raw[1..], text.as_bytes());
                }
                (expected, got) => assert_eq!(got, expected),
            }
            assert_eq!(parsed.authority.len(), 1);
            assert_eq!(parsed.additional.len(), 1);
        }
    }

    #[test]
    fn every_query_type_can_be_built() {
        for qtype in [
            QueryType::A,
            QueryType::NS,
            QueryType::CNAME,
            QueryType::SOA,
            QueryType::PTR,
            QueryType::MX,
            QueryType::TXT,
            QueryType::AAAA,
            QueryType::ANY,
        ] {
            let mut packet = DnsPacket::new(4);
            packet.questions.push(Question {
                name: "example.com".into(),
                qtype,
                qclass: QueryClass::IN,
            });
            let bytes = packet.to_bytes().expect("query type");
            let parsed = DnsPacket::parse(&bytes).expect("parse query type");
            assert_eq!(parsed.questions[0].qtype, qtype);
        }
    }

    #[test]
    fn exact_and_suffix_compression_round_trip() {
        let mut packet = DnsPacket::new(5);
        packet.questions.push(question("example.com"));
        packet.questions.push(question("www.example.com"));
        packet.questions.push(question("www.example.com"));
        let bytes = packet.to_bytes().expect("compress");
        assert!(bytes.windows(2).any(|w| w == [0xC0, 0x0C]));
        let parsed = DnsPacket::parse(&bytes).expect("parse compress");
        assert_eq!(parsed.questions[1].name, "www.example.com");
        assert_eq!(parsed.questions[2].name, "www.example.com");
    }

    #[test]
    fn label_of_63_bytes_builds_and_64_is_rejected() {
        let mut ok = DnsPacket::new(1);
        ok.questions.push(question(&"a".repeat(63)));
        let bytes = ok.to_bytes().expect("63");
        assert_eq!(
            DnsPacket::parse(&bytes).unwrap().questions[0].name.len(),
            63
        );

        let mut bad = DnsPacket::new(1);
        bad.questions.push(question(&"a".repeat(64)));
        assert!(matches!(bad.to_bytes(), Err(BuildError::InvalidData)));

        let mut suffix = DnsPacket::new(1);
        suffix.questions.push(question("example.com"));
        suffix
            .questions
            .push(question(&format!("{}.example.com", "a".repeat(64))));
        assert!(matches!(suffix.to_bytes(), Err(BuildError::InvalidData)));
    }

    #[test]
    fn name_wire_length_255_builds_and_256_is_rejected() {
        let mut ok = DnsPacket::new(1);
        ok.questions.push(question(&max_wire_name(0)));
        let bytes = ok.to_bytes().expect("255");
        assert_eq!(
            DnsPacket::parse(&bytes).unwrap().questions[0].name,
            max_wire_name(0)
        );

        let mut bad = DnsPacket::new(1);
        bad.questions.push(question(&max_wire_name(1)));
        assert!(matches!(bad.to_bytes(), Err(BuildError::InvalidData)));
    }

    #[test]
    fn root_and_trailing_dot_round_trip_and_empty_labels_are_rejected() {
        let mut root = DnsPacket::new(1);
        root.questions.push(question(""));
        let bytes = root.to_bytes().expect("root");
        assert_eq!(DnsPacket::parse(&bytes).unwrap().questions[0].name, "");

        let mut dot = DnsPacket::new(1);
        dot.questions.push(question("."));
        let bytes = dot.to_bytes().expect("dot root");
        assert_eq!(DnsPacket::parse(&bytes).unwrap().questions[0].name, "");

        let mut fqdn = DnsPacket::new(1);
        fqdn.questions.push(question("example.com."));
        let bytes = fqdn.to_bytes().expect("trailing dot");
        assert_eq!(
            DnsPacket::parse(&bytes).unwrap().questions[0].name,
            "example.com"
        );

        for name in [".example.com", "example..com", "example.com.."] {
            let mut packet = DnsPacket::new(1);
            packet.questions.push(question(name));
            assert!(
                matches!(packet.to_bytes(), Err(BuildError::InvalidData)),
                "{name}"
            );
        }
    }

    #[test]
    fn trailing_dot_compresses_against_the_same_name_without_it() {
        let mut packet = DnsPacket::new(1);
        packet.questions.push(question("example.com"));
        packet.questions.push(question("example.com."));
        let bytes = packet.to_bytes().expect("compress fqdn");
        let parsed = DnsPacket::parse(&bytes).expect("parse fqdn");
        assert_eq!(parsed.questions[0].name, "example.com");
        assert_eq!(parsed.questions[1].name, "example.com");
    }

    #[test]
    fn cname_target_with_invalid_label_is_rejected() {
        let mut packet = DnsPacket::new(1);
        packet.answers.push(record(
            "example.com",
            RecordType::CNAME,
            RData::CNAME("a".repeat(64)),
        ));
        assert!(matches!(packet.to_bytes(), Err(BuildError::InvalidData)));
    }

    #[test]
    fn unknown_rdata_of_65535_builds_and_65536_is_rejected() {
        let mut ok = DnsPacket::new(1);
        ok.answers
            .push(record("a", RecordType::SOA, RData::Unknown(vec![0; 65535])));
        let bytes = ok.to_bytes().expect("65535");
        assert_eq!(DnsPacket::parse(&bytes).unwrap().answers.len(), 1);

        let mut bad = DnsPacket::new(1);
        bad.answers
            .push(record("a", RecordType::SOA, RData::Unknown(vec![0; 65536])));
        assert!(matches!(bad.to_bytes(), Err(BuildError::InvalidData)));
    }

    #[test]
    fn section_counts_above_u16_max_are_rejected() {
        let mut questions = DnsPacket::new(1);
        questions.questions = vec![question("a"); 65536];
        assert!(matches!(questions.to_bytes(), Err(BuildError::InvalidData)));

        let mut answers = DnsPacket::new(1);
        answers.answers = vec![record("a", RecordType::A, RData::A([1, 1, 1, 1])); 65536];
        assert!(matches!(answers.to_bytes(), Err(BuildError::InvalidData)));

        let mut authority = DnsPacket::new(1);
        authority.authority = vec![record("a", RecordType::NS, RData::NS("b".into())); 65536];
        assert!(matches!(authority.to_bytes(), Err(BuildError::InvalidData)));

        let mut additional = DnsPacket::new(1);
        additional.additional = vec![record("a", RecordType::A, RData::A([1, 1, 1, 1])); 65536];
        assert!(matches!(
            additional.to_bytes(),
            Err(BuildError::InvalidData)
        ));
    }

    #[test]
    fn names_first_written_past_the_14_bit_pointer_limit_are_not_compressed() {
        let mut packet = DnsPacket::new(9);
        packet.header.qr = true;
        packet.questions.push(Question {
            name: "q.example".into(),
            qtype: QueryType::TXT,
            qclass: QueryClass::IN,
        });
        let mut i = 0usize;
        loop {
            let len = packet.to_bytes().expect("pad").len();
            if len > 16400 {
                break;
            }
            packet.answers.push(record(
                &format!("n{i}.pad.test"),
                RecordType::TXT,
                RData::TXT("x".repeat(200)),
            ));
            i += 1;
            assert!(i < 200, "packet did not grow past 16KiB");
        }
        packet.answers.push(record(
            "late.unique.test",
            RecordType::A,
            RData::A([1, 1, 1, 1]),
        ));
        packet.answers.push(record(
            "late.unique.test",
            RecordType::A,
            RData::A([2, 2, 2, 2]),
        ));
        let bytes = packet.to_bytes().expect("late names");
        assert!(bytes.len() > 16383);
        let parsed = DnsPacket::parse(&bytes).expect("parse late names");
        let last = parsed.answers.last().unwrap();
        let prev = &parsed.answers[parsed.answers.len() - 2];
        assert_eq!(prev.name, "late.unique.test");
        assert_eq!(last.name, "late.unique.test");
        assert_eq!(last.rdata, RData::A([2, 2, 2, 2]));
    }

    #[test]
    fn built_udp_and_edns_sized_responses_parse() {
        let mut packet = DnsPacket::new(1);
        packet.header.qr = true;
        packet.questions.push(question("example.com"));
        packet.answers.push(record(
            "example.com",
            RecordType::TXT,
            RData::TXT("x".repeat(400)),
        ));
        let bytes = packet.to_bytes().expect("txt");
        assert!(bytes.len() < 512);
        DnsPacket::parse(&bytes).expect("parse small");

        let mut big = DnsPacket::new(1);
        big.header.qr = true;
        big.questions.push(Question {
            name: "example.com".into(),
            qtype: QueryType::TXT,
            qclass: QueryClass::IN,
        });
        for i in 0..8 {
            big.answers.push(record(
                &format!("n{i}.example.com"),
                RecordType::TXT,
                RData::TXT("y".repeat(200)),
            ));
        }
        let bytes = big.to_bytes().expect("edns");
        assert!(bytes.len() > 512);
        assert!(bytes.len() < 4096);
        DnsPacket::parse(&bytes).expect("parse edns");
    }

    #[test]
    fn invalid_names_in_answers_authority_additional_and_mx_are_rejected() {
        let mut answer = DnsPacket::new(1);
        answer.answers.push(record(
            &"a".repeat(64),
            RecordType::A,
            RData::A([1, 2, 3, 4]),
        ));
        assert!(matches!(answer.to_bytes(), Err(BuildError::InvalidData)));

        let mut authority = DnsPacket::new(1);
        authority.authority.push(record(
            "example.com",
            RecordType::NS,
            RData::NS("a".repeat(64)),
        ));
        assert!(matches!(authority.to_bytes(), Err(BuildError::InvalidData)));

        let mut additional = DnsPacket::new(1);
        additional
            .additional
            .push(record("bad..name", RecordType::A, RData::A([1, 2, 3, 4])));
        assert!(matches!(
            additional.to_bytes(),
            Err(BuildError::InvalidData)
        ));

        let mut mx = DnsPacket::new(1);
        mx.answers.push(record(
            "example.com",
            RecordType::MX,
            RData::MX {
                priority: 10,
                exchange: "mx..example.com".into(),
            },
        ));
        assert!(matches!(mx.to_bytes(), Err(BuildError::InvalidData)));
    }
}
