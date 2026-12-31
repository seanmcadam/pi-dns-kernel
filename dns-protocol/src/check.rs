//! Upstream transaction ids and the question echoed in a reply.
//!
//! Probe ids use the high bit (`0x8000`). A forwarded query stays in the
//! other half. Name comparison lowercases ASCII and drops one trailing dot,
//! the same rules the resolver already uses for records and the block list.

#[cfg(not(feature = "std"))]
use alloc::string::String;

use crate::parser::read_question;

/// Lowercase ASCII and drop one trailing dot.
pub fn normalize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_uppercase() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    if out.ends_with('.') {
        out.pop();
    }
    out
}

/// Pick an upstream id from `draw`.
///
/// The result always has the high bit clear, so it is not a probe id.
/// `taken` rejects an id that a still-pending query already holds. A sample
/// that collides is discarded. After 32 collisions the next sample is a
/// starting point and the first free id at or after it is used. The pending
/// table is far smaller than the 32768-wide space.
pub fn choose_upstream_id(mut draw: impl FnMut() -> u16, taken: impl Fn(u16) -> bool) -> u16 {
    let mut spins = 0u32;
    while spins < 32 {
        let id = draw() & 0x7fff;
        if !taken(id) {
            return id;
        }
        spins += 1;
    }
    let start = draw() & 0x7fff;
    let mut id = start;
    let mut guard = 0u32;
    while guard < 0x8000 {
        if !taken(id) {
            return id;
        }
        id = id.wrapping_add(1) & 0x7fff;
        guard += 1;
    }
    start
}

/// True when `packet` is a response whose first question matches.
///
/// A parse failure, a missing question, or a different name, type, or class
/// is not a match. The caller leaves the pending query in place.
pub fn reply_question_matches(packet: &[u8], name: &str, qtype: u16, qclass: u16) -> bool {
    if packet.len() < 12 || packet[2] & 0x80 == 0 {
        return false;
    }
    let Ok((got_name, got_type, got_class)) = read_question(packet) else {
        return false;
    };
    normalize_name(&got_name) == normalize_name(name) && got_type == qtype && got_class == qclass
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DnsPacket, QueryClass, QueryType, Question};

    fn response(name: &str, qtype: QueryType) -> Vec<u8> {
        let mut packet = DnsPacket::new(0x1111);
        packet.header.qr = true;
        packet.header.rd = true;
        packet.header.ra = true;
        packet.questions.push(Question {
            name: name.into(),
            qtype,
            qclass: QueryClass::IN,
        });
        packet.to_bytes().expect("response")
    }

    #[test]
    fn upstream_ids_stay_outside_the_probe_range_and_skip_pending_ones() {
        let mut sample = 0x8001u16;
        let mut pending = Vec::new();
        let mut n = 0;
        while n < 64 {
            let id = choose_upstream_id(
                || {
                    let drawn = sample;
                    sample = sample.wrapping_add(1);
                    drawn
                },
                |id| pending.contains(&id),
            );
            assert_eq!(id & 0x8000, 0, "probe bit set on {id:#x}");
            assert!(!pending.contains(&id));
            pending.push(id);
            n += 1;
        }
        assert_eq!(pending.len(), 64);

        let masked = choose_upstream_id(|| 0xffff, |_| false);
        assert_eq!(masked, 0x7fff);
        assert_eq!(masked & 0x8000, 0);

        let mut calls = 0u32;
        let skipped = choose_upstream_id(
            || {
                calls += 1;
                0x00a5
            },
            |id| id == 0x00a5,
        );
        assert!(calls > 1);
        assert_eq!(skipped, 0x00a6);
        assert_eq!(skipped & 0x8000, 0);
    }

    #[test]
    fn a_mismatched_question_is_rejected_and_a_matching_one_is_accepted() {
        let ok = response("example.com", QueryType::A);
        assert!(reply_question_matches(&ok, "example.com", 1, 1));
        assert!(reply_question_matches(&ok, "Example.COM.", 1, 1));
        assert!(!reply_question_matches(&ok, "example.org", 1, 1));
        assert!(!reply_question_matches(&ok, "example.com", 28, 1));
        assert!(!reply_question_matches(&ok, "example.com", 1, 2));

        let mut query = ok.clone();
        query[2] &= !0x80;
        assert!(!reply_question_matches(&query, "example.com", 1, 1));

        let mut empty = ok.clone();
        empty[4] = 0;
        empty[5] = 0;
        assert!(!reply_question_matches(&empty, "example.com", 1, 1));
        assert!(!reply_question_matches(&ok[..11], "example.com", 1, 1));

        let mut raw = [0u8; 32];
        raw[2] = 0x80;
        raw[5] = 1;
        raw[12] = 7;
        raw[13..20].copy_from_slice(b"Example");
        raw[20] = 3;
        raw[21..24].copy_from_slice(b"COM");
        raw[26] = 1;
        raw[28] = 1;
        assert!(reply_question_matches(&raw, "example.com", 1, 1));
        raw[28] = 2;
        assert!(reply_question_matches(&raw, "example.com", 1, 2));
        assert!(!reply_question_matches(&raw, "example.com", 1, 1));
    }

    #[test]
    fn normalize_name_lowercases_ascii_and_drops_one_trailing_dot() {
        assert_eq!(normalize_name(""), "");
        assert_eq!(normalize_name("."), "");
        assert_eq!(normalize_name("EXAMPLE.COM"), "example.com");
        assert_eq!(normalize_name("Example.COM."), "example.com");
        assert_eq!(normalize_name("Example.COM.."), "example.com.");
        assert_eq!(normalize_name("café.EXAMPLE"), "café.example");
        assert_eq!(normalize_name("A"), "a");
        assert_eq!(normalize_name("z"), "z");
    }

    #[test]
    fn choose_upstream_id_scans_after_collisions_and_wraps() {
        let draws = [
            0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe,
            0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe,
            0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe, 0x7ffe,
        ];
        let mut i = 0usize;
        let id = choose_upstream_id(
            || {
                let drawn = draws[i];
                i += 1;
                drawn
            },
            |id| id == 0x7ffe,
        );
        assert_eq!(id, 0x7fff);

        let wrapped = choose_upstream_id(|| 0x7fff, |id| id == 0x7fff);
        assert_eq!(wrapped, 0x0000);

        let start = choose_upstream_id(|| 0x00aa, |_| true);
        assert_eq!(start, 0x00aa);
    }

    #[test]
    fn reply_question_matches_rejects_unreadable_questions() {
        let mut raw = [0u8; 16];
        raw[2] = 0x80;
        raw[5] = 1;
        raw[12] = 3;
        raw[13] = b'a';
        assert!(!reply_question_matches(&raw, "a", 1, 1));

        let looped = [
            0x12, 0x34, 0x80, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x0C,
            0x00, 0x01, 0x00, 0x01,
        ];
        assert!(!reply_question_matches(&looped, "example.com", 1, 1));

        assert!(!reply_question_matches(&[0x80], "example.com", 1, 1));
        let mut query = response("example.com", QueryType::A);
        query[2] &= !0x80;
        assert!(!reply_question_matches(&query, "example.com", 1, 1));

        let mut missing_type = vec![
            0x12, 0x34, 0x80, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        missing_type.extend_from_slice(&[1, b'a', 0]);
        assert!(!reply_question_matches(&missing_type, "a", 1, 1));
    }
}
