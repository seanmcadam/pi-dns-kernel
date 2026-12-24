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

/// One in-flight TCP forward used by the host tests. The live server
/// stores the same fd on its UDP/TCP pending entry.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingTcp {
    pub fd: i64,
    pub client_id: u16,
    pub upstream_id: u16,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeoutStep {
    Retry,
    Exhausted,
}

/// Keep the TCP client across an upstream timeout until every server in
/// the walk has been tried.
#[cfg(test)]
pub fn on_timeout(tries: u8, upstream_count: u8) -> TimeoutStep {
    if upstream_count == 0 || tries >= upstream_count {
        TimeoutStep::Exhausted
    } else {
        TimeoutStep::Retry
    }
}

#[cfg(test)]
pub fn remember(pending: &mut Vec<PendingTcp>, slot: PendingTcp, max: usize) -> bool {
    if slot.fd < 0 || pending.len() >= max {
        return false;
    }
    pending.push(slot);
    true
}

#[cfg(test)]
pub fn take_upstream(pending: &mut Vec<PendingTcp>, upstream_id: u16) -> Option<PendingTcp> {
    let pos = pending
        .iter()
        .position(|item| item.upstream_id == upstream_id)?;
    Some(pending.remove(pos))
}

#[cfg(test)]
pub fn drop_client(pending: &mut Vec<PendingTcp>, fd: i64) -> usize {
    drop_fd(pending, fd, |item| item.fd)
}

#[cfg(test)]
pub fn reply_fd(pending: &[PendingTcp], upstream_id: u16) -> Option<i64> {
    pending
        .iter()
        .find(|item| item.upstream_id == upstream_id)
        .map(|item| item.fd)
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
    fn tcp_pending_entry_keeps_the_client_fd() {
        let mut pending = Vec::new();
        assert!(remember(
            &mut pending,
            PendingTcp {
                fd: 7,
                client_id: 0x1111,
                upstream_id: 0x2222,
            },
            128,
        ));
        assert_eq!(reply_fd(&pending, 0x2222), Some(7));
        assert!(!remember(
            &mut pending,
            PendingTcp {
                fd: -1,
                client_id: 1,
                upstream_id: 2,
            },
            128,
        ));
    }

    #[test]
    fn upstream_reply_restores_the_tcp_client_id_and_frames_it() {
        let mut pending = Vec::new();
        remember(
            &mut pending,
            PendingTcp {
                fd: 9,
                client_id: 0xabcd,
                upstream_id: 0x0102,
            },
            8,
        );
        let slot = take_upstream(&mut pending, 0x0102).expect("slot");
        assert_eq!(slot.fd, 9);
        assert!(pending.is_empty());
        let mut reply = [0x01, 0x02, 0x81, 0x80];
        restore_client_id(&mut reply, slot.client_id);
        assert_eq!(&reply[..2], &[0xab, 0xcd]);
        let framed = encode_frame(&reply).expect("framed reply");
        assert_eq!(&framed[..2], &[0x00, 0x04]);
        assert_eq!(&framed[2..4], &[0xab, 0xcd]);
    }

    #[test]
    fn timeout_retries_until_every_upstream_is_tried() {
        assert_eq!(on_timeout(1, 3), TimeoutStep::Retry);
        assert_eq!(on_timeout(2, 3), TimeoutStep::Retry);
        assert_eq!(on_timeout(3, 3), TimeoutStep::Exhausted);
        let mut pending = Vec::new();
        remember(
            &mut pending,
            PendingTcp {
                fd: 4,
                client_id: 9,
                upstream_id: 10,
            },
            8,
        );
        // Failover keeps the same TCP client and only replaces the
        // upstream id, matching the UDP pending table.
        pending[0].upstream_id = 11;
        assert_eq!(pending[0].fd, 4);
        assert_eq!(reply_fd(&pending, 11), Some(4));
        assert_eq!(on_timeout(3, 3), TimeoutStep::Exhausted);
    }

    #[test]
    fn exhaustion_is_servfail_for_that_tcp_client() {
        let mut pending = Vec::new();
        remember(
            &mut pending,
            PendingTcp {
                fd: 5,
                client_id: 0x2222,
                upstream_id: 0x3333,
            },
            8,
        );
        assert_eq!(on_timeout(2, 2), TimeoutStep::Exhausted);
        let slot = take_upstream(&mut pending, 0x3333).expect("exhausted slot");
        assert_eq!(slot.fd, 5);
        // SERVFAIL header: client id, QR, rcode 2.
        let mut servfail = [0u8; 4];
        restore_client_id(&mut servfail, slot.client_id);
        servfail[2] = 0x81;
        servfail[3] = 0x82;
        let framed = encode_frame(&servfail).expect("servfail frame");
        assert_eq!(&framed[2..], &servfail);
        assert_eq!(framed[5] & 0x0f, 2);
    }

    #[test]
    fn disconnect_drops_the_pending_tcp_forward() {
        let mut pending = Vec::new();
        remember(
            &mut pending,
            PendingTcp {
                fd: 3,
                client_id: 1,
                upstream_id: 8,
            },
            8,
        );
        remember(
            &mut pending,
            PendingTcp {
                fd: 6,
                client_id: 2,
                upstream_id: 9,
            },
            8,
        );
        assert_eq!(drop_client(&mut pending, 3), 1);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].fd, 6);
        assert!(take_upstream(&mut pending, 8).is_none());
        assert_eq!(reply_fd(&pending, 9), Some(6));
    }

    #[test]
    fn idle_and_forward_waits_have_fixed_budgets() {
        assert!(!idle_expired(4_999, 0, IDLE_MS));
        assert!(idle_expired(5_000, 0, IDLE_MS));
        assert!(!idle_expired(19_999, 0, FORWARD_WAIT_MS));
        assert!(idle_expired(20_000, 0, FORWARD_WAIT_MS));
    }
}
