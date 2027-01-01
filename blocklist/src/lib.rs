//! Block-list names, list parsing, and the sorted compact domain table.
//!
//! Lookups read the published half in [`compact`] and fail open while a
//! rebuild is in progress or the generation changes mid-probe.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub mod compact;
pub mod download;
pub mod fetch;
pub mod fetch_log;
pub mod gate;
pub mod http;
pub mod pool;
pub mod random;
pub mod redirect;
pub mod sd_files;
pub mod status;
pub mod table;

/// Lists named in `BLOCK.JSN`. The same number as `config::BLOCK_LIST_MAX`:
/// a few dozen subscriptions.
pub const LIST_CAP: usize = 64;
/// Status rows and the kernel row table. Same as [`LIST_CAP`]: `/status`
/// reports every enabled list the blocker can load.
pub const URL_MAX: usize = LIST_CAP;
/// Bytes of the blocker's config handoff. One syscall buffer is 2 KiB.
/// A full list set is larger than that, so the read is offset and length.
pub const HANDOFF_MAX: usize = 24 * 1024;
/// One downloaded list. A larger body is refused and the old file is kept.
/// The live table, not this cap, bounds the sum of every list.
pub const LIST_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Names taken from one list. More than this is refused. Names that do not
/// fit in the published half are dropped by the table, not by this cap.
pub const LIST_MAX_ENTRIES: usize = 1_000_000;
pub const INDEX_NAME: &str = "BLOCK.IDX";
pub const TEMP_NAME: &str = "BLOCK.TMP";
pub const CA_NAME: &str = "TESTCA.DER";

pub fn fnv1a32(data: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for byte in data {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn name_hash(name: &str) -> u64 {
    let hash = fnv1a64(name.as_bytes());
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// `XXXXXXXX.LST`, eight uppercase hex digits from FNV-1a of the URL.
pub fn list_file(url: &str) -> [u8; 12] {
    let hash = fnv1a32(url.as_bytes());
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = [0u8; 12];
    let mut i = 0;
    while i < 8 {
        let shift = (7 - i) * 4;
        out[i] = HEX[((hash >> shift) & 0xf) as usize];
        i += 1;
    }
    out[8] = b'.';
    out[9] = b'L';
    out[10] = b'S';
    out[11] = b'T';
    out
}

/// `XXXXXXXX.NFO`, the completeness sidecar for [`list_file`].
pub fn meta_file(url: &str) -> [u8; 12] {
    let mut out = list_file(url);
    out[9] = b'N';
    out[10] = b'F';
    out[11] = b'O';
    out
}

/// Written only after a download is verified. Version 1 is this format.
/// A missing sidecar, a different version, or a length that does not match
/// the list file means the cache is stale and must not be published.
pub const CACHE_META_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheMeta {
    pub version: u32,
    pub bytes: u32,
    pub entries: u32,
}

/// `v<version> <bytes> <entries>\n`.
pub fn encode_cache_meta(meta: &CacheMeta, out: &mut [u8]) -> Option<usize> {
    let mut n = 0usize;
    if !push_bytes(out, &mut n, b"v") {
        return None;
    }
    if !push_u32(out, &mut n, meta.version) {
        return None;
    }
    if !push_bytes(out, &mut n, b" ") {
        return None;
    }
    if !push_u32(out, &mut n, meta.bytes) {
        return None;
    }
    if !push_bytes(out, &mut n, b" ") {
        return None;
    }
    if !push_u32(out, &mut n, meta.entries) {
        return None;
    }
    if !push_bytes(out, &mut n, b"\n") {
        return None;
    }
    Some(n)
}

fn push_bytes(out: &mut [u8], n: &mut usize, bytes: &[u8]) -> bool {
    if n.saturating_add(bytes.len()) > out.len() {
        return false;
    }
    *n = minfmt::push_bytes(out, *n, bytes);
    true
}

fn push_u32(out: &mut [u8], n: &mut usize, value: u32) -> bool {
    let mut buf = [0u8; 10];
    let end = minfmt::push_dec(&mut buf, 0, value as u64);
    push_bytes(out, n, &buf[..end])
}

pub fn decode_cache_meta(text: &[u8]) -> Option<CacheMeta> {
    let text = core::str::from_utf8(text).ok()?.trim();
    let mut parts = text.split_whitespace();
    let version = parts.next()?;
    let version = version.strip_prefix('v')?.parse().ok()?;
    let bytes = parts.next()?.parse().ok()?;
    let entries = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(CacheMeta {
        version,
        bytes,
        entries,
    })
}

/// A truncated download and a list written by an older build have no
/// matching marker. Callers re-download those instead of publishing them.
/// The table must be rebuilt until `applied` is the config epoch and the
/// enabled flag and URL list match what was published. A failed publish
/// leaves `applied` unset so the next pass tries again.
pub fn needs_table_reload(
    applied: Option<u64>,
    epoch: u64,
    enabled_changed: bool,
    urls_changed: bool,
) -> bool {
    applied != Some(epoch) || enabled_changed || urls_changed
}

/// An empty URL list drops the published names, the same as turning the
/// feature off. A shorter list does not: the published half stays until the
/// replacement table commits.
pub fn must_unload(enabled: bool, url_count: usize) -> bool {
    !enabled || url_count == 0
}

/// `url` left the configured set. Disabling the feature retires every URL
/// that was loaded. An allow-list edit does not, because those URLs stay.
pub fn retire_url(enabled: bool, new_urls: &[&str], url: &str) -> bool {
    if !enabled {
        return true;
    }
    !new_urls.contains(&url)
}

pub fn cache_is_complete(meta: Option<CacheMeta>, file_len: u32) -> bool {
    let Some(meta) = meta else {
        return false;
    };
    meta.version == CACHE_META_VERSION && file_len > 0 && meta.bytes == file_len && meta.entries > 0
}

/// Lowercase, strip one trailing dot, and keep a DNS label sequence.
pub fn normalize_into(name: &str, out: &mut [u8]) -> Option<usize> {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() || name.len() > out.len() || name.len() > 253 {
        return None;
    }
    if name
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let mut labels = 0;
    for label in name.split('.') {
        labels += 1;
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return None;
        }
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return None;
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return None;
        }
    }
    if labels == 0 {
        return None;
    }
    for (slot, byte) in out.iter_mut().zip(name.bytes()) {
        *slot = byte.to_ascii_lowercase();
    }
    Some(name.len())
}

fn is_sink(token: &str) -> bool {
    matches!(
        token,
        "0.0.0.0" | "127.0.0.1" | "255.255.255.255" | "::" | "::0" | "::1" | "0"
    )
}

/// Host from an Adblock Plus rule `||example.com^` or `||example.com^$opts`.
/// An exception (`@@||...`), a path, or a wildcard is not a domain hash.
fn adblock_host(line: &str) -> Option<&str> {
    if line.starts_with("@@") {
        return None;
    }
    let rest = line.strip_prefix("||")?;
    let host = rest.split_once('^')?.0;
    if host.is_empty()
        || host
            .bytes()
            .any(|byte| matches!(byte, b'/' | b'*' | b'?' | b':' | b'|' | b' ' | b'\t'))
    {
        return None;
    }
    Some(host)
}

/// `None` when `bytes` and `entries` fit in one list. `"size"` and `"full"`
/// are the downloader's errors. Exactly the cap is accepted.
pub fn list_refusal(bytes: usize, entries: u32) -> Option<&'static str> {
    if bytes > LIST_MAX_BYTES {
        Some("size")
    } else if entries > LIST_MAX_ENTRIES as u32 {
        Some("full")
    } else {
        None
    }
}

/// Hosts-file lines, plain domains, and Adblock Plus `||domain^` rules.
/// `#` comments are ignored. An `@@` exception is not a block.
pub fn parse_line(line: &str, mut emit: impl FnMut(&str)) {
    let line = line.split('#').next().unwrap_or("").trim();
    if line.is_empty() {
        return;
    }
    let mut buf = [0u8; 253];
    if let Some(host) = adblock_host(line) {
        if let Some(len) = normalize_into(host, &mut buf) {
            if let Ok(text) = core::str::from_utf8(&buf[..len]) {
                emit(text);
            }
        }
        return;
    }
    let mut parts = line.split_whitespace();
    let Some(first) = parts.next() else {
        return;
    };
    if is_sink(first) {
        for name in parts {
            if let Some(len) = normalize_into(name, &mut buf) {
                if let Ok(text) = core::str::from_utf8(&buf[..len]) {
                    emit(text);
                }
            }
        }
        return;
    }
    if parts.next().is_some() {
        return;
    }
    if let Some(len) = normalize_into(first, &mut buf) {
        if let Ok(text) = core::str::from_utf8(&buf[..len]) {
            emit(text);
        }
    }
}

pub fn feed(text: &str, mut emit: impl FnMut(&str)) -> usize {
    let mut count = 0;
    for line in text.split('\n') {
        parse_line(line, |name| {
            emit(name);
            count += 1;
        });
    }
    count
}

/// Bytes kept when a line is split across reads. A hosts name is at most
/// 253 bytes, and `0.0.0.0 ` in front of it still fits. A longer line is
/// skipped through its newline so the next line is not lost with it.
pub const LINE_HOLD: usize = 512;

pub struct LineSplit {
    hold: [u8; LINE_HOLD],
    n: usize,
    skip: bool,
}

impl Default for LineSplit {
    fn default() -> Self {
        Self::new()
    }
}

impl LineSplit {
    pub const fn new() -> Self {
        Self {
            hold: [0; LINE_HOLD],
            n: 0,
            skip: false,
        }
    }

    /// Emit every complete line in `chunk`. A trailing fragment stays
    /// buffered until [`Self::finish`] or the next chunk.
    pub fn push(&mut self, chunk: &[u8], mut emit: impl FnMut(&[u8])) {
        let mut i = 0;
        while i < chunk.len() {
            if self.skip {
                match chunk[i..].iter().position(|byte| *byte == b'\n') {
                    Some(rel) => {
                        self.skip = false;
                        i += rel + 1;
                    }
                    None => return,
                }
                continue;
            }
            match chunk[i..].iter().position(|byte| *byte == b'\n') {
                Some(rel) => {
                    let end = i + rel;
                    self.emit_line(&chunk[i..end], &mut emit);
                    i = end + 1;
                }
                None => {
                    self.keep(&chunk[i..]);
                    return;
                }
            }
        }
    }

    pub fn finish(&mut self, mut emit: impl FnMut(&[u8])) {
        if !self.skip && self.n > 0 {
            let n = self.n;
            self.n = 0;
            emit(&self.hold[..n]);
        }
        self.n = 0;
        self.skip = false;
    }

    fn emit_line(&mut self, tail: &[u8], emit: &mut impl FnMut(&[u8])) {
        if self.n == 0 {
            if tail.len() <= self.hold.len() {
                emit(tail);
            }
            return;
        }
        if self.n + tail.len() <= self.hold.len() {
            let n = self.n;
            self.hold[n..n + tail.len()].copy_from_slice(tail);
            self.n = 0;
            emit(&self.hold[..n + tail.len()]);
        } else {
            self.n = 0;
        }
    }

    fn keep(&mut self, tail: &[u8]) {
        if self.n + tail.len() <= self.hold.len() {
            self.hold[self.n..self.n + tail.len()].copy_from_slice(tail);
            self.n += tail.len();
        } else {
            self.n = 0;
            self.skip = true;
        }
    }
}

/// How a download read ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadEnd {
    /// TCP EOF or a TLS close_notify.
    Clean,
    /// Timeout or a broken stream. The bytes so far are not a whole body.
    Fail,
}

/// `true` when `got` is a complete HTTP body.
///
/// A short read against Content-Length is incomplete even on a clean close.
/// A failure is incomplete even when the server never sent a length. Callers
/// that already have every Content-Length byte can stop before this.
pub fn body_complete(content_length: Option<usize>, got: usize, end: ReadEnd) -> bool {
    match end {
        ReadEnd::Fail => false,
        ReadEnd::Clean => match content_length {
            Some(n) => got >= n,
            None => true,
        },
    }
}

/// `Content-Length` from a header block, if the field is present and numeric.
pub fn content_length(headers: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < headers.len() {
        let end = headers[i..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|rel| i + rel)
            .unwrap_or(headers.len());
        let mut line = &headers[i..end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        let key = b"content-length:";
        if line.len() >= key.len() && line[..key.len()].eq_ignore_ascii_case(key) {
            let text = core::str::from_utf8(line[key.len()..].trim_ascii()).ok()?;
            return text.parse().ok();
        }
        if end == headers.len() {
            break;
        }
        i = end + 1;
    }
    None
}

/// `true` only for a stable published hit. Down, loading, and a generation
/// that moves during the probe all return false so DNS answers normally.
pub fn fail_open(gen_before: u64, gen_after: u64, hit: bool) -> bool {
    gen_before != 0 && gen_before.is_multiple_of(2) && gen_before == gen_after && hit
}

fn read_tlv(input: &[u8]) -> Option<(u8, usize, usize)> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let (len, header) = if input[1] & 0x80 == 0 {
        (input[1] as usize, 2usize)
    } else {
        let nbytes = (input[1] & 0x7f) as usize;
        if nbytes == 0 || nbytes > 3 || input.len() < 2 + nbytes {
            return None;
        }
        let mut len = 0usize;
        let mut i = 0;
        while i < nbytes {
            len = (len << 8) | input[2 + i] as usize;
            i += 1;
        }
        (len, 2 + nbytes)
    };
    if input.len() < header + len {
        return None;
    }
    Some((tag, header, len))
}

fn tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, header, len) = read_tlv(input)?;
    Some((tag, &input[header..header + len], &input[header + len..]))
}

/// Issuer (`subject` false) or subject Name, including its tag and length.
pub fn cert_name(cert: &[u8], subject: bool) -> Option<&[u8]> {
    let (tag, value, _) = tlv(cert)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = tlv(value)?;
    if tag != 0x30 {
        return None;
    }
    let mut rest = tbs;
    let (tag, _, next) = tlv(rest)?;
    if tag == 0xA0 {
        rest = next;
    }
    let (tag, _, next) = tlv(rest)?;
    if tag != 0x02 {
        return None;
    }
    rest = next;
    let (tag, _, next) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    rest = next;
    let (tag, _, next) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let issuer = &rest[..rest.len() - next.len()];
    if !subject {
        return Some(issuer);
    }
    rest = next;
    let (tag, _, next) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    rest = next;
    let (tag, _, next) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    Some(&rest[..rest.len() - next.len()])
}

/// One list in the text the kernel hands to `block-el0`.
pub struct HandoffList {
    pub url: String,
    pub enabled: bool,
}

/// Line protocol for syscall `block` op 5. Not the JSON file.
pub struct Handoff {
    pub enabled: bool,
    pub epoch: u64,
    pub refresh: i64,
    pub lists: Vec<HandoffList>,
    pub allow: Vec<String>,
}

/// `enabled`, `epoch`, `refresh`, then `url <0|1> <url>` and `allow <name>`.
/// URLs cannot contain spaces. Disabled lists are included so the blocker
/// can skip them.
pub fn encode_handoff(
    enabled: bool,
    epoch: u64,
    refresh: u64,
    lists: &[(&str, bool)],
    allow: &[&str],
) -> String {
    let mut out = String::new();
    out.push_str(if enabled {
        "enabled 1\n"
    } else {
        "enabled 0\n"
    });
    out.push_str("epoch ");
    push_u64(&mut out, epoch);
    out.push('\n');
    out.push_str("refresh ");
    push_u64(&mut out, refresh);
    out.push('\n');
    for (url, on) in lists {
        out.push_str(if *on { "url 1 " } else { "url 0 " });
        out.push_str(url);
        out.push('\n');
    }
    for name in allow {
        out.push_str("allow ");
        out.push_str(name);
        out.push('\n');
    }
    out
}

/// Parse [`encode_handoff`]. A short buffer that ends mid-line drops that
/// line. Callers that pass an offset reassemble the whole text first.
pub fn decode_handoff(text: &str) -> Handoff {
    let mut out = Handoff {
        enabled: false,
        epoch: 0,
        refresh: 86_400,
        lists: Vec::new(),
        allow: Vec::new(),
    };
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("enabled ") {
            out.enabled = rest.trim() == "1";
        } else if let Some(rest) = line.strip_prefix("epoch ") {
            out.epoch = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("refresh ") {
            out.refresh = rest.trim().parse().unwrap_or(86_400);
        } else if let Some(rest) = line.strip_prefix("url ") {
            let Some((flag, url)) = rest.trim().split_once(' ') else {
                continue;
            };
            if url.is_empty() {
                continue;
            }
            let enabled = match flag {
                "1" => true,
                "0" => false,
                _ => continue,
            };
            out.lists.push(HandoffList {
                url: String::from(url),
                enabled,
            });
        } else if let Some(rest) = line.strip_prefix("allow ") {
            let name = rest.trim();
            if !name.is_empty() {
                out.allow.push(String::from(name));
            }
        }
    }
    out
}

fn push_u64(out: &mut String, value: u64) {
    let mut buf = [0u8; 20];
    let n = minfmt::push_dec(&mut buf, 0, value);
    out.push_str(core::str::from_utf8(&buf[..n]).unwrap_or("0"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hosts_and_plain_domains() {
        let text = "\
# comment
0.0.0.0 Ads.Example.com extra.test
127.0.0.1 localhost
::1 bad.example.
plain.example.com
not a domain line
1.2.3.4
";
        let mut names = std::vec::Vec::new();
        let n = feed(text, |name| names.push(name.to_string()));
        assert_eq!(n, 5);
        assert_eq!(
            names,
            [
                "ads.example.com",
                "extra.test",
                "localhost",
                "bad.example",
                "plain.example.com"
            ]
        );
    }

    #[test]
    fn hosts_split_across_chunk_boundaries_match_one_feed() {
        let mut body = String::new();
        let mut i = 0;
        while i < 20_000 {
            if i % 17 == 0 {
                body.push_str("# a comment that is not a name\r\n");
            } else if i % 19 == 0 {
                body.push('\n');
            } else if i % 23 == 0 {
                body.push_str("0.0.0.0 one.example two.example\n");
            } else if i % 29 == 0 {
                body.push_str("plain.example\n");
            } else {
                body.push_str(&format!("127.0.0.1 host{i}.example\n"));
            }
            i += 1;
        }
        body.push_str(&"x".repeat(600));
        body.push_str("\n0.0.0.0 after-long.example\n");
        body.push_str("0.0.0.0 tail.example");
        let reference = feed(&body, |_| {});
        assert!(reference > 18_000, "reference {reference}");
        let sizes = [
            1usize, 2, 3, 7, 17, 63, 64, 127, 128, 255, 256, 299, 300, 301, 511, 512, 513, 1024,
            1400, 16384,
        ];
        let bytes = body.as_bytes();
        for size in sizes {
            let mut split = LineSplit::new();
            let mut got = 0usize;
            let mut off = 0;
            while off < bytes.len() {
                let end = (off + size).min(bytes.len());
                split.push(&bytes[off..end], |line| {
                    let Ok(text) = core::str::from_utf8(line) else {
                        return;
                    };
                    parse_line(text, |_| got += 1);
                });
                off = end;
            }
            split.finish(|line| {
                let Ok(text) = core::str::from_utf8(line) else {
                    return;
                };
                parse_line(text, |_| got += 1);
            });
            assert_eq!(got, reference, "chunk {size}");
        }
    }

    #[test]
    fn lines_longer_than_hold_are_skipped_across_chunk_sizes() {
        let mut long = String::from("0.0.0.0");
        let mut i = 0;
        while long.len() <= LINE_HOLD {
            long.push_str(&format!(" alias{i}.example"));
            i += 1;
        }
        assert!(long.len() > LINE_HOLD, "long {}", long.len());
        let body = format!("{long}\nkept.example\n");
        let bytes = body.as_bytes();
        let sizes = [1usize, 64, 256, 400, 512, 600, 1024, bytes.len()];
        for size in sizes {
            let mut split = LineSplit::new();
            let mut names = std::vec::Vec::new();
            let mut off = 0;
            while off < bytes.len() {
                let end = (off + size).min(bytes.len());
                split.push(&bytes[off..end], |line| {
                    let Ok(text) = core::str::from_utf8(line) else {
                        return;
                    };
                    parse_line(text, |name| names.push(name.to_string()));
                });
                off = end;
            }
            split.finish(|line| {
                let Ok(text) = core::str::from_utf8(line) else {
                    return;
                };
                parse_line(text, |name| names.push(name.to_string()));
            });
            assert_eq!(names, ["kept.example"], "chunk {size}");
        }
    }

    #[test]
    fn a_truncated_cache_is_not_complete() {
        let url = "https://example.com/hosts";
        let list = list_file(url);
        let meta = meta_file(url);
        assert_eq!(&list[8..], b".LST");
        assert_eq!(&meta[8..], b".NFO");
        assert_eq!(&list[..8], &meta[..8]);
        let mut buf = [0u8; 64];
        let full = CacheMeta {
            version: CACHE_META_VERSION,
            bytes: 2_505_650,
            entries: 81_677,
        };
        let n = encode_cache_meta(&full, &mut buf).unwrap();
        assert_eq!(decode_cache_meta(&buf[..n]), Some(full));
        assert!(cache_is_complete(Some(full), 2_505_650));
        assert!(
            !cache_is_complete(Some(full), 1_800_000),
            "shorter than the marker"
        );
        assert!(!cache_is_complete(None, 2_505_650), "no marker");
        assert!(
            !cache_is_complete(
                Some(CacheMeta {
                    version: 0,
                    bytes: 100,
                    entries: 10,
                }),
                100
            ),
            "older or invalidated marker"
        );
        assert!(
            !cache_is_complete(
                Some(CacheMeta {
                    version: CACHE_META_VERSION,
                    bytes: 100,
                    entries: 0,
                }),
                100
            ),
            "empty is not a finished list"
        );
        assert_eq!(decode_cache_meta(b"not a marker\n"), None);
    }

    #[test]
    fn a_failed_publish_is_tried_again() {
        assert!(needs_table_reload(None, 0, false, false));
        assert!(needs_table_reload(Some(1), 2, false, false));
        assert!(needs_table_reload(Some(2), 2, true, false));
        assert!(needs_table_reload(Some(2), 2, false, true));
        assert!(!needs_table_reload(Some(2), 2, false, false));
    }

    #[test]
    fn an_empty_url_list_unloads_like_turning_the_feature_off() {
        let kept = ["https://example.com/a"];
        let both = ["https://example.com/a", "https://example.com/b"];
        assert!(must_unload(true, 0));
        assert!(must_unload(false, 0));
        assert!(must_unload(false, 2));
        assert!(!must_unload(true, 1));
        assert!(!must_unload(true, 2));
        assert!(retire_url(true, &[], "https://example.com/a"));
        assert!(retire_url(false, &kept, "https://example.com/a"));
        assert!(retire_url(true, &kept, "https://example.com/b"));
        assert!(!retire_url(true, &kept, "https://example.com/a"));
        assert!(!retire_url(true, &both, "https://example.com/b"));
    }

    #[test]
    fn a_short_body_is_not_a_complete_download() {
        assert_eq!(
            content_length(b"HTTP/1.1 200 OK\r\nContent-Length: 2505650\r\n\r\n"),
            Some(2_505_650)
        );
        assert_eq!(
            content_length(b"HTTP/1.0 200 OK\r\ncontent-length: 12\r\n"),
            Some(12)
        );
        assert_eq!(content_length(b"HTTP/1.0 200 OK\r\n\r\n"), None);
        assert!(!body_complete(Some(100), 80, ReadEnd::Clean));
        assert!(body_complete(Some(100), 100, ReadEnd::Clean));
        assert!(!body_complete(Some(100), 50, ReadEnd::Fail));
        assert!(body_complete(None, 10, ReadEnd::Clean));
        assert!(!body_complete(None, 10, ReadEnd::Fail));
    }

    #[test]
    fn url_file_names_are_8_3_and_stable() {
        let a = list_file("https://example.com/hosts");
        let b = list_file("https://example.com/hosts");
        let c = list_file("http://example.com/hosts");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(&a[8..], b".LST");
        assert!(a[..8].iter().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(a.len(), 12);
        const { assert!(URL_MAX == LIST_CAP) };
        const { assert!(LIST_MAX_BYTES == 16 * 1024 * 1024) };
        const { assert!(LIST_MAX_ENTRIES == 1_000_000) };
    }

    #[test]
    fn parses_adblock_domain_rules() {
        let text = "\
[Adblock Plus 2.0]
! Title: example
||Ads.Example^
||sub.example.com^$third-party
@@||allowed.example^
||not a domain^
||*.wild.example^
||path.example/ads^
plain.example
0.0.0.0 hosts.example
";
        let mut names = std::vec::Vec::new();
        let n = feed(text, |name| names.push(name.to_string()));
        assert_eq!(n, 4);
        assert_eq!(
            names,
            [
                "ads.example",
                "sub.example.com",
                "plain.example",
                "hosts.example"
            ]
        );
    }

    fn write_rule(n: u32, out: &mut [u8; 19]) {
        out[..3].copy_from_slice(b"||h");
        let mut value = n;
        let mut i = 6;
        while i > 0 {
            i -= 1;
            out[3 + i] = b'0' + (value % 10) as u8;
            value /= 10;
        }
        out[9..].copy_from_slice(b".example^\n");
    }

    fn count_names(line: &[u8]) -> u32 {
        let Ok(text) = core::str::from_utf8(line) else {
            return 0;
        };
        let mut n = 0u32;
        parse_line(text, |_| n = n.saturating_add(1));
        n
    }

    #[test]
    fn a_list_past_the_old_caps_is_accepted_and_past_the_new_caps_is_refused() {
        // `||hNNNNNN.example^\n` is 19 bytes. 400_001 of them is past the old
        // 4 MiB and 400_000 caps, and still inside 16 MiB and 1_000_000.
        const LINES: u32 = 400_001;
        let mut split = LineSplit::new();
        let mut hold = [0u8; 1024];
        let mut filled = 0usize;
        let mut bytes = 0usize;
        let mut parsed = 0u32;
        let mut n = 0u32;
        while n < LINES {
            let mut rule = [0u8; 19];
            write_rule(n, &mut rule);
            if filled + rule.len() > hold.len() {
                split.push(&hold[..filled], |line| {
                    parsed = parsed.saturating_add(count_names(line));
                });
                filled = 0;
            }
            hold[filled..filled + rule.len()].copy_from_slice(&rule);
            filled += rule.len();
            bytes += rule.len();
            n += 1;
        }
        if filled > 0 {
            split.push(&hold[..filled], |line| {
                parsed = parsed.saturating_add(count_names(line));
            });
        }
        split.finish(|line| {
            parsed = parsed.saturating_add(count_names(line));
        });
        assert!(bytes > 4 * 1024 * 1024, "bytes {bytes}");
        assert!(bytes <= LIST_MAX_BYTES, "bytes {bytes}");
        assert!(parsed > 400_000, "parsed {parsed}");
        assert!(parsed <= LIST_MAX_ENTRIES as u32, "parsed {parsed}");
        assert_eq!(parsed, LINES);
        assert_eq!(list_refusal(bytes, parsed), None);
        assert_eq!(list_refusal(LIST_MAX_BYTES, LIST_MAX_ENTRIES as u32), None);
        assert_eq!(list_refusal(LIST_MAX_BYTES + 1, 1), Some("size"));
        assert_eq!(list_refusal(1, LIST_MAX_ENTRIES as u32 + 1), Some("full"));
        assert_eq!(
            list_refusal(LIST_MAX_BYTES + 1, LIST_MAX_ENTRIES as u32 + 1),
            Some("size")
        );
    }

    #[test]
    fn isrg_root_yr_is_a_self_signed_trust_anchor() {
        let yr = include_bytes!("../../el0/block/roots/isrgyr.der");
        let subject = cert_name(yr, true).expect("subject");
        let issuer = cert_name(yr, false).expect("issuer");
        assert_eq!(subject, issuer);
        assert!(subject.windows(7).any(|window| window == b"Root YR"));
    }

    #[test]
    fn root_subject_matches_its_issuer() {
        for (der, mark) in [
            (
                include_bytes!("../../el0/block/roots/isrgx1.der").as_slice(),
                &b"ISRG Root X1"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/isrgx2.der").as_slice(),
                &b"ISRG Root X2"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/isrgyr.der").as_slice(),
                &b"Root YR"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/digicertg2.der").as_slice(),
                &b"DigiCert Global Root G2"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/globalsign.der").as_slice(),
                &b"GlobalSign Root CA"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/starfieldg2.der").as_slice(),
                &b"Starfield Services Root Certificate Authority - G2"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/usertrustrsa.der").as_slice(),
                &b"USERTrust RSA Certification Authority"[..],
            ),
            (
                include_bytes!("../../el0/block/roots/usertrustecc.der").as_slice(),
                &b"USERTrust ECC Certification Authority"[..],
            ),
        ] {
            let subject = cert_name(der, true).unwrap();
            let issuer = cert_name(der, false).unwrap();
            assert_eq!(subject, issuer);
            assert!(
                subject.windows(mark.len()).any(|window| window == mark),
                "missing {mark:?}"
            );
        }
    }

    /// The old handoff copied into a 2048-byte buffer and stopped. A list
    /// past that point never reached the blocker.
    #[test]
    fn handoff_past_two_kib_survives_a_chunked_read() {
        let mut urls = std::vec::Vec::new();
        let mut i = 0;
        while i < 48 {
            let mut url = format!("https://cdn.example/lists/{i:02}/");
            while url.len() < 120 {
                url.push('x');
            }
            urls.push(url);
            i += 1;
        }
        let mut lists = std::vec::Vec::new();
        for (index, url) in urls.iter().enumerate() {
            lists.push((url.as_str(), index != 7));
        }
        let text = encode_handoff(true, 4, 86_400, &lists, &["plain.example", "ok.example"]);
        assert!(text.len() > 2048, "len {}", text.len());
        let last = urls.last().unwrap();
        assert!(text.rfind(last.as_str()).unwrap() >= 2048);
        let cut = decode_handoff(std::str::from_utf8(&text.as_bytes()[..2048]).unwrap());
        assert!(cut.lists.len() < lists.len());
        assert!(cut.lists.iter().all(|list| list.url != *last));
        let mut joined = String::new();
        let bytes = text.as_bytes();
        let mut off = 0;
        while off < bytes.len() {
            let end = (off + 1024).min(bytes.len());
            joined.push_str(std::str::from_utf8(&bytes[off..end]).unwrap());
            off = end;
        }
        assert_eq!(joined, text);
        let full = decode_handoff(&joined);
        assert!(full.enabled);
        assert_eq!(full.epoch, 4);
        assert_eq!(full.refresh, 86_400);
        assert_eq!(full.lists.len(), 48);
        assert_eq!(full.lists.last().unwrap().url, *last);
        assert!(full.lists.last().unwrap().enabled);
        assert!(!full.lists[7].enabled);
        assert_eq!(full.lists[7].url, urls[7]);
        let active: std::vec::Vec<&str> = full
            .lists
            .iter()
            .filter(|list| list.enabled)
            .map(|list| list.url.as_str())
            .collect();
        assert_eq!(active.len(), 47);
        assert!(!active.contains(&urls[7].as_str()));
        assert_eq!(full.allow, ["plain.example", "ok.example"]);
    }
}
