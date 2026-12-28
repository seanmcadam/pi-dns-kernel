//! Pure decision logic for HDMI warm reboot detection and post-boot
//! HPD recovery. No dependencies - shared between kernel and fault-log tests.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDecision {
    ColdBoot,
    WarmRebootPort0,
    WarmRebootPort1,
    WarmRebootBoth,
}

pub fn decide_boot_action(pwr0: u32, pwr1: u32) -> BootDecision {
    const BAD_POWER: u32 = 0x7ff;
    const MISS: u32 = 0xffff_ffff;

    let port0_bad = pwr0 != MISS && pwr0 == BAD_POWER;
    let port1_bad = pwr1 != MISS && pwr1 == BAD_POWER;

    match (port0_bad, port1_bad) {
        (true, true) => BootDecision::WarmRebootBoth,
        (true, false) => BootDecision::WarmRebootPort0,
        (false, true) => BootDecision::WarmRebootPort1,
        (false, false) => BootDecision::ColdBoot,
    }
}

/// A load that faulted. `snapshot` stores this for every register it reads.
pub const REG_MISS: u32 = 0xffff_ffff;

/// PHY power word the firmware leaves on both ports after a warm reboot.
pub const WARM_PWR: u32 = 0x7ff;

/// `HDMI_VID_CTL` (HD `+0x44`) the firmware hands over on that warm boot.
pub const WARM_VID: u32 = 0x001c_0000;

/// Pixel-valve `PV_CONTROL` enable, the bit `snapshot` treats as live.
const PV_ENABLE: u32 = 1;

/// Registers `hdmi_hw::snapshot` already reads. No MMIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoverRegs {
    pub pwr0: u32,
    pub pwr1: u32,
    pub vid: u32,
    /// pixelvalve2 `PV_CONTROL` (HDMI0).
    pub pv2: u32,
    /// pixelvalve4 `PV_CONTROL` (HDMI1).
    pub pv4: u32,
}

/// Firmware warm-boot handover: both PHY power words are `0x7ff`, HDMI0
/// video control is `0x001c0000`, and neither pixel valve is enabled.
/// A faulting read is not this state.
pub fn warm_handover(regs: HandoverRegs) -> bool {
    regs.pwr0 == WARM_PWR
        && regs.pwr1 == WARM_PWR
        && regs.vid == WARM_VID
        && valve_off(regs.pv2)
        && valve_off(regs.pv4)
}

fn valve_off(pv: u32) -> bool {
    pv != REG_MISS && pv & PV_ENABLE == 0
}

/// Non-handover HPD poll. `wait_for_hpd_recovery` stays at this cap
/// (50 polls of 10 ms). A warm handover uses `display.hdmi_hpd_wait_ms`
/// instead.
pub const HPD_COLD_WAIT_MS: u64 = 500;
pub const HPD_COLD_POLL_MS: u64 = 10;

/// How many `HDMI_HOTPLUG` bit-0 samples count as stable. Linux
/// `vc5_hdmi_hp_detect` (`drivers/gpu/drm/vc4/vc4_hdmi.c`) reads
/// `HDMI_HOTPLUG` and tests `VC4_HDMI_HOTPLUG_CONNECTED` (bit 0,
/// `vc4_regs.h`). Three reads this far apart ignore a KVM that flaps
/// the pin while it boots. The gap is not a register field.
pub const HPD_STABLE_SAMPLES: u8 = 3;
pub const HPD_STABLE_GAP_MS: u64 = 100;

/// `display.hdmi_warm_fw_reprobe`. 0 keeps the 0.2.24 path.
pub const FW_REPROBE_OFF: u8 = 0;
/// Ask the firmware to allocate a framebuffer once hot-plug is stable.
pub const FW_REPROBE_ALLOC: u8 = 1;
/// Power the display off and on, wait, then do [`FW_REPROBE_ALLOC`].
pub const FW_REPROBE_POWER: u8 = 2;

/// Mode 2 waits this long after the off and on tags before allocating.
/// The main loop polls; it does not spin the wait before DNS is up.
pub const FW_POWER_SETTLE_MS: u64 = 500;

/// DispmanX HDMI0. `vc4_get_display_type` in
/// `drivers/gpu/drm/vc4/vc4_firmware_kms.c` maps 2 to HDMI0 and 7 to HDMI1.
pub const FW_HDMI0: u32 = 2;
/// DispmanX HDMI1. Same table as [`FW_HDMI0`].
pub const FW_HDMI1: u32 = 7;

/// Same window `fb_con::current_size` accepts from `GET_PHYSICAL_WIDTH_HEIGHT`.
pub const PHYS_W_MIN: u32 = 320;
pub const PHYS_W_MAX: u32 = 3840;
pub const PHYS_H_MIN: u32 = 240;
pub const PHYS_H_MAX: u32 = 2160;

/// What a warm handover does after config is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmPath {
    /// PHY reset, then stop on the first high.
    Legacy,
    /// Clock and PHY programming after three highs.
    Rebringup,
    /// Leave the PHY alone. After three highs, ask the firmware.
    /// `mode` is 1 or 2.
    Firmware { mode: u8 },
}

/// Re-bring-up wins when it is on. A firmware re-probe runs only when
/// re-bring-up is off and the key is 1 or 2.
pub fn warm_path(rebringup: bool, fw_reprobe: u8) -> WarmPath {
    if rebringup {
        return WarmPath::Rebringup;
    }
    match fw_reprobe {
        FW_REPROBE_ALLOC => WarmPath::Firmware {
            mode: FW_REPROBE_ALLOC,
        },
        FW_REPROBE_POWER => WarmPath::Firmware {
            mode: FW_REPROBE_POWER,
        },
        // 0 and any out-of-range value take the legacy path.
        _ => WarmPath::Legacy,
    }
}

/// Keeps [`FW_REPROBE_OFF`] live. The match above uses `_` for that value.
const _: u8 = FW_REPROBE_OFF;

pub fn fw_mode_of(path: WarmPath) -> u8 {
    match path {
        WarmPath::Firmware { mode } => mode,
        WarmPath::Legacy | WarmPath::Rebringup => 0,
    }
}

/// Legacy stops on the first high. The other paths want three.
pub fn warm_stop_after(path: WarmPath) -> u8 {
    match path {
        WarmPath::Legacy => 1,
        WarmPath::Rebringup | WarmPath::Firmware { .. } => HPD_STABLE_SAMPLES,
    }
}

/// Samples before the warm hot-plug wait stops. A native EDID read on the
/// legacy path waits for the same three highs as re-bring-up. Key 0 keeps
/// the one-sample legacy stop.
pub fn warm_stop_samples(path: WarmPath, native: bool) -> u8 {
    if native && matches!(path, WarmPath::Legacy) {
        HPD_STABLE_SAMPLES
    } else {
        warm_stop_after(path)
    }
}

/// Legacy pulses the PHY before the first sample. The other paths do not.
pub fn warm_resets_phy(path: WarmPath) -> bool {
    matches!(path, WarmPath::Legacy)
}

/// What to do once the hot-plug wait stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmAfter {
    Legacy,
    Rebringup,
    /// `power_cycle` is mode 2.
    Firmware {
        power_cycle: bool,
    },
    /// Firmware re-probe was armed and hot-plug never went stable.
    LegacyFallback,
}

pub fn warm_after(path: WarmPath, stable: bool) -> WarmAfter {
    match path {
        WarmPath::Legacy => WarmAfter::Legacy,
        WarmPath::Rebringup => WarmAfter::Rebringup,
        WarmPath::Firmware { mode } => {
            if stable {
                WarmAfter::Firmware {
                    power_cycle: mode == FW_REPROBE_POWER,
                }
            } else {
                WarmAfter::LegacyFallback
            }
        }
    }
}

/// Firmware display ids to power-cycle. One hot port is that port.
/// Both hot, or neither, covers HDMI0 and HDMI1.
pub fn displays_to_power(hdmi0_hot: bool, hdmi1_hot: bool) -> PowerTargets {
    if hdmi0_hot && !hdmi1_hot {
        PowerTargets {
            ids: [FW_HDMI0, 0],
            count: 1,
        }
    } else if hdmi1_hot && !hdmi0_hot {
        PowerTargets {
            ids: [FW_HDMI1, 0],
            count: 1,
        }
    } else {
        PowerTargets {
            ids: [FW_HDMI0, FW_HDMI1],
            count: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerTargets {
    pub ids: [u32; 2],
    pub count: u8,
}

/// Width and height for the allocate batch. A successful
/// `GET_PHYSICAL_WIDTH_HEIGHT` inside [`PHYS_W_MIN`]..=[`PHYS_W_MAX`] by
/// [`PHYS_H_MIN`]..=[`PHYS_H_MAX`] is kept. Anything else asks for the
/// console fallback size (and then the last-resort size).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FbSize {
    Reported { width: u32, height: u32 },
    Default,
}

pub fn fb_size_from_phys(code_ok: bool, width: u32, height: u32) -> FbSize {
    if code_ok
        && (PHYS_W_MIN..=PHYS_W_MAX).contains(&width)
        && (PHYS_H_MIN..=PHYS_H_MAX).contains(&height)
    {
        FbSize::Reported { width, height }
    } else {
        FbSize::Default
    }
}

/// Release only when the size tag succeeded and reported some pixels.
/// A 0x0 handover has no buffer to drop.
pub fn release_buffer(code_ok: bool, width: u32, height: u32) -> bool {
    code_ok && (width != 0 || height != 0)
}

/// One `/debug` record for a firmware re-probe. `None` response codes
/// print as `n/a`. `tim_rc[0]` is HDMI0 and `tim_rc[1]` is HDMI1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReprobeView {
    pub mode: u8,
    pub run: bool,
    pub pwr_n: u8,
    pub pwr_id: [u32; 2],
    pub pwr_off: [u32; 2],
    pub pwr_on: [u32; 2],
    /// How many displays were queried. 0 prints `edid=n/a`.
    /// Ids are the same set `displays_to_power` returns.
    pub edid_n: u8,
    pub edid_id: [u32; 2],
    pub edid_rc: [Option<u32>; 2],
    pub edid: [[u8; 8]; 2],
    pub edid_len: [u8; 2],
    pub tim_rc: [Option<u32>; 2],
    pub tim_khz: [u32; 2],
    pub size_rc: Option<u32>,
    pub size_w: u32,
    pub size_h: u32,
    pub rel_rc: Option<u32>,
    pub fb_rc: Option<u32>,
    pub fb_w: u32,
    pub fb_h: u32,
    pub pitch: u32,
    pub addr: u32,
}

impl ReprobeView {
    pub const fn skipped(mode: u8) -> Self {
        Self {
            mode,
            run: false,
            pwr_n: 0,
            pwr_id: [0; 2],
            pwr_off: [0; 2],
            pwr_on: [0; 2],
            edid_n: 0,
            edid_id: [0; 2],
            edid_rc: [None, None],
            edid: [[0; 8]; 2],
            edid_len: [0; 2],
            tim_rc: [None, None],
            tim_khz: [0, 0],
            size_rc: None,
            size_w: 0,
            size_h: 0,
            rel_rc: None,
            fb_rc: None,
            fb_w: 0,
            fb_h: 0,
            pitch: 0,
            addr: 0,
        }
    }
}

pub const REPROBE_LINES: usize = 5;

/// Fill `lines` with the `/debug` text. Each line is at most 80 bytes and
/// has no newline. Unused slots have length 0.
pub fn format_reprobe(
    view: &ReprobeView,
    lines: &mut [[u8; 80]; REPROBE_LINES],
) -> [usize; REPROBE_LINES] {
    let mut lens = [0usize; REPROBE_LINES];
    if !view.run {
        lens[0] = write_skipped(view.mode, &mut lines[0]);
        return lens;
    }
    lens[0] = write_head(view, &mut lines[0]);
    lens[1] = write_edid(view, &mut lines[1]);
    lens[2] = write_timing(view, &mut lines[2]);
    lens[3] = write_size(view, &mut lines[3]);
    lens[4] = write_fb(view, &mut lines[4]);
    lens
}

fn write_skipped(mode: u8, dest: &mut [u8; 80]) -> usize {
    let mut w = Buf::new();
    w.push("hdmi reprobe mode=");
    w.dec(u64::from(mode));
    w.push(" run=0 pwr=n/a edid=n/a fb=n/a w=0 h=0 pitch=0 addr=0");
    w.copy(dest)
}

fn write_head(view: &ReprobeView, dest: &mut [u8; 80]) -> usize {
    let mut w = Buf::new();
    w.push("hdmi reprobe mode=");
    w.dec(u64::from(view.mode));
    w.push(" run=1 pwr=");
    if view.pwr_n == 0 {
        w.push("n/a");
    } else {
        let mut i = 0;
        while i < view.pwr_n as usize && i < 2 {
            if i != 0 {
                w.push(",");
            }
            w.dec(u64::from(view.pwr_id[i]));
            w.push(":");
            w.hex8(view.pwr_off[i]);
            w.push("/");
            w.hex8(view.pwr_on[i]);
            i += 1;
        }
    }
    w.copy(dest)
}

fn write_edid(view: &ReprobeView, dest: &mut [u8; 80]) -> usize {
    let mut w = Buf::new();
    w.push("hdmi reprobe edid");
    if view.edid_n == 0 {
        w.push("=n/a");
        return w.copy(dest);
    }
    let mut i = 0;
    while i < view.edid_n as usize && i < 2 {
        w.push(" d");
        w.dec(u64::from(view.edid_id[i]));
        w.push("=");
        match view.edid_rc[i] {
            None => w.push("n/a"),
            Some(code) => {
                w.hex8(code);
                w.push("/");
                if view.edid_len[i] == 0 {
                    w.push("n/a");
                } else {
                    let mut b = 0;
                    while b < view.edid_len[i] as usize && b < view.edid[i].len() {
                        w.hex2(view.edid[i][b]);
                        b += 1;
                    }
                }
            }
        }
        i += 1;
    }
    w.copy(dest)
}

fn write_timing(view: &ReprobeView, dest: &mut [u8; 80]) -> usize {
    let mut w = Buf::new();
    w.push("hdmi reprobe tim d");
    w.dec(u64::from(FW_HDMI0));
    w.push("=");
    push_rc_khz(&mut w, view.tim_rc[0], view.tim_khz[0]);
    w.push(" d");
    w.dec(u64::from(FW_HDMI1));
    w.push("=");
    push_rc_khz(&mut w, view.tim_rc[1], view.tim_khz[1]);
    w.copy(dest)
}

fn push_rc_khz(w: &mut Buf, code: Option<u32>, khz: u32) {
    match code {
        None => w.push("n/a"),
        Some(code) => {
            w.hex8(code);
            w.push("/");
            w.dec(u64::from(khz));
        }
    }
}

fn write_size(view: &ReprobeView, dest: &mut [u8; 80]) -> usize {
    let mut w = Buf::new();
    w.push("hdmi reprobe size=");
    push_rc(&mut w, view.size_rc);
    w.push(" ");
    if view.size_w == 0 && view.size_h == 0 {
        w.push("0x0");
    } else {
        w.dec(u64::from(view.size_w));
        w.push("x");
        w.dec(u64::from(view.size_h));
    }
    w.push(" rel=");
    push_rc(&mut w, view.rel_rc);
    w.copy(dest)
}

fn write_fb(view: &ReprobeView, dest: &mut [u8; 80]) -> usize {
    let long = fb_text(view, true);
    if long.n <= 80 {
        return long.copy(dest);
    }
    fb_text(view, false).copy(dest)
}

fn fb_text(view: &ReprobeView, full: bool) -> Buf {
    let mut w = Buf::new();
    w.push("hdmi reprobe fb=");
    push_rc(&mut w, view.fb_rc);
    w.push(" w=");
    w.dec(u64::from(view.fb_w));
    w.push(" h=");
    w.dec(u64::from(view.fb_h));
    if full {
        w.push(" pitch=");
    } else {
        w.push(" p=");
    }
    w.dec(u64::from(view.pitch));
    if full {
        w.push(" addr=");
    } else {
        w.push(" a=");
    }
    w.hex8(view.addr);
    w
}

fn push_rc(w: &mut Buf, code: Option<u32>) {
    match code {
        Some(code) => w.hex8(code),
        None => w.push("n/a"),
    }
}

struct Buf {
    data: [u8; 96],
    n: usize,
}

impl Buf {
    fn new() -> Self {
        Self {
            data: [0; 96],
            n: 0,
        }
    }

    fn push(&mut self, text: &str) {
        self.n = minfmt::push_bytes(&mut self.data, self.n, text.as_bytes());
    }

    fn dec(&mut self, value: u64) {
        self.n = minfmt::push_dec(&mut self.data, self.n, value);
    }

    fn hex8(&mut self, value: u32) {
        self.n = minfmt::push_hex(&mut self.data, self.n, u64::from(value), 8);
    }

    fn hex2(&mut self, value: u8) {
        self.n = minfmt::push_hex(&mut self.data, self.n, u64::from(value), 2);
    }

    fn copy(self, dest: &mut [u8; 80]) -> usize {
        let n = self.n.min(dest.len());
        dest[..n].copy_from_slice(&self.data[..n]);
        n
    }
}

/// Running hot-plug tally. No MMIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HpdTrack {
    pub consecutive: u8,
    pub rose: bool,
}

impl HpdTrack {
    pub const fn new() -> Self {
        Self {
            consecutive: 0,
            rose: false,
        }
    }
}

/// One sample of the warm-handover HPD wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HpdWaitView {
    pub elapsed_ms: u64,
    pub rose: bool,
    /// `consecutive` reached [`HPD_STABLE_SAMPLES`].
    pub stable: bool,
    pub timed_out: bool,
    /// Stable enough for `stop_after`, or the budget is spent.
    pub stop: bool,
}

/// `true` when the next `HDMI_HOTPLUG` sample is due.
/// `last_ms == None` is the first sample and does not wait.
pub fn hpd_sample_due(last_ms: Option<u64>, now_ms: u64) -> bool {
    match last_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= HPD_STABLE_GAP_MS,
    }
}

/// Fold one hot-plug sample into `track`.
///
/// `connected` is `HDMI_HOTPLUG` bit 0 (low or high alias). `elapsed_ms`
/// is milliseconds since the first sample. `stop_after` is 3 on the
/// re-bring-up path and 1 on the legacy warm path. A stable sample wins
/// over a budget that expires on the same read.
pub fn hpd_on_sample(
    mut track: HpdTrack,
    connected: bool,
    elapsed_ms: u64,
    budget_ms: u64,
    stop_after: u8,
) -> (HpdTrack, HpdWaitView) {
    if connected {
        track.rose = true;
        track.consecutive = track.consecutive.saturating_add(1);
    } else {
        track.consecutive = 0;
    }
    let stable = track.consecutive >= HPD_STABLE_SAMPLES;
    let reached = stop_after > 0 && track.consecutive >= stop_after;
    let timed_out = !reached && elapsed_ms >= budget_ms;
    let view = HpdWaitView {
        elapsed_ms,
        rose: track.rose,
        stable,
        timed_out,
        stop: reached || timed_out,
    };
    (track, view)
}

/// `/status` `hdmi_state` word when no console was programmed.
pub const HDMI_STATE_NONE: u32 = 0;
/// `/status` `hdmi_state` word when the console is scanning.
pub const HDMI_STATE_UP: u32 = 1;

/// Main-loop cadence for post-boot hot-plug samples. Slow enough that
/// DNS, HTTP, EMMC, and the watchdog keep their turns.
pub const POST_HPD_POLL_MS: u64 = 1_000;
/// First delay after a failed post-boot bring-up.
pub const POST_BACKOFF_MIN_MS: u64 = 2_000;
/// Cap on that delay so a bad cable cannot tight-loop the mailbox.
pub const POST_BACKOFF_MAX_MS: u64 = 30_000;

/// Where the post-boot watcher is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostPhase {
    /// Not watching. Boot HDMI is still running, or recovery is off.
    Idle,
    /// Sampling hot-plug until it stays high.
    Watch,
    /// A native apply ran. The late scaler sample decides success.
    InFlight,
    /// The console came up after boot.
    Up,
}

/// Post-boot HPD recovery. No MMIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PostBoot {
    pub phase: PostPhase,
    pub consecutive: u8,
    pub last_sample_ms: u64,
    pub sampled: bool,
    pub retry_at_ms: u64,
    pub backoff_ms: u64,
    pub recoveries: u32,
    pub hdmi_state: u32,
}

impl PostBoot {
    pub const fn idle() -> Self {
        Self {
            phase: PostPhase::Idle,
            consecutive: 0,
            last_sample_ms: 0,
            sampled: false,
            retry_at_ms: 0,
            backoff_ms: 0,
            recoveries: 0,
            hdmi_state: HDMI_STATE_NONE,
        }
    }

    const fn watching() -> Self {
        Self {
            phase: PostPhase::Watch,
            consecutive: 0,
            last_sample_ms: 0,
            sampled: false,
            retry_at_ms: 0,
            backoff_ms: 0,
            recoveries: 0,
            hdmi_state: HDMI_STATE_NONE,
        }
    }
}

/// What the main loop should do after one post-boot step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostAction {
    None,
    /// Hot-plug is stable and the retry delay has passed. Run native bring-up.
    Attempt,
}

/// Arm only on Pi 4, after boot HDMI is finished, when the console is
/// still `none` and `display.hdmi_warm_native` is not 0. A warm HPD wait
/// or a pending late scan is not finished yet.
pub fn post_boot_should_arm(
    pi4: bool,
    hdmi_state: u32,
    warm_native: u8,
    boot_hdmi_busy: bool,
) -> bool {
    pi4 && !boot_hdmi_busy && hdmi_state == HDMI_STATE_NONE && warm_native != 0
}

/// Start watching when [`post_boot_should_arm`] is true.
pub fn post_boot_arm(
    pi4: bool,
    hdmi_state: u32,
    warm_native: u8,
    boot_hdmi_busy: bool,
) -> Option<PostBoot> {
    if post_boot_should_arm(pi4, hdmi_state, warm_native, boot_hdmi_busy) {
        Some(PostBoot::watching())
    } else {
        None
    }
}

/// `true` when the next post-boot `HDMI_HOTPLUG` sample is due.
pub fn post_sample_due(sampled: bool, last_ms: u64, now_ms: u64) -> bool {
    if !sampled {
        true
    } else {
        now_ms.saturating_sub(last_ms) >= POST_HPD_POLL_MS
    }
}

/// Next retry delay. The first failure waits [`POST_BACKOFF_MIN_MS`].
pub fn post_next_backoff(current_ms: u64) -> u64 {
    if current_ms == 0 {
        POST_BACKOFF_MIN_MS
    } else {
        current_ms.saturating_mul(2).min(POST_BACKOFF_MAX_MS)
    }
}

/// One main-loop step. `connected` is ignored unless a sample is due.
/// Key 2 is the only value that can modeset, so a stable high with
/// `warm_native != 2` does not attempt. `late_pending` is the 500 ms
/// scaler sample after a key-2 apply. `ready` is the painting console:
/// a successful apply sets it before the late scan stores `HDMI_UP`.
pub fn post_boot_step(
    mut state: PostBoot,
    now_ms: u64,
    connected: bool,
    hdmi_state: u32,
    late_pending: bool,
    warm_native: u8,
    ready: bool,
) -> (PostBoot, PostAction) {
    state.hdmi_state = hdmi_state;
    match state.phase {
        PostPhase::Idle | PostPhase::Up => (state, PostAction::None),
        PostPhase::InFlight => {
            if late_pending {
                return (state, PostAction::None);
            }
            if hdmi_state == HDMI_STATE_UP || ready {
                state.phase = PostPhase::Up;
                state.recoveries = state.recoveries.saturating_add(1);
                state.consecutive = 0;
                return (state, PostAction::None);
            }
            fail_post_boot(state, now_ms)
        }
        PostPhase::Watch => {
            if hdmi_state == HDMI_STATE_UP {
                state.phase = PostPhase::Up;
                return (state, PostAction::None);
            }
            if hdmi_state != HDMI_STATE_NONE {
                state.phase = PostPhase::Idle;
                return (state, PostAction::None);
            }
            if !post_sample_due(state.sampled, state.last_sample_ms, now_ms) {
                return (state, PostAction::None);
            }
            state.sampled = true;
            state.last_sample_ms = now_ms;
            if connected {
                state.consecutive = state.consecutive.saturating_add(1);
            } else {
                state.consecutive = 0;
            }
            let stable = state.consecutive >= HPD_STABLE_SAMPLES;
            if stable && warm_native == 2 && now_ms >= state.retry_at_ms {
                state.phase = PostPhase::InFlight;
                state.consecutive = 0;
                return (state, PostAction::Attempt);
            }
            (state, PostAction::None)
        }
    }
}

fn fail_post_boot(mut state: PostBoot, now_ms: u64) -> (PostBoot, PostAction) {
    state.backoff_ms = post_next_backoff(state.backoff_ms);
    state.retry_at_ms = now_ms.saturating_add(state.backoff_ms);
    state.consecutive = 0;
    state.phase = PostPhase::Watch;
    state.hdmi_state = HDMI_STATE_NONE;
    (state, PostAction::None)
}

#[cfg(test)]
mod handover_tests {
    use super::*;

    fn regs(pwr0: u32, pwr1: u32, vid: u32, pv2: u32, pv4: u32) -> HandoverRegs {
        HandoverRegs {
            pwr0,
            pwr1,
            vid,
            pv2,
            pv4,
        }
    }

    #[test]
    fn firmware_warm_handover() {
        assert!(warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0, 0)));
    }

    #[test]
    fn cold_boot_picture_is_not_handover() {
        assert!(!warm_handover(regs(0x400, 0x400, 0x1818_0000, 1, 0)));
        assert!(!warm_handover(regs(0x400, 0x10, 0x1818_0000, 0, 1)));
    }

    #[test]
    fn power_word_alone_is_not_handover() {
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x1818_0000, 0, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x400, 0x001c_0000, 0, 0)));
        assert!(!warm_handover(regs(0x400, 0x7ff, 0x001c_0000, 0, 0)));
    }

    #[test]
    fn live_pixelvalve_is_not_handover() {
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 1, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0, 1)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0x11, 0)));
    }

    #[test]
    fn faulting_read_is_not_handover() {
        assert!(!warm_handover(regs(REG_MISS, 0x7ff, 0x001c_0000, 0, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, REG_MISS, 0, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, REG_MISS, 0)));
        assert!(!warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0, REG_MISS)));
    }

    #[test]
    fn other_control_bits_still_count_as_off() {
        assert!(warm_handover(regs(0x7ff, 0x7ff, 0x001c_0000, 0x10, 0x20)));
    }

    #[test]
    fn warm_stability_is_three_reads_a_tenth_apart() {
        assert_eq!(HPD_STABLE_SAMPLES, 3);
        assert_eq!(HPD_STABLE_GAP_MS, 100);
        assert!(u64::from(HPD_STABLE_SAMPLES - 1) * HPD_STABLE_GAP_MS < 15_000);
    }

    #[test]
    fn sample_gap_rejects_a_burst() {
        assert!(hpd_sample_due(None, 0));
        assert!(!hpd_sample_due(Some(0), 99));
        assert!(hpd_sample_due(Some(0), 100));
        assert!(hpd_sample_due(Some(1_000), 1_100));
    }

    #[test]
    fn three_highs_stop_stable_before_the_budget() {
        let mut track = HpdTrack::new();
        let mut view = hpd_view_blank();
        for elapsed in [0, 100, 200] {
            let (next, step) = hpd_on_sample(track, true, elapsed, 15_000, HPD_STABLE_SAMPLES);
            track = next;
            view = step;
            if elapsed < 200 {
                assert!(!step.stop);
            }
        }
        assert!(view.stop);
        assert!(view.stable);
        assert!(view.rose);
        assert!(!view.timed_out);
        assert_eq!(view.elapsed_ms, 200);
        assert_eq!(
            hpd_wait_debug(view.elapsed_ms, view.rose, view.stable),
            "hdmi hpd wait=200 rose=1 stable=1"
        );
    }

    #[test]
    fn flap_resets_the_run_of_highs() {
        let mut track = HpdTrack::new();
        let samples = [
            (0, true),
            (100, true),
            (200, false),
            (300, true),
            (400, true),
            (500, true),
        ];
        let mut view = hpd_view_blank();
        for (elapsed, on) in samples {
            let (next, step) = hpd_on_sample(track, on, elapsed, 15_000, HPD_STABLE_SAMPLES);
            track = next;
            view = step;
            if elapsed < 500 {
                assert!(!step.stop, "elapsed {elapsed}");
                assert!(!step.stable);
            }
        }
        assert!(view.stop);
        assert!(view.stable);
        assert!(view.rose);
        assert!(!view.timed_out);
        assert_eq!(view.elapsed_ms, 500);
    }

    #[test]
    fn warm_budget_is_not_capped_at_the_cold_wait() {
        let (_track, early) = hpd_on_sample(
            HpdTrack::new(),
            false,
            HPD_COLD_WAIT_MS,
            15_000,
            HPD_STABLE_SAMPLES,
        );
        assert!(!early.stop);
        assert!(!early.timed_out);
        let (_track, late) =
            hpd_on_sample(HpdTrack::new(), false, 15_000, 15_000, HPD_STABLE_SAMPLES);
        assert!(late.stop);
        assert!(late.timed_out);
        assert!(!late.rose);
        assert!(!late.stable);
        assert_eq!(
            hpd_wait_debug(late.elapsed_ms, late.rose, late.stable),
            "hdmi hpd wait=15000 rose=0 stable=0"
        );
    }

    #[test]
    fn a_single_high_then_the_budget_is_not_stable() {
        let (track, first) = hpd_on_sample(HpdTrack::new(), true, 0, 15_000, HPD_STABLE_SAMPLES);
        assert!(!first.stop);
        assert!(first.rose);
        assert_eq!(track.consecutive, 1);
        let (_track, view) = hpd_on_sample(track, false, 15_000, 15_000, HPD_STABLE_SAMPLES);
        assert!(view.timed_out);
        assert!(view.rose);
        assert!(!view.stable);
        assert_eq!(view.elapsed_ms, 15_000);
    }

    #[test]
    fn legacy_stops_on_the_first_high_without_calling_it_stable() {
        let (track, view) = hpd_on_sample(HpdTrack::new(), true, 80, 15_000, 1);
        assert!(view.stop);
        assert!(view.rose);
        assert!(!view.stable);
        assert!(!view.timed_out);
        assert_eq!(track.consecutive, 1);
        assert_eq!(
            hpd_wait_debug(view.elapsed_ms, view.rose, view.stable),
            "hdmi hpd wait=80 rose=1 stable=0"
        );
    }

    #[test]
    fn stable_sample_wins_when_the_budget_expires_together() {
        let mut track = HpdTrack::new();
        let (next, _) = hpd_on_sample(track, true, 0, 200, HPD_STABLE_SAMPLES);
        track = next;
        let (next, _) = hpd_on_sample(track, true, 100, 200, HPD_STABLE_SAMPLES);
        let (_track, view) = hpd_on_sample(next, true, 200, 200, HPD_STABLE_SAMPLES);
        assert!(view.stop);
        assert!(view.stable);
        assert!(!view.timed_out);
    }

    #[test]
    fn debug_lines_fit_the_logger_cap() {
        let wait = hpd_wait_debug(30_000, false, false);
        let pixel = format!("hdmi pixel hz={} fallback=1", u64::MAX);
        assert!(wait.len() <= 80);
        assert!(pixel.len() <= 80);
        assert_eq!(wait, "hdmi hpd wait=30000 rose=0 stable=0");
    }

    #[test]
    fn fw_reprobe_runs_only_when_rebringup_is_off() {
        assert_eq!(warm_path(false, 0), WarmPath::Legacy);
        assert_eq!(warm_path(false, 3), WarmPath::Legacy);
        assert_eq!(warm_path(false, 9), WarmPath::Legacy);
        assert_eq!(
            warm_path(false, FW_REPROBE_ALLOC),
            WarmPath::Firmware {
                mode: FW_REPROBE_ALLOC
            }
        );
        assert_eq!(
            warm_path(false, FW_REPROBE_POWER),
            WarmPath::Firmware {
                mode: FW_REPROBE_POWER
            }
        );
        assert_eq!(warm_path(true, 0), WarmPath::Rebringup);
        assert_eq!(warm_path(true, FW_REPROBE_ALLOC), WarmPath::Rebringup);
        assert_eq!(warm_path(true, FW_REPROBE_POWER), WarmPath::Rebringup);
        assert_eq!(fw_mode_of(WarmPath::Legacy), 0);
        assert_eq!(fw_mode_of(WarmPath::Rebringup), 0);
        assert_eq!(
            fw_mode_of(WarmPath::Firmware {
                mode: FW_REPROBE_POWER
            }),
            2
        );
    }

    #[test]
    fn fw_reprobe_waits_for_three_highs_and_does_not_reset() {
        let fw = WarmPath::Firmware {
            mode: FW_REPROBE_ALLOC,
        };
        assert_eq!(warm_stop_after(WarmPath::Legacy), 1);
        assert_eq!(warm_stop_after(WarmPath::Rebringup), HPD_STABLE_SAMPLES);
        assert_eq!(warm_stop_after(fw), HPD_STABLE_SAMPLES);
        assert_eq!(warm_stop_samples(WarmPath::Legacy, false), 1);
        assert_eq!(
            warm_stop_samples(WarmPath::Legacy, true),
            HPD_STABLE_SAMPLES
        );
        assert_eq!(
            warm_stop_samples(WarmPath::Rebringup, true),
            HPD_STABLE_SAMPLES
        );
        assert_eq!(warm_stop_samples(fw, false), HPD_STABLE_SAMPLES);
        assert!(warm_resets_phy(WarmPath::Legacy));
        assert!(!warm_resets_phy(WarmPath::Rebringup));
        assert!(!warm_resets_phy(fw));
        assert_eq!(FW_POWER_SETTLE_MS, 500);
    }

    #[test]
    fn unstable_fw_reprobe_falls_back_and_stable_does_not() {
        let alloc = WarmPath::Firmware {
            mode: FW_REPROBE_ALLOC,
        };
        let power = WarmPath::Firmware {
            mode: FW_REPROBE_POWER,
        };
        assert_eq!(warm_after(alloc, false), WarmAfter::LegacyFallback);
        assert_eq!(warm_after(power, false), WarmAfter::LegacyFallback);
        assert_eq!(
            warm_after(alloc, true),
            WarmAfter::Firmware { power_cycle: false }
        );
        assert_eq!(
            warm_after(power, true),
            WarmAfter::Firmware { power_cycle: true }
        );
        assert_eq!(warm_after(WarmPath::Legacy, true), WarmAfter::Legacy);
        assert_eq!(warm_after(WarmPath::Legacy, false), WarmAfter::Legacy);
        assert_eq!(warm_after(WarmPath::Rebringup, false), WarmAfter::Rebringup);
        assert_eq!(warm_after(WarmPath::Rebringup, true), WarmAfter::Rebringup);
    }

    #[test]
    fn power_targets_follow_the_hot_port() {
        assert_eq!(
            displays_to_power(true, false),
            PowerTargets {
                ids: [FW_HDMI0, 0],
                count: 1
            }
        );
        assert_eq!(
            displays_to_power(false, true),
            PowerTargets {
                ids: [FW_HDMI1, 0],
                count: 1
            }
        );
        assert_eq!(
            displays_to_power(true, true),
            PowerTargets {
                ids: [FW_HDMI0, FW_HDMI1],
                count: 2
            }
        );
        assert_eq!(
            displays_to_power(false, false),
            PowerTargets {
                ids: [FW_HDMI0, FW_HDMI1],
                count: 2
            }
        );
        assert_eq!(FW_HDMI0, 2);
        assert_eq!(FW_HDMI1, 7);
    }

    #[test]
    fn phys_size_uses_the_current_size_window_or_the_default() {
        assert_eq!(
            fb_size_from_phys(true, 1824, 984),
            FbSize::Reported {
                width: 1824,
                height: 984
            }
        );
        assert_eq!(
            fb_size_from_phys(true, PHYS_W_MIN, PHYS_H_MIN),
            FbSize::Reported {
                width: PHYS_W_MIN,
                height: PHYS_H_MIN
            }
        );
        assert_eq!(
            fb_size_from_phys(true, PHYS_W_MAX, PHYS_H_MAX),
            FbSize::Reported {
                width: PHYS_W_MAX,
                height: PHYS_H_MAX
            }
        );
        assert_eq!(
            fb_size_from_phys(true, PHYS_W_MIN - 1, 480),
            FbSize::Default
        );
        assert_eq!(
            fb_size_from_phys(true, 640, PHYS_H_MIN - 1),
            FbSize::Default
        );
        assert_eq!(
            fb_size_from_phys(true, PHYS_W_MAX + 1, 720),
            FbSize::Default
        );
        assert_eq!(
            fb_size_from_phys(true, 1280, PHYS_H_MAX + 1),
            FbSize::Default
        );
        assert_eq!(fb_size_from_phys(true, 0, 0), FbSize::Default);
        assert_eq!(fb_size_from_phys(false, 1824, 984), FbSize::Default);
        assert!(!release_buffer(true, 0, 0));
        assert!(!release_buffer(false, 1824, 984));
        assert!(release_buffer(true, 1824, 984));
        assert!(release_buffer(true, 1, 0));
    }

    #[test]
    fn skipped_reprobe_line_names_every_field_and_fits() {
        let view = ReprobeView::skipped(FW_REPROBE_ALLOC);
        let (n, lines) = lines_of(&view);
        assert_eq!(n, 1);
        assert_eq!(
            text(&lines[0]),
            "hdmi reprobe mode=1 run=0 pwr=n/a edid=n/a fb=n/a w=0 h=0 pitch=0 addr=0"
        );
        assert!(text(&lines[0]).len() <= 80);
        assert!(text(&lines[1]).is_empty());
    }

    #[test]
    fn reprobe_record_keeps_every_mailbox_code_under_80() {
        let mut view = ReprobeView::skipped(FW_REPROBE_POWER);
        view.run = true;
        view.pwr_n = 2;
        view.pwr_id = [FW_HDMI0, FW_HDMI1];
        view.pwr_off = [0x8000_0000, 0x8000_0001];
        view.pwr_on = [0x8000_0000, 0];
        view.edid_n = 1;
        view.edid_id = [FW_HDMI1, 0];
        view.edid_rc = [Some(0x8000_0000), None];
        view.edid[0] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
        view.edid_len = [8, 0];
        view.tim_rc = [Some(0x8000_0000), Some(0x8000_0001)];
        view.tim_khz = [148_500, 0];
        view.size_rc = Some(0x8000_0000);
        view.rel_rc = None;
        view.fb_rc = Some(0x8000_0000);
        view.fb_w = 1280;
        view.fb_h = 720;
        view.pitch = 5120;
        view.addr = 0x3e00_0000;
        let (n, lines) = lines_of(&view);
        assert_eq!(n, 5);
        let joined = join(&lines, n);
        for code in ["80000000", "80000001", "00000000"] {
            assert!(joined.contains(code), "{code} missing in {joined}");
        }
        assert!(joined.contains("edid d7=80000000/00ffffffffffff00"));
        assert!(joined.contains("pwr=2:80000000/80000000,7:80000001/00000000"));
        assert!(joined.contains("tim d2=80000000/148500 d7=80000001/0"));
        assert!(joined.contains("size=80000000 0x0 rel=n/a"));
        assert!(joined.contains("fb=80000000 w=1280 h=720 pitch=5120 addr=3e000000"));
        for line in &lines[..n] {
            assert!(text(line).len() <= 80, "{}", text(line));
        }
    }

    #[test]
    fn edid_line_names_each_display_displays_to_power_would_query() {
        let bytes = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
        let mut hdmi0 = ReprobeView::skipped(FW_REPROBE_ALLOC);
        hdmi0.run = true;
        hdmi0.edid_n = 1;
        hdmi0.edid_id = [FW_HDMI0, 0];
        hdmi0.edid_rc = [Some(0x8000_0000), None];
        hdmi0.edid[0] = bytes;
        hdmi0.edid_len = [8, 0];
        let (_n, lines) = lines_of(&hdmi0);
        assert_eq!(
            text(&lines[1]),
            "hdmi reprobe edid d2=80000000/00ffffffffffff00"
        );
        assert!(text(&lines[1]).len() <= 80);

        let mut both = hdmi0;
        both.edid_n = 2;
        both.edid_id = [FW_HDMI0, FW_HDMI1];
        both.edid_rc = [Some(0x8000_0000), Some(0x8000_0001)];
        both.edid[1] = bytes;
        both.edid_len = [8, 8];
        let (_n, lines) = lines_of(&both);
        let edid = text(&lines[1]);
        assert_eq!(
            edid,
            "hdmi reprobe edid d2=80000000/00ffffffffffff00 d7=80000001/00ffffffffffff00"
        );
        assert!(edid.len() <= 80, "{edid} len {}", edid.len());
    }

    #[test]
    fn huge_framebuffer_line_still_fits() {
        let mut view = ReprobeView::skipped(1);
        view.run = true;
        view.fb_rc = Some(u32::MAX);
        view.fb_w = u32::MAX;
        view.fb_h = u32::MAX;
        view.pitch = u32::MAX;
        view.addr = u32::MAX;
        view.tim_rc = [Some(u32::MAX), Some(u32::MAX)];
        view.tim_khz = [u32::MAX, u32::MAX];
        view.size_rc = Some(u32::MAX);
        view.size_w = u32::MAX;
        view.size_h = u32::MAX;
        view.rel_rc = Some(u32::MAX);
        let (n, lines) = lines_of(&view);
        assert!(n >= 4);
        for line in &lines[..n] {
            let text = text(line);
            assert!(text.len() <= 80, "{text} len {}", text.len());
        }
        let fb = text(&lines[4]);
        assert!(fb.contains("p="));
        assert!(fb.contains("a=ffffffff"));
        assert!(!fb.contains("pitch="));
    }

    fn lines_of(view: &ReprobeView) -> (usize, [[u8; 80]; REPROBE_LINES]) {
        let mut lines = [[0u8; 80]; REPROBE_LINES];
        let lens = format_reprobe(view, &mut lines);
        let mut n = 0;
        while n < REPROBE_LINES && lens[n] != 0 {
            lines[n][lens[n]..].fill(0);
            n += 1;
        }
        (n, lines)
    }

    fn text(line: &[u8; 80]) -> &str {
        let n = line
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(line.len());
        core::str::from_utf8(&line[..n]).unwrap()
    }

    fn join(lines: &[[u8; 80]; REPROBE_LINES], n: usize) -> String {
        let mut out = String::new();
        let mut i = 0;
        while i < n {
            out.push_str(text(&lines[i]));
            out.push('\n');
            i += 1;
        }
        out
    }

    fn hpd_view_blank() -> HpdWaitView {
        HpdWaitView {
            elapsed_ms: 0,
            rose: false,
            stable: false,
            timed_out: false,
            stop: false,
        }
    }

    fn hpd_wait_debug(elapsed_ms: u64, rose: bool, stable: bool) -> String {
        format!(
            "hdmi hpd wait={elapsed_ms} rose={} stable={}",
            u8::from(rose),
            u8::from(stable)
        )
    }
}

#[cfg(test)]
mod post_boot_tests {
    use super::*;

    fn step(
        state: PostBoot,
        now_ms: u64,
        connected: bool,
        hdmi_state: u32,
        late_pending: bool,
        warm_native: u8,
    ) -> (PostBoot, PostAction) {
        post_boot_step(
            state,
            now_ms,
            connected,
            hdmi_state,
            late_pending,
            warm_native,
            false,
        )
    }

    fn watch() -> PostBoot {
        post_boot_arm(true, HDMI_STATE_NONE, 2, false).expect("armed")
    }

    fn highs(mut state: PostBoot, start_ms: u64) -> (PostBoot, PostAction) {
        let mut action = PostAction::None;
        for i in 0..HPD_STABLE_SAMPLES {
            let now = start_ms + u64::from(i) * POST_HPD_POLL_MS;
            let (next, step_action) = step(state, now, true, HDMI_STATE_NONE, false, 2);
            state = next;
            action = step_action;
            if i + 1 < HPD_STABLE_SAMPLES {
                assert_eq!(step_action, PostAction::None);
                assert_eq!(state.phase, PostPhase::Watch);
            }
        }
        (state, action)
    }

    #[test]
    fn arms_only_on_pi4_none_with_native_after_boot_hdmi() {
        assert!(post_boot_should_arm(true, HDMI_STATE_NONE, 1, false));
        assert!(post_boot_should_arm(true, HDMI_STATE_NONE, 2, false));
        assert!(!post_boot_should_arm(false, HDMI_STATE_NONE, 2, false));
        assert!(!post_boot_should_arm(true, HDMI_STATE_UP, 2, false));
        assert!(!post_boot_should_arm(true, HDMI_STATE_NONE, 0, false));
        assert!(!post_boot_should_arm(true, HDMI_STATE_NONE, 2, true));
        assert_eq!(
            post_boot_arm(true, HDMI_STATE_NONE, 2, false)
                .unwrap()
                .phase,
            PostPhase::Watch
        );
        assert!(post_boot_arm(false, HDMI_STATE_NONE, 2, false).is_none());
        assert!(post_boot_arm(true, HDMI_STATE_UP, 2, false).is_none());
        assert!(post_boot_arm(true, HDMI_STATE_NONE, 0, false).is_none());
        assert!(post_boot_arm(true, HDMI_STATE_NONE, 2, true).is_none());
    }

    #[test]
    fn idle_and_up_do_nothing() {
        let (idle, action) = step(PostBoot::idle(), 0, true, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(idle.phase, PostPhase::Idle);
        let mut up = watch();
        up.phase = PostPhase::Up;
        up.hdmi_state = HDMI_STATE_UP;
        up.recoveries = 1;
        let (next, action) = step(up, 5_000, true, HDMI_STATE_UP, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(next.phase, PostPhase::Up);
        assert_eq!(next.recoveries, 1);
    }

    #[test]
    fn samples_wait_the_slow_cadence() {
        assert_eq!(POST_HPD_POLL_MS, 1_000);
        assert!(post_sample_due(false, 0, 0));
        assert!(!post_sample_due(true, 0, 999));
        assert!(post_sample_due(true, 0, 1_000));
        let (state, action) = step(watch(), 0, true, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.consecutive, 1);
        let (state, action) = step(state, 999, true, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.consecutive, 1);
        let (state, action) = step(state, 1_000, true, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.consecutive, 2);
    }

    #[test]
    fn three_highs_attempt_native_bring_up() {
        let (state, action) = highs(watch(), 0);
        assert_eq!(action, PostAction::Attempt);
        assert_eq!(state.phase, PostPhase::InFlight);
        assert_eq!(state.recoveries, 0);
        assert_eq!(state.hdmi_state, HDMI_STATE_NONE);
    }

    #[test]
    fn a_low_resets_the_run_of_highs() {
        let (state, _) = step(watch(), 0, true, HDMI_STATE_NONE, false, 2);
        let (state, _) = step(state, 1_000, true, HDMI_STATE_NONE, false, 2);
        let (state, action) = step(state, 2_000, false, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.consecutive, 0);
        assert_eq!(state.phase, PostPhase::Watch);
        let (state, action) = highs(state, 3_000);
        assert_eq!(action, PostAction::Attempt);
        assert_eq!(state.phase, PostPhase::InFlight);
    }

    #[test]
    fn key_1_never_attempts_a_modeset() {
        let mut state = post_boot_arm(true, HDMI_STATE_NONE, 1, false).unwrap();
        for i in 0..6 {
            let now = (i as u64) * POST_HPD_POLL_MS;
            let (next, action) = step(state, now, true, HDMI_STATE_NONE, false, 1);
            state = next;
            assert_eq!(action, PostAction::None);
            assert_eq!(state.phase, PostPhase::Watch);
        }
        assert!(state.consecutive >= HPD_STABLE_SAMPLES);
        assert_eq!(state.recoveries, 0);
    }

    #[test]
    fn failed_bring_up_backs_off_and_does_not_retry_immediately() {
        let (state, action) = highs(watch(), 0);
        assert_eq!(action, PostAction::Attempt);
        let (state, action) = step(state, 2_000, true, HDMI_STATE_NONE, true, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::InFlight);
        let (state, action) = step(state, 2_500, true, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::Watch);
        assert_eq!(state.backoff_ms, POST_BACKOFF_MIN_MS);
        assert_eq!(state.retry_at_ms, 2_500 + POST_BACKOFF_MIN_MS);
        assert_eq!(state.recoveries, 0);
        let (state, action) = step(state, 3_500, true, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.consecutive, 1);
        assert_eq!(state.phase, PostPhase::Watch);
        let (state, action) = step(state, 4_500, false, HDMI_STATE_NONE, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.consecutive, 0);
        let (state, action) = highs(state, 5_500);
        assert_eq!(action, PostAction::Attempt);
        assert_eq!(state.phase, PostPhase::InFlight);
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        assert_eq!(post_next_backoff(0), POST_BACKOFF_MIN_MS);
        assert_eq!(post_next_backoff(POST_BACKOFF_MIN_MS), 4_000);
        assert_eq!(post_next_backoff(16_000), POST_BACKOFF_MAX_MS);
        assert_eq!(post_next_backoff(POST_BACKOFF_MAX_MS), POST_BACKOFF_MAX_MS);
        let mut state = watch();
        let mut now = 0u64;
        let mut expect = POST_BACKOFF_MIN_MS;
        for _ in 0..6 {
            let (next, action) = highs(state, now);
            assert_eq!(action, PostAction::Attempt);
            now += u64::from(HPD_STABLE_SAMPLES) * POST_HPD_POLL_MS;
            let (next, action) = step(next, now, true, HDMI_STATE_NONE, false, 2);
            assert_eq!(action, PostAction::None);
            assert_eq!(next.backoff_ms, expect);
            assert_eq!(next.retry_at_ms, now + expect);
            state = next;
            now = state.retry_at_ms;
            expect = post_next_backoff(expect);
        }
        assert_eq!(state.backoff_ms, POST_BACKOFF_MAX_MS);
    }

    #[test]
    fn late_scan_up_increments_recoveries_and_stops() {
        let (state, action) = highs(watch(), 0);
        assert_eq!(action, PostAction::Attempt);
        let (state, action) = step(state, 2_000, true, HDMI_STATE_NONE, true, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::InFlight);
        let (state, action) = step(state, 2_500, true, HDMI_STATE_UP, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::Up);
        assert_eq!(state.hdmi_state, HDMI_STATE_UP);
        assert_eq!(state.recoveries, 1);
        let (state, action) = step(state, 10_000, true, HDMI_STATE_UP, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.recoveries, 1);
        assert_eq!(state.phase, PostPhase::Up);
    }

    #[test]
    fn in_flight_ready_console_is_up_when_late_scan_misses() {
        let (state, action) = highs(watch(), 0);
        assert_eq!(action, PostAction::Attempt);
        assert_eq!(state.phase, PostPhase::InFlight);
        let (state, action) = post_boot_step(state, 2_500, true, HDMI_STATE_NONE, false, 2, true);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::Up);
        assert_eq!(state.recoveries, 1);
        assert_eq!(state.backoff_ms, 0);

        let (state, action) = highs(watch(), 0);
        assert_eq!(action, PostAction::Attempt);
        let (state, action) = post_boot_step(state, 2_500, true, HDMI_STATE_NONE, false, 2, false);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::Watch);
        assert_eq!(state.backoff_ms, POST_BACKOFF_MIN_MS);
        assert_eq!(state.recoveries, 0);
    }

    #[test]
    fn in_flight_ignores_hot_plug_until_the_late_scan() {
        let (state, _) = highs(watch(), 0);
        let sampled = state.sampled;
        let last = state.last_sample_ms;
        let (state, action) = step(state, 50_000, false, HDMI_STATE_NONE, true, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::InFlight);
        assert_eq!(state.sampled, sampled);
        assert_eq!(state.last_sample_ms, last);
        assert_eq!(state.recoveries, 0);
    }

    #[test]
    fn watch_stops_if_the_console_comes_up_another_way() {
        let (state, action) = step(watch(), 0, false, HDMI_STATE_UP, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::Up);
        assert_eq!(state.recoveries, 0);
        let (state, action) = step(watch(), 0, false, 2, false, 2);
        assert_eq!(action, PostAction::None);
        assert_eq!(state.phase, PostPhase::Idle);
    }
}
