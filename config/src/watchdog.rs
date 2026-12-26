//! Ping-watchdog config bounds, the EL0 view, and the failure timer.
//!
//! The kernel copies [`View`] for slot 9. The EL0 task runs [`Machine`].
//! Host tests cover the timer here because `cargo test --lib` does not
//! compile the kernel binary.

/// Default ping interval, in seconds.
pub const INTERVAL_DEFAULT: u64 = 30;
/// Shortest ping interval.
pub const INTERVAL_MIN: u64 = 5;
/// Longest ping interval.
pub const INTERVAL_MAX: u64 = 300;
/// Default silence before a reboot, in seconds.
pub const TIMEOUT_DEFAULT: u64 = 900;
/// Shortest silence before a reboot.
pub const TIMEOUT_MIN: u64 = 60;
/// Longest silence before a reboot. One day.
pub const TIMEOUT_MAX: u64 = 86_400;
/// Default wait after boot before the failure timer starts.
pub const GRACE_DEFAULT: u64 = 60;
/// Shortest boot grace.
pub const GRACE_MIN: u64 = 30;
/// Longest boot grace.
pub const GRACE_MAX: u64 = 600;
/// ICMP identifier used by the watchdog echo.
pub const IDENT: u16 = 0x5744;
/// Bytes in the view syscall 87 op 0 copies.
pub const VIEW_LEN: usize = 36;
/// Bytes in the status blob syscall 87 ops 3 and 5 copy.
pub const STATUS_LEN: usize = 16;

/// Live watchdog config plus the flags the EL0 task needs each turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub enabled: bool,
    pub tryboot: bool,
    pub net_ready: bool,
    pub interval_secs: u32,
    pub timeout_secs: u32,
    pub boot_grace_secs: u32,
    pub token: u64,
    pub target: [u8; 4],
    pub uptime_ms: u64,
}

impl View {
    pub const fn empty() -> Self {
        Self {
            enabled: false,
            tryboot: false,
            net_ready: false,
            interval_secs: INTERVAL_DEFAULT as u32,
            timeout_secs: TIMEOUT_DEFAULT as u32,
            boot_grace_secs: GRACE_DEFAULT as u32,
            token: 0,
            target: [0; 4],
            uptime_ms: 0,
        }
    }
}

/// Runtime status published by slot 9 and read by HTTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    pub ok: bool,
    pub paused: bool,
    pub last_reply_ms: u64,
    pub target: [u8; 4],
}

impl Status {
    pub const fn empty() -> Self {
        Self {
            enabled: false,
            ok: false,
            paused: false,
            last_reply_ms: 0,
            target: [0; 4],
        }
    }
}

/// What the EL0 task should do after one timer step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    pub send: bool,
    pub seq: u16,
    pub reboot: bool,
    pub park_ms: u64,
    pub ok: bool,
    pub paused: bool,
    pub last_reply_ms: u64,
}

/// Failure timer. Disabled and tryboot stay parked. After boot grace the
/// deadline runs even when the NIC has no address yet.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    token: u64,
    seen: bool,
    armed: bool,
    deadline_ms: u64,
    next_ping_ms: u64,
    seq: u16,
    waiting: bool,
    ok: bool,
    last_reply_ms: u64,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    pub const fn new() -> Self {
        Self {
            token: 0,
            seen: false,
            armed: false,
            deadline_ms: 0,
            next_ping_ms: 0,
            seq: 1,
            waiting: false,
            ok: false,
            last_reply_ms: 0,
        }
    }

    /// Apply one view. `reply` is true when a matching echo reply arrived
    /// since the previous step. `now_ms` is uptime.
    pub fn step(&mut self, view: &View, now_ms: u64, reply: bool) -> Tick {
        if !self.seen || view.token != self.token {
            self.reload(view, now_ms);
        }
        if !view.enabled {
            self.armed = false;
            self.waiting = false;
            self.ok = false;
            return Tick {
                send: false,
                seq: self.seq,
                reboot: false,
                park_ms: now_ms.saturating_add(1_000),
                ok: false,
                paused: false,
                last_reply_ms: self.last_reply_ms,
            };
        }
        if view.tryboot {
            self.armed = false;
            self.waiting = false;
            return Tick {
                send: false,
                seq: self.seq,
                reboot: false,
                park_ms: now_ms.saturating_add(1_000),
                ok: self.ok,
                paused: true,
                last_reply_ms: self.last_reply_ms,
            };
        }
        let grace_ms = u64::from(view.boot_grace_secs).saturating_mul(1_000);
        if now_ms < grace_ms {
            self.armed = false;
            self.waiting = false;
            return Tick {
                send: false,
                seq: self.seq,
                reboot: false,
                park_ms: grace_ms,
                ok: self.ok,
                paused: false,
                last_reply_ms: self.last_reply_ms,
            };
        }
        let timeout_ms = u64::from(view.timeout_secs).saturating_mul(1_000);
        let interval_ms = u64::from(view.interval_secs).saturating_mul(1_000);
        if !self.armed {
            self.armed = true;
            self.deadline_ms = now_ms.saturating_add(timeout_ms);
            self.next_ping_ms = now_ms;
            self.waiting = false;
        }
        if reply {
            self.ok = true;
            self.last_reply_ms = now_ms;
            self.deadline_ms = now_ms.saturating_add(timeout_ms);
            self.waiting = false;
        }
        if now_ms >= self.deadline_ms {
            return Tick {
                send: false,
                seq: self.seq,
                reboot: true,
                park_ms: now_ms,
                ok: self.ok,
                paused: false,
                last_reply_ms: self.last_reply_ms,
            };
        }
        let mut send = false;
        if view.net_ready && now_ms >= self.next_ping_ms {
            send = true;
            self.seq = self.seq.wrapping_add(1);
            if self.seq == 0 {
                self.seq = 1;
            }
            self.next_ping_ms = now_ms.saturating_add(interval_ms);
            self.waiting = true;
        }
        let park_ms = if self.waiting {
            now_ms.saturating_add(100).min(self.deadline_ms)
        } else if view.net_ready {
            self.next_ping_ms.min(self.deadline_ms)
        } else {
            now_ms.saturating_add(200).min(self.deadline_ms)
        };
        Tick {
            send,
            seq: self.seq,
            reboot: false,
            park_ms,
            ok: self.ok,
            paused: false,
            last_reply_ms: self.last_reply_ms,
        }
    }

    fn reload(&mut self, view: &View, now_ms: u64) {
        self.token = view.token;
        self.seen = true;
        self.armed = false;
        self.waiting = false;
        self.ok = false;
        self.next_ping_ms = now_ms;
        self.deadline_ms = 0;
    }
}

pub fn write_view(out: &mut [u8], view: &View) -> bool {
    if out.len() < VIEW_LEN {
        return false;
    }
    out[..VIEW_LEN].fill(0);
    out[0] = u8::from(view.enabled);
    out[1] = u8::from(view.tryboot);
    out[2] = u8::from(view.net_ready);
    out[4..8].copy_from_slice(&view.interval_secs.to_le_bytes());
    out[8..12].copy_from_slice(&view.timeout_secs.to_le_bytes());
    out[12..16].copy_from_slice(&view.boot_grace_secs.to_le_bytes());
    out[16..24].copy_from_slice(&view.token.to_le_bytes());
    out[24..28].copy_from_slice(&view.target);
    out[28..36].copy_from_slice(&view.uptime_ms.to_le_bytes());
    true
}

pub fn read_view(raw: &[u8]) -> Option<View> {
    if raw.len() < VIEW_LEN {
        return None;
    }
    Some(View {
        enabled: raw[0] != 0,
        tryboot: raw[1] != 0,
        net_ready: raw[2] != 0,
        interval_secs: u32::from_le_bytes(raw[4..8].try_into().ok()?),
        timeout_secs: u32::from_le_bytes(raw[8..12].try_into().ok()?),
        boot_grace_secs: u32::from_le_bytes(raw[12..16].try_into().ok()?),
        token: u64::from_le_bytes(raw[16..24].try_into().ok()?),
        target: raw[24..28].try_into().ok()?,
        uptime_ms: u64::from_le_bytes(raw[28..36].try_into().ok()?),
    })
}

pub fn write_status(out: &mut [u8], status: &Status) -> bool {
    if out.len() < STATUS_LEN {
        return false;
    }
    out[..STATUS_LEN].fill(0);
    out[0] = u8::from(status.enabled);
    out[1] = u8::from(status.ok);
    out[2] = u8::from(status.paused);
    out[4..12].copy_from_slice(&status.last_reply_ms.to_le_bytes());
    out[12..16].copy_from_slice(&status.target);
    true
}

pub fn read_status(raw: &[u8]) -> Option<Status> {
    if raw.len() < STATUS_LEN {
        return None;
    }
    Some(Status {
        enabled: raw[0] != 0,
        ok: raw[1] != 0,
        paused: raw[2] != 0,
        last_reply_ms: u64::from_le_bytes(raw[4..12].try_into().ok()?),
        target: raw[12..16].try_into().ok()?,
    })
}

/// `timeout_secs` must cover at least two ping intervals.
pub fn timeout_covers_interval(timeout_secs: u64, interval_secs: u64) -> bool {
    timeout_secs >= interval_secs.saturating_mul(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_view(now: u64) -> View {
        View {
            enabled: true,
            tryboot: false,
            net_ready: true,
            interval_secs: 30,
            timeout_secs: 900,
            boot_grace_secs: 60,
            token: 1,
            target: [10, 0, 2, 2],
            uptime_ms: now,
        }
    }

    #[test]
    fn view_and_status_round_trip() {
        let view = enabled_view(1_234);
        let mut raw = [0u8; VIEW_LEN];
        assert!(write_view(&mut raw, &view));
        assert_eq!(read_view(&raw), Some(view));
        let status = Status {
            enabled: true,
            ok: true,
            paused: false,
            last_reply_ms: 50,
            target: [10, 0, 2, 2],
        };
        let mut blob = [0u8; STATUS_LEN];
        assert!(write_status(&mut blob, &status));
        assert_eq!(read_status(&blob), Some(status));
    }

    #[test]
    fn disabled_never_sends_or_reboots() {
        let mut machine = Machine::new();
        let mut view = enabled_view(120_000);
        view.enabled = false;
        let tick = machine.step(&view, 120_000, false);
        assert!(!tick.send);
        assert!(!tick.reboot);
        assert!(!tick.ok);
    }

    #[test]
    fn tryboot_pauses_the_failure_timer() {
        let mut machine = Machine::new();
        let mut view = enabled_view(120_000);
        view.tryboot = true;
        let tick = machine.step(&view, 120_000, false);
        assert!(!tick.send);
        assert!(!tick.reboot);
        assert!(tick.paused);
        view.tryboot = false;
        let later = machine.step(&view, 120_000, false);
        assert!(later.send);
        assert!(!later.reboot);
    }

    #[test]
    fn boot_grace_holds_the_timer() {
        let mut machine = Machine::new();
        let view = enabled_view(10_000);
        let tick = machine.step(&view, 10_000, false);
        assert!(!tick.send);
        assert!(!tick.reboot);
        assert_eq!(tick.park_ms, 60_000);
    }

    #[test]
    fn counts_before_the_nic_has_an_address() {
        let mut machine = Machine::new();
        let mut view = enabled_view(60_000);
        view.net_ready = false;
        let start = machine.step(&view, 60_000, false);
        assert!(!start.send);
        assert!(!start.reboot);
        view.uptime_ms = 60_000 + 900_000;
        let timed = machine.step(&view, 60_000 + 900_000, false);
        assert!(timed.reboot);
    }

    #[test]
    fn matching_reply_resets_the_deadline() {
        let mut machine = Machine::new();
        let view = enabled_view(60_000);
        let first = machine.step(&view, 60_000, false);
        assert!(first.send);
        let reply = machine.step(&view, 61_000, true);
        assert!(!reply.reboot);
        assert!(reply.ok);
        assert_eq!(reply.last_reply_ms, 61_000);
        let before = machine.step(&view, 61_000 + 899_000, false);
        assert!(!before.reboot);
        let after = machine.step(&view, 61_000 + 900_000, false);
        assert!(after.reboot);
    }

    #[test]
    fn timeout_without_a_reply_reboots() {
        let mut machine = Machine::new();
        let view = enabled_view(60_000);
        assert!(machine.step(&view, 60_000, false).send);
        let tick = machine.step(&view, 60_000 + 900_000, false);
        assert!(tick.reboot);
    }

    #[test]
    fn config_change_resets_the_timer() {
        let mut machine = Machine::new();
        let mut view = enabled_view(60_000);
        assert!(machine.step(&view, 60_000, false).send);
        view.token = 2;
        view.timeout_secs = 60;
        let tick = machine.step(&view, 70_000, false);
        assert!(!tick.reboot);
        assert!(tick.send);
        let later = machine.step(&view, 70_000 + 60_000, false);
        assert!(later.reboot);
    }

    #[test]
    fn timeout_must_cover_two_intervals() {
        assert!(timeout_covers_interval(60, 30));
        assert!(!timeout_covers_interval(60, 31));
        assert!(timeout_covers_interval(900, 30));
    }
}
