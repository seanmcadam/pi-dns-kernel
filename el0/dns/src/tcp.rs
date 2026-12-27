//! DNS over TCP: RFC 1035 length framing, idle budgets, and dropping a
//! pending forward when the client disconnects.
//!
//! A TCP query uses the same forward table as UDP. The pending entry
//! stores the connection fd so the reply can be written back with a
//! 2-byte length prefix. SERVFAIL is only for a full table, no walk, or
//! every upstream timing out.

use alloc::vec::Vec;

/// Largest DNS payload accepted or sent on TCP. The kernel socket job
/// copies at most 4096 bytes, and the 2-byte prefix has to fit too.
pub const MAX_PAYLOAD: usize = 4000;
/// Idle budget while a client is still sending the query.
pub const IDLE_MS: u64 = 5_000;
/// Longest a forwarded TCP query waits. Eight upstreams at 2 s each,
/// plus a little slack for the reaper.
pub const FORWARD_WAIT_MS: u64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    NeedMore,
    Ready { len: usize },
    Bad,
}

/// Read the RFC 1035 length prefix. `Bad` is a zero length, a payload
/// past [`MAX_PAYLOAD`], or a buffer that already grew past one frame.
pub fn frame_status(buf: &[u8]) -> Frame {
    if buf.len() < 2 {
        return Frame::NeedMore;
    }
    let len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    if len == 0 || len > MAX_PAYLOAD {
        return Frame::Bad;
    }
    if buf.len() > 2 + MAX_PAYLOAD {
        return Frame::Bad;
    }
    if buf.len() < 2 + len {
        Frame::NeedMore
    } else {
        Frame::Ready { len }
    }
}

/// Prefix `payload` with its length. `None` when the payload cannot go
/// on the wire.
pub fn encode_frame(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_PAYLOAD {
        return None;
    }
    let mut frame = Vec::with_capacity(payload.len() + 2);
    frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    frame.extend_from_slice(payload);
    Some(frame)
}

/// Drop every pending item that belongs to `fd`. A late upstream reply
/// then finds no slot and is ignored.
pub fn drop_fd<T>(pending: &mut Vec<T>, fd: i64, tcp_fd: impl Fn(&T) -> i64) -> usize {
    let before = pending.len();
    pending.retain(|item| tcp_fd(item) != fd);
    before - pending.len()
}

/// Restore the client's transaction id on an upstream reply.
pub fn restore_client_id(packet: &mut [u8], client_id: u16) {
    if packet.len() >= 2 {
        let bytes = client_id.to_be_bytes();
        packet[0] = bytes[0];
        packet[1] = bytes[1];
    }
}

pub fn idle_expired(now_ms: u64, last_progress_ms: u64, budget_ms: u64) -> bool {
    now_ms.saturating_sub(last_progress_ms) >= budget_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query_frame(payload: &[u8]) -> Vec<u8> {
        encode_frame(payload).expect("frame")
    }

    #[test]
    fn length_prefix_round_trip() {
        let payload = [0x12, 0x34, 0x01, 0x00];
        let frame = query_frame(&payload);
        assert_eq!(&frame[..2], &[0x00, 0x04]);
        assert_eq!(frame_status(&frame), Frame::Ready { len: 4 });
        assert_eq!(&frame[2..], &payload);
    }

    #[test]
    fn incomplete_prefix_or_body_needs_more() {
        assert_eq!(frame_status(&[]), Frame::NeedMore);
        assert_eq!(frame_status(&[0x00]), Frame::NeedMore);
        assert_eq!(frame_status(&[0x00, 0x04, 0x12]), Frame::NeedMore);
    }

    #[test]
    fn zero_or_oversized_length_is_rejected() {
        assert_eq!(frame_status(&[0x00, 0x00]), Frame::Bad);
        let too_big = ((MAX_PAYLOAD as u16) + 1).to_be_bytes();
        assert_eq!(frame_status(&too_big), Frame::Bad);
        let mut huge = Vec::from(4u16.to_be_bytes());
        huge.resize(2 + MAX_PAYLOAD + 1, 0);
        assert_eq!(frame_status(&huge), Frame::Bad);
        assert!(encode_frame(&[]).is_none());
        assert!(encode_frame(&vec![0u8; MAX_PAYLOAD + 1]).is_none());
    }

    #[test]
    fn idle_and_forward_waits_have_fixed_budgets() {
        assert!(!idle_expired(4_999, 0, IDLE_MS));
        assert!(idle_expired(5_000, 0, IDLE_MS));
        assert!(!idle_expired(19_999, 0, FORWARD_WAIT_MS));
        assert!(idle_expired(20_000, 0, FORWARD_WAIT_MS));
    }

    #[test]
    fn drop_fd_removes_pending_items_for_that_fd() {
        let mut pending = vec![(3i64, 1u16), (6, 2), (3, 3)];
        assert_eq!(drop_fd(&mut pending, 3, |item| item.0), 2);
        assert_eq!(pending, vec![(6, 2)]);
    }

    #[test]
    fn restore_client_id_writes_the_id_into_the_reply() {
        let mut reply = [0x01, 0x02, 0x81, 0x80];
        restore_client_id(&mut reply, 0xabcd);
        assert_eq!(reply, [0xab, 0xcd, 0x81, 0x80]);
    }
}
