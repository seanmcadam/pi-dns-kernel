//! Shared JSON parse, serialize, and schema checks.
//!
//! Every config file is a JSON object with a `version` field. A document is
//! accepted only when it is well formed, every required field is present, each
//! value has the right type and lies inside its bounds, and no key is unknown.
//! Callers apply cross-field rules, such as the log-file budget, after this
//! check and before anything is written. A saved `CONFIG.JSN` is pretty-printed
//! when that text still fits in [`UPLOAD_MAX`]. A larger pretty form is stored
//! compact instead of being truncated, and the HTTP body limit stays 4096.
//! `BLOCK.JSN` is a separate document. It is always pretty-printed, up to
//! [`BLOCK_DOC_MAX`], because a few dozen lists do not fit in 4096 bytes.
//! The block page restores that file on its own route. A Pi-hole
//! `adlists.list` paste uses [`ADLISTS_TEXT_MAX`] on its own route. Every
//! other HTTP body stays at [`UPLOAD_MAX`].

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub mod apply;
pub mod first_boot;
pub mod main_load;
pub mod watchdog;

pub const SCHEMA_VERSION: u64 = 1;
pub const UPLOAD_MAX: usize = 4096;

/// Canonical `LOG.JSN` written when the file is missing. Version 1,
/// `max_bytes` 4096, `archives` 3.
pub const DEFAULT_LOG_JSON: &str =
    "{\n  \"version\": 1,\n  \"max_bytes\": 4096,\n  \"archives\": 3\n}\n";

/// Compact development `CONFIG.JSN` used by first-boot setup and tests.
pub(crate) const DEFAULT_MAIN_JSON: &str = r#"{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}}"#;

/// Active log file size, in bytes.
pub const LOG_MIN_BYTES: u64 = 4096;
pub const LOG_MAX_BYTES: u64 = 65_536;
/// Rotated files kept beside the active log. `0` truncates in place.
pub const LOG_MAX_ARCHIVES: u64 = 16;
/// `max_bytes * (archives + 1)` must fit this, which is well under the
/// smallest FAT image we boot (8 MiB on the raspi4b test card).
pub const LOG_MAX_TOTAL: u64 = 1_048_576;

/// DNS cache slots. Each slot reserves 800 bytes plus a bucket word, and the
/// DNS task heap is 1536 KiB with five 16 KiB thread stacks, so 1024 is the
/// largest pool that still leaves room for packets.
pub const CACHE_MIN: u64 = 1;
pub const CACHE_MAX: u64 = 1024;
pub const CACHE_DEFAULT: u64 = 1024;
/// How often the DNS task returns expired cache slots to the free list.
pub const REAP_MIN: u64 = 1;
pub const REAP_MAX: u64 = 3_600;
pub const REAP_DEFAULT: u64 = 5;
/// How often the DNS task probes each upstream. A missing key keeps 5.
pub const PROBE_MIN: u64 = 1;
pub const PROBE_MAX: u64 = 3_600;
pub const PROBE_DEFAULT: u64 = 5;
pub const RECORD_MAX: usize = 64;
pub const UPSTREAM_MAX: usize = 8;
pub const BLOCK_MAX: usize = 32;
pub const NAME_MAX: usize = 64;
pub const SECRET_MAX: usize = 32;
/// Longest username or password the auth syscall will compare. A longer
/// guess is rejected before [`constant_time_eq`]. The walk is always this
/// many bytes, so a short guess and a long guess take the same number of
/// steps.
pub const AUTH_SECRET_MAX: usize = 64;

/// Compare `secret` and `guess` without stopping at the first mismatch.
///
/// The loop always runs [`AUTH_SECRET_MAX`] times. It does not finish early
/// when a byte differs, and it does not read past that bound, so the number
/// of steps does not follow the length of `guess`. A length difference is
/// mixed into the accumulator. Inputs longer than the bound do not match.
#[inline(never)]
pub fn constant_time_eq(secret: &[u8], guess: &[u8]) -> bool {
    let mut acc = length_mix(secret.len(), guess.len());
    let mut index = 0;
    while index < AUTH_SECRET_MAX {
        acc |= masked_byte(secret, index) ^ masked_byte(guess, index);
        // SAFETY: `acc` is a local byte. A volatile store keeps this step in
        // the walk so the compiler cannot turn the loop into an early-exit
        // compare.
        unsafe {
            core::ptr::write_volatile(&mut acc, acc);
        }
        index += 1;
    }
    // SAFETY: same local byte. The read is the result of every step above.
    unsafe { core::ptr::read_volatile(&acc) == 0 }
}

fn length_mix(left: usize, right: usize) -> u8 {
    let mut acc = 0u8;
    let diff = left ^ right;
    let mut shift = 0u32;
    while shift < usize::BITS {
        acc |= ((diff >> shift) & 0xff) as u8;
        shift += 8;
    }
    acc |= u8::from(left > AUTH_SECRET_MAX);
    acc |= u8::from(right > AUTH_SECRET_MAX);
    acc
}

/// One byte of `bytes`, or 0 when `index` is past the end. Every call reads
/// one byte. The extra reads are a stack zero, so a short slice does not
/// skip the load.
fn masked_byte(bytes: &[u8], index: usize) -> u8 {
    let dummy = 0u8;
    let in_range = index < bytes.len();
    let ptr = if in_range {
        // SAFETY: `index` is inside `bytes`, so the offset stays in range.
        unsafe { bytes.as_ptr().add(index) }
    } else {
        &dummy
    };
    // SAFETY: `ptr` is either a byte of `bytes` or the local `dummy`.
    let raw = unsafe { core::ptr::read_volatile(ptr) };
    raw & u8::from(in_range).wrapping_neg()
}

pub const TTL_MAX: u64 = 86_400;
pub const PORT_MAX: u64 = 65_535;
/// VNC listens here unless `display.vnc_port` says otherwise.
pub const VNC_PORT_DEFAULT: u64 = 5900;
/// RFB password, zero means no authentication. Eight bytes is the DES key.
pub const VNC_PASS_MAX: usize = 8;
/// `display.hdmi_hpd_wait_ms`. A missing key means [`HDMI_HPD_WAIT_DEFAULT_MS`].
/// The kernel clamps a stored integer into this window and omits the key
/// when it writes the default back.
pub const HDMI_HPD_WAIT_MIN_MS: u64 = 500;
pub const HDMI_HPD_WAIT_MAX_MS: u64 = 30_000;
pub const HDMI_HPD_WAIT_DEFAULT_MS: u64 = 15_000;

/// Clamp `display.hdmi_hpd_wait_ms` into [`HDMI_HPD_WAIT_MIN_MS`]..=[`HDMI_HPD_WAIT_MAX_MS`].
pub fn clamp_hdmi_hpd_wait_ms(ms: u64) -> u64 {
    ms.clamp(HDMI_HPD_WAIT_MIN_MS, HDMI_HPD_WAIT_MAX_MS)
}
pub const TIMEOUT_MIN: u64 = 100;
pub const TIMEOUT_MAX: u64 = 60_000;
/// SNTP servers. Missing `ntp` means these three, a one hour interval, and
/// the LAN server enabled.
pub const NTP_SERVER_MAX: usize = 4;
pub const NTP_NAME_MAX: usize = 64;
pub const NTP_INTERVAL_MIN: u64 = 30;
pub const NTP_INTERVAL_MAX: u64 = 86_400;
pub const NTP_INTERVAL_DEFAULT: u64 = 3_600;
pub const NTP_DEFAULT_SERVERS: &[&str] = &["0.pool.ntp.org", "1.pool.ntp.org", "2.pool.ntp.org"];
/// Ping watchdog. Missing `watchdog` means disabled, interval 30 s, timeout
/// 900 s, and a 60 s boot grace. The object is omitted from `CONFIG.JSN`
/// while those defaults hold and the watchdog stays off.
pub const WATCHDOG_TARGET_MAX: usize = 15;
/// Downloaded block lists. Missing `block` means off, no URLs, a 24 hour
/// refresh, and an empty allow list. `dns.blocklist` is still the small
/// exact-name list and is unrelated.
///
/// `CONFIG.JSN`'s `block.urls` stays at [`BLOCK_URL_MAX`]. The backup kernel
/// still boots that file and rejects a longer array. `BLOCK.JSN` holds the
/// lists the blocker actually uses.
pub const BLOCK_URL_MAX: usize = 8;
pub const BLOCK_URL_LEN: usize = 160;
pub const BLOCK_ALLOW_MAX: usize = 32;
pub const BLOCK_ALLOW_LEN: usize = 253;
pub const BLOCK_REFRESH_MIN: u64 = 3_600;
pub const BLOCK_REFRESH_MAX: u64 = 604_800;
pub const BLOCK_REFRESH_DEFAULT: u64 = 86_400;
/// `BLOCK.JSN` schema. Separate from [`SCHEMA_VERSION`], which stays 1.
pub const BLOCK_SCHEMA_VERSION: u64 = 2;
/// Lists in `BLOCK.JSN`. Sixty-four is eight times the old URL cap: enough
/// for a few dozen subscriptions. The millions of names stay in the
/// downloaded files, not in this document. Same number as `blocklist::LIST_CAP`.
pub const BLOCK_LIST_MAX: usize = 64;
/// Packed status-row error text. Same ceiling the blocker notes.
pub const BLOCK_ERR_LEN: usize = 48;
/// Syscall 80 op 4 blob: 48-byte header plus one max-length row per list.
/// The old 2048-byte buffers held eight max-length rows.
pub const BLOCK_STATS_MAX: usize = 48 + BLOCK_LIST_MAX * (36 + BLOCK_URL_LEN + BLOCK_ERR_LEN);
/// Operator note on one list. Empty when the list is migrated.
pub const BLOCK_NOTE_LEN: usize = 80;
/// Pretty `BLOCK.JSN` ceiling. A full set of 64 lists, max-length ASCII
/// notes, and a full allow list still fits. A note whose characters the
/// pretty-printer writes as `\uXXXX` can push a compact file over this
/// ceiling. That save is rejected and the previous file stays. Other HTTP
/// bodies stay at [`UPLOAD_MAX`]. The block-file route accepts a larger
/// body so this document can be restored.
pub const BLOCK_DOC_MAX: usize = 32 * 1024;
/// Raw Pi-hole `adlists.list` paste. Sixty-four URLs of [`BLOCK_URL_LEN`]
/// plus a newline fit (`64 * 161` is 10304), with room for the `#` header
/// those files carry. A longer paste is rejected whole. The form on the
/// block page is percent-encoded, so that route allows three times this
/// plus a short field overhead.
pub const ADLISTS_TEXT_MAX: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub path: String,
    pub message: String,
}

impl Error {
    pub fn new(path: &str, message: &str) -> Self {
        Self {
            path: path.to_string(),
            message: message.to_string(),
        }
    }

    pub fn text(&self) -> String {
        if self.path.is_empty() || self.path == "$" {
            self.message.clone()
        } else {
            alloc::format!("{}: {}", self.path, self.message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(u64),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        let Value::Object(items) = self else {
            return None;
        };
        items
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }
}

pub enum FieldKind {
    U64 { min: u64, max: u64 },
    Str { min: usize, max: usize },
    Enum(&'static [&'static str]),
    Object(&'static [Field]),
    Array { min: usize, max: usize, of: ArrayOf },
}

pub enum ArrayOf {
    Str { min: usize, max: usize },
    Object(&'static [Field]),
}

pub struct Field {
    pub name: &'static str,
    pub required: bool,
    pub kind: FieldKind,
}

pub fn parse(text: &str) -> Result<Value, Error> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        index: 0,
    };
    parser.skip();
    let value = parser.value()?;
    parser.skip();
    if parser.index != parser.bytes.len() {
        return Err(Error::new("$", "malformed json"));
    }
    Ok(value)
}

/// Pretty-print `value` when the result fits in [`UPLOAD_MAX`].
///
/// Otherwise emit a compact document if that fits. The `Err` path means
/// neither form fits, so the caller must leave the previous file untouched.
/// Strings are escaped without dropping characters. Object key order and
/// array order are kept. `BLOCK.JSN` uses [`format_block_document`] instead,
/// which does not fall back to the compact form.
pub fn format_document(value: &Value) -> Result<String, Error> {
    let mut buf = DocBuf::new();
    write_value(&mut buf, value, 0, true);
    if buf.fail == Fail::None {
        buf.push_str("\n");
    }
    if buf.fail == Fail::None {
        return Ok(buf.out);
    }
    if buf.fail == Fail::Size {
        buf.reset();
        write_value(&mut buf, value, 0, false);
        if buf.fail == Fail::None {
            return Ok(buf.out);
        }
    }
    Err(match buf.fail {
        Fail::Value => Error::new("$", "formatted config cannot preserve a value"),
        Fail::Size | Fail::None => Error::new("$", "formatted config exceeds 4096 bytes"),
    })
}

/// One list inside `BLOCK.JSN`. The strings are borrowed from the caller.
pub struct BlockListIn<'a> {
    pub url: &'a str,
    pub note: &'a str,
    pub enabled: bool,
}

/// A list after merging a `CONFIG.JSN` form post into `BLOCK.JSN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedList {
    pub url: String,
    pub note: String,
    pub enabled: bool,
}

/// `BLOCK.JSN` object. Key order is version, enabled, refresh, lists, allow.
/// Each list is url, note, enabled. `enabled` is 0 or 1, matching the rest
/// of the config files.
pub fn block_value(
    enabled: bool,
    refresh_secs: u64,
    lists: &[BlockListIn<'_>],
    allow: &[&str],
) -> Value {
    let mut lists_out = Vec::new();
    for list in lists {
        lists_out.push(Value::Object(alloc::vec![
            (String::from("url"), Value::String(list.url.to_string())),
            (String::from("note"), Value::String(list.note.to_string())),
            (
                String::from("enabled"),
                Value::Number(u64::from(list.enabled)),
            ),
        ]));
    }
    let mut allow_out = Vec::new();
    for name in allow {
        allow_out.push(Value::String((*name).to_string()));
    }
    Value::Object(alloc::vec![
        (String::from("version"), Value::Number(BLOCK_SCHEMA_VERSION)),
        (String::from("enabled"), Value::Number(u64::from(enabled))),
        (String::from("refresh_secs"), Value::Number(refresh_secs)),
        (String::from("lists"), Value::Array(lists_out)),
        (String::from("allow"), Value::Array(allow_out)),
    ])
}

/// Always pretty-print. A document that does not fit in [`BLOCK_DOC_MAX`]
/// is an error. There is no compact fallback: that fallback exists so a
/// `CONFIG.JSN` upload can stay inside the 4096-byte HTTP body.
pub fn format_block_document(value: &Value) -> Result<String, Error> {
    let mut buf = DocBuf::with_limit(BLOCK_DOC_MAX);
    write_value(&mut buf, value, 0, true);
    if buf.fail == Fail::None {
        buf.push_str("\n");
    }
    if buf.fail == Fail::None {
        return Ok(buf.out);
    }
    Err(match buf.fail {
        Fail::Value => Error::new("$", "formatted block config cannot preserve a value"),
        Fail::Size | Fail::None => Error::new(
            "$",
            &alloc::format!("formatted block config exceeds {BLOCK_DOC_MAX} bytes"),
        ),
    })
}

/// Indent `text` for a page. The upload limit does not apply. A value this
/// parser cannot read is returned unchanged.
pub fn indent_json(text: &str) -> String {
    let Ok(value) = parse(text) else {
        return String::from(text);
    };
    let mut buf = DocBuf::with_limit(16 * 1024);
    write_value(&mut buf, &value, 0, true);
    if buf.fail != Fail::None {
        return String::from(text);
    }
    buf.push_str("\n");
    if buf.fail != Fail::None {
        return String::from(text);
    }
    buf.out
}

pub fn check(value: &Value, fields: &[Field]) -> Result<(), Error> {
    check_object(value, fields, "$")
}

pub fn log_fields() -> &'static [Field] {
    LOG_FIELDS
}

pub fn main_fields() -> &'static [Field] {
    MAIN_FIELDS
}

/// `max_bytes * (archives + 1)` has to stay within [`LOG_MAX_TOTAL`].
pub fn log_budget(max_bytes: u64, archives: u64) -> Result<(), Error> {
    let slots = archives.saturating_add(1);
    let total = max_bytes.saturating_mul(slots);
    if total > LOG_MAX_TOTAL || total / slots != max_bytes {
        return Err(Error::new(
            "max_bytes",
            "out of bounds: max_bytes * (archives + 1) exceeds 1048576",
        ));
    }
    Ok(())
}

const LOG_FIELDS: &[Field] = &[
    Field {
        name: "version",
        required: true,
        kind: FieldKind::U64 {
            min: SCHEMA_VERSION,
            max: SCHEMA_VERSION,
        },
    },
    Field {
        name: "max_bytes",
        required: true,
        kind: FieldKind::U64 {
            min: LOG_MIN_BYTES,
            max: LOG_MAX_BYTES,
        },
    },
    Field {
        name: "archives",
        required: true,
        kind: FieldKind::U64 {
            min: 0,
            max: LOG_MAX_ARCHIVES,
        },
    },
];

const RECORD_FIELDS: &[Field] = &[
    Field {
        name: "name",
        required: true,
        kind: FieldKind::Str {
            min: 1,
            max: NAME_MAX,
        },
    },
    Field {
        name: "type",
        required: true,
        kind: FieldKind::Enum(&["A", "AAAA", "CNAME", "PTR"]),
    },
    Field {
        name: "value",
        required: true,
        kind: FieldKind::Str {
            min: 1,
            max: NAME_MAX,
        },
    },
    Field {
        name: "ttl",
        required: true,
        kind: FieldKind::U64 {
            min: 1,
            max: TTL_MAX,
        },
    },
];

const NET_FIELDS: &[Field] = &[
    Field {
        name: "mode",
        required: true,
        kind: FieldKind::Enum(&["static", "dhcp"]),
    },
    Field {
        name: "ip",
        required: false,
        kind: FieldKind::Str { min: 0, max: 15 },
    },
    Field {
        name: "netmask",
        required: false,
        kind: FieldKind::Str { min: 0, max: 15 },
    },
    Field {
        name: "gateway",
        required: false,
        kind: FieldKind::Str { min: 0, max: 15 },
    },
    Field {
        name: "timeout_ms",
        required: true,
        kind: FieldKind::U64 {
            min: TIMEOUT_MIN,
            max: TIMEOUT_MAX,
        },
    },
    Field {
        name: "speed",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 1000 },
    },
    Field {
        name: "arp_secs",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 60 },
    },
];

const DNS_FIELDS: &[Field] = &[
    Field {
        name: "cache_size",
        required: true,
        kind: FieldKind::U64 {
            min: CACHE_MIN,
            max: CACHE_MAX,
        },
    },
    Field {
        name: "cache_reap_interval_secs",
        required: true,
        kind: FieldKind::U64 {
            min: REAP_MIN,
            max: REAP_MAX,
        },
    },
    Field {
        name: "probe_interval_secs",
        required: false,
        kind: FieldKind::U64 {
            min: PROBE_MIN,
            max: PROBE_MAX,
        },
    },
    Field {
        name: "upstreams",
        required: true,
        kind: FieldKind::Array {
            min: 1,
            max: UPSTREAM_MAX,
            of: ArrayOf::Str { min: 7, max: 15 },
        },
    },
    Field {
        name: "blocklist",
        required: true,
        kind: FieldKind::Array {
            min: 0,
            max: BLOCK_MAX,
            of: ArrayOf::Str {
                min: 1,
                max: NAME_MAX,
            },
        },
    },
    Field {
        name: "records",
        required: true,
        kind: FieldKind::Array {
            min: 0,
            max: RECORD_MAX,
            of: ArrayOf::Object(RECORD_FIELDS),
        },
    },
];

const HTTP_FIELDS: &[Field] = &[
    Field {
        name: "port",
        required: true,
        kind: FieldKind::U64 {
            min: 1,
            max: PORT_MAX,
        },
    },
    Field {
        name: "username",
        required: true,
        kind: FieldKind::Str {
            min: 1,
            max: SECRET_MAX,
        },
    },
    Field {
        name: "password",
        required: true,
        kind: FieldKind::Str {
            min: 1,
            max: SECRET_MAX,
        },
    },
];

const DISPLAY_FIELDS: &[Field] = &[
    Field {
        name: "vnc",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "vnc_port",
        required: true,
        kind: FieldKind::U64 {
            min: 1,
            max: PORT_MAX,
        },
    },
    Field {
        name: "vnc_password",
        required: true,
        kind: FieldKind::Str {
            min: 0,
            max: VNC_PASS_MAX,
        },
    },
    Field {
        name: "hdmi",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "hdmi_reset",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "hdmi_skip_phy_powerdown",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "hdmi_warm_reboot_mode",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 2 },
    },
    Field {
        name: "hdmi_reboot_notify",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "hdmi_warm_rebringup",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    // Any integer is accepted. `clamp_hdmi_hpd_wait_ms` applies 500..=30000.
    // A non-integer still fails, the same as every other integer field.
    Field {
        name: "hdmi_hpd_wait_ms",
        required: false,
        kind: FieldKind::U64 {
            min: 0,
            max: u64::MAX,
        },
    },
    // 0 keeps the 0.2.24 warm path. 1 asks the firmware to allocate a
    // framebuffer after hot-plug is stable. 2 power-cycles the display
    // first. The kernel omits the key when it writes 0.
    Field {
        name: "hdmi_warm_fw_reprobe",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 2 },
    },
    // 0 does nothing. 1 reads the EDID and logs a native modeset plan
    // after stable hot-plug on a Pi 4 warm handover. 2 applies that
    // plan. The kernel omits the key when it writes 0.
    Field {
        name: "hdmi_warm_native",
        required: false,
        kind: FieldKind::U64 { min: 0, max: 2 },
    },
];

const BLOCK_FIELDS: &[Field] = &[
    Field {
        name: "enabled",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "refresh_secs",
        required: true,
        kind: FieldKind::U64 {
            min: BLOCK_REFRESH_MIN,
            max: BLOCK_REFRESH_MAX,
        },
    },
    Field {
        name: "urls",
        required: true,
        kind: FieldKind::Array {
            min: 0,
            max: BLOCK_URL_MAX,
            of: ArrayOf::Str {
                min: 8,
                max: BLOCK_URL_LEN,
            },
        },
    },
    Field {
        name: "allow",
        required: true,
        kind: FieldKind::Array {
            min: 0,
            max: BLOCK_ALLOW_MAX,
            of: ArrayOf::Str {
                min: 1,
                max: BLOCK_ALLOW_LEN,
            },
        },
    },
];

const BLOCK_LIST_FIELDS: &[Field] = &[
    Field {
        name: "url",
        required: true,
        kind: FieldKind::Str {
            min: 8,
            max: BLOCK_URL_LEN,
        },
    },
    Field {
        name: "note",
        required: true,
        kind: FieldKind::Str {
            min: 0,
            max: BLOCK_NOTE_LEN,
        },
    },
    Field {
        name: "enabled",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
];

const BLOCK_DOC_FIELDS: &[Field] = &[
    Field {
        name: "version",
        required: true,
        kind: FieldKind::U64 {
            min: BLOCK_SCHEMA_VERSION,
            max: BLOCK_SCHEMA_VERSION,
        },
    },
    Field {
        name: "enabled",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "refresh_secs",
        required: true,
        kind: FieldKind::U64 {
            min: BLOCK_REFRESH_MIN,
            max: BLOCK_REFRESH_MAX,
        },
    },
    Field {
        name: "lists",
        required: true,
        kind: FieldKind::Array {
            min: 0,
            max: BLOCK_LIST_MAX,
            of: ArrayOf::Object(BLOCK_LIST_FIELDS),
        },
    },
    Field {
        name: "allow",
        required: true,
        kind: FieldKind::Array {
            min: 0,
            max: BLOCK_ALLOW_MAX,
            of: ArrayOf::Str {
                min: 1,
                max: BLOCK_ALLOW_LEN,
            },
        },
    },
];

const NTP_FIELDS: &[Field] = &[
    Field {
        name: "servers",
        required: true,
        kind: FieldKind::Array {
            min: 1,
            max: NTP_SERVER_MAX,
            of: ArrayOf::Str {
                min: 1,
                max: NTP_NAME_MAX,
            },
        },
    },
    Field {
        name: "interval_secs",
        required: true,
        kind: FieldKind::U64 {
            min: NTP_INTERVAL_MIN,
            max: NTP_INTERVAL_MAX,
        },
    },
    Field {
        name: "serve",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
];

const BOARD_FIELDS: &[Field] = &[Field {
    name: "detect",
    required: true,
    kind: FieldKind::U64 { min: 0, max: 1 },
}];

const WATCHDOG_FIELDS: &[Field] = &[
    Field {
        name: "enabled",
        required: true,
        kind: FieldKind::U64 { min: 0, max: 1 },
    },
    Field {
        name: "target",
        required: true,
        kind: FieldKind::Str {
            min: 0,
            max: WATCHDOG_TARGET_MAX,
        },
    },
    Field {
        name: "interval_secs",
        required: true,
        kind: FieldKind::U64 {
            min: watchdog::INTERVAL_MIN,
            max: watchdog::INTERVAL_MAX,
        },
    },
    Field {
        name: "timeout_secs",
        required: true,
        kind: FieldKind::U64 {
            min: watchdog::TIMEOUT_MIN,
            max: watchdog::TIMEOUT_MAX,
        },
    },
    Field {
        name: "boot_grace_secs",
        required: true,
        kind: FieldKind::U64 {
            min: watchdog::GRACE_MIN,
            max: watchdog::GRACE_MAX,
        },
    },
];

const MAIN_FIELDS: &[Field] = &[
    Field {
        name: "version",
        required: true,
        kind: FieldKind::U64 {
            min: SCHEMA_VERSION,
            max: SCHEMA_VERSION,
        },
    },
    Field {
        name: "network",
        required: true,
        kind: FieldKind::Object(NET_FIELDS),
    },
    Field {
        name: "dns",
        required: true,
        kind: FieldKind::Object(DNS_FIELDS),
    },
    Field {
        name: "http",
        required: true,
        kind: FieldKind::Object(HTTP_FIELDS),
    },
    Field {
        name: "display",
        required: true,
        kind: FieldKind::Object(DISPLAY_FIELDS),
    },
    Field {
        name: "ntp",
        required: false,
        kind: FieldKind::Object(NTP_FIELDS),
    },
    Field {
        name: "block",
        required: false,
        kind: FieldKind::Object(BLOCK_FIELDS),
    },
    Field {
        name: "board",
        required: false,
        kind: FieldKind::Object(BOARD_FIELDS),
    },
    Field {
        name: "watchdog",
        required: false,
        kind: FieldKind::Object(WATCHDOG_FIELDS),
    },
];

fn check_object(value: &Value, fields: &[Field], path: &str) -> Result<(), Error> {
    let Value::Object(items) = value else {
        return Err(Error::new(path, "expected object"));
    };
    for (key, _) in items {
        if !fields.iter().any(|field| field.name == key) {
            let child = child_path(path, key);
            return Err(Error::new(&child, "unknown key"));
        }
    }
    for field in fields {
        let found = items.iter().find(|(key, _)| key == field.name);
        let child = child_path(path, field.name);
        match found {
            None if field.required => {
                return Err(Error::new(&child, "missing field"));
            }
            None => {}
            Some((_, item)) => check_kind(item, &field.kind, &child)?,
        }
    }
    Ok(())
}

fn check_kind(value: &Value, kind: &FieldKind, path: &str) -> Result<(), Error> {
    match kind {
        FieldKind::U64 { min, max } => {
            let Some(number) = value.as_u64() else {
                return Err(Error::new(path, "expected integer"));
            };
            if number < *min || number > *max {
                return Err(Error::new(
                    path,
                    &alloc::format!("out of bounds ({min}..={max})"),
                ));
            }
        }
        FieldKind::Str { min, max } => check_str(value, *min, *max, path)?,
        FieldKind::Enum(options) => {
            let Some(text) = value.as_str() else {
                return Err(Error::new(path, "expected string"));
            };
            if !options.contains(&text) {
                return Err(Error::new(path, "out of bounds"));
            }
        }
        FieldKind::Object(fields) => check_object(value, fields, path)?,
        FieldKind::Array { min, max, of } => {
            let Some(items) = value.as_array() else {
                return Err(Error::new(path, "expected array"));
            };
            if items.len() < *min || items.len() > *max {
                return Err(Error::new(path, "out of bounds"));
            }
            for (index, item) in items.iter().enumerate() {
                let child = alloc::format!("{path}[{index}]");
                match of {
                    ArrayOf::Str { min, max } => check_str(item, *min, *max, &child)?,
                    ArrayOf::Object(fields) => check_object(item, fields, &child)?,
                }
            }
        }
    }
    Ok(())
}

fn check_str(value: &Value, min: usize, max: usize, path: &str) -> Result<(), Error> {
    let Some(text) = value.as_str() else {
        return Err(Error::new(path, "expected string"));
    };
    if text.len() < min || text.len() > max {
        return Err(Error::new(path, "out of bounds"));
    }
    Ok(())
}

fn child_path(parent: &str, key: &str) -> String {
    if parent == "$" {
        key.to_string()
    } else {
        alloc::format!("{parent}.{key}")
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Parser<'a> {
    fn value(&mut self) -> Result<Value, Error> {
        self.skip();
        let Some(byte) = self.peek() else {
            return Err(Error::new("$", "malformed json"));
        };
        match byte {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Ok(Value::String(self.string()?)),
            b't' => self.literal(b"true", Value::Bool(true)),
            b'f' => self.literal(b"false", Value::Bool(false)),
            b'n' => self.literal(b"null", Value::Null),
            b'0'..=b'9' => self.number(),
            _ => Err(Error::new("$", "malformed json")),
        }
    }

    fn object(&mut self) -> Result<Value, Error> {
        self.bump(b'{')?;
        let mut items = Vec::new();
        self.skip();
        if self.eat(b'}') {
            return Ok(Value::Object(items));
        }
        loop {
            self.skip();
            if self.peek() != Some(b'"') {
                return Err(Error::new("$", "malformed json"));
            }
            let key = self.string()?;
            if items.iter().any(|(name, _)| name == &key) {
                return Err(Error::new(&key, "malformed json"));
            }
            self.skip();
            self.bump(b':')?;
            let value = self.value()?;
            items.push((key, value));
            self.skip();
            if self.eat(b',') {
                continue;
            }
            self.bump(b'}')?;
            break;
        }
        Ok(Value::Object(items))
    }

    fn array(&mut self) -> Result<Value, Error> {
        self.bump(b'[')?;
        let mut items = Vec::new();
        self.skip();
        if self.eat(b']') {
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip();
            if self.eat(b',') {
                continue;
            }
            self.bump(b']')?;
            break;
        }
        Ok(Value::Array(items))
    }

    fn number(&mut self) -> Result<Value, Error> {
        let start = self.index;
        if self.peek() == Some(b'0') {
            self.index += 1;
            if matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(Error::new("$", "malformed json"));
            }
        } else {
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.index += 1;
            }
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E' | b'-' | b'+')) {
            return Err(Error::new("$", "malformed json"));
        }
        let text = core::str::from_utf8(&self.bytes[start..self.index]).unwrap_or("");
        let number = text
            .parse::<u64>()
            .map_err(|_| Error::new("$", "malformed json"))?;
        Ok(Value::Number(number))
    }

    fn string(&mut self) -> Result<String, Error> {
        self.bump(b'"')?;
        let mut out = Vec::new();
        while let Some(byte) = self.peek() {
            self.index += 1;
            match byte {
                b'"' => {
                    return String::from_utf8(out).map_err(|_| Error::new("$", "malformed json"));
                }
                b'\\' => {
                    let Some(esc) = self.peek() else {
                        return Err(Error::new("$", "malformed json"));
                    };
                    self.index += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let ch = self.unicode()?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(Error::new("$", "malformed json")),
                    }
                }
                b if b < 0x20 => return Err(Error::new("$", "malformed json")),
                b => out.push(b),
            }
        }
        Err(Error::new("$", "malformed json"))
    }

    fn unicode(&mut self) -> Result<char, Error> {
        if self.index + 4 > self.bytes.len() {
            return Err(Error::new("$", "malformed json"));
        }
        let hex = &self.bytes[self.index..self.index + 4];
        self.index += 4;
        let mut value = 0u32;
        for byte in hex {
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(Error::new("$", "malformed json")),
            };
            value = (value << 4) | u32::from(digit);
        }
        char::from_u32(value).ok_or_else(|| Error::new("$", "malformed json"))
    }

    fn literal(&mut self, word: &[u8], value: Value) -> Result<Value, Error> {
        if self.bytes[self.index..].starts_with(word) {
            self.index += word.len();
            Ok(value)
        } else {
            Err(Error::new("$", "malformed json"))
        }
    }

    fn skip(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.index += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn bump(&mut self, byte: u8) -> Result<(), Error> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(Error::new("$", "malformed json"))
        }
    }
}

struct DocBuf {
    out: String,
    fail: Fail,
    limit: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fail {
    None,
    Size,
    Value,
}

impl DocBuf {
    fn new() -> Self {
        Self::with_limit(UPLOAD_MAX)
    }

    fn with_limit(limit: usize) -> Self {
        Self {
            out: String::with_capacity(limit.min(UPLOAD_MAX)),
            fail: Fail::None,
            limit,
        }
    }

    fn reset(&mut self) {
        self.out.clear();
        self.fail = Fail::None;
    }

    fn push_str(&mut self, text: &str) {
        if self.fail != Fail::None {
            return;
        }
        if self.out.len().saturating_add(text.len()) > self.limit {
            self.fail = Fail::Size;
            return;
        }
        self.out.push_str(text);
    }

    fn push_char(&mut self, ch: char) {
        let mut tmp = [0u8; 4];
        self.push_str(ch.encode_utf8(&mut tmp));
    }

    fn push_u64(&mut self, mut value: u64) {
        let mut buf = [0u8; 20];
        let mut index = 20;
        loop {
            index -= 1;
            buf[index] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.push_str(core::str::from_utf8(&buf[index..]).unwrap_or(""));
    }
}

fn write_value(buf: &mut DocBuf, value: &Value, indent: usize, pretty: bool) {
    if buf.fail != Fail::None {
        return;
    }
    if indent > 32 {
        buf.fail = Fail::Value;
        return;
    }
    match value {
        Value::Null => buf.push_str("null"),
        Value::Bool(true) => buf.push_str("true"),
        Value::Bool(false) => buf.push_str("false"),
        Value::Number(number) => buf.push_u64(*number),
        Value::String(text) => write_string(buf, text),
        Value::Array(items) => write_array(buf, items, indent, pretty),
        Value::Object(items) => write_object(buf, items, indent, pretty),
    }
}

fn write_object(buf: &mut DocBuf, items: &[(String, Value)], indent: usize, pretty: bool) {
    if items.is_empty() {
        buf.push_str("{}");
        return;
    }
    buf.push_str("{");
    for (index, (key, value)) in items.iter().enumerate() {
        if index > 0 {
            buf.push_str(",");
        }
        if pretty {
            newline_indent(buf, indent + 1);
        }
        write_string(buf, key);
        buf.push_str(if pretty { ": " } else { ":" });
        write_value(buf, value, indent + 1, pretty);
    }
    if pretty {
        newline_indent(buf, indent);
    }
    buf.push_str("}");
}

fn write_array(buf: &mut DocBuf, items: &[Value], indent: usize, pretty: bool) {
    if items.is_empty() {
        buf.push_str("[]");
        return;
    }
    buf.push_str("[");
    for (index, value) in items.iter().enumerate() {
        if index > 0 {
            buf.push_str(",");
        }
        if pretty {
            newline_indent(buf, indent + 1);
        }
        write_value(buf, value, indent + 1, pretty);
    }
    if pretty {
        newline_indent(buf, indent);
    }
    buf.push_str("]");
}

fn newline_indent(buf: &mut DocBuf, indent: usize) {
    buf.push_str("\n");
    let mut left = indent.saturating_mul(2);
    while left > 0 {
        buf.push_str(" ");
        left -= 1;
    }
}

fn write_string(buf: &mut DocBuf, text: &str) {
    buf.push_str("\"");
    for ch in text.chars() {
        match ch {
            '"' => buf.push_str("\\\""),
            '\\' => buf.push_str("\\\\"),
            '\n' => buf.push_str("\\n"),
            '\r' => buf.push_str("\\r"),
            '\t' => buf.push_str("\\t"),
            ch if (0x20..0x7f).contains(&(ch as u32)) => buf.push_char(ch),
            ch if (ch as u32) <= 0xffff => {
                let value = ch as u32;
                buf.push_str("\\u");
                for shift in [12, 8, 4, 0] {
                    buf.push_char(hex_digit((value >> shift) & 0xf));
                }
            }
            _ => {
                buf.fail = Fail::Value;
                return;
            }
        }
    }
    buf.push_str("\"");
}

/// Validate a main config and pretty-print it with the same rules as an upload.
/// Unknown keys are rejected. The saved text is pretty when it fits in 4096.
pub fn accept_main(text: &str) -> Result<String, Error> {
    if text.len() > UPLOAD_MAX {
        return Err(Error::new("$", "upload exceeds 4096 bytes"));
    }
    let value = parse(text)?;
    check(&value, main_fields())?;
    check_ntp(&value)?;
    check_block(&value)?;
    check_watchdog(&value)?;
    check_records(&value)?;
    check_network(&value)?;
    format_document(&value)
}

/// `http://` or `https://`, a host or IPv4, an optional port, and an optional
/// path. Userinfo (`@`) and whitespace are rejected.
pub fn check_block_url(text: &str) -> bool {
    if text.len() < 8 || text.len() > BLOCK_URL_LEN {
        return false;
    }
    if text.bytes().any(|byte| byte <= 0x20 || byte >= 0x7f) {
        return false;
    }
    if text.contains('@') || text.contains('\\') || text.contains('#') {
        return false;
    }
    let rest = if let Some(rest) = text.strip_prefix("https://") {
        rest
    } else if let Some(rest) = text.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return false;
    }
    let host = if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        let Ok(port) = port.parse::<u16>() else {
            return false;
        };
        if port == 0 {
            return false;
        }
        host
    } else {
        authority
    };
    if !host_ok(host) {
        return false;
    }
    path.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'/' | b'.' | b'-' | b'_' | b'~' | b'?' | b'=' | b'&' | b'%' | b'+'
            )
    })
}

pub fn check_block(value: &Value) -> Result<(), Error> {
    let Some(block) = value.get("block") else {
        return Ok(());
    };
    if let Some(items) = block.get("urls").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            if !check_block_url(text) {
                return Err(Error::new(
                    &alloc::format!("block.urls[{index}]"),
                    "expected http or https url",
                ));
            }
        }
    }
    if let Some(items) = block.get("allow").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            if !host_ok(text) {
                return Err(Error::new(
                    &alloc::format!("block.allow[{index}]"),
                    "expected hostname",
                ));
            }
        }
    }
    Ok(())
}

/// `BLOCK.JSN`: version 2, the master switch, the refresh, `lists`, and
/// `allow`. List URLs use the same rules as `block.urls`. Notes may contain
/// quotes, backslashes, and other characters the pretty-printer can escape.
pub fn check_block_doc(value: &Value) -> Result<(), Error> {
    check(value, BLOCK_DOC_FIELDS)?;
    if let Some(items) = value.get("lists").and_then(Value::as_array) {
        let mut seen = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let url = item.get("url").and_then(Value::as_str).unwrap_or("");
            if !check_block_url(url) {
                return Err(Error::new(
                    &alloc::format!("lists[{index}].url"),
                    "expected http or https url",
                ));
            }
            if seen.contains(&url) {
                return Err(Error::new(
                    &alloc::format!("lists[{index}].url"),
                    "duplicate url",
                ));
            }
            seen.push(url);
            let note = item.get("note").and_then(Value::as_str).unwrap_or("");
            if note.chars().any(|ch| (ch as u32) > 0xffff) {
                return Err(Error::new(
                    &alloc::format!("lists[{index}].note"),
                    "unsupported character",
                ));
            }
        }
    }
    if let Some(items) = value.get("allow").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let text = item.as_str().unwrap_or("");
            if !host_ok(text) {
                return Err(Error::new(
                    &alloc::format!("allow[{index}]"),
                    "expected hostname",
                ));
            }
        }
    }
    Ok(())
}

/// Parse, check, and pretty-print a `BLOCK.JSN` document.
pub fn accept_block(text: &str) -> Result<String, Error> {
    if text.len() > BLOCK_DOC_MAX {
        return Err(Error::new(
            "$",
            &alloc::format!("block config exceeds {BLOCK_DOC_MAX} bytes"),
        ));
    }
    let value = parse(text)?;
    check_block_doc(&value)?;
    format_block_document(&value)
}

/// Build pretty `BLOCK.JSN` text from a `CONFIG.JSN` value.
///
/// `None` means the main document has no `block` key. Each legacy URL
/// becomes a list with an empty note and `enabled` 1. The input is not
/// modified. `CONFIG.JSN` keeps its `urls` key so the backup kernel, which
/// rejects unknown or removed keys, can still read it.
pub fn migrate_block_section(main: &Value) -> Option<Result<String, Error>> {
    let block = main.get("block")?;
    let enabled = block.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
    let refresh = block
        .get("refresh_secs")
        .and_then(Value::as_u64)
        .unwrap_or(BLOCK_REFRESH_DEFAULT);
    let mut lists = Vec::new();
    if let Some(items) = block.get("urls").and_then(Value::as_array) {
        for item in items {
            lists.push(BlockListIn {
                url: item.as_str().unwrap_or(""),
                note: "",
                enabled: true,
            });
        }
    }
    let mut allow = Vec::new();
    if let Some(items) = block.get("allow").and_then(Value::as_array) {
        for item in items {
            allow.push(item.as_str().unwrap_or(""));
        }
    }
    let value = block_value(enabled, refresh, &lists, &allow);
    Some(check_block_doc(&value).and_then(|_| format_block_document(&value)))
}

/// Merge the old form's URL list into the lists `BLOCK.JSN` already has.
///
/// `shown` is the URL list the form loaded from `CONFIG.JSN` (`block.urls`,
/// at most [`BLOCK_URL_MAX`]). `posted` is what that form submitted. The
/// form can only represent enabled lists whose URL it showed. Removing one
/// of those drops that list. A URL the form did not show is kept, including
/// a disabled list and any enabled list past the eight the file can hold.
/// A new posted URL is appended, enabled, with an empty note. Notes and
/// per-list flags of every kept list stay as they were. This function does
/// not take `enabled`, `refresh_secs`, or `allow`: those stay on `BLOCK.JSN`.
/// The result is at most [`BLOCK_LIST_MAX`] lists. Adding one more is an
/// error and the caller must leave both files unchanged.
pub fn merge_block_urls(
    current: &[BlockListIn<'_>],
    shown: &[&str],
    posted: &[&str],
) -> Result<Vec<MergedList>, Error> {
    let shown = &shown[..shown.len().min(BLOCK_URL_MAX)];
    let posted = &posted[..posted.len().min(BLOCK_URL_MAX)];
    let mut out = Vec::new();
    for list in current {
        let represented = list.enabled && shown.contains(&list.url);
        if represented && !posted.contains(&list.url) {
            continue;
        }
        out.push(MergedList {
            url: list.url.to_string(),
            note: list.note.to_string(),
            enabled: list.enabled,
        });
    }
    for url in posted {
        if out.iter().any(|list| list.url == *url) {
            continue;
        }
        out.push(MergedList {
            url: (*url).to_string(),
            note: String::new(),
            enabled: true,
        });
    }
    if out.len() > BLOCK_LIST_MAX {
        return Err(Error::new(
            "lists",
            &alloc::format!("out of bounds (max {BLOCK_LIST_MAX})"),
        ));
    }
    Ok(out)
}

/// One `BLOCK.JSN` document. Strings are owned so a page can edit them
/// and then pretty-print. Key order is the same as [`block_value`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDoc {
    pub enabled: bool,
    pub refresh_secs: u64,
    pub lists: Vec<MergedList>,
    pub allow: Vec<String>,
}

/// A change from the block page. The caller pretty-prints the result and
/// stores it only when that succeeds.
pub enum BlockEdit {
    Settings {
        enabled: bool,
        refresh_secs: u64,
        allow: Vec<String>,
    },
    Add {
        url: String,
        note: String,
        enabled: bool,
    },
    Remove {
        url: String,
    },
    Note {
        url: String,
        note: String,
    },
    ListEnabled {
        url: String,
        enabled: bool,
    },
}

impl BlockDoc {
    /// Missing file. Off, the default refresh, no lists, and no allow names.
    pub fn empty() -> Self {
        Self {
            enabled: false,
            refresh_secs: BLOCK_REFRESH_DEFAULT,
            lists: Vec::new(),
            allow: Vec::new(),
        }
    }

    /// Parse a file that already passed [`check_block_doc`].
    pub fn from_text(text: &str) -> Result<Self, Error> {
        if text.len() > BLOCK_DOC_MAX {
            return Err(Error::new(
                "$",
                &alloc::format!("block config exceeds {BLOCK_DOC_MAX} bytes"),
            ));
        }
        let value = parse(text)?;
        check_block_doc(&value)?;
        Ok(Self::from_value(&value))
    }

    fn from_value(value: &Value) -> Self {
        let enabled = value.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
        let refresh_secs = value
            .get("refresh_secs")
            .and_then(Value::as_u64)
            .unwrap_or(BLOCK_REFRESH_DEFAULT);
        let mut lists = Vec::new();
        if let Some(items) = value.get("lists").and_then(Value::as_array) {
            for item in items {
                lists.push(MergedList {
                    url: item
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    note: item
                        .get("note")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    enabled: item.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0,
                });
            }
        }
        let mut allow = Vec::new();
        if let Some(items) = value.get("allow").and_then(Value::as_array) {
            for item in items {
                allow.push(item.as_str().unwrap_or("").to_string());
            }
        }
        Self {
            enabled,
            refresh_secs,
            lists,
            allow,
        }
    }

    /// Schema check and pretty text. `Err` means the caller must not write.
    pub fn render(&self) -> Result<String, Error> {
        let inputs: Vec<BlockListIn> = self
            .lists
            .iter()
            .map(|list| BlockListIn {
                url: list.url.as_str(),
                note: list.note.as_str(),
                enabled: list.enabled,
            })
            .collect();
        let allow: Vec<&str> = self.allow.iter().map(String::as_str).collect();
        let value = block_value(self.enabled, self.refresh_secs, &inputs, &allow);
        check_block_doc(&value)?;
        format_block_document(&value)
    }
}

/// Counts from one `adlists.list` paste. `doc` passed [`BlockDoc::render`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdlistImport {
    pub added: usize,
    pub already: usize,
    pub repeated: usize,
    pub doc: BlockDoc,
}

/// Merge Pi-hole `adlists.list` text into `doc`.
///
/// Pi-hole's gravity reader keeps a line unless it is empty or starts with
/// `#`. This also drops one trailing CR and surrounding ASCII spaces and
/// tabs, so a file saved on Windows still imports, and it ignores one
/// leading UTF-8 BOM. The block-page form decoder turns each percent-encoded
/// byte into one character, so that BOM also arrives as U+00EF U+00BB U+00BF.
/// A comment or a blank line is not a URL. Every other
/// line must pass [`check_block_url`]. A line that does not is an error.
/// `doc` is not changed: the caller keeps the previous file.
///
/// A URL already in `doc` stays on that row, with its note and enabled
/// flag. A URL that appears again in the paste is kept once. A new URL is
/// appended, enabled, with an empty note. `enabled`, `refresh_secs`, and
/// `allow` stay. The result is still at most [`BLOCK_LIST_MAX`] lists.
/// One more is an error. This function does not write the file.
pub fn import_adlists(doc: &BlockDoc, text: &str) -> Result<AdlistImport, Error> {
    let text = strip_adlist_bom(text);
    if text.len() > ADLISTS_TEXT_MAX {
        return Err(Error::new(
            "adlists",
            &alloc::format!("exceeds {ADLISTS_TEXT_MAX} bytes"),
        ));
    }
    let mut extra = Vec::new();
    let mut seen_existing = Vec::new();
    let mut added = 0usize;
    let mut already = 0usize;
    let mut repeated = 0usize;
    for (index, raw) in text.split('\n').enumerate() {
        let line = adlist_line(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !check_block_url(line) {
            return Err(Error::new(
                "adlists",
                &alloc::format!("line {}: expected http or https url", index + 1),
            ));
        }
        let in_doc = doc.lists.iter().any(|list| list.url == line);
        let in_new = extra.iter().any(|url| url == line);
        if in_new || (in_doc && seen_existing.iter().any(|url| url == line)) {
            repeated += 1;
        } else if in_doc {
            already += 1;
            seen_existing.push(line.to_string());
        } else {
            extra.push(line.to_string());
            added += 1;
        }
    }
    let room = BLOCK_LIST_MAX.saturating_sub(doc.lists.len());
    if extra.len() > room {
        let overflow = extra.len() - room;
        let noun = if overflow == 1 { "list" } else { "lists" };
        return Err(Error::new(
            "lists",
            &alloc::format!(
                "out of bounds (max {BLOCK_LIST_MAX}); {overflow} new {noun} would not fit"
            ),
        ));
    }
    let mut next = doc.clone();
    for url in extra {
        next.lists.push(MergedList {
            url,
            note: String::new(),
            enabled: true,
        });
    }
    next.render()?;
    Ok(AdlistImport {
        added,
        already,
        repeated,
        doc: next,
    })
}

/// A raw UTF-8 BOM, or the three characters the form decoder emits for one.
fn strip_adlist_bom(text: &str) -> &str {
    if let Some(rest) = text.strip_prefix('\u{feff}') {
        return rest;
    }
    text.strip_prefix("\u{ef}\u{bb}\u{bf}").unwrap_or(text)
}

/// One trailing CR, then leading and trailing spaces and tabs.
fn adlist_line(raw: &str) -> &str {
    let raw = raw.strip_suffix('\r').unwrap_or(raw);
    raw.trim_matches(|ch: char| ch == ' ' || ch == '\t')
}

/// The `adlists` field of the block-page form. The decoded text, not the
/// percent-encoded body, has to fit in [`ADLISTS_TEXT_MAX`].
pub fn posted_adlists(body: &str) -> Result<String, Error> {
    let raw = form_value(body, "adlists").ok_or_else(|| Error::new("adlists", "missing"))?;
    decode_form_value_max(raw, ADLISTS_TEXT_MAX)
}

/// Apply one page edit. The input is not changed. A 65th list, a duplicate
/// URL, a missing URL, or a document that fails [`BlockDoc::render`] is an
/// error and the caller keeps the previous file.
pub fn apply_block_edit(doc: &BlockDoc, edit: BlockEdit) -> Result<BlockDoc, Error> {
    let mut next = doc.clone();
    match edit {
        BlockEdit::Settings {
            enabled,
            refresh_secs,
            allow,
        } => {
            next.enabled = enabled;
            next.refresh_secs = refresh_secs;
            next.allow = allow;
        }
        BlockEdit::Add { url, note, enabled } => {
            if next.lists.iter().any(|list| list.url == url) {
                return Err(Error::new("lists", "duplicate url"));
            }
            if next.lists.len() >= BLOCK_LIST_MAX {
                return Err(Error::new(
                    "lists",
                    &alloc::format!("out of bounds (max {BLOCK_LIST_MAX})"),
                ));
            }
            next.lists.push(MergedList { url, note, enabled });
        }
        BlockEdit::Remove { url } => {
            let before = next.lists.len();
            next.lists.retain(|list| list.url != url);
            if next.lists.len() == before {
                return Err(Error::new("lists", "missing url"));
            }
        }
        BlockEdit::Note { url, note } => {
            let Some(list) = next.lists.iter_mut().find(|list| list.url == url) else {
                return Err(Error::new("lists", "missing url"));
            };
            list.note = note;
        }
        BlockEdit::ListEnabled { url, enabled } => {
            let Some(list) = next.lists.iter_mut().find(|list| list.url == url) else {
                return Err(Error::new("lists", "missing url"));
            };
            list.enabled = enabled;
        }
    }
    next.render()?;
    Ok(next)
}

/// A download-now post. `All` is every enabled list. `One` is that URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadAsk {
    All,
    One(String),
}

/// `op=fetch` with no `url` downloads every enabled list. `op=fetch` with
/// `url` downloads that list. Any other `op` is not a download. The URL is
/// the stored text, including a query string. The caller does not write
/// `BLOCK.JSN`.
pub fn parse_download_ask(body: &str) -> Result<Option<DownloadAsk>, Error> {
    if form_value(body, "op").unwrap_or("") != "fetch" {
        return Ok(None);
    }
    match form_value(body, "url") {
        None => Ok(Some(DownloadAsk::All)),
        Some("") => Err(Error::new("url", "missing")),
        Some(raw) => {
            let url = decode_form_value_max(raw, BLOCK_URL_LEN)?;
            if !check_block_url(&url) {
                return Err(Error::new("url", "expected http or https url"));
            }
            Ok(Some(DownloadAsk::One(url)))
        }
    }
}

/// Whether this document will fetch `ask`. A missing list, a disabled
/// list, blocking turned off, and an empty enabled set fetch nothing.
pub fn accept_download(doc: &BlockDoc, ask: &DownloadAsk) -> Result<(), Error> {
    if !doc.enabled {
        return Err(Error::new("enabled", "blocking is off"));
    }
    match ask {
        DownloadAsk::All => {
            if doc.lists.iter().any(|list| list.enabled) {
                Ok(())
            } else {
                Err(Error::new("lists", "no enabled list"))
            }
        }
        DownloadAsk::One(url) => match doc.lists.iter().find(|list| list.url == *url) {
            Some(list) if list.enabled => Ok(()),
            Some(_) => Err(Error::new("lists", "list is disabled")),
            None => Err(Error::new("lists", "list is not in BLOCK.JSN")),
        },
    }
}

/// `phase` is 0 idle, 1 queued, 2 running. `kind` is 0 for every enabled
/// list and 1 for `requested`. A disabled row stays idle: download-all
/// does not fetch it.
pub fn block_fetch_label(
    phase: u8,
    kind: u8,
    requested: &str,
    row_url: &str,
    row_enabled: bool,
) -> &'static str {
    let covers =
        matches!(phase, 1 | 2) && row_enabled && (kind == 0 || (kind == 1 && requested == row_url));
    if !covers {
        "idle"
    } else if phase == 2 {
        "running"
    } else {
        "queued"
    }
}

/// The slot phase as a status word. Anything other than queued or running
/// is idle.
pub fn block_fetch_word(phase: u8) -> &'static str {
    match phase {
        1 => "queued",
        2 => "running",
        _ => "idle",
    }
}

/// Validate `upload` and store the pretty text. `Err` leaves `stored` as
/// it was, so a rejected upload does not replace a good document.
pub fn commit_block_upload(stored: &mut Option<String>, upload: &str) -> Result<(), Error> {
    let pretty = accept_block(upload)?;
    *stored = Some(pretty);
    Ok(())
}

/// Host or IPv4, with an optional `:port`. The port defaults to 123.
pub struct NtpHost {
    pub host: String,
    pub port: u16,
    pub ip: Option<[u8; 4]>,
}

/// Host, port, and an IPv4 when the host is one. The host borrows `text`.
///
/// The network poll copies this into a fixed buffer and must not build a
/// `String` for a name it already holds.
pub fn ntp_server_parts(text: &str) -> Option<(&str, u16, Option<[u8; 4]>)> {
    let text = text.trim().trim_end_matches('.');
    if text.is_empty() || text.len() > NTP_NAME_MAX {
        return None;
    }
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !host.contains(':') && !port.is_empty() => {
            if !port.bytes().all(|byte| byte.is_ascii_digit()) || port.len() > 5 {
                return None;
            }
            let port: u16 = port.parse().ok()?;
            if port == 0 {
                return None;
            }
            (host, port)
        }
        Some(_) => return None,
        None => (text, 123),
    };
    if host_ok(host) {
        Some((host, port, ipv4(host)))
    } else {
        None
    }
}

pub fn parse_ntp_server(text: &str) -> Option<NtpHost> {
    let (host, port, ip) = ntp_server_parts(text)?;
    Some(NtpHost {
        host: host.to_string(),
        port,
        ip,
    })
}

/// `watchdog.target` is a strict IPv4 literal when the watchdog is on.
/// An empty target is allowed only while `enabled` is 0. `timeout_secs`
/// must be at least twice `interval_secs`.
pub fn check_watchdog(value: &Value) -> Result<(), Error> {
    let Some(watchdog) = value.get("watchdog") else {
        return Ok(());
    };
    let enabled = watchdog.get("enabled").and_then(Value::as_u64).unwrap_or(0) != 0;
    let target = watchdog.get("target").and_then(Value::as_str).unwrap_or("");
    if enabled {
        if ipv4(target).is_none() {
            return Err(Error::new("watchdog.target", "expected ipv4 address"));
        }
    } else if !target.is_empty() && ipv4(target).is_none() {
        return Err(Error::new("watchdog.target", "expected ipv4 address"));
    }
    let interval = watchdog
        .get("interval_secs")
        .and_then(Value::as_u64)
        .unwrap_or(watchdog::INTERVAL_DEFAULT);
    let timeout = watchdog
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(watchdog::TIMEOUT_DEFAULT);
    if !watchdog::timeout_covers_interval(timeout, interval) {
        return Err(Error::new(
            "watchdog.timeout_secs",
            "timeout_secs must be at least twice interval_secs",
        ));
    }
    Ok(())
}

/// True when the optional `watchdog` object is absent or still at the
/// disabled defaults, so a save can omit the key.
pub fn watchdog_is_default(
    enabled: bool,
    target: &str,
    interval: u64,
    timeout: u64,
    grace: u64,
) -> bool {
    !enabled
        && target.is_empty()
        && interval == watchdog::INTERVAL_DEFAULT
        && timeout == watchdog::TIMEOUT_DEFAULT
        && grace == watchdog::GRACE_DEFAULT
}

pub fn check_ntp(value: &Value) -> Result<(), Error> {
    let Some(ntp) = value.get("ntp") else {
        return Ok(());
    };
    let Some(items) = ntp.get("servers").and_then(Value::as_array) else {
        return Ok(());
    };
    for (index, item) in items.iter().enumerate() {
        let text = item.as_str().unwrap_or("");
        if parse_ntp_server(text).is_none() {
            return Err(Error::new(
                &alloc::format!("ntp.servers[{index}]"),
                "expected host or ipv4",
            ));
        }
    }
    Ok(())
}

fn host_ok(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    if ipv4(host).is_some() {
        return true;
    }
    let mut labels = 0;
    for label in host.split('.') {
        labels += 1;
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return false;
        }
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return false;
        }
    }
    labels > 0
}

/// A netmask is contiguous when its 1-bits form a single prefix.
/// `255.0.255.0` and `0.255.255.0` are rejected; `255.255.255.0` is kept.
pub fn contiguous_netmask(mask: [u8; 4]) -> bool {
    let value = u32::from_be_bytes(mask);
    value.leading_ones() + value.trailing_zeros() == 32
}

/// Prefix length of a contiguous mask. A holey mask is not a prefix: keep
/// the usual LAN length rather than treating the leading run as the prefix.
pub fn prefix_len(mask: [u8; 4]) -> u8 {
    if contiguous_netmask(mask) {
        u32::from_be_bytes(mask).leading_ones() as u8
    } else {
        24
    }
}

/// Static mode requires valid IPv4 `ip`, `netmask`, and `gateway`.
/// DHCP may omit those keys or leave them empty; a present non-empty
/// value is still checked, and `netmask` must be contiguous.
pub fn check_network(value: &Value) -> Result<(), Error> {
    let Some(network) = value.get("network") else {
        return Ok(());
    };
    let dhcp = network.get("mode").and_then(Value::as_str) == Some("dhcp");
    check_network_addr(network, "ip", dhcp, false)?;
    check_network_addr(network, "netmask", dhcp, true)?;
    check_network_addr(network, "gateway", dhcp, false)?;
    Ok(())
}

fn check_network_addr(network: &Value, key: &str, dhcp: bool, mask: bool) -> Result<(), Error> {
    let path = alloc::format!("network.{key}");
    let text = network.get(key).and_then(Value::as_str).unwrap_or("");
    if text.is_empty() {
        if dhcp {
            return Ok(());
        }
        return Err(Error::new(&path, "missing field"));
    }
    let Some(addr) = ipv4(text) else {
        return Err(Error::new(&path, "expected ipv4 address"));
    };
    if mask && !contiguous_netmask(addr) {
        return Err(Error::new(&path, "expected contiguous netmask"));
    }
    Ok(())
}

/// Strict IPv4: exactly four decimal octets, each `0..=255`.
pub fn ipv4(text: &str) -> Option<[u8; 4]> {
    let mut parts = text.split('.');
    let mut out = [0u8; 4];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        None
    } else {
        Some(out)
    }
}

/// Local `"A"` records must carry a strict IPv4 value. CNAME and the other
/// record types keep their existing string checks.
pub fn check_records(value: &Value) -> Result<(), Error> {
    let Some(dns) = value.get("dns") else {
        return Ok(());
    };
    let Some(items) = dns.get("records").and_then(Value::as_array) else {
        return Ok(());
    };
    for (index, item) in items.iter().enumerate() {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "A" {
            continue;
        }
        let data = item.get("value").and_then(Value::as_str).unwrap_or("");
        if ipv4(data).is_none() {
            return Err(Error::new(
                &alloc::format!("dns.records[{index}].value"),
                "expected ipv4 address",
            ));
        }
    }
    Ok(())
}

/// Raw `application/x-www-form-urlencoded` value, still percent-encoded.
pub fn form_value<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    for pair in body.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if name == key {
            return Some(value);
        }
    }
    None
}

/// Percent-decode one form value. `+` is a space. The result must fit in 4096.
pub fn decode_form_value(raw: &str) -> Result<String, Error> {
    decode_form_value_max(raw, UPLOAD_MAX)
}

/// Same as [`decode_form_value`] with an explicit ceiling. The block-file
/// form uses [`BLOCK_DOC_MAX`] because that document does not fit in 4096.
pub fn decode_form_value_max(raw: &str, max: usize) -> Result<String, Error> {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if out.len() >= max {
            let message = alloc::format!("upload exceeds {max} bytes");
            return Err(Error::new("$", &message));
        }
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_byte(bytes[i + 1])?;
                let lo = hex_byte(bytes[i + 2])?;
                out.push(hi << 4 | lo);
                i += 3;
            }
            b'%' => return Err(Error::new("$", "malformed form")),
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| Error::new("$", "malformed form"))
}

pub fn csrf_matches(expected: &str, body: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    match form_value(body, "csrf").and_then(|raw| decode_form_value(raw).ok()) {
        Some(got) => got == expected,
        None => false,
    }
}

/// Raw JSON upload cannot carry a form field. The same token is required
/// in the `X-CSRF` header. A cross-site form cannot set that header.
pub fn csrf_header_matches(expected: &str, header: Option<&str>) -> bool {
    if expected.is_empty() {
        return false;
    }
    match header {
        Some(got) => got == expected,
        None => false,
    }
}

pub fn reboot_confirmed(body: &str) -> bool {
    matches!(
        form_value(body, "reboot"),
        Some("1") | Some("yes") | Some("on") | Some("true")
    )
}

pub fn posted_json(body: &str) -> Result<String, Error> {
    posted_json_max(body, UPLOAD_MAX)
}

/// [`posted_json`] with the block-file ceiling. The decoded document, not
/// the percent-encoded body, has to fit in `max`.
pub fn posted_json_max(body: &str, max: usize) -> Result<String, Error> {
    let raw = form_value(body, "json").ok_or_else(|| Error::new("json", "missing"))?;
    decode_form_value_max(raw, max)
}

/// What to do with a static-network change that was armed before reboot.
#[derive(Clone, Copy)]
pub struct NetWatch {
    pub pending: bool,
    pub static_mode: bool,
    pub address_up: bool,
    pub elapsed_ms: u64,
    pub limit_ms: u64,
}

pub fn net_watch(watch: NetWatch) -> &'static str {
    if !watch.pending || !watch.static_mode {
        return "idle";
    }
    if watch.address_up {
        return "hold";
    }
    if watch.elapsed_ms >= watch.limit_ms {
        return "revert";
    }
    "wait"
}

fn hex_byte(byte: u8) -> Result<u8, Error> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(Error::new("$", "malformed form")),
    }
}

fn hex_digit(n: u32) -> char {
    let n = n as u8;
    if n < 10 {
        (b'0' + n) as char
    } else {
        (b'a' + (n - 10)) as char
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_schema_accepts_the_default() {
        let value = parse(r#"{"version":1,"max_bytes":4096,"archives":3}"#).unwrap();
        check(&value, log_fields()).unwrap();
        log_budget(4096, 3).unwrap();
    }

    #[test]
    fn log_schema_rejects_bad_documents() {
        assert!(parse("{").unwrap_err().message.contains("malformed"));
        let missing = parse(r#"{"version":1,"max_bytes":4096}"#).unwrap();
        assert!(check(&missing, log_fields())
            .unwrap_err()
            .message
            .contains("missing"));
        let wrong = parse(r#"{"version":1,"max_bytes":"4096","archives":1}"#).unwrap();
        assert!(check(&wrong, log_fields())
            .unwrap_err()
            .message
            .contains("expected integer"));
        let bounds = parse(r#"{"version":1,"max_bytes":100,"archives":1}"#).unwrap();
        assert!(check(&bounds, log_fields())
            .unwrap_err()
            .message
            .contains("out of bounds"));
        let unknown = parse(r#"{"version":1,"max_bytes":4096,"archives":1,"extra":1}"#).unwrap();
        assert!(check(&unknown, log_fields())
            .unwrap_err()
            .message
            .contains("unknown"));
        assert!(log_budget(65_536, 16).is_err());
        assert!(log_budget(65_536, 15).is_ok());
        assert!(log_budget(4096, 0).is_ok());
        let below = parse(r#"{"version":1,"max_bytes":4095,"archives":0}"#).unwrap();
        assert!(check(&below, log_fields())
            .unwrap_err()
            .message
            .contains("out of bounds"));
        let archives = parse(r#"{"version":1,"max_bytes":4096,"archives":17}"#).unwrap();
        assert!(check(&archives, log_fields())
            .unwrap_err()
            .message
            .contains("out of bounds"));
    }

    #[test]
    fn indent_json_breaks_an_upstream_object_onto_lines() {
        let raw = r#"{"upstreams":[{"ip":"8.8.8.8","up":true},{"ip":"1.1.1.1","up":false}]}"#;
        let pretty = indent_json(raw);
        assert!(pretty.contains('\n'));
        assert!(pretty.contains("\"ip\": \"8.8.8.8\""));
        assert!(pretty.contains("\"up\": true"));
        assert!(pretty.contains("\"up\": false"));
        assert_eq!(
            parse(&pretty)
                .unwrap()
                .get("upstreams")
                .and_then(Value::as_array)
                .map(|items| items.len()),
            Some(2)
        );
    }

    #[test]
    fn default_log_json_is_pretty_and_stable() {
        let value = parse(DEFAULT_LOG_JSON).unwrap();
        check(&value, log_fields()).unwrap();
        assert_eq!(value.get("version").and_then(Value::as_u64), Some(1));
        assert_eq!(value.get("max_bytes").and_then(Value::as_u64), Some(4096));
        assert_eq!(value.get("archives").and_then(Value::as_u64), Some(3));
        let formatted = format_document(&value).unwrap();
        assert_eq!(formatted, DEFAULT_LOG_JSON);
        assert!(formatted.len() <= UPLOAD_MAX);
        assert_eq!(
            format_document(&parse(&formatted).unwrap()).unwrap(),
            formatted
        );
    }

    #[test]
    fn format_preserves_strings_and_escapes() {
        let raw = r#"{"version":1,"password":"a\"b\\c/\u0041\n\u0001"}"#;
        let value = parse(raw).unwrap();
        let text = value.get("password").and_then(Value::as_str).unwrap();
        assert_eq!(text, "a\"b\\c/A\n\u{0001}");
        let formatted = format_document(&value).unwrap();
        assert!(formatted.starts_with("{\n"));
        assert!(formatted.ends_with("\n"));
        assert!(formatted.contains("\\\""));
        assert!(formatted.contains("\\\\"));
        assert!(formatted.contains("\\n"));
        assert!(formatted.contains("\\u0001"));
        assert_eq!(parse(&formatted).unwrap(), value);
        assert_eq!(
            format_document(&parse(&formatted).unwrap()).unwrap(),
            formatted
        );
        assert!(formatted.len() <= UPLOAD_MAX);
    }

    #[test]
    fn whitespace_and_key_order_round_trip_without_dropping_fields() {
        let raw = "{\n\t\"archives\" : 3, \"version\" : 1, \"max_bytes\" : 4096 }\n";
        let value = parse(raw).unwrap();
        check(&value, log_fields()).unwrap();
        let formatted = format_document(&value).unwrap();
        assert_eq!(
            formatted,
            "{\n  \"archives\": 3,\n  \"version\": 1,\n  \"max_bytes\": 4096\n}\n"
        );
        assert_eq!(parse(&formatted).unwrap(), value);
    }

    #[test]
    fn pretty_form_that_exceeds_4096_falls_back_to_compact() {
        let mut items = Vec::new();
        let mut index = 0;
        while index < 300 {
            items.push((
                alloc::format!("k{index:03}"),
                Value::String(String::from("z")),
            ));
            index += 1;
        }
        let value = Value::Object(items);
        let formatted = format_document(&value).unwrap();
        assert!(formatted.len() <= UPLOAD_MAX);
        assert!(
            !formatted.contains('\n'),
            "compact fallback must not be truncated pretty text"
        );
        assert_eq!(parse(&formatted).unwrap(), value);
        assert_eq!(
            format_document(&parse(&formatted).unwrap()).unwrap(),
            formatted
        );
    }

    #[test]
    fn oversized_document_is_rejected_whole() {
        let mut items = Vec::new();
        let mut index = 0;
        while index < 400 {
            items.push(Value::String(String::from(
                "abcdefghijklmnopqrstuvwxyz012345",
            )));
            index += 1;
        }
        let err = format_document(&Value::Array(items)).unwrap_err();
        assert!(err.message.contains("exceeds 4096"));
        assert_eq!(UPLOAD_MAX, 4096);
    }

    #[test]
    fn duplicate_keys_and_bad_escapes_are_rejected() {
        assert!(parse(r#"{"version":1,"version":1}"#).is_err());
        assert!(parse(r#"{"version":"\u12"}"#).is_err());
        assert!(parse(r#"{"version":"\uXXXX"}"#).is_err());
        assert!(parse("{\"version\":\"\n\"}").is_err());
    }

    #[test]
    fn form_save_rejects_unknown_keys_and_checks_csrf() {
        let saved = accept_main(&sample_config("")).unwrap();
        assert!(saved.starts_with("{\n"));
        let mut extra = parse(&sample_config("")).unwrap();
        if let Value::Object(items) = &mut extra {
            items.push((String::from("extra"), Value::Number(1)));
        }
        let text = format_document(&extra).unwrap();
        assert!(accept_main(&text).unwrap_err().message.contains("unknown"));
        let json = decode_form_value("%7B%22version%22%3A1%7D").unwrap();
        assert_eq!(json, r#"{"version":1}"#);
        let body = "csrf=abcdef&reboot=1&json=%7B%7D";
        assert!(csrf_matches("abcdef", body));
        assert!(!csrf_matches("abcdef", "reboot=1&json=%7B%7D"));
        assert!(!csrf_matches("", body));
        assert!(reboot_confirmed(body));
        assert!(!reboot_confirmed("reboot=0"));
        assert_eq!(posted_json(body).unwrap(), "{}");
    }

    #[test]
    fn json_strings_keep_raw_utf8() {
        let eacute = parse("\"é\"").unwrap();
        assert_eq!(eacute.as_str(), Some("é"));
        assert_eq!(eacute.as_str().unwrap().as_bytes(), "é".as_bytes());
        let cafe = parse(r#"{"note":"café"}"#).unwrap();
        assert_eq!(cafe.get("note").and_then(Value::as_str), Some("café"));
        let escaped = parse(r#""\u00e9""#).unwrap();
        assert_eq!(escaped.as_str(), Some("é"));
        let formatted = format_document(&cafe).unwrap();
        assert_eq!(
            parse(&formatted)
                .unwrap()
                .get("note")
                .and_then(Value::as_str),
            Some("café")
        );
    }

    #[test]
    fn json_strings_reject_invalid_utf8() {
        let mut lone = Parser {
            bytes: b"\"\xff\"",
            index: 0,
        };
        let err = lone.string().unwrap_err();
        assert!(err.message.contains("malformed"));
        let mut truncated = Parser {
            bytes: b"\"\xc3\"",
            index: 0,
        };
        assert!(truncated.string().is_err());
        let mut overlong = Parser {
            bytes: b"\"\xc0\xaf\"",
            index: 0,
        };
        assert!(overlong.string().is_err());
    }

    #[test]
    fn form_values_keep_utf8_and_reject_invalid_bytes() {
        assert_eq!(decode_form_value("%C3%A9").unwrap(), "é");
        assert_eq!(decode_form_value("é").unwrap(), "é");
        assert_eq!(decode_form_value("caf%C3%A9").unwrap(), "café");
        assert_eq!(decode_form_value("café").unwrap(), "café");
        assert!(decode_form_value("%FF").is_err());
        assert!(decode_form_value("%C3").is_err());
        assert!(decode_form_value("%C3%28").is_err());
        assert!(decode_form_value_max("%C3%A9", 1)
            .unwrap_err()
            .message
            .contains("exceeds 1"));
        assert_eq!(decode_form_value_max("%C3%A9", 2).unwrap(), "é");
    }

    /// Same cases as `http-server` `form_decoded`. The HTTP crate cannot
    /// depend on `config` without changing `Cargo.lock`, so both copies
    /// stay pinned to this table.
    #[test]
    fn form_decoder_matches_the_http_server_copy() {
        assert_eq!(form_value("note=a+b", "note"), Some("a+b"));
        assert_eq!(form_value("bare", "bare"), Some(""));
        assert_eq!(form_value("a=1", "missing"), None);
        assert_eq!(decode_form_value("").unwrap(), "");
        assert_eq!(decode_form_value("a+b").unwrap(), "a b");
        assert_eq!(decode_form_value("%2F").unwrap(), "/");
        assert_eq!(decode_form_value("%2f").unwrap(), "/");
        assert_eq!(decode_form_value("%C3%A9").unwrap(), "é");
        assert_eq!(decode_form_value("%20x").unwrap(), " x");
        assert_eq!(
            decode_form_value("%").unwrap_err().message,
            "malformed form"
        );
        assert!(decode_form_value("%2").is_err());
        assert!(decode_form_value("%GG").is_err());
        assert!(decode_form_value("%2G").is_err());
        assert!(decode_form_value("%FF").is_err());
        let too_long = "a".repeat(UPLOAD_MAX + 1);
        assert_eq!(
            decode_form_value(&too_long).unwrap_err().message,
            "upload exceeds 4096 bytes"
        );
        assert_eq!(
            decode_form_value(&"b".repeat(UPLOAD_MAX)).unwrap().len(),
            UPLOAD_MAX
        );
    }

    #[test]
    fn static_network_reverts_only_after_the_timeout() {
        let wait = NetWatch {
            pending: true,
            static_mode: true,
            address_up: false,
            elapsed_ms: 1000,
            limit_ms: 20_000,
        };
        assert_eq!(net_watch(wait), "wait");
        let revert = NetWatch {
            elapsed_ms: 20_000,
            ..wait
        };
        assert_eq!(net_watch(revert), "revert");
        let held = NetWatch {
            address_up: true,
            elapsed_ms: 20_000,
            ..wait
        };
        assert_eq!(net_watch(held), "hold");
        let dhcp = NetWatch {
            static_mode: false,
            ..wait
        };
        assert_eq!(net_watch(dhcp), "idle");
    }

    #[test]
    fn watchdog_section_defaults_bounds_and_target() {
        let sample = sample_config("");
        check(&parse(&sample).unwrap(), main_fields()).unwrap();
        check_watchdog(&parse(&sample).unwrap()).unwrap();
        let with = |body: &str| {
            let mut text = sample.clone();
            text.pop();
            text.push_str(",\"watchdog\":");
            text.push_str(body);
            text.push('}');
            text
        };
        let ok = with(
            r#"{"enabled":1,"target":"10.0.2.2","interval_secs":30,"timeout_secs":900,"boot_grace_secs":60}"#,
        );
        check(&parse(&ok).unwrap(), main_fields()).unwrap();
        check_watchdog(&parse(&ok).unwrap()).unwrap();
        let disabled_empty = with(
            r#"{"enabled":0,"target":"","interval_secs":30,"timeout_secs":900,"boot_grace_secs":60}"#,
        );
        check_watchdog(&parse(&disabled_empty).unwrap()).unwrap();
        let bad_target = with(
            r#"{"enabled":1,"target":"","interval_secs":30,"timeout_secs":900,"boot_grace_secs":60}"#,
        );
        assert!(check_watchdog(&parse(&bad_target).unwrap()).is_err());
        let host = with(
            r#"{"enabled":1,"target":"gateway.local","interval_secs":30,"timeout_secs":900,"boot_grace_secs":60}"#,
        );
        assert!(check_watchdog(&parse(&host).unwrap()).is_err());
        let short = with(
            r#"{"enabled":1,"target":"10.0.2.2","interval_secs":30,"timeout_secs":50,"boot_grace_secs":60}"#,
        );
        assert!(check(&parse(&short).unwrap(), main_fields()).is_err());
        let tight = with(
            r#"{"enabled":1,"target":"10.0.2.2","interval_secs":40,"timeout_secs":60,"boot_grace_secs":60}"#,
        );
        assert!(check_watchdog(&parse(&tight).unwrap()).is_err());
        assert!(watchdog_is_default(false, "", 30, 900, 60));
        assert!(!watchdog_is_default(true, "10.0.2.2", 30, 900, 60));
        assert!(!watchdog_is_default(false, "", 60, 900, 60));
    }

    #[test]
    fn ntp_servers_keep_the_config_bounds() {
        let host = parse_ntp_server("0.pool.ntp.org").unwrap();
        assert_eq!(host.host, "0.pool.ntp.org");
        assert_eq!(host.port, 123);
        assert!(host.ip.is_none());
        let mut buf = [0u8; 64];
        let mut nrep = 0;
        while nrep < 10_000 {
            let (name, port, ip) = ntp_server_parts("0.pool.ntp.org").unwrap();
            assert_eq!(name.len(), 14);
            assert_eq!(port, 123);
            assert!(ip.is_none());
            buf[..name.len()].copy_from_slice(name.as_bytes());
            nrep += 1;
        }
        assert_eq!(&buf[..14], b"0.pool.ntp.org");
        let ip = parse_ntp_server("10.0.2.2:1123").unwrap();
        assert_eq!(ip.ip, Some([10, 0, 2, 2]));
        assert_eq!(ip.port, 1123);
        assert!(parse_ntp_server("10.0.2.2:0").is_none());
        assert!(parse_ntp_server("").is_none());
        assert!(parse_ntp_server("-bad.example").is_none());
        let mut doc = parse(&sample_config("")).unwrap();
        if let Value::Object(items) = &mut doc {
            items.push((
                String::from("ntp"),
                Value::Object(alloc::vec![
                    (
                        String::from("servers"),
                        Value::Array(alloc::vec![Value::String(String::from("not a host"))]),
                    ),
                    (String::from("interval_secs"), Value::Number(30)),
                    (String::from("serve"), Value::Number(1)),
                ]),
            ));
        }
        let text = format_document(&doc).unwrap();
        assert!(accept_main(&text).unwrap_err().message.contains("host"));
        let mut ok = parse(&sample_config("")).unwrap();
        if let Value::Object(items) = &mut ok {
            items.push((
                String::from("ntp"),
                Value::Object(alloc::vec![
                    (
                        String::from("servers"),
                        Value::Array(alloc::vec![Value::String(String::from("0.pool.ntp.org",))]),
                    ),
                    (
                        String::from("interval_secs"),
                        Value::Number(NTP_INTERVAL_DEFAULT)
                    ),
                    (String::from("serve"), Value::Number(1)),
                ]),
            ));
        }
        assert!(accept_main(&format_document(&ok).unwrap()).is_ok());
        assert!(accept_main(&sample_config("")).is_ok());
    }

    #[test]
    fn block_urls_are_capped_and_checked() {
        assert!(check_block_url("https://example.com/hosts.txt"));
        assert!(check_block_url("http://10.0.2.2:8443/list.txt"));
        assert!(!check_block_url("https://user:pass@example.com/a"));
        assert!(!check_block_url("ftp://example.com/a"));
        assert!(!check_block_url("https://"));
        assert!(!check_block_url("http://bad host/a"));
        let mut doc = parse(&sample_config("")).unwrap();
        if let Value::Object(items) = &mut doc {
            items.push((
                String::from("block"),
                Value::Object(alloc::vec![
                    (String::from("enabled"), Value::Number(1)),
                    (String::from("refresh_secs"), Value::Number(86_400)),
                    (
                        String::from("urls"),
                        Value::Array(alloc::vec![Value::String(String::from(
                            "https://example.com/hosts",
                        ))]),
                    ),
                    (String::from("allow"), Value::Array(alloc::vec![])),
                ]),
            ));
        }
        assert!(accept_main(&format_document(&doc).unwrap()).is_ok());
        let mut bad = parse(&sample_config("")).unwrap();
        if let Value::Object(items) = &mut bad {
            items.push((
                String::from("block"),
                Value::Object(alloc::vec![
                    (String::from("enabled"), Value::Number(1)),
                    (String::from("refresh_secs"), Value::Number(86_400)),
                    (
                        String::from("urls"),
                        Value::Array(alloc::vec![Value::String(String::from(
                            "https://not a url",
                        ))]),
                    ),
                    (String::from("allow"), Value::Array(alloc::vec![])),
                ]),
            ));
        }
        assert!(accept_main(&format_document(&bad).unwrap())
            .unwrap_err()
            .message
            .contains("url"));
        let mut nine = parse(&sample_config("")).unwrap();
        if let Value::Object(items) = &mut nine {
            let urls = (0..9)
                .map(|index| Value::String(alloc::format!("https://example.com/{index}")))
                .collect();
            items.push((
                String::from("block"),
                Value::Object(alloc::vec![
                    (String::from("enabled"), Value::Number(1)),
                    (String::from("refresh_secs"), Value::Number(86_400)),
                    (String::from("urls"), Value::Array(urls)),
                    (String::from("allow"), Value::Array(alloc::vec![])),
                ]),
            ));
        }
        assert!(accept_main(&format_document(&nine).unwrap()).is_err());
    }

    fn sample_config(probe: &str) -> String {
        DEFAULT_MAIN_JSON.replace(
            r#""cache_reap_interval_secs":5,"#,
            &alloc::format!(r#""cache_reap_interval_secs":5,{probe}"#),
        )
    }

    #[test]
    fn probe_interval_is_optional_and_bounded() {
        let missing = parse(&sample_config("")).unwrap();
        check(&missing, main_fields()).unwrap();
        let present = parse(&sample_config(r#""probe_interval_secs":5,"#)).unwrap();
        check(&present, main_fields()).unwrap();
        assert_eq!(
            present
                .get("dns")
                .and_then(|dns| dns.get("probe_interval_secs"))
                .and_then(Value::as_u64),
            Some(PROBE_DEFAULT)
        );
        let low = parse(&sample_config(r#""probe_interval_secs":0,"#)).unwrap();
        assert!(check(&low, main_fields())
            .unwrap_err()
            .message
            .contains("out of bounds"));
        let high = parse(&sample_config(r#""probe_interval_secs":3601,"#)).unwrap();
        assert!(check(&high, main_fields())
            .unwrap_err()
            .message
            .contains("out of bounds"));
        let formatted = format_document(&present).unwrap();
        assert!(formatted.starts_with("{\n"));
        assert!(formatted.contains("\"probe_interval_secs\": 5"));
        assert_eq!(parse(&formatted).unwrap(), present);
    }

    fn with_board(detect: u64) -> String {
        let base = sample_config("");
        let mut text = String::from(&base[..base.len() - 1]);
        text.push_str(",\"board\":{\"detect\":");
        text.push_str(&alloc::format!("{detect}"));
        text.push_str("}}");
        text
    }

    #[test]
    fn board_detect_is_optional_and_only_zero_or_one() {
        let missing = parse(&sample_config("")).unwrap();
        check(&missing, main_fields()).unwrap();
        check(&parse(&with_board(0)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_board(1)).unwrap(), main_fields()).unwrap();
        let err = check(&parse(&with_board(2)).unwrap(), main_fields()).unwrap_err();
        assert!(err.message.contains("out of bounds"));
    }

    fn with_hdmi_reboot_notify(value: u64) -> String {
        let base = sample_config("");
        // Insert hdmi_reboot_notify into display section
        let replaced = base.replace(
            r#""display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}"#,
            &alloc::format!(
                r#""display":{{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0,"hdmi_reboot_notify":{value}}}"#
            ),
        );
        replaced
    }

    #[test]
    fn hdmi_reboot_notify_is_optional_and_boolean() {
        // Missing key is allowed.
        let missing = parse(&sample_config("")).unwrap();
        check(&missing, main_fields()).unwrap();

        // 0 and 1 are valid
        check(&parse(&with_hdmi_reboot_notify(0)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_hdmi_reboot_notify(1)).unwrap(), main_fields()).unwrap();

        // 2+ are out of bounds
        let err = check(&parse(&with_hdmi_reboot_notify(2)).unwrap(), main_fields()).unwrap_err();
        assert!(err.message.contains("out of bounds"));
    }

    fn with_hdmi_warm_rebringup(value: u64) -> String {
        let base = sample_config("");
        base.replace(
            r#""display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}"#,
            &alloc::format!(
                r#""display":{{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0,"hdmi_warm_rebringup":{value}}}"#
            ),
        )
    }

    #[test]
    fn hdmi_warm_rebringup_is_optional_and_boolean() {
        let missing = parse(&sample_config("")).unwrap();
        check(&missing, main_fields()).unwrap();
        check(&parse(&with_hdmi_warm_rebringup(0)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_hdmi_warm_rebringup(1)).unwrap(), main_fields()).unwrap();
        let err = check(&parse(&with_hdmi_warm_rebringup(2)).unwrap(), main_fields()).unwrap_err();
        assert!(err.message.contains("out of bounds"));
        assert!(err.text().contains("hdmi_warm_rebringup"));
    }

    fn with_hdmi_hpd_wait(value: u64) -> String {
        let base = sample_config("");
        base.replace(
            r#""display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}"#,
            &alloc::format!(
                r#""display":{{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0,"hdmi_hpd_wait_ms":{value}}}"#
            ),
        )
    }

    #[test]
    fn hdmi_hpd_wait_ms_defaults_and_clamps() {
        assert_eq!(HDMI_HPD_WAIT_DEFAULT_MS, 15_000);
        assert_eq!(HDMI_HPD_WAIT_MIN_MS, 500);
        assert_eq!(HDMI_HPD_WAIT_MAX_MS, 30_000);
        assert_eq!(clamp_hdmi_hpd_wait_ms(0), 500);
        assert_eq!(clamp_hdmi_hpd_wait_ms(499), 500);
        assert_eq!(clamp_hdmi_hpd_wait_ms(500), 500);
        assert_eq!(clamp_hdmi_hpd_wait_ms(15_000), 15_000);
        assert_eq!(clamp_hdmi_hpd_wait_ms(30_000), 30_000);
        assert_eq!(clamp_hdmi_hpd_wait_ms(30_001), 30_000);
        assert_eq!(clamp_hdmi_hpd_wait_ms(u64::MAX), 30_000);

        let missing = parse(&sample_config("")).unwrap();
        check(&missing, main_fields()).unwrap();
        assert!(missing
            .get("display")
            .unwrap()
            .get("hdmi_hpd_wait_ms")
            .is_none());

        check(&parse(&with_hdmi_hpd_wait(500)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_hdmi_hpd_wait(15_000)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_hdmi_hpd_wait(30_000)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_hdmi_hpd_wait(100)).unwrap(), main_fields()).unwrap();
        check(&parse(&with_hdmi_hpd_wait(40_000)).unwrap(), main_fields()).unwrap();

        let bad =
            sample_config("").replace(r#""hdmi":0}"#, r#""hdmi":0,"hdmi_hpd_wait_ms":"15000"}"#);
        let err = check(&parse(&bad).unwrap(), main_fields()).unwrap_err();
        assert!(err.text().contains("hdmi_hpd_wait_ms"));
        assert!(err.text().contains("expected integer"));

        let present = parse(&with_hdmi_hpd_wait(500)).unwrap();
        let formatted = format_document(&present).unwrap();
        assert!(formatted.starts_with("{\n"));
        assert!(formatted.contains("\"hdmi_hpd_wait_ms\": 500"));
        assert_eq!(parse(&formatted).unwrap(), present);
    }

    fn with_hdmi_warm_fw_reprobe(value: u64) -> String {
        let base = sample_config("");
        base.replace(
            r#""display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}"#,
            &alloc::format!(
                r#""display":{{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0,"hdmi_warm_fw_reprobe":{value}}}"#
            ),
        )
    }

    #[test]
    fn hdmi_warm_fw_reprobe_is_optional_zero_one_or_two() {
        let missing = parse(&sample_config("")).unwrap();
        check(&missing, main_fields()).unwrap();
        assert!(missing
            .get("display")
            .unwrap()
            .get("hdmi_warm_fw_reprobe")
            .is_none());
        check(
            &parse(&with_hdmi_warm_fw_reprobe(0)).unwrap(),
            main_fields(),
        )
        .unwrap();
        check(
            &parse(&with_hdmi_warm_fw_reprobe(1)).unwrap(),
            main_fields(),
        )
        .unwrap();
        check(
            &parse(&with_hdmi_warm_fw_reprobe(2)).unwrap(),
            main_fields(),
        )
        .unwrap();
        let err = check(
            &parse(&with_hdmi_warm_fw_reprobe(3)).unwrap(),
            main_fields(),
        )
        .unwrap_err();
        assert!(err.message.contains("out of bounds"));
        assert!(err.text().contains("hdmi_warm_fw_reprobe"));
        let bad =
            sample_config("").replace(r#""hdmi":0}"#, r#""hdmi":0,"hdmi_warm_fw_reprobe":"1"}"#);
        let err = check(&parse(&bad).unwrap(), main_fields()).unwrap_err();
        assert!(err.text().contains("hdmi_warm_fw_reprobe"));
        assert!(err.text().contains("expected integer"));

        let present = parse(&with_hdmi_warm_fw_reprobe(2)).unwrap();
        let formatted = format_document(&present).unwrap();
        assert!(formatted.starts_with("{\n"));
        assert!(formatted.contains("\"hdmi_warm_fw_reprobe\": 2"));
        assert_eq!(parse(&formatted).unwrap(), present);
        let zero = parse(&with_hdmi_warm_fw_reprobe(0)).unwrap();
        let zero_text = format_document(&zero).unwrap();
        assert!(zero_text.contains('\n'));
        assert!(zero_text.contains("\"hdmi_warm_fw_reprobe\": 0"));
        assert_eq!(parse(&zero_text).unwrap(), zero);
    }

    fn with_hdmi_warm_native(value: u64) -> String {
        sample_config("").replace(
            r#""hdmi":0}"#,
            &format!(r#""hdmi":0,"hdmi_warm_native":{value}}}"#),
        )
    }

    #[test]
    fn hdmi_warm_native_is_optional_zero_one_or_two() {
        check(&parse(&sample_config("")).unwrap(), main_fields()).unwrap();
        for value in [0u64, 1, 2] {
            let doc = parse(&with_hdmi_warm_native(value)).unwrap();
            check(&doc, main_fields()).unwrap();
            let formatted = format_document(&doc).unwrap();
            assert!(formatted.contains('\n'));
            assert!(formatted.contains(&format!("\"hdmi_warm_native\": {value}")));
        }
        let err = check(&parse(&with_hdmi_warm_native(3)).unwrap(), main_fields()).unwrap_err();
        assert!(err.text().contains("hdmi_warm_native"));
        let bad = sample_config("").replace(r#""hdmi":0}"#, r#""hdmi":0,"hdmi_warm_native":"1"}"#);
        let err = check(&parse(&bad).unwrap(), main_fields()).unwrap_err();
        assert!(err.text().contains("hdmi_warm_native"));
    }

    fn block_main(urls: &[&str], allow: &[&str]) -> Value {
        let mut main = parse(&sample_config("")).unwrap();
        let url_values = urls
            .iter()
            .map(|url| Value::String((*url).to_string()))
            .collect();
        let allow_values = allow
            .iter()
            .map(|name| Value::String((*name).to_string()))
            .collect();
        if let Value::Object(items) = &mut main {
            items.push((
                String::from("block"),
                Value::Object(vec![
                    (String::from("enabled"), Value::Number(1)),
                    (String::from("refresh_secs"), Value::Number(86_400)),
                    (String::from("urls"), Value::Array(url_values)),
                    (String::from("allow"), Value::Array(allow_values)),
                ]),
            ));
        }
        main
    }

    #[test]
    fn block_section_migrates_to_v2_and_keeps_the_old_keys() {
        let main = block_main(
            &["https://example.com/hosts.txt", "https://example.com/b.txt"],
            &["ads.example"],
        );
        let snapshot = main.clone();
        let migrated = migrate_block_section(&main).unwrap().unwrap();
        assert_eq!(main, snapshot);
        let legacy = format_document(&main).unwrap();
        assert!(accept_main(&legacy).is_ok());
        assert!(legacy.contains("\"urls\""));
        assert!(!legacy.contains("\"lists\""));
        assert!(migrated.starts_with("{\n"));
        assert!(migrated.contains("\"version\": 2"));
        assert!(migrated.contains("\"note\": \"\""));
        assert!(migrated.contains("\"lists\""));
        assert!(!migrated.contains("\"urls\""));
        let doc = parse(&migrated).unwrap();
        let lists = doc.get("lists").and_then(Value::as_array).unwrap();
        assert_eq!(lists.len(), 2);
        for list in lists {
            assert_eq!(list.get("note").and_then(Value::as_str), Some(""));
            assert_eq!(list.get("enabled").and_then(Value::as_u64), Some(1));
        }
        assert_eq!(
            doc.get("allow").and_then(Value::as_array).unwrap()[0].as_str(),
            Some("ads.example")
        );
        assert_eq!(accept_block(&migrated).unwrap(), migrated);
        assert!(migrate_block_section(&parse(&sample_config("")).unwrap()).is_none());
    }

    #[test]
    fn block_notes_round_trip_with_escapes() {
        let note = "say \"hi\" \\ path\n\té";
        let value = block_value(
            true,
            BLOCK_REFRESH_DEFAULT,
            &[BlockListIn {
                url: "https://example.com/hosts.txt",
                note,
                enabled: false,
            }],
            &["ok.example"],
        );
        let text = format_block_document(&value).unwrap();
        assert!(text.contains("\\\""));
        assert!(text.contains("\\\\"));
        assert!(text.contains("\\n"));
        assert!(text.contains("\\t"));
        assert!(text.contains("\\u00e9"));
        assert_eq!(accept_block(&text).unwrap(), text);
        let parsed = parse(&text).unwrap();
        let got = parsed.get("lists").and_then(Value::as_array).unwrap()[0]
            .get("note")
            .and_then(Value::as_str)
            .unwrap();
        assert_eq!(got, note);
        assert_eq!(got.len(), note.len());
        assert_eq!(
            parsed.get("lists").and_then(Value::as_array).unwrap()[0]
                .get("enabled")
                .and_then(Value::as_u64),
            Some(0)
        );
    }

    #[test]
    fn block_doc_limits_and_pretty_form_past_the_http_body() {
        assert!(accept_block(
            r#"{"version":1,"enabled":1,"refresh_secs":86400,"lists":[],"allow":[]}"#
        )
        .is_err());
        assert!(accept_block(
            r#"{"version":2,"enabled":1,"refresh_secs":86400,"lists":[],"allow":[],"extra":1}"#
        )
        .unwrap_err()
        .message
        .contains("unknown"));
        let too_long = "n".repeat(BLOCK_NOTE_LEN + 1);
        let note_value = block_value(
            true,
            BLOCK_REFRESH_DEFAULT,
            &[BlockListIn {
                url: "https://example.com/a",
                note: &too_long,
                enabled: true,
            }],
            &[],
        );
        assert!(check_block_doc(&note_value)
            .unwrap_err()
            .text()
            .contains("note"));
        let bad_url = block_value(
            true,
            BLOCK_REFRESH_DEFAULT,
            &[BlockListIn {
                url: "ftp://example.com/a",
                note: "",
                enabled: true,
            }],
            &[],
        );
        assert!(check_block_doc(&bad_url)
            .unwrap_err()
            .message
            .contains("url"));
        let dup_urls = [
            String::from("https://example.com/a"),
            String::from("https://example.com/a"),
        ];
        let dup = block_value(
            true,
            BLOCK_REFRESH_DEFAULT,
            &[
                BlockListIn {
                    url: &dup_urls[0],
                    note: "",
                    enabled: true,
                },
                BlockListIn {
                    url: &dup_urls[1],
                    note: "",
                    enabled: true,
                },
            ],
            &[],
        );
        assert!(check_block_doc(&dup)
            .unwrap_err()
            .message
            .contains("duplicate"));
        let extra: Vec<String> = (0..=BLOCK_LIST_MAX)
            .map(|index| alloc::format!("https://example.com/{index}"))
            .collect();
        let extra_in: Vec<BlockListIn> = extra
            .iter()
            .map(|url| BlockListIn {
                url,
                note: "",
                enabled: true,
            })
            .collect();
        assert!(
            check_block_doc(&block_value(true, BLOCK_REFRESH_DEFAULT, &extra_in, &[])).is_err()
        );
        let high = "\u{10000}";
        let high_value = block_value(
            true,
            BLOCK_REFRESH_DEFAULT,
            &[BlockListIn {
                url: "https://example.com/a",
                note: high,
                enabled: true,
            }],
            &[],
        );
        assert!(check_block_doc(&high_value)
            .unwrap_err()
            .message
            .contains("character"));

        let owned: Vec<(String, String)> = (0..BLOCK_LIST_MAX)
            .map(|index| {
                let mut url = alloc::format!("https://example.com/{index}/");
                while url.len() < BLOCK_URL_LEN {
                    url.push('a');
                }
                url.truncate(BLOCK_URL_LEN);
                (url, "n".repeat(BLOCK_NOTE_LEN))
            })
            .collect();
        let inputs: Vec<BlockListIn> = owned
            .iter()
            .map(|(url, note)| BlockListIn {
                url,
                note,
                enabled: true,
            })
            .collect();
        let full =
            format_block_document(&block_value(true, BLOCK_REFRESH_DEFAULT, &inputs, &[])).unwrap();
        assert!(full.len() > UPLOAD_MAX, "len {}", full.len());
        assert!(full.len() > 10 * 1024, "len {}", full.len());
        assert!(full.len() <= 20 * 1024, "len {}", full.len());
        assert!(full.len() <= BLOCK_DOC_MAX, "len {}", full.len());
        assert!(full.lines().count() > 10);
        assert_eq!(accept_block(&full).unwrap(), full);

        let mut labels = Vec::new();
        labels.push("a".repeat(63));
        labels.push("a".repeat(63));
        labels.push("a".repeat(63));
        labels.push("a".repeat(61));
        let host = labels.join(".");
        assert_eq!(host.len(), 253);
        let allow: Vec<&str> = (0..BLOCK_ALLOW_MAX).map(|_| host.as_str()).collect();
        let with_allow =
            format_block_document(&block_value(true, BLOCK_REFRESH_DEFAULT, &inputs, &allow))
                .unwrap();
        assert!(with_allow.len() > full.len());
        assert!(
            with_allow.len() <= BLOCK_DOC_MAX,
            "len {}",
            with_allow.len()
        );
        assert!(with_allow.contains('\n'));
        assert_eq!(accept_block(&with_allow).unwrap(), with_allow);
    }

    fn list_in<'a>(url: &'a str, note: &'a str, enabled: bool) -> BlockListIn<'a> {
        BlockListIn { url, note, enabled }
    }

    #[test]
    fn posted_urls_keep_lists_the_form_cannot_show() {
        let note = "say \"hi\" \\ path";
        let current = [
            list_in("https://example.com/shown", note, true),
            list_in("https://example.com/off", "disabled \"x\"", false),
            list_in("https://example.com/e2", "two", true),
            list_in("https://example.com/e3", "three", true),
            list_in("https://example.com/e4", "four", true),
            list_in("https://example.com/e5", "five", true),
            list_in("https://example.com/e6", "six", true),
            list_in("https://example.com/e7", "seven", true),
            list_in("https://example.com/e8", "eight", true),
            list_in("https://example.com/ninth", "past the form", true),
        ];
        let shown = [
            "https://example.com/shown",
            "https://example.com/e2",
            "https://example.com/e3",
            "https://example.com/e4",
            "https://example.com/e5",
            "https://example.com/e6",
            "https://example.com/e7",
            "https://example.com/e8",
        ];
        let posted = [
            "https://example.com/e2",
            "https://example.com/e3",
            "https://example.com/e4",
            "https://example.com/e5",
            "https://example.com/e6",
            "https://example.com/e7",
            "https://example.com/e8",
            "https://example.com/new",
        ];
        let merged = merge_block_urls(&current, &shown, &posted).unwrap();
        let urls: Vec<&str> = merged.iter().map(|list| list.url.as_str()).collect();
        assert!(!urls.contains(&"https://example.com/shown"));
        assert_eq!(
            merged.iter().find(|list| list.url.contains("/off")),
            Some(&MergedList {
                url: String::from("https://example.com/off"),
                note: String::from("disabled \"x\""),
                enabled: false,
            })
        );
        assert!(urls.contains(&"https://example.com/ninth"));
        assert_eq!(
            merged
                .iter()
                .find(|list| list.url.contains("/ninth"))
                .map(|list| list.note.as_str()),
            Some("past the form")
        );
        let added = merged
            .iter()
            .find(|list| list.url.contains("/new"))
            .unwrap();
        assert!(added.enabled);
        assert_eq!(added.note, "");
        let kept = merged.iter().find(|list| list.url.contains("/e2")).unwrap();
        assert_eq!(kept.note, "two");
        assert!(kept.enabled);
        let same = merge_block_urls(&current, &shown, &shown).unwrap();
        assert_eq!(same.len(), current.len());
        assert_eq!(same[0].note, note);
        assert!(same[0].enabled);
        assert!(!same[1].enabled);
    }

    #[test]
    fn a_posted_url_past_the_list_cap_is_rejected() {
        let owned: Vec<String> = (0..BLOCK_LIST_MAX)
            .map(|index| alloc::format!("https://example.com/list{index}"))
            .collect();
        let current: Vec<BlockListIn> = owned
            .iter()
            .map(|url| BlockListIn {
                url,
                note: "",
                enabled: true,
            })
            .collect();
        let shown: Vec<&str> = owned.iter().take(7).map(String::as_str).collect();
        let mut posted = shown.clone();
        posted.push("https://example.com/one-more");
        let err = merge_block_urls(&current, &shown, &posted).unwrap_err();
        assert_eq!(err.text(), "lists: out of bounds (max 64)");
        let kept = merge_block_urls(&current, &shown, &shown).unwrap();
        assert_eq!(kept.len(), BLOCK_LIST_MAX);
    }

    #[test]
    fn merge_never_drops_unshown_urls() {
        let owned: Vec<String> = (0..50)
            .map(|index| alloc::format!("https://example.com/list{index:02}"))
            .collect();
        let current: Vec<BlockListIn> = owned
            .iter()
            .map(|url| BlockListIn {
                url,
                note: "kept",
                enabled: true,
            })
            .collect();
        let shown: Vec<&str> = owned
            .iter()
            .take(BLOCK_URL_MAX)
            .map(String::as_str)
            .collect();
        let posted = shown.clone();
        let merged = merge_block_urls(&current, &shown, &posted).unwrap();
        assert_eq!(merged.len(), 50);
        for url in &owned {
            assert!(
                merged.iter().any(|list| list.url == *url),
                "dropped unshown {url}"
            );
        }
        let posted_drop: Vec<&str> = shown.iter().copied().skip(1).collect();
        let dropped = merge_block_urls(&current, &shown, &posted_drop).unwrap();
        assert_eq!(dropped.len(), 49);
        assert!(!dropped.iter().any(|list| list.url == owned[0]));
        for url in owned.iter().skip(1) {
            assert!(dropped.iter().any(|list| list.url == *url), "{url}");
        }
        assert_eq!(
            BLOCK_STATS_MAX,
            48 + BLOCK_LIST_MAX * (36 + BLOCK_URL_LEN + BLOCK_ERR_LEN)
        );
        assert!(BLOCK_STATS_MAX > 2048);
        const { assert!(BLOCK_URL_MAX == 8) };
    }

    fn add(url: &str, note: &str, enabled: bool) -> BlockEdit {
        BlockEdit::Add {
            url: url.to_string(),
            note: note.to_string(),
            enabled,
        }
    }

    #[test]
    fn block_page_adds_removes_notes_and_enables() {
        let mut doc = BlockDoc::empty();
        doc = apply_block_edit(&doc, add("https://example.com/a.txt", "", true)).unwrap();
        doc = apply_block_edit(&doc, add("http://10.0.2.2/list.txt", "lan", false)).unwrap();
        assert_eq!(doc.lists.len(), 2);
        assert!(!doc.lists[1].enabled);
        doc = apply_block_edit(
            &doc,
            BlockEdit::Note {
                url: String::from("https://example.com/a.txt"),
                note: String::from("say \"hi\""),
            },
        )
        .unwrap();
        doc = apply_block_edit(
            &doc,
            BlockEdit::ListEnabled {
                url: String::from("http://10.0.2.2/list.txt"),
                enabled: true,
            },
        )
        .unwrap();
        assert!(doc.lists[1].enabled);
        assert_eq!(doc.lists[0].note, "say \"hi\"");
        doc = apply_block_edit(
            &doc,
            BlockEdit::Settings {
                enabled: true,
                refresh_secs: 7_200,
                allow: vec![String::from("ads.example")],
            },
        )
        .unwrap();
        doc = apply_block_edit(
            &doc,
            BlockEdit::Remove {
                url: String::from("https://example.com/a.txt"),
            },
        )
        .unwrap();
        assert_eq!(doc.lists.len(), 1);
        assert_eq!(doc.lists[0].url, "http://10.0.2.2/list.txt");
        let off = apply_block_edit(&doc, add("https://example.com/off.txt", "off", false)).unwrap();
        let cleared = apply_block_edit(
            &off,
            BlockEdit::Remove {
                url: String::from("https://example.com/off.txt"),
            },
        )
        .unwrap();
        assert_eq!(cleared.lists.len(), 1);
        let text = doc.render().unwrap();
        assert!(text.starts_with("{\n"));
        assert!(text.contains("\"version\": 2"));
        assert_eq!(BlockDoc::from_text(&text).unwrap(), doc);
        let err = apply_block_edit(&doc, add("ftp://example.com/a", "", true)).unwrap_err();
        assert!(err.text().contains("url"));
        assert_eq!(doc.lists.len(), 1);
    }

    #[test]
    fn block_page_stops_at_64_and_a_disabled_list_can_be_removed() {
        let mut doc = BlockDoc::empty();
        let mut index = 0;
        while index < BLOCK_LIST_MAX {
            let url = alloc::format!("https://example.com/n{index}.txt");
            let enabled = index + 1 != BLOCK_LIST_MAX;
            doc = apply_block_edit(&doc, add(&url, "", enabled)).unwrap();
            index += 1;
        }
        assert!(!doc.lists.last().unwrap().enabled);
        let before = doc.clone();
        let err =
            apply_block_edit(&doc, add("https://example.com/one-more.txt", "", true)).unwrap_err();
        assert_eq!(err.text(), "lists: out of bounds (max 64)");
        assert_eq!(doc, before);
        let last = doc.lists.last().unwrap().url.clone();
        doc = apply_block_edit(&doc, BlockEdit::Remove { url: last }).unwrap();
        assert_eq!(doc.lists.len(), BLOCK_LIST_MAX - 1);
        doc = apply_block_edit(&doc, add("https://example.com/one-more.txt", "new", true)).unwrap();
        assert_eq!(doc.lists.len(), BLOCK_LIST_MAX);
        assert_eq!(
            doc.lists.last().unwrap().url,
            "https://example.com/one-more.txt"
        );
    }

    fn sample_doc() -> BlockDoc {
        let mut doc = BlockDoc::empty();
        doc.enabled = true;
        doc = apply_block_edit(&doc, add("http://10.0.2.2/a.txt?x=1", "", true)).unwrap();
        doc = apply_block_edit(&doc, add("http://10.0.2.2/b.txt", "", true)).unwrap();
        doc = apply_block_edit(&doc, add("http://10.0.2.2/off.txt", "off", false)).unwrap();
        doc
    }

    #[test]
    fn download_now_parses_the_url_and_refuses_a_list_that_will_not_fetch() {
        assert!(
            parse_download_ask("op=add&url=http%3A%2F%2Fexample.com%2Fa")
                .unwrap()
                .is_none()
        );
        assert!(parse_download_ask("csrf=abcdef&op=settings")
            .unwrap()
            .is_none());
        assert_eq!(
            parse_download_ask("csrf=tok&op=fetch").unwrap(),
            Some(DownloadAsk::All)
        );
        assert!(parse_download_ask("op=fetch&url=").is_err());
        assert!(parse_download_ask("op=fetch&url=ftp%3A%2F%2Fexample.com%2Fa").is_err());
        let one = parse_download_ask("csrf=tok&op=fetch&url=http%3A%2F%2F10.0.2.2%2Fa.txt%3Fx%3D1")
            .unwrap()
            .unwrap();
        assert_eq!(
            one,
            DownloadAsk::One(String::from("http://10.0.2.2/a.txt?x=1"))
        );

        let doc = sample_doc();
        assert!(accept_download(&doc, &DownloadAsk::All).is_ok());
        assert!(accept_download(&doc, &one).is_ok());
        let off = DownloadAsk::One(String::from("http://10.0.2.2/off.txt"));
        assert_eq!(
            accept_download(&doc, &off).unwrap_err().text(),
            "lists: list is disabled"
        );
        let missing = DownloadAsk::One(String::from("http://10.0.2.2/gone.txt"));
        assert_eq!(
            accept_download(&doc, &missing).unwrap_err().text(),
            "lists: list is not in BLOCK.JSN"
        );
        let mut stopped = doc.clone();
        stopped.enabled = false;
        assert_eq!(
            accept_download(&stopped, &DownloadAsk::All)
                .unwrap_err()
                .text(),
            "enabled: blocking is off"
        );
        let mut none = doc.clone();
        for list in &mut none.lists {
            list.enabled = false;
        }
        assert_eq!(
            accept_download(&none, &DownloadAsk::All)
                .unwrap_err()
                .text(),
            "lists: no enabled list"
        );

        assert_eq!(
            block_fetch_label(
                1,
                1,
                "http://10.0.2.2/a.txt?x=1",
                "http://10.0.2.2/a.txt?x=1",
                true
            ),
            "queued"
        );
        assert_eq!(
            block_fetch_label(
                2,
                1,
                "http://10.0.2.2/a.txt?x=1",
                "http://10.0.2.2/b.txt",
                true
            ),
            "idle"
        );
        assert_eq!(
            block_fetch_label(2, 0, "", "http://10.0.2.2/b.txt", true),
            "running"
        );
        assert_eq!(
            block_fetch_label(2, 0, "", "http://10.0.2.2/off.txt", false),
            "idle"
        );
        assert_eq!(
            block_fetch_label(0, 0, "", "http://10.0.2.2/b.txt", true),
            "idle"
        );
        assert_eq!(block_fetch_word(1), "queued");
        assert_eq!(block_fetch_word(2), "running");
        assert_eq!(block_fetch_word(0), "idle");
        assert_eq!(block_fetch_word(9), "idle");
    }

    #[test]
    fn block_writes_reject_a_missing_csrf_token() {
        let body = "op=add&url=https%3A%2F%2Fexample.com%2Fa.txt";
        assert!(!csrf_matches("abcdef", body));
        assert!(!csrf_matches("abcdef", "op=add&csrf="));
        assert!(csrf_matches(
            "abcdef",
            "csrf=abcdef&op=remove&url=https%3A%2F%2Fexample.com%2Fa.txt"
        ));
        assert!(!csrf_header_matches("abcdef", None));
        assert!(!csrf_header_matches("abcdef", Some("abcdee")));
        assert!(!csrf_header_matches("", Some("")));
        assert!(csrf_header_matches("abcdef", Some("abcdef")));
    }

    #[test]
    fn block_upload_round_trip_leaves_the_file_when_rejected() {
        let mut stored = None;
        let err = commit_block_upload(&mut stored, "not json");
        assert!(err.is_err());
        assert!(stored.is_none());
        let first = apply_block_edit(
            &BlockDoc::empty(),
            add("https://example.com/a.txt", "keep", true),
        )
        .unwrap()
        .render()
        .unwrap();
        commit_block_upload(&mut stored, &first).unwrap();
        let kept = stored.clone();
        assert_eq!(stored.as_deref(), Some(first.as_str()));
        assert!(commit_block_upload(&mut stored, "{\"version\":1}").is_err());
        assert_eq!(stored, kept);
        assert!(commit_block_upload(&mut stored, "not json").is_err());
        assert_eq!(stored, kept);
        let again = stored.clone().unwrap();
        commit_block_upload(&mut stored, &again).unwrap();
        assert_eq!(stored.as_deref(), Some(again.as_str()));
        assert_eq!(accept_block(&again).unwrap(), again);

        let mut compact =
            String::from("{\"version\":2,\"enabled\":1,\"refresh_secs\":86400,\"lists\":[");
        let note = "é".repeat(BLOCK_NOTE_LEN);
        let mut index = 0;
        while index < BLOCK_LIST_MAX {
            if index != 0 {
                compact.push(',');
            }
            compact.push_str(&alloc::format!(
                "{{\"url\":\"https://example.com/u{index}.txt\",\"note\":\"{note}\",\"enabled\":1}}"
            ));
            index += 1;
        }
        compact.push_str("],\"allow\":[]}");
        assert!(compact.len() <= BLOCK_DOC_MAX, "compact {}", compact.len());
        let expanded = accept_block(&compact);
        if expanded.is_err() {
            assert!(commit_block_upload(&mut stored, &compact).is_err());
            assert_eq!(stored.as_deref(), Some(again.as_str()));
        }
    }

    fn filled(count: usize) -> BlockDoc {
        let mut doc = BlockDoc::empty();
        let mut index = 0;
        while index < count {
            let url = alloc::format!("https://example.com/n{index}.txt");
            doc = apply_block_edit(&doc, add(&url, "kept", index != 1)).unwrap();
            index += 1;
        }
        doc
    }

    #[test]
    fn adlists_paste_merges_and_skips_comments() {
        assert!(64 * (BLOCK_URL_LEN + 1) <= ADLISTS_TEXT_MAX);
        assert_eq!(ADLISTS_TEXT_MAX, 16 * 1024);
        let mut doc = apply_block_edit(
            &BlockDoc::empty(),
            add("https://example.com/keep.txt", "say \"hi\"", false),
        )
        .unwrap();
        doc = apply_block_edit(
            &doc,
            BlockEdit::Settings {
                enabled: true,
                refresh_secs: 7_200,
                allow: vec![String::from("ok.example")],
            },
        )
        .unwrap();
        let before = doc.clone();
        let text = concat!(
            "\u{feff}# Pi-hole adlists.list\r\n",
            "\r\n",
            "https://example.com/keep.txt\r\n",
            "https://example.com/new.txt\r\n",
            "https://example.com/new.txt\r\n",
            "  https://example.com/second.txt  \r\n",
            "# https://example.com/off.txt\n",
            "http://10.0.2.2/list.txt\n",
        );
        let imported = import_adlists(&doc, text).unwrap();
        assert_eq!(imported.added, 3);
        assert_eq!(imported.already, 1);
        assert_eq!(imported.repeated, 1);
        assert_eq!(doc, before);
        assert!(imported.doc.enabled);
        assert_eq!(imported.doc.refresh_secs, 7_200);
        assert_eq!(imported.doc.allow, vec![String::from("ok.example")]);
        assert_eq!(imported.doc.lists.len(), 4);
        assert_eq!(imported.doc.lists[0].url, "https://example.com/keep.txt");
        assert_eq!(imported.doc.lists[0].note, "say \"hi\"");
        assert!(!imported.doc.lists[0].enabled);
        assert_eq!(imported.doc.lists[1].url, "https://example.com/new.txt");
        assert!(imported.doc.lists[1].enabled);
        assert_eq!(imported.doc.lists[1].note, "");
        assert_eq!(imported.doc.lists[2].url, "https://example.com/second.txt");
        assert_eq!(imported.doc.lists[3].url, "http://10.0.2.2/list.txt");
        let urls: Vec<&str> = imported
            .doc
            .lists
            .iter()
            .map(|list| list.url.as_str())
            .collect();
        assert!(!urls.contains(&"https://example.com/off.txt"));
        let form_bom = "\u{ef}\u{bb}\u{bf}# form bom\nhttps://example.com/form.txt\n";
        let formed = import_adlists(&imported.doc, form_bom).unwrap();
        assert_eq!(formed.added, 1);
        assert_eq!(
            formed.doc.lists.last().unwrap().url,
            "https://example.com/form.txt"
        );
        let quiet = import_adlists(&imported.doc, "# nothing\n\n").unwrap();
        assert_eq!(quiet.added, 0);
        assert_eq!(quiet.already, 0);
        assert_eq!(quiet.repeated, 0);
        assert_eq!(quiet.doc, imported.doc);
    }

    #[test]
    fn adlists_paste_rejects_a_bad_line_and_the_65th_list() {
        let doc = filled(2);
        let err = import_adlists(&doc, "#\n\nftp://example.com/a\n").unwrap_err();
        assert_eq!(err.text(), "adlists: line 3: expected http or https url");
        assert_eq!(doc.lists.len(), 2);
        let inline = import_adlists(&doc, "https://example.com/a.txt # note\n").unwrap_err();
        assert_eq!(inline.text(), "adlists: line 1: expected http or https url");
        let long = "https://example.com/".to_string() + &"a".repeat(BLOCK_URL_LEN);
        let err = import_adlists(&doc, &long).unwrap_err();
        assert!(err.text().contains("line 1"));
        let full = filled(BLOCK_LIST_MAX);
        let err = import_adlists(&full, "https://example.com/one-more.txt\n").unwrap_err();
        assert_eq!(
            err.text(),
            "lists: out of bounds (max 64); 1 new list would not fit"
        );
        assert_eq!(full.lists.len(), BLOCK_LIST_MAX);
        let mut many = String::new();
        let mut index = 0;
        while index < BLOCK_LIST_MAX + 1 {
            many.push_str(&alloc::format!("https://example.com/u{index}.txt\n"));
            index += 1;
        }
        let err = import_adlists(&BlockDoc::empty(), &many).unwrap_err();
        assert_eq!(
            err.text(),
            "lists: out of bounds (max 64); 1 new list would not fit"
        );
        let mut big = String::from("#");
        while big.len() <= ADLISTS_TEXT_MAX {
            big.push('x');
        }
        let err = import_adlists(&doc, &big).unwrap_err();
        assert_eq!(
            err.text(),
            alloc::format!("adlists: exceeds {ADLISTS_TEXT_MAX} bytes")
        );
        assert_eq!(doc.lists.len(), 2);
    }

    #[test]
    fn sixty_four_max_length_urls_fit_in_one_adlists_paste() {
        let mut text = String::new();
        let mut index = 0;
        while index < BLOCK_LIST_MAX {
            let url = alloc::format!(
                "https://example.com/{}{}.txt",
                index,
                "a".repeat(BLOCK_URL_LEN)
            );
            let url = url[..BLOCK_URL_LEN].to_string();
            assert!(check_block_url(&url), "{url}");
            text.push_str(&url);
            text.push('\n');
            index += 1;
        }
        assert!(text.len() <= ADLISTS_TEXT_MAX, "len {}", text.len());
        let imported = import_adlists(&BlockDoc::empty(), &text).unwrap();
        assert_eq!(imported.added, BLOCK_LIST_MAX);
        assert_eq!(imported.doc.lists.len(), BLOCK_LIST_MAX);
        assert!(imported
            .doc
            .lists
            .iter()
            .all(|list| list.enabled && list.note.is_empty()));
        let room = filled(BLOCK_LIST_MAX - 2);
        let mut again = String::from("# again\n");
        again.push_str(&alloc::format!("{}\n", room.lists[0].url));
        again.push_str("https://example.com/extra-a.txt\n");
        again.push_str("https://example.com/extra-b.txt\n");
        again.push_str("https://example.com/extra-a.txt\n");
        let imported = import_adlists(&room, &again).unwrap();
        assert_eq!(imported.added, 2);
        assert_eq!(imported.already, 1);
        assert_eq!(imported.repeated, 1);
        assert_eq!(imported.doc.lists.len(), BLOCK_LIST_MAX);
        assert_eq!(imported.doc.lists[1].note, "kept");
        let err = import_adlists(
            &imported.doc,
            "https://example.com/extra-c.txt\nhttps://example.com/extra-d.txt\n",
        )
        .unwrap_err();
        assert_eq!(
            err.text(),
            "lists: out of bounds (max 64); 2 new lists would not fit"
        );
        let raw = "a".repeat(ADLISTS_TEXT_MAX + 1);
        let body = alloc::format!("csrf=abcdef&adlists={raw}");
        let err = posted_adlists(&body).unwrap_err();
        assert!(err.text().contains("16384"));
        let ok = posted_adlists("adlists=https%3A%2F%2Fexample.com%2Fa.txt%0A").unwrap();
        assert_eq!(ok, "https://example.com/a.txt\n");
        assert!(posted_adlists("csrf=abcdef").is_err());
    }

    #[test]
    fn constant_time_eq_matches_equal_secrets() {
        assert!(constant_time_eq(b"admin", b"admin"));
        assert!(constant_time_eq(b"a", b"a"));
        let full = [0x5au8; AUTH_SECRET_MAX];
        assert!(constant_time_eq(&full, &full));
        let mut other = full;
        other[AUTH_SECRET_MAX - 1] ^= 1;
        assert!(!constant_time_eq(&full, &other));
    }

    #[test]
    fn constant_time_eq_rejects_different_secrets() {
        assert!(!constant_time_eq(b"admin", b"admiN"));
        assert!(!constant_time_eq(b"admin", b"Xdmin"));
        assert!(!constant_time_eq(b"admin", b"admiX"));
        assert!(!constant_time_eq(b"password", b"passwort"));
    }

    #[test]
    fn constant_time_eq_rejects_different_lengths() {
        assert!(!constant_time_eq(b"admin", b"adminx"));
        assert!(!constant_time_eq(b"admin", b"admi"));
        assert!(!constant_time_eq(b"admin", b""));
        assert!(!constant_time_eq(b"", b"admin"));
        let mut long = Vec::new();
        long.extend_from_slice(b"admin");
        long.resize(AUTH_SECRET_MAX + 8, b'a');
        assert!(!constant_time_eq(b"admin", &long));
        assert!(!constant_time_eq(&long, b"admin"));
        assert!(!constant_time_eq(&long, &long));
    }

    #[test]
    fn constant_time_eq_handles_empty() {
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"", b"\0"));
        assert!(!constant_time_eq(b"\0", b""));
    }

    fn config_with_records(records: &str) -> String {
        sample_config("").replace("\"records\":[]", &alloc::format!("\"records\":{records}"))
    }

    #[test]
    fn local_a_records_require_a_strict_ipv4_value() {
        let valid = config_with_records(
            r#"[{"name":"a.local","type":"A","value":"192.0.2.10","ttl":300},{"name":"www.local","type":"CNAME","value":"a.local","ttl":300}]"#,
        );
        accept_main(&valid).unwrap();
        check_records(&parse(&valid).unwrap()).unwrap();

        for bad in ["1.2.3", "1.2.3.4.5", "999.1.1.1", "not-an-ip", ""] {
            let text = config_with_records(&alloc::format!(
                r#"[{{"name":"a.local","type":"A","value":"{bad}","ttl":300}}]"#
            ));
            let err = accept_main(&text).unwrap_err();
            assert!(
                err.message.contains("ipv4")
                    || err.message.contains("out of bounds")
                    || err.message.contains("expected"),
                "value {bad:?}: {}",
                err.message
            );
            if !bad.is_empty() {
                let parsed = parse(&text).unwrap();
                assert!(check_records(&parsed).is_err(), "value {bad:?}");
            }
        }
    }

    fn config_with_netmask(mask: &str) -> String {
        sample_config("").replace(
            "\"netmask\":\"255.255.255.0\"",
            &alloc::format!("\"netmask\":\"{mask}\""),
        )
    }

    #[test]
    fn contiguous_netmasks_are_accepted() {
        for mask in [
            "255.255.255.0",
            "255.255.0.0",
            "255.0.0.0",
            "255.255.255.128",
            "255.255.255.252",
            "255.255.255.255",
        ] {
            let parsed = ipv4(mask).expect(mask);
            assert!(contiguous_netmask(parsed), "{mask}");
            accept_main(&config_with_netmask(mask)).unwrap();
            check_network(&parse(&config_with_netmask(mask)).unwrap()).unwrap();
        }
        assert!(contiguous_netmask([0, 0, 0, 0]));
    }

    #[test]
    fn holey_netmasks_are_rejected() {
        for mask in ["255.0.255.0", "0.255.255.0", "255.255.0.255"] {
            let parsed = ipv4(mask).expect(mask);
            assert!(!contiguous_netmask(parsed), "{mask}");
            let err = accept_main(&config_with_netmask(mask)).unwrap_err();
            assert!(
                err.message.contains("contiguous") || err.path.contains("netmask"),
                "mask {mask}: {} {}",
                err.path,
                err.message
            );
            assert!(check_network(&parse(&config_with_netmask(mask)).unwrap()).is_err());
        }
        assert!(!contiguous_netmask([255, 0, 255, 0]));
        assert!(!contiguous_netmask([0, 255, 255, 0]));
        assert!(!contiguous_netmask([255, 255, 0, 255]));
    }

    fn mask_for_prefix(prefix: u8) -> [u8; 4] {
        if prefix == 0 {
            [0, 0, 0, 0]
        } else {
            (u32::MAX << (32 - prefix)).to_be_bytes()
        }
    }

    #[test]
    fn contiguous_netmasks_become_their_prefix_length() {
        assert_eq!(prefix_len([255, 255, 255, 0]), 24);
        assert_eq!(prefix_len([255, 255, 0, 0]), 16);
        assert_eq!(prefix_len([255, 0, 0, 0]), 8);
        assert_eq!(prefix_len([255, 255, 255, 128]), 25);
        assert_eq!(prefix_len([255, 255, 255, 252]), 30);
        assert_eq!(prefix_len([255, 255, 255, 255]), 32);
        assert_eq!(prefix_len([0, 0, 0, 0]), 0);
        for prefix in 0..=32 {
            let mask = mask_for_prefix(prefix);
            assert!(contiguous_netmask(mask), "prefix {prefix}");
            assert_eq!(prefix_len(mask), prefix, "mask {mask:?}");
        }
    }

    #[test]
    fn holey_netmasks_do_not_use_leading_ones() {
        assert_eq!(prefix_len([255, 0, 255, 0]), 24);
        assert_eq!(prefix_len([0, 255, 255, 0]), 24);
        assert_eq!(prefix_len([255, 255, 0, 255]), 24);
        assert_ne!(prefix_len([255, 0, 255, 0]), 8);
        assert_eq!(prefix_len([255, 255, 255, 1]), 24);
        assert_eq!(prefix_len([255, 0, 0, 255]), 24);
    }

    fn without_static_addrs(text: &str) -> String {
        text.replace(
            r#""ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","#,
            "",
        )
    }

    fn with_empty_static_addrs(text: &str) -> String {
        text.replace(r#""ip":"10.0.2.15""#, r#""ip":"""#)
            .replace(r#""netmask":"255.255.255.0""#, r#""netmask":"""#)
            .replace(r#""gateway":"10.0.2.2""#, r#""gateway":"""#)
    }

    fn static_sample() -> String {
        sample_config("").replace(r#""mode":"dhcp""#, r#""mode":"static""#)
    }

    #[test]
    fn dhcp_accepts_omitted_or_empty_static_addresses() {
        let omitted = without_static_addrs(&sample_config(""));
        accept_main(&omitted).unwrap();
        check_network(&parse(&omitted).unwrap()).unwrap();

        let empty = with_empty_static_addrs(&sample_config(""));
        accept_main(&empty).unwrap();
        check_network(&parse(&empty).unwrap()).unwrap();

        let kept = accept_main(&sample_config("")).unwrap();
        assert!(kept.contains("10.0.2.15"));
        assert!(kept.contains("255.255.255.0"));
        assert!(kept.contains("10.0.2.2"));
    }

    #[test]
    fn static_rejects_empty_or_invalid_addresses() {
        let omitted = without_static_addrs(&static_sample());
        let err = accept_main(&omitted).unwrap_err();
        assert!(
            err.path.contains("network.") || err.message.contains("missing"),
            "{} {}",
            err.path,
            err.message
        );

        let empty = with_empty_static_addrs(&static_sample());
        assert!(accept_main(&empty).is_err());

        let bad_ip = static_sample().replace("10.0.2.15", "999.0.2.15");
        let err = accept_main(&bad_ip).unwrap_err();
        assert!(
            err.path.contains("ip") || err.message.contains("ipv4"),
            "{} {}",
            err.path,
            err.message
        );

        let bad_gw = static_sample().replace("10.0.2.2", "gateway");
        assert!(accept_main(&bad_gw).is_err());
        accept_main(&static_sample()).unwrap();
    }

    #[test]
    fn config_page_disables_static_fields_in_dhcp() {
        let page = include_str!("../../el0/http/src/server.rs");
        assert!(page.contains("input:disabled"));
        assert!(page.contains("syncStaticNet"));
        assert!(page.contains("el.disabled = dhcp"));
        assert!(page.contains("el.required = !dhcp"));
        assert!(page.contains(r#"val("mode") === "static""#));
        assert!(page.contains("netField"));
        assert!(page.contains(r#"addEventListener("change", syncStaticNet)"#));
        assert!(page.contains("syncFromJson"));
        assert!(!page.contains(
            r#"if (val("mode") !== "dhcp" && val("mode") !== "static") err = err || "mode";
  if (err) return err;
  base.network.mode = val("mode");
  base.network.ip = val("ip").trim();"#
        ));
    }
}
