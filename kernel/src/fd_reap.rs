//! Pure descriptor-table decisions: close reap, pool reclaim, DNS gone,
//! ephemeral ports, and listen/bind port checks.
//!
//! The fd table, PAN copies, and `copy_user` stay in `user_fd`.
//!
//! Host `cargo test --lib` does not compile the kernel binary. `fault-log`
//! includes this file so the host tests run.

/// Hardware-timer budget for an idle HTTP recv or send, a listen slot that
/// has left LISTEN, and a closing socket whose peer never ACKs.
pub const TCP_IDLE_MS: u64 = 5_000;

/// Bound once, then missing, for this long before DNS is treated as gone.
pub const DNS_GONE_MS: u64 = 5_000;

/// Ephemeral TCP source ports stay in `40000..=65535`. A `u32` counter
/// modulo the range width wraps `65535` back to `40000` without pinning.
pub const EPHEMERAL_BASE: u16 = 40000;
pub const EPHEMERAL_SPAN: u32 = 65535 - 40000 + 1;

pub fn port_from_counter(raw: u32) -> u16 {
    EPHEMERAL_BASE + (raw % EPHEMERAL_SPAN) as u16
}

/// A closing socket is reaped once its send buffer has drained and the
/// handshake is over. A peer that never ACKs used to pin the descriptor.
/// `age_ms` is the hardware-timer age of the close. `hold` keeps a finished
/// close until that budget so a test can fill the fd table.
pub fn close_reap(send_queued: bool, connected: bool, age_ms: u64, hold: bool) -> bool {
    if age_ms >= TCP_IDLE_MS {
        return true;
    }
    if hold {
        return false;
    }
    !send_queued && !connected
}

/// True when the oldest parked socket should go back to the heap.
pub fn pool_reclaim(len: usize, floor: usize, oldest_age_ms: u64, idle_ms: u64) -> bool {
    len > floor && oldest_age_ms >= idle_ms
}

/// Bound once, then missing, for the whole budget. A task that has not
/// bound yet does not start the clock.
pub fn dns_gone(bound: bool, present: bool, age_ms: u64) -> bool {
    bound && !present && age_ms >= DNS_GONE_MS
}

pub fn port_ok(port: u64) -> Option<u16> {
    if port == 0 || port > 65535 {
        None
    } else {
        Some(port as u16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drained_close_is_reaped_immediately() {
        assert!(close_reap(false, false, 0, false));
    }

    #[test]
    fn an_unacked_close_is_held_until_the_budget() {
        assert!(!close_reap(true, false, 0, false));
        assert!(!close_reap(true, false, 4_999, false));
        assert!(close_reap(true, true, 5_000, false));
        assert!(!close_reap(false, true, 0, false));
        assert!(!close_reap(false, true, 4_999, false));
        assert!(close_reap(false, true, 5_000, false));
        assert!(close_reap(true, false, 5_000, false));
        assert!(close_reap(true, true, 5_001, true));
    }

    #[test]
    fn a_held_close_fills_the_table_until_the_budget() {
        assert!(!close_reap(false, false, 0, true));
        assert!(!close_reap(false, false, 4_999, true));
        assert!(close_reap(false, false, 5_000, true));
        assert!(!close_reap(true, true, 4_999, true));
    }

    #[test]
    fn idle_parked_sockets_drop_back_to_the_floor() {
        assert!(!pool_reclaim(2, 2, 10_000, 5_000));
        assert!(!pool_reclaim(8, 2, 4_999, 5_000));
        assert!(pool_reclaim(8, 2, 5_000, 5_000));
        assert!(pool_reclaim(3, 2, 5_000, 5_000));
    }

    #[test]
    fn pool_reclaim_empty_full_and_off_by_one() {
        assert!(!pool_reclaim(0, 0, 10_000, 5_000));
        assert!(!pool_reclaim(0, 2, 10_000, 5_000));
        assert!(!pool_reclaim(2, 2, 5_000, 5_000));
        assert!(pool_reclaim(3, 2, 5_000, 5_000));
        assert!(!pool_reclaim(8, 8, 5_000, 5_000));
        assert!(pool_reclaim(8, 7, 5_000, 5_000));
        assert!(!pool_reclaim(8, 2, 4_999, 5_000));
        assert!(pool_reclaim(1, 0, 0, 0));
        assert!(!pool_reclaim(0, 0, 0, 0));
    }

    #[test]
    fn dns_socket_is_watched_only_after_it_binds() {
        assert!(!dns_gone(false, false, 60_000));
        assert!(!dns_gone(true, true, 60_000));
        assert!(!dns_gone(true, false, 4_999));
        assert!(dns_gone(true, false, 5_000));
        assert!(dns_gone(true, false, 5_001));
        assert!(!dns_gone(false, true, 5_000));
    }

    #[test]
    fn ephemeral_port_wraps_from_65535_without_pinning() {
        // Counter value `EPHEMERAL_SPAN - 1` is the last port of the range.
        let last = EPHEMERAL_SPAN - 1;
        assert_eq!(port_from_counter(last), 65535);
        assert_eq!(port_from_counter(last + 1), 40000);
        assert_eq!(port_from_counter(last + 2), 40001);
        assert_eq!(port_from_counter(last + 3), 40002);
        assert_ne!(port_from_counter(last + 1), port_from_counter(last + 2));
        let mut prev = port_from_counter(0);
        assert_eq!(prev, 40000);
        for raw in 1..EPHEMERAL_SPAN {
            let port = port_from_counter(raw);
            assert_eq!(port, prev + 1);
            prev = port;
        }
        assert_eq!(prev, 65535);
        assert_eq!(port_from_counter(EPHEMERAL_SPAN), 40000);
        assert_eq!(port_from_counter(u32::MAX), {
            EPHEMERAL_BASE + (u32::MAX % EPHEMERAL_SPAN) as u16
        });
        assert_eq!(port_from_counter(0), 40000);
        assert!(port_from_counter(0) >= EPHEMERAL_BASE);
    }

    #[test]
    fn port_ok_accepts_the_tcp_range_and_rejects_the_rest() {
        assert_eq!(port_ok(0), None);
        assert_eq!(port_ok(1), Some(1));
        assert_eq!(port_ok(80), Some(80));
        assert_eq!(port_ok(40000), Some(40000));
        assert_eq!(port_ok(65535), Some(65535));
        assert_eq!(port_ok(65536), None);
        assert_eq!(port_ok(u64::MAX), None);
    }
}
