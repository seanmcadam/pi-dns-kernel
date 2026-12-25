//! Seqlock for the unix-ms / timer-at pair.
//!
//! The sequence is odd while a writer holds the pair and even when the two
//! fields are stable. Readers loop while the sequence is odd or if it
//! changed across the two field loads.
//!
//! AArch64 `stlr` / `ldar` only order one side of the access, so the writer
//! claims an odd sequence with a CAS and then a Release fence before the
//! data stores, and the reader takes an Acquire fence after the data loads
//! before it re-reads the sequence.

use core::sync::atomic::{fence, AtomicI64, AtomicU64, Ordering};

pub struct ClockSeq {
    seq: AtomicU64,
    unix_ms: AtomicI64,
    timer_at: AtomicU64,
}

impl ClockSeq {
    pub const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            unix_ms: AtomicI64::new(0),
            timer_at: AtomicU64::new(0),
        }
    }

    pub fn write(&self, unix_ms: i64, timer_at: u64) {
        let seq = loop {
            let seq = self.seq.load(Ordering::Relaxed);
            if seq & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            if self
                .seq
                .compare_exchange(
                    seq,
                    seq.wrapping_add(1),
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                break seq;
            }
        };
        // Keep the data stores after the odd sequence is visible.
        fence(Ordering::Release);
        self.unix_ms.store(unix_ms, Ordering::Relaxed);
        self.timer_at.store(timer_at, Ordering::Relaxed);
        fence(Ordering::Release);
        self.seq.store(seq.wrapping_add(2), Ordering::Relaxed);
    }

    pub fn read(&self) -> (i64, u64) {
        loop {
            let start = self.seq.load(Ordering::Acquire);
            if start & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let unix_ms = self.unix_ms.load(Ordering::Relaxed);
            let timer_at = self.timer_at.load(Ordering::Relaxed);
            // Keep the data loads before the second sequence sample.
            fence(Ordering::Acquire);
            let end = self.seq.load(Ordering::Relaxed);
            if start == end {
                return (unix_ms, timer_at);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering as StdOrdering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn write_then_read_returns_the_pair() {
        let clock = ClockSeq::new();
        clock.write(1_700_000_000_000, 50);
        assert_eq!(clock.read(), (1_700_000_000_000, 50));
        clock.write(1_700_000_000_250, 80);
        assert_eq!(clock.read(), (1_700_000_000_250, 80));
    }

    #[test]
    fn sequence_is_even_when_stable() {
        let clock = ClockSeq::new();
        assert_eq!(clock.seq.load(Ordering::Acquire) & 1, 0);
        clock.write(10, 20);
        assert_eq!(clock.seq.load(Ordering::Acquire) & 1, 0);
    }

    #[test]
    fn concurrent_readers_never_see_a_torn_pair() {
        let clock = Arc::new(ClockSeq::new());
        clock.write(1_000, 1_000);
        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..3 {
            let clock = Arc::clone(&clock);
            let stop = Arc::clone(&stop);
            readers.push(thread::spawn(move || {
                while !stop.load(StdOrdering::Relaxed) {
                    let (unix_ms, timer_at) = clock.read();
                    assert_eq!(
                        unix_ms, timer_at as i64,
                        "torn pair unix_ms={unix_ms} timer_at={timer_at}"
                    );
                }
            }));
        }
        let writer = {
            let clock = Arc::clone(&clock);
            thread::spawn(move || {
                for step in 1..20_000i64 {
                    clock.write(1_000 + step, (1_000 + step) as u64);
                }
            })
        };
        writer.join().unwrap();
        stop.store(true, StdOrdering::Relaxed);
        for reader in readers {
            reader.join().unwrap();
        }
        let (unix_ms, timer_at) = clock.read();
        assert_eq!(unix_ms, timer_at as i64);
    }

    #[test]
    fn reader_stays_within_one_step_of_a_sample() {
        let clock = Arc::new(ClockSeq::new());
        let first = 5_000i64;
        let second = 9_000i64;
        clock.write(first, first as u64);
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let clock = Arc::clone(&clock);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(StdOrdering::Relaxed) && Instant::now() < deadline {
                    let (unix_ms, timer_at) = clock.read();
                    let sample = unix_ms;
                    assert!(
                        sample == first || sample == second,
                        "unix_ms {sample} is neither sample"
                    );
                    assert_eq!(sample, timer_at as i64);
                }
            })
        };
        thread::sleep(Duration::from_millis(5));
        clock.write(second, second as u64);
        thread::sleep(Duration::from_millis(5));
        stop.store(true, StdOrdering::Relaxed);
        reader.join().unwrap();
        assert_eq!(clock.read(), (second, second as u64));
    }
}
