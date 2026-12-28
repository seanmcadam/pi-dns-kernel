//! Ten EL0 slots. The boot self-test runs on slot 0, then DNS reuses it.
//!
//! Each task has its own user pages, TTBR0 root, ASID, kernel stack, and fd
//! table. They share the virtual window at `0x1_0000_0000`. Switching tasks
//! writes that task's TTBR0 and ASID, then erets into its saved context.
//!
//! A task yields when its socket would block or after it has finished one
//! turn. A timer IRQ at EL0 also ends the turn after two ticks (20 ms). The
//! IRQ returns to the poll loop instead of switching inside the handler, so
//! the NIC is polled on that path and smoltcp is never reentered. An IRQ
//! taken during a syscall stays at EL1 and does not preempt: the stack is
//! only touched from the poll loop. The boot test still watches the tick
//! count, and it now does so across a preemption.
//!
//! Syscall number in x8, arguments in x0-x5, result in x0. `syscall` handles
//! 0 through 42, 44 through 88, and 43 in a lab build. An unknown number
//! returns -1. A log pointer outside the user window returns -2. Neither
//! path faults.

use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

core::arch::global_asm!(include_str!("task.s"));

const USER_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/user.bin"));
const DNS_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dns.bin"));
const HTTP_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/http.bin"));
const BLOCK_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/block.bin"));
const LOG_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/log.bin"));
const TELNET_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/telnet.bin"));
const VNC_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vnc.bin"));
const NTP_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ntp.bin"));
const WATCHDOG_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/watchdog.bin"));
include!(concat!(env!("OUT_DIR"), "/dns_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/block_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/http_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/log_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/telnet_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/vnc_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/ntp_meta.rs"));
include!(concat!(env!("OUT_DIR"), "/watchdog_meta.rs"));

const RESUME: u64 = 0;
const YIELD: u64 = 1;
const EXIT: u64 = 2;
const FAULT: u64 = 3;
const PREEMPT: u64 = 4;
const BLOCK: u64 = 5;

const LOG_PUBLISH: u64 = 39;
const LOG_FOLLOW: u64 = 40;
const LOG_WAKE: u64 = 41;
const DEBUG_STATUS: u64 = 42;
#[cfg(lab_halt)]
const DEBUG_CRASH: u64 = 43;
const LOG_RELOAD: u64 = 45;
const CONFIG_READ: u64 = 46;
const CONFIG_WRITE: u64 = 47;
const LOG_FILL: u64 = 48;
const CONFIG_SET_CACHE: u64 = 49;
const CONFIG_CACHE_REAP: u64 = 50;
const TIMER_TICKS: u64 = 51;
const TIMER_FREQ: u64 = 52;
const SET_CACHE_STATS: u64 = 53;
const CACHE_PLANT: u64 = 54;
const DISPLAY_IO: u64 = 55;
const DISPLAY_SET: u64 = 56;
const SET_DNS_TOP: u64 = 57;
const SET_UPSTREAM_HEALTH: u64 = 60;
const UPSTREAM_HEALTH: u64 = 61;
const CONFIG_PROBE_SECS: u64 = 62;
const NET_READY: u64 = 63;
const NET_COUNTERS: u64 = 64;
const SET_DNS_LOAD: u64 = 65;
const NET_EXTRA: u64 = 66;
const FW: u64 = 67;
const SD_STATUS: u64 = 68;
const HDMI_CONSOLE: u64 = 69;
const VCLOG_READ: u64 = 70;
const CRASH: u64 = 71;
const BOOT: u64 = 72;
const BOARD: u64 = 73;
const POWER: u64 = 58;
const VNC_CTRL: u64 = 59;
const THREAD_CREATE: u64 = 34;
const THREAD_EXIT: u64 = 35;
const THREAD_JOIN: u64 = 36;
const THREAD_TRY_JOIN: u64 = 44;
const FUTEX_WAIT: u64 = 37;
const FUTEX_WAKE: u64 = 38;

/// The virtual timer is 100 Hz, so each tick is 10 ms. A task that never
/// yields is forced back to the poll loop after this many EL0 ticks.
const QUANTUM_TICKS: u64 = 2;

#[repr(C, align(16))]
pub struct TaskContext {
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub elr: u64,
    pub spsr: u64,
    pub fpsr: u64,
    pub fpcr: u64,
    pub q: [u64; 64],
}

const _: () = assert!(core::mem::offset_of!(TaskContext, sp_el0) == 248);
const _: () = assert!(core::mem::offset_of!(TaskContext, elr) == 256);
const _: () = assert!(core::mem::offset_of!(TaskContext, spsr) == 264);
const _: () = assert!(core::mem::offset_of!(TaskContext, fpsr) == 272);
const _: () = assert!(core::mem::offset_of!(TaskContext, fpcr) == 280);
const _: () = assert!(core::mem::offset_of!(TaskContext, q) == 288);

#[repr(C, align(4096))]
struct UserMem {
    code: [u8; crate::fault_log::USER_CODE_BYTES as usize],
    data: [u8; crate::fault_log::USER_DATA_BYTES as usize],
    heap: [u8; crate::fault_log::USER_HEAP_BYTES as usize],
    stack: [u8; crate::fault_log::USER_STACK_BYTES as usize],
}

const KSTACK_BYTES: usize = 64 * 1024;
const CTX_BYTES: usize = 800;
const _: () = assert!(core::mem::size_of::<TaskContext>() == CTX_BYTES);

// The context occupies the first page. The next page is the overflow guard
// and stays unmapped. The stack grows down from the page after that, and
// one more unmapped page sits at the initial SP. The frames stay in this
// struct; the MMU does not return them to the heap.
#[repr(C, align(4096))]
struct Task {
    ctx: TaskContext,
    _pad: [u8; 4096 - CTX_BYTES],
    guard_below: [u8; 4096],
    kstack: [u8; KSTACK_BYTES],
    guard_above: [u8; 4096],
}

const _: () = assert!(core::mem::offset_of!(Task, guard_below) == 4096);
const _: () = assert!(core::mem::offset_of!(Task, kstack) == 8192);
const _: () = assert!(core::mem::offset_of!(Task, guard_above) == 8192 + KSTACK_BYTES);

const fn blank_task() -> Task {
    Task {
        ctx: TaskContext {
            x: [0; 31],
            sp_el0: 0,
            elr: 0,
            spsr: 0,
            fpsr: 0,
            fpcr: 0,
            q: [0; 64],
        },
        _pad: [0; 4096 - CTX_BYTES],
        guard_below: [0; 4096],
        kstack: [0; KSTACK_BYTES],
        guard_above: [0; 4096],
    }
}

/// True when `va` falls in the unmapped page under or above an EL1 stack.
pub fn is_kstack_guard_va(va: u64) -> bool {
    let page = va & !4095;
    unsafe {
        if task_guard(addr_of!(TASK), page)
            || task_guard(addr_of!(HTTP_TASK), page)
            || task_guard(addr_of!(LOG_TASK), page)
            || task_guard(addr_of!(SPIN_TASK), page)
            || task_guard(addr_of!(TELNET_TASK), page)
            || task_guard(addr_of!(VNC_TASK), page)
            || task_guard(addr_of!(HDMI_TASK), page)
            || task_guard(addr_of!(BLOCK_TASK), page)
            || task_guard(addr_of!(NTP_TASK), page)
            || task_guard(addr_of!(WATCHDOG_TASK), page)
        {
            return true;
        }
        let mut index = 0;
        while index < MAX_THREADS {
            if task_guard(addr_of!(THREADS[index].task), page) {
                return true;
            }
            index += 1;
        }
    }
    false
}

pub fn is_kstack_guard_pa(pa: u64) -> bool {
    is_kstack_guard_va(crate::addr::phys_to_virt(pa & !4095))
}

unsafe fn task_guard(task: *const Task, page: u64) -> bool {
    let below = addr_of!((*task).guard_below) as u64;
    let above = addr_of!((*task).guard_above) as u64;
    page == below || page == above
}

static mut LOG_TASK: Task = blank_task();

static mut SPIN_TASK: Task = blank_task();

static mut HTTP_TASK: Task = blank_task();

static mut TASK: Task = blank_task();

static mut SCENARIO: u64 = 0;
/// Real-task EL0 faults. The boot self-test is not counted. Four faults
/// freeze the HDMI rows and halt so a restart storm cannot scroll the
/// evidence off the panel.
#[cfg(feature = "board-pi4")]
static EL0_FAULTS: AtomicU32 = AtomicU32::new(0);
static mut EXIT_CODE: u64 = 0;
static mut LOG_OK: bool = false;
static mut YIELD_OK: bool = false;
static mut TICKS_SEEN: bool = false;
static mut EXIT_OK: bool = false;
static mut BAD_SYSCALL: bool = false;
static mut BAD_POINTER: bool = false;
static mut KERN_KILLED: bool = false;
static mut PRIV_KILLED: bool = false;
static mut EXEC_KILLED: bool = false;
static mut STACK_KILLED: bool = false;
static mut PREEMPT_OK: bool = false;
static EL0_IRQS: AtomicU64 = AtomicU64::new(0);
static mut DNS_LIVE: bool = false;
static mut HTTP_LIVE: bool = false;
static mut SPIN_LIVE: bool = false;
static mut LOG_LIVE: bool = false;
static mut TELNET_LIVE: bool = false;
static mut VNC_LIVE: bool = false;
static mut HDMI_LIVE: bool = false;
static mut BLOCK_LIVE: bool = false;
static mut NTP_LIVE: bool = false;
static mut WATCHDOG_LIVE: bool = false;

pub const DNS_SLOT: usize = 0;
pub const HTTP_SLOT: usize = 1;
pub const SPIN_SLOT: usize = 2;
pub const LOG_SLOT: usize = 3;
pub const TELNET_SLOT: usize = 4;
pub const VNC_SLOT: usize = 5;
pub const HDMI_SLOT: usize = 6;
pub const BLOCK_SLOT: usize = 7;
pub const NTP_SLOT: usize = 8;
pub const WATCHDOG_SLOT: usize = 9;
const TASK_SLOTS: usize = 10;

// `blocklist::gate` is the allow list for syscalls that change the card,
// the clock, power, or another task. These numbers are that list's slots.
const _: () = assert!(DNS_SLOT == blocklist::gate::DNS);
const _: () = assert!(HTTP_SLOT == blocklist::gate::HTTP);
const _: () = assert!(SPIN_SLOT == blocklist::gate::SPIN);
const _: () = assert!(LOG_SLOT == blocklist::gate::LOG);
const _: () = assert!(TELNET_SLOT == blocklist::gate::TELNET);
const _: () = assert!(VNC_SLOT == blocklist::gate::VNC);
const _: () = assert!(HDMI_SLOT == blocklist::gate::HDMI);
const _: () = assert!(BLOCK_SLOT == blocklist::gate::BLOCK);
const _: () = assert!(NTP_SLOT == blocklist::gate::NTP);
const _: () = assert!(WATCHDOG_SLOT == blocklist::gate::WATCHDOG);
const _: () = assert!(TASK_SLOTS == blocklist::gate::SLOTS);

const LOG_CODE_BYTES: usize = crate::fault_log::slot_span(LOG_SLOT).code as usize;
const LOG_DATA_BYTES: usize = crate::fault_log::slot_span(LOG_SLOT).data as usize;
const LOG_STACK_BYTES: usize = crate::fault_log::slot_span(LOG_SLOT).stack as usize;
const TELNET_CODE_BYTES: usize = crate::fault_log::slot_span(TELNET_SLOT).code as usize;
const TELNET_DATA_BYTES: usize = crate::fault_log::slot_span(TELNET_SLOT).data as usize;
const TELNET_HEAP_BYTES: usize = crate::fault_log::slot_span(TELNET_SLOT).heap as usize;
const TELNET_STACK_BYTES: usize = crate::fault_log::slot_span(TELNET_SLOT).stack as usize;
const VNC_CODE_BYTES: usize = crate::fault_log::slot_span(VNC_SLOT).code as usize;
const VNC_DATA_BYTES: usize = crate::fault_log::slot_span(VNC_SLOT).data as usize;
const VNC_HEAP_BYTES: usize = crate::fault_log::slot_span(VNC_SLOT).heap as usize;
const VNC_STACK_BYTES: usize = crate::fault_log::slot_span(VNC_SLOT).stack as usize;
const NTP_CODE_BYTES: usize = crate::fault_log::slot_span(NTP_SLOT).code as usize;
const NTP_DATA_BYTES: usize = crate::fault_log::slot_span(NTP_SLOT).data as usize;
const NTP_STACK_BYTES: usize = crate::fault_log::slot_span(NTP_SLOT).stack as usize;
const WATCHDOG_CODE_BYTES: usize = crate::fault_log::slot_span(WATCHDOG_SLOT).code as usize;
const WATCHDOG_DATA_BYTES: usize = crate::fault_log::slot_span(WATCHDOG_SLOT).data as usize;
const WATCHDOG_STACK_BYTES: usize = crate::fault_log::slot_span(WATCHDOG_SLOT).stack as usize;

const _: () = assert!(
    crate::board::HDMI_CODE_BYTES as u64 == crate::fault_log::slot_span(HDMI_SLOT).code
        && crate::board::HDMI_DATA_BYTES as u64 == crate::fault_log::slot_span(HDMI_SLOT).data
        && crate::board::HDMI_HEAP_BYTES as u64 == crate::fault_log::slot_span(HDMI_SLOT).heap
        && crate::board::HDMI_STACK_BYTES as u64 == crate::fault_log::slot_span(HDMI_SLOT).stack
);

/// `b .` — a task that never makes a syscall. Preemption is the only way out.
const SPIN_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x14];

extern "C" {
    fn enter_user(ctx: *mut TaskContext, kernel_sp: u64) -> u64;
    static __text_start: u8;
}

fn enter(ctx: *mut TaskContext, ksp: u64) -> u64 {
    crate::percpu::set_slice(0);
    #[cfg(lab_halt)]
    redirect_ctx(ctx);
    unsafe { enter_user(ctx, ksp) }
}

fn still_scheduled(action: u64) -> bool {
    action == YIELD || action == PREEMPT
}

pub fn run_boot_tests() {
    if USER_BIN.len() > crate::mmu::USER_CODE_BYTES as usize {
        put("EL0 test: user program does not fit\r\n");
        return;
    }
    map_window();
    publish_code();
    if crate::mmu::pan_enabled() {
        put("EL0 PAN on\r\n");
    } else {
        put("EL0 PAN not implemented\r\n");
    }

    let kernel = addr_of!(__text_start) as u64;
    let past = crate::mmu::USER_CODE_VA + crate::mmu::USER_CODE_BYTES;
    run_scenario(0, 0);
    run_scenario(1, 0);
    run_scenario(2, past);
    run_scenario(3, kernel);
    run_scenario(4, 0);
    run_scenario(5, 0);
    run_scenario(6, 0);
    run_scenario(7, 0);
    crate::mmu::set_user_asid(false);
    crate::mmu::flush_tlb();
    check_futex_links();
    print_summary();
}

/// Plant a waiter whose link is `-1`, then one whose link is `32`, then a
/// head of `32`. Each wake must return without panicking.
fn check_futex_links() {
    let _guard = SCHED.lock();
    unsafe {
        let mut index = MAX_THREADS;
        let mut i = MAX_THREADS;
        while i > 0 {
            i -= 1;
            if THREADS[i].state == ST_EMPTY {
                index = i;
                break;
            }
        }
        if index == MAX_THREADS {
            put("futex index FAIL\r\n");
            return;
        }
        let saved_head = FUTEX_HEAD;
        let saved_x0 = THREADS[index].task.ctx.x[0];
        THREADS[index].state = ST_BLOCKED;
        THREADS[index].slot = 0;
        THREADS[index].futex_addr = 4;
        THREADS[index].futex_next = WAITER_NONE;
        THREADS[index].task.ctx.x[0] = 1;
        FUTEX_HEAD = index as i16;
        let (end_n, end_bad) = wake_waiters(4, 4, 0);
        unqueue(index as i16);
        THREADS[index].state = ST_BLOCKED;
        THREADS[index].futex_addr = 4;
        THREADS[index].futex_next = 32;
        THREADS[index].task.ctx.x[0] = 1;
        FUTEX_HEAD = index as i16;
        let (bad_n, bad_flag) = wake_waiters(4, 4, 0);
        unqueue(index as i16);
        FUTEX_HEAD = 32;
        let (head_n, head_bad) = wake_waiters(4, 4, 0);
        unqueue(index as i16);
        THREADS[index].state = ST_EMPTY;
        THREADS[index].slot = 0;
        THREADS[index].futex_addr = 0;
        THREADS[index].futex_next = WAITER_NONE;
        THREADS[index].task.ctx.x[0] = saved_x0;
        FUTEX_HEAD = saved_head;
        if end_n == 1 && !end_bad && bad_n == 1 && bad_flag && head_n == 0 && head_bad {
            put("futex index ok\r\n");
        } else {
            put("futex index FAIL\r\n");
        }
    }
}

unsafe fn unqueue(index: i16) {
    while RUN_LEN > 0 {
        let prev = if RUN_TAIL == 0 {
            MAX_THREADS - 1
        } else {
            RUN_TAIL - 1
        };
        if RUN_Q[prev] != index {
            break;
        }
        RUN_TAIL = prev;
        RUN_LEN -= 1;
    }
}

fn publish_code() {
    unsafe {
        let dst = addr_of_mut!(USER_MEM.code) as *mut u8;
        core::ptr::copy_nonoverlapping(USER_BIN.as_ptr(), dst, USER_BIN.len());
        let user = crate::mmu::USER_CODE_VA;
        let mut off = 0usize;
        while off < USER_BIN.len() {
            let kva = dst as usize + off;
            let uva = user as usize + off;
            core::arch::asm!(
                "dc cvau, {kva}",
                "ic ivau, {kva}",
                "ic ivau, {uva}",
                kva = in(reg) kva,
                uva = in(reg) uva,
                options(nostack),
            );
            off += 64;
        }
        core::arch::asm!("dsb sy", "isb", options(nostack));
    }
}

fn run_scenario(scenario: u64, arg1: u64) {
    unsafe {
        SCENARIO = scenario;
        let ctx = addr_of_mut!(TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (&mut *ctx).x[0] = scenario;
        (&mut *ctx).x[1] = arg1;
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + crate::mmu::USER_STACK_BYTES;
        let ksp = addr_of!(TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(0);
        crate::percpu::set_thread_index(0);
        crate::mmu::set_user_asid(true);
        loop {
            let action = enter(ctx, ksp);
            if action == YIELD {
                YIELD_OK = true;
                put("EL0 yield: back in kernel\r\n");
                continue;
            }
            if action == PREEMPT {
                continue;
            }
            if action == BLOCK {
                wait_if_blocked(0, 1);
                continue;
            }
            break;
        }
    }
}

fn put(s: &str) {
    crate::console::write_str(s);
}

pub fn print_summary() {
    put("EL0 test: log ");
    put(if unsafe { LOG_OK } { "ok" } else { "FAIL" });
    put(", yield ");
    put(if unsafe { YIELD_OK } { "ok" } else { "FAIL" });
    put(", irq ");
    // Ticks must move, and a timer IRQ must have preempted scenario 0.
    // Re-entering the same task is what lets it observe the new count.
    let irq = unsafe { TICKS_SEEN && PREEMPT_OK } && EL0_IRQS.load(Ordering::Relaxed) > 0;
    put(if irq { "ok" } else { "FAIL" });
    put(", exit ");
    put(if unsafe { EXIT_OK } { "0" } else { "FAIL" });
    put(", bad-syscall ");
    put(if unsafe { BAD_SYSCALL } { "-1" } else { "FAIL" });
    put(", bad-pointer ");
    put(if unsafe { BAD_POINTER } {
        "rejected"
    } else {
        "FAIL"
    });
    put(", kernel-read ");
    put(if unsafe { KERN_KILLED } {
        "killed"
    } else {
        "FAIL"
    });
    put(", priv ");
    put(if unsafe { PRIV_KILLED } {
        "killed"
    } else {
        "FAIL"
    });
    put(", exec-data ");
    put(if unsafe { EXEC_KILLED } {
        "killed"
    } else {
        "FAIL"
    });
    put(", stack-overflow ");
    put(if unsafe { STACK_KILLED } {
        "killed"
    } else {
        "FAIL"
    });
    put("\r\n");
}

#[no_mangle]
pub extern "C" fn el0_no_task() -> ! {
    put("EL0 exception with no task\r\n");
    log_el0_fault("none");
    loop {
        unsafe {
            core::arch::asm!("wfe", options(nomem, nostack, preserves_flags));
        }
    }
}

#[no_mangle]
pub extern "C" fn el0_dispatch(kind: u64) -> u64 {
    if kind == 1 {
        EL0_IRQS.fetch_add(1, Ordering::Relaxed);
        let class = crate::interrupts::irq_handler();
        if stop_user() {
            return FAULT;
        }
        #[cfg(lab_halt)]
        if redirect_current() {
            return RESUME;
        }
        // Only the timer advances the slice. A NIC IRQ must not look like
        // the boot test's timer preemption, and it must not burn the quantum.
        if class == crate::interrupts::CLASS_TIMER && crate::percpu::bump_slice(QUANTUM_TICKS) {
            unsafe {
                if SCENARIO == 0 {
                    PREEMPT_OK = true;
                }
            }
            return PREEMPT;
        }
        // Network work outranks the user thread on the owner core.
        if class == crate::interrupts::CLASS_NET && crate::net::service::polling_here() {
            return PREEMPT;
        }
        return RESUME;
    }
    if stop_user() {
        return FAULT;
    }
    #[cfg(lab_halt)]
    if redirect_current() {
        return RESUME;
    }
    let esr = reg("esr_el1");
    let ec = (esr >> 26) & 0x3f;
    if ec == 0x15 {
        let action = after_syscall(syscall());
        if stop_user() {
            return FAULT;
        }
        return action;
    }
    kill(ec);
    FAULT
}

/// A syscall that finished while a NIC kick was pending returns to the
/// owner loop with the result already stored in the user context. The
/// syscall itself is not aborted.
fn after_syscall(action: u64) -> u64 {
    if action == RESUME
        && crate::net::service::polling_here()
        && crate::net::service::kick_pending()
    {
        return PREEMPT;
    }
    action
}

fn syscall() -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    let num = ctx.x[8];
    let a0 = ctx.x[0];
    let a1 = ctx.x[1];
    match num {
        0 => {
            ctx.x[0] = sys_log(a0, a1);
            RESUME
        }
        1 => {
            ctx.x[0] = 0;
            YIELD
        }
        2 => {
            ctx.x[0] = crate::timer::irq_ticks();
            RESUME
        }
        3 => {
            if crate::percpu::thread_index() != 0 {
                return thread_exit(a0 as i64);
            }
            unsafe {
                EXIT_CODE = a0;
                if SCENARIO == 0 && a0 == 0 {
                    EXIT_OK = true;
                }
            }
            EXIT
        }
        THREAD_CREATE => thread_create(a0, a1, ctx.x[2]),
        THREAD_EXIT => thread_exit(a0 as i64),
        THREAD_JOIN => thread_join(a0),
        THREAD_TRY_JOIN => thread_try_join(a0),
        DEBUG_STATUS => {
            ctx.x[0] = crate::supervisor::status(a0, a1) as u64;
            RESUME
        }
        #[cfg(lab_halt)]
        DEBUG_CRASH => {
            let rc = if blocklist::gate::permit(
                crate::percpu::slot(),
                blocklist::gate::Op::DebugCrash,
            ) {
                crate::supervisor::arm(a0 as usize, a1 != 0)
            } else {
                blocklist::gate::refusal(blocklist::gate::Op::DebugCrash)
            };
            ctx.x[0] = rc as u64;
            RESUME
        }
        FUTEX_WAIT => futex_wait(a0, a1),
        FUTEX_WAKE => futex_wake(a0, a1),
        LOG_PUBLISH => {
            ctx.x[0] = log_publish(a0, a1);
            RESUME
        }
        LOG_FOLLOW => return log_follow(),
        LOG_WAKE => {
            wake_log_readers();
            ctx.x[0] = 0;
            RESUME
        }
        LOG_RELOAD | CONFIG_READ | CONFIG_WRITE | LOG_FILL | CONFIG_SET_CACHE
        | CONFIG_CACHE_REAP | TIMER_TICKS | TIMER_FREQ | SET_CACHE_STATS | CACHE_PLANT
        | DISPLAY_IO | DISPLAY_SET | SET_DNS_TOP | SET_UPSTREAM_HEALTH | UPSTREAM_HEALTH
        | CONFIG_PROBE_SECS | NET_READY | NET_COUNTERS | SET_DNS_LOAD | NET_EXTRA | FW
        | SD_STATUS | HDMI_CONSOLE | VCLOG_READ | CRASH | BOOT | BOARD | 74 | 75 | 76 | 77 | 78
        | 80 | 81 | 82 | 83 | 84 | 85 | 86 | 88 => {
            let args = [ctx.x[0], ctx.x[1], ctx.x[2], ctx.x[3], ctx.x[4], ctx.x[5]];
            ctx.x[0] = crate::user_fd::call(num, args);
            RESUME
        }
        87 => {
            let args = [ctx.x[0], ctx.x[1], ctx.x[2], ctx.x[3], ctx.x[4], ctx.x[5]];
            ctx.x[0] = crate::user_fd::call(num, args);
            if let Some(id) = crate::net::service::take_posted() {
                return match crate::net::service::wait(id) {
                    crate::net::service::Wait::Ready(result) => {
                        ctx.x[0] = result;
                        RESUME
                    }
                    crate::net::service::Wait::Sleep => BLOCK,
                };
            }
            RESUME
        }
        79 => {
            let args = [ctx.x[0], ctx.x[1], ctx.x[2], ctx.x[3], ctx.x[4], ctx.x[5]];
            ctx.x[0] = crate::user_fd::call(num, args);
            if let Some(id) = crate::net::service::take_posted() {
                return match crate::net::service::wait(id) {
                    crate::net::service::Wait::Ready(result) => {
                        ctx.x[0] = result;
                        RESUME
                    }
                    crate::net::service::Wait::Sleep => BLOCK,
                };
            }
            RESUME
        }
        POWER => {
            ctx.x[0] = crate::power::request(a0 as u8) as u64;
            RESUME
        }
        VNC_CTRL => {
            ctx.x[0] = vnc_ctrl(a0) as u64;
            RESUME
        }
        4..=33 => {
            let args = [ctx.x[0], ctx.x[1], ctx.x[2], ctx.x[3], ctx.x[4], ctx.x[5]];
            ctx.x[0] = crate::user_fd::call(num, args);
            if let Some(id) = crate::net::service::take_posted() {
                return match crate::net::service::wait(id) {
                    crate::net::service::Wait::Ready(result) => {
                        ctx.x[0] = result;
                        RESUME
                    }
                    crate::net::service::Wait::Sleep => BLOCK,
                };
            }
            RESUME
        }
        _ => {
            unsafe { BAD_SYSCALL = true };
            put("EL0 syscall: unknown ");
            dec(num);
            put(" -> -1\r\n");
            ctx.x[0] = (-1i64) as u64;
            RESUME
        }
    }
}

fn sys_log(ptr: u64, len: u64) -> u64 {
    let mut buf = [0u8; 128];
    if len > buf.len() as u64 || !crate::mmu::user_slice_ok(ptr, len) {
        unsafe { BAD_POINTER = true };
        put("EL0 log: rejected pointer\r\n");
        return (-2i64) as u64;
    }
    crate::mmu::set_pan(false);
    let mut i = 0u64;
    while i < len {
        buf[i as usize] = unsafe { core::ptr::read_volatile((ptr + i) as *const u8) };
        i += 1;
    }
    crate::mmu::set_pan(true);
    let raw = &buf[..len as usize];
    // Callers often end the text with `\n` or `\r\n`. This handler writes
    // the line ending, so one of those at the end would print a blank line.
    // A newline earlier in the text is left alone.
    let shown = crate::log_text::trim_log_ending(raw);
    let text = core::str::from_utf8(shown).unwrap_or("?");
    // One critical section. Three separate writes let the NIC owner print
    // into the middle of `user: tail pointer -2`.
    crate::console::write_parts(&["user: ", text, "\r\n"]);
    let text = core::str::from_utf8(raw).unwrap_or("");
    unsafe {
        if SCENARIO == 0 && text == "hello from el0" {
            LOG_OK = true;
        }
        if SCENARIO == 0 && text == "ticks advanced" {
            TICKS_SEEN = true;
        }
    }
    0
}

fn log_el0_fault(name: &str) {
    let esr = reg("esr_el1");
    let ec = (esr >> 26) & 0x3f;
    let iss = esr & 0x1ff_ffff;
    let elr = reg("elr_el1");
    let far = reg("far_el1");
    let thread = crate::percpu::thread_index() as u32;
    let overflow = crate::fault_log::is_user_stack_guard(crate::percpu::slot(), far);
    let mut raw = [0u8; 80];
    let n = if overflow {
        crate::fault_log::write_stack_overflow(&mut raw, name, thread, ec, elr, far)
    } else {
        crate::fault_log::write_elfault(&mut raw, name, thread, ec, iss, elr, far)
    };
    // The formatter writes ASCII only.
    let line = unsafe { core::str::from_utf8_unchecked(&raw[..n]) };
    crate::logger::note_fault(line);
    if crate::percpu::slot() == BLOCK_SLOT && unsafe { SCENARIO } == 0xff {
        crate::crash::queue_user(line.as_bytes(), esr, elr, far);
    }
    // The boot self-test plants faults on purpose. A real task that keeps
    // faulting, including a guard-page stack overflow, freezes the line
    // and stops. It does not reboot.
    let mut pin = [0u8; 80];
    let pin_n = if overflow {
        crate::fault_log::write_stack_overflow_rows(&mut pin, name, thread, ec, elr, far)
    } else {
        0
    };
    #[cfg(feature = "board-pi4")]
    if crate::percpu::slot() != BLOCK_SLOT
        && unsafe { SCENARIO } == 0xff
        && EL0_FAULTS.fetch_add(1, Ordering::Relaxed) >= 3
    {
        crate::crash::note(crate::crash_rec::KIND_FAULT, line.as_bytes());
        if overflow {
            let text = unsafe { core::str::from_utf8_unchecked(&pin[..pin_n]) };
            crate::act::halt_with(text);
        } else {
            crate::act::halt_with(line);
        }
    }
    #[cfg(not(feature = "board-pi4"))]
    {
        let _ = pin_n;
    }
}

fn kill(ec: u64) {
    let far = reg("far_el1");
    let elr = reg("elr_el1");
    put("EL0 killed: scenario ");
    dec(unsafe { SCENARIO });
    put(" ec=");
    hex(ec);
    put(" elr=");
    hex(elr);
    put(" far=");
    hex(far);
    put("\r\n");
    unsafe {
        match SCENARIO {
            3 => KERN_KILLED = true,
            4 => PRIV_KILLED = true,
            5 => EXEC_KILLED = true,
            7 => {
                if crate::fault_log::is_user_stack_guard(crate::percpu::slot(), far) {
                    STACK_KILLED = true;
                }
            }
            _ => {}
        }
    }
    let slot = crate::percpu::slot();
    log_el0_fault(if unsafe { SCENARIO } == 0xff {
        crate::fault_log::task_name(slot)
    } else {
        "boot"
    });
    crate::supervisor::note(slot, ec, elr, far);
    let index = crate::percpu::thread_index();
    if index != 0 {
        clear_log_wait(slot, Some(index as u8));
        crate::supervisor::worker_fault(slot, ec, elr, far);
    }
}

fn reg(name: &str) -> u64 {
    let value: u64;
    unsafe {
        match name {
            "esr_el1" => core::arch::asm!("mrs {value}, esr_el1", value = out(reg) value),
            "far_el1" => core::arch::asm!("mrs {value}, far_el1", value = out(reg) value),
            "elr_el1" => core::arch::asm!("mrs {value}, elr_el1", value = out(reg) value),
            _ => value = 0,
        }
    }
    value
}

fn dec(mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if n == 0 {
        put("0");
        return;
    }
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    put(unsafe { core::str::from_utf8_unchecked(&buf[i..]) });
}

fn hex(mut n: u64) {
    put("0x");
    let mut buf = [0u8; 16];
    let mut i = 16;
    while i > 0 {
        i -= 1;
        let nib = (n & 0xf) as u8;
        buf[i] = if nib < 10 {
            b'0' + nib
        } else {
            b'a' + nib - 10
        };
        n >>= 4;
    }
    put(unsafe { core::str::from_utf8_unchecked(&buf) });
}

static mut USER_MEM: UserMem = UserMem {
    code: [0; crate::fault_log::USER_CODE_BYTES as usize],
    data: [0; crate::fault_log::USER_DATA_BYTES as usize],
    heap: [0; crate::fault_log::USER_HEAP_BYTES as usize],
    stack: [0; crate::fault_log::USER_STACK_BYTES as usize],
};

#[repr(C, align(4096))]
struct SpinMem {
    code: [u8; crate::fault_log::slot_span(SPIN_SLOT).code as usize],
    stack: [u8; crate::fault_log::slot_span(SPIN_SLOT).stack as usize],
}

#[repr(C, align(4096))]
struct LogMem {
    code: [u8; LOG_CODE_BYTES],
    data: [u8; LOG_DATA_BYTES],
    stack: [u8; LOG_STACK_BYTES],
}

static mut LOG_MEM: LogMem = LogMem {
    code: [0; LOG_CODE_BYTES],
    data: [0; LOG_DATA_BYTES],
    stack: [0; LOG_STACK_BYTES],
};

#[repr(C, align(4096))]
struct TelnetMem {
    code: [u8; TELNET_CODE_BYTES],
    data: [u8; TELNET_DATA_BYTES],
    heap: [u8; TELNET_HEAP_BYTES],
    stack: [u8; TELNET_STACK_BYTES],
}

static mut TELNET_MEM: TelnetMem = TelnetMem {
    code: [0; TELNET_CODE_BYTES],
    data: [0; TELNET_DATA_BYTES],
    heap: [0; TELNET_HEAP_BYTES],
    stack: [0; TELNET_STACK_BYTES],
};

#[repr(C, align(4096))]
struct VncMem {
    code: [u8; VNC_CODE_BYTES],
    data: [u8; VNC_DATA_BYTES],
    heap: [u8; VNC_HEAP_BYTES],
    stack: [u8; VNC_STACK_BYTES],
}

static mut VNC_MEM: VncMem = VncMem {
    code: [0; VNC_CODE_BYTES],
    data: [0; VNC_DATA_BYTES],
    heap: [0; VNC_HEAP_BYTES],
    stack: [0; VNC_STACK_BYTES],
};

static mut VNC_TASK: Task = blank_task();

static mut HDMI_TASK: Task = blank_task();

static mut BLOCK_TASK: Task = blank_task();

static mut TELNET_TASK: Task = blank_task();

static mut NTP_TASK: Task = blank_task();

#[repr(C, align(4096))]
struct NtpMem {
    code: [u8; NTP_CODE_BYTES],
    data: [u8; NTP_DATA_BYTES],
    stack: [u8; NTP_STACK_BYTES],
}

static mut NTP_MEM: NtpMem = NtpMem {
    code: [0; NTP_CODE_BYTES],
    data: [0; NTP_DATA_BYTES],
    stack: [0; NTP_STACK_BYTES],
};

static mut WATCHDOG_TASK: Task = blank_task();

#[repr(C, align(4096))]
struct WatchdogMem {
    code: [u8; WATCHDOG_CODE_BYTES],
    data: [u8; WATCHDOG_DATA_BYTES],
    stack: [u8; WATCHDOG_STACK_BYTES],
}

static mut WATCHDOG_MEM: WatchdogMem = WatchdogMem {
    code: [0; WATCHDOG_CODE_BYTES],
    data: [0; WATCHDOG_DATA_BYTES],
    stack: [0; WATCHDOG_STACK_BYTES],
};

static mut SPIN_MEM: SpinMem = SpinMem {
    code: [0; crate::fault_log::slot_span(SPIN_SLOT).code as usize],
    stack: [0; crate::fault_log::slot_span(SPIN_SLOT).stack as usize],
};

static mut BLOCK_MEM: UserMem = UserMem {
    code: [0; crate::fault_log::USER_CODE_BYTES as usize],
    data: [0; crate::fault_log::USER_DATA_BYTES as usize],
    heap: [0; crate::fault_log::USER_HEAP_BYTES as usize],
    stack: [0; crate::fault_log::USER_STACK_BYTES as usize],
};

static mut HTTP_MEM: UserMem = UserMem {
    code: [0; crate::fault_log::USER_CODE_BYTES as usize],
    data: [0; crate::fault_log::USER_DATA_BYTES as usize],
    heap: [0; crate::fault_log::USER_HEAP_BYTES as usize],
    stack: [0; crate::fault_log::USER_STACK_BYTES as usize],
};

fn map_window() {
    unsafe {
        let code_pa = addr_of!(USER_MEM.code) as u64;
        let data_pa = addr_of!(USER_MEM.data) as u64;
        let heap_pa = addr_of!(USER_MEM.heap) as u64;
        let stack_pa = addr_of!(USER_MEM.stack) as u64;
        crate::mmu::map_user_window(0, code_pa, data_pa, heap_pa, stack_pa);
    }
}

pub fn start_dns() -> Result<(), ()> {
    if !image_fits(DNS_BIN.len(), DNS_DATA_OFF, DNS_DATA_LEN) {
        put("EL0 dns: program does not fit\r\n");
        return Err(());
    }
    map_window();
    load_image(
        addr_of_mut!(USER_MEM),
        DNS_BIN,
        DNS_DATA_OFF,
        DNS_DATA_LEN,
        DNS_DATA_PLACE,
    );
    unsafe {
        SCENARIO = 0xff;
        let ctx = addr_of_mut!(TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + crate::mmu::USER_STACK_BYTES;
        crate::user_fd::set_task(DNS_SLOT);
        let ksp = addr_of!(TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(DNS_SLOT);
        crate::percpu::set_thread_index(0);
        DNS_LIVE = true;
        run_until_yield(DNS_SLOT, ctx, ksp)
    }
}

pub fn poll_dns() {
    resume(DNS_SLOT, addr_of_mut!(TASK));
}

pub fn start_http() -> Result<(), ()> {
    if !image_fits(HTTP_BIN.len(), HTTP_DATA_OFF, HTTP_DATA_LEN) {
        put("EL0 http: program does not fit\r\n");
        return Err(());
    }
    map_http_window();
    load_image(
        addr_of_mut!(HTTP_MEM),
        HTTP_BIN,
        HTTP_DATA_OFF,
        HTTP_DATA_LEN,
        HTTP_DATA_PLACE,
    );
    unsafe {
        SCENARIO = 0xff;
        let ctx = addr_of_mut!(HTTP_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + crate::mmu::USER_STACK_BYTES;
        crate::user_fd::set_task(HTTP_SLOT);
        let ksp = addr_of!(HTTP_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(HTTP_SLOT);
        crate::percpu::set_thread_index(0);
        HTTP_LIVE = true;
        run_until_yield(HTTP_SLOT, ctx, ksp)
    }
}

pub fn poll_http() {
    resume(HTTP_SLOT, addr_of_mut!(HTTP_TASK));
}

pub fn start_block() -> Result<(), ()> {
    if !image_fits(BLOCK_BIN.len(), BLOCK_DATA_OFF, BLOCK_DATA_LEN) {
        put("EL0 block: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        let code_pa = addr_of!(BLOCK_MEM.code) as u64;
        let data_pa = addr_of!(BLOCK_MEM.data) as u64;
        let heap_pa = addr_of!(BLOCK_MEM.heap) as u64;
        let stack_pa = addr_of!(BLOCK_MEM.stack) as u64;
        crate::mmu::map_user_window(BLOCK_SLOT, code_pa, data_pa, heap_pa, stack_pa);
    }
    load_image(
        addr_of_mut!(BLOCK_MEM),
        BLOCK_BIN,
        BLOCK_DATA_OFF,
        BLOCK_DATA_LEN,
        BLOCK_DATA_PLACE,
    );
    unsafe {
        SCENARIO = 0xff;
        let ctx = addr_of_mut!(BLOCK_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + crate::mmu::USER_STACK_BYTES;
        crate::user_fd::set_task(BLOCK_SLOT);
        let ksp = addr_of!(BLOCK_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(BLOCK_SLOT);
        crate::percpu::set_thread_index(0);
        BLOCK_LIVE = true;
        run_until_yield(BLOCK_SLOT, ctx, ksp)
    }
}

pub fn poll_block() {
    resume(BLOCK_SLOT, addr_of_mut!(BLOCK_TASK));
}

pub fn log_live() -> bool {
    slot_live(LOG_SLOT)
}

pub fn start_log() -> Result<(), ()> {
    if LOG_BIN.len() > LOG_CODE_BYTES {
        put("EL0 log: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        let code = addr_of_mut!(LOG_MEM.code) as *mut u8;
        core::ptr::write_bytes(code, 0, LOG_CODE_BYTES);
        core::ptr::write_bytes(addr_of_mut!(LOG_MEM.data).cast::<u8>(), 0, LOG_DATA_BYTES);
        core::ptr::write_bytes(addr_of_mut!(LOG_MEM.stack).cast::<u8>(), 0, LOG_STACK_BYTES);
        core::ptr::copy_nonoverlapping(LOG_BIN.as_ptr(), code, LOG_BIN.len());
        if LOG_DATA_LEN > 0
            && LOG_DATA_OFF + LOG_DATA_LEN <= LOG_BIN.len()
            && LOG_DATA_PLACE + LOG_DATA_LEN <= LOG_DATA_BYTES
        {
            core::ptr::copy_nonoverlapping(
                LOG_BIN.as_ptr().add(LOG_DATA_OFF),
                addr_of_mut!(LOG_MEM.data).cast(),
                LOG_DATA_LEN,
            );
        }
        crate::mmu::map_user_sized(
            LOG_SLOT,
            addr_of!(LOG_MEM.code) as u64,
            LOG_CODE_BYTES as u64,
            addr_of!(LOG_MEM.data) as u64,
            LOG_DATA_BYTES as u64,
            addr_of!(LOG_MEM.stack) as u64,
            LOG_STACK_BYTES as u64,
            0,
            0,
        );
        maintain_code(code, LOG_CODE_BYTES);
        let ctx = addr_of_mut!(LOG_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + LOG_STACK_BYTES as u64;
        crate::user_fd::set_task(LOG_SLOT);
        let ksp = addr_of!(LOG_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(LOG_SLOT);
        crate::percpu::set_thread_index(0);
        // Display init ran before this task existed. Post those lines
        // first so they are the oldest records in the telnet ring.
        crate::logger::flush_preface();
        LOG_LIVE = true;
        run_until_yield(LOG_SLOT, ctx, ksp)
    }
}

pub fn poll_log() {
    if !slot_live(LOG_SLOT) {
        return;
    }
    if main_blocked(LOG_SLOT) {
        return;
    }
    crate::user_fd::set_task(LOG_SLOT);
    crate::mmu::use_user_slot(LOG_SLOT, crate::supervisor::asid(LOG_SLOT));
    unsafe {
        crate::percpu::set_slot(LOG_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(LOG_TASK.ctx);
        let ksp = addr_of!(LOG_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        crate::supervisor::died(LOG_SLOT);
    }
}

pub fn start_telnet() -> Result<(), ()> {
    if TELNET_BIN.len() > TELNET_CODE_BYTES {
        put("EL0 telnet: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        let code = addr_of_mut!(TELNET_MEM.code) as *mut u8;
        core::ptr::write_bytes(code, 0, TELNET_CODE_BYTES);
        core::ptr::write_bytes(
            addr_of_mut!(TELNET_MEM.data).cast::<u8>(),
            0,
            TELNET_DATA_BYTES,
        );
        core::ptr::write_bytes(
            addr_of_mut!(TELNET_MEM.heap) as *mut u8,
            0,
            TELNET_HEAP_BYTES,
        );
        core::ptr::write_bytes(
            addr_of_mut!(TELNET_MEM.stack).cast::<u8>(),
            0,
            TELNET_STACK_BYTES,
        );
        core::ptr::copy_nonoverlapping(TELNET_BIN.as_ptr(), code, TELNET_BIN.len());
        if TELNET_DATA_LEN > 0
            && TELNET_DATA_OFF + TELNET_DATA_LEN <= TELNET_BIN.len()
            && TELNET_DATA_PLACE + TELNET_DATA_LEN <= TELNET_DATA_BYTES
        {
            core::ptr::copy_nonoverlapping(
                TELNET_BIN.as_ptr().add(TELNET_DATA_OFF),
                addr_of_mut!(TELNET_MEM.data).cast(),
                TELNET_DATA_LEN,
            );
        }
        crate::mmu::map_user_sized(
            TELNET_SLOT,
            addr_of!(TELNET_MEM.code) as u64,
            TELNET_CODE_BYTES as u64,
            addr_of!(TELNET_MEM.data) as u64,
            TELNET_DATA_BYTES as u64,
            addr_of!(TELNET_MEM.stack) as u64,
            TELNET_STACK_BYTES as u64,
            addr_of!(TELNET_MEM.heap) as u64,
            TELNET_HEAP_BYTES as u64,
        );
        maintain_code(code, TELNET_CODE_BYTES);
        let ctx = addr_of_mut!(TELNET_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + TELNET_STACK_BYTES as u64;
        crate::user_fd::set_task(TELNET_SLOT);
        let ksp = addr_of!(TELNET_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(TELNET_SLOT);
        crate::percpu::set_thread_index(0);
        TELNET_LIVE = true;
        run_until_yield(TELNET_SLOT, ctx, ksp)
    }
}

pub fn poll_telnet() {
    if !slot_live(TELNET_SLOT) {
        return;
    }
    if main_blocked(TELNET_SLOT) {
        return;
    }
    crate::user_fd::set_task(TELNET_SLOT);
    crate::mmu::use_user_slot(TELNET_SLOT, crate::supervisor::asid(TELNET_SLOT));
    unsafe {
        crate::percpu::set_slot(TELNET_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(TELNET_TASK.ctx);
        let ksp = addr_of!(TELNET_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        crate::supervisor::died(TELNET_SLOT);
    }
}

pub fn start_ntp() -> Result<(), ()> {
    if NTP_BIN.len() > NTP_CODE_BYTES {
        put("EL0 ntp: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        let code = addr_of_mut!(NTP_MEM.code) as *mut u8;
        core::ptr::write_bytes(code, 0, NTP_CODE_BYTES);
        core::ptr::write_bytes(addr_of_mut!(NTP_MEM.data).cast::<u8>(), 0, NTP_DATA_BYTES);
        core::ptr::write_bytes(addr_of_mut!(NTP_MEM.stack).cast::<u8>(), 0, NTP_STACK_BYTES);
        core::ptr::copy_nonoverlapping(NTP_BIN.as_ptr(), code, NTP_BIN.len());
        if NTP_DATA_LEN > 0
            && NTP_DATA_OFF + NTP_DATA_LEN <= NTP_BIN.len()
            && NTP_DATA_PLACE + NTP_DATA_LEN <= NTP_DATA_BYTES
        {
            core::ptr::copy_nonoverlapping(
                NTP_BIN.as_ptr().add(NTP_DATA_OFF),
                addr_of_mut!(NTP_MEM.data).cast(),
                NTP_DATA_LEN,
            );
        }
        crate::mmu::map_user_sized(
            NTP_SLOT,
            addr_of!(NTP_MEM.code) as u64,
            NTP_CODE_BYTES as u64,
            addr_of!(NTP_MEM.data) as u64,
            NTP_DATA_BYTES as u64,
            addr_of!(NTP_MEM.stack) as u64,
            NTP_STACK_BYTES as u64,
            0,
            0,
        );
        maintain_code(code, NTP_CODE_BYTES);
        let ctx = addr_of_mut!(NTP_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + NTP_STACK_BYTES as u64;
        crate::user_fd::set_task(NTP_SLOT);
        let ksp = addr_of!(NTP_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(NTP_SLOT);
        crate::percpu::set_thread_index(0);
        NTP_LIVE = true;
        run_until_yield(NTP_SLOT, ctx, ksp)
    }
}

static NTP_PARKED: AtomicBool = AtomicBool::new(false);
static NTP_NEXT: AtomicU64 = AtomicU64::new(0);

/// The NTP task yields after asking to run again at `ms`. `poll_ntp` stays
/// out of EL0 until then, so an idle clock does not post a socket job on
/// every trip through the poll loop.
pub fn note_ntp_wake(ms: u64) {
    NTP_NEXT.store(ms, Ordering::Release);
}

fn clear_ntp_park() {
    NTP_PARKED.store(false, Ordering::Release);
    NTP_NEXT.store(0, Ordering::Release);
}

pub fn poll_ntp() {
    if !slot_live(NTP_SLOT) {
        return;
    }
    if main_blocked(NTP_SLOT) {
        return;
    }
    if NTP_PARKED.load(Ordering::Acquire)
        && crate::timer::millis() < NTP_NEXT.load(Ordering::Acquire)
    {
        return;
    }
    NTP_PARKED.store(false, Ordering::Release);
    crate::user_fd::set_task(NTP_SLOT);
    crate::mmu::use_user_slot(NTP_SLOT, crate::supervisor::asid(NTP_SLOT));
    unsafe {
        crate::percpu::set_slot(NTP_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(NTP_TASK.ctx);
        let ksp = addr_of!(NTP_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == YIELD {
            NTP_PARKED.store(true, Ordering::Release);
            return;
        }
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        clear_ntp_park();
        crate::supervisor::died(NTP_SLOT);
    }
}

pub fn start_watchdog() -> Result<(), ()> {
    if WATCHDOG_BIN.len() > WATCHDOG_CODE_BYTES {
        put("EL0 watchdog: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        let code = addr_of_mut!(WATCHDOG_MEM.code) as *mut u8;
        core::ptr::write_bytes(code, 0, WATCHDOG_CODE_BYTES);
        core::ptr::write_bytes(
            addr_of_mut!(WATCHDOG_MEM.data).cast::<u8>(),
            0,
            WATCHDOG_DATA_BYTES,
        );
        core::ptr::write_bytes(
            addr_of_mut!(WATCHDOG_MEM.stack).cast::<u8>(),
            0,
            WATCHDOG_STACK_BYTES,
        );
        core::ptr::copy_nonoverlapping(WATCHDOG_BIN.as_ptr(), code, WATCHDOG_BIN.len());
        if WATCHDOG_DATA_LEN > 0
            && WATCHDOG_DATA_OFF + WATCHDOG_DATA_LEN <= WATCHDOG_BIN.len()
            && WATCHDOG_DATA_PLACE + WATCHDOG_DATA_LEN <= WATCHDOG_DATA_BYTES
        {
            core::ptr::copy_nonoverlapping(
                WATCHDOG_BIN.as_ptr().add(WATCHDOG_DATA_OFF),
                addr_of_mut!(WATCHDOG_MEM.data).cast(),
                WATCHDOG_DATA_LEN,
            );
        }
        crate::mmu::map_user_sized(
            WATCHDOG_SLOT,
            addr_of!(WATCHDOG_MEM.code) as u64,
            WATCHDOG_CODE_BYTES as u64,
            addr_of!(WATCHDOG_MEM.data) as u64,
            WATCHDOG_DATA_BYTES as u64,
            addr_of!(WATCHDOG_MEM.stack) as u64,
            WATCHDOG_STACK_BYTES as u64,
            0,
            0,
        );
        maintain_code(code, WATCHDOG_CODE_BYTES);
        let ctx = addr_of_mut!(WATCHDOG_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + WATCHDOG_STACK_BYTES as u64;
        crate::user_fd::set_task(WATCHDOG_SLOT);
        let ksp = addr_of!(WATCHDOG_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(WATCHDOG_SLOT);
        crate::percpu::set_thread_index(0);
        WATCHDOG_LIVE = true;
        run_until_yield(WATCHDOG_SLOT, ctx, ksp)
    }
}

static WATCHDOG_PARKED: AtomicBool = AtomicBool::new(false);
static WATCHDOG_NEXT: AtomicU64 = AtomicU64::new(0);

/// The watchdog task yields after asking to run again at `ms`.
pub fn note_watchdog_wake(ms: u64) {
    WATCHDOG_NEXT.store(ms, Ordering::Release);
}

fn clear_watchdog_park() {
    WATCHDOG_PARKED.store(false, Ordering::Release);
    WATCHDOG_NEXT.store(0, Ordering::Release);
}

pub fn poll_watchdog() {
    if !slot_live(WATCHDOG_SLOT) {
        return;
    }
    if main_blocked(WATCHDOG_SLOT) {
        return;
    }
    if WATCHDOG_PARKED.load(Ordering::Acquire)
        && crate::timer::millis() < WATCHDOG_NEXT.load(Ordering::Acquire)
    {
        return;
    }
    WATCHDOG_PARKED.store(false, Ordering::Release);
    crate::user_fd::set_task(WATCHDOG_SLOT);
    crate::mmu::use_user_slot(WATCHDOG_SLOT, crate::supervisor::asid(WATCHDOG_SLOT));
    unsafe {
        crate::percpu::set_slot(WATCHDOG_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(WATCHDOG_TASK.ctx);
        let ksp = addr_of!(WATCHDOG_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == YIELD {
            WATCHDOG_PARKED.store(true, Ordering::Release);
            return;
        }
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        clear_watchdog_park();
        crate::supervisor::died(WATCHDOG_SLOT);
    }
}

pub fn start_vnc() -> Result<(), ()> {
    if VNC_BIN.len() > VNC_CODE_BYTES {
        put("EL0 vnc: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        let code = addr_of_mut!(VNC_MEM.code) as *mut u8;
        core::ptr::write_bytes(code, 0, VNC_CODE_BYTES);
        core::ptr::write_bytes(addr_of_mut!(VNC_MEM.data).cast::<u8>(), 0, VNC_DATA_BYTES);
        core::ptr::write_bytes(addr_of_mut!(VNC_MEM.heap) as *mut u8, 0, VNC_HEAP_BYTES);
        core::ptr::write_bytes(addr_of_mut!(VNC_MEM.stack).cast::<u8>(), 0, VNC_STACK_BYTES);
        core::ptr::copy_nonoverlapping(VNC_BIN.as_ptr(), code, VNC_BIN.len());
        if VNC_DATA_LEN > 0
            && VNC_DATA_OFF + VNC_DATA_LEN <= VNC_BIN.len()
            && VNC_DATA_PLACE + VNC_DATA_LEN <= VNC_DATA_BYTES
        {
            core::ptr::copy_nonoverlapping(
                VNC_BIN.as_ptr().add(VNC_DATA_OFF),
                addr_of_mut!(VNC_MEM.data).cast(),
                VNC_DATA_LEN,
            );
        }
        crate::mmu::map_user_sized(
            VNC_SLOT,
            addr_of!(VNC_MEM.code) as u64,
            VNC_CODE_BYTES as u64,
            addr_of!(VNC_MEM.data) as u64,
            VNC_DATA_BYTES as u64,
            addr_of!(VNC_MEM.stack) as u64,
            VNC_STACK_BYTES as u64,
            addr_of!(VNC_MEM.heap) as u64,
            VNC_HEAP_BYTES as u64,
        );
        maintain_code(code, VNC_CODE_BYTES);
        let ctx = addr_of_mut!(VNC_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + VNC_STACK_BYTES as u64;
        crate::user_fd::set_task(VNC_SLOT);
        let ksp = addr_of!(VNC_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(VNC_SLOT);
        crate::percpu::set_thread_index(0);
        VNC_LIVE = true;
        run_until_yield(VNC_SLOT, ctx, ksp)
    }
}

pub fn poll_vnc() {
    if !slot_live(VNC_SLOT) {
        return;
    }
    if main_blocked(VNC_SLOT) {
        return;
    }
    crate::user_fd::set_task(VNC_SLOT);
    crate::mmu::use_user_slot(VNC_SLOT, crate::supervisor::asid(VNC_SLOT));
    unsafe {
        crate::percpu::set_slot(VNC_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(VNC_TASK.ctx);
        let ksp = addr_of!(VNC_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        crate::supervisor::died(VNC_SLOT);
    }
}

pub fn start_hdmi() -> Result<(), ()> {
    let Some(image) = crate::board::hdmi_image() else {
        return Err(());
    };
    if image.bin_len > crate::board::HDMI_CODE_BYTES || image.bin_len == 0 {
        put("EL0 hdmi: program does not fit\r\n");
        return Err(());
    }
    unsafe {
        crate::mmu::map_user_sized(
            HDMI_SLOT,
            image.code,
            crate::board::HDMI_CODE_BYTES as u64,
            image.data,
            crate::board::HDMI_DATA_BYTES as u64,
            image.stack,
            crate::board::HDMI_STACK_BYTES as u64,
            image.heap,
            crate::board::HDMI_HEAP_BYTES as u64,
        );
        maintain_code(image.code as *mut u8, crate::board::HDMI_CODE_BYTES);
        let ctx = addr_of_mut!(HDMI_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + crate::board::HDMI_STACK_BYTES as u64;
        crate::user_fd::set_task(HDMI_SLOT);
        let ksp = addr_of!(HDMI_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        crate::percpu::set_slot(HDMI_SLOT);
        crate::percpu::set_thread_index(0);
        HDMI_LIVE = true;
        run_until_yield(HDMI_SLOT, ctx, ksp)
    }
}

pub fn poll_hdmi() {
    if !slot_live(HDMI_SLOT) {
        return;
    }
    if main_blocked(HDMI_SLOT) {
        return;
    }
    crate::user_fd::set_task(HDMI_SLOT);
    crate::mmu::use_user_slot(HDMI_SLOT, crate::supervisor::asid(HDMI_SLOT));
    unsafe {
        crate::percpu::set_slot(HDMI_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(HDMI_TASK.ctx);
        let ksp = addr_of!(HDMI_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        crate::supervisor::died(HDMI_SLOT);
    }
}

/// Apply a display start or stop requested by a syscall, then run the tasks.
/// The syscall only stores the request. This runs from the poll loop, which
/// is not holding an FD lock.
pub fn vnc_is_live() -> bool {
    slot_live(VNC_SLOT)
}

/// `0` query, `1` start, `2` stop. The query reads the supervisor phase and
/// the queued command. Start and stop only publish that command.
fn vnc_ctrl(op: u64) -> i64 {
    if !blocklist::gate::permit(crate::percpu::slot(), blocklist::gate::Op::VncCtrl) {
        return blocklist::gate::refusal(blocklist::gate::Op::VncCtrl);
    }
    match op {
        0 => vnc_state() as i64,
        1 => match crate::config_manager::request_vnc(true) {
            Ok(()) => 0,
            Err(_) => -4,
        },
        2 => match crate::config_manager::request_vnc(false) {
            Ok(()) => 0,
            Err(_) => -4,
        },
        _ => -4,
    }
}

fn vnc_state() -> u8 {
    let pending = crate::config_manager::vnc_pending();
    let runtime = crate::supervisor::runtime(VNC_SLOT);
    if runtime == 2 || pending == 2 {
        3
    } else if pending == 1 || pending == 3 || runtime == 3 {
        2
    } else if runtime == 4 {
        4
    } else if runtime == 1 {
        1
    } else {
        0
    }
}

pub fn poll_display() {
    let (vnc, hdmi) = crate::config_manager::take_display_cmd();
    let vnc_left = apply_display(VNC_SLOT, vnc);
    let hdmi_left = if crate::board::hdmi_present() {
        apply_display(HDMI_SLOT, hdmi)
    } else {
        0
    };
    if vnc_left != 0 || hdmi_left != 0 {
        crate::config_manager::restore_display_cmd(vnc_left, hdmi_left);
    }
    poll_vnc();
    poll_hdmi();
}

fn apply_display(slot: usize, cmd: u8) -> u8 {
    match cmd {
        1 => {
            if crate::supervisor::runtime(slot) == 2 {
                return 1;
            }
            crate::supervisor::revive(slot);
            let _ = crate::supervisor::launch(slot);
            0
        }
        2 => {
            let _ = crate::supervisor::stop(slot);
            if crate::supervisor::is_live(slot) {
                2
            } else {
                0
            }
        }
        3 => {
            if crate::supervisor::is_live(slot) {
                let _ = crate::supervisor::stop(slot);
                if crate::supervisor::is_live(slot) {
                    return 3;
                }
            }
            let _ = crate::supervisor::launch(slot);
            0
        }
        _ => 0,
    }
}

pub fn poll_spin() {
    if !slot_live(SPIN_SLOT) {
        return;
    }
    crate::user_fd::set_task(SPIN_SLOT);
    crate::mmu::use_user_slot(SPIN_SLOT, crate::supervisor::asid(SPIN_SLOT));
    unsafe {
        crate::percpu::set_slot(SPIN_SLOT);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!(SPIN_TASK.ctx);
        let ksp = addr_of!(SPIN_TASK.kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        crate::supervisor::died(SPIN_SLOT);
    }
}

/// Lab build only. Arm the EL0 program that branches to itself. The caller
/// is in a syscall, so this only publishes the task. The poll loop runs it.
#[cfg(lab_halt)]
pub fn arm_spinner() -> i64 {
    if slot_live(SPIN_SLOT) {
        return 0;
    }
    if start_spin().is_err() {
        return -1;
    }
    let slot = crate::percpu::slot();
    crate::user_fd::set_task(slot);
    crate::mmu::use_user_slot(slot, crate::supervisor::asid(slot));
    put("EL0 spin task armed\r\n");
    0
}

pub fn start_spin() -> Result<(), ()> {
    unsafe {
        if slot_live(SPIN_SLOT) {
            return Ok(());
        }
        let code = addr_of_mut!(SPIN_MEM.code) as *mut u8;
        let code_len = crate::fault_log::slot_span(SPIN_SLOT).code as usize;
        core::ptr::write_bytes(code, 0, code_len);
        core::ptr::copy_nonoverlapping(SPIN_CODE.as_ptr(), code, SPIN_CODE.len());
        crate::mmu::map_user_stub(
            SPIN_SLOT,
            addr_of!(SPIN_MEM.code) as u64,
            addr_of!(SPIN_MEM.stack) as u64,
        );
        maintain_code(code, code_len);
        let ctx = addr_of_mut!(SPIN_TASK.ctx);
        core::ptr::write_bytes(ctx, 0, 1);
        (*ctx).elr = crate::mmu::USER_CODE_VA;
        (*ctx).spsr = 0;
        (*ctx).sp_el0 = crate::mmu::USER_STACK_VA + crate::fault_log::slot_span(SPIN_SLOT).stack;
        SPIN_LIVE = true;
        crate::supervisor::begin(SPIN_SLOT);
        Ok(())
    }
}

fn live_flags() -> [bool; TASK_SLOTS] {
    unsafe {
        [
            DNS_LIVE,
            HTTP_LIVE,
            SPIN_LIVE,
            LOG_LIVE,
            TELNET_LIVE,
            VNC_LIVE,
            HDMI_LIVE,
            BLOCK_LIVE,
            NTP_LIVE,
            WATCHDOG_LIVE,
        ]
    }
}

fn slot_live(slot: usize) -> bool {
    blocklist::gate::slot_is_live(slot, live_flags())
}

fn resume(slot: usize, task: *mut Task) {
    if !blocklist::gate::resume_ready(slot, live_flags(), main_blocked(slot)) {
        return;
    }
    crate::user_fd::set_task(slot);
    crate::mmu::use_user_slot(slot, crate::supervisor::asid(slot));
    unsafe {
        crate::percpu::set_slot(slot);
        crate::percpu::set_thread_index(0);
        let ctx = addr_of_mut!((*task).ctx);
        let ksp = addr_of!((*task).kstack) as u64 + KSTACK_BYTES as u64;
        let action = enter(ctx, ksp);
        if action == BLOCK || still_scheduled(action) {
            return;
        }
        crate::supervisor::died(slot);
    }
}

fn run_until_yield(slot: usize, ctx: *mut TaskContext, ksp: u64) -> Result<(), ()> {
    crate::supervisor::begin(slot);
    crate::mmu::use_user_slot(slot, crate::supervisor::asid(slot));
    loop {
        match enter(ctx, ksp) {
            YIELD | BLOCK => return Ok(()),
            PREEMPT => continue,
            _ => {
                crate::supervisor::died(slot);
                return Err(());
            }
        }
    }
}

fn map_http_window() {
    unsafe {
        let code_pa = addr_of!(HTTP_MEM.code) as u64;
        let data_pa = addr_of!(HTTP_MEM.data) as u64;
        let heap_pa = addr_of!(HTTP_MEM.heap) as u64;
        let stack_pa = addr_of!(HTTP_MEM.stack) as u64;
        crate::mmu::map_user_window(1, code_pa, data_pa, heap_pa, stack_pa);
    }
}

fn image_fits(bin_len: usize, data_off: usize, data_len: usize) -> bool {
    let code = crate::mmu::USER_CODE_BYTES as usize;
    if data_off == 0 {
        bin_len <= code
    } else {
        data_off >= code && data_off + data_len <= bin_len
    }
}

fn load_image(mem: *mut UserMem, bin: &[u8], data_off: usize, data_len: usize, data_place: usize) {
    unsafe {
        let code = addr_of_mut!((*mem).code) as *mut u8;
        let data = addr_of_mut!((*mem).data) as *mut u8;
        core::ptr::write_bytes(code, 0, crate::mmu::USER_CODE_BYTES as usize);
        core::ptr::write_bytes(data, 0, crate::mmu::USER_DATA_BYTES as usize);
        core::ptr::write_bytes(
            addr_of_mut!((*mem).heap) as *mut u8,
            0,
            crate::mmu::USER_HEAP_BYTES as usize,
        );
        core::ptr::write_bytes(
            addr_of_mut!((*mem).stack) as *mut u8,
            0,
            crate::mmu::USER_STACK_BYTES as usize,
        );
        let code_len = bin.len().min(crate::mmu::USER_CODE_BYTES as usize);
        core::ptr::copy_nonoverlapping(bin.as_ptr(), code, code_len);
        if data_len > 0
            && data_off + data_len <= bin.len()
            && data_place + data_len <= crate::mmu::USER_DATA_BYTES as usize
        {
            core::ptr::copy_nonoverlapping(
                bin.as_ptr().add(data_off),
                data.add(data_place),
                data_len,
            );
        }
        // The whole window was zeroed. Lines past the binary are still
        // executable, and a restart leaves the previous image in the
        // I-cache there.
        maintain_code(code, crate::mmu::USER_CODE_BYTES as usize);
    }
}

/// Make bytes written through the kernel mapping visible to EL0 fetch.
///
/// Cortex-A72 requires a DSB between the clean to the point of unification
/// and the instruction-cache invalidate. `ic ialluis` covers every ASID.
/// A core accepts that broadcast only when its CPUECTLR_EL1.SMPEN bit is
/// set; boot.s sets the bit before the caches and before this invalidate.
/// The issuing core still executes the op when the bit is clear, which is
/// why QEMU (no I-cache, and it does not keep the bit) runs this image.
/// Invalidating only the user VA under ASID 0 leaves the ASID the task
/// actually runs with stale. The boot self-test used this same user VA.
fn maintain_code(kernel_ptr: *mut u8, len: usize) {
    unsafe {
        let mut off = 0;
        while off < len {
            let kva = kernel_ptr as usize + off;
            core::arch::asm!("dc cvau, {kva}", kva = in(reg) kva, options(nostack));
            off += 64;
        }
        crate::mmu::invalidate_icache();
    }
}

const MAX_THREADS: usize = 32;
const _: () = assert!(MAX_THREADS == 32);
include!("futex_link.rs");
include!("pool_sched.rs");
const WAITER_NONE: i16 = -1;
const WAITER_MAIN: i16 = -2;

struct PoolThread {
    task: Task,
    slot: u8,
    asid: u64,
    state: u8,
    /// True from `schedule_one` setting `ST_RUNNING` until `enter()` returns
    /// and `SCHED` is held again. A waker may set `ST_RUNNABLE` during that
    /// window, but it must not enqueue the thread: the kernel stack is still
    /// live on the core that is unwinding.
    on_cpu: bool,
    exit_code: i64,
    waiter: i16,
    waiter_slot: u8,
    futex_addr: u64,
    futex_next: i16,
}

static SCHED: crate::spin::IrqSpin = crate::spin::IrqSpin::new();
static DOOMED: AtomicU32 = AtomicU32::new(0);
#[cfg(lab_halt)]
static MAIN_INJECT: [AtomicU64; TASK_SLOTS] = [const { AtomicU64::new(0) }; TASK_SLOTS];
#[cfg(lab_halt)]
static THREAD_INJECT: [AtomicBool; MAX_THREADS] = [const { AtomicBool::new(false) }; MAX_THREADS];

pub fn with_sched<R>(f: impl FnOnce() -> R) -> R {
    let _guard = SCHED.lock();
    f()
}

pub fn clear_live(slot: usize) {
    unsafe {
        match slot {
            DNS_SLOT => DNS_LIVE = false,
            HTTP_SLOT => HTTP_LIVE = false,
            SPIN_SLOT => SPIN_LIVE = false,
            LOG_SLOT => LOG_LIVE = false,
            TELNET_SLOT => TELNET_LIVE = false,
            VNC_SLOT => VNC_LIVE = false,
            HDMI_SLOT => HDMI_LIVE = false,
            BLOCK_SLOT => BLOCK_LIVE = false,
            NTP_SLOT => {
                NTP_LIVE = false;
                clear_ntp_park();
            }
            WATCHDOG_SLOT => {
                WATCHDOG_LIVE = false;
                clear_watchdog_park();
            }
            _ => {}
        }
    }
}

pub fn poke_others() {
    let me = crate::percpu::id();
    let n = crate::smp::online() as usize;
    let mut cpu = 0;
    while cpu < n && cpu < 8 {
        if cpu != me {
            crate::gic::send_sgi(crate::gic::SGI_KILL, cpu);
        }
        cpu += 1;
    }
}

pub fn kill_slot(slot: usize) {
    let bad_link = {
        let _guard = SCHED.lock();
        unsafe {
            let mut prev = WAITER_NONE;
            let mut cur = FUTEX_HEAD;
            let mut bad_link = false;
            loop {
                let index = match futex_step(cur) {
                    FutexStep::End => break,
                    FutexStep::Bad => {
                        bad_link = true;
                        if prev < 0 {
                            FUTEX_HEAD = WAITER_NONE;
                        }
                        break;
                    }
                    FutexStep::Index(index) => index,
                };
                let next = THREADS[index].futex_next;
                let link = stored_link(next, &mut bad_link);
                if THREADS[index].slot as usize == slot {
                    if prev < 0 {
                        FUTEX_HEAD = link;
                    } else {
                        THREADS[prev as usize].futex_next = link;
                    }
                    THREADS[index].futex_next = WAITER_NONE;
                    THREADS[index].futex_addr = 0;
                } else if bad_link {
                    THREADS[index].futex_next = WAITER_NONE;
                } else {
                    prev = cur;
                }
                if bad_link {
                    break;
                }
                cur = link;
            }
            let mut i = 0;
            while i < MAX_THREADS {
                if THREADS[i].slot as usize == slot && THREADS[i].state != ST_EMPTY {
                    let waiter = THREADS[i].waiter;
                    let waiter_slot = THREADS[i].waiter_slot as usize;
                    THREADS[i].waiter = WAITER_NONE;
                    if waiter == WAITER_MAIN && waiter_slot != slot && waiter_slot < TASK_SLOTS {
                        MAIN_BLOCKED[waiter_slot].store(false, Ordering::Release);
                        sev();
                    } else if waiter >= 0 {
                        let other = waiter as usize;
                        if other < MAX_THREADS
                            && THREADS[other].slot as usize != slot
                            && THREADS[other].state == ST_BLOCKED
                        {
                            THREADS[other].task.ctx.x[0] = (-1i64) as u64;
                            wake_pool_locked(other);
                        }
                    }
                    #[cfg(lab_halt)]
                    THREAD_INJECT[i].store(false, Ordering::Release);
                    if THREADS[i].state == ST_RUNNING {
                        DOOMED.fetch_or(1u32 << i, Ordering::Release);
                    } else {
                        let next = kill_next_state(THREADS[i].state, THREADS[i].on_cpu);
                        THREADS[i].state = next;
                        if next == ST_EMPTY {
                            DOOMED.fetch_and(!(1u32 << i), Ordering::Release);
                        }
                    }
                }
                i += 1;
            }
            clear_log_wait_locked(slot, None);
            if slot < TASK_SLOTS {
                MAIN_BLOCKED[slot].store(false, Ordering::Release);
                MAIN_FUTEX[slot] = 0;
                #[cfg(lab_halt)]
                MAIN_INJECT[slot].store(0, Ordering::Release);
            }
            bad_link
        }
    };
    if bad_link {
        note_bad_futex();
    }
    poke_others();
}

pub fn slot_busy(slot: usize) -> bool {
    let _guard = SCHED.lock();
    unsafe {
        let mut busy = false;
        let mut i = 0;
        while i < MAX_THREADS {
            if THREADS[i].slot as usize == slot
                && slot_thread_busy(THREADS[i].state, THREADS[i].on_cpu)
            {
                busy = true;
            }
            i += 1;
        }
        busy
    }
}

#[cfg(lab_halt)]
pub fn inject_main(slot: usize, delay_ms: u64) -> i64 {
    if slot >= TASK_SLOTS {
        return -4;
    }
    plant_fault(slot);
    let due = crate::timer::millis().saturating_add(delay_ms).max(1);
    MAIN_INJECT[slot].store(due, Ordering::Release);
    if delay_ms == 0 {
        nudge_slot(slot);
    }
    0
}

#[cfg(lab_halt)]
pub fn inject_worker(slot: usize) -> i64 {
    plant_fault(slot);
    let _guard = SCHED.lock();
    unsafe {
        let mut chosen = None;
        let mut i = 0;
        while i < MAX_THREADS {
            if THREADS[i].slot as usize == slot {
                match THREADS[i].state {
                    ST_RUNNABLE | ST_RUNNING | ST_BLOCKED => chosen = Some(i),
                    _ => {}
                }
            }
            i += 1;
        }
        let Some(index) = chosen else {
            return -1;
        };
        THREAD_INJECT[index].store(true, Ordering::Release);
        clear_log_wait_locked(slot, Some((index as u8).saturating_add(1)));
        if THREADS[index].state == ST_BLOCKED {
            unlink_futex(index);
            THREADS[index].futex_addr = 0;
            wake_pool_locked(index);
        }
    }
    0
}

#[cfg(lab_halt)]
pub fn nudge_injected(now: u64) {
    let mut slot = 0;
    while slot < TASK_SLOTS {
        let due = MAIN_INJECT[slot].load(Ordering::Acquire);
        if due != 0 && now >= due {
            nudge_slot(slot);
        }
        slot += 1;
    }
}

#[cfg(lab_halt)]
fn nudge_slot(slot: usize) {
    if slot >= TASK_SLOTS {
        return;
    }
    let _guard = SCHED.lock();
    unsafe {
        MAIN_BLOCKED[slot].store(false, Ordering::Release);
        MAIN_FUTEX[slot] = 0;
    }
    sev();
}

fn stop_user() -> bool {
    let slot = crate::percpu::slot();
    if crate::supervisor::dead(slot) {
        return true;
    }
    let index = crate::percpu::thread_index();
    if index == 0 {
        return false;
    }
    let mine = (index - 1) as usize;
    if mine >= MAX_THREADS {
        return false;
    }
    DOOMED.load(Ordering::Acquire) & (1u32 << mine) != 0
}

#[cfg(lab_halt)]
fn redirect_current() -> bool {
    redirect_ctx(crate::percpu::current())
}

#[cfg(lab_halt)]
fn redirect_ctx(ctx: *mut TaskContext) -> bool {
    if ctx.is_null() {
        return false;
    }
    let slot = crate::percpu::slot();
    if slot >= TASK_SLOTS {
        return false;
    }
    let index = crate::percpu::thread_index();
    let now = crate::timer::millis();
    if index == 0 {
        let due = MAIN_INJECT[slot].load(Ordering::Acquire);
        if due == 0 || now < due {
            return false;
        }
        if MAIN_INJECT[slot]
            .compare_exchange(due, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }
    } else {
        let mine = (index - 1) as usize;
        if mine >= MAX_THREADS || !THREAD_INJECT[mine].swap(false, Ordering::AcqRel) {
            return false;
        }
    }
    plant_fault(slot);
    unsafe {
        (*ctx).elr = fault_va(slot);
    }
    true
}

#[cfg(lab_halt)]
fn plant_fault(slot: usize) {
    let len = code_bytes(slot);
    if len < 8 {
        return;
    }
    let ptr = code_ptr(slot);
    if ptr.is_null() {
        return;
    }
    // Unsigned-offset LDR treats x31 as SP, so `ldr w0, [xzr]` is not
    // encodable that way. Clear x0, then load through it. The load is the
    // instruction that data-aborts with FAR 0.
    unsafe {
        let at = ptr.add(len - 8) as *mut u32;
        core::ptr::write_volatile(at, 0xAA1F_03E0);
        core::ptr::write_volatile(at.add(1), 0xB940_0000);
        let kva = at as u64;
        let uva = crate::mmu::USER_CODE_VA + len as u64 - 8;
        core::arch::asm!(
            "dc cvau, {kva}",
            "ic ivau, {kva}",
            "ic ivau, {uva}",
            "add {kva}, {kva}, #4",
            "add {uva}, {uva}, #4",
            "dc cvau, {kva}",
            "ic ivau, {kva}",
            "ic ivau, {uva}",
            kva = inout(reg) kva => _,
            uva = inout(reg) uva => _,
            options(nostack),
        );
        core::arch::asm!("dsb ish", "isb", options(nostack));
    }
}

#[cfg(lab_halt)]
fn fault_va(slot: usize) -> u64 {
    crate::mmu::USER_CODE_VA + code_bytes(slot) as u64 - 8
}

#[cfg(lab_halt)]
fn code_bytes(slot: usize) -> usize {
    match slot {
        LOG_SLOT => LOG_CODE_BYTES,
        TELNET_SLOT => TELNET_CODE_BYTES,
        VNC_SLOT => VNC_CODE_BYTES,
        HDMI_SLOT => crate::board::hdmi_code_bytes(),
        SPIN_SLOT => crate::fault_log::slot_span(SPIN_SLOT).code as usize,
        NTP_SLOT => NTP_CODE_BYTES,
        WATCHDOG_SLOT => WATCHDOG_CODE_BYTES,
        _ => crate::mmu::USER_CODE_BYTES as usize,
    }
}

#[cfg(lab_halt)]
fn code_ptr(slot: usize) -> *mut u8 {
    unsafe {
        match slot {
            HTTP_SLOT => addr_of_mut!(HTTP_MEM.code).cast(),
            SPIN_SLOT => addr_of_mut!(SPIN_MEM.code).cast(),
            LOG_SLOT => addr_of_mut!(LOG_MEM.code).cast(),
            TELNET_SLOT => addr_of_mut!(TELNET_MEM.code).cast(),
            VNC_SLOT => addr_of_mut!(VNC_MEM.code).cast(),
            HDMI_SLOT => crate::board::hdmi_code_ptr(),
            BLOCK_SLOT => addr_of_mut!(BLOCK_MEM.code).cast(),
            NTP_SLOT => addr_of_mut!(NTP_MEM.code).cast(),
            WATCHDOG_SLOT => addr_of_mut!(WATCHDOG_MEM.code).cast(),
            _ => addr_of_mut!(USER_MEM.code).cast(),
        }
    }
}

fn clear_log_wait(slot: usize, index: Option<u8>) {
    let _guard = SCHED.lock();
    clear_log_wait_locked(slot, index);
}

fn clear_log_wait_locked(slot: usize, index: Option<u8>) {
    unsafe {
        let mut i = 0;
        while i < LOG_WAIT_N {
            if LOG_WAIT[i].live && LOG_WAIT[i].slot as usize == slot {
                let drop_it = match index {
                    Some(thread) => LOG_WAIT[i].index == thread,
                    None => true,
                };
                if drop_it {
                    LOG_WAIT[i].live = false;
                }
            }
            i += 1;
        }
    }
}

/// Caller holds `SCHED`.
pub fn block_current_locked() {
    let slot = crate::percpu::slot();
    let index = crate::percpu::thread_index();
    if index != 0 {
        let mine = (index - 1) as usize;
        if mine < MAX_THREADS
            && (DOOMED.load(Ordering::Relaxed) & (1u32 << mine) != 0
                || crate::supervisor::dead(slot))
        {
            return;
        }
    } else if crate::supervisor::dead(slot) {
        return;
    }
    if index == 0 {
        unsafe {
            MAIN_FUTEX[slot] = 0;
        }
        if slot < TASK_SLOTS {
            MAIN_BLOCKED[slot].store(true, Ordering::Release);
        }
    } else {
        let mine = (index - 1) as usize;
        unsafe {
            if mine < MAX_THREADS {
                // A pool thread can block on a socket after it was waiting on
                // a futex. Clear that address or the next futex_wake will
                // resume the socket syscall with a zero result and abandon
                // the bytes already queued in the socket.
                unlink_futex(mine);
                THREADS[mine].futex_addr = 0;
                THREADS[mine].state = ST_BLOCKED;
            }
        }
    }
}

fn unlink_futex(mine: usize) {
    unsafe {
        let mut prev = WAITER_NONE;
        let mut cur = FUTEX_HEAD;
        let mut bad_link = false;
        loop {
            let index = match futex_step(cur) {
                FutexStep::End => break,
                FutexStep::Bad => {
                    bad_link = true;
                    if prev < 0 {
                        FUTEX_HEAD = WAITER_NONE;
                    }
                    break;
                }
                FutexStep::Index(index) => index,
            };
            let next = THREADS[index].futex_next;
            let link = stored_link(next, &mut bad_link);
            if index == mine {
                if prev < 0 {
                    FUTEX_HEAD = link;
                } else {
                    THREADS[prev as usize].futex_next = link;
                }
                THREADS[mine].futex_next = WAITER_NONE;
                break;
            }
            if bad_link {
                THREADS[index].futex_next = WAITER_NONE;
                break;
            }
            prev = cur;
            cur = link;
        }
        if bad_link {
            note_bad_futex();
        }
    }
}

/// Caller holds `SCHED`.
pub fn wake_locked(slot: usize, thread_index: u64, result: u64) {
    if thread_index == 0 {
        unsafe {
            (&mut *main_ctx(slot)).x[0] = result;
        }
        if slot < TASK_SLOTS {
            MAIN_BLOCKED[slot].store(false, Ordering::Release);
        }
        sev();
        return;
    }
    let mine = (thread_index - 1) as usize;
    unsafe {
        if mine < MAX_THREADS && THREADS[mine].state == ST_BLOCKED {
            THREADS[mine].task.ctx.x[0] = result;
            wake_pool_locked(mine);
        }
    }
}
/// Main threads are not pool threads. Each slot has its own `Task` stack,
/// and only core 0's poll loop enters that stack. Secondary cores run
/// `schedule_one` for pool threads, so `MAIN_BLOCKED` cannot hand a main
/// stack to another core while the first is still inside `enter()`.
static MAIN_BLOCKED: [core::sync::atomic::AtomicBool; TASK_SLOTS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; TASK_SLOTS];
static mut MAIN_FUTEX: [u64; TASK_SLOTS] = [0; TASK_SLOTS];

const fn blank_thread() -> PoolThread {
    PoolThread {
        task: blank_task(),
        slot: 0,
        asid: 0,
        state: ST_EMPTY,
        on_cpu: false,
        exit_code: 0,
        waiter: WAITER_NONE,
        waiter_slot: 0,
        futex_addr: 0,
        futex_next: WAITER_NONE,
    }
}

static mut THREADS: [PoolThread; MAX_THREADS] = [const { blank_thread() }; MAX_THREADS];
static mut RUN_Q: [i16; MAX_THREADS] = [-1; MAX_THREADS];
static mut RUN_HEAD: usize = 0;
static mut RUN_TAIL: usize = 0;
static mut RUN_LEN: usize = 0;
static mut FUTEX_HEAD: i16 = WAITER_NONE;

fn main_blocked(slot: usize) -> bool {
    slot < TASK_SLOTS && MAIN_BLOCKED[slot].load(Ordering::Acquire)
}

fn wait_if_blocked(slot: usize, asid: u64) {
    while main_blocked(slot) {
        crate::net::poll();
        if !main_blocked(slot) {
            break;
        }
        if !schedule_one() {
            if crate::net::polling_here() {
                crate::net::service::owner_idle();
            } else {
                crate::percpu::set_asleep(true);
                unsafe {
                    core::arch::asm!("wfe", options(nomem, nostack, preserves_flags));
                }
                #[cfg(feature = "board-pi4")]
                crate::act::note_core(crate::percpu::id());
                crate::percpu::set_asleep(false);
            }
        }
    }
    crate::user_fd::set_task(slot);
    crate::mmu::use_user_slot(slot, asid);
    crate::percpu::set_slot(slot);
    crate::percpu::set_thread_index(0);
}

fn main_ctx(slot: usize) -> *mut TaskContext {
    unsafe {
        match slot {
            HTTP_SLOT => addr_of_mut!(HTTP_TASK.ctx),
            SPIN_SLOT => addr_of_mut!(SPIN_TASK.ctx),
            LOG_SLOT => addr_of_mut!(LOG_TASK.ctx),
            TELNET_SLOT => addr_of_mut!(TELNET_TASK.ctx),
            VNC_SLOT => addr_of_mut!(VNC_TASK.ctx),
            HDMI_SLOT => addr_of_mut!(HDMI_TASK.ctx),
            BLOCK_SLOT => addr_of_mut!(BLOCK_TASK.ctx),
            NTP_SLOT => addr_of_mut!(NTP_TASK.ctx),
            WATCHDOG_SLOT => addr_of_mut!(WATCHDOG_TASK.ctx),
            _ => addr_of_mut!(TASK.ctx),
        }
    }
}

fn sev() {
    unsafe {
        core::arch::asm!("sev", options(nomem, nostack, preserves_flags));
    }
}

fn queue_contains(index: i16) -> bool {
    unsafe {
        let mut n = 0;
        let mut i = RUN_HEAD;
        while n < RUN_LEN {
            if RUN_Q[i] == index {
                return true;
            }
            i = (i + 1) % MAX_THREADS;
            n += 1;
        }
        false
    }
}

/// Caller holds `SCHED`. Never enqueue a thread that is still on a core,
/// already queued, or not `ST_RUNNABLE`.
fn queue_push(index: i16) {
    unsafe {
        if index < 0 {
            return;
        }
        let slot = index as usize;
        if slot >= MAX_THREADS {
            return;
        }
        if THREADS[slot].on_cpu || THREADS[slot].state != ST_RUNNABLE {
            return;
        }
        if queue_contains(index) || RUN_LEN >= MAX_THREADS {
            return;
        }
        RUN_Q[RUN_TAIL] = index;
        RUN_TAIL = (RUN_TAIL + 1) % MAX_THREADS;
        RUN_LEN += 1;
    }
}

/// Caller holds `SCHED`. Sets `ST_RUNNABLE` and enqueues only when the
/// thread is off CPU.
fn wake_pool_locked(index: usize) {
    unsafe {
        if index >= MAX_THREADS {
            return;
        }
        let queued = queue_contains(index as i16);
        let plan = plan_wake(THREADS[index].state, THREADS[index].on_cpu, queued);
        THREADS[index].state = plan.state;
        if plan.push {
            queue_push(index as i16);
            sev();
        }
    }
}

fn queue_pop() -> Option<usize> {
    unsafe {
        if RUN_LEN == 0 {
            return None;
        }
        let index = RUN_Q[RUN_HEAD];
        RUN_HEAD = (RUN_HEAD + 1) % MAX_THREADS;
        RUN_LEN -= 1;
        if index < 0 {
            None
        } else {
            Some(index as usize)
        }
    }
}

pub fn schedule_one() -> bool {
    let index = {
        let _guard = SCHED.lock();
        let Some(index) = queue_pop() else {
            return false;
        };
        unsafe {
            let slot = THREADS[index].slot as usize;
            let doomed = DOOMED.load(Ordering::Relaxed) & (1u32 << index) != 0;
            if THREADS[index].on_cpu {
                return true;
            }
            if THREADS[index].state == ST_DYING || doomed || crate::supervisor::dead(slot) {
                THREADS[index].state = ST_EMPTY;
                THREADS[index].on_cpu = false;
                DOOMED.fetch_and(!(1u32 << index), Ordering::Release);
                #[cfg(lab_halt)]
                THREAD_INJECT[index].store(false, Ordering::Release);
                return true;
            }
            if !can_enter(THREADS[index].state, THREADS[index].on_cpu) {
                return true;
            }
            THREADS[index].state = ST_RUNNING;
            THREADS[index].on_cpu = true;
        }
        index
    };
    let (ctx, ksp, slot, asid) = unsafe {
        let thread = &mut THREADS[index];
        (
            addr_of_mut!(thread.task.ctx),
            addr_of!(thread.task.kstack) as u64 + KSTACK_BYTES as u64,
            thread.slot as usize,
            thread.asid,
        )
    };
    crate::percpu::set_slot(slot);
    crate::percpu::set_thread_index(index as u64 + 1);
    crate::user_fd::set_task(slot);
    crate::mmu::use_user_slot(slot, asid);
    let action = enter(ctx, ksp);
    crate::percpu::set_thread_index(0);
    let _guard = SCHED.lock();
    unsafe {
        THREADS[index].on_cpu = false;
        let slot = THREADS[index].slot as usize;
        let doomed = DOOMED.load(Ordering::Relaxed) & (1u32 << index) != 0;
        let dead = crate::supervisor::dead(slot);
        match after_enter(THREADS[index].state, action, doomed || dead) {
            AfterEnter::Reap => {
                unlink_futex(index);
                THREADS[index].state = ST_EMPTY;
                THREADS[index].waiter = WAITER_NONE;
                DOOMED.fetch_and(!(1u32 << index), Ordering::Release);
                #[cfg(lab_halt)]
                THREAD_INJECT[index].store(false, Ordering::Release);
                return true;
            }
            AfterEnter::Requeue => {
                if THREADS[index].state == ST_RUNNING {
                    THREADS[index].state = ST_RUNNABLE;
                }
                queue_push(index as i16);
                sev();
            }
            AfterEnter::Stay => {}
            AfterEnter::ExitFault => {
                if THREADS[index].state == ST_RUNNING {
                    THREADS[index].exit_code = -1;
                    THREADS[index].state = ST_EXITED;
                    wake_waiter(index);
                }
            }
        }
    }
    true
}

fn wake_waiter(index: usize) {
    unsafe {
        let code = THREADS[index].exit_code;
        let waiter = THREADS[index].waiter;
        let slot = THREADS[index].waiter_slot as usize;
        THREADS[index].waiter = WAITER_NONE;
        if waiter == WAITER_MAIN {
            (&mut *main_ctx(slot)).x[0] = code as u64;
            MAIN_FUTEX[slot] = 0;
            if slot < TASK_SLOTS {
                MAIN_BLOCKED[slot].store(false, Ordering::Release);
            }
            sev();
        } else if waiter >= 0 {
            let other = waiter as usize;
            if other < MAX_THREADS {
                THREADS[other].task.ctx.x[0] = code as u64;
                wake_pool_locked(other);
            }
        }
    }
}

fn thread_create(entry: u64, stack: u64, arg: u64) -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    let code_end = crate::mmu::USER_CODE_VA + crate::mmu::USER_CODE_BYTES;
    if entry < crate::mmu::USER_CODE_VA || entry.saturating_add(4) > code_end || (entry & 3) != 0 {
        ctx.x[0] = (-4i64) as u64;
        return RESUME;
    }
    if stack < 256 || (stack & 15) != 0 || !crate::mmu::user_write_ok(stack - 256, 256) {
        ctx.x[0] = (-2i64) as u64;
        return RESUME;
    }
    let slot = crate::percpu::slot();
    let asid = crate::supervisor::asid(slot);
    let _guard = SCHED.lock();
    unsafe {
        let mut chosen = None;
        let mut i = 0;
        while i < MAX_THREADS {
            let state = THREADS[i].state;
            if slot_reusable(state, THREADS[i].waiter == WAITER_NONE, THREADS[i].on_cpu) {
                chosen = Some(i);
                break;
            }
            i += 1;
        }
        let Some(index) = chosen else {
            ctx.x[0] = (-6i64) as u64;
            return RESUME;
        };
        let thread = &mut THREADS[index];
        core::ptr::write_bytes(addr_of_mut!(thread.task.ctx), 0, 1);
        thread.task.ctx.x[0] = arg;
        thread.task.ctx.elr = entry;
        thread.task.ctx.spsr = 0;
        thread.task.ctx.sp_el0 = stack;
        thread.slot = slot as u8;
        thread.asid = asid;
        thread.state = ST_RUNNABLE;
        thread.on_cpu = false;
        thread.exit_code = 0;
        thread.waiter = WAITER_NONE;
        thread.waiter_slot = slot as u8;
        thread.futex_addr = 0;
        thread.futex_next = WAITER_NONE;
        queue_push(index as i16);
        ctx.x[0] = (index as u64) + 1;
    }
    sev();
    RESUME
}

fn thread_exit(code: i64) -> u64 {
    let index = crate::percpu::thread_index();
    if index == 0 {
        return EXIT;
    }
    let _guard = SCHED.lock();
    unsafe {
        let mine = (index - 1) as usize;
        THREADS[mine].exit_code = code;
        THREADS[mine].state = ST_EXITED;
        wake_waiter(mine);
    }
    EXIT
}

fn thread_join(tid: u64) -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    if tid == 0 || tid as usize > MAX_THREADS {
        ctx.x[0] = (-4i64) as u64;
        return RESUME;
    }
    let index = tid as usize - 1;
    let self_index = crate::percpu::thread_index();
    let slot = crate::percpu::slot();
    let _guard = SCHED.lock();
    unsafe {
        if THREADS[index].state == ST_EMPTY {
            ctx.x[0] = (-4i64) as u64;
            return RESUME;
        }
        if THREADS[index].state == ST_EXITED {
            ctx.x[0] = THREADS[index].exit_code as u64;
            THREADS[index].state = join_reap_state(THREADS[index].state, THREADS[index].on_cpu);
            THREADS[index].waiter = WAITER_NONE;
            return RESUME;
        }
        THREADS[index].waiter_slot = slot as u8;
        if self_index == 0 {
            THREADS[index].waiter = WAITER_MAIN;
            MAIN_FUTEX[slot] = 0;
            MAIN_BLOCKED[slot].store(true, Ordering::Release);
        } else {
            THREADS[index].waiter = (self_index - 1) as i16;
            THREADS[(self_index - 1) as usize].state = ST_BLOCKED;
        }
    }
    BLOCK
}

fn thread_try_join(tid: u64) -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    if tid == 0 || tid as usize > MAX_THREADS {
        ctx.x[0] = (-4i64) as u64;
        return RESUME;
    }
    let index = tid as usize - 1;
    let _guard = SCHED.lock();
    unsafe {
        if THREADS[index].state == ST_EMPTY || THREADS[index].state == ST_DYING {
            ctx.x[0] = (-4i64) as u64;
            return RESUME;
        }
        if THREADS[index].state == ST_EXITED {
            ctx.x[0] = THREADS[index].exit_code as u64;
            THREADS[index].state = join_reap_state(THREADS[index].state, THREADS[index].on_cpu);
            THREADS[index].waiter = WAITER_NONE;
            return RESUME;
        }
    }
    ctx.x[0] = (-11i64) as u64;
    RESUME
}

struct LogWait {
    slot: u8,
    index: u8,
    live: bool,
}

const LOG_WAIT_N: usize = 32;
static mut LOG_WAIT: [LogWait; LOG_WAIT_N] = [const {
    LogWait {
        slot: 0,
        index: 0,
        live: false,
    }
}; LOG_WAIT_N];

fn log_publish(ptr: u64, len: u64) -> u64 {
    if !blocklist::gate::permit(crate::percpu::slot(), blocklist::gate::Op::LogPublish) {
        return blocklist::gate::refusal(blocklist::gate::Op::LogPublish) as u64;
    }
    if len == 0 || len > 96 {
        return (-4i64) as u64;
    }
    if !crate::mmu::user_slice_ok(ptr, len) {
        return (-2i64) as u64;
    }
    let mut raw = [0u8; 96];
    let n = len as usize;
    crate::mmu::set_pan(false);
    unsafe {
        core::ptr::copy_nonoverlapping(ptr as *const u8, raw.as_mut_ptr(), n);
    }
    crate::mmu::set_pan(true);
    crate::logger::fan_publish(&raw[..n]);
    wake_log_readers();
    0
}

fn log_follow() -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    let cursor_ptr = ctx.x[0];
    let buf = ctx.x[1];
    let cap = ctx.x[2];
    let drops_ptr = ctx.x[3];
    let nonblock = ctx.x[4] == 1;
    if (cursor_ptr & 7) != 0 || !crate::mmu::user_write_ok(cursor_ptr, 8) {
        ctx.x[0] = (-2i64) as u64;
        return RESUME;
    }
    if cap == 0 || cap > 96 || !crate::mmu::user_write_ok(buf, cap) {
        ctx.x[0] = if cap == 0 || cap > 96 {
            (-4i64) as u64
        } else {
            (-2i64) as u64
        };
        return RESUME;
    }
    if drops_ptr != 0 && ((drops_ptr & 7) != 0 || !crate::mmu::user_write_ok(drops_ptr, 8)) {
        ctx.x[0] = (-2i64) as u64;
        return RESUME;
    }
    let cursor = read_user_u64(cursor_ptr);
    if let Some(line) = crate::logger::fan_read(cursor) {
        return commit_fan(ctx, cursor_ptr, buf, cap, drops_ptr, &line);
    }
    if nonblock {
        ctx.x[0] = 0;
        return RESUME;
    }
    let _guard = SCHED.lock();
    let cursor = read_user_u64(cursor_ptr);
    if let Some(line) = crate::logger::fan_read(cursor) {
        return commit_fan(ctx, cursor_ptr, buf, cap, drops_ptr, &line);
    }
    if !enqueue_log_waiter() {
        ctx.x[0] = (-11i64) as u64;
        return RESUME;
    }
    block_current_locked();
    BLOCK
}

fn commit_fan(
    ctx: &mut TaskContext,
    cursor_ptr: u64,
    buf: u64,
    cap: u64,
    drops_ptr: u64,
    line: &crate::logger::FanLine,
) -> u64 {
    let n = line.len.min(cap as usize);
    if n == 0 {
        ctx.x[0] = 0;
        return RESUME;
    }
    crate::mmu::set_pan(false);
    unsafe {
        core::ptr::copy_nonoverlapping(line.bytes.as_ptr(), buf as *mut u8, n);
        core::ptr::write_volatile(cursor_ptr as *mut u64, line.next);
        if drops_ptr != 0 {
            core::ptr::write_volatile(drops_ptr as *mut u64, line.dropped);
        }
    }
    crate::mmu::set_pan(true);
    ctx.x[0] = n as u64;
    RESUME
}

fn enqueue_log_waiter() -> bool {
    let slot = crate::percpu::slot() as u8;
    let index = crate::percpu::thread_index() as u8;
    unsafe {
        let mut i = 0;
        while i < LOG_WAIT_N {
            if !LOG_WAIT[i].live {
                LOG_WAIT[i] = LogWait {
                    slot,
                    index,
                    live: true,
                };
                return true;
            }
            i += 1;
        }
    }
    false
}

fn wake_log_readers() {
    let _guard = SCHED.lock();
    unsafe {
        let mut i = 0;
        while i < LOG_WAIT_N {
            if LOG_WAIT[i].live {
                let slot = LOG_WAIT[i].slot as usize;
                let index = LOG_WAIT[i].index as u64;
                LOG_WAIT[i].live = false;
                wake_locked(slot, index, 0);
            }
            i += 1;
        }
    }
}

fn read_user_u64(addr: u64) -> u64 {
    crate::mmu::set_pan(false);
    let value = unsafe { core::ptr::read_volatile(addr as *const u64) };
    crate::mmu::set_pan(true);
    value
}

fn read_user_u32(addr: u64) -> u32 {
    crate::mmu::set_pan(false);
    let value = unsafe { core::ptr::read_volatile(addr as *const u32) };
    crate::mmu::set_pan(true);
    value
}

fn futex_wait(addr: u64, expected: u64) -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    if (addr & 3) != 0 || !crate::mmu::user_slice_ok(addr, 4) {
        ctx.x[0] = (-2i64) as u64;
        return RESUME;
    }
    let _guard = SCHED.lock();
    if read_user_u32(addr) != expected as u32 {
        ctx.x[0] = 1;
        return RESUME;
    }
    let index = crate::percpu::thread_index();
    let slot = crate::percpu::slot();
    unsafe {
        if index == 0 {
            MAIN_FUTEX[slot] = addr;
            MAIN_BLOCKED[slot].store(true, Ordering::Release);
        } else {
            let mine = (index - 1) as usize;
            THREADS[mine].state = ST_BLOCKED;
            THREADS[mine].futex_addr = addr;
            THREADS[mine].futex_next = FUTEX_HEAD;
            FUTEX_HEAD = mine as i16;
        }
    }
    ctx.x[0] = 0;
    BLOCK
}

#[inline(never)]
fn futex_wake(addr: u64, n: u64) -> u64 {
    let ctx = unsafe { &mut *crate::percpu::current() };
    if (addr & 3) != 0 || !crate::mmu::user_slice_ok(addr, 4) {
        ctx.x[0] = (-2i64) as u64;
        return RESUME;
    }
    let limit = if n == 0 { 1 } else { n };
    // Every task maps its data at the same virtual addresses. The waiter
    // list is process-wide, so a wake must stay inside the caller's task
    // or it steals a worker that is blocked on the other task's word.
    let caller = crate::percpu::slot() as u8;
    let (woke, bad) = {
        let _guard = SCHED.lock();
        unsafe { wake_waiters(addr, limit, caller) }
    };
    if bad {
        note_bad_futex();
    }
    ctx.x[0] = woke;
    RESUME
}

/// Caller holds `SCHED`. A corrupt link stops the walk and is reported by
/// the returned flag. Indexes are checked before they scale a `THREADS` slot.
#[inline(never)]
unsafe fn wake_waiters(addr: u64, limit: u64, caller: u8) -> (u64, bool) {
    let mut woke = 0u64;
    let mut bad = false;
    let mut slot = 0;
    while slot < TASK_SLOTS && woke < limit {
        if slot == caller as usize
            && MAIN_BLOCKED[slot].load(Ordering::Acquire)
            && MAIN_FUTEX[slot] == addr
        {
            MAIN_FUTEX[slot] = 0;
            (&mut *main_ctx(slot)).x[0] = 0;
            MAIN_BLOCKED[slot].store(false, Ordering::Release);
            woke += 1;
            sev();
        }
        slot += 1;
    }
    let mut prev = WAITER_NONE;
    let mut cur = FUTEX_HEAD;
    while woke < limit {
        let index = match futex_step(cur) {
            FutexStep::End => break,
            FutexStep::Bad => {
                bad = true;
                if prev < 0 {
                    FUTEX_HEAD = WAITER_NONE;
                }
                break;
            }
            FutexStep::Index(index) => index,
        };
        let next = THREADS[index].futex_next;
        let link = stored_link(next, &mut bad);
        if THREADS[index].futex_addr == addr
            && THREADS[index].state == ST_BLOCKED
            && THREADS[index].slot == caller
        {
            if prev < 0 {
                FUTEX_HEAD = link;
            } else {
                THREADS[prev as usize].futex_next = link;
            }
            THREADS[index].futex_next = WAITER_NONE;
            THREADS[index].task.ctx.x[0] = 0;
            wake_pool_locked(index);
            woke += 1;
        } else if bad {
            THREADS[index].futex_next = WAITER_NONE;
        } else {
            prev = cur;
        }
        if bad {
            break;
        }
        cur = link;
    }
    (woke, bad)
}

fn stored_link(next: i16, bad: &mut bool) -> i16 {
    match futex_step(next) {
        FutexStep::Index(index) => index as i16,
        FutexStep::End => WAITER_NONE,
        FutexStep::Bad => {
            *bad = true;
            WAITER_NONE
        }
    }
}

fn note_bad_futex() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) {
        return;
    }
    // `try_queue_fault` does not wait, so this is safe if `SCHED` is held.
    crate::logger::direct_fault("futex wake: bad index");
    let _ = crate::logger::try_queue_fault("futex wake: bad index");
}

// Host `cargo test --lib` does not compile this kernel binary. The same
// transitions are compiled from `pool_sched.rs` through `fault-log`. These
// cases stay here so the scheduler file itself names the race, the double
// wake, and the kill/reuse hold.
#[cfg(test)]
mod pool_on_cpu_tests {
    use super::{
        after_enter, can_enter, join_reap_state, kill_next_state, plan_wake, slot_reusable,
        AfterEnter, ACT_BLOCK, ST_BLOCKED, ST_DYING, ST_EMPTY, ST_EXITED, ST_RUNNABLE, ST_RUNNING,
    };

    #[test]
    fn wake_while_on_cpu_sets_runnable_without_queueing() {
        let plan = plan_wake(ST_BLOCKED, true, false);
        assert_eq!(plan.state, ST_RUNNABLE);
        assert!(!plan.push);
        assert!(!can_enter(plan.state, true));

        let after = after_enter(plan.state, ACT_BLOCK, false);
        assert_eq!(after, AfterEnter::Requeue);
        assert!(can_enter(ST_RUNNABLE, false));
    }

    #[test]
    fn double_wake_does_not_push_a_runnable_or_queued_thread() {
        let first = plan_wake(ST_BLOCKED, true, false);
        let second = plan_wake(first.state, true, false);
        assert_eq!(second.state, ST_RUNNABLE);
        assert!(!second.push);

        let queued = plan_wake(ST_BLOCKED, false, true);
        assert!(!queued.push);
        let again = plan_wake(ST_RUNNABLE, false, true);
        assert!(!again.push);
        assert!(plan_wake(ST_BLOCKED, false, false).push);
    }

    #[test]
    fn kill_or_exit_while_on_cpu_does_not_free_the_slot() {
        assert_eq!(kill_next_state(ST_BLOCKED, true), ST_DYING);
        assert!(!slot_reusable(ST_DYING, true, true));
        assert_eq!(kill_next_state(ST_RUNNING, true), ST_RUNNING);
        assert_eq!(join_reap_state(ST_EXITED, true), ST_EXITED);
        assert!(!slot_reusable(ST_EXITED, true, true));

        assert_eq!(kill_next_state(ST_BLOCKED, false), ST_EMPTY);
        assert!(slot_reusable(ST_EMPTY, true, false));
        assert_eq!(join_reap_state(ST_EXITED, false), ST_EMPTY);
        assert!(slot_reusable(ST_EXITED, true, false));
    }
}
