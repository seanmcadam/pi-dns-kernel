#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(feature = "std")]
extern crate std;

extern crate alloc;

#[cfg(not(feature = "std"))]
use alloc::{string::String, vec::Vec};

mod builder;
mod check;
mod packet;
mod parser;

pub use builder::*;
pub use check::{choose_upstream_id, normalize_name, reply_question_matches};
pub use packet::*;
pub use parser::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_query() {
        // Example DNS query for "example.com" A record
        let query = vec![
            0x12, 0x34, // Transaction ID
            0x01, 0x00, // Flags: standard query
            0x00, 0x01, // Questions: 1
            0x00, 0x00, // Answer RRs: 0
            0x00, 0x00, // Authority RRs: 0
            0x00, 0x00, // Additional RRs: 0
            // Query: example.com
            0x07, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0x03, b'c', b'o', b'm',
            0x00, // End of name
            0x00, 0x01, // Type: A
            0x00, 0x01, // Class: IN
        ];

        let packet = DnsPacket::parse(&query).expect("Failed to parse query");
        assert_eq!(packet.header.id, 0x1234);
        assert!(!packet.header.qr);
        assert_eq!(packet.questions.len(), 1);
        assert_eq!(packet.questions[0].name, "example.com");
        assert_eq!(packet.questions[0].qtype, QueryType::A);
    }

    #[test]
    fn test_build_response() {
        let mut response = DnsPacket::new(0x1234);
        response.header.qr = true;
        response.header.aa = true;

        response.questions.push(Question {
            name: "example.com".into(),
            qtype: QueryType::A,
            qclass: QueryClass::IN,
        });

        response.answers.push(ResourceRecord {
            name: "example.com".into(),
            rtype: RecordType::A,
            rclass: RecordClass::IN,
            ttl: 300,
            rdata: RData::A([93, 184, 216, 34]),
        });

        let bytes = response.to_bytes().expect("Failed to build response");
        assert!(bytes.len() > 12); // At least header size

        // Parse it back
        let parsed = DnsPacket::parse(&bytes).expect("Failed to parse built packet");
        assert_eq!(parsed.header.id, 0x1234);
        assert_eq!(parsed.answers.len(), 1);
    }

    #[test]
    fn test_name_compression() {
        // Test that name compression works correctly
        let mut packet = DnsPacket::new(0x5678);
        packet.header.qr = true;

        packet.questions.push(Question {
            name: "www.example.com".into(),
            qtype: QueryType::A,
            qclass: QueryClass::IN,
        });

        packet.answers.push(ResourceRecord {
            name: "www.example.com".into(),
            rtype: RecordType::CNAME,
            rclass: RecordClass::IN,
            ttl: 300,
            rdata: RData::CNAME("example.com".into()),
        });

        packet.answers.push(ResourceRecord {
            name: "example.com".into(),
            rtype: RecordType::A,
            rclass: RecordClass::IN,
            ttl: 300,
            rdata: RData::A([93, 184, 216, 34]),
        });

        let bytes = packet.to_bytes().expect("Failed to build packet");
        let parsed = DnsPacket::parse(&bytes).expect("Failed to parse");

        assert_eq!(parsed.answers.len(), 2);
        assert_eq!(parsed.answers[0].name, "www.example.com");
        assert_eq!(parsed.answers[1].name, "example.com");
    }

    fn query_with_qname(qname: &[u8]) -> Vec<u8> {
        let mut query = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        query.extend_from_slice(qname);
        query.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        query
    }

    fn encode_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn response_with_rdata(rtype: u16, rdata: &[u8], trailing: &[u8]) -> Vec<u8> {
        let mut packet = vec![
            0x12, 0x34, 0x80, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        packet.extend_from_slice(&encode_name("example.com"));
        packet.extend_from_slice(&rtype.to_be_bytes());
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.extend_from_slice(&[0xC0, 0x0C]);
        packet.extend_from_slice(&rtype.to_be_bytes());
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.extend_from_slice(&300u32.to_be_bytes());
        packet.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        packet.extend_from_slice(rdata);
        packet.extend_from_slice(trailing);
        packet
    }

    fn txt_answer(text: &str) -> DnsPacket {
        let mut packet = DnsPacket::new(0x1234);
        packet.header.qr = true;
        packet.questions.push(Question {
            name: "example.com".into(),
            qtype: QueryType::TXT,
            qclass: QueryClass::IN,
        });
        packet.answers.push(ResourceRecord {
            name: "example.com".into(),
            rtype: RecordType::TXT,
            rclass: RecordClass::IN,
            ttl: 60,
            rdata: RData::TXT(text.into()),
        });
        packet
    }

    #[test]
    fn parse_name_accepts_63_byte_label() {
        let label = "a".repeat(63);
        let mut qname = vec![63];
        qname.extend_from_slice(label.as_bytes());
        qname.push(0);
        let packet = DnsPacket::parse(&query_with_qname(&qname)).expect("63-byte label");
        assert_eq!(packet.questions[0].name, label);
    }

    #[test]
    fn parse_name_rejects_64_byte_label_and_reserved_bits() {
        let mut qname = vec![64];
        qname.extend_from_slice("a".repeat(64).as_bytes());
        qname.push(0);
        assert!(matches!(
            DnsPacket::parse(&query_with_qname(&qname)),
            Err(ParseError::InvalidFormat)
        ));

        for reserved in [0x40, 0x41, 0x80, 0xBF] {
            let qname = [reserved, b'a', 0];
            assert!(matches!(
                DnsPacket::parse(&query_with_qname(&qname)),
                Err(ParseError::InvalidFormat)
            ));
        }
    }

    #[test]
    fn parse_name_rejects_invalid_utf8_label_byte() {
        let qname = [0x01, 0x80, 0x00];
        assert!(matches!(
            DnsPacket::parse(&query_with_qname(&qname)),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn parse_name_round_trips_ascii_and_utf8() {
        for name in ["example.com", "café.example"] {
            let query = query_with_qname(&encode_name(name));
            let packet = DnsPacket::parse(&query).expect("valid name");
            assert_eq!(packet.questions[0].name, name);
            let rebuilt = packet.to_bytes().expect("rebuild");
            assert_eq!(rebuilt.len(), query.len());
            assert_eq!(rebuilt, query);
        }
    }

    #[test]
    fn name_rdata_must_fill_rdlength() {
        // Trailing bytes after a terminator would otherwise be ignored, and an
        // unterminated name would otherwise walk into the following bytes.
        let trailing = [0x00, 0x00, 0x01, 0x00, 0x01];
        for rtype in [
            RecordType::CNAME as u16,
            RecordType::NS as u16,
            RecordType::PTR as u16,
        ] {
            let unterminated = response_with_rdata(rtype, &[1, b'a', b'b'], &trailing);
            assert!(matches!(
                DnsPacket::parse(&unterminated),
                Err(ParseError::InvalidFormat)
            ));

            let trailing_rdata = response_with_rdata(rtype, &[1, b'a', 0, 0], &trailing);
            assert!(matches!(
                DnsPacket::parse(&trailing_rdata),
                Err(ParseError::InvalidFormat)
            ));
        }

        let mx_unterminated = response_with_rdata(
            RecordType::MX as u16,
            &[0x00, 0x0A, 1, b'a', b'b'],
            &trailing,
        );
        assert!(matches!(
            DnsPacket::parse(&mx_unterminated),
            Err(ParseError::InvalidFormat)
        ));

        let mx_trailing = response_with_rdata(
            RecordType::MX as u16,
            &[0x00, 0x0A, 1, b'a', 0, 0],
            &trailing,
        );
        assert!(matches!(
            DnsPacket::parse(&mx_trailing),
            Err(ParseError::InvalidFormat)
        ));
    }

    #[test]
    fn compressed_cname_and_mx_pointing_backward_parse() {
        let cname = response_with_rdata(RecordType::CNAME as u16, &[0xC0, 0x0C], &[]);
        let parsed = DnsPacket::parse(&cname).expect("compressed CNAME");
        assert_eq!(parsed.answers[0].rdata, RData::CNAME("example.com".into()));

        let mx = response_with_rdata(RecordType::MX as u16, &[0x00, 0x0A, 0xC0, 0x0C], &[]);
        let parsed = DnsPacket::parse(&mx).expect("compressed MX");
        assert_eq!(
            parsed.answers[0].rdata,
            RData::MX {
                priority: 10,
                exchange: "example.com".into(),
            }
        );
    }

    #[test]
    fn txt_encoding_uses_rfc1035_character_strings() {
        let empty = txt_answer("").to_bytes().expect("empty TXT");
        let parsed = DnsPacket::parse(&empty).expect("parse empty TXT");
        assert_eq!(parsed.answers[0].rdata, RData::Unknown(vec![0]));

        let text_255 = "a".repeat(255);
        let bytes_255 = txt_answer(&text_255).to_bytes().expect("255-byte TXT");
        let parsed = DnsPacket::parse(&bytes_255).expect("parse 255-byte TXT");
        match &parsed.answers[0].rdata {
            RData::Unknown(rdata) => {
                assert_eq!(rdata.len(), 256);
                assert_eq!(rdata[0], 255);
                assert_eq!(&rdata[1..], text_255.as_bytes());
            }
            other => panic!("expected Unknown TXT rdata, got {other:?}"),
        }

        let text_256 = "b".repeat(256);
        let bytes_256 = txt_answer(&text_256).to_bytes().expect("256-byte TXT");
        let parsed = DnsPacket::parse(&bytes_256).expect("parse 256-byte TXT");
        match &parsed.answers[0].rdata {
            RData::Unknown(rdata) => {
                assert_eq!(rdata.len(), 258);
                assert_eq!(rdata[0], 255);
                assert_eq!(&rdata[1..256], &text_256.as_bytes()[..255]);
                assert_eq!(rdata[256], 1);
                assert_eq!(rdata[257], b'b');
            }
            other => panic!("expected Unknown TXT rdata, got {other:?}"),
        }

        let too_long = txt_answer(&"c".repeat(65536));
        assert!(matches!(too_long.to_bytes(), Err(BuildError::InvalidData)));
    }
}
