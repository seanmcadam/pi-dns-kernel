use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::net::NetworkMode;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use config::{self, Value};

#[derive(Debug, Clone)]
pub struct Config {
    pub network: NetworkConfig,
    pub dns: DnsConfig,
    pub http: HttpConfig,
    pub display: DisplayConfig,
    pub timeout_ms: u64,
    /// `board.detect`. Missing means on. Off reports the build-time board.
    pub board_detect: bool,
    pub ntp: NtpConfig,
    pub block: BlockConfig,
    pub watchdog: WatchdogConfig,
}

#[derive(Debug, Clone)]
pub struct BlockList {
    pub url: String,
    pub note: String,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct BlockConfig {
    pub enabled: bool,
    pub refresh_secs: u64,
    pub lists: Vec<BlockList>,
    pub allow: Vec<String>,
}

impl BlockConfig {
    fn active_urls(&self) -> Vec<&str> {
        self.lists
            .iter()
            .filter(|list| list.enabled)
            .map(|list| list.url.as_str())
            .collect()
    }

    fn every_url(&self) -> Vec<&str> {
        self.lists.iter().map(|list| list.url.as_str()).collect()
    }
}

#[derive(Debug, Clone)]
pub struct NtpConfig {
    pub servers: Vec<String>,
    pub interval_secs: u64,
    pub serve: bool,
}

#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    pub enabled: bool,
    pub target: String,
    pub interval_secs: u64,
    pub timeout_secs: u64,
    pub boot_grace_secs: u64,
}

#[derive(Debug, Clone)]
pub struct DisplayConfig {
    pub vnc: bool,
    pub vnc_port: u16,
    pub vnc_password: String,
    pub hdmi: bool,
    /// Off unless `display.hdmi_reset` is 1. Arms the extra HDMI
    /// shutdown before a reboot. The default reboot path does not use it.
    pub hdmi_reset: bool,
    /// Off unless `display.hdmi_skip_phy_powerdown` is 1. When
    /// `hdmi_warm_reboot_mode` is 0, `clean_shutdown_before_reboot` maps
    /// this to mode 2 (untouched). A non-zero mode takes precedence.
    /// Pi4-only.
    pub hdmi_skip_phy_powerdown: bool,
    /// Warm reboot HDMI shutdown mode. 0 = current behavior (default),
    /// 1 = 'linux' (blank, stop pixelvalve, PHY reset 0xf and power 0x400,
    /// matching Linux vc5_hdmi_phy_disable), 2 = 'untouched' (no HDMI writes).
    /// Mode takes precedence: when mode is 0, hdmi_skip_phy_powerdown maps to
    /// 'untouched'. Pi4-only.
    pub hdmi_warm_reboot_mode: u8,
    /// Whether to send RPI_FIRMWARE_NOTIFY_REBOOT mailbox tag before watchdog.
    /// Default true (1). When false (0), prepare_reboot skips the notify and
    /// goes straight to watchdog reset. Pi4-only test option.
    pub hdmi_reboot_notify: bool,
    /// Off unless `display.hdmi_warm_rebringup` is 1. When the firmware
    /// warm-boot handover is detected, re-program HDMI clocks and the
    /// BCM2711 PHY before the existing framebuffer setup. Pi4-only.
    /// Default 0 is omitted when the config is written.
    pub hdmi_warm_rebringup: bool,
    /// Milliseconds to poll `HDMI_HOTPLUG` after a warm handover.
    /// Default [`config::HDMI_HPD_WAIT_DEFAULT_MS`]. Clamped to
    /// [`config::HDMI_HPD_WAIT_MIN_MS`]..=[`config::HDMI_HPD_WAIT_MAX_MS`].
    /// The default is omitted when the config is written.
    pub hdmi_hpd_wait_ms: u64,
    /// `display.hdmi_warm_fw_reprobe`. 0 keeps the 0.2.24 warm path.
    /// 1 asks the firmware to allocate a framebuffer after hot-plug is
    /// stable. 2 power-cycles the display first. Applies only on a warm
    /// handover when `hdmi_warm_rebringup` is 0. Pi 4 only. Omitted when
    /// the config is written at 0.
    pub hdmi_warm_fw_reprobe: u8,
    /// `display.hdmi_warm_native`. 0 does nothing. 1 reads the EDID and
    /// logs a native HDMI1 modeset plan after stable hot-plug on a warm
    /// handover. 2 applies that plan: HDMI1, pixelvalve-4, HVS channel 0,
    /// and a framebuffer reserved after the block table. Pi 4 only.
    /// Omitted when the config is written at 0.
    pub hdmi_warm_native: u8,
}

#[derive(Debug, Clone)]
pub struct NetworkConfig {
    pub mode: NetworkMode,
    /// 0 autoneg, 100 advertise 100full only, 1000 advertise gigabit.
    pub speed_cap: u32,
    /// 0 sends one gratuitous ARP. Any other value repeats it, in seconds.
    pub arp_secs: u64,
}

#[derive(Debug, Clone)]
pub struct DnsConfig {
    pub records: Vec<DnsRecord>,
    pub upstreams: Vec<[u8; 4]>,
    pub blocklist: Vec<String>,
    pub cache_size: usize,
    pub cache_reap_secs: u64,
    /// Seconds between health probes of each upstream. 1..=3600, default 5.
    pub probe_secs: u64,
}

#[derive(Debug, Clone)]
pub struct DnsRecord {
    pub name: String,
    pub record_type: RecordType,
    pub value: String,
    pub ttl: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordType {
    A,
    AAAA,
    CNAME,
    PTR,
}

impl RecordType {
    pub fn as_str(&self) -> &'static str {
        match self {
            RecordType::A => "A",
            RecordType::AAAA => "AAAA",
            RecordType::CNAME => "CNAME",
            RecordType::PTR => "PTR",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "A" | "a" => Some(RecordType::A),
            "AAAA" | "aaaa" => Some(RecordType::AAAA),
            "CNAME" | "cname" => Some(RecordType::CNAME),
            "PTR" | "ptr" => Some(RecordType::PTR),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub port: u16,
    pub username: String,
    pub password: String,
}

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
    if !log_jsn_missing {
        return false;
    }
    old_text.is_some_and(|text| log_from_text(text).is_ok())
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
    if text.len() > config::UPLOAD_MAX {
        return Err(String::from("upload exceeds 4096 bytes"));
    }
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
    if text.len() > config::UPLOAD_MAX {
        return Err(String::from("upload exceeds 4096 bytes"));
    }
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

/// Text written back on network revert. Keep the current `CONFIG.JSN` and
/// take only `network` from `CONFIG.BAK`. Copy the backup whole when the
/// current file cannot be read or parsed.
fn restored_config_text(backup: &str, current: Option<&str>) -> String {
    let Some(current) = current else {
        return String::from(backup);
    };
    merge_backup_network(backup, current).unwrap_or_else(|| String::from(backup))
}

fn merge_backup_network(backup: &str, current: &str) -> Option<String> {
    let backup_doc = config::parse(backup).ok()?;
    let mut current_doc = config::parse(current).ok()?;
    let network = backup_doc.get("network")?.clone();
    let Value::Object(items) = &mut current_doc else {
        return None;
    };
    if let Some((_, slot)) = items.iter_mut().find(|(key, _)| key == "network") {
        *slot = network;
    } else {
        items.push((String::from("network"), network));
    }
    config::format_document(&current_doc).ok()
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
    text.len() <= config::VNC_PASS_MAX && text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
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

fn default_config() -> Config {
    let mut records = Vec::new();
    records.push(DnsRecord {
        name: String::from("test.local"),
        record_type: RecordType::A,
        value: String::from("192.168.1.100"),
        ttl: 300,
    });
    records.push(DnsRecord {
        name: String::from("pi4.local"),
        record_type: RecordType::A,
        value: String::from("10.0.2.15"),
        ttl: 300,
    });
    records.push(DnsRecord {
        name: String::from("www.local"),
        record_type: RecordType::CNAME,
        value: String::from("pi4.local"),
        ttl: 300,
    });

    Config {
        network: NetworkConfig {
            mode: default_network_mode(),
            speed_cap: default_speed_cap(),
            arp_secs: default_arp_secs(),
        },
        dns: DnsConfig {
            records,
            upstreams: alloc::vec![[8, 8, 8, 8], [1, 1, 1, 1], [10, 0, 2, 3]],
            blocklist: Vec::new(),
            cache_size: config::CACHE_DEFAULT as usize,
            cache_reap_secs: config::REAP_DEFAULT,
            probe_secs: config::PROBE_DEFAULT,
        },
        http: HttpConfig {
            port: 80,
            username: String::from("admin"),
            password: String::from("admin"),
        },
        display: DisplayConfig {
            vnc: false,
            vnc_port: config::VNC_PORT_DEFAULT as u16,
            vnc_password: String::new(),
            hdmi: false,
            hdmi_reset: false,
            hdmi_skip_phy_powerdown: false,
            hdmi_warm_reboot_mode: 0,
            hdmi_reboot_notify: true,
            hdmi_warm_rebringup: false,
            hdmi_hpd_wait_ms: config::HDMI_HPD_WAIT_DEFAULT_MS,
            hdmi_warm_fw_reprobe: 0,
            hdmi_warm_native: 0,
        },
        timeout_ms: 3_000,
        board_detect: crate::board_rev::DETECT_DEFAULT,
        ntp: default_ntp(),
        block: default_block(),
        watchdog: default_watchdog(),
    }
}

fn default_watchdog() -> WatchdogConfig {
    WatchdogConfig {
        enabled: false,
        target: String::new(),
        interval_secs: config::watchdog::INTERVAL_DEFAULT,
        timeout_secs: config::watchdog::TIMEOUT_DEFAULT,
        boot_grace_secs: config::watchdog::GRACE_DEFAULT,
    }
}

fn default_block() -> BlockConfig {
    BlockConfig {
        enabled: false,
        refresh_secs: config::BLOCK_REFRESH_DEFAULT,
        lists: Vec::new(),
        allow: Vec::new(),
    }
}

fn default_ntp() -> NtpConfig {
    NtpConfig {
        servers: config::NTP_DEFAULT_SERVERS
            .iter()
            .map(|server| String::from(*server))
            .collect(),
        interval_secs: config::NTP_INTERVAL_DEFAULT,
        serve: true,
    }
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
    config::parse(text)
        .ok()
        .is_some_and(|value| value.get("block").is_some())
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
    let value = config::parse(text).map_err(|err| err.text())?;
    config::check(&value, config::log_fields()).map_err(|err| err.text())?;
    log_numbers(&value)
}

fn log_numbers(value: &Value) -> Result<(u32, u32), String> {
    let max = value
        .get("max_bytes")
        .and_then(Value::as_u64)
        .ok_or_else(|| String::from("max_bytes: missing field"))?;
    let archives = value
        .get("archives")
        .and_then(Value::as_u64)
        .ok_or_else(|| String::from("archives: missing field"))?;
    config::log_budget(max, archives).map_err(|err| err.text())?;
    Ok((max as u32, archives as u32))
}

fn config_from_text(text: &str) -> Result<Config, String> {
    let value = config::parse(text).map_err(|err| err.text())?;
    config::check(&value, config::main_fields()).map_err(|err| err.text())?;
    config_from_value(&value)
}

fn config_from_value(value: &Value) -> Result<Config, String> {
    let network = value
        .get("network")
        .ok_or_else(|| String::from("network: missing field"))?;
    let dns = value
        .get("dns")
        .ok_or_else(|| String::from("dns: missing field"))?;
    let http = value
        .get("http")
        .ok_or_else(|| String::from("http: missing field"))?;
    let mode = network
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("static");
    config::check_network(value).map_err(|err| err.text())?;
    let (ip, netmask, gateway) = if mode == "dhcp" {
        (
            dhcp_ipv4(network, "ip", [10, 0, 2, 15])?,
            dhcp_netmask(network)?,
            dhcp_ipv4(network, "gateway", [10, 0, 2, 2])?,
        )
    } else {
        (
            require_ipv4(network, "ip")?,
            require_netmask(network)?,
            require_ipv4(network, "gateway")?,
        )
    };
    let timeout_ms = network
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(3_000);
    let speed_cap = match network.get("speed").and_then(Value::as_u64) {
        None => default_speed_cap(),
        Some(0) => 0,
        Some(100) => 100,
        Some(1000) => 1000,
        Some(_) => return Err(String::from("network.speed: expected 0, 100, or 1000")),
    };
    let arp_secs = match network.get("arp_secs").and_then(Value::as_u64) {
        None => default_arp_secs(),
        Some(secs) if secs <= 60 => secs,
        Some(_) => return Err(String::from("network.arp_secs: expected 0..=60")),
    };
    let username = require_secret(http, "username")?;
    let password = require_secret(http, "password")?;
    let port = http.get("port").and_then(Value::as_u64).unwrap_or(80) as u16;
    let cache_size = dns
        .get("cache_size")
        .and_then(Value::as_u64)
        .unwrap_or(config::CACHE_DEFAULT) as usize;
    let cache_reap_secs = dns
        .get("cache_reap_interval_secs")
        .and_then(Value::as_u64)
        .unwrap_or(config::REAP_DEFAULT);
    let probe_secs = match dns.get("probe_interval_secs").and_then(Value::as_u64) {
        None => config::PROBE_DEFAULT,
        Some(secs) if (config::PROBE_MIN..=config::PROBE_MAX).contains(&secs) => secs,
        Some(_) => {
            return Err(alloc::format!(
                "dns.probe_interval_secs: out of bounds ({}..={})",
                config::PROBE_MIN,
                config::PROBE_MAX
            ))
        }
    };
    let mut upstreams = Vec::new();
    if let Some(items) = dns.get("upstreams").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            let ip = parse_ipv4(text)
                .ok_or_else(|| alloc::format!("dns.upstreams[{index}]: expected ipv4 address"))?;
            upstreams.push(ip);
        }
    }
    let mut blocklist = Vec::new();
    if let Some(items) = dns.get("blocklist").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            if !valid_label(text) {
                return Err(alloc::format!("dns.blocklist[{index}]: out of bounds"));
            }
            blocklist.push(text.to_string());
        }
    }
    let mut records = Vec::new();
    if let Some(items) = dns.get("records").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            let data = item.get("value").and_then(Value::as_str).unwrap_or("");
            let ttl = item.get("ttl").and_then(Value::as_u64).unwrap_or(300) as u32;
            if !valid_label(name) || !valid_label(data) {
                return Err(alloc::format!("dns.records[{index}]: out of bounds"));
            }
            if records
                .iter()
                .any(|record: &DnsRecord| names_eq(&record.name, name))
            {
                return Err(alloc::format!("dns.records[{index}].name: duplicate"));
            }
            let record_type = RecordType::parse(kind)
                .ok_or_else(|| alloc::format!("dns.records[{index}].type: out of bounds"))?;
            if record_type == RecordType::A && config::ipv4(data).is_none() {
                return Err(alloc::format!(
                    "dns.records[{index}].value: expected ipv4 address"
                ));
            }
            records.push(DnsRecord {
                name: name.to_string(),
                record_type,
                value: data.to_string(),
                ttl,
            });
        }
    }
    let display = value
        .get("display")
        .ok_or_else(|| String::from("display: missing field"))?;
    let vnc = display.get("vnc").and_then(Value::as_u64).unwrap_or(0) != 0;
    let hdmi = display.get("hdmi").and_then(Value::as_u64).unwrap_or(0) != 0;
    let board_detect = match value
        .get("board")
        .and_then(|board| board.get("detect"))
        .and_then(Value::as_u64)
    {
        None | Some(1) => crate::board_rev::DETECT_DEFAULT,
        Some(0) => false,
        Some(_) => return Err(String::from("board.detect: out of bounds (0..=1)")),
    };
    let hdmi_reset = match display.get("hdmi_reset").and_then(Value::as_u64) {
        None | Some(0) => false,
        Some(1) => true,
        Some(_) => return Err(String::from("display.hdmi_reset: out of bounds (0..=1)")),
    };
    let hdmi_skip_phy_powerdown = match display
        .get("hdmi_skip_phy_powerdown")
        .and_then(Value::as_u64)
    {
        None | Some(0) => false,
        Some(1) => true,
        Some(_) => {
            return Err(String::from(
                "display.hdmi_skip_phy_powerdown: out of bounds (0..=1)",
            ))
        }
    };
    let hdmi_warm_reboot_mode = match display.get("hdmi_warm_reboot_mode").and_then(Value::as_u64) {
        None | Some(0) => 0,
        Some(1) => 1,
        Some(2) => 2,
        Some(_) => {
            return Err(String::from(
                "display.hdmi_warm_reboot_mode: out of bounds (0..=2)",
            ))
        }
    };
    let hdmi_reboot_notify = match display.get("hdmi_reboot_notify").and_then(Value::as_u64) {
        None | Some(1) => true,
        Some(0) => false,
        Some(_) => {
            return Err(String::from(
                "display.hdmi_reboot_notify: out of bounds (0..=1)",
            ))
        }
    };
    let hdmi_warm_rebringup = match display.get("hdmi_warm_rebringup").and_then(Value::as_u64) {
        None | Some(0) => false,
        Some(1) => true,
        Some(_) => {
            return Err(String::from(
                "display.hdmi_warm_rebringup: out of bounds (0..=1)",
            ))
        }
    };
    let hdmi_hpd_wait_ms = match display.get("hdmi_hpd_wait_ms").and_then(Value::as_u64) {
        None => config::HDMI_HPD_WAIT_DEFAULT_MS,
        Some(ms) => config::clamp_hdmi_hpd_wait_ms(ms),
    };
    let hdmi_warm_fw_reprobe = match display.get("hdmi_warm_fw_reprobe").and_then(Value::as_u64) {
        None | Some(0) => 0,
        Some(1) => 1,
        Some(2) => 2,
        Some(_) => {
            return Err(String::from(
                "display.hdmi_warm_fw_reprobe: out of bounds (0..=2)",
            ))
        }
    };
    let hdmi_warm_native = match display.get("hdmi_warm_native").and_then(Value::as_u64) {
        None | Some(0) => 0,
        Some(1) => 1,
        Some(2) => 2,
        Some(_) => {
            return Err(String::from(
                "display.hdmi_warm_native: out of bounds (0..=2)",
            ))
        }
    };
    let vnc_port = display
        .get("vnc_port")
        .and_then(Value::as_u64)
        .unwrap_or(config::VNC_PORT_DEFAULT) as u16;
    let vnc_password = display
        .get("vnc_password")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !vnc_password_ok(vnc_password) {
        return Err(alloc::format!(
            "display.vnc_password: out of bounds (0..={})",
            config::VNC_PASS_MAX
        ));
    }
    config::check_block(value).map_err(|err| err.text())?;
    config::check_watchdog(value).map_err(|err| err.text())?;
    config::check_records(value).map_err(|err| err.text())?;
    let block = match value.get("block") {
        None => default_block(),
        Some(block) => {
            let enabled = block.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
            let refresh_secs = block
                .get("refresh_secs")
                .and_then(Value::as_u64)
                .unwrap_or(config::BLOCK_REFRESH_DEFAULT);
            let mut lists = Vec::new();
            if let Some(items) = block.get("urls").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    let text = item.as_str().unwrap_or("");
                    if !config::check_block_url(text) {
                        return Err(alloc::format!(
                            "block.urls[{index}]: expected http or https url"
                        ));
                    }
                    lists.push(BlockList {
                        url: text.to_string(),
                        note: String::new(),
                        enabled: true,
                    });
                }
            }
            let names: Vec<&str> = lists.iter().map(|list| list.url.as_str()).collect();
            if filename_collision(&names) {
                return Err(String::from("block.urls: filename collision"));
            }
            let mut allow = Vec::new();
            if let Some(items) = block.get("allow").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    let text = item.as_str().unwrap_or("");
                    if text.is_empty() || text.len() > config::BLOCK_ALLOW_LEN {
                        return Err(alloc::format!("block.allow[{index}]: out of bounds"));
                    }
                    allow.push(text.to_string());
                }
            }
            BlockConfig {
                enabled,
                refresh_secs,
                lists,
                allow,
            }
        }
    };
    let ntp = match value.get("ntp") {
        None => default_ntp(),
        Some(ntp) => {
            let mut servers = Vec::new();
            if let Some(items) = ntp.get("servers").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    let text = item.as_str().unwrap_or("");
                    if config::parse_ntp_server(text).is_none() {
                        return Err(alloc::format!(
                            "ntp.servers[{index}]: expected host or ipv4"
                        ));
                    }
                    servers.push(text.to_string());
                }
            }
            if servers.is_empty() {
                return Err(String::from("ntp.servers: missing field"));
            }
            let interval_secs = ntp
                .get("interval_secs")
                .and_then(Value::as_u64)
                .unwrap_or(config::NTP_INTERVAL_DEFAULT);
            let serve = ntp.get("serve").and_then(Value::as_u64).unwrap_or(1) != 0;
            NtpConfig {
                servers,
                interval_secs,
                serve,
            }
        }
    };
    let watchdog = match value.get("watchdog") {
        None => default_watchdog(),
        Some(watchdog) => {
            let enabled = watchdog.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
            let target = watchdog
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let interval_secs = watchdog
                .get("interval_secs")
                .and_then(Value::as_u64)
                .unwrap_or(config::watchdog::INTERVAL_DEFAULT);
            let timeout_secs = watchdog
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(config::watchdog::TIMEOUT_DEFAULT);
            let boot_grace_secs = watchdog
                .get("boot_grace_secs")
                .and_then(Value::as_u64)
                .unwrap_or(config::watchdog::GRACE_DEFAULT);
            WatchdogConfig {
                enabled,
                target,
                interval_secs,
                timeout_secs,
                boot_grace_secs,
            }
        }
    };
    let network = if mode == "dhcp" {
        NetworkMode::Dhcp {
            fallback_ip: ip,
            fallback_netmask: netmask,
            fallback_gateway: gateway,
            timeout_ms,
        }
    } else {
        NetworkMode::Static {
            ip,
            netmask,
            gateway,
        }
    };
    Ok(Config {
        network: NetworkConfig {
            mode: network,
            speed_cap,
            arp_secs,
        },
        dns: DnsConfig {
            records,
            upstreams,
            blocklist,
            cache_size,
            cache_reap_secs,
            probe_secs,
        },
        http: HttpConfig {
            port,
            username,
            password,
        },
        display: DisplayConfig {
            vnc,
            vnc_port,
            vnc_password: vnc_password.to_string(),
            hdmi,
            hdmi_reset,
            hdmi_skip_phy_powerdown,
            hdmi_warm_reboot_mode,
            hdmi_reboot_notify,
            hdmi_warm_rebringup,
            hdmi_hpd_wait_ms,
            hdmi_warm_fw_reprobe,
            hdmi_warm_native,
        },
        timeout_ms,
        board_detect,
        ntp,
        block,
        watchdog,
    })
}

fn require_ipv4(value: &Value, key: &str) -> Result<[u8; 4], String> {
    let text = value.get(key).and_then(Value::as_str).unwrap_or("");
    parse_ipv4(text).ok_or_else(|| alloc::format!("{key}: expected ipv4 address"))
}

fn dhcp_ipv4(value: &Value, key: &str, fallback: [u8; 4]) -> Result<[u8; 4], String> {
    let text = value.get(key).and_then(Value::as_str).unwrap_or("");
    if text.is_empty() {
        return Ok(fallback);
    }
    parse_ipv4(text).ok_or_else(|| alloc::format!("{key}: expected ipv4 address"))
}

fn require_netmask(value: &Value) -> Result<[u8; 4], String> {
    let mask = require_ipv4(value, "netmask")?;
    if !config::contiguous_netmask(mask) {
        return Err(String::from("netmask: expected contiguous netmask"));
    }
    Ok(mask)
}

fn dhcp_netmask(value: &Value) -> Result<[u8; 4], String> {
    let text = value.get("netmask").and_then(Value::as_str).unwrap_or("");
    if text.is_empty() {
        return Ok([255, 255, 255, 0]);
    }
    require_netmask(value)
}

fn require_secret(value: &Value, key: &str) -> Result<String, String> {
    let text = value.get(key).and_then(Value::as_str).unwrap_or("");
    if text.is_empty()
        || text.len() > config::SECRET_MAX
        || !text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err(alloc::format!("{key}: out of bounds"));
    }
    Ok(text.to_string())
}

fn needs_restart(old: &Config, new: &Config) -> bool {
    old.http.port != new.http.port
        || old.dns.cache_size != new.dns.cache_size
        || !same_mode(&old.network.mode, &new.network.mode)
        || old.network.speed_cap != new.network.speed_cap
        || old.network.arp_secs != new.network.arp_secs
}

fn same_mode(left: &NetworkMode, right: &NetworkMode) -> bool {
    match (left, right) {
        (
            NetworkMode::Static {
                ip,
                netmask,
                gateway,
            },
            NetworkMode::Static {
                ip: ip2,
                netmask: mask2,
                gateway: gw2,
            },
        ) => ip == ip2 && netmask == mask2 && gateway == gw2,
        (
            NetworkMode::Dhcp {
                fallback_ip,
                fallback_netmask,
                fallback_gateway,
                timeout_ms,
            },
            NetworkMode::Dhcp {
                fallback_ip: ip2,
                fallback_netmask: mask2,
                fallback_gateway: gw2,
                timeout_ms: timeout2,
            },
        ) => {
            fallback_ip == ip2
                && fallback_netmask == mask2
                && fallback_gateway == gw2
                && timeout_ms == timeout2
        }
        _ => false,
    }
}

fn parse_legacy(text: &str) -> Option<Config> {
    let mut config = default_config();
    config.dns.records.clear();
    config.dns.upstreams.clear();
    config.dns.blocklist.clear();
    let mut saw_record = false;
    let mut saw_upstream = false;
    let mut mode_dhcp = false;
    let mut ip = [10, 0, 2, 15];
    let mut netmask = [255, 255, 255, 0];
    let mut gateway = [10, 0, 2, 2];
    let mut timeout_ms = 3_000u64;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let key = key.trim();
        let value = value.trim();
        match key {
            "mode" => mode_dhcp = value.eq_ignore_ascii_case("dhcp"),
            "ip" => ip = parse_ipv4(value)?,
            "netmask" => {
                let mask = parse_ipv4(value)?;
                if !config::contiguous_netmask(mask) {
                    return None;
                }
                netmask = mask;
            }
            "gateway" => gateway = parse_ipv4(value)?,
            "timeout_ms" => timeout_ms = value.parse().unwrap_or(3_000),
            "upstream" => {
                config.dns.upstreams.push(parse_ipv4(value)?);
                saw_upstream = true;
            }
            "cache" => {
                config.dns.cache_size = clamp_u64(
                    value.parse().unwrap_or(config::CACHE_DEFAULT),
                    config::CACHE_MIN,
                    config::CACHE_MAX,
                ) as usize
            }
            "cache_reap" => {
                config.dns.cache_reap_secs = clamp_u64(
                    value.parse().unwrap_or(config::REAP_DEFAULT),
                    config::REAP_MIN,
                    config::REAP_MAX,
                )
            }
            "block" => {
                if valid_label(value) {
                    config.dns.blocklist.push(value.to_string());
                }
            }
            "user" => config.http.username = value.to_string(),
            "pass" => config.http.password = value.to_string(),
            "port" => config.http.port = value.parse().unwrap_or(80),
            "record" => {
                let mut parts = value.split_whitespace();
                let name = parts.next()?;
                let record_type = RecordType::parse(parts.next()?)?;
                let data = parts.next()?;
                let ttl = parts
                    .next()
                    .and_then(|text| text.parse().ok())
                    .unwrap_or(300);
                if !valid_label(name) || !valid_label(data) {
                    continue;
                }
                if record_type == RecordType::A && config::ipv4(data).is_none() {
                    continue;
                }
                config.dns.records.push(DnsRecord {
                    name: name.to_string(),
                    record_type,
                    value: data.to_string(),
                    ttl,
                });
                saw_record = true;
            }
            _ => {}
        }
    }

    if !saw_record {
        config.dns.records = default_config().dns.records;
    }
    if !saw_upstream {
        config.dns.upstreams = default_config().dns.upstreams;
    }
    config.network.mode = if mode_dhcp {
        NetworkMode::Dhcp {
            fallback_ip: ip,
            fallback_netmask: netmask,
            fallback_gateway: gateway,
            timeout_ms,
        }
    } else {
        NetworkMode::Static {
            ip,
            netmask,
            gateway,
        }
    };
    config.timeout_ms = timeout_ms;
    Some(config)
}

fn serialize_config(config: &Config) -> Result<String, String> {
    config::format_document(&config_value(config)).map_err(|err| err.text())
}

fn config_value(config: &Config) -> Value {
    let (mode, ip, netmask, gateway, timeout_ms) = match config.network.mode {
        NetworkMode::Static {
            ip,
            netmask,
            gateway,
        } => ("static", ip, netmask, gateway, config.timeout_ms),
        NetworkMode::Dhcp {
            fallback_ip,
            fallback_netmask,
            fallback_gateway,
            timeout_ms,
        } => (
            "dhcp",
            fallback_ip,
            fallback_netmask,
            fallback_gateway,
            timeout_ms,
        ),
    };
    let mut upstreams = Vec::new();
    for upstream in &config.dns.upstreams {
        upstreams.push(Value::String(ip_text(*upstream)));
    }
    let mut blocklist = Vec::new();
    for name in &config.dns.blocklist {
        blocklist.push(Value::String(name.clone()));
    }
    let mut records = Vec::new();
    for record in &config.dns.records {
        records.push(Value::Object(vec![
            (String::from("name"), Value::String(record.name.clone())),
            (
                String::from("type"),
                Value::String(String::from(record.record_type.as_str())),
            ),
            (String::from("value"), Value::String(record.value.clone())),
            (String::from("ttl"), Value::Number(u64::from(record.ttl))),
        ]));
    }
    let mut fields = vec![
        (
            String::from("version"),
            Value::Number(config::SCHEMA_VERSION),
        ),
        (
            String::from("network"),
            Value::Object(vec![
                (String::from("mode"), Value::String(String::from(mode))),
                (String::from("ip"), Value::String(ip_text(ip))),
                (String::from("netmask"), Value::String(ip_text(netmask))),
                (String::from("gateway"), Value::String(ip_text(gateway))),
                (String::from("timeout_ms"), Value::Number(timeout_ms)),
                (
                    String::from("speed"),
                    Value::Number(u64::from(config.network.speed_cap)),
                ),
                (
                    String::from("arp_secs"),
                    Value::Number(config.network.arp_secs),
                ),
            ]),
        ),
        (
            String::from("dns"),
            Value::Object(vec![
                (
                    String::from("cache_size"),
                    Value::Number(config.dns.cache_size as u64),
                ),
                (
                    String::from("cache_reap_interval_secs"),
                    Value::Number(config.dns.cache_reap_secs),
                ),
                (
                    String::from("probe_interval_secs"),
                    Value::Number(config.dns.probe_secs),
                ),
                (String::from("upstreams"), Value::Array(upstreams)),
                (String::from("blocklist"), Value::Array(blocklist)),
                (String::from("records"), Value::Array(records)),
            ]),
        ),
        (
            String::from("http"),
            Value::Object(vec![
                (
                    String::from("port"),
                    Value::Number(u64::from(config.http.port)),
                ),
                (
                    String::from("username"),
                    Value::String(config.http.username.clone()),
                ),
                (
                    String::from("password"),
                    Value::String(config.http.password.clone()),
                ),
            ]),
        ),
        (
            String::from("display"),
            Value::Object(display_fields(config)),
        ),
    ];
    let mut ntp_servers = Vec::new();
    for server in &config.ntp.servers {
        ntp_servers.push(Value::String(server.clone()));
    }
    fields.push((
        String::from("ntp"),
        Value::Object(vec![
            (String::from("servers"), Value::Array(ntp_servers)),
            (
                String::from("interval_secs"),
                Value::Number(config.ntp.interval_secs),
            ),
            (
                String::from("serve"),
                Value::Number(u64::from(config.ntp.serve)),
            ),
        ]),
    ));
    if config.block.enabled
        || !config.block.lists.is_empty()
        || !config.block.allow.is_empty()
        || config.block.refresh_secs != config::BLOCK_REFRESH_DEFAULT
    {
        // The backup kernel reads this key and rejects more than eight
        // URLs. Notes and disabled lists stay in BLOCK.JSN.
        let mut urls = Vec::new();
        for list in &config.block.lists {
            if !list.enabled || urls.len() >= config::BLOCK_URL_MAX {
                continue;
            }
            urls.push(Value::String(list.url.clone()));
        }
        let mut allow = Vec::new();
        for name in &config.block.allow {
            allow.push(Value::String(name.clone()));
        }
        fields.push((
            String::from("block"),
            Value::Object(vec![
                (
                    String::from("enabled"),
                    Value::Number(u64::from(config.block.enabled)),
                ),
                (
                    String::from("refresh_secs"),
                    Value::Number(config.block.refresh_secs),
                ),
                (String::from("urls"), Value::Array(urls)),
                (String::from("allow"), Value::Array(allow)),
            ]),
        ));
    }
    if !config.board_detect {
        fields.push((
            String::from("board"),
            Value::Object(vec![(String::from("detect"), Value::Number(0))]),
        ));
    }
    if !config::watchdog_is_default(
        config.watchdog.enabled,
        &config.watchdog.target,
        config.watchdog.interval_secs,
        config.watchdog.timeout_secs,
        config.watchdog.boot_grace_secs,
    ) {
        fields.push((
            String::from("watchdog"),
            Value::Object(vec![
                (
                    String::from("enabled"),
                    Value::Number(u64::from(config.watchdog.enabled)),
                ),
                (
                    String::from("target"),
                    Value::String(config.watchdog.target.clone()),
                ),
                (
                    String::from("interval_secs"),
                    Value::Number(config.watchdog.interval_secs),
                ),
                (
                    String::from("timeout_secs"),
                    Value::Number(config.watchdog.timeout_secs),
                ),
                (
                    String::from("boot_grace_secs"),
                    Value::Number(config.watchdog.boot_grace_secs),
                ),
            ]),
        ));
    }
    Value::Object(fields)
}

fn display_fields(config: &Config) -> Vec<(String, Value)> {
    let mut fields = vec![
        (
            String::from("vnc"),
            Value::Number(u64::from(config.display.vnc)),
        ),
        (
            String::from("vnc_port"),
            Value::Number(u64::from(config.display.vnc_port)),
        ),
        (
            String::from("vnc_password"),
            Value::String(config.display.vnc_password.clone()),
        ),
        (
            String::from("hdmi"),
            Value::Number(u64::from(config.display.hdmi)),
        ),
    ];
    if config.display.hdmi_reset {
        fields.push((String::from("hdmi_reset"), Value::Number(1)));
    }
    if config.display.hdmi_skip_phy_powerdown {
        fields.push((String::from("hdmi_skip_phy_powerdown"), Value::Number(1)));
    }
    if config.display.hdmi_warm_reboot_mode != 0 {
        fields.push((
            String::from("hdmi_warm_reboot_mode"),
            Value::Number(config.display.hdmi_warm_reboot_mode as u64),
        ));
    }
    if !config.display.hdmi_reboot_notify {
        fields.push((String::from("hdmi_reboot_notify"), Value::Number(0)));
    }
    if config.display.hdmi_warm_rebringup {
        fields.push((String::from("hdmi_warm_rebringup"), Value::Number(1)));
    }
    if config.display.hdmi_hpd_wait_ms != config::HDMI_HPD_WAIT_DEFAULT_MS {
        fields.push((
            String::from("hdmi_hpd_wait_ms"),
            Value::Number(config.display.hdmi_hpd_wait_ms),
        ));
    }
    if config.display.hdmi_warm_fw_reprobe != 0 {
        fields.push((
            String::from("hdmi_warm_fw_reprobe"),
            Value::Number(u64::from(config.display.hdmi_warm_fw_reprobe)),
        ));
    }
    if config.display.hdmi_warm_native != 0 {
        fields.push((
            String::from("hdmi_warm_native"),
            Value::Number(u64::from(config.display.hdmi_warm_native)),
        ));
    }
    fields
}

fn ip_text(ip: [u8; 4]) -> String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

fn clamp_u64(value: u64, min: u64, max: u64) -> u64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
    let mut parts = text.split('.');
    let a = parts.next()?.parse().ok()?;
    let b = parts.next()?.parse().ok()?;
    let c = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([a, b, c, d])
}

fn valid_label(text: &str) -> bool {
    let len = text.len();
    (1..=64).contains(&len)
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || byte == b':'
        })
}

fn names_eq(left: &str, right: &str) -> bool {
    let left = left.trim_end_matches('.');
    let right = right.trim_end_matches('.');
    left.eq_ignore_ascii_case(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_rebringup_is_omitted_at_default() {
        let config = default_config();
        let text = serialize_config(&config).unwrap();
        assert!(!text.contains("hdmi_warm_rebringup"));
        let mut on = config;
        on.display.hdmi_warm_rebringup = true;
        let text = serialize_config(&on).unwrap();
        assert!(text.contains("\"hdmi_warm_rebringup\": 1"));
        let parsed = config_from_text(&text).unwrap();
        assert!(parsed.display.hdmi_warm_rebringup);
    }

    fn with_hpd_wait(text: &str, ms: u64) -> String {
        text.replace(
            "\"hdmi\": 0",
            &alloc::format!("\"hdmi\": 0,\n    \"hdmi_hpd_wait_ms\": {ms}"),
        )
    }

    #[test]
    fn hpd_wait_defaults_clamps_omits_and_round_trips() {
        let config = default_config();
        assert_eq!(
            config.display.hdmi_hpd_wait_ms,
            config::HDMI_HPD_WAIT_DEFAULT_MS
        );
        let text = serialize_config(&config).unwrap();
        assert!(!text.contains("hdmi_hpd_wait_ms"));
        let parsed = config_from_text(&text).unwrap();
        assert_eq!(parsed.display.hdmi_hpd_wait_ms, 15_000);

        let low = config_from_text(&with_hpd_wait(&text, 100)).unwrap();
        assert_eq!(low.display.hdmi_hpd_wait_ms, 500);
        let low_text = serialize_config(&low).unwrap();
        assert!(low_text.contains("\"hdmi_hpd_wait_ms\": 500"));
        assert!(!low_text.contains("\"hdmi_hpd_wait_ms\": 100"));
        assert_eq!(
            config_from_text(&low_text)
                .unwrap()
                .display
                .hdmi_hpd_wait_ms,
            500
        );

        let high = config_from_text(&with_hpd_wait(&text, 40_000)).unwrap();
        assert_eq!(high.display.hdmi_hpd_wait_ms, 30_000);
        let high_text = serialize_config(&high).unwrap();
        assert!(high_text.contains("\"hdmi_hpd_wait_ms\": 30000"));
        assert_eq!(
            config_from_text(&high_text)
                .unwrap()
                .display
                .hdmi_hpd_wait_ms,
            30_000
        );

        let edges = config_from_text(&with_hpd_wait(&text, 15_000)).unwrap();
        assert_eq!(edges.display.hdmi_hpd_wait_ms, 15_000);
        assert!(!serialize_config(&edges)
            .unwrap()
            .contains("hdmi_hpd_wait_ms"));
        let min = config_from_text(&with_hpd_wait(&text, 500)).unwrap();
        assert_eq!(min.display.hdmi_hpd_wait_ms, 500);
        let max = config_from_text(&with_hpd_wait(&text, 30_000)).unwrap();
        assert_eq!(max.display.hdmi_hpd_wait_ms, 30_000);

        let mut custom = config;
        custom.display.hdmi_hpd_wait_ms = 8_000;
        let custom_text = serialize_config(&custom).unwrap();
        assert!(custom_text.contains("\"hdmi_hpd_wait_ms\": 8000"));
        assert_eq!(
            config_from_text(&custom_text)
                .unwrap()
                .display
                .hdmi_hpd_wait_ms,
            8_000
        );

        let bad = text.replace(
            "\"hdmi\": 0",
            "\"hdmi\": 0,\n    \"hdmi_hpd_wait_ms\": \"15000\"",
        );
        let err = config_from_text(&bad).unwrap_err();
        assert!(err.contains("hdmi_hpd_wait_ms"));
    }

    fn with_fw_reprobe(text: &str, mode: u64) -> String {
        text.replace(
            "\"hdmi\": 0",
            &alloc::format!("\"hdmi\": 0,\n    \"hdmi_warm_fw_reprobe\": {mode}"),
        )
    }

    #[test]
    fn fw_reprobe_defaults_rejects_omits_and_round_trips() {
        let config = default_config();
        assert_eq!(config.display.hdmi_warm_fw_reprobe, 0);
        let text = serialize_config(&config).unwrap();
        assert!(!text.contains("hdmi_warm_fw_reprobe"));
        let parsed = config_from_text(&text).unwrap();
        assert_eq!(parsed.display.hdmi_warm_fw_reprobe, 0);

        let zero = config_from_text(&with_fw_reprobe(&text, 0)).unwrap();
        assert_eq!(zero.display.hdmi_warm_fw_reprobe, 0);
        assert!(!serialize_config(&zero)
            .unwrap()
            .contains("hdmi_warm_fw_reprobe"));

        for mode in [1u8, 2] {
            let loaded = config_from_text(&with_fw_reprobe(&text, u64::from(mode))).unwrap();
            assert_eq!(loaded.display.hdmi_warm_fw_reprobe, mode);
            let written = serialize_config(&loaded).unwrap();
            assert!(written.contains(&alloc::format!("\"hdmi_warm_fw_reprobe\": {mode}")));
            assert_eq!(
                config_from_text(&written)
                    .unwrap()
                    .display
                    .hdmi_warm_fw_reprobe,
                mode
            );
        }

        let err = config_from_text(&with_fw_reprobe(&text, 3)).unwrap_err();
        assert!(err.contains("hdmi_warm_fw_reprobe"));
        assert!(err.contains("0..=2"));
        let bad = text.replace(
            "\"hdmi\": 0",
            "\"hdmi\": 0,\n    \"hdmi_warm_fw_reprobe\": \"1\"",
        );
        let err = config_from_text(&bad).unwrap_err();
        assert!(err.contains("hdmi_warm_fw_reprobe"));
    }

    #[test]
    fn warm_native_defaults_to_zero_and_is_omitted() {
        let config = default_config();
        assert_eq!(config.display.hdmi_warm_native, 0);
        let text = serialize_config(&config).unwrap();
        assert!(!text.contains("hdmi_warm_native"));
        let parsed = config_from_text(&text).unwrap();
        assert_eq!(parsed.display.hdmi_warm_native, 0);

        let zero = text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 0");
        let loaded = config_from_text(&zero).unwrap();
        assert_eq!(loaded.display.hdmi_warm_native, 0);
        assert!(!serialize_config(&loaded)
            .unwrap()
            .contains("hdmi_warm_native"));

        let one = text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 1");
        let loaded = config_from_text(&one).unwrap();
        assert_eq!(loaded.display.hdmi_warm_native, 1);
        let written = serialize_config(&loaded).unwrap();
        assert!(written.contains("\"hdmi_warm_native\": 1"));

        let two = text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 2");
        let loaded = config_from_text(&two).unwrap();
        assert_eq!(loaded.display.hdmi_warm_native, 2);
        let written = serialize_config(&loaded).unwrap();
        assert!(written.contains("\"hdmi_warm_native\": 2"));

        let err = config_from_text(
            &text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 3"),
        )
        .unwrap_err();
        assert!(err.contains("hdmi_warm_native"));
        assert!(err.contains("0..=2"));
    }

    #[test]
    fn contiguous_netmasks_load_and_holey_masks_are_rejected() {
        let text = serialize_config(&default_config()).unwrap();
        assert!(!text.contains("watchdog"));
        for mask in [
            "255.255.255.0",
            "255.255.0.0",
            "255.0.0.0",
            "255.255.255.128",
            "255.255.255.252",
            "255.255.255.255",
        ] {
            let loaded = config_from_text(&text.replace("255.255.255.0", mask)).unwrap();
            match loaded.network.mode {
                NetworkMode::Static { netmask, .. }
                | NetworkMode::Dhcp {
                    fallback_netmask: netmask,
                    ..
                } => {
                    let expect = parse_ipv4(mask).unwrap();
                    assert_eq!(netmask, expect, "{mask}");
                }
            }
        }
        for mask in ["255.0.255.0", "0.255.255.0", "255.255.0.255"] {
            let err = config_from_text(&text.replace("255.255.255.0", mask)).unwrap_err();
            assert!(err.contains("netmask"), "mask {mask}: {err}");
            assert!(
                parse_legacy(&alloc::format!(
                    "mode=static\nip=10.0.2.15\nnetmask={mask}\ngateway=10.0.2.2\n"
                ))
                .is_none(),
                "legacy {mask}"
            );
        }
        let legacy =
            parse_legacy("mode=static\nip=10.0.2.15\nnetmask=255.255.0.0\ngateway=10.0.2.2\n")
                .unwrap();
        match legacy.network.mode {
            NetworkMode::Static { netmask, .. } => assert_eq!(netmask, [255, 255, 0, 0]),
            NetworkMode::Dhcp { .. } => panic!("expected static"),
        }
    }

    fn dhcp_text(body_network: &str) -> String {
        alloc::format!(
            r#"{{"version":1,"network":{{{body_network}}},"dns":{{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]}},"http":{{"port":80,"username":"admin","password":"admin"}},"display":{{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}}}}"#
        )
    }

    #[test]
    fn dhcp_loads_without_static_addresses_and_keeps_valid_ones() {
        let omitted = dhcp_text(r#""mode":"dhcp","timeout_ms":3000"#);
        let loaded = config_from_text(&omitted).unwrap();
        match loaded.network.mode {
            NetworkMode::Dhcp {
                fallback_ip,
                fallback_netmask,
                fallback_gateway,
                ..
            } => {
                assert_eq!(fallback_ip, [10, 0, 2, 15]);
                assert_eq!(fallback_netmask, [255, 255, 255, 0]);
                assert_eq!(fallback_gateway, [10, 0, 2, 2]);
            }
            NetworkMode::Static { .. } => panic!("expected dhcp"),
        }

        let empty =
            dhcp_text(r#""mode":"dhcp","ip":"","netmask":"","gateway":"","timeout_ms":3000"#);
        let loaded = config_from_text(&empty).unwrap();
        match loaded.network.mode {
            NetworkMode::Dhcp { fallback_ip, .. } => {
                assert_eq!(fallback_ip, [10, 0, 2, 15]);
            }
            NetworkMode::Static { .. } => panic!("expected dhcp"),
        }

        let kept = dhcp_text(
            r#""mode":"dhcp","ip":"192.168.1.10","netmask":"255.255.255.0","gateway":"192.168.1.1","timeout_ms":3000"#,
        );
        let loaded = config_from_text(&kept).unwrap();
        match loaded.network.mode {
            NetworkMode::Dhcp {
                fallback_ip,
                fallback_gateway,
                ..
            } => {
                assert_eq!(fallback_ip, [192, 168, 1, 10]);
                assert_eq!(fallback_gateway, [192, 168, 1, 1]);
            }
            NetworkMode::Static { .. } => panic!("expected dhcp"),
        }
    }

    #[test]
    fn static_still_requires_valid_addresses() {
        let omitted = dhcp_text(r#""mode":"static","timeout_ms":3000"#);
        assert!(config_from_text(&omitted).is_err());
        let empty =
            dhcp_text(r#""mode":"static","ip":"","netmask":"","gateway":"","timeout_ms":3000"#);
        assert!(config_from_text(&empty).is_err());
        let bad = dhcp_text(
            r#""mode":"static","ip":"999.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#,
        );
        assert!(config_from_text(&bad).is_err());
        let ok = dhcp_text(
            r#""mode":"static","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#,
        );
        match config_from_text(&ok).unwrap().network.mode {
            NetworkMode::Static { ip, .. } => assert_eq!(ip, [10, 0, 2, 15]),
            NetworkMode::Dhcp { .. } => panic!("expected static"),
        }
    }

    #[test]
    fn missing_log_jsn_recovers_logc_old() {
        let old = "{\n  \"version\": 1,\n  \"max_bytes\": 8192,\n  \"archives\": 2\n}\n";
        assert!(logc_old_can_restore(true, Some(old)));
        assert_eq!(log_from_text(old).unwrap(), (8192, 2));
        assert!(logc_old_can_restore(true, Some(config::DEFAULT_LOG_JSON)));
        assert!(!logc_old_can_restore(true, None));
        assert!(!logc_old_can_restore(false, Some(old)));
        assert!(!logc_old_can_restore(true, Some("not json")));
    }

    #[test]
    fn network_revert_keeps_intervening_non_network_writes() {
        let backup_cfg = default_config();
        let backup = serialize_config(&backup_cfg).unwrap();
        let mut current_cfg = default_config();
        current_cfg.network.mode = NetworkMode::Static {
            ip: [10, 0, 2, 20],
            netmask: [255, 255, 255, 0],
            gateway: [10, 0, 2, 2],
        };
        current_cfg.dns.records.push(DnsRecord {
            name: String::from("added.local"),
            record_type: RecordType::A,
            value: String::from("10.0.2.99"),
            ttl: 60,
        });
        current_cfg.display.vnc = true;
        current_cfg.dns.cache_size = 512;
        let current = serialize_config(&current_cfg).unwrap();
        let restored = restored_config_text(&backup, Some(&current));
        assert!(restored.starts_with("{\n"));
        assert!(restored.contains('\n'));
        let parsed = config_from_text(&restored).unwrap();
        let backup_loaded = config_from_text(&backup).unwrap();
        match (parsed.network.mode, backup_loaded.network.mode) {
            (
                NetworkMode::Dhcp {
                    fallback_ip: got, ..
                },
                NetworkMode::Dhcp {
                    fallback_ip: expect,
                    ..
                },
            ) => assert_eq!(got, expect),
            (NetworkMode::Static { ip: got, .. }, NetworkMode::Static { ip: expect, .. }) => {
                assert_eq!(got, expect);
            }
            _ => panic!("network mode should match CONFIG.BAK"),
        }
        match parsed.network.mode {
            NetworkMode::Static { ip, .. } => assert_ne!(ip, [10, 0, 2, 20]),
            NetworkMode::Dhcp { fallback_ip, .. } => assert_ne!(fallback_ip, [10, 0, 2, 20]),
        }
        assert!(parsed
            .dns
            .records
            .iter()
            .any(|record| record.name == "added.local"));
        assert!(parsed.display.vnc);
        assert_eq!(parsed.dns.cache_size, 512);
        assert_eq!(restored_config_text(&backup, Some("not json")), backup);
        assert_eq!(restored_config_text(&backup, None), backup);
    }
}
