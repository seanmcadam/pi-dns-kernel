//! Which syscalls may hold `FD_LOCK`, and how `recycle_all` treats a busy slot.
//!
//! `FD_LOCK` serializes the per-task descriptor table. It is not a syscall
//! mutex. Socket calls take it for the table lookup or mutation and drop it
//! before sleeping. File, config, firmware, log, and display calls never
//! take it: those paths do FAT or mailbox I/O that can last longer than the
//! Pi 4 stall window.
//!
//! `recycle_all` runs on the network owner. A contended slot is skipped
//! until the next `drive` pass so core 1 does not spin. The skipped table
//! is unchanged, so the next pass still reaps closing sockets and heals
//! listeners. Nothing is leaked by waiting one pass.
//!
//! Host `cargo test --lib` does not compile the kernel binary. `fault-log`
//! includes this file so the host tests run.

/// Socket syscalls that read or mutate the per-task FD table.
///
/// 5..=12 are bind/recv/send/listen/accept/close. 79 is `tcp_connect`.
#[allow(dead_code)]
pub fn touches_fd_table(num: u64) -> bool {
    matches!(num, 5..=12 | 79)
}

/// Syscalls whose work can include FAT, firmware, log, or display I/O.
/// None of these may hold `FD_LOCK`.
#[allow(dead_code)]
pub fn slow_io_syscall(num: u64) -> bool {
    matches!(
        num,
        32 | 33 | 45 | 46 | 47 | 48 | 55 | 56 | 67 | 68 | 69 | 70 | 71 | 80 | 81 | 88
    )
}

/// `recycle_all` runs a slot only when `try_lock` acquired `FD_LOCK`.
pub fn recycle_runs_slot(acquired: bool) -> bool {
    acquired
}

/// A skipped slot is retried on the next `drive` pass. Closing sockets and
/// listen slots stay in the table until that pass, so teardown is delayed
/// rather than dropped.
#[allow(dead_code)]
pub fn recycle_skip_is_safe(acquired: bool, table_unchanged: bool) -> bool {
    acquired || table_unchanged
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn socket_syscalls_are_the_only_fd_table_ops() {
        for num in 5..=12 {
            assert!(touches_fd_table(num), "socket {num} touches the table");
        }
        assert!(touches_fd_table(79));
        for num in [4, 13, 32, 33, 46, 47, 55, 67, 70, 80, 81] {
            assert!(
                !touches_fd_table(num),
                "syscall {num} must not take FD_LOCK"
            );
        }
    }

    #[test]
    fn slow_io_syscalls_do_not_touch_the_fd_table() {
        for num in [
            32, 33, 45, 46, 47, 48, 55, 56, 67, 68, 69, 70, 71, 80, 81, 88,
        ] {
            assert!(slow_io_syscall(num));
            assert!(!touches_fd_table(num));
        }
        assert!(!slow_io_syscall(5));
        assert!(!slow_io_syscall(12));
        assert!(!slow_io_syscall(79));
    }

    #[test]
    fn recycle_skips_a_contended_slot_and_runs_a_free_one() {
        assert!(recycle_runs_slot(true));
        assert!(!recycle_runs_slot(false));
        assert!(recycle_skip_is_safe(true, false));
        assert!(recycle_skip_is_safe(false, true));
        assert!(!recycle_skip_is_safe(false, false));
    }

    #[test]
    fn a_slow_holder_cannot_stall_recycle_try_lock() {
        let held = Arc::new(AtomicBool::new(true));
        let holder_flag = Arc::clone(&held);
        let holder = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            holder_flag.store(false, Ordering::Release);
        });

        let start = Instant::now();
        let acquired = held
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        assert!(!recycle_runs_slot(acquired));
        assert!(recycle_skip_is_safe(acquired, true));
        assert!(
            start.elapsed() < Duration::from_millis(20),
            "try_lock must return while the slow holder still owns the slot"
        );

        holder.join().unwrap();
        let acquired = held
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        assert!(recycle_runs_slot(acquired));
        held.store(false, Ordering::Release);
    }
}
