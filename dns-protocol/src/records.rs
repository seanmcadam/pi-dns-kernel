//! Local-record dump parsing, strict IPv4, rdata text, and SERVFAIL replies.
//!
//! The EL0 resolver still owns sockets, the cache, the block syscall, the
//! health walk, and every other syscall. These helpers are the pure text
//! and packet transforms that used to live only in that binary.

#[cfg(not(feature = "std"))]
use alloc::{
    string::{String, ToString},
    vec::Vec,
};

use crate::{DnsPacket, RData};

/// In-flight forwards. A 50 qps mix is a bit over half upstream, and each
/// one can sit for the 2 s wait, so eight slots SERVFAIL almost every new
/// forward while the table is busy. 128 covers that mix with room for a
/// slow resolver. Past this, the query gets SERVFAIL.
pub const MAX_PENDING: usize = 128;

/// One line from the local-record dump: `name kind value [ttl]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordLine {
    pub name: String,
    pub kind: String,
    pub value: String,
    pub ttl: u32,
}

/// Strict dotted IPv4. Each octet is 1..=3 ASCII digits and at most 255.
/// Leading zeros are accepted (`01.002.3.4`). Whitespace, a trailing dot,
/// a missing octet, a fifth octet, and a non-digit are rejected.
pub fn parse_ipv4_strict(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.split('.');
    let mut out = [0u8; 4];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        None
    } else {
        Some(out)
    }
}

/// Parse a configured IPv6 address.
pub fn parse_ipv6(text: &str) -> Option<[u8; 16]> {
    text.parse::<core::net::Ipv6Addr>()
        .ok()
        .map(|addr| addr.octets())
}

/// Parse a local-record dump. Blank lines and lines with fewer than three
/// whitespace-separated fields are skipped. A missing or unparsable TTL
/// becomes 300. Extra fields after the TTL are ignored. Unknown kinds are
/// kept; the lookup skips them later.
pub fn parse_record_dump(text: &str) -> Vec<RecordLine> {
    let mut records = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(kind) = parts.next() else { continue };
        let Some(value) = parts.next() else { continue };
        let ttl = parts
            .next()
            .and_then(|text| text.parse().ok())
            .unwrap_or(300);
        records.push(RecordLine {
            name: name.to_string(),
            kind: kind.to_string(),
            value: value.to_string(),
            ttl,
        });
    }
    records
}

/// Rdata text for a local record. `A` uses [`parse_ipv4_strict`]. `AAAA`
/// uses [`parse_ipv6`]. `CNAME` and `PTR` keep the value as written. Any
/// other kind is rejected.
pub fn parse_rdata(kind: &str, value: &str) -> Option<RData> {
    match kind {
        "A" => parse_ipv4_strict(value).map(RData::A),
        "AAAA" => parse_ipv6(value).map(RData::AAAA),
        "CNAME" => Some(RData::CNAME(value.to_string())),
        "PTR" => Some(RData::PTR(value.to_string())),
        _ => None,
    }
}

/// True while the pending-forward table still has a free slot.
pub fn forward_room(pending: usize) -> bool {
    pending < MAX_PENDING
}

/// Push `item` when the forward queue still has a free slot. Returns
/// false and leaves `queue` unchanged when it already holds `MAX_PENDING`.
pub fn push_forward<T>(queue: &mut Vec<T>, item: T) -> bool {
    if !forward_room(queue.len()) {
        return false;
    }
    queue.push(item);
    true
}

/// SERVFAIL built from the original query bytes. `None` when the query
/// does not parse.
pub fn servfail_from_query(original: &[u8]) -> Option<Vec<u8>> {
    let query = DnsPacket::parse(original).ok()?;
    error_response(&query, 2)
}

/// Error reply that copies the query id, RD bit, and first question.
/// QR and RA are set. Opcode stays 0, matching `DnsPacket::new`.
pub fn error_response(query: &DnsPacket, rcode: u8) -> Option<Vec<u8>> {
    let mut response = DnsPacket::new(query.header.id);
    response.header.qr = true;
    response.header.rd = query.header.rd;
    response.header.ra = true;
    response.header.rcode = rcode;
    if let Some(question) = query.questions.first() {
        response.questions.push(question.clone());
    }
    response.to_bytes().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DnsPacket, QueryClass, QueryType, Question};

    fn query_bytes(id: u16, rd: bool, opcode: u8, name: &str) -> Vec<u8> {
        let mut packet = DnsPacket::new(id);
        packet.header.rd = rd;
        packet.header.opcode = opcode;
        packet.questions.push(Question {
            name: name.into(),
            qtype: QueryType::A,
            qclass: QueryClass::IN,
        });
        packet.to_bytes().expect("query")
    }

    #[test]
    fn parse_ipv4_strict_accepts_plain_and_leading_zeros() {
        assert_eq!(parse_ipv4_strict("192.0.2.10"), Some([192, 0, 2, 10]));
        assert_eq!(parse_ipv4_strict("0.0.0.0"), Some([0, 0, 0, 0]));
        assert_eq!(
            parse_ipv4_strict("255.255.255.255"),
            Some([255, 255, 255, 255])
        );
        assert_eq!(parse_ipv4_strict("01.002.3.4"), Some([1, 2, 3, 4]));
        assert_eq!(parse_ipv4_strict("000.000.000.000"), Some([0, 0, 0, 0]));
    }

    #[test]
    fn parse_ipv4_strict_rejects_malformed_text() {
        for bad in [
            "",
            "1.2.3",
            "1.2.3.4.5",
            "256.1.1.1",
            "1.2.3.256",
            "999.1.1.1",
            "1.2.3.",
            ".1.2.3.4",
            "1..2.3.4",
            "1.2.3.4.",
            " 1.2.3.4",
            "1.2.3.4 ",
            "1.2.3.4\n",
            "not-an-ip",
            "1.2.3.a",
            "1.2.3.4a",
            "0x1.2.3.4",
            "1.2.3.04a",
            "+1.2.3.4",
            "1.2.3.-4",
            "0001.2.3.4",
            "1.2.3.0000",
        ] {
            assert!(parse_ipv4_strict(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn parse_record_dump_reads_fields_and_default_ttl() {
        let records = parse_record_dump("pi4.local A 192.0.2.10\nwww CNAME pi4.local 60\n");
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0],
            RecordLine {
                name: "pi4.local".into(),
                kind: "A".into(),
                value: "192.0.2.10".into(),
                ttl: 300,
            }
        );
        assert_eq!(records[1].ttl, 60);
        assert_eq!(records[1].kind, "CNAME");
    }

    #[test]
    fn parse_record_dump_skips_blank_short_and_comment_only_lines() {
        let text = "\n  \n#\n# comment\nonly-name\nname A\nname A 192.0.2.1 30 extra ignored\n";
        let records = parse_record_dump(text);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "name");
        assert_eq!(records[0].ttl, 30);
    }

    #[test]
    fn parse_record_dump_bad_ttl_falls_back_to_300() {
        for ttl in ["-1", "4294967296", "300foo", "1.5", ""] {
            let line = format!("host A 192.0.2.1 {ttl}");
            let records = parse_record_dump(&line);
            if ttl.is_empty() {
                assert_eq!(records[0].ttl, 300, "{ttl:?}");
            } else {
                assert_eq!(records.len(), 1, "{ttl:?}");
                assert_eq!(records[0].ttl, 300, "{ttl:?}");
            }
        }
        assert_eq!(parse_record_dump("host A 192.0.2.1 +10")[0].ttl, 10);
        assert_eq!(parse_record_dump("host A 192.0.2.1 0")[0].ttl, 0);
        assert_eq!(
            parse_record_dump("host A 192.0.2.1 4294967295")[0].ttl,
            4_294_967_295
        );
    }

    #[test]
    fn parse_record_dump_keeps_unknown_kind_crlf_and_long_names() {
        let long = "a".repeat(300);
        let text = format!("host MX mail.example 30\r\n{long} A 192.0.2.1 10\r\n");
        let records = parse_record_dump(&text);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].kind, "MX");
        assert_eq!(records[1].name, long);
        assert_eq!(records[1].ttl, 10);
        assert!(parse_rdata(&records[0].kind, &records[0].value).is_none());
    }

    #[test]
    fn parse_record_dump_larger_than_2048_bytes() {
        let mut dump = String::new();
        let mut index = 0usize;
        while dump.len() <= 2048 {
            dump.push_str(&format!("h{index:04}.example.test A 192.0.2.1 300\n"));
            index += 1;
        }
        while dump.len() < 4096 {
            let line = format!("h{index:04}.example.test A 192.0.2.1 300\n");
            if dump.len() + line.len() > 4096 {
                break;
            }
            dump.push_str(&line);
            index += 1;
        }
        assert!(dump.len() > 2048, "len {}", dump.len());
        assert!(dump.len() <= 4096, "len {}", dump.len());
        let records = parse_record_dump(&dump);
        assert_eq!(records.len(), index);
        assert_eq!(records[0].name, "h0000.example.test");
        assert_eq!(records[0].kind, "A");
        assert_eq!(records[0].value, "192.0.2.1");
        let last = records.last().unwrap();
        assert_eq!(
            parse_rdata(&last.kind, &last.value),
            Some(RData::A([192, 0, 2, 1]))
        );
    }

    #[test]
    fn parse_rdata_covers_each_kind_and_malformed_values() {
        assert_eq!(
            parse_rdata("A", "192.0.2.10"),
            Some(RData::A([192, 0, 2, 10]))
        );
        assert_eq!(
            parse_rdata("AAAA", "2001:db8::1"),
            Some(RData::AAAA([
                0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
            ]))
        );
        assert_eq!(
            parse_rdata("AAAA", "::1"),
            Some(RData::AAAA([
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1
            ]))
        );
        assert_eq!(
            parse_rdata("CNAME", "pi4.local"),
            Some(RData::CNAME("pi4.local".into()))
        );
        assert_eq!(
            parse_rdata("PTR", "10.2.0.192.in-addr.arpa"),
            Some(RData::PTR("10.2.0.192.in-addr.arpa".into()))
        );
        for bad in ["1.2.3", "1.2.3.4.5", "999.1.1.1", "not-an-ip", ""] {
            assert!(parse_rdata("A", bad).is_none(), "{bad:?}");
        }
        assert_ne!(parse_rdata("A", "1.2.3"), Some(RData::A([1, 2, 3, 0])));
        assert_ne!(parse_rdata("A", "not-an-ip"), Some(RData::A([0, 0, 0, 0])));
        assert!(parse_rdata("AAAA", "192.0.2.1").is_none());
        assert!(parse_rdata("AAAA", "not-an-ip").is_none());
        assert!(parse_rdata("AAAA", "2001:db8:::1").is_none());
        assert!(parse_rdata("a", "192.0.2.1").is_none());
        assert!(parse_rdata("NS", "ns.example").is_none());
        assert!(parse_rdata("TXT", "hello").is_none());
        assert!(parse_rdata("", "192.0.2.1").is_none());
    }

    #[test]
    fn parse_ipv6_accepts_configured_text() {
        assert_eq!(
            parse_ipv6("2001:db8::1"),
            Some([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])
        );
        assert_eq!(
            parse_ipv6("::1"),
            Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])
        );
        assert_eq!(
            parse_ipv6("::ffff:192.0.2.1"),
            Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 0, 2, 1])
        );
        assert!(parse_ipv6("not-an-ip").is_none());
        assert!(parse_ipv6("").is_none());
        assert!(parse_ipv6("  ::1").is_none());
    }

    #[test]
    fn forward_table_accepts_until_it_is_full() {
        assert!(forward_room(0));
        assert!(forward_room(MAX_PENDING - 1));
        assert!(!forward_room(MAX_PENDING));
        assert!(!forward_room(MAX_PENDING + 1));
        assert!(!forward_room(usize::MAX));
        assert_eq!(MAX_PENDING, 128);
    }

    #[test]
    fn expired_forwards_beyond_64_all_enqueue_retries() {
        let mut queue = Vec::new();
        let count = 100usize;
        for index in 0..count {
            assert!(push_forward(&mut queue, index));
        }
        assert_eq!(queue.len(), count);
        assert!(queue.len() > 64);
        for (slot, item) in queue.iter().enumerate() {
            assert_eq!(*item, slot);
        }

        while queue.len() < MAX_PENDING {
            let next = queue.len();
            assert!(push_forward(&mut queue, next));
        }
        assert_eq!(queue.len(), MAX_PENDING);
        assert!(!push_forward(&mut queue, 999));
        assert_eq!(queue.len(), MAX_PENDING);
        assert_eq!(queue.last().copied(), Some(MAX_PENDING - 1));
    }

    #[test]
    fn servfail_from_truncated_and_empty_queries_is_none() {
        assert!(servfail_from_query(&[]).is_none());
        assert!(servfail_from_query(&[0u8; 11]).is_none());
        let mut truncated = query_bytes(0x1111, true, 0, "example.com");
        truncated.truncate(14);
        assert!(servfail_from_query(&truncated).is_none());
    }

    #[test]
    fn servfail_preserves_id_rd_and_sets_qr_ra_rcode() {
        let query = query_bytes(0xabcd, true, 0, "example.com");
        let bytes = servfail_from_query(&query).expect("servfail");
        let parsed = DnsPacket::parse(&bytes).expect("parse servfail");
        assert_eq!(parsed.header.id, 0xabcd);
        assert!(parsed.header.qr);
        assert!(parsed.header.rd);
        assert!(parsed.header.ra);
        assert_eq!(parsed.header.opcode, 0);
        assert_eq!(parsed.header.rcode, 2);
        assert_eq!(parsed.questions.len(), 1);
        assert_eq!(parsed.questions[0].name, "example.com");
        assert!(parsed.answers.is_empty());

        let query_rd0 = query_bytes(7, false, 0, "pi.local");
        let bytes = servfail_from_query(&query_rd0).expect("rd0");
        let parsed = DnsPacket::parse(&bytes).expect("parse rd0");
        assert_eq!(parsed.header.id, 7);
        assert!(!parsed.header.rd);
        assert!(parsed.header.qr);
        assert_eq!(parsed.header.rcode, 2);
    }

    #[test]
    fn servfail_from_query_with_nonzero_opcode_keeps_existing_opcode_zero() {
        // `error_response` builds from `DnsPacket::new`, which sets opcode 0.
        // The query opcode is parsed and then dropped. SERVFAIL bytes stay
        // the same as the EL0 helper.
        let query = query_bytes(0x2222, true, 1, "example.com");
        let parsed_query = DnsPacket::parse(&query).expect("query");
        assert_eq!(parsed_query.header.opcode, 1);
        let bytes = servfail_from_query(&query).expect("servfail");
        let parsed = DnsPacket::parse(&bytes).expect("parse");
        assert_eq!(parsed.header.id, 0x2222);
        assert_eq!(parsed.header.opcode, 0);
        assert!(parsed.header.qr);
        assert!(parsed.header.rd);
    }

    #[test]
    fn servfail_from_minimal_header_only_query_has_no_question() {
        let mut header_only = DnsPacket::new(0x3333);
        header_only.header.rd = true;
        let bytes = header_only.to_bytes().expect("header");
        assert_eq!(bytes.len(), 12);
        let fail = servfail_from_query(&bytes).expect("servfail");
        let parsed = DnsPacket::parse(&fail).expect("parse");
        assert_eq!(parsed.header.id, 0x3333);
        assert_eq!(parsed.header.rcode, 2);
        assert!(parsed.questions.is_empty());
    }

    #[test]
    fn servfail_from_oversized_query_with_trailing_bytes() {
        let mut query = query_bytes(0x4444, true, 0, "example.com");
        query.resize(600, 0);
        let fail = servfail_from_query(&query).expect("oversized still parses");
        let parsed = DnsPacket::parse(&fail).expect("parse");
        assert_eq!(parsed.header.id, 0x4444);
        assert_eq!(parsed.questions[0].name, "example.com");
        assert_eq!(parsed.header.rcode, 2);
        assert!(fail.len() < query.len());
    }

    #[test]
    fn error_response_rcode_is_written() {
        let query = DnsPacket::parse(&query_bytes(9, true, 0, "x.test")).unwrap();
        let bytes = error_response(&query, 3).expect("nxdomain");
        let parsed = DnsPacket::parse(&bytes).unwrap();
        assert_eq!(parsed.header.rcode, 3);
        assert_eq!(parsed.header.id, 9);
    }

    #[test]
    fn local_a_records_parse_strict_ipv4_and_skip_malformed_values() {
        assert_eq!(parse_ipv4_strict("192.0.2.10"), Some([192, 0, 2, 10]));
        assert_eq!(
            parse_rdata("A", "192.0.2.10"),
            Some(RData::A([192, 0, 2, 10]))
        );
        assert_eq!(
            parse_rdata("CNAME", "pi4.local"),
            Some(RData::CNAME("pi4.local".into()))
        );
        for bad in ["1.2.3", "1.2.3.4.5", "999.1.1.1", "not-an-ip", ""] {
            assert!(parse_ipv4_strict(bad).is_none(), "{bad:?}");
            assert!(parse_rdata("A", bad).is_none(), "{bad:?}");
        }
        assert!(parse_rdata("A", "1.2.3").is_none());
        assert_ne!(parse_rdata("A", "1.2.3"), Some(RData::A([1, 2, 3, 0])));
        assert_ne!(parse_rdata("A", "not-an-ip"), Some(RData::A([0, 0, 0, 0])));
    }
}
