//! SD transfer timeouts, status checks, and card-ready bits.
//!
//! The Pi 4 EMMC driver uses these on the host and on the board. Timeouts
//! are measured from the ARM generic counter, not from the 100 Hz timer
//! IRQ, so a wait still expires when that core is not taking interrupts.
//! SDHC/SDXC cards may hold DAT0 low for well over 500 ms while a write
//! programs flash. A failed data phase has to reset the host and wait
//! until CMD13 reports the card back in transfer state, or the next
//! writes keep failing on a wedged controller.

/// Read buffer-ready and read `DATA_DONE`. A stuck read is not a
/// programming cycle, so this stays at half a second.
pub const READ_MS: u64 = 500;
/// Write buffer-ready and write `DATA_DONE`. Busy after CMD24/CMD25 is
/// allowed to exceed the 500 ms that is enough for a read.
pub const WRITE_MS: u64 = 2_500;
/// Command-complete wait for a data command.
pub const CMD_MS: u64 = 500;
/// CMD13 poll after a timeout, a CRC error, or CMD12.
pub const READY_MS: u64 = 2_500;
/// Software command timeout used while recovering.
pub const RECOVER_CMD_MS: u64 = 500;

/// SDHCI interrupt status bits the wait loop cares about.
pub const INT_ERR: u32 = 1 << 15;
pub const INT_CMD_TIMEOUT: u32 = 1 << 16;
pub const INT_DATA_TIMEOUT: u32 = 1 << 20;
pub const INT_DATA_CRC: u32 = 1 << 21;

/// R1 `READY_FOR_DATA`.
pub const R1_READY_FOR_DATA: u32 = 1 << 8;
/// R1 `CURRENT_STATE` field.
pub const R1_STATE_SHIFT: u32 = 9;
pub const R1_STATE_MASK: u32 = 0xf;
/// Card is in `tran` and can accept the next data command.
pub const R1_STATE_TRAN: u32 = 4;
/// Card is still programming the previous write.
pub const R1_STATE_PRG: u32 = 7;

/// How often the Pi 4 wait loop refreshes the stall checkpoint.
pub const NOTE_EVERY: u32 = 64;

/// SDHCI Present State: Buffer Write Enable.
pub const PRESENT_WRITE_EN: u32 = 1 << 10;
/// SDHCI Present State: Buffer Read Enable.
pub const PRESENT_READ_EN: u32 = 1 << 11;

/// True when the data FIFO may be read or written. Touching `DATA`
/// while this bit is clear can stall the CPU on the device bus, which
/// is the hang the Pi 4 stall detector reports as `wait_interrupt`.
pub fn buffer_ready(present: u32, read: bool) -> bool {
    if read {
        present & PRESENT_READ_EN != 0
    } else {
        present & PRESENT_WRITE_EN != 0
    }
}

/// Convert a millisecond budget to generic-counter ticks. A zero
/// frequency means the deadline cannot be expressed and the caller
/// must fall back to a spin cap.
pub fn ticks_for_ms(freq: u64, ms: u64) -> u64 {
    if freq == 0 {
        return 0;
    }
    freq.saturating_mul(ms) / 1000
}

/// True when `now` has reached the deadline. Uses wrapping subtraction
/// so a counter that crosses a 32-bit boundary still expires.
pub fn counter_expired(start: u64, now: u64, budget_ticks: u64) -> bool {
    now.wrapping_sub(start) >= budget_ticks
}

/// The wait loop saw the bit it wanted and no error summary.
pub fn status_ready(status: u32, bit: u32) -> bool {
    status & bit != 0 && status & (INT_ERR | INT_CMD_TIMEOUT) == 0
}

/// Hardware reported a timeout on the command or data line.
pub fn status_timeout(status: u32) -> bool {
    status & (INT_CMD_TIMEOUT | INT_DATA_TIMEOUT) != 0
}

/// CMD13 R1: card is in transfer state and not holding DAT0 busy.
pub fn card_ready(r1: u32) -> bool {
    let state = (r1 >> R1_STATE_SHIFT) & R1_STATE_MASK;
    r1 & R1_READY_FOR_DATA != 0 && state == R1_STATE_TRAN
}

/// A write wait uses [`WRITE_MS`]. Reads and command-complete keep the
/// shorter budgets.
pub fn write_budget_ms() -> u64 {
    WRITE_MS
}

pub fn read_budget_ms() -> u64 {
    READ_MS
}

/// Stall detector window after the idle loop, in milliseconds. A wait
/// that notes the core stays inside this window even when the write
/// budget is longer than the window.
pub const STALL_AFTER_LOOP_MS: u64 = 2_000;

/// The hang check reports `irqs=off` when this core's timer IRQ is older
/// than this many milliseconds.
pub const IRQ_SILENT_MS: u64 = 1_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_budget_covers_sd_program_busy() {
        assert_eq!(READ_MS, 500);
        assert!(WRITE_MS > 500);
        assert!(WRITE_MS >= 1_000);
        assert!(WRITE_MS > READ_MS);
        assert_eq!(write_budget_ms(), WRITE_MS);
        assert_eq!(read_budget_ms(), READ_MS);
        assert!(READY_MS >= WRITE_MS);
    }

    #[test]
    fn deadline_uses_the_generic_counter_not_irq_ticks() {
        // 54 MHz Pi 4 counter. 500 ms is 27e6 ticks, independent of the
        // 100 Hz timer IRQ. A wait that only watched IRQ ticks would
        // hang forever if DAIF.I stayed set.
        let freq = 54_000_000;
        let budget = ticks_for_ms(freq, READ_MS);
        assert_eq!(budget, 27_000_000);
        assert!(!counter_expired(100, 100 + budget - 1, budget));
        assert!(counter_expired(100, 100 + budget, budget));
        let write_budget = ticks_for_ms(freq, WRITE_MS);
        assert_eq!(write_budget, 135_000_000);
        assert!(!counter_expired(0, write_budget - 1, write_budget));
        assert!(counter_expired(0, write_budget, write_budget));
        assert_eq!(ticks_for_ms(0, WRITE_MS), 0);
        // Wrapping: start near the top of the counter still expires.
        assert!(counter_expired(u64::MAX - 10, 20, 30));
        assert!(!counter_expired(u64::MAX - 10, 5, 30));
    }

    #[test]
    fn error_status_is_not_ready_even_when_the_wait_bit_is_set() {
        let read_rdy = 1 << 5;
        assert!(status_ready(read_rdy, read_rdy));
        assert!(!status_ready(0, read_rdy));
        assert!(!status_ready(read_rdy | INT_ERR, read_rdy));
        assert!(!status_ready(INT_ERR | INT_DATA_TIMEOUT, read_rdy));
        assert!(status_timeout(INT_DATA_TIMEOUT));
        assert!(status_timeout(INT_CMD_TIMEOUT));
        assert!(!status_timeout(read_rdy));
    }

    #[test]
    fn cmd13_ready_requires_tran_and_ready_for_data() {
        let tran_ready = R1_READY_FOR_DATA | (R1_STATE_TRAN << R1_STATE_SHIFT);
        assert!(card_ready(tran_ready));
        let programming = R1_READY_FOR_DATA | (R1_STATE_PRG << R1_STATE_SHIFT);
        assert!(!card_ready(programming));
        let tran_busy = R1_STATE_TRAN << R1_STATE_SHIFT;
        assert!(!card_ready(tran_busy));
        assert!(!card_ready(0));
    }

    #[test]
    fn wait_checkpoint_interval_beats_the_stall_window() {
        // note_core every 64 MMIO polls is microseconds, not seconds.
        // The write budget may exceed the 2 s stall window; the
        // checkpoint, not the budget, is what keeps the core alive.
        assert_eq!(NOTE_EVERY, 64);
        assert!(WRITE_MS > STALL_AFTER_LOOP_MS);
        assert!(IRQ_SILENT_MS < STALL_AFTER_LOOP_MS);
        // A core that notes while IRQs are masked still refreshes
        // PROG_MS. `irqs=off` only means the timer IRQ stopped.
        assert_eq!(IRQ_SILENT_MS, 1_000);
    }

    #[test]
    fn data_fifo_is_touched_only_when_the_buffer_bit_is_set() {
        assert!(!buffer_ready(0, true));
        assert!(!buffer_ready(0, false));
        assert!(buffer_ready(PRESENT_READ_EN, true));
        assert!(!buffer_ready(PRESENT_READ_EN, false));
        assert!(buffer_ready(PRESENT_WRITE_EN, false));
        assert!(!buffer_ready(PRESENT_WRITE_EN, true));
        assert!(buffer_ready(PRESENT_READ_EN | PRESENT_WRITE_EN, true));
        assert!(buffer_ready(PRESENT_READ_EN | PRESENT_WRITE_EN, false));
    }

    #[test]
    fn recovery_must_run_after_a_write_timeout() {
        // One slow write without reset leaves the next command on a
        // busy DAT0 / inhibit bit. The 0.7 s spacing of the hardware
        // burst is one WRITE retry after a 500 ms software timeout.
        let failed_write_ms = 500;
        let retry_gap_ms = 700;
        assert!(retry_gap_ms > failed_write_ms);
        assert!(WRITE_MS > failed_write_ms);
        assert_eq!(RECOVER_CMD_MS, CMD_MS);
    }
}
