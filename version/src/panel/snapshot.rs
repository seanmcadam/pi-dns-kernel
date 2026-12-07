//! Plain snapshot gathered once and copied to both renderers.
//!
//! The DNS task publishes [`DnsPart`] as a fixed book. The kernel adds the
//! uptime and the NIC counters, then both the framebuffer and the status
//! page read the same bytes.

use super::ring::{BOOK_LEN, BUCKETS, BUCKET_SECS, CLIENT_CAP, TOP_N, WINDOW_SECS};

const BOOK_MAGIC: u32 = 0x314B_4251;
const SNAP_MAGIC: u32 = 0x3150_4E53;

/// Bytes of a full snapshot, including the NIC counters.
pub const SNAP_LEN: usize = BOOK_LEN + 7 * 8;

/// One ranked client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Client {
    pub ip: [u8; 4],
    pub queries: u32,
}

/// DNS half of the snapshot. Filled from the query book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsPart {
    pub answered: u64,
    pub blocked: u64,
    pub failed: u64,
    pub servfail: u64,
    pub refused: u64,
    pub formerr: u64,
    pub nxdomain: u64,
    pub other: u64,
    pub clients: u32,
    pub clients_cap: u32,
    pub clients_overflow: u64,
    pub top_n: u8,
    pub top: [Client; TOP_N],
    pub buckets: [[u32; 3]; BUCKETS],
}

impl DnsPart {
    pub const fn empty() -> Self {
        Self {
            answered: 0,
            blocked: 0,
            failed: 0,
            servfail: 0,
            refused: 0,
            formerr: 0,
            nxdomain: 0,
            other: 0,
            clients: 0,
            clients_cap: CLIENT_CAP as u32,
            clients_overflow: 0,
            top_n: 0,
            top: [Client {
                ip: [0; 4],
                queries: 0,
            }; TOP_N],
            buckets: [[0; 3]; BUCKETS],
        }
    }

    pub(crate) fn write_book(&self, out: &mut [u8]) -> usize {
        if out.len() < BOOK_LEN {
            return 0;
        }
        let mut w = W { buf: out, n: 0 };
        if !w.u32(BOOK_MAGIC) || !self.write_body(&mut w) || w.n != BOOK_LEN {
            return 0;
        }
        BOOK_LEN
    }

    fn write_body(&self, w: &mut W<'_>) -> bool {
        w.u64(self.answered)
            && w.u64(self.blocked)
            && w.u64(self.failed)
            && w.u64(self.servfail)
            && w.u64(self.refused)
            && w.u64(self.formerr)
            && w.u64(self.nxdomain)
            && w.u64(self.other)
            && w.u64(self.clients_overflow)
            && w.u32(self.clients)
            && w.u32(self.clients_cap)
            && w.u8(self.top_n)
            && w.u8(0)
            && w.u8(0)
            && w.u8(0)
            && self.write_top(w)
            && self.write_buckets(w)
    }

    fn write_top(&self, w: &mut W<'_>) -> bool {
        let mut i = 0;
        while i < TOP_N {
            let client = if i < self.top_n as usize {
                self.top[i]
            } else {
                Client {
                    ip: [0; 4],
                    queries: 0,
                }
            };
            if !w.bytes(&client.ip) || !w.u32(client.queries) {
                return false;
            }
            i += 1;
        }
        true
    }

    fn write_buckets(&self, w: &mut W<'_>) -> bool {
        let mut i = 0;
        while i < BUCKETS {
            let mut s = 0;
            while s < 3 {
                if !w.u32(self.buckets[i][s]) {
                    return false;
                }
                s += 1;
            }
            i += 1;
        }
        true
    }

    fn read_body(r: &mut R<'_>) -> Option<Self> {
        let mut part = Self::empty();
        part.answered = r.u64()?;
        part.blocked = r.u64()?;
        part.failed = r.u64()?;
        part.servfail = r.u64()?;
        part.refused = r.u64()?;
        part.formerr = r.u64()?;
        part.nxdomain = r.u64()?;
        part.other = r.u64()?;
        part.clients_overflow = r.u64()?;
        part.clients = r.u32()?;
        part.clients_cap = r.u32()?;
        part.top_n = r.u8()?;
        let _pad = (r.u8()?, r.u8()?, r.u8()?);
        if part.top_n as usize > TOP_N {
            return None;
        }
        let mut i = 0;
        while i < TOP_N {
            let mut ip = [0u8; 4];
            ip.copy_from_slice(r.bytes(4)?);
            let queries = r.u32()?;
            part.top[i] = Client { ip, queries };
            i += 1;
        }
        i = 0;
        while i < BUCKETS {
            let mut s = 0;
            while s < 3 {
                part.buckets[i][s] = r.u32()?;
                s += 1;
            }
            i += 1;
        }
        Some(part)
    }
}

/// Counters for one panel paint or one status response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub uptime_secs: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub nic_irqs: u64,
    pub blk_irqs: u64,
    pub dns: DnsPart,
}

impl Snapshot {
    pub const fn empty() -> Self {
        Self {
            uptime_secs: 0,
            rx_bytes: 0,
            tx_bytes: 0,
            rx_packets: 0,
            tx_packets: 0,
            nic_irqs: 0,
            blk_irqs: 0,
            dns: DnsPart::empty(),
        }
    }

    /// DNS book from the resolver. `None` when the magic or the length is wrong.
    pub fn from_book(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < BOOK_LEN {
            return None;
        }
        let mut r = R { buf: bytes, n: 0 };
        if r.u32()? != BOOK_MAGIC {
            return None;
        }
        let dns = DnsPart::read_body(&mut r)?;
        if r.n != BOOK_LEN {
            return None;
        }
        let mut snap = Self::empty();
        snap.dns = dns;
        Some(snap)
    }

    pub fn write(&self, out: &mut [u8]) -> usize {
        if out.len() < SNAP_LEN {
            return 0;
        }
        let mut w = W { buf: out, n: 0 };
        let ok = w.u32(SNAP_MAGIC)
            && w.u64(self.uptime_secs)
            && w.u64(self.rx_bytes)
            && w.u64(self.tx_bytes)
            && w.u64(self.rx_packets)
            && w.u64(self.tx_packets)
            && w.u64(self.nic_irqs)
            && w.u64(self.blk_irqs)
            && self.dns.write_body(&mut w)
            && w.n == SNAP_LEN;
        if ok {
            SNAP_LEN
        } else {
            0
        }
    }

    pub fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < SNAP_LEN {
            return None;
        }
        let mut r = R { buf: bytes, n: 0 };
        if r.u32()? != SNAP_MAGIC {
            return None;
        }
        let snap = Self {
            uptime_secs: r.u64()?,
            rx_bytes: r.u64()?,
            tx_bytes: r.u64()?,
            rx_packets: r.u64()?,
            tx_packets: r.u64()?,
            nic_irqs: r.u64()?,
            blk_irqs: r.u64()?,
            dns: DnsPart::read_body(&mut r)?,
        };
        if r.n != SNAP_LEN {
            return None;
        }
        Some(snap)
    }

    pub fn bucket_secs(&self) -> u32 {
        BUCKET_SECS
    }

    pub fn window_secs(&self) -> u32 {
        WINDOW_SECS
    }
}

struct W<'a> {
    buf: &'a mut [u8],
    n: usize,
}

impl W<'_> {
    fn u8(&mut self, value: u8) -> bool {
        if self.n >= self.buf.len() {
            return false;
        }
        self.buf[self.n] = value;
        self.n += 1;
        true
    }

    fn bytes(&mut self, bytes: &[u8]) -> bool {
        if self.n + bytes.len() > self.buf.len() {
            return false;
        }
        self.buf[self.n..self.n + bytes.len()].copy_from_slice(bytes);
        self.n += bytes.len();
        true
    }

    fn u32(&mut self, value: u32) -> bool {
        self.bytes(&value.to_le_bytes())
    }

    fn u64(&mut self, value: u64) -> bool {
        self.bytes(&value.to_le_bytes())
    }
}

struct R<'a> {
    buf: &'a [u8],
    n: usize,
}

impl<'a> R<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        if self.n + len > self.buf.len() {
            return None;
        }
        let out = &self.buf[self.n..self.n + len];
        self.n += len;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        let raw = self.bytes(4)?;
        Some(u32::from_le_bytes(raw.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        let raw = self.bytes(8)?;
        Some(u64::from_le_bytes(raw.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_and_snapshot_roundtrip() {
        let mut snap = Snapshot::empty();
        snap.uptime_secs = 8;
        snap.rx_bytes = 1000;
        snap.tx_bytes = 2000;
        snap.rx_packets = 10;
        snap.tx_packets = 11;
        snap.nic_irqs = 60;
        snap.blk_irqs = 4;
        snap.dns.answered = 3;
        snap.dns.blocked = 1;
        snap.dns.failed = 2;
        snap.dns.servfail = 1;
        snap.dns.refused = 1;
        snap.dns.clients = 1;
        snap.dns.clients_cap = CLIENT_CAP as u32;
        snap.dns.top_n = 1;
        snap.dns.top[0] = Client {
            ip: [10, 0, 2, 2],
            queries: 4,
        };
        snap.dns.buckets[BUCKETS - 1] = [3, 1, 2];
        let mut book = [0u8; BOOK_LEN];
        assert_eq!(snap.dns.write_book(&mut book), BOOK_LEN);
        let from = Snapshot::from_book(&book).expect("book");
        assert_eq!(from.dns, snap.dns);
        assert_eq!(from.uptime_secs, 0);
        let mut raw = [0u8; SNAP_LEN];
        assert_eq!(snap.write(&mut raw), SNAP_LEN);
        assert_eq!(Snapshot::read(&raw), Some(snap));
        assert!(Snapshot::read(&raw[..SNAP_LEN - 1]).is_none());
        assert!(Snapshot::from_book(&book[..8]).is_none());
    }
}
