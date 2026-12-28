//! SNTP packet checks, offset math, DNS A lookup bytes, and FAT dates.
//!
//! The kernel keeps time with its own timer between syncs. This crate does
//! not sleep, allocate, or touch a socket. A caller that is not synced yet
//! passes its monotonic clock in milliseconds; a caller that is synced
//! passes NTP milliseconds (Unix milliseconds plus [`NTP_UNIX_DELTA`]
//! seconds). Server timestamps are real NTP time. The offset formula is
//! the same in both cases. [`accept_sample`] is the check the kernel applies
//! before it installs a sample an EL0 task reported.

#![cfg_attr(not(test), no_std)]

pub const PACKET_LEN: usize = 48;
/// Seconds between the NTP epoch (1900-01-01) and the Unix epoch.
pub const NTP_UNIX_DELTA: i64 = 2_208_988_800;
pub const UNIX_MIN: i64 = 1_577_836_800;
pub const UNIX_MAX: i64 = 4_102_444_800;
pub const MAX_DELAY_MS: i64 = 16_000;
pub const MAX_STEP_MS: i64 = 86_400_000;
pub const RATE_SLOTS: usize = 8;
pub const RATE_GAP_MS: u64 = 2_000;

pub const MODE_CLIENT: u8 = 3;
pub const MODE_SERVER: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fix {
    pub unix_ms: i64,
    pub offset_ms: i64,
    pub delay_ms: i64,
    pub stratum: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateSlot {
    pub ip: u32,
    pub last_ms: u64,
}

impl RateSlot {
    pub const fn empty() -> Self {
        Self { ip: 0, last_ms: 0 }
    }
}

/// Client request. Returns the transmit timestamp that a reply must echo.
pub fn write_client(out: &mut [u8; PACKET_LEN], clock_ms: i64) -> [u8; 8] {
    *out = [0; PACKET_LEN];
    out[0] = (4 << 3) | MODE_CLIENT;
    write_clock_at(&mut out[40..48], clock_ms);
    let mut stamp = [0u8; 8];
    stamp.copy_from_slice(&out[40..48]);
    stamp
}

/// Server reply. `stratum` is the caller's stratum. Timestamps are NTP
/// milliseconds. `client_tx` is copied into the originate field.
pub fn write_server(
    out: &mut [u8; PACKET_LEN],
    client_tx: &[u8; 8],
    stratum: u8,
    ref_ip: [u8; 4],
    now_ntp_ms: i64,
    ref_ntp_ms: i64,
) {
    *out = [0; PACKET_LEN];
    out[0] = (4 << 3) | MODE_SERVER;
    out[1] = stratum;
    out[2] = 6;
    out[12..16].copy_from_slice(&ref_ip);
    write_clock_at(&mut out[16..24], ref_ntp_ms);
    out[24..32].copy_from_slice(client_tx);
    write_clock_at(&mut out[32..40], now_ntp_ms);
    write_clock_at(&mut out[40..48], now_ntp_ms);
}

fn write_clock_at(out: &mut [u8], clock_ms: i64) {
    let mut buf = [0u8; 8];
    write_clock_ms(&mut buf, clock_ms);
    out[..8].copy_from_slice(&buf);
}

fn write_clock_ms(out: &mut [u8; 8], clock_ms: i64) {
    if clock_ms <= 0 {
        *out = [0; 8];
        return;
    }
    let sec = (clock_ms / 1000) as u64;
    let frac_ms = (clock_ms % 1000) as u64;
    let mut frac = (frac_ms << 32) / 1000;
    // Era 1 starts at 2^32 seconds. Truncating that stamp to 32 bits
    // writes zeros, and `read_ntp_ms` treats an all-zero stamp as unset.
    if (sec as u32) == 0 && (frac as u32) == 0 {
        frac = 1;
    }
    out[0..4].copy_from_slice(&(sec as u32).to_be_bytes());
    out[4..8].copy_from_slice(&(frac as u32).to_be_bytes());
}

/// Server timestamp to NTP milliseconds, or `None` when it is zero.
/// A 32-bit seconds field that would land before [`UNIX_MIN`] is read as
/// the next NTP era.
pub fn read_ntp_ms(ts: &[u8]) -> Option<i64> {
    if ts.len() < 8 || ts[..8].iter().all(|byte| *byte == 0) {
        return None;
    }
    let sec = u32::from_be_bytes([ts[0], ts[1], ts[2], ts[3]]) as i64;
    let frac = u32::from_be_bytes([ts[4], ts[5], ts[6], ts[7]]) as u64;
    let mut ntp_sec = sec;
    if ntp_sec - NTP_UNIX_DELTA < UNIX_MIN {
        ntp_sec += 1i64 << 32;
    }
    let ms = (frac * 1000) >> 32;
    Some(ntp_sec * 1000 + ms as i64)
}

/// `((t2 - t1) + (t3 - t4)) / 2`.
pub fn offset_ms(t1: i64, t2: i64, t3: i64, t4: i64) -> i64 {
    let left = t2.wrapping_sub(t1);
    let right = t3.wrapping_sub(t4);
    left.wrapping_add(right) / 2
}

/// Delay `(t4 - t1) - (t3 - t2)`.
pub fn delay_ms(t1: i64, t2: i64, t3: i64, t4: i64) -> i64 {
    t4.wrapping_sub(t1).wrapping_sub(t3.wrapping_sub(t2))
}

pub fn evaluate(
    packet: &[u8],
    sent: &[u8; 8],
    t1_ms: i64,
    t4_ms: i64,
    synced: bool,
    current_unix_ms: i64,
) -> Result<Fix, &'static str> {
    if packet.len() < PACKET_LEN {
        return Err("short");
    }
    let li = packet[0] >> 6;
    let vn = (packet[0] >> 3) & 0x7;
    let mode = packet[0] & 0x7;
    if !(3..=4).contains(&vn) {
        return Err("version");
    }
    if mode != MODE_SERVER {
        return Err("mode");
    }
    if li == 3 {
        return Err("leap");
    }
    if packet[24..32] != *sent {
        return Err("originate");
    }
    let stratum = packet[1];
    if stratum == 0 {
        return Err(if kiss(&packet[12..16]) {
            "kiss"
        } else {
            "stratum"
        });
    }
    if stratum >= 16 {
        return Err("stratum");
    }
    let t2 = read_ntp_ms(&packet[32..40]).ok_or("time")?;
    let t3 = read_ntp_ms(&packet[40..48]).ok_or("time")?;
    let off = offset_ms(t1_ms, t2, t3, t4_ms);
    let delay = delay_ms(t1_ms, t2, t3, t4_ms);
    if !(0..=MAX_DELAY_MS).contains(&delay) {
        return Err("delay");
    }
    let unix_ms = t4_ms.wrapping_add(off).wrapping_sub(NTP_UNIX_DELTA * 1000);
    let unix_sec = unix_ms.div_euclid(1000);
    if !(UNIX_MIN..=UNIX_MAX).contains(&unix_sec) {
        return Err("time");
    }
    if synced {
        let step = unix_ms.wrapping_sub(current_unix_ms);
        if !(-MAX_STEP_MS..=MAX_STEP_MS).contains(&step) {
            return Err("offset");
        }
    }
    Ok(Fix {
        unix_ms,
        offset_ms: off,
        delay_ms: delay,
        stratum,
    })
}

fn kiss(refid: &[u8]) -> bool {
    refid.len() >= 4 && refid[..4].iter().all(|byte| byte.is_ascii_uppercase())
}

pub fn rate_allow(table: &mut [RateSlot], ip: u32, now_ms: u64) -> bool {
    if ip == 0 || table.is_empty() {
        return false;
    }
    let mut found = None;
    let mut oldest = 0usize;
    let mut i = 0;
    while i < table.len() {
        if table[i].ip == ip {
            found = Some(i);
            break;
        }
        if table[i].ip == 0 || table[i].last_ms < table[oldest].last_ms {
            oldest = i;
        }
        i += 1;
    }
    let slot = found.unwrap_or(oldest);
    if table[slot].ip == ip && now_ms.saturating_sub(table[slot].last_ms) < RATE_GAP_MS {
        return false;
    }
    table[slot].ip = ip;
    table[slot].last_ms = now_ms;
    true
}

pub fn civil_from_unix(secs: i64) -> Option<Civil> {
    if secs < 0 {
        return None;
    }
    let tod = secs.rem_euclid(86_400) as u32;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + i64::from(month <= 2)) as u16;
    if year < 1970 {
        return None;
    }
    Some(Civil {
        year,
        month,
        day,
        hour: (tod / 3600) as u8,
        minute: ((tod % 3600) / 60) as u8,
        second: (tod % 60) as u8,
    })
}

pub fn format_utc(unix_secs: i64, out: &mut [u8]) -> usize {
    let Some(civil) = civil_from_unix(unix_secs) else {
        return 0;
    };
    if out.len() < 20 {
        return 0;
    }
    write_u16(&mut out[0..4], civil.year);
    out[4] = b'-';
    write_u8(&mut out[5..7], civil.month);
    out[7] = b'-';
    write_u8(&mut out[8..10], civil.day);
    out[10] = b'T';
    write_u8(&mut out[11..13], civil.hour);
    out[13] = b':';
    write_u8(&mut out[14..16], civil.minute);
    out[16] = b':';
    write_u8(&mut out[17..19], civil.second);
    out[19] = b'Z';
    20
}

pub fn format_prefix(unix_secs: i64, uptime_secs: u64, out: &mut [u8]) -> usize {
    let n = format_utc(unix_secs, out);
    if n == 0 || n >= out.len() {
        return 0;
    }
    out[n] = b' ';
    let mut n = n + 1;
    n = push_u64(out, n, uptime_secs);
    if n + 2 > out.len() {
        return 0;
    }
    out[n] = b's';
    out[n + 1] = b' ';
    n + 2
}

pub fn write_a_query(out: &mut [u8], id: u16, name: &[u8]) -> Option<usize> {
    if name.is_empty() || name.len() > 253 || out.len() < 17 + name.len() {
        return None;
    }
    out[..12].fill(0);
    out[0..2].copy_from_slice(&id.to_be_bytes());
    out[2] = 0x01;
    out[5] = 1;
    let mut n = 12;
    for label in name.split(|byte| *byte == b'.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if n + label.len() + 1 >= out.len() {
            return None;
        }
        out[n] = label.len() as u8;
        n += 1;
        out[n..n + label.len()].copy_from_slice(label);
        n += label.len();
    }
    out[n] = 0;
    n += 1;
    if n + 4 > out.len() {
        return None;
    }
    out[n] = 0;
    out[n + 1] = 1;
    out[n + 2] = 0;
    out[n + 3] = 1;
    Some(n + 4)
}

/// True when a UDP datagram came from the resolver that was queried on port 53.
pub fn dns_from_resolver(from_ip: [u8; 4], from_port: u16, resolver: [u8; 4]) -> bool {
    from_ip == resolver && from_port == 53
}

/// True when a UDP datagram came from the NTP server that was queried.
pub fn ntp_from_server(
    from_ip: [u8; 4],
    from_port: u16,
    server_ip: [u8; 4],
    server_port: u16,
) -> bool {
    from_ip == server_ip && from_port == server_port
}

/// Datagrams one client poll may discard while looking for a match.
pub const CLIENT_DRAIN: usize = 16;

/// Take datagrams until `accept` keeps one, the socket is empty, or
/// [`CLIENT_DRAIN`] packets have been consumed.
pub fn drain_datagrams(
    mut next: impl FnMut() -> Option<([u8; 512], usize, [u8; 4], u16)>,
    mut accept: impl FnMut(&[u8], [u8; 4], u16) -> bool,
) -> bool {
    let mut seen = 0usize;
    while seen < CLIENT_DRAIN {
        let Some((buf, n, ip, port)) = next() else {
            return false;
        };
        seen += 1;
        let n = n.min(buf.len());
        if accept(&buf[..n], ip, port) {
            return true;
        }
    }
    false
}

/// A record for `qname`, following CNAME answers whose owner matches the
/// current target. Authority and additional records are ignored.
pub fn read_a(packet: &[u8], id: u16, qname: &[u8]) -> Option<[u8; 4]> {
    let (start, count) = answers_at(packet, id, qname)?;
    let mut current = [0u8; 255];
    let mut current_len = copy_qname(qname, &mut current)?;
    let mut i = start;
    let mut seen = 0;
    let mut hops = 0;
    while seen < count && seen < 32 {
        let mut owner = [0u8; 255];
        let (kind, class, rdlen, data, next, owner_len) = record_at(packet, i, &mut owner)?;
        if class == 1
            && kind == 1
            && rdlen == 4
            && names_eq(&owner[..owner_len], &current[..current_len])
        {
            return Some([
                packet[data],
                packet[data + 1],
                packet[data + 2],
                packet[data + 3],
            ]);
        }
        if class == 1 && kind == 5 && names_eq(&owner[..owner_len], &current[..current_len]) {
            if hops >= 8 {
                return None;
            }
            let (_, n) = copy_name(packet, data, &mut current)?;
            if n == 0 {
                return None;
            }
            current_len = n;
            hops += 1;
        }
        i = next;
        seen += 1;
    }
    None
}

/// First CNAME in the answer section whose owner matches `qname`.
/// The name is written without a trailing dot. `None` when this packet is
/// not a matching response or it has no CNAME for that name.
pub fn read_cname(packet: &[u8], id: u16, qname: &[u8], out: &mut [u8]) -> Option<usize> {
    let (mut i, count) = answers_at(packet, id, qname)?;
    let mut current = [0u8; 255];
    let current_len = copy_qname(qname, &mut current)?;
    let mut seen = 0;
    while seen < count && seen < 32 {
        let mut owner = [0u8; 255];
        let (kind, class, _rdlen, data, next, owner_len) = record_at(packet, i, &mut owner)?;
        if kind == 5 && class == 1 && names_eq(&owner[..owner_len], &current[..current_len]) {
            let (_, n) = copy_name(packet, data, out)?;
            if n > 0 {
                return Some(n);
            }
        }
        i = next;
        seen += 1;
    }
    None
}

/// Newline- or comma-separated IPv4 addresses. A short or broken token is
/// skipped so a truncated buffer still yields the complete lines in front
/// of the cut.
pub fn parse_resolvers(text: &[u8], out: &mut [[u8; 4]]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < text.len() && n < out.len() {
        while i < text.len() && matches!(text[i], b'\n' | b'\r' | b',' | b' ' | b'\t') {
            i += 1;
        }
        let start = i;
        while i < text.len() && !matches!(text[i], b'\n' | b'\r' | b',' | b' ' | b'\t') {
            i += 1;
        }
        if parse_ipv4(&text[start..i], &mut out[n]) {
            n += 1;
        }
    }
    n
}

fn answers_at(packet: &[u8], id: u16, qname: &[u8]) -> Option<(usize, usize)> {
    if packet.len() < 12 || u16::from_be_bytes([packet[0], packet[1]]) != id {
        return None;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if flags & 0x8000 == 0 || flags & 0x000f != 0 {
        return None;
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let answers = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    if questions == 0 {
        return None;
    }
    let mut asked = [0u8; 255];
    let (mut i, asked_len) = copy_name(packet, 12, &mut asked)?;
    if i + 4 > packet.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([packet[i], packet[i + 1]]);
    let qclass = u16::from_be_bytes([packet[i + 2], packet[i + 3]]);
    if qtype != 1 || qclass != 1 || !names_eq(&asked[..asked_len], qname) {
        return None;
    }
    i += 4;
    let mut q = 1;
    while q < questions {
        let (end, _) = copy_name(packet, i, &mut asked)?;
        i = end.checked_add(4)?;
        if i > packet.len() {
            return None;
        }
        q += 1;
    }
    Some((i, answers))
}

fn record_at(
    packet: &[u8],
    i: usize,
    owner: &mut [u8],
) -> Option<(u16, u16, usize, usize, usize, usize)> {
    let (next_name, owner_len) = copy_name(packet, i, owner)?;
    if next_name + 10 > packet.len() {
        return None;
    }
    let kind = u16::from_be_bytes([packet[next_name], packet[next_name + 1]]);
    let class = u16::from_be_bytes([packet[next_name + 2], packet[next_name + 3]]);
    let rdlen = u16::from_be_bytes([packet[next_name + 8], packet[next_name + 9]]) as usize;
    let data = next_name + 10;
    if data + rdlen > packet.len() {
        return None;
    }
    Some((kind, class, rdlen, data, data + rdlen, owner_len))
}

fn copy_qname(qname: &[u8], out: &mut [u8]) -> Option<usize> {
    let name = strip_dot(qname);
    if name.is_empty() || name.len() > out.len() {
        return None;
    }
    out[..name.len()].copy_from_slice(name);
    Some(name.len())
}

fn names_eq(left: &[u8], right: &[u8]) -> bool {
    let left = strip_dot(left);
    let right = strip_dot(right);
    if left.is_empty() || left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len() {
        if !left[i].eq_ignore_ascii_case(&right[i]) {
            return false;
        }
        i += 1;
    }
    true
}

fn strip_dot(name: &[u8]) -> &[u8] {
    if name.last() == Some(&b'.') {
        &name[..name.len() - 1]
    } else {
        name
    }
}

fn parse_ipv4(text: &[u8], out: &mut [u8; 4]) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut n = 0;
    let mut value = 0u16;
    let mut digits = 0u8;
    let mut i = 0;
    while i <= text.len() && n < 4 {
        let done = i == text.len();
        let byte = if done { b'.' } else { text[i] };
        if byte == b'.' {
            if digits == 0 || value > 255 {
                return false;
            }
            out[n] = value as u8;
            n += 1;
            value = 0;
            digits = 0;
        } else if byte.is_ascii_digit() {
            digits = digits.saturating_add(1);
            if digits > 3 {
                return false;
            }
            value = value * 10 + u16::from(byte - b'0');
        } else {
            return false;
        }
        i += 1;
    }
    n == 4 && i > text.len()
}

/// Copy one domain name, following a compression pointer. The returned
/// offset is where the record continues, which is not the pointer target.
fn copy_name(packet: &[u8], start: usize, out: &mut [u8]) -> Option<(usize, usize)> {
    let mut i = start;
    let mut end = start;
    let mut jumped = false;
    let mut n = 0usize;
    let mut hops = 0;
    loop {
        if hops > 16 || i >= packet.len() {
            return None;
        }
        let len = packet[i];
        if len == 0 {
            if !jumped {
                end = i + 1;
            }
            return Some((end, n));
        }
        if len & 0xc0 == 0xc0 {
            if i + 1 >= packet.len() {
                return None;
            }
            if !jumped {
                end = i + 2;
            }
            let ptr = ((usize::from(len) & 0x3f) << 8) | usize::from(packet[i + 1]);
            // RFC 1035: a compression pointer must point backward.
            if ptr >= i {
                return None;
            }
            i = ptr;
            jumped = true;
            hops += 1;
            continue;
        }
        if len & 0xc0 != 0 {
            return None;
        }
        let lab = usize::from(len);
        i += 1;
        if i + lab > packet.len() {
            return None;
        }
        if n > 0 {
            if n >= out.len() {
                return None;
            }
            out[n] = b'.';
            n += 1;
        }
        if n + lab > out.len() {
            return None;
        }
        out[n..n + lab].copy_from_slice(&packet[i..i + lab]);
        n += lab;
        i += lab;
        if !jumped {
            end = i;
        }
    }
}

pub fn ntp_from_bootreply(frame: &[u8], out: &mut [[u8; 4]]) -> usize {
    if out.is_empty() || frame.len() < 46 {
        return 0;
    }
    let ihl = ((frame[14] & 0x0f) as usize) * 4;
    if ihl < 20 {
        return 0;
    }
    let start = 14 + ihl + 8 + 240;
    if frame.len() < start + 4 || frame[start - 4..start] != [0x63, 0x82, 0x53, 0x63] {
        return 0;
    }
    let mut o = start;
    let mut nout = 0;
    while o < frame.len() && nout < out.len() {
        let kind = frame[o];
        if kind == 255 {
            break;
        }
        if kind == 0 {
            o += 1;
            continue;
        }
        if o + 1 >= frame.len() {
            break;
        }
        let n = frame[o + 1] as usize;
        if o + 2 + n > frame.len() {
            break;
        }
        if kind == 42 {
            let mut p = 0;
            while p + 4 <= n && nout < out.len() {
                let ip = [
                    frame[o + 2 + p],
                    frame[o + 2 + p + 1],
                    frame[o + 2 + p + 2],
                    frame[o + 2 + p + 3],
                ];
                if ip != [0, 0, 0, 0] {
                    out[nout] = ip;
                    nout += 1;
                }
                p += 4;
            }
        }
        o += 2 + n;
    }
    nout
}

fn write_u16(out: &mut [u8], value: u16) {
    out[0] = b'0' + (value / 1000) as u8;
    out[1] = b'0' + ((value / 100) % 10) as u8;
    out[2] = b'0' + ((value / 10) % 10) as u8;
    out[3] = b'0' + (value % 10) as u8;
}

fn write_u8(out: &mut [u8], value: u8) {
    out[0] = b'0' + value / 10;
    out[1] = b'0' + value % 10;
}

/// Configured names carried in one NTP view. DHCP addresses are separate.
pub const HOSTS: usize = 4;
pub const HOST_CAP: usize = 64;
pub const DHCP_SLOTS: usize = 4;
pub const RESOLVER_SLOTS: usize = 4;
/// Bytes of the server name stored on the clock.
pub const NAME_CAP: usize = 64;

pub const VIEW_TOKEN: usize = 0;
pub const VIEW_INTERVAL: usize = 8;
pub const VIEW_SERVE: usize = 16;
pub const VIEW_HOST_N: usize = 17;
pub const VIEW_DHCP_N: usize = 18;
pub const VIEW_RESOLVER_N: usize = 19;
pub const VIEW_SYNCED: usize = 20;
pub const VIEW_STRATUM: usize = 21;
pub const VIEW_UNIX: usize = 24;
pub const VIEW_TIMER: usize = 32;
pub const VIEW_HOST_BASE: usize = 40;
pub const HOST_STRIDE: usize = 72;
pub const VIEW_DHCP_IP: usize = VIEW_HOST_BASE + HOSTS * HOST_STRIDE;
pub const VIEW_RESOLVER_IP: usize = VIEW_DHCP_IP + DHCP_SLOTS * 4;
pub const VIEW_LEN: usize = VIEW_RESOLVER_IP + RESOLVER_SLOTS * 4;

pub const SAMPLE_UNIX: usize = 0;
pub const SAMPLE_OFFSET: usize = 8;
pub const SAMPLE_STRATUM: usize = 16;
pub const SAMPLE_NAME_LEN: usize = 17;
pub const SAMPLE_NAME: usize = 18;
pub const SAMPLE_LEN: usize = SAMPLE_NAME + NAME_CAP;

const _: () = assert!(VIEW_LEN == 360);
const _: () = assert!(SAMPLE_LEN == 82);
const _: () = assert!(HOST_STRIDE == HOST_CAP + 8);

#[derive(Clone, Copy)]
pub struct Host {
    pub name: [u8; HOST_CAP],
    pub name_len: u8,
    pub port: u16,
    pub ip: [u8; 4],
    pub have_ip: bool,
}

impl Host {
    pub const fn empty() -> Self {
        Self {
            name: [0; HOST_CAP],
            name_len: 0,
            port: 123,
            ip: [0; 4],
            have_ip: false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct View {
    pub token: u64,
    pub interval_secs: u64,
    pub serve: bool,
    pub host_n: u8,
    pub dhcp_n: u8,
    pub resolver_n: u8,
    pub synced: bool,
    pub stratum: u8,
    pub unix_ms: i64,
    pub timer_ms: u64,
    pub hosts: [Host; HOSTS],
    pub dhcp: [[u8; 4]; DHCP_SLOTS],
    pub resolvers: [[u8; 4]; RESOLVER_SLOTS],
}

impl View {
    pub const fn empty() -> Self {
        Self {
            token: 0,
            interval_secs: 3_600,
            serve: true,
            host_n: 0,
            dhcp_n: 0,
            resolver_n: 0,
            synced: false,
            stratum: 0,
            unix_ms: 0,
            timer_ms: 0,
            hosts: [Host::empty(); HOSTS],
            dhcp: [[0; 4]; DHCP_SLOTS],
            resolvers: [[0; 4]; RESOLVER_SLOTS],
        }
    }
}

#[derive(Clone, Copy)]
pub struct Sample {
    pub unix_ms: i64,
    pub offset_ms: i64,
    pub stratum: u8,
    pub name: [u8; NAME_CAP],
    pub name_len: u8,
}

pub fn write_view(out: &mut [u8], view: &View) -> bool {
    if out.len() < VIEW_LEN {
        return false;
    }
    out[..VIEW_LEN].fill(0);
    out[VIEW_TOKEN..VIEW_TOKEN + 8].copy_from_slice(&view.token.to_le_bytes());
    out[VIEW_INTERVAL..VIEW_INTERVAL + 8].copy_from_slice(&view.interval_secs.to_le_bytes());
    out[VIEW_SERVE] = u8::from(view.serve);
    out[VIEW_HOST_N] = view.host_n.min(HOSTS as u8);
    out[VIEW_DHCP_N] = view.dhcp_n.min(DHCP_SLOTS as u8);
    out[VIEW_RESOLVER_N] = view.resolver_n.min(RESOLVER_SLOTS as u8);
    out[VIEW_SYNCED] = u8::from(view.synced);
    out[VIEW_STRATUM] = view.stratum;
    out[VIEW_UNIX..VIEW_UNIX + 8].copy_from_slice(&view.unix_ms.to_le_bytes());
    out[VIEW_TIMER..VIEW_TIMER + 8].copy_from_slice(&view.timer_ms.to_le_bytes());
    let mut i = 0;
    while i < HOSTS {
        let base = VIEW_HOST_BASE + i * HOST_STRIDE;
        let host = &view.hosts[i];
        let n = (host.name_len as usize).min(HOST_CAP);
        out[base..base + n].copy_from_slice(&host.name[..n]);
        out[base + 64] = n as u8;
        out[base + 65] = u8::from(host.have_ip);
        out[base + 66..base + 68].copy_from_slice(&host.port.to_le_bytes());
        out[base + 68..base + 72].copy_from_slice(&host.ip);
        i += 1;
    }
    copy_rows(out, VIEW_DHCP_IP, &view.dhcp);
    copy_rows(out, VIEW_RESOLVER_IP, &view.resolvers);
    true
}

fn copy_rows(out: &mut [u8], base: usize, rows: &[[u8; 4]; 4]) {
    let mut i = 0;
    while i < 4 {
        let at = base + i * 4;
        out[at..at + 4].copy_from_slice(&rows[i]);
        i += 1;
    }
}

pub fn read_view(buf: &[u8]) -> Option<View> {
    if buf.len() < VIEW_LEN {
        return None;
    }
    let host_n = buf[VIEW_HOST_N];
    let dhcp_n = buf[VIEW_DHCP_N];
    let resolver_n = buf[VIEW_RESOLVER_N];
    if host_n as usize > HOSTS
        || dhcp_n as usize > DHCP_SLOTS
        || resolver_n as usize > RESOLVER_SLOTS
    {
        return None;
    }
    let mut view = View::empty();
    view.token = u64::from_le_bytes(buf[VIEW_TOKEN..VIEW_TOKEN + 8].try_into().ok()?);
    view.interval_secs = u64::from_le_bytes(buf[VIEW_INTERVAL..VIEW_INTERVAL + 8].try_into().ok()?);
    view.serve = buf[VIEW_SERVE] != 0;
    view.host_n = host_n;
    view.dhcp_n = dhcp_n;
    view.resolver_n = resolver_n;
    view.synced = buf[VIEW_SYNCED] != 0;
    view.stratum = buf[VIEW_STRATUM];
    view.unix_ms = i64::from_le_bytes(buf[VIEW_UNIX..VIEW_UNIX + 8].try_into().ok()?);
    view.timer_ms = u64::from_le_bytes(buf[VIEW_TIMER..VIEW_TIMER + 8].try_into().ok()?);
    let mut i = 0;
    while i < HOSTS {
        let base = VIEW_HOST_BASE + i * HOST_STRIDE;
        let n = (buf[base + 64] as usize).min(HOST_CAP);
        view.hosts[i].name[..n].copy_from_slice(&buf[base..base + n]);
        view.hosts[i].name_len = n as u8;
        view.hosts[i].have_ip = buf[base + 65] != 0;
        view.hosts[i].port = u16::from_le_bytes([buf[base + 66], buf[base + 67]]);
        view.hosts[i].ip = [
            buf[base + 68],
            buf[base + 69],
            buf[base + 70],
            buf[base + 71],
        ];
        i += 1;
    }
    let mut i = 0;
    while i < DHCP_SLOTS {
        let base = VIEW_DHCP_IP + i * 4;
        view.dhcp[i] = [buf[base], buf[base + 1], buf[base + 2], buf[base + 3]];
        i += 1;
    }
    let mut i = 0;
    while i < RESOLVER_SLOTS {
        let base = VIEW_RESOLVER_IP + i * 4;
        view.resolvers[i] = [buf[base], buf[base + 1], buf[base + 2], buf[base + 3]];
        i += 1;
    }
    Some(view)
}

pub fn write_sample(out: &mut [u8], sample: &Sample) -> bool {
    if out.len() < SAMPLE_LEN {
        return false;
    }
    out[..SAMPLE_LEN].fill(0);
    out[SAMPLE_UNIX..SAMPLE_UNIX + 8].copy_from_slice(&sample.unix_ms.to_le_bytes());
    out[SAMPLE_OFFSET..SAMPLE_OFFSET + 8].copy_from_slice(&sample.offset_ms.to_le_bytes());
    out[SAMPLE_STRATUM] = sample.stratum;
    let n = (sample.name_len as usize).min(NAME_CAP);
    out[SAMPLE_NAME_LEN] = n as u8;
    out[SAMPLE_NAME..SAMPLE_NAME + n].copy_from_slice(&sample.name[..n]);
    true
}

pub fn read_sample(buf: &[u8]) -> Option<Sample> {
    if buf.len() < SAMPLE_LEN {
        return None;
    }
    let n = buf[SAMPLE_NAME_LEN] as usize;
    if n > NAME_CAP {
        return None;
    }
    let mut sample = Sample {
        unix_ms: i64::from_le_bytes(buf[SAMPLE_UNIX..SAMPLE_UNIX + 8].try_into().ok()?),
        offset_ms: i64::from_le_bytes(buf[SAMPLE_OFFSET..SAMPLE_OFFSET + 8].try_into().ok()?),
        stratum: buf[SAMPLE_STRATUM],
        name: [0; NAME_CAP],
        name_len: n as u8,
    };
    sample.name[..n].copy_from_slice(&buf[SAMPLE_NAME..SAMPLE_NAME + n]);
    Some(sample)
}

/// True when a reported sample may update the kernel clock.
///
/// The first sample must report offset 0. A later sample must stay within
/// one day of the running clock, and its displayed offset has the same cap.
/// The name is printable ASCII, stratum is 1..=15, and the unix second is
/// inside [`UNIX_MIN`]..=[`UNIX_MAX`].
pub fn accept_sample(synced: bool, current_unix_ms: i64, sample: &Sample) -> bool {
    if !(1..=15).contains(&sample.stratum) {
        return false;
    }
    let n = sample.name_len as usize;
    if n == 0 || n > NAME_CAP {
        return false;
    }
    if sample.name[..n]
        .iter()
        .any(|byte| !(0x21..=0x7e).contains(byte))
    {
        return false;
    }
    let unix_sec = sample.unix_ms.div_euclid(1000);
    if !(UNIX_MIN..=UNIX_MAX).contains(&unix_sec) {
        return false;
    }
    if !synced {
        return sample.offset_ms == 0;
    }
    if !(-MAX_STEP_MS..=MAX_STEP_MS).contains(&sample.offset_ms) {
        return false;
    }
    let step = sample.unix_ms.wrapping_sub(current_unix_ms);
    (-MAX_STEP_MS..=MAX_STEP_MS).contains(&step)
}

fn push_u64(out: &mut [u8], mut n: usize, mut value: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    if value == 0 {
        if n < out.len() {
            out[n] = b'0';
            return n + 1;
        }
        return n;
    }
    while value > 0 {
        i -= 1;
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    while i < tmp.len() && n < out.len() {
        out[n] = tmp[i];
        n += 1;
        i += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ntp_ms(unix_sec: i64) -> i64 {
        (unix_sec + NTP_UNIX_DELTA) * 1000
    }

    #[test]
    fn offset_and_delay_match_the_sntp_formula() {
        assert_eq!(offset_ms(1000, 5000, 5000, 2000), 3500);
        assert_eq!(delay_ms(1000, 5000, 5000, 2000), 1000);
    }

    #[test]
    fn an_unsynced_reply_lands_on_the_server_time() {
        let server = ntp_ms(1_609_459_200);
        let mut packet = [0u8; PACKET_LEN];
        let sent = write_client(&mut packet, 1000);
        write_server(&mut packet, &sent, 2, [1, 2, 3, 4], server, server);
        let fix = evaluate(&packet, &sent, 1000, 1100, false, 0).unwrap();
        assert_eq!(fix.stratum, 2);
        assert_eq!(fix.delay_ms, 100);
        assert_eq!(fix.unix_ms / 1000, 1_609_459_200);
        assert!(fix.offset_ms > 1_000_000);
    }

    #[test]
    fn kiss_stratum_and_a_large_step_are_rejected() {
        let server = ntp_ms(1_609_459_200);
        let mut packet = [0u8; PACKET_LEN];
        let sent = write_client(&mut packet, server);
        let now = 1_609_459_200 * 1000;
        write_server(&mut packet, &sent, 2, [9, 9, 9, 9], server + 20, server);
        let ok = evaluate(&packet, &sent, server, server + 40, true, now).unwrap();
        assert!(ok.offset_ms.abs() < 1000);

        packet[1] = 0;
        packet[12..16].copy_from_slice(b"RATE");
        assert_eq!(
            evaluate(&packet, &sent, server, server + 40, true, now),
            Err("kiss")
        );
        packet[1] = 16;
        assert_eq!(
            evaluate(&packet, &sent, server, server + 40, true, now),
            Err("stratum")
        );
        packet[1] = 2;
        packet[0] = (3 << 6) | (4 << 3) | MODE_SERVER;
        assert_eq!(
            evaluate(&packet, &sent, server, server + 40, true, now),
            Err("leap")
        );

        let later = ntp_ms(1_609_459_200 + 2 * 86_400);
        write_server(&mut packet, &sent, 2, [9, 9, 9, 9], later, later);
        assert_eq!(
            evaluate(&packet, &sent, server, server + 40, true, now),
            Err("offset")
        );
    }

    #[test]
    fn a_negative_delay_is_rejected() {
        let server = ntp_ms(1_609_459_200);
        let mut packet = [0u8; PACKET_LEN];
        let sent = write_client(&mut packet, 1000);
        write_server(&mut packet, &sent, 1, [1, 1, 1, 1], server, server);
        write_clock_at(&mut packet[40..48], server + 5_000);
        assert_eq!(evaluate(&packet, &sent, 1000, 1100, false, 0), Err("delay"));
    }

    #[test]
    fn civil_from_unix_and_format_utc() {
        let civil = civil_from_unix(1_609_459_200).unwrap();
        assert_eq!(
            civil,
            Civil {
                year: 2021,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }
        );
        assert_eq!(civil_from_unix(0).unwrap().year, 1970);
        let mut text = [0u8; 20];
        assert_eq!(format_utc(1_609_459_200, &mut text), 20);
        assert_eq!(&text, b"2021-01-01T00:00:00Z");
    }

    #[test]
    fn many_clients_and_syncs_do_not_grow() {
        let mut table = [RateSlot::empty(); RATE_SLOTS];
        let mut i = 0u32;
        while i < 10_000 {
            let ip = 0x0a00_0001u32.wrapping_add(i);
            let now = 1_000 + u64::from(i) * RATE_GAP_MS;
            assert!(rate_allow(&mut table, ip, now));
            let mut filled = 0usize;
            let mut slot = 0;
            while slot < table.len() {
                if table[slot].ip != 0 {
                    filled += 1;
                }
                slot += 1;
            }
            assert_eq!(table.len(), RATE_SLOTS);
            assert_eq!(filled, (i as usize + 1).min(RATE_SLOTS));
            i += 1;
        }
        assert!(table
            .iter()
            .any(|slot| slot.ip == 0x0a00_0001u32.wrapping_add(9_999)));
        assert!(table.iter().all(|slot| slot.ip != 0x0a00_0001));

        let server = ntp_ms(1_609_459_200);
        let mut packet = [0u8; PACKET_LEN];
        let sent = write_client(&mut packet, 1_000);
        write_server(&mut packet, &sent, 2, [10, 0, 2, 2], server, server);
        let mut n = 0;
        while n < 1_000 {
            let fix = evaluate(&packet, &sent, 1_000, 1_100, n > 0, 1_609_459_200_000).unwrap();
            assert_eq!(fix.stratum, 2);
            n += 1;
        }
    }

    #[test]
    fn rate_limit_keeps_one_reply_per_gap() {
        let mut table = [RateSlot::empty(); RATE_SLOTS];
        assert!(rate_allow(&mut table, 0x0a000001, 1_000));
        assert!(!rate_allow(&mut table, 0x0a000001, 1_500));
        assert!(rate_allow(&mut table, 0x0a000002, 1_500));
        assert!(rate_allow(&mut table, 0x0a000001, 1_000 + RATE_GAP_MS));
    }

    #[test]
    fn dns_query_and_option_42_round_trip() {
        let mut query = [0u8; 64];
        let n = write_a_query(&mut query, 0x1234, b"0.pool.ntp.org").unwrap();
        let mut response = [0u8; 128];
        response[..n].copy_from_slice(&query[..n]);
        response[2] = 0x81;
        response[3] = 0x80;
        response[7] = 1;
        let mut i = n;
        response[i] = 0xc0;
        response[i + 1] = 0x0c;
        i += 2;
        response[i + 1] = 1;
        response[i + 3] = 1;
        response[i + 9] = 4;
        response[i + 10] = 1;
        response[i + 11] = 2;
        response[i + 12] = 3;
        response[i + 13] = 4;
        assert_eq!(
            read_a(&response[..i + 14], 0x1234, b"0.pool.ntp.org"),
            Some([1, 2, 3, 4])
        );
        assert!(read_a(&query[..n], 0x1234, b"0.pool.ntp.org").is_none());

        let mut frame = [0u8; 300];
        frame[14] = 0x45;
        let start = 14 + 20 + 8 + 240;
        frame[start - 4..start].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
        frame[start] = 42;
        frame[start + 1] = 8;
        frame[start + 2..start + 6].copy_from_slice(&[10, 0, 2, 2]);
        frame[start + 6..start + 10].copy_from_slice(&[1, 1, 1, 1]);
        frame[start + 10] = 255;
        let mut out = [[0u8; 4]; 4];
        assert_eq!(ntp_from_bootreply(&frame[..start + 11], &mut out), 2);
        assert_eq!(out[0], [10, 0, 2, 2]);
        assert_eq!(out[1], [1, 1, 1, 1]);
    }

    fn response_for(name: &[u8]) -> (Vec<u8>, usize) {
        let mut query = [0u8; 96];
        let n = write_a_query(&mut query, 7, name).unwrap();
        let mut response = vec![0u8; n + 128];
        response[..n].copy_from_slice(&query[..n]);
        response[2] = 0x81;
        response[3] = 0x80;
        (response, n)
    }

    fn put_name(packet: &mut [u8], mut i: usize, name: &[u8]) -> usize {
        for label in name.split(|byte| *byte == b'.') {
            packet[i] = label.len() as u8;
            i += 1;
            packet[i..i + label.len()].copy_from_slice(label);
            i += label.len();
        }
        packet[i] = 0;
        i + 1
    }

    fn put_a_owner(packet: &mut [u8], i: usize, owner: &[u8], ip: [u8; 4]) -> usize {
        let i = put_name(packet, i, owner);
        packet[i + 1] = 1;
        packet[i + 3] = 1;
        packet[i + 9] = 4;
        packet[i + 10..i + 14].copy_from_slice(&ip);
        i + 14
    }

    fn put_a(packet: &mut [u8], mut i: usize, ip: [u8; 4]) -> usize {
        packet[i] = 0xc0;
        packet[i + 1] = 0x0c;
        i += 2;
        packet[i + 1] = 1;
        packet[i + 3] = 1;
        packet[i + 9] = 4;
        packet[i + 10..i + 14].copy_from_slice(&ip);
        i + 14
    }

    fn put_cname(packet: &mut [u8], mut i: usize, owner_ptr: bool, target: &[u8]) -> usize {
        if owner_ptr {
            packet[i] = 0xc0;
            packet[i + 1] = 0x0c;
            i += 2;
        }
        packet[i + 1] = 5;
        packet[i + 3] = 1;
        packet[i + 9] = target.len() as u8;
        i += 10;
        packet[i..i + target.len()].copy_from_slice(target);
        i + target.len()
    }

    #[test]
    fn cname_chain_and_additional_address() {
        let (mut response, n) = response_for(b"raw.githubusercontent.com");
        response[7] = 2;
        let target = b"\x03cdn\x07example\x03com\x00";
        let mut i = put_cname(&mut response, n, true, target);
        i = put_a_owner(&mut response, i, b"cdn.example.com", [185, 199, 108, 153]);
        assert_eq!(
            read_a(&response[..i], 7, b"raw.githubusercontent.com"),
            Some([185, 199, 108, 153])
        );

        let (mut only, n) = response_for(b"raw.githubusercontent.com");
        only[7] = 1;
        let i = put_cname(&mut only, n, true, target);
        assert!(read_a(&only[..i], 7, b"raw.githubusercontent.com").is_none());
        let mut name = [0u8; 64];
        let got = read_cname(&only[..i], 7, b"raw.githubusercontent.com", &mut name).unwrap();
        assert_eq!(&name[..got], b"cdn.example.com");

        let (mut extra, n) = response_for(b"cdn.example.com");
        extra[11] = 1;
        let end = put_a(&mut extra, n, [9, 9, 9, 9]);
        assert!(read_a(&extra[..end], 7, b"cdn.example.com").is_none());
    }

    #[test]
    fn lookup_accepts_direct_a_and_case_insensitive_cname_owners() {
        let (mut direct, n) = response_for(b"pool.ntp.org");
        direct[7] = 1;
        let end = put_a(&mut direct, n, [1, 2, 3, 4]);
        assert_eq!(
            read_a(&direct[..end], 7, b"POOL.NTP.ORG"),
            Some([1, 2, 3, 4])
        );

        let (mut chain, n) = response_for(b"Raw.GitHubUserContent.Com");
        chain[7] = 2;
        let target = b"\x03CDN\x07Example\x03COM\x00";
        let mut i = put_cname(&mut chain, n, true, target);
        i = put_a_owner(&mut chain, i, b"cdn.example.com", [8, 8, 8, 8]);
        assert_eq!(
            read_a(&chain[..i], 7, b"raw.githubusercontent.com"),
            Some([8, 8, 8, 8])
        );
    }

    #[test]
    fn lookup_rejects_mismatched_question_and_unrelated_records() {
        let (mut response, n) = response_for(b"pool.ntp.org");
        response[7] = 1;
        let end = put_a(&mut response, n, [1, 2, 3, 4]);
        assert!(read_a(&response[..end], 7, b"other.ntp.org").is_none());

        let mut wrong_type = response.clone();
        wrong_type[n - 4] = 0;
        wrong_type[n - 3] = 28;
        assert!(read_a(&wrong_type[..end], 7, b"pool.ntp.org").is_none());

        let mut wrong_class = response.clone();
        wrong_class[n - 2] = 0;
        wrong_class[n - 1] = 2;
        assert!(read_a(&wrong_class[..end], 7, b"pool.ntp.org").is_none());

        let (mut unrelated, n) = response_for(b"pool.ntp.org");
        unrelated[7] = 1;
        let end = put_a_owner(&mut unrelated, n, b"other.example", [9, 9, 9, 9]);
        assert!(read_a(&unrelated[..end], 7, b"pool.ntp.org").is_none());

        let (mut authority, n) = response_for(b"pool.ntp.org");
        authority[9] = 1;
        let end = put_a_owner(&mut authority, n, b"pool.ntp.org", [4, 4, 4, 4]);
        assert!(read_a(&authority[..end], 7, b"pool.ntp.org").is_none());

        let (mut extra, n) = response_for(b"pool.ntp.org");
        extra[11] = 1;
        let end = put_a_owner(&mut extra, n, b"other.example", [5, 5, 5, 5]);
        assert!(read_a(&extra[..end], 7, b"pool.ntp.org").is_none());
        let mut cname_out = [0u8; 64];
        assert!(read_cname(&extra[..end], 7, b"pool.ntp.org", &mut cname_out).is_none());
    }

    #[test]
    fn udp_source_must_match_the_queried_resolver() {
        assert!(dns_from_resolver([8, 8, 8, 8], 53, [8, 8, 8, 8]));
        assert!(!dns_from_resolver([1, 1, 1, 1], 53, [8, 8, 8, 8]));
        assert!(!dns_from_resolver([8, 8, 8, 8], 5353, [8, 8, 8, 8]));
        assert!(!dns_from_resolver([8, 8, 8, 8], 0, [8, 8, 8, 8]));
    }

    #[test]
    fn copy_name_rejects_forward_and_self_compression_pointers() {
        let (mut forward, n) = response_for(b"pool.ntp.org");
        forward[7] = 1;
        // CNAME owner is the question. RDATA is a pointer that jumps forward
        // to a name written after the record.
        let mut i = n;
        forward[i] = 0xc0;
        forward[i + 1] = 0x0c;
        i += 2;
        forward[i + 1] = 5;
        forward[i + 3] = 1;
        forward[i + 9] = 2;
        i += 10;
        let ptr_at = i;
        let target_at = ptr_at + 2;
        forward[ptr_at] = 0xc0 | ((target_at >> 8) as u8);
        forward[ptr_at + 1] = target_at as u8;
        let target = b"\x03cdn\x07example\x03com\x00";
        forward[target_at..target_at + target.len()].copy_from_slice(target);
        let end = target_at + target.len();
        let mut name = [0u8; 64];
        assert!(read_cname(&forward[..end], 7, b"pool.ntp.org", &mut name).is_none());
        assert!(read_a(&forward[..end], 7, b"pool.ntp.org").is_none());

        let (mut self_ptr, n) = response_for(b"pool.ntp.org");
        self_ptr[7] = 1;
        let mut i = n;
        self_ptr[i] = 0xc0;
        self_ptr[i + 1] = 0x0c;
        i += 2;
        self_ptr[i + 1] = 5;
        self_ptr[i + 3] = 1;
        self_ptr[i + 9] = 2;
        i += 10;
        let ptr_at = i;
        self_ptr[ptr_at] = 0xc0 | ((ptr_at >> 8) as u8);
        self_ptr[ptr_at + 1] = ptr_at as u8;
        let end = ptr_at + 2;
        assert!(read_cname(&self_ptr[..end], 7, b"pool.ntp.org", &mut name).is_none());
    }

    #[test]
    fn resolver_list_keeps_complete_lines() {
        let text = b"8.8.8.8\n172.18.3.1\n";
        let mut out = [[0u8; 4]; 4];
        assert_eq!(parse_resolvers(text, &mut out), 2);
        assert_eq!(out[0], [8, 8, 8, 8]);
        assert_eq!(out[1], [172, 18, 3, 1]);
        let cut = b"8.8.8.8\n172.18.3";
        assert_eq!(parse_resolvers(cut, &mut out), 1);
        let commas = b"1.1.1.1, 9.9.9.9";
        assert_eq!(parse_resolvers(commas, &mut out), 2);
        assert_eq!(out[1], [9, 9, 9, 9]);
    }

    fn sample(unix_ms: i64, offset_ms: i64, stratum: u8, name: &[u8]) -> Sample {
        let mut out = Sample {
            unix_ms,
            offset_ms,
            stratum,
            name: [0; NAME_CAP],
            name_len: name.len() as u8,
        };
        out.name[..name.len()].copy_from_slice(name);
        out
    }

    #[test]
    fn view_bytes_round_trip() {
        let mut view = View::empty();
        view.token = 0x1122_3344_5566_7788;
        view.interval_secs = 30;
        view.serve = false;
        view.host_n = 1;
        view.dhcp_n = 1;
        view.resolver_n = 2;
        view.synced = true;
        view.stratum = 2;
        view.unix_ms = UNIX_MIN * 1000 + 50;
        view.timer_ms = 9_000;
        view.hosts[0].name[..10].copy_from_slice(b"10.0.2.2:x");
        view.hosts[0].name_len = 8;
        view.hosts[0].port = 18123;
        view.hosts[0].ip = [10, 0, 2, 2];
        view.hosts[0].have_ip = true;
        view.dhcp[0] = [192, 168, 1, 1];
        view.resolvers[0] = [8, 8, 8, 8];
        view.resolvers[1] = [1, 1, 1, 1];
        let mut raw = [0u8; VIEW_LEN];
        assert!(write_view(&mut raw, &view));
        let back = read_view(&raw).unwrap();
        assert_eq!(back.token, view.token);
        assert_eq!(back.interval_secs, 30);
        assert!(!back.serve);
        assert_eq!(back.host_n, 1);
        assert_eq!(back.dhcp_n, 1);
        assert_eq!(back.resolver_n, 2);
        assert!(back.synced);
        assert_eq!(back.stratum, 2);
        assert_eq!(back.unix_ms, view.unix_ms);
        assert_eq!(back.timer_ms, 9_000);
        assert_eq!(&back.hosts[0].name[..8], b"10.0.2.2");
        assert_eq!(back.hosts[0].port, 18123);
        assert_eq!(back.hosts[0].ip, [10, 0, 2, 2]);
        assert!(back.hosts[0].have_ip);
        assert_eq!(back.dhcp[0], [192, 168, 1, 1]);
        assert_eq!(back.resolvers[1], [1, 1, 1, 1]);
        assert!(read_view(&raw[..VIEW_LEN - 1]).is_none());
    }

    #[test]
    fn clock_sample_rejects_unchecked_input() {
        let unix = UNIX_MIN * 1000;
        let first = sample(unix, 0, 2, b"10.0.2.2");
        assert!(accept_sample(false, 0, &first));
        assert!(!accept_sample(false, 0, &sample(unix, 12, 2, b"10.0.2.2")));
        assert!(!accept_sample(false, 0, &sample(unix, 0, 0, b"10.0.2.2")));
        assert!(!accept_sample(false, 0, &sample(unix, 0, 16, b"10.0.2.2")));
        assert!(!accept_sample(false, 0, &sample(unix, 0, 2, b"")));
        assert!(!accept_sample(false, 0, &sample(unix, 0, 2, b"bad name")));
        assert!(!accept_sample(false, 0, &sample(0, 0, 2, b"10.0.2.2")));
        assert!(accept_sample(
            true,
            unix,
            &sample(unix + 1_000, 1_000, 2, b"pool.ntp.org")
        ));
        assert!(accept_sample(
            true,
            unix,
            &sample(unix + MAX_STEP_MS, MAX_STEP_MS, 15, b"a")
        ));
        assert!(!accept_sample(
            true,
            unix,
            &sample(unix + MAX_STEP_MS + 1, 0, 2, b"a")
        ));
        assert!(!accept_sample(
            true,
            unix,
            &sample(unix, MAX_STEP_MS + 1, 2, b"a")
        ));
        let mut raw = [0u8; SAMPLE_LEN];
        assert!(write_sample(&mut raw, &first));
        let back = read_sample(&raw).unwrap();
        assert_eq!(back.unix_ms, first.unix_ms);
        assert_eq!(back.offset_ms, 0);
        assert_eq!(back.stratum, 2);
        assert_eq!(&back.name[..back.name_len as usize], b"10.0.2.2");
        raw[SAMPLE_NAME_LEN] = 65;
        assert!(read_sample(&raw).is_none());
    }

    #[test]
    fn sample_keeps_a_sixty_four_byte_server_name() {
        assert_eq!(NAME_CAP, 64);
        assert_eq!(SAMPLE_LEN, 82);
        let name = [b'n'; NAME_CAP];
        let first = sample(UNIX_MIN * 1000, 0, 2, &name);
        assert!(accept_sample(false, 0, &first));
        let mut raw = [0u8; SAMPLE_LEN];
        assert!(write_sample(&mut raw, &first));
        let back = read_sample(&raw).unwrap();
        assert_eq!(back.name_len as usize, NAME_CAP);
        assert_eq!(&back.name[..NAME_CAP], &name);
    }

    #[test]
    fn write_clock_ms_round_trips_the_exact_era_one_wrap() {
        let before = ((1i64 << 32) - 1) * 1000;
        let wrap = (1i64 << 32) * 1000;
        let mut stamp = [0u8; 8];
        write_clock_ms(&mut stamp, before);
        assert_eq!(read_ntp_ms(&stamp), Some(before));
        write_clock_ms(&mut stamp, wrap);
        assert_ne!(stamp, [0; 8]);
        assert_eq!(read_ntp_ms(&stamp), Some(wrap));
        write_clock_ms(&mut stamp, 0);
        assert_eq!(stamp, [0; 8]);
        assert!(read_ntp_ms(&stamp).is_none());
    }

    #[test]
    fn copy_name_accepts_more_than_sixteen_ordinary_labels() {
        let mut name = [0u8; 64];
        let mut n = 0usize;
        let mut labels = 0usize;
        while labels < 17 {
            if n > 0 {
                name[n] = b'.';
                n += 1;
            }
            name[n] = b'a';
            n += 1;
            labels += 1;
        }
        let qname = &name[..n];
        let mut query = [0u8; 96];
        let qn = write_a_query(&mut query, 7, qname).unwrap();
        let mut response = [0u8; 160];
        response[..qn].copy_from_slice(&query[..qn]);
        response[2] = 0x81;
        response[3] = 0x80;
        response[7] = 1;
        let end = put_a_owner(&mut response, qn, qname, [1, 2, 3, 4]);
        assert_eq!(read_a(&response[..end], 7, qname), Some([1, 2, 3, 4]));
    }

    #[test]
    fn ntp_source_must_match_the_queried_server() {
        assert!(ntp_from_server([10, 0, 2, 2], 123, [10, 0, 2, 2], 123));
        assert!(!ntp_from_server([10, 0, 2, 3], 123, [10, 0, 2, 2], 123));
        assert!(!ntp_from_server([10, 0, 2, 2], 124, [10, 0, 2, 2], 123));
        assert!(!ntp_from_server([10, 0, 2, 2], 0, [10, 0, 2, 2], 123));
    }

    #[test]
    fn drain_skips_unmatched_datagrams_and_stops_at_the_bound() {
        let mut queue = [
            ([0u8; 512], 1usize, [1, 1, 1, 1], 53u16),
            ([0u8; 512], 1, [8, 8, 8, 8], 5353),
            ([0u8; 512], 1, [8, 8, 8, 8], 53),
        ];
        queue[2].0[0] = 0xaa;
        let mut i = 0usize;
        let mut kept = None;
        assert!(drain_datagrams(
            || {
                if i >= queue.len() {
                    return None;
                }
                let item = queue[i];
                i += 1;
                Some(item)
            },
            |packet, ip, port| {
                if dns_from_resolver(ip, port, [8, 8, 8, 8]) && packet[0] == 0xaa {
                    kept = Some(packet[0]);
                    true
                } else {
                    false
                }
            },
        ));
        assert_eq!(kept, Some(0xaa));
        assert_eq!(i, 3);

        let mut seen = 0usize;
        assert!(!drain_datagrams(
            || {
                seen += 1;
                Some(([0u8; 512], 1, [9, 9, 9, 9], 9))
            },
            |_, ip, port| ntp_from_server(ip, port, [10, 0, 2, 2], 123),
        ));
        assert_eq!(seen, CLIENT_DRAIN);
    }
}
