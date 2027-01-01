//! Apply a `CONFIG.JSN` document to the in-memory main config.
//!
//! Schema checks stay in [`crate::check`]. This module turns an accepted
//! value into [`MainConfig`], decides whether a save needs a reboot, and
//! rebuilds the text written back on a network revert. The kernel keeps
//! FAT writes, the current-config lock, and every other side effect.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::Value;

/// Board-specific defaults filled in when a key is absent.
#[derive(Debug, Clone, Copy)]
pub struct MainDefaults {
    pub mode: NetMode,
    pub speed_cap: u32,
    pub arp_secs: u64,
    pub board_detect: bool,
}

/// In-memory `CONFIG.JSN`. Field names match the kernel's live config.
#[derive(Debug, Clone)]
pub struct MainConfig {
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
    pub fn active_urls(&self) -> Vec<&str> {
        self.lists
            .iter()
            .filter(|list| list.enabled)
            .map(|list| list.url.as_str())
            .collect()
    }

    pub fn every_url(&self) -> Vec<&str> {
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
    /// Default [`crate::HDMI_HPD_WAIT_DEFAULT_MS`]. Clamped to
    /// [`crate::HDMI_HPD_WAIT_MIN_MS`]..=[`crate::HDMI_HPD_WAIT_MAX_MS`].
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
    pub mode: NetMode,
    /// 0 autoneg, 100 advertise 100full only, 1000 advertise gigabit.
    pub speed_cap: u32,
    /// 0 sends one gratuitous ARP. Any other value repeats it, in seconds.
    pub arp_secs: u64,
}

/// Static address, or DHCP with a fallback used when no lease arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetMode {
    Static {
        ip: [u8; 4],
        netmask: [u8; 4],
        gateway: [u8; 4],
    },
    /// Ask for an address, then use the fallback if no lease arrives in time.
    Dhcp {
        fallback_ip: [u8; 4],
        fallback_netmask: [u8; 4],
        fallback_gateway: [u8; 4],
        timeout_ms: u64,
    },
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

    pub fn parse(text: &str) -> Option<Self> {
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

/// Development defaults. `defaults` supplies the board network, speed, ARP,
/// and `board.detect` values.
pub fn default_main(defaults: MainDefaults) -> MainConfig {
    let records = vec![
        DnsRecord {
            name: String::from("test.local"),
            record_type: RecordType::A,
            value: String::from("192.168.1.100"),
            ttl: 300,
        },
        DnsRecord {
            name: String::from("pi4.local"),
            record_type: RecordType::A,
            value: String::from("10.0.2.15"),
            ttl: 300,
        },
        DnsRecord {
            name: String::from("www.local"),
            record_type: RecordType::CNAME,
            value: String::from("pi4.local"),
            ttl: 300,
        },
    ];

    MainConfig {
        network: NetworkConfig {
            mode: defaults.mode,
            speed_cap: defaults.speed_cap,
            arp_secs: defaults.arp_secs,
        },
        dns: DnsConfig {
            records,
            upstreams: vec![[8, 8, 8, 8], [1, 1, 1, 1], [10, 0, 2, 3]],
            blocklist: Vec::new(),
            cache_size: crate::CACHE_DEFAULT as usize,
            cache_reap_secs: crate::REAP_DEFAULT,
            probe_secs: crate::PROBE_DEFAULT,
        },
        http: HttpConfig {
            port: 80,
            username: String::from("admin"),
            password: String::from("admin"),
        },
        display: DisplayConfig {
            vnc: false,
            vnc_port: crate::VNC_PORT_DEFAULT as u16,
            vnc_password: String::new(),
            hdmi: false,
            hdmi_reset: false,
            hdmi_skip_phy_powerdown: false,
            hdmi_warm_reboot_mode: 0,
            hdmi_reboot_notify: true,
            hdmi_warm_rebringup: false,
            hdmi_hpd_wait_ms: crate::HDMI_HPD_WAIT_DEFAULT_MS,
            hdmi_warm_fw_reprobe: 0,
            hdmi_warm_native: 0,
        },
        timeout_ms: 3_000,
        board_detect: defaults.board_detect,
        ntp: default_ntp(),
        block: default_block(),
        watchdog: default_watchdog(),
    }
}

fn default_watchdog() -> WatchdogConfig {
    WatchdogConfig {
        enabled: false,
        target: String::new(),
        interval_secs: crate::watchdog::INTERVAL_DEFAULT,
        timeout_secs: crate::watchdog::TIMEOUT_DEFAULT,
        boot_grace_secs: crate::watchdog::GRACE_DEFAULT,
    }
}

fn default_block() -> BlockConfig {
    BlockConfig {
        enabled: false,
        refresh_secs: crate::BLOCK_REFRESH_DEFAULT,
        lists: Vec::new(),
        allow: Vec::new(),
    }
}

fn default_ntp() -> NtpConfig {
    NtpConfig {
        servers: crate::NTP_DEFAULT_SERVERS
            .iter()
            .map(|server| String::from(*server))
            .collect(),
        interval_secs: crate::NTP_INTERVAL_DEFAULT,
        serve: true,
    }
}

/// Same ceiling and error text as a `CONFIG.JSN` upload.
pub fn upload_len_ok(text: &str) -> Result<(), String> {
    if text.len() > crate::UPLOAD_MAX {
        Err(String::from("upload exceeds 4096 bytes"))
    } else {
        Ok(())
    }
}

/// Parse, schema-check, and apply a main config document.
pub fn parse_main(
    text: &str,
    defaults: MainDefaults,
    urls_collide: fn(&[&str]) -> bool,
) -> Result<MainConfig, String> {
    let value = crate::parse(text).map_err(|err| err.text())?;
    crate::check(&value, crate::main_fields()).map_err(|err| err.text())?;
    main_from_value(&value, defaults, urls_collide)
}

/// Apply a parsed main config value. Callers that already ran the schema
/// check, and the network-revert path, use this without a second parse.
pub fn main_from_value(
    value: &Value,
    defaults: MainDefaults,
    urls_collide: fn(&[&str]) -> bool,
) -> Result<MainConfig, String> {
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
    crate::check_network(value).map_err(|err| err.text())?;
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
        None => defaults.speed_cap,
        Some(0) => 0,
        Some(100) => 100,
        Some(1000) => 1000,
        Some(_) => return Err(String::from("network.speed: expected 0, 100, or 1000")),
    };
    let arp_secs = match network.get("arp_secs").and_then(Value::as_u64) {
        None => defaults.arp_secs,
        Some(secs) if secs <= 60 => secs,
        Some(_) => return Err(String::from("network.arp_secs: expected 0..=60")),
    };
    let username = require_secret(http, "username")?;
    let password = require_secret(http, "password")?;
    let port = http.get("port").and_then(Value::as_u64).unwrap_or(80) as u16;
    let cache_size = dns
        .get("cache_size")
        .and_then(Value::as_u64)
        .unwrap_or(crate::CACHE_DEFAULT) as usize;
    let cache_reap_secs = dns
        .get("cache_reap_interval_secs")
        .and_then(Value::as_u64)
        .unwrap_or(crate::REAP_DEFAULT);
    let probe_secs = match dns.get("probe_interval_secs").and_then(Value::as_u64) {
        None => crate::PROBE_DEFAULT,
        Some(secs) if (crate::PROBE_MIN..=crate::PROBE_MAX).contains(&secs) => secs,
        Some(_) => {
            return Err(format!(
                "dns.probe_interval_secs: out of bounds ({}..={})",
                crate::PROBE_MIN,
                crate::PROBE_MAX
            ))
        }
    };
    let mut upstreams = Vec::new();
    if let Some(items) = dns.get("upstreams").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            let ip = crate::ipv4(text)
                .ok_or_else(|| format!("dns.upstreams[{index}]: expected ipv4 address"))?;
            upstreams.push(ip);
        }
    }
    let mut blocklist = Vec::new();
    if let Some(items) = dns.get("blocklist").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            if !record_label_ok(text) {
                return Err(format!("dns.blocklist[{index}]: out of bounds"));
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
            if !record_label_ok(name) || !record_label_ok(data) {
                return Err(format!("dns.records[{index}]: out of bounds"));
            }
            if records
                .iter()
                .any(|record: &DnsRecord| names_eq(&record.name, name))
            {
                return Err(format!("dns.records[{index}].name: duplicate"));
            }
            let record_type = RecordType::parse(kind)
                .ok_or_else(|| format!("dns.records[{index}].type: out of bounds"))?;
            if record_type == RecordType::A && crate::ipv4(data).is_none() {
                return Err(format!("dns.records[{index}].value: expected ipv4 address"));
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
        None | Some(1) => defaults.board_detect,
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
        None => crate::HDMI_HPD_WAIT_DEFAULT_MS,
        Some(ms) => crate::clamp_hdmi_hpd_wait_ms(ms),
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
        .unwrap_or(crate::VNC_PORT_DEFAULT) as u16;
    let vnc_password = display
        .get("vnc_password")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !vnc_password_ok(vnc_password) {
        return Err(format!(
            "display.vnc_password: out of bounds (0..={})",
            crate::VNC_PASS_MAX
        ));
    }
    crate::check_block(value).map_err(|err| err.text())?;
    crate::check_watchdog(value).map_err(|err| err.text())?;
    crate::check_records(value).map_err(|err| err.text())?;
    let block = match value.get("block") {
        None => default_block(),
        Some(block) => {
            let enabled = block.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
            let refresh_secs = block
                .get("refresh_secs")
                .and_then(Value::as_u64)
                .unwrap_or(crate::BLOCK_REFRESH_DEFAULT);
            let mut lists = Vec::new();
            if let Some(items) = block.get("urls").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    let text = item.as_str().unwrap_or("");
                    if !crate::check_block_url(text) {
                        return Err(format!("block.urls[{index}]: expected http or https url"));
                    }
                    lists.push(BlockList {
                        url: text.to_string(),
                        note: String::new(),
                        enabled: true,
                    });
                }
            }
            let names: Vec<&str> = lists.iter().map(|list| list.url.as_str()).collect();
            if urls_collide(&names) {
                return Err(String::from("block.urls: filename collision"));
            }
            let mut allow = Vec::new();
            if let Some(items) = block.get("allow").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    let text = item.as_str().unwrap_or("");
                    if text.is_empty() || text.len() > crate::BLOCK_ALLOW_LEN {
                        return Err(format!("block.allow[{index}]: out of bounds"));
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
                    if crate::parse_ntp_server(text).is_none() {
                        return Err(format!("ntp.servers[{index}]: expected host or ipv4"));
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
                .unwrap_or(crate::NTP_INTERVAL_DEFAULT);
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
                .unwrap_or(crate::watchdog::INTERVAL_DEFAULT);
            let timeout_secs = watchdog
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(crate::watchdog::TIMEOUT_DEFAULT);
            let boot_grace_secs = watchdog
                .get("boot_grace_secs")
                .and_then(Value::as_u64)
                .unwrap_or(crate::watchdog::GRACE_DEFAULT);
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
        NetMode::Dhcp {
            fallback_ip: ip,
            fallback_netmask: netmask,
            fallback_gateway: gateway,
            timeout_ms,
        }
    } else {
        NetMode::Static {
            ip,
            netmask,
            gateway,
        }
    };
    Ok(MainConfig {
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
    crate::ipv4(text).ok_or_else(|| format!("{key}: expected ipv4 address"))
}

fn dhcp_ipv4(value: &Value, key: &str, fallback: [u8; 4]) -> Result<[u8; 4], String> {
    let text = value.get(key).and_then(Value::as_str).unwrap_or("");
    if text.is_empty() {
        return Ok(fallback);
    }
    crate::ipv4(text).ok_or_else(|| format!("{key}: expected ipv4 address"))
}

fn require_netmask(value: &Value) -> Result<[u8; 4], String> {
    let mask = require_ipv4(value, "netmask")?;
    if !crate::contiguous_netmask(mask) {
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
        || text.len() > crate::SECRET_MAX
        || !text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err(format!("{key}: out of bounds"));
    }
    Ok(text.to_string())
}

/// True when a save of `new` needs a reboot before HTTP, cache, or the NIC
/// takes the new value.
pub fn restart_needed(old: &MainConfig, new: &MainConfig) -> bool {
    old.http.port != new.http.port
        || old.dns.cache_size != new.dns.cache_size
        || !same_mode(&old.network.mode, &new.network.mode)
        || old.network.speed_cap != new.network.speed_cap
        || old.network.arp_secs != new.network.arp_secs
}

/// True when two network modes name the same addresses and DHCP timeout.
pub fn same_mode(left: &NetMode, right: &NetMode) -> bool {
    match (left, right) {
        (
            NetMode::Static {
                ip,
                netmask,
                gateway,
            },
            NetMode::Static {
                ip: ip2,
                netmask: mask2,
                gateway: gw2,
            },
        ) => ip == ip2 && netmask == mask2 && gateway == gw2,
        (
            NetMode::Dhcp {
                fallback_ip,
                fallback_netmask,
                fallback_gateway,
                timeout_ms,
            },
            NetMode::Dhcp {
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

/// Parse, schema-check, and read `LOG.JSN` limits.
pub fn log_from_text(text: &str) -> Result<(u32, u32), String> {
    let value = crate::parse(text).map_err(|err| err.text())?;
    crate::check(&value, crate::log_fields()).map_err(|err| err.text())?;
    log_numbers(&value)
}

/// `max_bytes` and `archives` after the log schema check.
pub fn log_numbers(value: &Value) -> Result<(u32, u32), String> {
    let max = value
        .get("max_bytes")
        .and_then(Value::as_u64)
        .ok_or_else(|| String::from("max_bytes: missing field"))?;
    let archives = value
        .get("archives")
        .and_then(Value::as_u64)
        .ok_or_else(|| String::from("archives: missing field"))?;
    crate::log_budget(max, archives).map_err(|err| err.text())?;
    Ok((max as u32, archives as u32))
}

/// Restore `LOGC.OLD` only when `LOG.JSN` is missing and the spare parses.
pub fn logc_old_can_restore(log_jsn_missing: bool, old_text: Option<&str>) -> bool {
    if !log_jsn_missing {
        return false;
    }
    old_text.is_some_and(|text| log_from_text(text).is_ok())
}

/// Text written back on network revert. Keep the current `CONFIG.JSN` and
/// take only `network` from `CONFIG.BAK`. Copy the backup whole when the
/// current file cannot be read or parsed.
pub fn revert_network(bak: &str, cur: Option<&str>) -> String {
    let Some(current) = cur else {
        return String::from(bak);
    };
    merge_backup_network(bak, current).unwrap_or_else(|| String::from(bak))
}

/// Replace `current`'s `network` object with the one from `backup`.
pub fn merge_backup_network(backup: &str, current: &str) -> Option<String> {
    let backup_doc = crate::parse(backup).ok()?;
    let mut current_doc = crate::parse(current).ok()?;
    let network = backup_doc.get("network")?.clone();
    let Value::Object(items) = &mut current_doc else {
        return None;
    };
    if let Some((_, slot)) = items.iter_mut().find(|(key, _)| key == "network") {
        *slot = network;
    } else {
        items.push((String::from("network"), network));
    }
    crate::format_document(&current_doc).ok()
}

/// Legacy `CONFIG.TXT`. A line without `=` fails the whole file.
pub fn parse_legacy(text: &str, defaults: MainDefaults) -> Option<MainConfig> {
    let mut config = default_main(defaults);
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
            "ip" => ip = crate::ipv4(value)?,
            "netmask" => {
                let mask = crate::ipv4(value)?;
                if !crate::contiguous_netmask(mask) {
                    return None;
                }
                netmask = mask;
            }
            "gateway" => gateway = crate::ipv4(value)?,
            "timeout_ms" => timeout_ms = value.parse().unwrap_or(3_000),
            "upstream" => {
                config.dns.upstreams.push(crate::ipv4(value)?);
                saw_upstream = true;
            }
            "cache" => {
                config.dns.cache_size = clamp_u64(
                    value.parse().unwrap_or(crate::CACHE_DEFAULT),
                    crate::CACHE_MIN,
                    crate::CACHE_MAX,
                ) as usize
            }
            "cache_reap" => {
                config.dns.cache_reap_secs = clamp_u64(
                    value.parse().unwrap_or(crate::REAP_DEFAULT),
                    crate::REAP_MIN,
                    crate::REAP_MAX,
                )
            }
            "block" => {
                if record_label_ok(value) {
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
                if !record_label_ok(name) || !record_label_ok(data) {
                    continue;
                }
                if record_type == RecordType::A && crate::ipv4(data).is_none() {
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
        config.dns.records = default_main(defaults).dns.records;
    }
    if !saw_upstream {
        config.dns.upstreams = default_main(defaults).dns.upstreams;
    }
    config.network.mode = if mode_dhcp {
        NetMode::Dhcp {
            fallback_ip: ip,
            fallback_netmask: netmask,
            fallback_gateway: gateway,
            timeout_ms,
        }
    } else {
        NetMode::Static {
            ip,
            netmask,
            gateway,
        }
    };
    config.timeout_ms = timeout_ms;
    Some(config)
}

/// Pretty `CONFIG.JSN` for `config`.
pub fn serialize_main(config: &MainConfig) -> Result<String, String> {
    crate::format_document(&main_value(config)).map_err(|err| err.text())
}

fn main_value(config: &MainConfig) -> Value {
    let (mode, ip, netmask, gateway, timeout_ms) = match config.network.mode {
        NetMode::Static {
            ip,
            netmask,
            gateway,
        } => ("static", ip, netmask, gateway, config.timeout_ms),
        NetMode::Dhcp {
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
            Value::Number(crate::SCHEMA_VERSION),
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
        || config.block.refresh_secs != crate::BLOCK_REFRESH_DEFAULT
    {
        // The backup kernel reads this key and rejects more than eight
        // URLs. Notes and disabled lists stay in BLOCK.JSN.
        let mut urls = Vec::new();
        for list in &config.block.lists {
            if !list.enabled || urls.len() >= crate::BLOCK_URL_MAX {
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
    if !crate::watchdog_is_default(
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

fn display_fields(config: &MainConfig) -> Vec<(String, Value)> {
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
    if config.display.hdmi_hpd_wait_ms != crate::HDMI_HPD_WAIT_DEFAULT_MS {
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
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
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

/// Record, blocklist, and CNAME labels: 1..=64 bytes of `[A-Za-z0-9.:-]`.
pub fn record_label_ok(text: &str) -> bool {
    let len = text.len();
    (1..=64).contains(&len)
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || byte == b':'
        })
}

/// DNS names match after a trailing dot is dropped, ASCII case ignored.
pub fn names_eq(left: &str, right: &str) -> bool {
    let left = left.trim_end_matches('.');
    let right = right.trim_end_matches('.');
    left.eq_ignore_ascii_case(right)
}

/// VNC password: at most [`crate::VNC_PASS_MAX`] printable ASCII bytes.
pub fn vnc_password_ok(text: &str) -> bool {
    text.len() <= crate::VNC_PASS_MAX && text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

/// `true` when `CONFIG.JSN` text has a `block` object.
pub fn text_has_block(text: &str) -> bool {
    crate::parse(text)
        .ok()
        .is_some_and(|value| value.get("block").is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> MainDefaults {
        MainDefaults {
            mode: NetMode::Static {
                ip: [10, 0, 2, 15],
                netmask: [255, 255, 255, 0],
                gateway: [10, 0, 2, 2],
            },
            speed_cap: 0,
            arp_secs: 0,
            board_detect: true,
        }
    }

    fn no_collide(_: &[&str]) -> bool {
        false
    }

    fn collide_same(urls: &[&str]) -> bool {
        urls.len() >= 2 && urls[0] == urls[1]
    }

    fn parse_ok(text: &str) -> MainConfig {
        parse_main(text, defaults(), no_collide).unwrap()
    }

    fn parse_err(text: &str) -> String {
        parse_main(text, defaults(), no_collide).unwrap_err()
    }

    fn sample() -> String {
        serialize_main(&default_main(defaults())).unwrap()
    }

    fn with_display(text: &str, extra: &str) -> String {
        text.replace("\"hdmi\": 0", &format!("\"hdmi\": 0,\n    {extra}"))
    }

    fn dhcp_text(body_network: &str) -> String {
        format!(
            r#"{{"version":1,"network":{{{body_network}}},"dns":{{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]}},"http":{{"port":80,"username":"admin","password":"admin"}},"display":{{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}}}}"#
        )
    }

    #[test]
    fn warm_rebringup_is_omitted_at_default() {
        let config = default_main(defaults());
        let text = serialize_main(&config).unwrap();
        assert!(!text.contains("hdmi_warm_rebringup"));
        let mut on = config;
        on.display.hdmi_warm_rebringup = true;
        let text = serialize_main(&on).unwrap();
        assert!(text.contains("\"hdmi_warm_rebringup\": 1"));
        let parsed = parse_ok(&text);
        assert!(parsed.display.hdmi_warm_rebringup);
    }

    #[test]
    fn hpd_wait_defaults_clamps_omits_and_round_trips() {
        let config = default_main(defaults());
        assert_eq!(
            config.display.hdmi_hpd_wait_ms,
            crate::HDMI_HPD_WAIT_DEFAULT_MS
        );
        let text = serialize_main(&config).unwrap();
        assert!(!text.contains("hdmi_hpd_wait_ms"));
        let parsed = parse_ok(&text);
        assert_eq!(parsed.display.hdmi_hpd_wait_ms, 15_000);

        let low = parse_ok(&with_display(&text, "\"hdmi_hpd_wait_ms\": 100"));
        assert_eq!(low.display.hdmi_hpd_wait_ms, 500);
        let low_text = serialize_main(&low).unwrap();
        assert!(low_text.contains("\"hdmi_hpd_wait_ms\": 500"));
        assert!(!low_text.contains("\"hdmi_hpd_wait_ms\": 100"));
        assert_eq!(parse_ok(&low_text).display.hdmi_hpd_wait_ms, 500);

        let high = parse_ok(&with_display(&text, "\"hdmi_hpd_wait_ms\": 40000"));
        assert_eq!(high.display.hdmi_hpd_wait_ms, 30_000);
        let high_text = serialize_main(&high).unwrap();
        assert!(high_text.contains("\"hdmi_hpd_wait_ms\": 30000"));
        assert_eq!(parse_ok(&high_text).display.hdmi_hpd_wait_ms, 30_000);

        let edges = parse_ok(&with_display(&text, "\"hdmi_hpd_wait_ms\": 15000"));
        assert_eq!(edges.display.hdmi_hpd_wait_ms, 15_000);
        assert!(!serialize_main(&edges).unwrap().contains("hdmi_hpd_wait_ms"));
        assert_eq!(
            parse_ok(&with_display(&text, "\"hdmi_hpd_wait_ms\": 500"))
                .display
                .hdmi_hpd_wait_ms,
            500
        );
        assert_eq!(
            parse_ok(&with_display(&text, "\"hdmi_hpd_wait_ms\": 30000"))
                .display
                .hdmi_hpd_wait_ms,
            30_000
        );

        let mut custom = config;
        custom.display.hdmi_hpd_wait_ms = 8_000;
        let custom_text = serialize_main(&custom).unwrap();
        assert!(custom_text.contains("\"hdmi_hpd_wait_ms\": 8000"));
        assert_eq!(parse_ok(&custom_text).display.hdmi_hpd_wait_ms, 8_000);

        let bad = with_display(&text, "\"hdmi_hpd_wait_ms\": \"15000\"");
        assert!(parse_err(&bad).contains("hdmi_hpd_wait_ms"));
    }

    #[test]
    fn fw_reprobe_defaults_rejects_omits_and_round_trips() {
        let config = default_main(defaults());
        assert_eq!(config.display.hdmi_warm_fw_reprobe, 0);
        let text = serialize_main(&config).unwrap();
        assert!(!text.contains("hdmi_warm_fw_reprobe"));
        assert_eq!(parse_ok(&text).display.hdmi_warm_fw_reprobe, 0);

        let zero = parse_ok(&with_display(&text, "\"hdmi_warm_fw_reprobe\": 0"));
        assert_eq!(zero.display.hdmi_warm_fw_reprobe, 0);
        assert!(!serialize_main(&zero)
            .unwrap()
            .contains("hdmi_warm_fw_reprobe"));

        for mode in [1u8, 2] {
            let loaded = parse_ok(&with_display(
                &text,
                &format!("\"hdmi_warm_fw_reprobe\": {mode}"),
            ));
            assert_eq!(loaded.display.hdmi_warm_fw_reprobe, mode);
            let written = serialize_main(&loaded).unwrap();
            assert!(written.contains(&format!("\"hdmi_warm_fw_reprobe\": {mode}")));
            assert_eq!(parse_ok(&written).display.hdmi_warm_fw_reprobe, mode);
        }

        let err = parse_err(&with_display(&text, "\"hdmi_warm_fw_reprobe\": 3"));
        assert!(err.contains("hdmi_warm_fw_reprobe"));
        assert!(err.contains("0..=2"));
        let bad = with_display(&text, "\"hdmi_warm_fw_reprobe\": \"1\"");
        assert!(parse_err(&bad).contains("hdmi_warm_fw_reprobe"));
    }

    #[test]
    fn warm_native_defaults_to_zero_and_is_omitted() {
        let config = default_main(defaults());
        assert_eq!(config.display.hdmi_warm_native, 0);
        let text = serialize_main(&config).unwrap();
        assert!(!text.contains("hdmi_warm_native"));
        assert_eq!(parse_ok(&text).display.hdmi_warm_native, 0);

        let zero =
            parse_ok(&text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 0"));
        assert_eq!(zero.display.hdmi_warm_native, 0);
        assert!(!serialize_main(&zero).unwrap().contains("hdmi_warm_native"));

        let one =
            parse_ok(&text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 1"));
        assert_eq!(one.display.hdmi_warm_native, 1);
        assert!(serialize_main(&one)
            .unwrap()
            .contains("\"hdmi_warm_native\": 1"));

        let two =
            parse_ok(&text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 2"));
        assert_eq!(two.display.hdmi_warm_native, 2);
        assert!(serialize_main(&two)
            .unwrap()
            .contains("\"hdmi_warm_native\": 2"));

        let err =
            parse_err(&text.replace("\"hdmi\": 0", "\"hdmi\": 0,\n    \"hdmi_warm_native\": 3"));
        assert!(err.contains("hdmi_warm_native"));
        assert!(err.contains("0..=2"));
    }

    #[test]
    fn contiguous_netmasks_load_and_holey_masks_are_rejected() {
        let text = sample();
        assert!(!text.contains("watchdog"));
        for mask in [
            "255.255.255.0",
            "255.255.0.0",
            "255.0.0.0",
            "255.255.255.128",
            "255.255.255.252",
            "255.255.255.255",
        ] {
            let loaded = parse_ok(&text.replace("255.255.255.0", mask));
            match loaded.network.mode {
                NetMode::Static { netmask, .. }
                | NetMode::Dhcp {
                    fallback_netmask: netmask,
                    ..
                } => {
                    assert_eq!(netmask, crate::ipv4(mask).unwrap(), "{mask}");
                }
            }
        }
        for mask in ["255.0.255.0", "0.255.255.0", "255.255.0.255"] {
            let err = parse_err(&text.replace("255.255.255.0", mask));
            assert!(err.contains("netmask"), "mask {mask}: {err}");
            assert!(
                parse_legacy(
                    &format!("mode=static\nip=10.0.2.15\nnetmask={mask}\ngateway=10.0.2.2\n"),
                    defaults()
                )
                .is_none(),
                "legacy {mask}"
            );
        }
        let legacy = parse_legacy(
            "mode=static\nip=10.0.2.15\nnetmask=255.255.0.0\ngateway=10.0.2.2\n",
            defaults(),
        )
        .unwrap();
        match legacy.network.mode {
            NetMode::Static { netmask, .. } => assert_eq!(netmask, [255, 255, 0, 0]),
            NetMode::Dhcp { .. } => panic!("expected static"),
        }
    }

    #[test]
    fn dhcp_loads_without_static_addresses_and_keeps_valid_ones() {
        let omitted = dhcp_text(r#""mode":"dhcp","timeout_ms":3000"#);
        match parse_ok(&omitted).network.mode {
            NetMode::Dhcp {
                fallback_ip,
                fallback_netmask,
                fallback_gateway,
                ..
            } => {
                assert_eq!(fallback_ip, [10, 0, 2, 15]);
                assert_eq!(fallback_netmask, [255, 255, 255, 0]);
                assert_eq!(fallback_gateway, [10, 0, 2, 2]);
            }
            NetMode::Static { .. } => panic!("expected dhcp"),
        }

        let empty =
            dhcp_text(r#""mode":"dhcp","ip":"","netmask":"","gateway":"","timeout_ms":3000"#);
        match parse_ok(&empty).network.mode {
            NetMode::Dhcp { fallback_ip, .. } => assert_eq!(fallback_ip, [10, 0, 2, 15]),
            NetMode::Static { .. } => panic!("expected dhcp"),
        }

        let kept = dhcp_text(
            r#""mode":"dhcp","ip":"192.168.1.10","netmask":"255.255.255.0","gateway":"192.168.1.1","timeout_ms":3000"#,
        );
        match parse_ok(&kept).network.mode {
            NetMode::Dhcp {
                fallback_ip,
                fallback_gateway,
                ..
            } => {
                assert_eq!(fallback_ip, [192, 168, 1, 10]);
                assert_eq!(fallback_gateway, [192, 168, 1, 1]);
            }
            NetMode::Static { .. } => panic!("expected dhcp"),
        }
    }

    #[test]
    fn static_still_requires_valid_addresses() {
        assert!(parse_main(
            &dhcp_text(r#""mode":"static","timeout_ms":3000"#),
            defaults(),
            no_collide
        )
        .is_err());
        assert!(parse_main(
            &dhcp_text(r#""mode":"static","ip":"","netmask":"","gateway":"","timeout_ms":3000"#),
            defaults(),
            no_collide
        )
        .is_err());
        assert!(parse_main(
            &dhcp_text(
                r#""mode":"static","ip":"999.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#
            ),
            defaults(),
            no_collide
        )
        .is_err());
        match parse_ok(&dhcp_text(
            r#""mode":"static","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#,
        ))
        .network
        .mode
        {
            NetMode::Static { ip, .. } => assert_eq!(ip, [10, 0, 2, 15]),
            NetMode::Dhcp { .. } => panic!("expected static"),
        }
    }

    #[test]
    fn missing_log_jsn_recovers_logc_old() {
        let old = "{\n  \"version\": 1,\n  \"max_bytes\": 8192,\n  \"archives\": 2\n}\n";
        assert!(logc_old_can_restore(true, Some(old)));
        assert_eq!(log_from_text(old).unwrap(), (8192, 2));
        assert!(logc_old_can_restore(true, Some(crate::DEFAULT_LOG_JSON)));
        assert!(!logc_old_can_restore(true, None));
        assert!(!logc_old_can_restore(false, Some(old)));
        assert!(!logc_old_can_restore(true, Some("not json")));
    }

    #[test]
    fn network_revert_keeps_intervening_non_network_writes() {
        let backup_cfg = default_main(defaults());
        let backup = serialize_main(&backup_cfg).unwrap();
        let mut current_cfg = default_main(defaults());
        current_cfg.network.mode = NetMode::Static {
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
        let current = serialize_main(&current_cfg).unwrap();
        let restored = revert_network(&backup, Some(&current));
        assert!(restored.starts_with("{\n"));
        assert!(restored.contains('\n'));
        let parsed = parse_ok(&restored);
        let backup_loaded = parse_ok(&backup);
        match (parsed.network.mode, backup_loaded.network.mode) {
            (
                NetMode::Dhcp {
                    fallback_ip: got, ..
                },
                NetMode::Dhcp {
                    fallback_ip: expect,
                    ..
                },
            ) => assert_eq!(got, expect),
            (NetMode::Static { ip: got, .. }, NetMode::Static { ip: expect, .. }) => {
                assert_eq!(got, expect);
            }
            _ => panic!("network mode should match CONFIG.BAK"),
        }
        match parsed.network.mode {
            NetMode::Static { ip, .. } => assert_ne!(ip, [10, 0, 2, 20]),
            NetMode::Dhcp { fallback_ip, .. } => assert_ne!(fallback_ip, [10, 0, 2, 20]),
        }
        assert!(parsed
            .dns
            .records
            .iter()
            .any(|record| record.name == "added.local"));
        assert!(parsed.display.vnc);
        assert_eq!(parsed.dns.cache_size, 512);
        assert_eq!(revert_network(&backup, Some("not json")), backup);
        assert_eq!(revert_network(&backup, None), backup);
    }

    #[test]
    fn upload_len_unknown_keys_duplicates_and_wrong_types() {
        assert!(upload_len_ok(&"a".repeat(crate::UPLOAD_MAX)).is_ok());
        assert_eq!(
            upload_len_ok(&"a".repeat(crate::UPLOAD_MAX + 1)).unwrap_err(),
            "upload exceeds 4096 bytes"
        );
        assert_eq!(parse_err("{}"), "version: missing field");
        assert!(parse_err("[]").contains("expected object"));
        assert!(parse_err("{").contains("malformed"));
        assert!(parse_main(r#"{"version":1,"version":1}"#, defaults(), no_collide).is_err());

        let text = sample();
        for (from, to, needle) in [
            ("\"hdmi\": 0", "\"hdmi\": 0, \"extra\": 1", "display.extra"),
            (
                "\"timeout_ms\": 3000",
                "\"timeout_ms\": 3000, \"extra\": 1",
                "network.extra",
            ),
            (
                "\"cache_size\": 1024",
                "\"cache_size\": 1024, \"extra\": 1",
                "dns.extra",
            ),
            ("\"port\": 80", "\"port\": 80, \"extra\": 1", "http.extra"),
            ("\"serve\": 1", "\"serve\": 1, \"extra\": 1", "ntp.extra"),
        ] {
            let err = parse_err(&text.replace(from, to));
            assert!(err.contains(needle) && err.contains("unknown"), "{err}");
        }
        let unknown_top = text.replacen('{', "{\"extra\":1,", 1);
        assert!(parse_err(&unknown_top).contains("unknown"));

        assert!(parse_err(&text.replace("\"port\": 80", "\"port\": \"80\"")).contains("http.port"));
        assert!(
            parse_err(&text.replace("\"cache_size\": 1024", "\"cache_size\": true"))
                .contains("dns.cache_size")
        );
        assert!(
            parse_err(&text.replace("\"mode\": \"static\"", "\"mode\": 1"))
                .contains("network.mode")
        );
    }

    #[test]
    fn field_bounds_and_apply_only_checks() {
        let text = sample();
        assert!(
            parse_err(&text.replace("\"cache_size\": 1024", "\"cache_size\": 0"))
                .contains("cache_size")
        );
        assert!(
            parse_ok(&text.replace("\"cache_size\": 1024", "\"cache_size\": 1"))
                .dns
                .cache_size
                == 1
        );
        assert!(
            parse_err(&text.replace("\"cache_size\": 1024", "\"cache_size\": 1025"))
                .contains("cache_size")
        );
        assert!(
            parse_err(&text.replace("\"timeout_ms\": 3000", "\"timeout_ms\": 99"))
                .contains("timeout_ms")
        );
        assert_eq!(
            parse_ok(&text.replace("\"timeout_ms\": 3000", "\"timeout_ms\": 100")).timeout_ms,
            100
        );
        assert!(
            parse_err(&text.replace("\"timeout_ms\": 3000", "\"timeout_ms\": 60001"))
                .contains("timeout_ms")
        );
        assert!(parse_err(&text.replace("\"port\": 80", "\"port\": 0")).contains("http.port"));
        assert_eq!(
            parse_ok(&text.replace("\"port\": 80", "\"port\": 1"))
                .http
                .port,
            1
        );
        assert_eq!(
            parse_ok(&text.replace("\"port\": 80", "\"port\": 65535"))
                .http
                .port,
            65535
        );

        assert_eq!(
            parse_err(&text.replace("\"speed\": 0", "\"speed\": 50")),
            "network.speed: expected 0, 100, or 1000"
        );
        assert_eq!(
            parse_ok(&text.replace("\"speed\": 0", "\"speed\": 100"))
                .network
                .speed_cap,
            100
        );
        assert_eq!(
            parse_ok(&text.replace("\"speed\": 0", "\"speed\": 1000"))
                .network
                .speed_cap,
            1000
        );
        assert_eq!(
            parse_ok(&text.replace("\"arp_secs\": 0", "\"arp_secs\": 60"))
                .network
                .arp_secs,
            60
        );
        assert!(
            parse_err(&text.replace("\"arp_secs\": 0", "\"arp_secs\": 61")).contains("arp_secs")
        );

        assert_eq!(
            parse_ok(&text.replace("\"probe_interval_secs\": 5", "\"probe_interval_secs\": 1"))
                .dns
                .probe_secs,
            1
        );
        assert_eq!(
            parse_ok(&text.replace(
                "\"probe_interval_secs\": 5",
                "\"probe_interval_secs\": 3600"
            ))
            .dns
            .probe_secs,
            3600
        );
        assert!(parse_err(
            &text.replace("\"probe_interval_secs\": 5", "\"probe_interval_secs\": 0")
        )
        .contains("probe_interval_secs"));
        assert!(parse_err(&text.replace(
            "\"probe_interval_secs\": 5",
            "\"probe_interval_secs\": 3601"
        ))
        .contains("probe_interval_secs"));

        let value =
            crate::parse(&text.replace("\"hdmi\": 0", "\"hdmi\": 0, \"hdmi_reset\": 2")).unwrap();
        assert_eq!(
            main_from_value(&value, defaults(), no_collide).unwrap_err(),
            "display.hdmi_reset: out of bounds (0..=1)"
        );
        let value = crate::parse(&sample()).unwrap();
        let mut bare = value.clone();
        if let Value::Object(items) = &mut bare {
            items.retain(|(key, _)| key != "network");
        }
        assert_eq!(
            main_from_value(&bare, defaults(), no_collide).unwrap_err(),
            "network: missing field"
        );
    }

    #[test]
    fn records_labels_upstreams_and_block_urls() {
        let text = sample();
        let with_record = text.replace(
            "\"records\": []",
            "\"records\": [{\"name\":\"a.local\",\"type\":\"A\",\"value\":\"10.0.2.9\",\"ttl\":60}]",
        );
        // default serialize writes pretty records, so replace the default list.
        let parsed = parse_ok(&sample());
        assert_eq!(parsed.dns.records.len(), 3);

        let bad_label = sample().replace("test.local", "bad name");
        assert!(parse_err(&bad_label).contains("dns.records"));

        let dup = sample().replace("pi4.local", "test.local");
        assert!(parse_err(&dup).contains("duplicate"));

        let bad_a = sample().replace("192.168.1.100", "not-an-ip");
        assert!(parse_err(&bad_a).contains("ipv4"));

        let plus = sample().replace("8.8.8.8", "+8.8.8.8");
        assert!(parse_err(&plus).contains("upstreams"));

        assert!(record_label_ok("a"));
        assert!(record_label_ok(&"a".repeat(64)));
        assert!(!record_label_ok(""));
        assert!(!record_label_ok(&"a".repeat(65)));
        assert!(record_label_ok("A.b-c:d"));
        assert!(!record_label_ok("a_b"));
        assert!(!record_label_ok("café"));
        assert!(!record_label_ok("a b"));

        assert!(names_eq("Host.Local.", "host.local"));
        assert!(!names_eq("a", "b"));
        assert!(vnc_password_ok(""));
        assert!(vnc_password_ok("12345678"));
        assert!(!vnc_password_ok("123456789"));
        assert!(!vnc_password_ok("bad\npass"));

        let block = format!(
            "{},\n  \"block\": {{\n    \"enabled\": 1,\n    \"refresh_secs\": 86400,\n    \"urls\": [\"http://a.example/list\", \"http://a.example/list\"],\n    \"allow\": []\n  }}\n}}",
            sample().trim_end().trim_end_matches('}')
        );
        assert_eq!(
            parse_main(&block, defaults(), collide_same).unwrap_err(),
            "block.urls: filename collision"
        );
        assert!(parse_main(&block, defaults(), no_collide).is_ok());
        let _ = with_record;
    }

    #[test]
    fn restart_needed_and_same_mode_cover_each_field() {
        let base = default_main(defaults());
        assert!(!restart_needed(&base, &base));

        let mut port = base.clone();
        port.http.port = 81;
        assert!(restart_needed(&base, &port));

        let mut cache = base.clone();
        cache.dns.cache_size = 512;
        assert!(restart_needed(&base, &cache));

        let mut speed = base.clone();
        speed.network.speed_cap = 100;
        assert!(restart_needed(&base, &speed));

        let mut arp = base.clone();
        arp.network.arp_secs = 2;
        assert!(restart_needed(&base, &arp));

        let mut ip = base.clone();
        ip.network.mode = NetMode::Static {
            ip: [10, 0, 2, 16],
            netmask: [255, 255, 255, 0],
            gateway: [10, 0, 2, 2],
        };
        assert!(restart_needed(&base, &ip));

        let mut user = base.clone();
        user.http.username = String::from("other");
        assert!(!restart_needed(&base, &user));
        let mut reap = base.clone();
        reap.dns.cache_reap_secs = 9;
        assert!(!restart_needed(&base, &reap));
        let mut hdmi = base.clone();
        hdmi.display.hdmi = true;
        assert!(!restart_needed(&base, &hdmi));

        let static_a = NetMode::Static {
            ip: [1, 2, 3, 4],
            netmask: [255, 255, 255, 0],
            gateway: [1, 2, 3, 1],
        };
        let static_b = static_a;
        let static_c = NetMode::Static {
            ip: [1, 2, 3, 5],
            netmask: [255, 255, 255, 0],
            gateway: [1, 2, 3, 1],
        };
        let dhcp = NetMode::Dhcp {
            fallback_ip: [1, 2, 3, 4],
            fallback_netmask: [255, 255, 255, 0],
            fallback_gateway: [1, 2, 3, 1],
            timeout_ms: 3000,
        };
        let dhcp_timeout = NetMode::Dhcp {
            fallback_ip: [1, 2, 3, 4],
            fallback_netmask: [255, 255, 255, 0],
            fallback_gateway: [1, 2, 3, 1],
            timeout_ms: 4000,
        };
        assert!(same_mode(&static_a, &static_b));
        assert!(!same_mode(&static_a, &static_c));
        assert!(!same_mode(&static_a, &dhcp));
        assert!(same_mode(&dhcp, &dhcp));
        assert!(!same_mode(&dhcp, &dhcp_timeout));
        let mut mask = static_a;
        if let NetMode::Static { netmask, .. } = &mut mask {
            *netmask = [255, 255, 0, 0];
        }
        assert!(!same_mode(&static_a, &mask));
        let mut gw = static_a;
        if let NetMode::Static { gateway, .. } = &mut gw {
            *gateway = [9, 9, 9, 9];
        }
        assert!(!same_mode(&static_a, &gw));
    }

    #[test]
    fn ipv4_matches_the_strict_parser_and_log_bounds() {
        for good in ["0.0.0.0", "255.255.255.255", "01.002.3.4", "10.0.2.15"] {
            assert_eq!(crate::ipv4(good).is_some(), true, "{good}");
        }
        for bad in [
            "",
            "1.2.3",
            "1.2.3.4.5",
            "+1.2.3.4",
            "1.2.3.256",
            "1.2.3.04a",
            " 1.2.3.4",
            "1.2.3.4 ",
        ] {
            assert!(crate::ipv4(bad).is_none(), "{bad}");
        }
        assert_eq!(crate::ipv4("01.002.3.4"), Some([1, 2, 3, 4]));

        let value = crate::parse(crate::DEFAULT_LOG_JSON).unwrap();
        assert_eq!(log_numbers(&value).unwrap(), (4096, 3));
        assert!(log_from_text(r#"{"version":1,"max_bytes":4096,"archives":0}"#).is_ok());
        assert!(
            log_from_text(r#"{"version":1,"max_bytes":65536,"archives":16}"#)
                .unwrap_err()
                .contains("1048576")
        );
        assert!(log_from_text(r#"{"version":1,"max_bytes":4095,"archives":3}"#).is_err());
        assert!(log_from_text(r#"{"version":1,"max_bytes":65537,"archives":0}"#).is_err());
        assert!(log_from_text(r#"{"version":1,"max_bytes":4096,"archives":17}"#).is_err());
        let missing = crate::parse(r#"{"version":1,"archives":3}"#).unwrap();
        assert_eq!(
            log_numbers(&missing).unwrap_err(),
            "max_bytes: missing field"
        );
        let missing_arch = crate::parse(r#"{"version":1,"max_bytes":4096}"#).unwrap();
        assert_eq!(
            log_numbers(&missing_arch).unwrap_err(),
            "archives: missing field"
        );
    }

    #[test]
    fn merge_backup_handles_missing_partial_and_corrupt_docs() {
        let backup = sample();
        let mut current_cfg = default_main(defaults());
        current_cfg.display.hdmi = true;
        let current = serialize_main(&current_cfg).unwrap();
        let merged = merge_backup_network(&backup, &current).unwrap();
        assert!(parse_ok(&merged).display.hdmi);
        assert!(merge_backup_network("not json", &current).is_none());
        assert!(merge_backup_network(&backup, "not json").is_none());
        assert!(merge_backup_network("{}", &current).is_none());
        assert!(merge_backup_network(&backup, "[]").is_none());
        let no_net = current.replace("\"network\":", "\"network_x\":");
        // current without a network key still receives the backup network.
        let stripped = {
            let mut value = crate::parse(&current).unwrap();
            if let Value::Object(items) = &mut value {
                items.retain(|(key, _)| key != "network");
            }
            crate::format_document(&value).unwrap()
        };
        let merged = merge_backup_network(&backup, &stripped).unwrap();
        assert!(crate::parse(&merged).unwrap().get("network").is_some());
        assert_eq!(revert_network(&backup, Some("[]")), backup);
        let _ = no_net;
        assert!(text_has_block(&backup) == false);
        let with_block = format!(
            "{},\n  \"block\": {{\"enabled\": 0, \"refresh_secs\": 86400, \"urls\": [], \"allow\": []}}\n}}",
            backup.trim_end().trim_end_matches('}')
        );
        assert!(text_has_block(&with_block));
        assert!(!text_has_block("not json"));
    }

    #[test]
    fn optional_sections_round_trip_and_legacy_keys() {
        let mut config = default_main(defaults());
        config.board_detect = false;
        config.display.hdmi_reset = true;
        config.display.hdmi_skip_phy_powerdown = true;
        config.display.hdmi_warm_reboot_mode = 1;
        config.display.hdmi_reboot_notify = false;
        config.watchdog.enabled = true;
        config.watchdog.target = String::from("10.0.2.2");
        config.block.enabled = true;
        config.block.lists.push(BlockList {
            url: String::from("http://example.com/hosts"),
            note: String::new(),
            enabled: true,
        });
        config.ntp.serve = false;
        let text = serialize_main(&config).unwrap();
        let loaded = parse_ok(&text);
        assert!(!loaded.board_detect);
        assert!(loaded.display.hdmi_reset);
        assert!(loaded.display.hdmi_skip_phy_powerdown);
        assert_eq!(loaded.display.hdmi_warm_reboot_mode, 1);
        assert!(!loaded.display.hdmi_reboot_notify);
        assert!(loaded.watchdog.enabled);
        assert!(loaded.block.enabled);
        assert!(!loaded.ntp.serve);
        assert_eq!(loaded.block.active_urls(), vec!["http://example.com/hosts"]);
        assert_eq!(loaded.block.every_url().len(), 1);

        let legacy = parse_legacy(
            "# c\nmode=DHCP\nip=10.0.2.15\nnetmask=255.255.255.0\ngateway=10.0.2.2\ntimeout_ms=4000\nupstream=1.1.1.1\ncache=8\ncache_reap=9\nblock=ads.local\nuser=root\npass=secret\nport=8080\nrecord=x.local A 10.0.2.8 30\nunknown=1\n",
            defaults(),
        )
        .unwrap();
        match legacy.network.mode {
            NetMode::Dhcp { timeout_ms, .. } => assert_eq!(timeout_ms, 4000),
            NetMode::Static { .. } => panic!("expected dhcp"),
        }
        assert_eq!(legacy.dns.upstreams, vec![[1, 1, 1, 1]]);
        assert_eq!(legacy.http.port, 8080);
        assert!(parse_legacy("mode=static\nbadline\n", defaults()).is_none());
        assert!(parse_legacy("ip=+10.0.2.15\n", defaults()).is_none());

        assert_eq!(RecordType::parse("aaaa"), Some(RecordType::AAAA));
        assert_eq!(RecordType::parse("PTR"), Some(RecordType::PTR));
        assert_eq!(RecordType::parse("ptr"), Some(RecordType::PTR));
        assert_eq!(RecordType::A.as_str(), "A");
        assert_eq!(RecordType::AAAA.as_str(), "AAAA");
        assert_eq!(RecordType::CNAME.as_str(), "CNAME");
        assert_eq!(RecordType::PTR.as_str(), "PTR");
        assert!(RecordType::parse("MX").is_none());
    }

    fn apply_value(text: &str) -> Result<MainConfig, String> {
        main_from_value(&crate::parse(text).unwrap(), defaults(), no_collide)
    }

    #[test]
    fn main_from_value_keeps_restore_errors_and_optional_lists() {
        let base = sample();
        assert_eq!(
            apply_value(r#"{"network":{},"http":{},"display":{}}"#).unwrap_err(),
            "dns: missing field"
        );
        assert_eq!(
            apply_value(r#"{"network":{},"dns":{},"display":{}}"#).unwrap_err(),
            "http: missing field"
        );
        assert_eq!(
            apply_value(r#"{"network":{"mode":"static","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2"},"dns":{},"http":{"username":"admin","password":"admin"}}"#).unwrap_err(),
            "display: missing field"
        );

        let dhcp = apply_value(&dhcp_text(
            r#""mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#,
        ))
        .unwrap();
        match dhcp.network.mode {
            NetMode::Dhcp { fallback_ip, .. } => assert_eq!(fallback_ip, [10, 0, 2, 15]),
            NetMode::Static { .. } => panic!("expected dhcp"),
        }
        assert!(apply_value(&dhcp_text(
            r#""mode":"dhcp","ip":"bad","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#
        ))
        .is_err());
        assert!(apply_value(&dhcp_text(
            r#""mode":"static","ip":"10.0.2.15","netmask":"255.0.255.0","gateway":"10.0.2.2","timeout_ms":3000"#
        ))
        .unwrap_err()
        .contains("netmask"));
        assert!(apply_value(&dhcp_text(
            r#""mode":"static","ip":"nope","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000"#
        ))
        .unwrap_err()
        .contains("ip"));

        let arp = base.replace("\"arp_secs\": 0", "\"arp_secs\": 61");
        assert_eq!(
            apply_value(&arp).unwrap_err(),
            "network.arp_secs: expected 0..=60"
        );
        assert!(
            apply_value(&base.replace("\"username\": \"admin\"", "\"username\": \"\""))
                .unwrap_err()
                .contains("username")
        );
        assert!(
            apply_value(&base.replace("\"password\": \"admin\"", "\"password\": \"\""))
                .unwrap_err()
                .contains("password")
        );
        let probe = base.replace("\"probe_interval_secs\": 5", "\"probe_interval_secs\": 0");
        assert!(apply_value(&probe)
            .unwrap_err()
            .contains("probe_interval_secs"));

        let listed = base.replace("\"blocklist\": []", "\"blocklist\": [\"ads.local\"]");
        assert_eq!(
            parse_ok(&listed).dns.blocklist,
            vec!["ads.local".to_string()]
        );
        assert!(
            apply_value(&base.replace("\"blocklist\": []", "\"blocklist\": [\"bad name\"]"))
                .unwrap_err()
                .contains("blocklist")
        );

        let bad_type = base.replace("\"type\": \"A\"", "\"type\": \"MX\"");
        assert!(apply_value(&bad_type).unwrap_err().contains("type"));

        let detect = format!(
            "{},\n  \"board\": {{ \"detect\": 2 }}\n}}",
            base.trim_end().trim_end_matches('}')
        );
        assert_eq!(
            apply_value(&detect).unwrap_err(),
            "board.detect: out of bounds (0..=1)"
        );
        assert!(
            !parse_ok(&format!(
                "{},\n  \"board\": {{ \"detect\": 0 }}\n}}",
                base.trim_end().trim_end_matches('}')
            ))
            .board_detect
        );
        assert!(
            parse_ok(&format!(
                "{},\n  \"board\": {{ \"detect\": 1 }}\n}}",
                base.trim_end().trim_end_matches('}')
            ))
            .board_detect
        );

        for (key, on) in [
            ("hdmi_skip_phy_powerdown", 1),
            ("hdmi_warm_reboot_mode", 2),
            ("hdmi_reboot_notify", 0),
            ("hdmi_warm_rebringup", 1),
            ("hdmi_reset", 1),
        ] {
            let text = with_display(&base, &format!("\"{key}\": {on}"));
            let loaded = parse_ok(&text);
            let written = serialize_main(&loaded).unwrap();
            assert!(written.contains(key), "{key}");
        }
        assert!(
            apply_value(&with_display(&base, "\"hdmi_skip_phy_powerdown\": 2"))
                .unwrap_err()
                .contains("hdmi_skip_phy_powerdown")
        );
        assert!(
            apply_value(&with_display(&base, "\"hdmi_warm_reboot_mode\": 3"))
                .unwrap_err()
                .contains("hdmi_warm_reboot_mode")
        );
        assert!(
            apply_value(&with_display(&base, "\"hdmi_reboot_notify\": 2"))
                .unwrap_err()
                .contains("hdmi_reboot_notify")
        );
        assert!(
            apply_value(&with_display(&base, "\"hdmi_warm_rebringup\": 2"))
                .unwrap_err()
                .contains("hdmi_warm_rebringup")
        );
        assert!(
            apply_value(&with_display(&base, "\"hdmi_warm_fw_reprobe\": 3"))
                .unwrap_err()
                .contains("hdmi_warm_fw_reprobe")
        );
        assert!(apply_value(&with_display(&base, "\"hdmi_warm_native\": 3"))
            .unwrap_err()
            .contains("hdmi_warm_native"));
        assert!(apply_value(
            &base.replace("\"vnc_password\": \"\"", "\"vnc_password\": \"123456789\"")
        )
        .unwrap_err()
        .contains("vnc_password"));

        let block = format!(
            "{},\n  \"block\": {{\n    \"enabled\": 1,\n    \"refresh_secs\": 86400,\n    \"urls\": [\"ftp://example.com/list\"],\n    \"allow\": [\"ok.local\"]\n  }}\n}}",
            base.trim_end().trim_end_matches('}')
        );
        assert!(apply_value(&block).unwrap_err().contains("block.urls"));
        let allow_bad = format!(
            "{},\n  \"block\": {{\n    \"enabled\": 0,\n    \"refresh_secs\": 86400,\n    \"urls\": [],\n    \"allow\": [\"\"]\n  }}\n}}",
            base.trim_end().trim_end_matches('}')
        );
        assert!(apply_value(&allow_bad).unwrap_err().contains("block.allow"));
        let allow_ok = format!(
            "{},\n  \"block\": {{\n    \"enabled\": 1,\n    \"refresh_secs\": 3600,\n    \"urls\": [\"https://example.com/a\"],\n    \"allow\": [\"ok.local\"]\n  }}\n}}",
            base.trim_end().trim_end_matches('}')
        );
        let loaded = parse_ok(&allow_ok);
        assert_eq!(loaded.block.allow, vec!["ok.local".to_string()]);
        let written = serialize_main(&loaded).unwrap();
        assert!(written.contains("ok.local"));

        let mut disabled = loaded.clone();
        disabled.block.lists[0].enabled = false;
        disabled.block.lists.push(BlockList {
            url: String::from("http://example.com/b"),
            note: String::new(),
            enabled: true,
        });
        let written = serialize_main(&disabled).unwrap();
        assert!(written.contains("example.com/b"));
        assert!(!written.contains("https://example.com/a"));

        let ntp_bad = base.replace("0.pool.ntp.org", "bad host");
        assert!(apply_value(&ntp_bad).unwrap_err().contains("ntp.servers"));
        let ntp_empty = base.replace(
            "\"servers\": [\n      \"0.pool.ntp.org\",\n      \"1.pool.ntp.org\",\n      \"2.pool.ntp.org\"\n    ]",
            "\"servers\": []",
        );
        assert_eq!(
            apply_value(&ntp_empty).unwrap_err(),
            "ntp.servers: missing field"
        );

        let mut dhcp_cfg = default_main(defaults());
        dhcp_cfg.network.mode = NetMode::Dhcp {
            fallback_ip: [10, 0, 2, 15],
            fallback_netmask: [255, 255, 255, 0],
            fallback_gateway: [10, 0, 2, 2],
            timeout_ms: 4000,
        };
        dhcp_cfg.dns.blocklist.push(String::from("ads.local"));
        dhcp_cfg.timeout_ms = 4000;
        let dhcp_text_out = serialize_main(&dhcp_cfg).unwrap();
        assert!(dhcp_text_out.contains("\"mode\": \"dhcp\""));
        assert!(dhcp_text_out.contains("ads.local"));
        match parse_ok(&dhcp_text_out).network.mode {
            NetMode::Dhcp { timeout_ms, .. } => assert_eq!(timeout_ms, 4000),
            NetMode::Static { .. } => panic!("expected dhcp"),
        }

        let low = parse_legacy("cache=0\ncache_reap=0\n", defaults()).unwrap();
        assert_eq!(low.dns.cache_size, crate::CACHE_MIN as usize);
        assert_eq!(low.dns.cache_reap_secs, crate::REAP_MIN);
        let high = parse_legacy("cache=9999\ncache_reap=9999\n", defaults()).unwrap();
        assert_eq!(high.dns.cache_size, crate::CACHE_MAX as usize);
        assert_eq!(high.dns.cache_reap_secs, crate::REAP_MAX);
        assert!(parse_legacy("gateway=1.2.3.4\n", defaults()).is_some());
        assert!(parse_legacy("upstream=9.9.9.9\n", defaults()).is_some());
        let skipped = parse_legacy(
            "record=bad_name A 10.0.2.8 30\nrecord=ok.local A not-an-ip 30\nrecord=ptr.local PTR 1.2.3.4\n",
            defaults(),
        )
        .unwrap();
        assert_eq!(skipped.dns.records.len(), 1);
        assert_eq!(skipped.dns.records[0].record_type, RecordType::PTR);
        let blocked = parse_legacy("block=ok.local\nblock=bad name\n", defaults()).unwrap();
        assert_eq!(blocked.dns.blocklist, vec!["ok.local".to_string()]);
    }
}
