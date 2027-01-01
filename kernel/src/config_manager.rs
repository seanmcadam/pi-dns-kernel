use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::net::NetworkMode;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

use config::{self, Value};

pub use config::apply::{
    BlockConfig, BlockList, DisplayConfig, DnsConfig, DnsRecord, MainConfig as Config,
    NetworkConfig, NtpConfig, RecordType, WatchdogConfig,
};

static CURRENT: Mutex<Option<Config>> = Mutex::new(None);
static BOARD_DETECT: AtomicBool = AtomicBool::new(true);
static LOG_MAX: AtomicU32 = AtomicU32::new(config::LOG_MIN_BYTES as u32);
static LOG_ARCHIVES: AtomicU32 = AtomicU32::new(3);
static LOG_CACHED: Mutex<[u8; 512]> = Mutex::new([0; 512]);
static LOG_CACHED_LEN: AtomicUsize = AtomicUsize::new(0);
/// 1 start, 2 stop, 3 stop then start. The poll loop consumes these.
static VNC_CMD: AtomicU8 = AtomicU8::new(0);
static HDMI_CMD: AtomicU8 = AtomicU8::new(0);
#[cfg(feature = "board-pi4")]
static HDMI_RESET: AtomicBool = AtomicBool::new(false);

fn publish(config: &Config) {
    let previous = CURRENT.lock().clone();
    crate::block_tab::set_allow(&config.block.allow);
    if let Some(old) = previous.as_ref() {
        let old_active = old.block.active_urls();
        let new_active = config.block.active_urls();
        let urls_changed = old_active != new_active;
        let enabled_changed = old.block.enabled != config.block.enabled;
        if urls_changed || enabled_changed {
            BLOCK_EPOCH.fetch_add(1, Ordering::Release);
            // `CURRENT` is not held. Deleting the cache takes `FS`.
            // Disabled lists stay on disk. Turning the feature off drops
            // every file, which is what `retire_url` does when `enabled`
            // is false.
            let old_urls = old.block.every_url();
            let new_urls = config.block.every_url();
            retire_block_caches(&old_urls, config.block.enabled, &new_urls, new_active.len());
            if blocklist::must_unload(config.block.enabled, new_active.len())
                && old.block.enabled
                && !old_active.is_empty()
            {
                crate::block_tab::unload();
            }
        }
    }
    BOARD_DETECT.store(config.board_detect, Ordering::Relaxed);
    NTP_TOKEN.store(ntp_hash(&config.ntp), Ordering::Relaxed);
    WATCHDOG_TOKEN.store(watchdog_hash(&config.watchdog), Ordering::Relaxed);
    #[cfg(feature = "board-pi4")]
    {
        HDMI_RESET.store(config.display.hdmi_reset, Ordering::Relaxed);
        HDMI_SKIP_PHY_POWERDOWN.store(config.display.hdmi_skip_phy_powerdown, Ordering::Relaxed);
        HDMI_WARM_REBOOT_MODE.store(config.display.hdmi_warm_reboot_mode, Ordering::Relaxed);
        HDMI_REBOOT_NOTIFY.store(config.display.hdmi_reboot_notify, Ordering::Relaxed);
        HDMI_WARM_REBRINGUP.store(config.display.hdmi_warm_rebringup, Ordering::Relaxed);
        HDMI_HPD_WAIT_MS.store(config.display.hdmi_hpd_wait_ms, Ordering::Relaxed);
        HDMI_WARM_FW_REPROBE.store(config.display.hdmi_warm_fw_reprobe, Ordering::Relaxed);
        HDMI_WARM_NATIVE.store(config.display.hdmi_warm_native, Ordering::Relaxed);
    }
}

static NTP_TOKEN: AtomicU64 = AtomicU64::new(0);
static WATCHDOG_TOKEN: AtomicU64 = AtomicU64::new(0);
/// Bumped when the set of enabled block URLs or the master switch changes.
/// The blocker publishes until it has applied this value. An allow-list
/// edit does not bump it, and neither does a note.
static BLOCK_EPOCH: AtomicU64 = AtomicU64::new(0);

pub struct NtpView {
    pub servers: [[u8; 64]; 4],
    pub lens: [u8; 4],
    pub ports: [u16; 4],
    pub ips: [[u8; 4]; 4],
    pub have_ip: [bool; 4],
    pub count: u8,
    pub interval_secs: u64,
    pub serve: bool,
    pub token: u64,
}

pub fn ntp_view() -> NtpView {
    let current = CURRENT.lock();
    let ntp = current.as_ref().map(|config| &config.ntp);
    let mut view = NtpView {
        servers: [[0; 64]; 4],
        lens: [0; 4],
        ports: [123; 4],
        ips: [[0; 4]; 4],
        have_ip: [false; 4],
        count: 0,
        interval_secs: config::NTP_INTERVAL_DEFAULT,
        serve: true,
        token: NTP_TOKEN.load(Ordering::Relaxed),
    };
    let Some(ntp) = ntp else {
        return view;
    };
    view.interval_secs = ntp.interval_secs;
    view.serve = ntp.serve;
    view.token = ntp_hash(ntp);
    for server in &ntp.servers {
        if view.count as usize >= view.servers.len() {
            break;
        }
        let Some((host, port, ip)) = config::ntp_server_parts(server) else {
            continue;
        };
        let index = view.count as usize;
        let bytes = host.as_bytes();
        let n = bytes.len().min(view.servers[index].len());
        view.servers[index][..n].copy_from_slice(&bytes[..n]);
        view.lens[index] = n as u8;
        view.ports[index] = port;
        if let Some(ip) = ip {
            view.ips[index] = ip;
            view.have_ip[index] = true;
        }
        view.count += 1;
    }
    view
}

pub fn copy_resolvers(out: &mut [[u8; 4]]) -> usize {
    let current = CURRENT.lock();
    let Some(config) = current.as_ref() else {
        return 0;
    };
    let mut nout = 0;
    let mut seen = [[0u8; 4]; 8];
    let mut nseen = 0usize;
    let lease = LEASE_IP.load(Ordering::Relaxed).to_be_bytes();
    let mut index = 0;
    while index < DHCP_DNS.len() && nout < out.len() {
        let raw = DHCP_DNS[index].load(Ordering::Relaxed);
        index += 1;
        if raw == 0 {
            continue;
        }
        let ip = raw.to_be_bytes();
        if crate::dhcp_rx::omit_slirp_dns(ip, lease) || seen[..nseen].contains(&ip) {
            continue;
        }
        out[nout] = ip;
        nout += 1;
        if nseen < seen.len() {
            seen[nseen] = ip;
            nseen += 1;
        }
    }
    for ip in &config.dns.upstreams {
        if nout >= out.len() {
            break;
        }
        if crate::dhcp_rx::omit_slirp_dns(*ip, lease) || seen[..nseen].contains(ip) {
            continue;
        }
        out[nout] = *ip;
        nout += 1;
        if nseen < seen.len() {
            seen[nseen] = *ip;
            nseen += 1;
        }
    }
    nout
}

pub struct WatchdogView {
    pub enabled: bool,
    pub target: [u8; 4],
    pub interval_secs: u64,
    pub timeout_secs: u64,
    pub boot_grace_secs: u64,
    pub token: u64,
}

pub fn watchdog_view() -> WatchdogView {
    let current = CURRENT.lock();
    let watchdog = current.as_ref().map(|config| &config.watchdog);
    let mut view = WatchdogView {
        enabled: false,
        target: [0; 4],
        interval_secs: config::watchdog::INTERVAL_DEFAULT,
        timeout_secs: config::watchdog::TIMEOUT_DEFAULT,
        boot_grace_secs: config::watchdog::GRACE_DEFAULT,
        token: WATCHDOG_TOKEN.load(Ordering::Relaxed),
    };
    let Some(watchdog) = watchdog else {
        return view;
    };
    view.enabled = watchdog.enabled;
    view.interval_secs = watchdog.interval_secs;
    view.timeout_secs = watchdog.timeout_secs;
    view.boot_grace_secs = watchdog.boot_grace_secs;
    view.token = watchdog_hash(watchdog);
    if let Some(ip) = config::ipv4(&watchdog.target) {
        view.target = ip;
    }
    view
}

fn watchdog_hash(watchdog: &WatchdogConfig) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash ^= u64::from(watchdog.enabled);
    hash = hash.wrapping_mul(0x100_0000_01b3);
    for byte in watchdog.target.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    for value in [
        watchdog.interval_secs,
        watchdog.timeout_secs,
        watchdog.boot_grace_secs,
    ] {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    hash
}

fn ntp_hash(ntp: &NtpConfig) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for server in &ntp.servers {
        for byte in server.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    for byte in ntp.interval_secs.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash ^= u64::from(ntp.serve);
    hash
}

/// `board.detect` from JSON. Missing means the build still reads the revision.
pub fn board_detect() -> bool {
    BOARD_DETECT.load(Ordering::Relaxed)
}

/// `display.hdmi_reset` from the loaded JSON. Missing means off.
#[cfg(feature = "board-pi4")]
pub fn hdmi_reset() -> bool {
    HDMI_RESET.load(Ordering::Relaxed)
}

#[cfg(feature = "board-pi4")]
static HDMI_SKIP_PHY_POWERDOWN: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "board-pi4")]
static HDMI_WARM_REBOOT_MODE: AtomicU8 = AtomicU8::new(0);
#[cfg(feature = "board-pi4")]
static HDMI_REBOOT_NOTIFY: AtomicBool = AtomicBool::new(true);

/// `display.hdmi_skip_phy_powerdown` from the loaded JSON. Missing means off.
#[cfg(feature = "board-pi4")]
pub fn hdmi_skip_phy_powerdown() -> bool {
    HDMI_SKIP_PHY_POWERDOWN.load(Ordering::Relaxed)
}

/// `display.hdmi_warm_reboot_mode` from the loaded JSON. Missing means 0 (current behavior).
/// 0 = current, 1 = linux (blank, stop pixelvalve, PHY 0xf/0x400), 2 = untouched.
#[cfg(feature = "board-pi4")]
pub fn hdmi_warm_reboot_mode() -> u8 {
    HDMI_WARM_REBOOT_MODE.load(Ordering::Relaxed)
}

/// `display.hdmi_reboot_notify` from the loaded JSON. Missing means true (send notify).
/// When false, prepare_reboot skips RPI_FIRMWARE_NOTIFY_REBOOT and goes straight to watchdog.
#[cfg(feature = "board-pi4")]
pub fn hdmi_reboot_notify() -> bool {
    HDMI_REBOOT_NOTIFY.load(Ordering::Relaxed)
}

#[cfg(feature = "board-pi4")]
static HDMI_WARM_REBRINGUP: AtomicBool = AtomicBool::new(false);

/// `display.hdmi_warm_rebringup` from the loaded JSON. Missing means off.
#[cfg(feature = "board-pi4")]
pub fn hdmi_warm_rebringup() -> bool {
    HDMI_WARM_REBRINGUP.load(Ordering::Relaxed)
}

#[cfg(feature = "board-pi4")]
static HDMI_HPD_WAIT_MS: AtomicU64 = AtomicU64::new(config::HDMI_HPD_WAIT_DEFAULT_MS);

/// `display.hdmi_hpd_wait_ms` from the loaded JSON, clamped to 500..=30000.
/// Missing means 15000.
#[cfg(feature = "board-pi4")]
pub fn hdmi_hpd_wait_ms() -> u64 {
    HDMI_HPD_WAIT_MS.load(Ordering::Relaxed)
}

#[cfg(feature = "board-pi4")]
static HDMI_WARM_FW_REPROBE: AtomicU8 = AtomicU8::new(0);

/// `display.hdmi_warm_fw_reprobe` from the loaded JSON. Missing means 0.
#[cfg(feature = "board-pi4")]
pub fn hdmi_warm_fw_reprobe() -> u8 {
    HDMI_WARM_FW_REPROBE.load(Ordering::Relaxed)
}

#[cfg(feature = "board-pi4")]
static HDMI_WARM_NATIVE: AtomicU8 = AtomicU8::new(0);

/// `display.hdmi_warm_native` from the loaded JSON. Missing means 0.
#[cfg(feature = "board-pi4")]
pub fn hdmi_warm_native() -> u8 {
    HDMI_WARM_NATIVE.load(Ordering::Relaxed)
}

pub fn load_config() -> Config {
    let config = load_main();
    publish(&config);
    *CURRENT.lock() = Some(config.clone());
    if let Err(err) = reload_log() {
        log::info!("Log config unchanged: {err}");
    }
    config
}

pub fn log_limits() -> (u32, u32) {
    (
        LOG_MAX.load(Ordering::Relaxed),
        LOG_ARCHIVES.load(Ordering::Relaxed),
    )
}

/// Re-read `LOG.JSN`. The log task calls this when it starts and while it runs,
/// so a replacement file is picked up without a reboot.
pub fn reload_log() -> Result<(), String> {
    match crate::fs::read_text(crate::fs::LOG_CONFIG_NAME) {
        Ok(text) => apply_log_text(&text),
        Err(crate::fs::FsError::NotInitialized) => Ok(()),
        Err(err) if config_not_found(&err) => {
            if recover_logc_old() {
                Ok(())
            } else {
                write_default_log()
            }
        }
        Err(_) => write_default_log(),
    }
}

fn apply_log_text(text: &str) -> Result<(), String> {
    if cached_log(text) {
        return Ok(());
    }
    match log_from_text(text) {
        Ok((max, archives)) => {
            remember_log(max, archives, text);
            log::info!("Loaded log config from filesystem");
            Ok(())
        }
        Err(err) => {
            log::info!("LOG.JSN unreadable ({err}), writing default");
            write_default_log()
        }
    }
}

/// A power loss while replacing `LOG.JSN` can leave `LOGC.OLD` and no
/// `LOG.JSN`. Putting the old file back keeps the previous log limits
/// instead of writing the default.
fn recover_logc_old() -> bool {
    let Ok(text) = crate::fs::read_text("LOGC.OLD") else {
        return false;
    };
    if !logc_old_can_restore(true, Some(&text)) {
        return false;
    }
    if crate::fs::rename_file("LOGC.OLD", crate::fs::LOG_CONFIG_NAME).is_err() {
        return false;
    }
    apply_log_text(&text).is_ok()
}

/// Restore `LOGC.OLD` only when `LOG.JSN` is missing and the spare parses.
fn logc_old_can_restore(log_jsn_missing: bool, old_text: Option<&str>) -> bool {
    config::apply::logc_old_can_restore(log_jsn_missing, old_text)
}

pub fn copy_config_file(which: u8, out: &mut [u8]) -> Result<usize, String> {
    let name = file_name(which)?;
    let text = match crate::fs::read_text(name) {
        Ok(text) => text,
        Err(crate::fs::FsError::NotInitialized) => {
            if which == 1 {
                default_log_json()
            } else {
                let current = CURRENT.lock();
                match current.as_ref() {
                    Some(config) => serialize_config(config)?,
                    None => serialize_config(&default_config())?,
                }
            }
        }
        Err(err) if which == 1 => {
            if config_not_found(&err) && recover_logc_old() {
                crate::fs::read_text(crate::fs::LOG_CONFIG_NAME)
                    .map_err(|read_err| alloc::format!("{read_err}"))?
            } else {
                write_default_log()?;
                default_log_json()
            }
        }
        Err(err) => return Err(alloc::format!("{err}")),
    };
    if text.len() > out.len() {
        return Err(String::from("config does not fit"));
    }
    out[..text.len()].copy_from_slice(text.as_bytes());
    Ok(text.len())
}

/// Same checks as `store_config_file`, without writing.
pub fn check_config_text(which: u8, text: &str) -> Result<(), String> {
    config::apply::upload_len_ok(text)?;
    let value = config::parse(text).map_err(|err| err.text())?;
    match which {
        0 => {
            config::check(&value, config::main_fields()).map_err(|err| err.text())?;
            config_from_value(&value)?;
            Ok(())
        }
        1 => {
            config::check(&value, config::log_fields()).map_err(|err| err.text())?;
            log_numbers(&value)?;
            Ok(())
        }
        _ => Err(String::from("unknown config")),
    }
}

/// Validate the whole document, then replace the file. Nothing is written
/// when validation fails. `Ok(true)` means the NIC or the HTTP port changed
/// and a reboot is required before that part takes effect.
fn refuse_clean() -> Result<(), String> {
    if crate::sd_files::cleaning() {
        Err(String::from("busy"))
    } else {
        Ok(())
    }
}

pub fn store_config_file(which: u8, text: &str) -> Result<bool, String> {
    refuse_clean()?;
    config::apply::upload_len_ok(text)?;
    let value = config::parse(text).map_err(|err| err.text())?;
    match which {
        0 => {
            config::check(&value, config::main_fields()).map_err(|err| err.text())?;
            let previous = CURRENT.lock().clone();
            let mut next = config_from_value(&value)?;
            let write_block = preserve_block(&value, previous.as_ref(), &mut next)?;
            let stored = config::format_document(&value).map_err(|err| err.text())?;
            let restart = previous
                .as_ref()
                .map(|old| needs_restart(old, &next))
                .unwrap_or(false);
            keep_config_backup()?;
            crate::fs::replace_file(crate::fs::CONFIG_NAME, stored.as_bytes())
                .map_err(|err| alloc::format!("save failed: {err}"))?;
            match crate::fs::read_text(crate::fs::CONFIG_NAME) {
                Ok(got) if got == stored => {}
                _ => {
                    restore_config_backup();
                    return Err(String::from("save verify failed"));
                }
            }
            publish(&next);
            *CURRENT.lock() = Some(next.clone());
            let old = previous.unwrap_or_else(default_config);
            queue_display(&old, &next);
            log::info!("Replaced CONFIG.JSN");
            if write_block {
                save_block_file(&next);
            }
            Ok(restart)
        }
        1 => {
            config::check(&value, config::log_fields()).map_err(|err| err.text())?;
            let (max, archives) = log_numbers(&value)?;
            let stored = config::format_document(&value).map_err(|err| err.text())?;
            crate::fs::replace_file(crate::fs::LOG_CONFIG_NAME, stored.as_bytes())
                .map_err(|err| alloc::format!("save failed: {err}"))?;
            remember_log(max, archives, &stored);
            log::info!("Replaced LOG.JSN");
            Ok(false)
        }
        _ => Err(String::from("unknown config")),
    }
}

fn keep_config_backup() -> Result<(), String> {
    match crate::fs::read_text(crate::fs::CONFIG_NAME) {
        Ok(prev) => crate::fs::write_named("CONFIG.BAK", prev.as_bytes(), false)
            .map_err(|err| alloc::format!("backup failed: {err}")),
        Err(crate::fs::FsError::Io { detail, .. }) if detail.contains("NotFound") => Ok(()),
        Err(crate::fs::FsError::NotInitialized) => Ok(()),
        Err(err) => Err(alloc::format!("backup failed: {err}")),
    }
}

fn restore_config_backup() {
    let Ok(prev) = crate::fs::read_text("CONFIG.BAK") else {
        return;
    };
    let current = crate::fs::read_text(crate::fs::CONFIG_NAME).ok();
    let stored = restored_config_text(&prev, current.as_deref());
    let _ = crate::fs::replace_file(crate::fs::CONFIG_NAME, stored.as_bytes());
}

fn restored_config_text(backup: &str, current: Option<&str>) -> String {
    config::apply::revert_network(backup, current)
}

static NET_LOOK: AtomicU8 = AtomicU8::new(0);
static NET_AT: AtomicU64 = AtomicU64::new(0);
static CSRF_WORD: AtomicU64 = AtomicU64::new(0);
/// 0 empty, 1 being written, 2 published. Zero is a legal token, so the
/// word itself cannot be the "not yet" flag.
static CSRF_STATE: AtomicU8 = AtomicU8::new(0);

/// Sixteen lowercase hex digits, chosen once per boot and kept until reboot.
///
/// The eight bytes come from [`crate::rng`]. On Pi 4 and Pi 5 that is the
/// RNG200 block, so every digit can change. On virt there is no such block;
/// the timer ChaCha20 stream documented on `rng` is used instead. The token
/// is not logged.
pub fn csrf_bytes() -> [u8; 16] {
    loop {
        match CSRF_STATE.load(Ordering::Acquire) {
            2 => return minfmt::hex_u64(CSRF_WORD.load(Ordering::Acquire)),
            0 => {
                if CSRF_STATE
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let mut raw = [0u8; 8];
                    crate::rng::fill(&mut raw);
                    let token = u64::from_be_bytes(raw);
                    CSRF_WORD.store(token, Ordering::Release);
                    CSRF_STATE.store(2, Ordering::Release);
                    return minfmt::hex_u64(token);
                }
            }
            _ => core::hint::spin_loop(),
        }
    }
}

/// Arm the static-address watchdog. A later boot that never installs an
/// address copies `CONFIG.BAK` back. DHCP is left to its own fallback.
pub fn arm_net_pending() -> bool {
    if crate::sd_files::cleaning() {
        return false;
    }
    let static_mode = CURRENT
        .lock()
        .as_ref()
        .is_some_and(|config| matches!(config.network.mode, NetworkMode::Static { .. }));
    if !static_mode {
        return false;
    }
    if crate::fs::write_named("NET.PND", b"static\n", false).is_err() {
        log::info!("network config pending file failed");
        return false;
    }
    NET_LOOK.store(1, Ordering::Release);
    NET_AT.store(0, Ordering::Release);
    log::info!("network config pending");
    true
}

/// True while the 20-second static-address revert window is armed.
pub fn net_look() -> bool {
    NET_LOOK.load(Ordering::Acquire) == 1
}

/// Called from the main loop. One card look until a pending file is seen.
pub fn poll_net_pending() {
    if crate::sd_files::cleaning() {
        return;
    }
    let look = NET_LOOK.load(Ordering::Acquire);
    if look == 2 {
        return;
    }
    let now = crate::timer::millis();
    if look == 0 {
        let pending = crate::fs::read_text("NET.PND").is_ok();
        if !pending {
            NET_LOOK.store(2, Ordering::Release);
            return;
        }
        NET_LOOK.store(1, Ordering::Release);
        NET_AT.store(now, Ordering::Release);
    }
    let started = {
        let at = NET_AT.load(Ordering::Acquire);
        if at == 0 {
            NET_AT.store(now, Ordering::Release);
            now
        } else {
            at
        }
    };
    let static_mode = CURRENT
        .lock()
        .as_ref()
        .is_some_and(|config| matches!(config.network.mode, NetworkMode::Static { .. }));
    let word = config::net_watch(config::NetWatch {
        pending: true,
        static_mode,
        address_up: crate::net::has_address(),
        elapsed_ms: now.saturating_sub(started),
        limit_ms: 20_000,
    });
    match word {
        "hold" => {
            let _ = crate::fs::delete_file("NET.PND");
            NET_LOOK.store(2, Ordering::Release);
            log::info!("network config held");
        }
        "revert" => {
            restore_config_backup();
            if let Ok(prev) = crate::fs::read_text(crate::fs::CONFIG_NAME) {
                if let Ok(value) = config::parse(&prev) {
                    if let Ok(config) = config_from_value(&value) {
                        publish(&config);
                        *CURRENT.lock() = Some(config);
                    }
                }
            }
            let _ = crate::fs::delete_file("NET.PND");
            NET_LOOK.store(2, Ordering::Release);
            log::info!("network config reverted");
            let _ = crate::board::power(true);
        }
        _ => {}
    }
}

pub fn fill_log(count: u32) {
    let count = count.min(200);
    let mut index = 0;
    while index < count {
        crate::fs::append_log_direct(&alloc::format!("mark {index:04}"));
        index += 1;
    }
}

pub fn cache_size() -> usize {
    CURRENT
        .lock()
        .as_ref()
        .map(|config| config.dns.cache_size)
        .unwrap_or(config::CACHE_DEFAULT as usize)
}

pub fn cache_reap_secs() -> u64 {
    CURRENT
        .lock()
        .as_ref()
        .map(|config| config.dns.cache_reap_secs)
        .unwrap_or(config::REAP_DEFAULT)
}

/// Probe interval in seconds. Read on each pass. A missing or stored-out-of-range
/// value stays at the default so an older `CONFIG.JSN` keeps forwarding.
pub fn probe_interval_secs() -> u64 {
    let secs = CURRENT
        .lock()
        .as_ref()
        .map(|config| config.dns.probe_secs)
        .unwrap_or(config::PROBE_DEFAULT);
    if (config::PROBE_MIN..=config::PROBE_MAX).contains(&secs) {
        secs
    } else {
        config::PROBE_DEFAULT
    }
}

/// Update the two DNS cache fields and rewrite `CONFIG.JSN`. `Ok(true)` means
/// `cache_size` changed, so the DNS task must restart before the new pool is
/// reserved. The reap interval is read on each pass and does not need a restart.
pub fn set_dns_cache(slots: u64, reap_secs: u64) -> Result<bool, String> {
    refuse_clean()?;
    if slots < config::CACHE_MIN || slots > config::CACHE_MAX {
        return Err(alloc::format!(
            "dns.cache_size: out of bounds ({}..={})",
            config::CACHE_MIN,
            config::CACHE_MAX
        ));
    }
    if reap_secs < config::REAP_MIN || reap_secs > config::REAP_MAX {
        return Err(alloc::format!(
            "dns.cache_reap_interval_secs: out of bounds ({}..={})",
            config::REAP_MIN,
            config::REAP_MAX
        ));
    }
    let mut next = CURRENT.lock().clone().unwrap_or_else(default_config);
    let restart = next.dns.cache_size != slots as usize;
    next.dns.cache_size = slots as usize;
    next.dns.cache_reap_secs = reap_secs;
    let text = serialize_config(&next)?;
    crate::fs::replace_file(crate::fs::CONFIG_NAME, text.as_bytes())
        .map_err(|err| alloc::format!("save failed: {err}"))?;
    publish(&next);
    *CURRENT.lock() = Some(next);
    log::info!("Updated DNS cache settings");
    Ok(restart)
}

pub fn vnc_port() -> u16 {
    CURRENT
        .lock()
        .as_ref()
        .map(|config| config.display.vnc_port)
        .unwrap_or(config::VNC_PORT_DEFAULT as u16)
}

/// Live `http.port`. Port 0 is not a listen port, so it falls back to 80.
pub fn http_port() -> u16 {
    let port = CURRENT
        .lock()
        .as_ref()
        .map(|config| config.http.port)
        .unwrap_or(80);
    if port == 0 {
        80
    } else {
        port
    }
}

pub fn vnc_password() -> String {
    CURRENT
        .lock()
        .as_ref()
        .map(|config| config.display.vnc_password.clone())
        .unwrap_or_else(String::new)
}

/// Persist the display object and queue a supervisor start or stop. The
/// caller may hold an FD lock. This does not take the supervisor lock.
pub fn set_display(vnc: u64, port: u64, password: &str, hdmi: u64) -> Result<(), String> {
    refuse_clean()?;
    if vnc > 1 {
        return Err(String::from("display.vnc: out of bounds (0..=1)"));
    }
    if hdmi > 1 {
        return Err(String::from("display.hdmi: out of bounds (0..=1)"));
    }
    if port < 1 || port > config::PORT_MAX {
        return Err(String::from("display.vnc_port: out of bounds (1..=65535)"));
    }
    if !vnc_password_ok(password) {
        return Err(alloc::format!(
            "display.vnc_password: out of bounds (0..={})",
            config::VNC_PASS_MAX
        ));
    }
    let mut next = CURRENT.lock().clone().unwrap_or_else(default_config);
    let old = next.clone();
    let hdmi_reset = next.display.hdmi_reset;
    let hdmi_skip_phy_powerdown = next.display.hdmi_skip_phy_powerdown;
    let hdmi_warm_reboot_mode = next.display.hdmi_warm_reboot_mode;
    let hdmi_reboot_notify = next.display.hdmi_reboot_notify;
    let hdmi_warm_rebringup = next.display.hdmi_warm_rebringup;
    let hdmi_hpd_wait_ms = next.display.hdmi_hpd_wait_ms;
    let hdmi_warm_fw_reprobe = next.display.hdmi_warm_fw_reprobe;
    let hdmi_warm_native = next.display.hdmi_warm_native;
    next.display = DisplayConfig {
        vnc: vnc != 0,
        vnc_port: port as u16,
        vnc_password: String::from(password),
        hdmi: hdmi != 0,
        hdmi_reset,
        hdmi_skip_phy_powerdown,
        hdmi_warm_reboot_mode,
        hdmi_reboot_notify,
        hdmi_warm_rebringup,
        hdmi_hpd_wait_ms,
        hdmi_warm_fw_reprobe,
        hdmi_warm_native,
    };
    let text = serialize_config(&next)?;
    match crate::fs::replace_file(crate::fs::CONFIG_NAME, text.as_bytes()) {
        Ok(()) => {}
        Err(crate::fs::FsError::NotInitialized) => {}
        Err(err) => return Err(alloc::format!("save failed: {err}")),
    }
    publish(&next);
    *CURRENT.lock() = Some(next.clone());
    queue_display(&old, &next);
    log::info!("Updated display settings");
    Ok(())
}

/// Persist `display.vnc` and always queue start (`1`) or stop (`2`).
/// A repeated start still queues, so a process that gave up can be asked again.
/// The poll loop applies the command. This does not take the supervisor lock.
pub fn request_vnc(on: bool) -> Result<(), String> {
    refuse_clean()?;
    let mut next = CURRENT.lock().clone().unwrap_or_else(default_config);
    next.display.vnc = on;
    let text = serialize_config(&next)?;
    match crate::fs::replace_file(crate::fs::CONFIG_NAME, text.as_bytes()) {
        Ok(()) => {}
        Err(crate::fs::FsError::NotInitialized) => {}
        Err(err) => return Err(alloc::format!("save failed: {err}")),
    }
    publish(&next);
    *CURRENT.lock() = Some(next);
    VNC_CMD.store(if on { 1 } else { 2 }, Ordering::Release);
    log::info!("Queued VNC");
    Ok(())
}

pub fn vnc_pending() -> u8 {
    VNC_CMD.load(Ordering::Acquire)
}

pub fn take_display_cmd() -> (u8, u8) {
    (
        VNC_CMD.swap(0, Ordering::AcqRel),
        HDMI_CMD.swap(0, Ordering::AcqRel),
    )
}

pub fn restore_display_cmd(vnc: u8, hdmi: u8) {
    if vnc != 0 {
        let _ = VNC_CMD.compare_exchange(0, vnc, Ordering::AcqRel, Ordering::Acquire);
    }
    if hdmi != 0 {
        let _ = HDMI_CMD.compare_exchange(0, hdmi, Ordering::AcqRel, Ordering::Acquire);
    }
}

fn queue_display(old: &Config, new: &Config) {
    let vnc_changed = old.display.vnc_port != new.display.vnc_port
        || old.display.vnc_password != new.display.vnc_password;
    let vnc = display_cmd(old.display.vnc, new.display.vnc, vnc_changed);
    let hdmi = display_cmd(old.display.hdmi, new.display.hdmi, false);
    if vnc != 0 {
        VNC_CMD.store(vnc, Ordering::Release);
    }
    if hdmi != 0 {
        HDMI_CMD.store(hdmi, Ordering::Release);
    }
}

fn display_cmd(was_on: bool, now_on: bool, changed: bool) -> u8 {
    if was_on == now_on && !(was_on && changed) {
        return 0;
    }
    if !now_on {
        2
    } else if was_on {
        3
    } else {
        1
    }
}

fn vnc_password_ok(text: &str) -> bool {
    config::apply::vnc_password_ok(text)
}

/// Write `name TYPE value ttl` lines. `None` if `out` is too small.
/// These writers do not allocate. The DNS program asks for this text on
/// every query.
pub fn write_records(out: &mut [u8]) -> Option<usize> {
    let current = CURRENT.lock();
    let Some(config) = current.as_ref() else {
        return Some(0);
    };
    let mut used = 0;
    for record in &config.dns.records {
        used = push_slice(out, used, record.name.as_bytes())?;
        used = push_slice(out, used, b" ")?;
        used = push_slice(out, used, record.record_type.as_str().as_bytes())?;
        used = push_slice(out, used, b" ")?;
        used = push_slice(out, used, record.value.as_bytes())?;
        used = push_slice(out, used, b" ")?;
        used = push_u32(out, used, record.ttl)?;
        used = push_slice(out, used, b"\n")?;
    }
    Some(used)
}

/// Nameservers from the DHCP ACK (option 6). The zone file is not
/// rewritten. `write_upstreams` offers these first, then the configured
/// list, so a forwarded query can reach the resolver on the lease subnet
/// before 8.8.8.8. Eight slots: the stack's parser keeps only three.
static DHCP_DNS: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
/// Set when a BOOTREPLY's option 6 was stored. The stack's shorter list
/// must not replace it.
static DHCP_DNS_FRAME: AtomicBool = AtomicBool::new(false);
/// Address installed for the lease, or zero before one exists.
static LEASE_IP: AtomicU32 = AtomicU32::new(0);

pub fn note_lease(ip: [u8; 4]) {
    LEASE_IP.store(u32::from_be_bytes(ip), Ordering::Relaxed);
}

/// Option 6 from the raw BOOTREPLY. A fourth server is past the three
/// the stack keeps, which is how 172.18.50.10 disappeared.
#[allow(dead_code)]
pub fn note_dhcp_dns_frame(frame: &[u8]) {
    let mut servers = [[0u8; 4]; 8];
    let n = crate::dhcp_rx::dns_from_bootreply(frame, &mut servers);
    if n == 0 {
        return;
    }
    note_dhcp_dns(&servers[..n]);
    DHCP_DNS_FRAME.store(true, Ordering::Relaxed);
    log_dhcp_dns(&servers[..n]);
}

/// The stack's list. Ignored once the frame parser stored option 6.
pub fn note_dhcp_dns_from_stack(servers: &[[u8; 4]]) {
    if DHCP_DNS_FRAME.load(Ordering::Relaxed) {
        return;
    }
    note_dhcp_dns(servers);
}

pub fn note_dhcp_dns(servers: &[[u8; 4]]) {
    if servers.is_empty() {
        DHCP_DNS_FRAME.store(false, Ordering::Relaxed);
    }
    let mut index = 0;
    while index < DHCP_DNS.len() {
        let ip = servers.get(index).copied().unwrap_or([0, 0, 0, 0]);
        DHCP_DNS[index].store(u32::from_be_bytes(ip), Ordering::Relaxed);
        index += 1;
    }
}

#[allow(dead_code)]
fn log_dhcp_dns(servers: &[[u8; 4]]) {
    let mut buf = [0u8; 80];
    let mut n = 0usize;
    for byte in b"dns dhcp " {
        buf[n] = *byte;
        n += 1;
    }
    let mut index = 0;
    while index < servers.len() {
        let ip = servers[index];
        index += 1;
        let mut tmp = [0u8; 16];
        let mut t = 0usize;
        if n != 9 {
            tmp[t] = b' ';
            t += 1;
        }
        t = push_dec(&mut tmp, t, ip[0]);
        tmp[t] = b'.';
        t += 1;
        t = push_dec(&mut tmp, t, ip[1]);
        tmp[t] = b'.';
        t += 1;
        t = push_dec(&mut tmp, t, ip[2]);
        tmp[t] = b'.';
        t += 1;
        t = push_dec(&mut tmp, t, ip[3]);
        if n + t > buf.len() {
            break;
        }
        buf[n..n + t].copy_from_slice(&tmp[..t]);
        n += t;
    }
    if let Ok(text) = core::str::from_utf8(&buf[..n]) {
        log::info!("{text}");
    }
}

#[allow(dead_code)]
fn push_dec(buf: &mut [u8], mut n: usize, value: u8) -> usize {
    let mut tmp = [0u8; 3];
    let end = minfmt::push_dec(&mut tmp, 0, value as u64);
    let mut i = 0;
    if value == 0 {
        buf[n] = tmp[0];
        return n + 1;
    }
    while i < end && n < buf.len() {
        buf[n] = tmp[i];
        n += 1;
        i += 1;
    }
    n
}

pub fn write_upstreams(out: &mut [u8]) -> Option<usize> {
    let current = CURRENT.lock();
    let Some(config) = current.as_ref() else {
        return Some(0);
    };
    let mut used = 0;
    let mut seen = [[0u8; 4]; 8];
    let mut nseen = 0usize;
    let lease = LEASE_IP.load(Ordering::Relaxed).to_be_bytes();
    let mut index = 0;
    while index < DHCP_DNS.len() {
        let raw = DHCP_DNS[index].load(Ordering::Relaxed);
        index += 1;
        if raw == 0 {
            continue;
        }
        let ip = raw.to_be_bytes();
        if crate::dhcp_rx::omit_slirp_dns(ip, lease) || seen[..nseen].contains(&ip) {
            continue;
        }
        used = append_ip(out, used, ip)?;
        used = push_slice(out, used, b"\n")?;
        if nseen < seen.len() {
            seen[nseen] = ip;
            nseen += 1;
        }
    }
    for ip in &config.dns.upstreams {
        if crate::dhcp_rx::omit_slirp_dns(*ip, lease) || seen[..nseen].contains(ip) {
            continue;
        }
        used = append_ip(out, used, *ip)?;
        used = push_slice(out, used, b"\n")?;
        if nseen < seen.len() {
            seen[nseen] = *ip;
            nseen += 1;
        }
    }
    Some(used)
}

/// Both sides are compared in full. A mismatch does not skip the rest of
/// the password, and a wrong username does not skip the password compare.
pub fn credentials_match(user: &[u8], pass: &[u8]) -> bool {
    let current = CURRENT.lock();
    let Some(config) = current.as_ref() else {
        return false;
    };
    #[cfg(feature = "first-boot-setup")]
    if crate::first_boot::active() {
        return false;
    }
    let user_ok = config::constant_time_eq(config.http.username.as_bytes(), user);
    let pass_ok = config::constant_time_eq(config.http.password.as_bytes(), pass);
    user_ok & pass_ok
}

/// Store the password chosen on `/setup` and write pretty `CONFIG.JSN`.
/// The password is not logged.
#[cfg(feature = "first-boot-setup")]
pub fn commit_setup_password(password: &str) -> Result<(), String> {
    refuse_clean()?;
    let mut next = {
        let current = CURRENT.lock();
        current.clone().unwrap_or_else(default_config)
    };
    next.http.password = String::from(password);
    let stored = serialize_config(&next)?;
    keep_config_backup()?;
    crate::fs::write_config(&stored)?;
    match crate::fs::read_text(crate::fs::CONFIG_NAME) {
        Ok(got) if got == stored => {}
        _ => {
            restore_config_backup();
            return Err(String::from("save verify failed"));
        }
    }
    publish(&next);
    *CURRENT.lock() = Some(next);
    log::info!("Wrote CONFIG.JSN");
    Ok(())
}

/// `port username` without the password. The HTTP task builds `/config` from this.
pub fn write_http_info(out: &mut [u8]) -> Option<usize> {
    let current = CURRENT.lock();
    let Some(config) = current.as_ref() else {
        return Some(0);
    };
    let mut used = push_u32(out, 0, config.http.port as u32)?;
    used = push_slice(out, used, b" ")?;
    used = push_slice(out, used, config.http.username.as_bytes())?;
    push_slice(out, used, b"\n")
}

/// Delete list files that are no longer configured. An empty active set
/// and a disabled block section both drop the index, so the next boot
/// does not reload it. A list that is still named but disabled keeps its
/// file. Turning the feature off drops every file.
fn retire_block_caches(old_urls: &[&str], enabled: bool, new_urls: &[&str], active_len: usize) {
    let mut kept = [""; blocklist::LIST_CAP];
    let mut kept_n = 0;
    if enabled {
        for url in new_urls {
            if kept_n >= kept.len() {
                break;
            }
            kept[kept_n] = *url;
            kept_n += 1;
        }
    }
    let kept = &kept[..kept_n];
    for url in old_urls {
        if !blocklist::retire_url(enabled, kept, *url) {
            continue;
        }
        let list = blocklist::list_file(*url);
        let meta = blocklist::meta_file(*url);
        if let Ok(name) = core::str::from_utf8(&list) {
            let _ = crate::fs::delete_file(name);
        }
        if let Ok(name) = core::str::from_utf8(&meta) {
            let _ = crate::fs::delete_file(name);
        }
    }
    if blocklist::must_unload(enabled, active_len) {
        let _ = crate::fs::delete_file(blocklist::INDEX_NAME);
    }
}

/// Blocking is on and at least one URL is enabled, so a saved table is
/// worth loading. An off switch or an empty URL list must not restore it.
/// Every URL in the live block config, enabled or disabled.
pub fn block_urls(out: &mut alloc::vec::Vec<alloc::string::String>) {
    out.clear();
    let guard = CURRENT.lock();
    let Some(config) = guard.as_ref() else {
        return;
    };
    for list in &config.block.lists {
        out.push(list.url.clone());
    }
}

pub fn block_wants_table() -> bool {
    let guard = CURRENT.lock();
    let Some(config) = guard.as_ref() else {
        return false;
    };
    config.block.enabled && config.block.lists.iter().any(|list| list.enabled)
}

pub fn block_text() -> Result<String, String> {
    let config = CURRENT.lock().clone().unwrap_or_else(default_config);
    let lists: Vec<(&str, bool)> = config
        .block
        .lists
        .iter()
        .map(|list| (list.url.as_str(), list.enabled))
        .collect();
    let allow: Vec<&str> = config
        .block
        .allow
        .iter()
        .map(|name| name.as_str())
        .collect();
    Ok(blocklist::encode_handoff(
        config.block.enabled,
        BLOCK_EPOCH.load(Ordering::Acquire),
        config.block.refresh_secs,
        &lists,
        &allow,
    ))
}

pub fn write_blocklist(out: &mut [u8]) -> Option<usize> {
    let current = CURRENT.lock();
    let Some(config) = current.as_ref() else {
        return Some(0);
    };
    let mut used = 0;
    for name in &config.dns.blocklist {
        used = push_slice(out, used, name.as_bytes())?;
        used = push_slice(out, used, b"\n")?;
    }
    Some(used)
}

fn push_slice(out: &mut [u8], used: usize, bytes: &[u8]) -> Option<usize> {
    let end = used.checked_add(bytes.len())?;
    if end > out.len() {
        return None;
    }
    out[used..end].copy_from_slice(bytes);
    Some(end)
}

fn push_u32(out: &mut [u8], used: usize, value: u32) -> Option<usize> {
    let mut buf = [0u8; 10];
    let n = minfmt::push_dec(&mut buf, 0, value as u64);
    push_slice(out, used, &buf[..n])
}

fn append_ip(out: &mut [u8], mut used: usize, ip: [u8; 4]) -> Option<usize> {
    for (index, byte) in ip.iter().enumerate() {
        if index > 0 {
            used = push_slice(out, used, b".")?;
        }
        used = push_u32(out, used, *byte as u32)?;
    }
    Some(used)
}

pub fn add_record(name: &str, record_type: &str, value: &str, ttl: u32) -> Result<(), String> {
    refuse_clean()?;
    let name = name.trim();
    let value = value.trim();
    if !valid_label(name) || !valid_label(value) {
        return Err(String::from("invalid record"));
    }
    let record_type = RecordType::parse(record_type).ok_or_else(|| String::from("invalid type"))?;
    if record_type == RecordType::A && config::ipv4(value).is_none() {
        return Err(String::from("invalid record"));
    }
    let ttl = ttl.clamp(1, 86_400);
    {
        let mut config = CURRENT.lock();
        let config = config.as_mut().ok_or_else(|| String::from("no config"))?;
        config
            .dns
            .records
            .retain(|record| !names_eq(&record.name, name));
        config.dns.records.push(DnsRecord {
            name: name.to_string(),
            record_type,
            value: value.to_string(),
            ttl,
        });
    }
    save_current()?;
    crate::fs::append_log(&alloc::format!("record added {name}"));
    Ok(())
}

pub fn remove_record(name: &str) -> Result<bool, String> {
    refuse_clean()?;
    let name = name.trim();
    if name.is_empty() {
        return Err(String::from("invalid record"));
    }
    let removed = {
        let mut config = CURRENT.lock();
        let config = config.as_mut().ok_or_else(|| String::from("no config"))?;
        let before = config.dns.records.len();
        config
            .dns
            .records
            .retain(|record| !names_eq(&record.name, name));
        before != config.dns.records.len()
    };
    if removed {
        save_current()?;
        crate::fs::append_log(&alloc::format!("record removed {name}"));
    }
    Ok(removed)
}

fn save_current() -> Result<(), String> {
    refuse_clean()?;
    let config = CURRENT
        .lock()
        .clone()
        .ok_or_else(|| String::from("no config"))?;
    let text = serialize_config(&config)?;
    crate::fs::write_config(&text)
}

fn apply_defaults() -> config::apply::MainDefaults {
    config::apply::MainDefaults {
        mode: default_network_mode(),
        speed_cap: default_speed_cap(),
        arp_secs: default_arp_secs(),
        board_detect: crate::board_rev::DETECT_DEFAULT,
    }
}

fn default_config() -> Config {
    config::apply::default_main(apply_defaults())
}

fn default_network_mode() -> NetworkMode {
    crate::board::default_network()
}

fn default_speed_cap() -> u32 {
    if cfg!(feature = "phy-100") {
        100
    } else {
        0
    }
}

fn default_arp_secs() -> u64 {
    if cfg!(feature = "board-pi4") {
        2
    } else {
        0
    }
}

fn config_not_found(err: &crate::fs::FsError) -> bool {
    matches!(
        err,
        crate::fs::FsError::Io { detail, .. } if detail == "NotFound"
    )
}

/// Keep an existing `CONFIG.JSN` that could not be read or parsed.
/// Development builds run with defaults in memory. First-boot setup
/// still arms, and neither path writes the file.
fn keep_unreadable_config() -> Config {
    log::info!("CONFIG.JSN unreadable, left in place");
    #[cfg(feature = "first-boot-setup")]
    {
        let mut config = default_config();
        config.http.password.clear();
        crate::first_boot::arm();
        log::info!("Using default config");
        finish_block(config, None)
    }
    #[cfg(not(feature = "first-boot-setup"))]
    {
        log::info!("Using default config");
        finish_block(default_config(), None)
    }
}

fn load_main() -> Config {
    let disk = match crate::fs::read_text(crate::fs::CONFIG_NAME) {
        Ok(text) => match config_from_text(&text) {
            Ok(config) => {
                log::info!("Loaded config from filesystem");
                #[cfg(feature = "first-boot-setup")]
                if config::first_boot::needs_setup(true, &config.http.password) {
                    crate::first_boot::arm();
                }
                return finish_block(config, Some(&text));
            }
            Err(_) => config::main_load::Disk::Unreadable,
        },
        Err(err) if config_not_found(&err) => config::main_load::Disk::Missing,
        Err(_) => config::main_load::Disk::Unreadable,
    };
    match config::main_load::decide(disk, cfg!(feature = "first-boot-setup")) {
        config::main_load::Action::KeepUnreadable | config::main_load::Action::SetupUnreadable => {
            return keep_unreadable_config();
        }
        config::main_load::Action::WriteDefault
        | config::main_load::Action::SetupMissing
        | config::main_load::Action::UseFile => {}
    }
    if let Ok(text) = crate::fs::read_text(crate::fs::LEGACY_CONFIG) {
        if let Some(config) = parse_legacy(&text) {
            if let Ok(json) = serialize_config(&config) {
                if crate::fs::write_config(&json).is_ok() {
                    log::info!("Migrated CONFIG.TXT to CONFIG.JSN");
                }
            }
            log::info!("Loaded config from filesystem");
            #[cfg(feature = "first-boot-setup")]
            if config::first_boot::needs_setup(true, &config.http.password) {
                crate::first_boot::arm();
            }
            return finish_block(config, None);
        }
    } else if let Ok(text) = crate::fs::read_text("CFG.OLD") {
        if let Ok(config) = config_from_text(&text) {
            let _ = crate::fs::rename_file("CFG.OLD", crate::fs::CONFIG_NAME);
            log::info!("Loaded config from filesystem");
            #[cfg(feature = "first-boot-setup")]
            if config::first_boot::needs_setup(true, &config.http.password) {
                crate::first_boot::arm();
            }
            return finish_block(config, Some(&text));
        }
    }
    #[cfg(feature = "first-boot-setup")]
    {
        let mut config = default_config();
        config.http.password.clear();
        crate::first_boot::arm();
        log::info!("Using default config");
        finish_block(config, None)
    }
    #[cfg(not(feature = "first-boot-setup"))]
    {
        let config = default_config();
        match serialize_config(&config).and_then(|json| crate::fs::write_config(&json)) {
            Ok(()) => log::info!("Wrote default CONFIG.JSN"),
            Err(_) => log::info!("Using default config"),
        }
        finish_block(config, None)
    }
}

/// `BLOCK.JSN` wins once it exists. A missing file is created from
/// `CONFIG.JSN`'s `block` object, and that object is left in place.
fn finish_block(mut config: Config, config_text: Option<&str>) -> Config {
    match crate::fs::file_exists(crate::fs::BLOCK_CONFIG_NAME) {
        Ok(true) => match crate::fs::read_text(crate::fs::BLOCK_CONFIG_NAME) {
            Ok(text) => match block_from_text(&text) {
                Ok(block) => {
                    config.block = block;
                    log::info!("Loaded BLOCK.JSN");
                }
                Err(_) => log::info!("BLOCK.JSN unreadable"),
            },
            Err(_) => log::info!("BLOCK.JSN unreadable"),
        },
        Ok(false) => {
            if let Some(block) = recover_blk_old() {
                config.block = block;
                log::info!("Recovered BLK.OLD to BLOCK.JSN");
            } else if let Some(text) = config_text {
                if text_has_block(text) {
                    migrate_block_file(text);
                }
            }
        }
        Err(_) => log::info!("BLOCK.JSN not checked"),
    }
    config
}

fn text_has_block(text: &str) -> bool {
    config::apply::text_has_block(text)
}

fn migrate_block_file(text: &str) {
    let Ok(value) = config::parse(text) else {
        log::info!("BLOCK.JSN migration failed");
        return;
    };
    let Some(migrated) = config::migrate_block_section(&value) else {
        return;
    };
    let Ok(pretty) = migrated else {
        log::info!("BLOCK.JSN migration failed");
        return;
    };
    match crate::fs::replace_file(crate::fs::BLOCK_CONFIG_NAME, pretty.as_bytes()) {
        Ok(()) => log::info!("Migrated CONFIG.JSN block to BLOCK.JSN"),
        Err(_) => log::info!("BLOCK.JSN migration failed"),
    }
}

fn block_from_text(text: &str) -> Result<BlockConfig, String> {
    let value = config::parse(text).map_err(|err| err.text())?;
    config::check_block_doc(&value).map_err(|err| err.text())?;
    let enabled = value.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
    let refresh_secs = value
        .get("refresh_secs")
        .and_then(Value::as_u64)
        .unwrap_or(config::BLOCK_REFRESH_DEFAULT);
    let mut lists = Vec::new();
    if let Some(items) = value.get("lists").and_then(Value::as_array) {
        for item in items {
            let url = item.get("url").and_then(Value::as_str).unwrap_or("");
            let note = item.get("note").and_then(Value::as_str).unwrap_or("");
            let on = item.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
            lists.push(BlockList {
                url: url.to_string(),
                note: note.to_string(),
                enabled: on,
            });
        }
    }
    let names: Vec<&str> = lists.iter().map(|list| list.url.as_str()).collect();
    if filename_collision(&names) {
        return Err(String::from("lists: filename collision"));
    }
    let mut allow = Vec::new();
    if let Some(items) = value.get("allow").and_then(Value::as_array) {
        for item in items {
            allow.push(item.as_str().unwrap_or("").to_string());
        }
    }
    Ok(BlockConfig {
        enabled,
        refresh_secs,
        lists,
        allow,
    })
}

fn filename_collision(urls: &[&str]) -> bool {
    if urls.len() < 2 {
        return false;
    }
    let mut index = 0;
    while index < urls.len() {
        let name = blocklist::list_file(urls[index]);
        let mut other = index + 1;
        while other < urls.len() {
            if blocklist::list_file(urls[other]) == name {
                return true;
            }
            other += 1;
        }
        index += 1;
    }
    false
}

/// `BLOCK.JSN` is the block config once it exists. A `CONFIG.JSN` save
/// must not replace it from the posted `block` object.
///
/// Returns whether the caller should write `BLOCK.JSN`. An unreadable
/// file is left on disk. A post with no `block` key leaves the live block
/// config alone. The old form may add a URL or remove one that `CONFIG.JSN`
/// was showing. It cannot change `enabled`, `refresh_secs`, `allow`, a
/// disabled list, or a list the file did not show.
fn preserve_block(
    posted: &Value,
    previous: Option<&Config>,
    next: &mut Config,
) -> Result<bool, String> {
    match read_block_disk() {
        BlockDisk::Missing => {
            if posted.get("block").is_none() {
                if let Some(prev) = previous {
                    next.block = prev.block.clone();
                }
                Ok(false)
            } else {
                Ok(true)
            }
        }
        BlockDisk::Unreadable => {
            if let Some(prev) = previous {
                next.block = prev.block.clone();
            }
            log::info!("BLOCK.JSN unreadable, left in place");
            Ok(false)
        }
        BlockDisk::Ready(block) => {
            if posted.get("block").is_none() {
                next.block = block;
                return Ok(false);
            }
            let posted_urls = posted_block_urls(posted);
            let current: Vec<config::BlockListIn> = block
                .lists
                .iter()
                .map(|list| config::BlockListIn {
                    url: list.url.as_str(),
                    note: list.note.as_str(),
                    enabled: list.enabled,
                })
                .collect();
            let shown = shown_block_urls();
            let shown_ref: Vec<&str> = shown.iter().map(|url| url.as_str()).collect();
            let merged = config::merge_block_urls(&current, &shown_ref, &posted_urls)
                .map_err(|err| err.text())?;
            next.block.enabled = block.enabled;
            next.block.refresh_secs = block.refresh_secs;
            next.block.allow = block.allow;
            next.block.lists = merged
                .into_iter()
                .map(|list| BlockList {
                    url: list.url,
                    note: list.note,
                    enabled: list.enabled,
                })
                .collect();
            let names: Vec<&str> = next
                .block
                .lists
                .iter()
                .map(|list| list.url.as_str())
                .collect();
            if filename_collision(&names) {
                return Err(String::from("block.urls: filename collision"));
            }
            Ok(true)
        }
    }
}

enum BlockDisk {
    Missing,
    Unreadable,
    Ready(BlockConfig),
}

fn read_block_disk() -> BlockDisk {
    match crate::fs::file_exists(crate::fs::BLOCK_CONFIG_NAME) {
        Ok(false) => BlockDisk::Missing,
        Ok(true) => match crate::fs::read_text(crate::fs::BLOCK_CONFIG_NAME) {
            Ok(text) => match block_from_text(&text) {
                Ok(block) => BlockDisk::Ready(block),
                Err(_) => BlockDisk::Unreadable,
            },
            Err(_) => BlockDisk::Unreadable,
        },
        Err(_) => BlockDisk::Unreadable,
    }
}

/// URLs the form loaded from the `CONFIG.JSN` that is still on disk.
fn shown_block_urls() -> Vec<String> {
    let Ok(text) = crate::fs::read_text(crate::fs::CONFIG_NAME) else {
        return Vec::new();
    };
    let Ok(value) = config::parse(&text) else {
        return Vec::new();
    };
    let Some(block) = value.get("block") else {
        return Vec::new();
    };
    let Some(items) = block.get("urls").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.as_str().map(String::from))
        .take(config::BLOCK_URL_MAX)
        .collect()
}

fn posted_block_urls(value: &Value) -> Vec<&str> {
    let Some(items) = value
        .get("block")
        .and_then(|block| block.get("urls"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .take(config::BLOCK_URL_MAX)
        .collect()
}

/// A power loss while replacing `BLOCK.JSN` can leave `BLK.OLD` and no
/// `BLOCK.JSN`. Putting the old file back avoids a fresh migration from
/// the stale `CONFIG.JSN` block key.
fn recover_blk_old() -> Option<BlockConfig> {
    let text = crate::fs::read_text("BLK.OLD").ok()?;
    let block = block_from_text(&text).ok()?;
    crate::fs::rename_file("BLK.OLD", crate::fs::BLOCK_CONFIG_NAME).ok()?;
    Some(block)
}

/// `Ok(None)` means `BLOCK.JSN` is not on the card. The bytes are the
/// file as stored, including a document this boot could not parse.
pub fn read_block_file() -> Result<Option<String>, String> {
    match crate::fs::file_exists(crate::fs::BLOCK_CONFIG_NAME) {
        Ok(false) => Ok(None),
        Ok(true) => match crate::fs::read_text(crate::fs::BLOCK_CONFIG_NAME) {
            Ok(text) => Ok(Some(text)),
            Err(err) => Err(alloc::format!("{err}")),
        },
        Err(crate::fs::FsError::NotInitialized) => Err(String::from("BLOCK.JSN not checked")),
        Err(err) => Err(alloc::format!("{err}")),
    }
}

/// Validate, pretty-print, and replace `BLOCK.JSN`. Nothing is written
/// when validation fails, so a bad upload leaves the file and `BLK.OLD`.
/// `CONFIG.JSN` is not touched. Creating the file when it is missing does
/// not delete `BLK.OLD`.
pub fn store_block_text(text: &str) -> Result<(), String> {
    refuse_clean()?;
    let pretty = match config::accept_block(text) {
        Ok(pretty) => pretty,
        Err(err) => {
            let message = err.text();
            if message.contains("exceeds") {
                log::info!("BLOCK.JSN format failed");
            } else {
                log::info!("BLOCK.JSN check failed");
            }
            return Err(message);
        }
    };
    let block = match block_from_text(&pretty) {
        Ok(block) => block,
        Err(err) => {
            log::info!("BLOCK.JSN check failed");
            return Err(err);
        }
    };
    crate::fs::replace_file(crate::fs::BLOCK_CONFIG_NAME, pretty.as_bytes())
        .map_err(|err| alloc::format!("save failed: {err}"))?;
    match crate::fs::read_text(crate::fs::BLOCK_CONFIG_NAME) {
        Ok(got) if got == pretty => {}
        _ => {
            log::info!("BLOCK.JSN save verify failed");
            return Err(String::from("save verify failed"));
        }
    }
    publish_block(block);
    log::info!("Replaced BLOCK.JSN");
    Ok(())
}

fn publish_block(block: BlockConfig) {
    let mut next = CURRENT.lock().clone().unwrap_or_else(default_config);
    next.block = block;
    publish(&next);
    *CURRENT.lock() = Some(next);
}

fn save_block_file(config: &Config) {
    let lists: Vec<config::BlockListIn> = config
        .block
        .lists
        .iter()
        .map(|list| config::BlockListIn {
            url: list.url.as_str(),
            note: list.note.as_str(),
            enabled: list.enabled,
        })
        .collect();
    let allow: Vec<&str> = config
        .block
        .allow
        .iter()
        .map(|name| name.as_str())
        .collect();
    let value = config::block_value(
        config.block.enabled,
        config.block.refresh_secs,
        &lists,
        &allow,
    );
    if config::check_block_doc(&value).is_err() {
        log::info!("BLOCK.JSN check failed");
        return;
    }
    let Ok(pretty) = config::format_block_document(&value) else {
        log::info!("BLOCK.JSN format failed");
        return;
    };
    if crate::fs::replace_file(crate::fs::BLOCK_CONFIG_NAME, pretty.as_bytes()).is_err() {
        log::info!("BLOCK.JSN save failed");
    }
}

fn write_default_log() -> Result<(), String> {
    let text = default_log_json();
    let (max, archives) = log_from_text(&text)?;
    match crate::fs::replace_file(crate::fs::LOG_CONFIG_NAME, text.as_bytes()) {
        Ok(()) => {
            remember_log(max, archives, &text);
            log::info!("Wrote default LOG.JSN");
            Ok(())
        }
        Err(crate::fs::FsError::NotInitialized) => {
            remember_log(max, archives, &text);
            Ok(())
        }
        Err(err) => Err(alloc::format!("{err}")),
    }
}

fn default_log_json() -> String {
    String::from(config::DEFAULT_LOG_JSON)
}

fn file_name(which: u8) -> Result<&'static str, String> {
    match which {
        0 => Ok(crate::fs::CONFIG_NAME),
        1 => Ok(crate::fs::LOG_CONFIG_NAME),
        _ => Err(String::from("unknown config")),
    }
}

fn cached_log(text: &str) -> bool {
    let len = LOG_CACHED_LEN.load(Ordering::Relaxed);
    if len == 0 || len != text.len() || len > 512 {
        return false;
    }
    let cached = LOG_CACHED.lock();
    cached[..len] == *text.as_bytes()
}

fn remember_log(max: u32, archives: u32, text: &str) {
    LOG_MAX.store(max, Ordering::Relaxed);
    LOG_ARCHIVES.store(archives, Ordering::Relaxed);
    let mut cached = LOG_CACHED.lock();
    if text.len() <= cached.len() {
        cached[..text.len()].copy_from_slice(text.as_bytes());
        LOG_CACHED_LEN.store(text.len(), Ordering::Relaxed);
    } else {
        LOG_CACHED_LEN.store(0, Ordering::Relaxed);
    }
}

fn log_from_text(text: &str) -> Result<(u32, u32), String> {
    config::apply::log_from_text(text)
}

fn log_numbers(value: &Value) -> Result<(u32, u32), String> {
    config::apply::log_numbers(value)
}

fn config_from_text(text: &str) -> Result<Config, String> {
    config::apply::parse_main(text, apply_defaults(), filename_collision)
}

fn config_from_value(value: &Value) -> Result<Config, String> {
    config::apply::main_from_value(value, apply_defaults(), filename_collision)
}

fn needs_restart(old: &Config, new: &Config) -> bool {
    config::apply::restart_needed(old, new)
}

fn parse_legacy(text: &str) -> Option<Config> {
    config::apply::parse_legacy(text, apply_defaults())
}

fn serialize_config(config: &Config) -> Result<String, String> {
    config::apply::serialize_main(config)
}

fn valid_label(text: &str) -> bool {
    config::apply::record_label_ok(text)
}

fn names_eq(left: &str, right: &str) -> bool {
    config::apply::names_eq(left, right)
}
