//! One snapshot for the HDMI panel and for `/status`.
//!
//! The DNS task publishes the query book. This gathers that book together
//! with the NIC counters already kept in the kernel. Callers render the
//! result; they do not collect the fields again.

/// Fill `out` with the current snapshot. Returns 0 when `out` is short.
pub fn write_snapshot(out: &mut [u8]) -> usize {
    gather().write(out)
}

pub fn gather() -> version::panel::Snapshot {
    let (rx_packets, tx_packets) = crate::board::packet_counts();
    let (rx_bytes, tx_bytes) = crate::board::packet_bytes();
    let (nic_irqs, blk_irqs) = crate::interrupts::irq_counts();
    let mut book = [0u8; version::panel::BOOK_LEN];
    let n = crate::dns::copy_query_book(&mut book);
    let mut snap = if n == book.len() {
        version::panel::Snapshot::from_book(&book).unwrap_or_else(version::panel::Snapshot::empty)
    } else {
        version::panel::Snapshot::empty()
    };
    snap.uptime_secs = crate::timer::uptime_secs();
    snap.rx_bytes = rx_bytes;
    snap.tx_bytes = tx_bytes;
    snap.rx_packets = u64::from(rx_packets);
    snap.tx_packets = u64::from(tx_packets);
    snap.nic_irqs = nic_irqs;
    snap.blk_irqs = blk_irqs;
    snap
}
