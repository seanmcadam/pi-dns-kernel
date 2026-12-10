//! Fixed ring of query outcomes and a fixed client table.
//!
//! `note` only touches those slots. Ranking and exporting the ring happen
//! when the book is published, off the per-query path.

use super::snapshot::DnsPart;

/// Seconds in one graph bucket.
pub const BUCKET_SECS: u32 = 5;
/// Buckets in the ring. `60 * 5s` is five minutes.
pub const BUCKETS: usize = 60;
/// Seconds the ring covers.
pub const WINDOW_SECS: u32 = BUCKET_SECS * BUCKETS as u32;
/// Distinct IPv4 addresses remembered. A 65th new address is counted in
/// `clients_overflow` and does not grow the table.
pub const CLIENT_CAP: usize = 64;
/// Clients listed, highest count first.
pub const TOP_N: usize = 8;
const BUCKET_MS: u64 = BUCKET_SECS as u64 * 1000;

/// Bytes of the DNS book published into the kernel.
pub const BOOK_LEN: usize = 4 + 9 * 8 + 4 + 4 + 4 + TOP_N * 8 + BUCKETS * 3 * 4;

/// Why a query was not answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    Servfail,
    Refused,
    Formerr,
    Other,
}

/// One query outcome. NXDOMAIN is an answer, and `nxdomain` is also set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Answered { nxdomain: bool },
    Blocked,
    Failed(Fail),
}

/// Map a DNS response code onto an outcome.
///
/// 0 is success, 3 is NXDOMAIN (still an answer). 1, 2, and 5 are the
/// failure codes the server actually produces. Anything else is other.
pub fn kind_from_rcode(rcode: u8) -> Kind {
    match rcode {
        0 => Kind::Answered { nxdomain: false },
        1 => Kind::Failed(Fail::Formerr),
        2 => Kind::Failed(Fail::Servfail),
        3 => Kind::Answered { nxdomain: true },
        5 => Kind::Failed(Fail::Refused),
        _ => Kind::Failed(Fail::Other),
    }
}

#[derive(Clone, Copy)]
struct Slot {
    ip: [u8; 4],
    count: u32,
}

struct Clients {
    slots: [Slot; CLIENT_CAP],
    used: usize,
    overflow: u64,
}

impl Clients {
    const fn new() -> Self {
        Self {
            slots: [Slot {
                ip: [0; 4],
                count: 0,
            }; CLIENT_CAP],
            used: 0,
            overflow: 0,
        }
    }

    fn observe(&mut self, ip: [u8; 4]) {
        let mut i = 0;
        while i < self.used {
            if self.slots[i].ip == ip {
                self.slots[i].count = self.slots[i].count.saturating_add(1);
                return;
            }
            i += 1;
        }
        if self.used >= CLIENT_CAP {
            self.overflow = self.overflow.saturating_add(1);
            return;
        }
        self.slots[self.used] = Slot { ip, count: 1 };
        self.used += 1;
    }

    fn rank(&self, out: &mut [Slot]) -> usize {
        let mut order = [0usize; CLIENT_CAP];
        let mut n = 0;
        while n < self.used {
            order[n] = n;
            n += 1;
        }
        let mut i = 1;
        while i < self.used {
            let mut j = i;
            while j > 0 && self.slots[order[j - 1]].count < self.slots[order[j]].count {
                order.swap(j - 1, j);
                j -= 1;
            }
            i += 1;
        }
        let keep = if out.len() < TOP_N { out.len() } else { TOP_N };
        let keep = if keep < self.used { keep } else { self.used };
        let mut w = 0;
        while w < keep {
            out[w] = self.slots[order[w]];
            w += 1;
        }
        w
    }
}

struct Ring {
    buckets: [[u32; 3]; BUCKETS],
    cursor: usize,
    start_ms: u64,
    started: bool,
}

impl Ring {
    const fn new() -> Self {
        Self {
            buckets: [[0; 3]; BUCKETS],
            cursor: 0,
            start_ms: 0,
            started: false,
        }
    }

    fn advance(&mut self, now_ms: u64) {
        if !self.started {
            return;
        }
        let elapsed = now_ms.saturating_sub(self.start_ms);
        let steps = elapsed / BUCKET_MS;
        if steps == 0 {
            return;
        }
        if steps >= BUCKETS as u64 {
            let mut i = 0;
            while i < BUCKETS {
                self.buckets[i] = [0; 3];
                i += 1;
            }
            self.cursor = (self.cursor + (steps as usize % BUCKETS)) % BUCKETS;
        } else {
            let mut n = 0u64;
            while n < steps {
                self.cursor = (self.cursor + 1) % BUCKETS;
                self.buckets[self.cursor] = [0; 3];
                n += 1;
            }
        }
        self.start_ms = self.start_ms.saturating_add(steps * BUCKET_MS);
    }

    fn bump(&mut self, now_ms: u64, series: usize) {
        if !self.started {
            self.started = true;
            self.start_ms = now_ms;
        }
        self.advance(now_ms);
        self.buckets[self.cursor][series] = self.buckets[self.cursor][series].saturating_add(1);
    }

    /// Oldest bucket first. The newest bucket is last.
    fn export(&self) -> [[u32; 3]; BUCKETS] {
        let mut out = [[0u32; 3]; BUCKETS];
        if !self.started {
            return out;
        }
        let mut i = 0;
        while i < BUCKETS {
            let idx = (self.cursor + 1 + i) % BUCKETS;
            out[i] = self.buckets[idx];
            i += 1;
        }
        out
    }
}

/// Counters, the client table, and the ring. Owned by the DNS task.
pub struct QueryBook {
    answered: u64,
    blocked: u64,
    failed: u64,
    servfail: u64,
    refused: u64,
    formerr: u64,
    nxdomain: u64,
    other: u64,
    clients: Clients,
    ring: Ring,
}

// `new` without `Default` fails clippy in CI. Callers use `new()`.
impl Default for QueryBook {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryBook {
    pub const fn new() -> Self {
        Self {
            answered: 0,
            blocked: 0,
            failed: 0,
            servfail: 0,
            refused: 0,
            formerr: 0,
            nxdomain: 0,
            other: 0,
            clients: Clients::new(),
            ring: Ring::new(),
        }
    }

    /// Record one outcome.
    ///
    /// `track` is false for a query that has no client address (TCP). The
    /// outcome still counts. A tracked address updates the fixed table.
    pub fn note(&mut self, now_ms: u64, ip: [u8; 4], kind: Kind, track: bool) {
        let series = match kind {
            Kind::Answered { nxdomain } => {
                self.answered = self.answered.saturating_add(1);
                if nxdomain {
                    self.nxdomain = self.nxdomain.saturating_add(1);
                }
                0
            }
            Kind::Blocked => {
                self.blocked = self.blocked.saturating_add(1);
                1
            }
            Kind::Failed(fail) => {
                self.failed = self.failed.saturating_add(1);
                match fail {
                    Fail::Servfail => self.servfail = self.servfail.saturating_add(1),
                    Fail::Refused => self.refused = self.refused.saturating_add(1),
                    Fail::Formerr => self.formerr = self.formerr.saturating_add(1),
                    Fail::Other => self.other = self.other.saturating_add(1),
                }
                2
            }
        };
        if track {
            self.clients.observe(ip);
        }
        self.ring.bump(now_ms, series);
    }

    /// Move the ring forward to `now_ms` without counting a query.
    pub fn roll(&mut self, now_ms: u64) {
        self.ring.advance(now_ms);
    }

    /// Pack the book. Returns 0 when `out` is shorter than [`BOOK_LEN`].
    pub fn write_book(&self, out: &mut [u8]) -> usize {
        if out.len() < BOOK_LEN {
            return 0;
        }
        let part = self.part();
        let n = part.write_book(out);
        if n == BOOK_LEN {
            BOOK_LEN
        } else {
            0
        }
    }

    fn part(&self) -> DnsPart {
        let mut top = [Slot {
            ip: [0; 4],
            count: 0,
        }; TOP_N];
        let top_n = self.clients.rank(&mut top);
        let mut clients = [super::snapshot::Client {
            ip: [0; 4],
            queries: 0,
        }; TOP_N];
        let mut i = 0;
        while i < top_n {
            clients[i] = super::snapshot::Client {
                ip: top[i].ip,
                queries: top[i].count,
            };
            i += 1;
        }
        DnsPart {
            answered: self.answered,
            blocked: self.blocked,
            failed: self.failed,
            servfail: self.servfail,
            refused: self.refused,
            formerr: self.formerr,
            nxdomain: self.nxdomain,
            other: self.other,
            clients: self.clients.used as u32,
            clients_cap: CLIENT_CAP as u32,
            clients_overflow: self.clients.overflow,
            top_n: top_n as u8,
            top: clients,
            buckets: self.ring.export(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_stays_open_until_the_period_elapses() {
        let mut book = QueryBook::new();
        book.note(
            10_000,
            [10, 0, 2, 2],
            Kind::Answered { nxdomain: false },
            true,
        );
        book.note(
            10_000 + BUCKET_MS - 1,
            [10, 0, 2, 2],
            Kind::Answered { nxdomain: false },
            true,
        );
        let part = book.part();
        assert_eq!(part.answered, 2);
        assert_eq!(part.buckets[BUCKETS - 1], [2, 0, 0]);
        book.note(10_000 + BUCKET_MS, [10, 0, 2, 2], Kind::Blocked, true);
        let part = book.part();
        assert_eq!(part.buckets[BUCKETS - 2], [2, 0, 0]);
        assert_eq!(part.buckets[BUCKETS - 1], [0, 1, 0]);
        assert_eq!(part.blocked, 1);
    }

    #[test]
    fn ring_wraps_and_drops_the_expired_bucket() {
        let mut book = QueryBook::new();
        book.note(
            1_000,
            [1, 2, 3, 4],
            Kind::Answered { nxdomain: false },
            true,
        );
        book.note(
            1_000 + 59 * BUCKET_MS,
            [1, 2, 3, 4],
            Kind::Failed(Fail::Refused),
            true,
        );
        let kept = book.part();
        assert_eq!(kept.buckets[0], [1, 0, 0]);
        assert_eq!(kept.buckets[BUCKETS - 1], [0, 0, 1]);
        book.roll(1_000 + 60 * BUCKET_MS);
        let rolled = book.part();
        assert!(rolled.buckets.iter().all(|bucket| bucket[0] == 0));
        let refused = rolled
            .buckets
            .iter()
            .filter(|bucket| **bucket == [0, 0, 1])
            .count();
        assert_eq!(refused, 1);
        book.roll(1_000 + 119 * BUCKET_MS);
        let gone = book.part();
        assert!(gone.buckets.iter().all(|bucket| *bucket == [0, 0, 0]));
        assert_eq!(gone.answered, 1);
        assert_eq!(gone.refused, 1);
        assert_eq!(gone.failed, 1);
    }

    #[test]
    fn full_window_clears_every_bucket() {
        let mut book = QueryBook::new();
        book.note(0, [8, 8, 8, 8], Kind::Blocked, true);
        book.roll(BUCKETS as u64 * BUCKET_MS);
        let part = book.part();
        assert!(part.buckets.iter().all(|bucket| *bucket == [0, 0, 0]));
        assert_eq!(part.blocked, 1);
    }

    #[test]
    fn client_table_ranks_and_stops_at_the_cap() {
        let mut book = QueryBook::new();
        let mut n = 0u8;
        while n < CLIENT_CAP as u8 {
            let ip = [10, 0, n, 1];
            book.note(100, ip, Kind::Answered { nxdomain: false }, true);
            if n < 3 {
                book.note(100, ip, Kind::Answered { nxdomain: false }, true);
            }
            n += 1;
        }
        let extra = [10, 1, 0, 9];
        book.note(100, extra, Kind::Answered { nxdomain: true }, true);
        let part = book.part();
        assert_eq!(part.clients, CLIENT_CAP as u32);
        assert_eq!(part.clients_cap, CLIENT_CAP as u32);
        assert_eq!(part.clients_overflow, 1);
        assert_eq!(part.nxdomain, 1);
        assert!(part.nxdomain <= part.answered);
        assert_eq!(part.top_n, TOP_N as u8);
        assert_eq!(part.top[0].queries, 2);
        assert!(part.top[0].ip[2] < 3);
        assert_eq!(part.failed, 0);
        let mut raw = [0u8; BOOK_LEN];
        assert_eq!(book.write_book(&mut raw), BOOK_LEN);
        assert_eq!(book.write_book(&mut raw[..BOOK_LEN - 1]), 0);
    }

    #[test]
    fn failure_codes_break_out_and_untracked_clients_do_not_count() {
        let mut book = QueryBook::new();
        book.note(5, [0, 0, 0, 0], kind_from_rcode(2), false);
        book.note(5, [0, 0, 0, 0], kind_from_rcode(1), false);
        book.note(5, [9, 9, 9, 9], kind_from_rcode(5), true);
        book.note(5, [9, 9, 9, 9], kind_from_rcode(4), true);
        let part = book.part();
        assert_eq!(part.servfail, 1);
        assert_eq!(part.formerr, 1);
        assert_eq!(part.refused, 1);
        assert_eq!(part.other, 1);
        assert_eq!(
            part.failed,
            part.servfail + part.refused + part.formerr + part.other
        );
        assert_eq!(part.clients, 1);
        assert_eq!(part.top[0].ip, [9, 9, 9, 9]);
        assert_eq!(part.top[0].queries, 2);
    }
}
