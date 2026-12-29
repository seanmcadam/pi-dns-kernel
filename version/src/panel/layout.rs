//! Field order, labels, and graph series for both renderers.
//!
//! Text lines are the HDMI rows and the status `<pre>`. [`JSON_KEYS`] are
//! the keys added to `/json/status`, in the same order the lines introduce
//! the numbers. Uptime and version are already on that document.

use super::ring::BUCKETS;
use super::snapshot::Snapshot;

pub const LINES: usize = 6;
pub const LINE_BYTES: usize = 240;

/// Keys `write_json` appends. Existing status keys stay where they are.
pub const JSON_KEYS: &[&str] = &[
    "rx_bytes",
    "tx_bytes",
    "dns_answered",
    "dns_blocked",
    "dns_failed",
    "dns_servfail",
    "dns_refused",
    "dns_formerr",
    "dns_nxdomain",
    "dns_other",
    "dns_clients",
    "dns_clients_cap",
    "dns_clients_overflow",
    "dns_top",
    "dns_graph",
];

/// Series order is bottom to top on the graph: answered, blocked, failed.
pub const SERIES: [&str; 3] = ["answered", "blocked", "failed"];
/// Logical colors, low byte red, then green, then blue. Same words as the
/// HDMI console's green, yellow, and red.
pub const SERIES_COLOR: [u32; 3] = [0x0000_FF00, 0x0000_FFFF, 0x0000_00FF];

pub struct Model {
    pub lines: [[u8; LINE_BYTES]; LINES],
    pub lens: [usize; LINES],
    pub graph: Graph,
}

pub struct Graph {
    pub bucket_secs: u32,
    pub window_secs: u32,
    pub series: [&'static str; 3],
    pub color: [u32; 3],
    pub buckets: [[u32; 3]; BUCKETS],
    /// Tallest stacked bucket, at least 1 so a zero graph still has a scale.
    pub max: u32,
}

/// Build the shared lines and graph from one snapshot.
pub fn layout(snap: &Snapshot) -> Model {
    let mut lines = [[0u8; LINE_BYTES]; LINES];
    let mut lens = [0usize; LINES];
    lens[0] = line(
        &mut lines[0],
        b"uptime ",
        Some(snap.uptime_secs),
        b"s version ",
        Some(version_bytes()),
    );
    lens[1] = rx_tx(&mut lines[1], snap);
    lens[2] = counts(
        &mut lines[2],
        &[
            (b"answered ", snap.dns.answered),
            (b"blocked ", snap.dns.blocked),
            (b"failed ", snap.dns.failed),
        ],
    );
    lens[3] = counts(
        &mut lines[3],
        &[
            (b"servfail ", snap.dns.servfail),
            (b"refused ", snap.dns.refused),
            (b"formerr ", snap.dns.formerr),
            (b"nxdomain ", snap.dns.nxdomain),
            (b"other ", snap.dns.other),
        ],
    );
    lens[4] = clients_line(&mut lines[4], snap);
    lens[5] = top_line(&mut lines[5], snap);
    let mut max = 1u32;
    let mut i = 0;
    while i < BUCKETS {
        let sum = snap.dns.buckets[i][0]
            .saturating_add(snap.dns.buckets[i][1])
            .saturating_add(snap.dns.buckets[i][2]);
        if sum > max {
            max = sum;
        }
        i += 1;
    }
    Model {
        lines,
        lens,
        graph: Graph {
            bucket_secs: snap.bucket_secs(),
            window_secs: snap.window_secs(),
            series: SERIES,
            color: SERIES_COLOR,
            buckets: snap.dns.buckets,
            max,
        },
    }
}

fn version_bytes() -> &'static [u8] {
    crate::VERSION.as_bytes()
}

fn line(
    out: &mut [u8],
    prefix: &[u8],
    number: Option<u64>,
    mid: &[u8],
    tail: Option<&[u8]>,
) -> usize {
    let mut n = push(out, 0, prefix);
    if let Some(number) = number {
        n = push_dec(out, n, number);
    }
    n = push(out, n, mid);
    if let Some(tail) = tail {
        n = push(out, n, tail);
    }
    n
}

fn rx_tx(out: &mut [u8], snap: &Snapshot) -> usize {
    let mut n = push(out, 0, b"rx ");
    n = push_dec(out, n, snap.rx_bytes);
    n = push(out, n, b" B ");
    n = push_dec(out, n, snap.rx_packets);
    n = push(out, n, b" pk tx ");
    n = push_dec(out, n, snap.tx_bytes);
    n = push(out, n, b" B ");
    n = push_dec(out, n, snap.tx_packets);
    push(out, n, b" pk")
}

fn counts(out: &mut [u8], items: &[(&[u8], u64)]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < items.len() {
        if i > 0 {
            n = push(out, n, b" ");
        }
        n = push(out, n, items[i].0);
        n = push_dec(out, n, items[i].1);
        i += 1;
    }
    n
}

fn clients_line(out: &mut [u8], snap: &Snapshot) -> usize {
    let mut n = push(out, 0, b"clients ");
    n = push_dec(out, n, u64::from(snap.dns.clients));
    n = push(out, n, b"/");
    n = push_dec(out, n, u64::from(snap.dns.clients_cap));
    n = push(out, n, b" overflow ");
    push_dec(out, n, snap.dns.clients_overflow)
}

fn top_line(out: &mut [u8], snap: &Snapshot) -> usize {
    let mut n = push(out, 0, b"top");
    if snap.dns.top_n == 0 {
        return push(out, n, b" none");
    }
    let mut i = 0;
    while i < snap.dns.top_n as usize && i < snap.dns.top.len() {
        n = push(out, n, b" ");
        n = push_ip(out, n, snap.dns.top[i].ip);
        n = push(out, n, b"=");
        n = push_dec(out, n, u64::from(snap.dns.top[i].queries));
        i += 1;
    }
    n
}

pub(crate) fn push(out: &mut [u8], mut n: usize, bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() && n < out.len() {
        out[n] = bytes[i];
        n += 1;
        i += 1;
    }
    n
}

pub(crate) fn push_dec(out: &mut [u8], n: usize, mut value: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    if value == 0 {
        i -= 1;
        tmp[i] = b'0';
    }
    while value > 0 && i > 0 {
        i -= 1;
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    push(out, n, &tmp[i..])
}

pub(crate) fn push_ip(out: &mut [u8], mut n: usize, ip: [u8; 4]) -> usize {
    let mut i = 0;
    while i < 4 {
        if i > 0 {
            n = push(out, n, b".");
        }
        n = push_dec(out, n, u64::from(ip[i]));
        i += 1;
    }
    n
}

/// Pixel heights for one stacked bucket, bottom to top. The sum never
/// exceeds `span`.
pub fn stack_heights(values: [u32; 3], max: u32, span: u32) -> [u32; 3] {
    let max = u64::from(max.max(1));
    let span_u = u64::from(span);
    let mut out = [0u32; 3];
    let mut used = 0u32;
    let mut i = 0;
    while i < 3 {
        let raw = u64::from(values[i]).saturating_mul(span_u) / max;
        let mut h = if raw > u64::from(u32::MAX) {
            u32::MAX
        } else {
            raw as u32
        };
        if used.saturating_add(h) > span {
            h = span.saturating_sub(used);
        }
        out[i] = h;
        used = used.saturating_add(h);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::snapshot::Client;

    #[test]
    fn lines_follow_the_field_order() {
        let mut snap = Snapshot::empty();
        snap.uptime_secs = 8;
        snap.rx_bytes = 100;
        snap.tx_bytes = 40;
        snap.rx_packets = 3;
        snap.tx_packets = 2;
        snap.dns.answered = 4;
        snap.dns.blocked = 1;
        snap.dns.failed = 2;
        snap.dns.servfail = 2;
        snap.dns.clients = 1;
        snap.dns.clients_cap = 64;
        snap.dns.top_n = 1;
        snap.dns.top[0] = Client {
            ip: [10, 0, 2, 2],
            queries: 7,
        };
        snap.dns.buckets[BUCKETS - 1] = [4, 1, 2];
        let model = layout(&snap);
        let text =
            |index: usize| core::str::from_utf8(&model.lines[index][..model.lens[index]]).unwrap();
        assert_eq!(text(0), "uptime 8s version 0.5.49");
        assert_eq!(text(1), "rx 100 B 3 pk tx 40 B 2 pk");
        assert_eq!(text(2), "answered 4 blocked 1 failed 2");
        assert_eq!(text(3), "servfail 2 refused 0 formerr 0 nxdomain 0 other 0");
        assert_eq!(text(4), "clients 1/64 overflow 0");
        assert_eq!(text(5), "top 10.0.2.2=7");
        assert_eq!(model.graph.series, SERIES);
        assert_eq!(model.graph.bucket_secs, crate::panel::BUCKET_SECS);
        assert_eq!(model.graph.window_secs, crate::panel::WINDOW_SECS);
        assert_eq!(model.graph.max, 7);
        assert_eq!(model.graph.buckets[BUCKETS - 1], [4, 1, 2]);
    }

    #[test]
    fn stack_heights_share_the_span() {
        assert_eq!(stack_heights([2, 0, 0], 2, 10), [10, 0, 0]);
        assert_eq!(stack_heights([1, 1, 0], 2, 10), [5, 5, 0]);
        let stacked = stack_heights([1, 1, 1], 3, 10);
        let sum = stacked[0] + stacked[1] + stacked[2];
        assert!(sum <= 10);
        assert!(stacked[0] >= stacked[2]);
    }
}
