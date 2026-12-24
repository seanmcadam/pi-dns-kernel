// Pool-thread scheduler flags. Every transition runs under `SCHED`.
//
// A pool thread's kernel stack is the `kstack` in `THREADS[i]`. `enter()`
// resets `sp` to the top of that stack, so a second core must not pick the
// thread up until the core that blocked it has unwound out of `enter()`.
// `on_cpu` is that guard: set before `enter()`, cleared after `enter()`
// returns. A waker may mark the thread `ST_RUNNABLE` while `on_cpu` is
// still true, but it must not `queue_push`. The core leaving `enter()`
// enqueues it once `on_cpu` is false.
//
// Main threads are not on this path. Each slot's main thread has its own
// `Task` and kernel stack, and only core 0's poll loop calls `enter()` on
// that stack (`resume` / `poll_*`). Secondary cores run `schedule_one` for
// pool threads only. `MAIN_BLOCKED` therefore cannot hand a main stack to
// another core while the first core is still inside `enter()`.
//
// `cargo test --lib` does not compile the kernel binary. `fault-log`
// includes this file so the host tests run.

const ST_EMPTY: u8 = 0;
const ST_RUNNABLE: u8 = 1;
const ST_RUNNING: u8 = 2;
const ST_BLOCKED: u8 = 3;
const ST_EXITED: u8 = 4;
const ST_DYING: u8 = 5;

const ACT_YIELD: u64 = 1;
const ACT_BLOCK: u64 = 5;
const ACT_PREEMPT: u64 = 4;

/// What a waker should do with a pool thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WakePlan {
    state: u8,
    push: bool,
}

/// Mark a blocked pool thread runnable. Enqueue only when it is off CPU
/// and not already on `RUN_Q`. A second wake is a no-op.
fn plan_wake(state: u8, on_cpu: bool, queued: bool) -> WakePlan {
    if state != ST_BLOCKED {
        return WakePlan { state, push: false };
    }
    WakePlan {
        state: ST_RUNNABLE,
        push: !on_cpu && !queued,
    }
}

/// `schedule_one` may call `enter()` only for a runnable thread that no
/// core is still unwinding.
fn can_enter(state: u8, on_cpu: bool) -> bool {
    state == ST_RUNNABLE && !on_cpu
}

/// A slot may be reused only after the core that ran it has cleared
/// `on_cpu`. `ST_EXITED` with no waiter is otherwise free.
fn slot_reusable(state: u8, waiter_none: bool, on_cpu: bool) -> bool {
    if on_cpu {
        return false;
    }
    state == ST_EMPTY || (state == ST_EXITED && waiter_none)
}

/// Join may publish the exit code while the exiting core is still in
/// `enter()`. The slot stays `ST_EXITED` until `on_cpu` is clear.
fn join_reap_state(state: u8, on_cpu: bool) -> u8 {
    if state == ST_EXITED && !on_cpu {
        ST_EMPTY
    } else {
        state
    }
}

/// `kill_slot` must not free a slot whose stack is still live.
/// `ST_RUNNING` stays running and the caller sets `DOOMED`.
fn kill_next_state(state: u8, on_cpu: bool) -> u8 {
    if state == ST_EMPTY {
        ST_EMPTY
    } else if state == ST_RUNNING {
        ST_RUNNING
    } else if state == ST_RUNNABLE || state == ST_DYING || on_cpu {
        ST_DYING
    } else {
        ST_EMPTY
    }
}

/// After `enter()` returns and `on_cpu` is clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterEnter {
    Reap,
    Requeue,
    Stay,
    ExitFault,
}

fn after_enter(state: u8, action: u64, doomed_or_dead: bool) -> AfterEnter {
    if doomed_or_dead || state == ST_DYING {
        return AfterEnter::Reap;
    }
    match action {
        ACT_YIELD | ACT_PREEMPT => {
            if state == ST_RUNNING || state == ST_RUNNABLE {
                AfterEnter::Requeue
            } else {
                AfterEnter::Stay
            }
        }
        ACT_BLOCK => {
            if state == ST_RUNNABLE {
                AfterEnter::Requeue
            } else {
                AfterEnter::Stay
            }
        }
        _ => {
            if state == ST_RUNNING {
                AfterEnter::ExitFault
            } else {
                AfterEnter::Stay
            }
        }
    }
}

/// Busy while a core still holds the stack, even if the thread already
/// blocked or exited.
fn slot_thread_busy(state: u8, on_cpu: bool) -> bool {
    on_cpu || state == ST_RUNNING || state == ST_DYING || state == ST_RUNNABLE
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = 4;

    struct Mini {
        state: [u8; N],
        on_cpu: [bool; N],
        queued: [bool; N],
        waiter_none: [bool; N],
        q: [i16; N],
        qlen: usize,
        pushes: [u8; N],
    }

    impl Mini {
        fn new() -> Self {
            Self {
                state: [ST_EMPTY; N],
                on_cpu: [false; N],
                queued: [false; N],
                waiter_none: [true; N],
                q: [-1; N],
                qlen: 0,
                pushes: [0; N],
            }
        }

        fn spawn_running(&mut self, i: usize) {
            self.state[i] = ST_RUNNING;
            self.on_cpu[i] = true;
            self.queued[i] = false;
            self.waiter_none[i] = true;
        }

        fn block(&mut self, i: usize) {
            self.state[i] = ST_BLOCKED;
        }

        fn push(&mut self, i: usize) {
            if self.queued[i] || self.on_cpu[i] || self.state[i] != ST_RUNNABLE {
                return;
            }
            if self.qlen >= N {
                return;
            }
            self.q[self.qlen] = i as i16;
            self.qlen += 1;
            self.queued[i] = true;
            self.pushes[i] = self.pushes[i].saturating_add(1);
        }

        fn wake(&mut self, i: usize) {
            let plan = plan_wake(self.state[i], self.on_cpu[i], self.queued[i]);
            self.state[i] = plan.state;
            if plan.push {
                self.push(i);
            }
        }

        fn schedule_return(&mut self, i: usize, action: u64, doomed_or_dead: bool) {
            self.on_cpu[i] = false;
            match after_enter(self.state[i], action, doomed_or_dead) {
                AfterEnter::Reap => {
                    self.state[i] = ST_EMPTY;
                    self.queued[i] = false;
                }
                AfterEnter::Requeue => {
                    if self.state[i] == ST_RUNNING {
                        self.state[i] = ST_RUNNABLE;
                    }
                    self.push(i);
                }
                AfterEnter::Stay => {}
                AfterEnter::ExitFault => {
                    if self.state[i] == ST_RUNNING {
                        self.state[i] = ST_EXITED;
                    }
                }
            }
        }

        fn kill(&mut self, i: usize) {
            let next = kill_next_state(self.state[i], self.on_cpu[i]);
            self.state[i] = next;
            if next == ST_EMPTY {
                self.queued[i] = false;
            }
        }

        fn try_reuse(&mut self, i: usize) -> bool {
            if !slot_reusable(self.state[i], self.waiter_none[i], self.on_cpu[i]) {
                return false;
            }
            self.state[i] = ST_RUNNABLE;
            self.on_cpu[i] = false;
            self.push(i);
            true
        }
    }

    #[test]
    fn wake_while_on_cpu_does_not_enqueue_until_enter_returns() {
        let mut m = Mini::new();
        m.spawn_running(0);
        m.block(0);
        m.wake(0);
        assert_eq!(m.state[0], ST_RUNNABLE);
        assert!(m.on_cpu[0]);
        assert!(!m.queued[0]);
        assert_eq!(m.qlen, 0);
        assert_eq!(m.pushes[0], 0);
        assert!(!can_enter(m.state[0], m.on_cpu[0]));

        m.schedule_return(0, ACT_BLOCK, false);
        assert!(!m.on_cpu[0]);
        assert_eq!(m.state[0], ST_RUNNABLE);
        assert!(m.queued[0]);
        assert_eq!(m.qlen, 1);
        assert_eq!(m.q[0], 0);
        assert_eq!(m.pushes[0], 1);
        assert!(can_enter(m.state[0], m.on_cpu[0]));
    }

    #[test]
    fn double_wake_while_on_cpu_or_already_runnable_does_not_duplicate() {
        let mut m = Mini::new();
        m.spawn_running(1);
        m.block(1);
        m.wake(1);
        m.wake(1);
        assert_eq!(m.state[1], ST_RUNNABLE);
        assert_eq!(m.qlen, 0);
        assert_eq!(m.pushes[1], 0);

        m.schedule_return(1, ACT_BLOCK, false);
        assert_eq!(m.pushes[1], 1);
        assert_eq!(m.qlen, 1);

        m.wake(1);
        m.wake(1);
        assert_eq!(m.state[1], ST_RUNNABLE);
        assert_eq!(m.pushes[1], 1);
        assert_eq!(m.qlen, 1);
    }

    #[test]
    fn kill_or_exit_while_on_cpu_holds_the_slot_until_on_cpu_clears() {
        let mut m = Mini::new();
        m.spawn_running(2);
        m.block(2);
        m.kill(2);
        assert_eq!(m.state[2], ST_DYING);
        assert!(m.on_cpu[2]);
        assert!(!slot_reusable(m.state[2], true, m.on_cpu[2]));
        assert!(!m.try_reuse(2));
        assert!(slot_thread_busy(m.state[2], m.on_cpu[2]));

        m.schedule_return(2, ACT_BLOCK, true);
        assert!(!m.on_cpu[2]);
        assert_eq!(m.state[2], ST_EMPTY);
        assert!(slot_reusable(m.state[2], true, m.on_cpu[2]));
        assert!(m.try_reuse(2));
        assert_eq!(m.state[2], ST_RUNNABLE);

        let mut exited = Mini::new();
        exited.spawn_running(3);
        exited.state[3] = ST_EXITED;
        exited.waiter_none[3] = true;
        assert!(!slot_reusable(
            exited.state[3],
            exited.waiter_none[3],
            exited.on_cpu[3]
        ));
        assert_eq!(
            join_reap_state(exited.state[3], exited.on_cpu[3]),
            ST_EXITED
        );
        exited.kill(3);
        assert_eq!(exited.state[3], ST_DYING);
        assert!(!exited.try_reuse(3));

        exited.schedule_return(3, 2, true);
        assert_eq!(exited.state[3], ST_EMPTY);
        assert_eq!(join_reap_state(ST_EXITED, false), ST_EMPTY);
        assert!(slot_reusable(ST_EXITED, true, false));
        assert!(!slot_reusable(ST_EXITED, true, true));
    }

    #[test]
    fn yield_requeues_running_or_already_runnable() {
        assert_eq!(
            after_enter(ST_RUNNING, ACT_YIELD, false),
            AfterEnter::Requeue
        );
        assert_eq!(
            after_enter(ST_RUNNABLE, ACT_PREEMPT, false),
            AfterEnter::Requeue
        );
        assert_eq!(after_enter(ST_BLOCKED, ACT_BLOCK, false), AfterEnter::Stay);
        assert_eq!(
            after_enter(ST_RUNNABLE, ACT_BLOCK, false),
            AfterEnter::Requeue
        );
        assert_eq!(after_enter(ST_RUNNING, ACT_YIELD, true), AfterEnter::Reap);
        assert_eq!(kill_next_state(ST_RUNNING, true), ST_RUNNING);
        assert_eq!(kill_next_state(ST_BLOCKED, false), ST_EMPTY);
        assert_eq!(kill_next_state(ST_BLOCKED, true), ST_DYING);
        assert_eq!(plan_wake(ST_RUNNABLE, false, true).push, false);
        assert_eq!(plan_wake(ST_BLOCKED, false, false).push, true);
    }
}
