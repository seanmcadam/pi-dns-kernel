//! SNTP client and LAN server at EL0.
//!
//! The kernel owns the clock and the sockets. This task binds UDP 12300 for
//! the client and UDP 123 for the server, asks syscall 85 for the configured
//! servers, and reports one accepted sample back. A failed round yields. It
//! does not use the DNS task's sockets.

#![no_std]
#![no_main]

extern crate ntp;

core::arch::global_asm!(include_str!("../../user-common/start.s"));

mod syscall {
    #![allow(dead_code)]
    include!("../../user-common/syscall.rs");
}

mod fmt {
    #![allow(dead_code)]
    include!("../../user-common/fmt.rs");
}

use syscall::{
    log_post, sys, time_ms, EAGAIN, NET_READY, NTP, UDP_BIND, UDP_RECV, UDP_SEND, YIELD,
};

const CLIENT_PORT: u16 = 12300;
const SERVER_PORT: u16 = 123;
const STEP_MS: u64 = 2_000;
const RETRY_MS: u64 = 30_000;
/// How long the kernel leaves this task parked after one poll. Socket jobs
/// wake the network owner, so a poll on every turn keeps it out of `wfi`.
const POLL_GAP_MS: u64 = 50;
const TARGETS: usize = 8;

#[derive(Clone, Copy)]
struct Target {
    host: [u8; 64],
    host_len: u8,
    port: u16,
    ip: [u8; 4],
    have_ip: bool,
}

impl Target {
    const fn empty() -> Self {
        Self {
            host: [0; 64],
            host_len: 0,
            port: 123,
            ip: [0; 4],
            have_ip: false,
        }
    }
}

#[derive(Clone, Copy)]
enum Step {
    Idle,
    Dns {
        index: u8,
        resolver: u8,
        id: u16,
        sent: u64,
    },
    Query {
        index: u8,
        sent: u64,
        t1: i64,
        stamp: [u8; 8],
    },
}

struct Client {
    step: Step,
    targets: [Target; TARGETS],
    count: u8,
    index: u8,
    token: u64,
    seen: bool,
    next_ms: u64,
    interval_ms: u64,
    client: i64,
    server: i64,
    client_stop: bool,
    server_stop: bool,
    failed: bool,
    resolvers: [[u8; 4]; 4],
    resolver_n: u8,
    rates: [ntp::RateSlot; ntp::RATE_SLOTS],
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    run();
}

fn run() -> ! {
    let mut client = Client {
        step: Step::Idle,
        targets: [Target::empty(); TARGETS],
        count: 0,
        index: 0,
        token: 0,
        seen: false,
        next_ms: 0,
        interval_ms: 3_600_000,
        client: -1,
        server: -1,
        client_stop: false,
        server_stop: false,
        failed: false,
        resolvers: [[0; 4]; 4],
        resolver_n: 0,
        rates: [ntp::RateSlot::empty(); ntp::RATE_SLOTS],
    };
    loop {
        let now = time_ms();
        ensure_sockets(&mut client);
        if let Some(view) = load_view() {
            if net_ready() {
                if !client.seen || view.token != client.token {
                    load_targets(&mut client, &view);
                    client.token = view.token;
                    client.seen = true;
                    client.interval_ms = view.interval_secs.saturating_mul(1000);
                    client.step = Step::Idle;
                    client.index = 0;
                    client.next_ms = now;
                    client.failed = false;
                }
                serve(&mut client, &view, now);
                step(&mut client, &view, now);
            }
        }
        let _ = sys(NTP, 2, now.saturating_add(POLL_GAP_MS), 0, 0, 0, 0);
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
}

fn ensure_sockets(client: &mut Client) {
    if client.client < 0 && !client.client_stop {
        match bind(CLIENT_PORT) {
            Bind::Ready(fd) => {
                client.client = fd;
                log_post(b"ntp client socket 12300");
            }
            Bind::Later => {}
            Bind::Failed => client.client_stop = true,
        }
    }
    if client.server < 0 && !client.server_stop {
        match bind(SERVER_PORT) {
            Bind::Ready(fd) => {
                client.server = fd;
                log_post(b"ntp server socket 123");
            }
            Bind::Later => {}
            Bind::Failed => client.server_stop = true,
        }
    }
}

enum Bind {
    Ready(i64),
    Later,
    Failed,
}

/// A full job ring is [`Bind::Later`]. Any other error stops the retries.
fn bind(port: u16) -> Bind {
    let rc = sys(UDP_BIND, port as u64, 0, 0, 0, 0, 0);
    if rc >= 0 {
        return Bind::Ready(rc);
    }
    if rc == EAGAIN {
        return Bind::Later;
    }
    let mut buf = [0u8; 32];
    let mut n = push_bytes(&mut buf, 0, b"ntp bind ");
    n = push_u64(&mut buf, n, port as u64);
    n = push_bytes(&mut buf, n, b" failed");
    log_post(&buf[..n]);
    Bind::Failed
}

fn load_view() -> Option<ntp::View> {
    let mut buf = [0u8; ntp::VIEW_LEN];
    let n = sys(NTP, 0, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    if n != ntp::VIEW_LEN as i64 {
        return None;
    }
    ntp::read_view(&buf)
}

fn net_ready() -> bool {
    sys(NET_READY, 0, 0, 0, 0, 0, 0) == 1
}

fn load_targets(client: &mut Client, view: &ntp::View) {
    client.count = 0;
    client.targets = [Target::empty(); TARGETS];
    let mut i = 0;
    while i < view.dhcp_n as usize && (client.count as usize) < TARGETS {
        let ip = view.dhcp[i];
        if ip != [0, 0, 0, 0] {
            push_ip(client, ip, 123);
        }
        i += 1;
    }
    let mut n = 0;
    while n < view.host_n as usize && (client.count as usize) < TARGETS {
        let host = &view.hosts[n];
        let len = (host.name_len as usize).min(64);
        if len > 0 {
            let mut target = Target::empty();
            target.host[..len].copy_from_slice(&host.name[..len]);
            target.host_len = len as u8;
            target.port = if host.port == 0 { 123 } else { host.port };
            target.ip = host.ip;
            target.have_ip = host.have_ip;
            client.targets[client.count as usize] = target;
            client.count += 1;
        }
        n += 1;
    }
}

fn push_ip(client: &mut Client, ip: [u8; 4], port: u16) {
    let mut target = Target::empty();
    target.host_len = fmt::write_ip(&mut target.host, ip) as u8;
    target.port = port;
    target.ip = ip;
    target.have_ip = true;
    client.targets[client.count as usize] = target;
    client.count += 1;
}

fn step(client: &mut Client, view: &ntp::View, now: u64) {
    match client.step {
        Step::Idle => {
            if client.count == 0 || now < client.next_ms {
                return;
            }
            client.index = 0;
            begin(client, view, now);
        }
        Step::Dns {
            index,
            resolver,
            id,
            sent,
        } => {
            if take_dns(client, index, resolver, id) {
                let ip = client.targets[index as usize].ip;
                client.targets[index as usize].have_ip = true;
                send_query(client, view, index, ip, now);
                return;
            }
            if now.saturating_sub(sent) >= STEP_MS {
                let next = resolver.saturating_add(1);
                if next < client.resolver_n {
                    send_dns(client, view, index, next, now);
                } else {
                    advance(client, view, now);
                }
            }
        }
        Step::Query {
            index,
            sent,
            t1,
            stamp,
        } => {
            if take_ntp(client, view, index, t1, stamp, now) {
                return;
            }
            if now.saturating_sub(sent) >= STEP_MS {
                advance(client, view, now);
            }
        }
    }
}

fn begin(client: &mut Client, view: &ntp::View, now: u64) {
    if client.index >= client.count {
        finish_fail(client, now);
        return;
    }
    let index = client.index;
    if client.targets[index as usize].have_ip {
        let ip = client.targets[index as usize].ip;
        send_query(client, view, index, ip, now);
        return;
    }
    client.resolver_n = view.resolver_n.min(4);
    client.resolvers = view.resolvers;
    if client.resolver_n == 0 {
        advance(client, view, now);
        return;
    }
    send_dns(client, view, index, 0, now);
}

fn send_dns(client: &mut Client, view: &ntp::View, index: u8, resolver: u8, now: u64) {
    if client.client < 0 {
        advance(client, view, now);
        return;
    }
    let mut host = [0u8; 64];
    let host_n = {
        let target = &client.targets[index as usize];
        let n = (target.host_len as usize).min(host.len());
        host[..n].copy_from_slice(&target.host[..n]);
        n
    };
    let id = (now as u16) ^ 0x51a7 ^ u16::from(index);
    let mut packet = [0u8; 512];
    let Some(len) = ntp::write_a_query(&mut packet, id, &host[..host_n]) else {
        advance(client, view, now);
        return;
    };
    if resolver as usize >= client.resolver_n as usize {
        advance(client, view, now);
        return;
    }
    let ip = client.resolvers[resolver as usize];
    let _ = send_to(client.client, &packet[..len], ip, 53);
    client.step = Step::Dns {
        index,
        resolver,
        id,
        sent: now,
    };
}

fn send_query(client: &mut Client, view: &ntp::View, index: u8, ip: [u8; 4], now: u64) {
    if client.client < 0 {
        advance(client, view, now);
        return;
    }
    let clock = client_clock(view, now);
    let mut packet = [0u8; ntp::PACKET_LEN];
    let stamp = ntp::write_client(&mut packet, clock);
    let port = client.targets[index as usize].port;
    let _ = send_to(client.client, &packet, ip, port);
    client.step = Step::Query {
        index,
        sent: now,
        t1: clock,
        stamp,
    };
}

fn client_clock(view: &ntp::View, now: u64) -> i64 {
    if view.synced {
        let elapsed = now.saturating_sub(view.timer_ms) as i64;
        view.unix_ms
            .saturating_add(elapsed)
            .saturating_add(ntp::NTP_UNIX_DELTA.saturating_mul(1000))
    } else {
        now as i64
    }
}

fn current_unix(view: &ntp::View, now: u64) -> i64 {
    if view.synced {
        view.unix_ms
            .saturating_add(now.saturating_sub(view.timer_ms) as i64)
    } else {
        0
    }
}

fn take_dns(client: &mut Client, index: u8, resolver: u8, id: u16) -> bool {
    if client.client < 0 {
        return false;
    }
    if resolver as usize >= client.resolver_n as usize || (index as usize) >= client.count as usize
    {
        return false;
    }
    let queried = client.resolvers[resolver as usize];
    let host_n = (client.targets[index as usize].host_len as usize).min(64);
    let mut host = [0u8; 64];
    host[..host_n].copy_from_slice(&client.targets[index as usize].host[..host_n]);
    let fd = client.client;
    ntp::drain_datagrams(
        || {
            let mut buf = [0u8; 512];
            recv(fd, &mut buf).map(|(n, ip, port)| (buf, n, ip, port))
        },
        |packet, from_ip, from_port| {
            if !ntp::dns_from_resolver(from_ip, from_port, queried) {
                return false;
            }
            ntp::read_a(packet, id, &host[..host_n]).is_some_and(|ip| {
                client.targets[index as usize].ip = ip;
                true
            })
        },
    )
}

fn take_ntp(
    client: &mut Client,
    view: &ntp::View,
    index: u8,
    t1: i64,
    stamp: [u8; 8],
    now: u64,
) -> bool {
    if client.client < 0 {
        return false;
    }
    let target_ip = client.targets[index as usize].ip;
    let target_port = client.targets[index as usize].port;
    let fd = client.client;
    let mut rejected_clock = false;
    let matched = ntp::drain_datagrams(
        || {
            let mut buf = [0u8; 512];
            recv(fd, &mut buf).map(|(n, ip, port)| (buf, n, ip, port))
        },
        |packet, from_ip, from_port| {
            if !ntp::ntp_from_server(from_ip, from_port, target_ip, target_port) {
                return false;
            }
            let t4 = client_clock(view, now);
            match ntp::evaluate(
                packet,
                &stamp,
                t1,
                t4,
                view.synced,
                current_unix(view, now),
            ) {
                Ok(fix) => {
                    let target = &client.targets[index as usize];
                    let name_n = (target.host_len as usize).min(ntp::NAME_CAP);
                    let mut name = [0u8; ntp::NAME_CAP];
                    name[..name_n].copy_from_slice(&target.host[..name_n]);
                    let reported = if view.synced { fix.offset_ms } else { 0 };
                    let sample = ntp::Sample {
                        unix_ms: fix.unix_ms,
                        offset_ms: reported,
                        stratum: fix.stratum,
                        name,
                        name_len: name_n as u8,
                    };
                    if !apply_sample(&sample) {
                        log_post(b"ntp reject clock");
                        rejected_clock = true;
                        return true;
                    }
                    client.next_ms = now.saturating_add(client.interval_ms);
                    client.step = Step::Idle;
                    client.failed = false;
                    client.index = index;
                    post_synced(&name[..name_n], reported, fix.delay_ms, fix.stratum);
                    true
                }
                Err(reason) => {
                    let mut buf = [0u8; 40];
                    let mut n = push_bytes(&mut buf, 0, b"ntp reject ");
                    n = push_bytes(&mut buf, n, reason.as_bytes());
                    log_post(&buf[..n]);
                    false
                }
            }
        },
    );
    matched && !rejected_clock
}

fn apply_sample(sample: &ntp::Sample) -> bool {
    let mut buf = [0u8; ntp::SAMPLE_LEN];
    if !ntp::write_sample(&mut buf, sample) {
        return false;
    }
    sys(NTP, 1, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0) == 0
}

fn advance(client: &mut Client, view: &ntp::View, now: u64) {
    client.index = client.index.saturating_add(1);
    begin(client, view, now);
}

fn finish_fail(client: &mut Client, now: u64) {
    client.step = Step::Idle;
    client.next_ms = now.saturating_add(RETRY_MS);
    if !client.failed {
        client.failed = true;
        log_post(b"ntp no server");
    }
}

fn serve(client: &mut Client, view: &ntp::View, now: u64) {
    if client.server < 0 {
        return;
    }
    let mut buf = [0u8; 512];
    let Some((n, ip, port)) = recv(client.server, &mut buf) else {
        return;
    };
    if n < ntp::PACKET_LEN || !view.synced || !view.serve {
        return;
    }
    if buf[0] & 0x7 != ntp::MODE_CLIENT {
        return;
    }
    let peer = u32::from_be_bytes(ip);
    if !ntp::rate_allow(&mut client.rates, peer, now) {
        return;
    }
    let mut client_tx = [0u8; 8];
    client_tx.copy_from_slice(&buf[40..48]);
    let stratum = view.stratum.saturating_add(1).min(15);
    let now_ntp = client_clock(view, now);
    let mut reply = [0u8; ntp::PACKET_LEN];
    let ref_ip = client
        .targets
        .get(client.index as usize)
        .map(|target| target.ip)
        .unwrap_or([0, 0, 0, 0]);
    ntp::write_server(&mut reply, &client_tx, stratum, ref_ip, now_ntp, now_ntp);
    let _ = send_to(client.server, &reply, ip, port);
}

fn recv(fd: i64, buf: &mut [u8]) -> Option<(usize, [u8; 4], u16)> {
    if fd < 0 {
        return None;
    }
    let mut addr = [0u8; 8];
    let n = sys(
        UDP_RECV,
        fd as u64,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        addr.as_mut_ptr() as u64,
        1,
        0,
    );
    if n <= 0 {
        return None;
    }
    let ip = [addr[0], addr[1], addr[2], addr[3]];
    let port = u16::from_be_bytes([addr[4], addr[5]]);
    Some((n as usize, ip, port))
}

fn send_to(fd: i64, data: &[u8], ip: [u8; 4], port: u16) -> bool {
    if fd < 0 || data.is_empty() {
        return false;
    }
    let ip_be = u32::from_be_bytes(ip) as u64;
    sys(
        UDP_SEND,
        fd as u64,
        data.as_ptr() as u64,
        data.len() as u64,
        ip_be,
        port as u64,
        0,
    ) == 0
}

fn post_synced(name: &[u8], offset: i64, delay: i64, stratum: u8) {
    let mut buf = [0u8; 80];
    let mut n = push_bytes(&mut buf, 0, b"ntp synced ");
    let take = name.len().min(24);
    n = push_bytes(&mut buf, n, &name[..take]);
    n = push_bytes(&mut buf, n, b" offset_ms ");
    n = push_i64(&mut buf, n, offset);
    n = push_bytes(&mut buf, n, b" delay_ms ");
    n = push_i64(&mut buf, n, delay);
    n = push_bytes(&mut buf, n, b" stratum ");
    n = push_u64(&mut buf, n, stratum as u64);
    log_post(&buf[..n]);
}

fn push_bytes(out: &mut [u8], mut n: usize, bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() && n < out.len() {
        out[n] = bytes[i];
        n += 1;
        i += 1;
    }
    n
}

fn push_u64(out: &mut [u8], n: usize, value: u64) -> usize {
    push_i64(out, n, value as i64)
}

fn push_i64(out: &mut [u8], mut n: usize, value: i64) -> usize {
    if value < 0 && n < out.len() {
        out[n] = b'-';
        n += 1;
    }
    let mut value = value.unsigned_abs();
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    if value == 0 {
        i -= 1;
        tmp[i] = b'0';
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

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    panic_rt::stop(b"ntp", info, panic_rt::Stop::Exit);
}
