//! Resolver and DNS server. Lookup order is local records, block syscall
//! 80, the name blocklist, the cache, then forward.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use dns_cache::DnsCache;
use dns_protocol::{
    choose_upstream_id, normalize_name, reply_question_matches, DnsPacket, QueryType, RData,
    RecordClass, RecordType, ResourceRecord,
};

use crate::syscall::{
    sys, CACHE_PLANT, CONFIG_BLOCKLIST, CONFIG_CACHE_REAP, CONFIG_CACHE_SIZE, CONFIG_PROBE_SECS,
    CONFIG_RECORDS, CONFIG_UPSTREAMS, EAGAIN, EXIT, LOG, LOG_POST, NET_READY, PANEL, RANDOM,
    SET_CACHE_STATS, SET_DNS_LOAD, SET_DNS_TOP, SET_UPSTREAM_HEALTH, TCP_ACCEPT, TCP_LISTEN,
    TCP_RECV, TCP_SEND, TIMER_FREQ, TIMER_TICKS, TIME_MS, UDP_BIND, UDP_RECV, UDP_SEND, YIELD,
};

const UPSTREAM_PORT: u16 = 53535;
const UPSTREAM_WAIT_MS: u64 = 2_000;
/// In-flight forwards. A 50 qps mix is a bit over half upstream, and each
/// one can sit here for `UPSTREAM_WAIT_MS`, so eight slots SERVFAIL almost
/// every new forward while the table is busy. 128 covers that mix with
/// room for a slow resolver. Past this, the query gets SERVFAIL and
/// `FORWARD_FULL` counts it. Local and cached names never take a slot.
const MAX_PENDING: usize = 128;

struct PendingQuery {
    client_id: u16,
    upstream_id: u16,
    client_ip: [u8; 4],
    client_port: u16,
    /// Accepted TCP connection, or `-1` when the client asked over UDP.
    tcp_fd: i64,
    name: String,
    qtype: u16,
    qclass: u16,
    sent_ms: u64,
    upstream_idx: usize,
    walk: crate::health::Walk,
    original: Vec<u8>,
}

#[derive(Clone, Copy)]
struct ProbeSlot {
    ip: [u8; 4],
    sent_ms: u64,
    last_ms: u64,
    in_flight: bool,
}

impl ProbeSlot {
    const fn empty() -> Self {
        Self {
            ip: [0; 4],
            sent_ms: 0,
            last_ms: 0,
            in_flight: false,
        }
    }
}

#[derive(Clone, Copy)]
struct ProbeJob {
    index: usize,
    ip: [u8; 4],
    query: [u8; crate::health::PROBE_LEN],
}

struct Record {
    name: String,
    kind: String,
    value: String,
    ttl: u32,
}

pub fn run() -> ! {
    let dns = udp_bind(53);
    let upstream = udp_bind(UPSTREAM_PORT);
    let tcp = tcp_listen(53);
    if dns < 0 || upstream < 0 {
        let _ = log_line("dns-el0: bind failed");
        panic_rt::note_text(b"dns-el0: bind failed");
        exit(1);
    }
    if tcp < 0 {
        let _ = log_line("dns-el0: tcp listen failed");
        panic_rt::note_text(b"dns-el0: tcp listen failed");
    }
    let cache_size = sys(CONFIG_CACHE_SIZE, 0, 0, 0, 0, 0, 0).clamp(1, 1024) as usize;
    let cache = DnsCache::new(cache_size);
    publish(&cache);
    let mut pending: Vec<PendingQuery> = Vec::new();
    let mut tcp_fd: i64 = -1;
    let mut tcp_buf: Vec<u8> = Vec::new();
    // Socket calls sleep until the NIC has data, so this thread cannot
    // poll the client socket, the upstream socket, and TCP in one loop.
    // Each wait lives on its own thread. The mutex covers the cache and
    // the pending table only. UDP sends run on send_worker, after the
    // lock is dropped, so a forward to a dead resolver cannot stall the
    // client recv loop. Local and cached answers are queued there too
    // and go out before any forward in the same batch.
    let shared = Box::new(Shared {
        cache,
        pending,
        dns,
        upstream,
        tcp,
        tcp_fd,
        tcp_buf,
        traffic: dns_cache::top::Traffic::new(),
        book: version::panel::QueryBook::new(),
        health: crate::health::Health::new(0),
        probes: [ProbeSlot::empty(); crate::health::MAX],
        out_replies: Vec::new(),
        out_forwards: Vec::new(),
        tcp_reply: None,
    });
    unsafe {
        SHARED = Box::into_raw(shared);
    }
    UPSTREAM_FD.store(upstream, Ordering::Release);
    let mut worker = 0;
    while worker < 2 {
        let top = thread_stack(worker);
        let _ = crate::thread::spawn(upstream_worker, top, worker as u64);
        worker += 1;
    }
    let _ = crate::thread::spawn(tcp_worker, thread_stack(2), 0);
    let _ = crate::thread::spawn(send_worker, thread_stack(3), 0);
    let _ = crate::thread::spawn(cache_reaper, thread_stack(4), 0);

    loop {
        let Some((packet, ip, port)) = udp_recv(dns) else {
            yield_now();
            continue;
        };
        let mut batch = Vec::new();
        batch.push((packet, ip, port));
        while batch.len() < 32 {
            let Some(more) = udp_try_recv(dns) else {
                break;
            };
            batch.push(more);
        }
        crate::thread::mutex_lock(&STATE_LOCK);
        unsafe {
            if let Some(shared) = SHARED.as_mut() {
                for (packet, ip, port) in batch {
                    handle_client(
                        &packet,
                        ip,
                        port,
                        &mut shared.cache,
                        &mut shared.pending,
                        &mut shared.out_replies,
                        &mut shared.out_forwards,
                        &mut shared.traffic,
                        &mut shared.health,
                        &mut shared.book,
                    );
                }
                publish(&shared.cache);
                publish_load(shared.pending.len());
                poke_send();
            }
        }
        crate::thread::mutex_unlock(&STATE_LOCK);
        // This thread sends before it blocks in recv again. On one core
        // the send worker does not run while this thread is inside that
        // recv, so a local answer would sit until the next query.
        flush_outbound();
    }
}

struct Shared {
    cache: DnsCache,
    pending: Vec<PendingQuery>,
    dns: i64,
    upstream: i64,
    tcp: i64,
    tcp_fd: i64,
    tcp_buf: Vec<u8>,
    traffic: dns_cache::top::Traffic,
    book: version::panel::QueryBook,
    health: crate::health::Health,
    probes: [ProbeSlot; crate::health::MAX],
    out_replies: Vec<(Vec<u8>, [u8; 4], u16)>,
    out_forwards: Vec<(Vec<u8>, [u8; 4])>,
    /// Finished TCP DNS payload waiting for `tcp_worker` to frame and send.
    tcp_reply: Option<(i64, Vec<u8>)>,
}

static mut SHARED: *mut Shared = core::ptr::null_mut();
static UPSTREAM_FD: AtomicI64 = AtomicI64::new(0);
static STATE_LOCK: AtomicU32 = AtomicU32::new(0);
static SEND_KICK: AtomicU32 = AtomicU32::new(0);
/// One plus the index of the upstream that last answered. Zero means none
/// yet. A non-zero initializer would land in `.data` and the raw image
/// would include the gap out to that section, which does not fit the
/// 512 KiB code window.
static PREFERRED: AtomicU32 = AtomicU32::new(0);
static FAILOVER_KEY: AtomicU32 = AtomicU32::new(0);
static FAILOVER_MS: AtomicU64 = AtomicU64::new(0);
/// Upstream attempts that waited `UPSTREAM_WAIT_MS` and were retired.
/// Published with the pending-table length. Must stay zero-initialized.
static UPSTREAM_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
/// Forwards refused because `pending` was already `MAX_PENDING`.
static FORWARD_FULL: AtomicU64 = AtomicU64::new(0);
/// Client replies `udp_send` would not queue. The bytes are dropped.
static REPLY_DROPS: AtomicU64 = AtomicU64::new(0);
/// Forwards dropped because `out_forwards` was already `MAX_PENDING`.
static FORWARD_DROPS: AtomicU64 = AtomicU64::new(0);

fn thread_stack(index: u64) -> u64 {
    (crate::HEAP_VA + crate::HEAP_SIZE
        - crate::PAGE
        - (index as usize) * (crate::STACK_BYTES + crate::PAGE)) as u64
}

extern "C" fn upstream_worker(_index: u64) {
    loop {
        let fd = UPSTREAM_FD.load(Ordering::Acquire);
        if fd <= 0 {
            yield_now();
            continue;
        }
        let Some(first) = udp_recv(fd) else {
            yield_now();
            continue;
        };
        let mut batch = Vec::new();
        batch.push(first);
        while batch.len() < 32 {
            let Some(more) = udp_try_recv(fd) else {
                break;
            };
            batch.push(more);
        }
        crate::thread::mutex_lock(&STATE_LOCK);
        unsafe {
            if let Some(shared) = SHARED.as_mut() {
                for (packet, ip, port) in batch {
                    take_upstream(
                        &packet,
                        ip,
                        port,
                        &mut shared.cache,
                        &mut shared.pending,
                        &mut shared.health,
                        &mut shared.probes,
                        &mut shared.out_replies,
                        &mut shared.tcp_reply,
                        &mut shared.book,
                    );
                }
                publish(&shared.cache);
                publish_load(shared.pending.len());
                poke_send();
            }
        }
        crate::thread::mutex_unlock(&STATE_LOCK);
        flush_outbound();
    }
}

/// Send queued replies and forwards. The thread that queued them calls
/// this after dropping the state lock, so a one-core guest does not leave
/// the answer waiting on another thread. `send_worker` does the same for
/// anything that is still queued when this thread has gone back to recv.
fn flush_outbound() {
    let mut replies = Vec::new();
    let mut forwards = Vec::new();
    let mut dns = -1i64;
    let mut upstream = -1i64;
    let mut pending = 0usize;
    crate::thread::mutex_lock(&STATE_LOCK);
    unsafe {
        if let Some(shared) = SHARED.as_mut() {
            core::mem::swap(&mut replies, &mut shared.out_replies);
            core::mem::swap(&mut forwards, &mut shared.out_forwards);
            dns = shared.dns;
            upstream = shared.upstream;
            pending = shared.pending.len();
        }
    }
    crate::thread::mutex_unlock(&STATE_LOCK);
    for (bytes, ip, port) in replies {
        if !udp_send(dns, &bytes, ip, port) {
            REPLY_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }
    for (bytes, ip) in forwards {
        if !udp_send(upstream, &bytes, ip, 53) {
            note_busy(ip);
        }
    }
    publish_load(pending);
}

extern "C" fn send_worker(_index: u64) {
    loop {
        crate::thread::mutex_lock(&STATE_LOCK);
        let seen = SEND_KICK.load(Ordering::Acquire);
        let idle = unsafe {
            SHARED
                .as_ref()
                .map(|shared| shared.out_replies.is_empty() && shared.out_forwards.is_empty())
                .unwrap_or(true)
        };
        crate::thread::mutex_unlock(&STATE_LOCK);
        if !idle {
            flush_outbound();
            continue;
        }
        let _ = crate::thread::futex_wait(&SEND_KICK, seen);
    }
}

fn poke_send() {
    SEND_KICK.fetch_add(1, Ordering::Release);
    let _ = crate::thread::futex_wake(&SEND_KICK, 1);
}

extern "C" fn tcp_worker(_index: u64) {
    loop {
        let listen = unsafe { SHARED.as_ref().map(|shared| shared.tcp).unwrap_or(-1) };
        if listen < 0 {
            yield_now();
            continue;
        }
        let accepted = sys(TCP_ACCEPT, listen as u64, 0, 0, 0, 0, 0);
        if accepted < 0 {
            yield_now();
            continue;
        }
        crate::thread::mutex_lock(&STATE_LOCK);
        unsafe {
            if let Some(shared) = SHARED.as_mut() {
                shared.tcp_fd = accepted;
                shared.tcp_buf.clear();
                if shared
                    .tcp_reply
                    .as_ref()
                    .is_some_and(|(fd, _)| *fd != accepted)
                {
                    shared.tcp_reply = None;
                }
            }
        }
        crate::thread::mutex_unlock(&STATE_LOCK);
        serve_tcp(accepted);
    }
}

/// One TCP DNS connection: read a framed query, answer it, close.
/// Recv is non-blocking so a stalled client cannot pin this thread, and
/// UDP lookups keep running on their own sockets.
fn serve_tcp(accepted: i64) {
    let mut last_progress = time_ms();
    let mut waiting_forward = false;
    loop {
        if waiting_forward {
            if let Some(bytes) = take_tcp_reply(accepted) {
                send_tcp(accepted, &bytes);
                finish_tcp(accepted);
                return;
            }
            match tcp_recv_nb(accepted) {
                TcpRead::Closed | TcpRead::Error => {
                    finish_tcp(accepted);
                    return;
                }
                TcpRead::Data(_) | TcpRead::Idle => {}
            }
            if crate::tcp::idle_expired(time_ms(), last_progress, crate::tcp::FORWARD_WAIT_MS) {
                finish_tcp(accepted);
                return;
            }
            yield_now();
            continue;
        }

        let mut step = TcpTake::NeedMore;
        crate::thread::mutex_lock(&STATE_LOCK);
        unsafe {
            if let Some(shared) = SHARED.as_mut() {
                step = take_tcp_query(shared);
            }
        }
        crate::thread::mutex_unlock(&STATE_LOCK);
        flush_outbound();
        match step {
            TcpTake::Reply(bytes) => {
                send_tcp(accepted, &bytes);
                finish_tcp(accepted);
                return;
            }
            TcpTake::Forwarded => {
                waiting_forward = true;
                last_progress = time_ms();
                continue;
            }
            TcpTake::Bad => {
                finish_tcp(accepted);
                return;
            }
            TcpTake::NeedMore => {}
        }

        match tcp_recv_nb(accepted) {
            TcpRead::Data(chunk) => {
                last_progress = time_ms();
                crate::thread::mutex_lock(&STATE_LOCK);
                unsafe {
                    if let Some(shared) = SHARED.as_mut() {
                        if shared.tcp_buf.len().saturating_add(chunk.len())
                            > 2 + crate::tcp::MAX_PAYLOAD
                        {
                            crate::thread::mutex_unlock(&STATE_LOCK);
                            finish_tcp(accepted);
                            return;
                        }
                        shared.tcp_buf.extend_from_slice(&chunk);
                    }
                }
                crate::thread::mutex_unlock(&STATE_LOCK);
            }
            TcpRead::Idle => {
                if crate::tcp::idle_expired(time_ms(), last_progress, crate::tcp::IDLE_MS) {
                    finish_tcp(accepted);
                    return;
                }
                yield_now();
            }
            TcpRead::Closed | TcpRead::Error => {
                finish_tcp(accepted);
                return;
            }
        }
    }
}

enum TcpRead {
    Data(Vec<u8>),
    Idle,
    Closed,
    Error,
}

fn tcp_recv_nb(fd: i64) -> TcpRead {
    let mut tmp = [0u8; 512];
    let n = sys(
        TCP_RECV,
        fd as u64,
        tmp.as_mut_ptr() as u64,
        tmp.len() as u64,
        1,
        0,
        0,
    );
    if n > 0 {
        TcpRead::Data(tmp[..n as usize].to_vec())
    } else if n == 0 {
        TcpRead::Closed
    } else if n == EAGAIN {
        TcpRead::Idle
    } else {
        TcpRead::Error
    }
}

fn take_tcp_reply(fd: i64) -> Option<Vec<u8>> {
    let mut bytes = None;
    crate::thread::mutex_lock(&STATE_LOCK);
    unsafe {
        if let Some(shared) = SHARED.as_mut() {
            if shared
                .tcp_reply
                .as_ref()
                .is_some_and(|(reply_fd, _)| *reply_fd == fd)
            {
                bytes = shared.tcp_reply.take().map(|(_, payload)| payload);
            }
        }
    }
    crate::thread::mutex_unlock(&STATE_LOCK);
    bytes
}

fn finish_tcp(fd: i64) {
    crate::thread::mutex_lock(&STATE_LOCK);
    unsafe {
        if let Some(shared) = SHARED.as_mut() {
            crate::tcp::drop_fd(&mut shared.pending, fd, |item| item.tcp_fd);
            if shared.tcp_fd == fd {
                shared.tcp_fd = -1;
                shared.tcp_buf.clear();
            }
            if shared
                .tcp_reply
                .as_ref()
                .is_some_and(|(reply_fd, _)| *reply_fd == fd)
            {
                shared.tcp_reply = None;
            }
            publish_load(shared.pending.len());
        }
    }
    crate::thread::mutex_unlock(&STATE_LOCK);
    crate::syscall::close_tcp(fd);
}

enum TcpTake {
    NeedMore,
    Reply(Vec<u8>),
    Forwarded,
    Bad,
}

/// Parse one framed query. Immediate answers come back as `Reply`.
/// An uncached name is queued upstream and the caller waits for
/// `tcp_reply`.
fn take_tcp_query(shared: &mut Shared) -> TcpTake {
    match crate::tcp::frame_status(&shared.tcp_buf) {
        crate::tcp::Frame::NeedMore => TcpTake::NeedMore,
        crate::tcp::Frame::Bad => TcpTake::Bad,
        crate::tcp::Frame::Ready { len } => {
            let query = shared.tcp_buf[2..2 + len].to_vec();
            shared.tcp_buf.drain(..2 + len);
            let mut replies = Vec::new();
            let mut forwards = Vec::new();
            let before = shared.pending.len();
            handle_bytes(
                &query,
                [0, 0, 0, 0],
                0,
                shared.tcp_fd,
                &mut shared.cache,
                &mut shared.pending,
                &mut replies,
                &mut forwards,
                false,
                &mut shared.traffic,
                &mut shared.health,
                &mut shared.book,
            );
            publish(&shared.cache);
            if !forwards.is_empty() {
                queue_forwards(&mut shared.out_forwards, forwards);
                poke_send();
            }
            if let Some((bytes, _, _)) = replies.into_iter().next() {
                return TcpTake::Reply(bytes);
            }
            if shared.pending.len() > before
                && shared
                    .pending
                    .last()
                    .is_some_and(|item| item.tcp_fd == shared.tcp_fd)
            {
                return TcpTake::Forwarded;
            }
            TcpTake::NeedMore
        }
    }
}

fn send_tcp(fd: i64, payload: &[u8]) {
    let Some(frame) = crate::tcp::encode_frame(payload) else {
        return;
    };
    let mut off = 0;
    while off < frame.len() {
        let n = sys(
            TCP_SEND,
            fd as u64,
            frame[off..].as_ptr() as u64,
            (frame.len() - off) as u64,
            0,
            0,
            0,
        );
        if n <= 0 {
            break;
        }
        off += n as usize;
    }
}

fn handle_client(
    packet: &[u8],
    ip: [u8; 4],
    port: u16,
    cache: &mut DnsCache,
    pending: &mut Vec<PendingQuery>,
    replies: &mut Vec<(Vec<u8>, [u8; 4], u16)>,
    forwards: &mut Vec<(Vec<u8>, [u8; 4])>,
    traffic: &mut dns_cache::top::Traffic,
    health: &mut crate::health::Health,
    book: &mut version::panel::QueryBook,
) {
    let mut one_reply = Vec::new();
    let mut one_forward = Vec::new();
    handle_bytes(
        packet,
        ip,
        port,
        -1,
        cache,
        pending,
        &mut one_reply,
        &mut one_forward,
        true,
        traffic,
        health,
        book,
    );
    queue_replies(replies, one_reply);
    queue_forwards(forwards, one_forward);
}

fn queue_replies(queue: &mut Vec<(Vec<u8>, [u8; 4], u16)>, more: Vec<(Vec<u8>, [u8; 4], u16)>) {
    for item in more {
        if queue.len() >= 128 {
            break;
        }
        queue.push(item);
    }
}

fn queue_forwards(queue: &mut Vec<(Vec<u8>, [u8; 4])>, more: Vec<(Vec<u8>, [u8; 4])>) {
    for item in more {
        let _ = enqueue_forward(queue, item);
    }
}

fn enqueue_forward(queue: &mut Vec<(Vec<u8>, [u8; 4])>, item: (Vec<u8>, [u8; 4])) -> bool {
    if queue.len() >= MAX_PENDING {
        FORWARD_DROPS.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    queue.push(item);
    true
}

fn mark_retry_sent(item: &mut PendingQuery, id: u16, upstream_idx: usize, now: u64) {
    item.upstream_id = id;
    item.upstream_idx = upstream_idx;
    item.sent_ms = now;
}

fn handle_bytes(
    packet: &[u8],
    ip: [u8; 4],
    port: u16,
    tcp_fd: i64,
    cache: &mut DnsCache,
    pending: &mut Vec<PendingQuery>,
    replies: &mut Vec<(Vec<u8>, [u8; 4], u16)>,
    forwards: &mut Vec<(Vec<u8>, [u8; 4])>,
    remember_client: bool,
    traffic: &mut dns_cache::top::Traffic,
    health: &mut crate::health::Health,
    book: &mut version::panel::QueryBook,
) {
    let query = match DnsPacket::parse(packet) {
        Ok(query) => query,
        Err(_) => {
            book.note(
                time_ms(),
                ip,
                version::panel::Kind::Failed(version::panel::Fail::Formerr),
                remember_client,
            );
            return;
        }
    };
    let now_ms = time_ms();
    if query.header.qr || query.questions.is_empty() {
        return;
    }
    let question = &query.questions[0];
    let name = normalize_name(&question.name);
    let qtype = question.qtype as u16;
    traffic.note(name.as_bytes(), qtype, &ip);
    let qclass = question.qclass as u16;

    if let Some(answer) = lookup_local(&question.name, question.qtype) {
        let mut response = DnsPacket::new(query.header.id);
        response.header.qr = true;
        response.header.aa = true;
        response.header.rd = query.header.rd;
        response.header.ra = true;
        response.questions.push(question.clone());
        response.answers.push(answer);
        if let Ok(bytes) = response.to_bytes() {
            replies.push((bytes, ip, port));
            book.note(
                now_ms,
                ip,
                version::panel::Kind::Answered { nxdomain: false },
                remember_client,
            );
        } else {
            book.note(
                now_ms,
                ip,
                version::panel::Kind::Failed(version::panel::Fail::Other),
                remember_client,
            );
        }
        return;
    }

    // 2 means the configured allow list covers this name. A down, crashed,
    // or still-loading blocker returns 0 and the query is answered normally.
    let decision = block_decision(&name);
    if decision == 1 {
        if let Some(bytes) = sink_response(&query) {
            replies.push((bytes, ip, port));
        }
        book.note(now_ms, ip, version::panel::Kind::Blocked, remember_client);
        return;
    }
    if decision != 2 && blocked(&name) {
        if let Some(bytes) = error_response(&query, 3) {
            replies.push((bytes, ip, port));
        }
        book.note(now_ms, ip, version::panel::Kind::Blocked, remember_client);
        return;
    }

    if let Some(mut cached) = cached_response(cache, &name, qtype, qclass, timer_ticks()) {
        set_id(&mut cached, query.header.id);
        let rcode = if cached.len() >= 4 {
            cached[3] & 0x0f
        } else {
            2
        };
        replies.push((cached, ip, port));
        book.note(
            now_ms,
            ip,
            version::panel::kind_from_rcode(rcode),
            remember_client,
        );
        return;
    }

    let upstreams = load_upstreams();
    health.sync(&upstreams);
    let preferred = PREFERRED.load(Ordering::Relaxed);
    let preferred = if preferred == 0 {
        0
    } else {
        preferred as usize - 1
    };
    let Some(walk) = crate::health::start_walk(health, &upstreams, preferred) else {
        if let Some(bytes) = error_response(&query, 2) {
            replies.push((bytes, ip, port));
        }
        book.note(
            now_ms,
            ip,
            version::panel::Kind::Failed(version::panel::Fail::Servfail),
            remember_client,
        );
        return;
    };
    let Some(dest) = walk.current_ip() else {
        if let Some(bytes) = error_response(&query, 2) {
            replies.push((bytes, ip, port));
        }
        book.note(
            now_ms,
            ip,
            version::panel::Kind::Failed(version::panel::Fail::Servfail),
            remember_client,
        );
        return;
    };
    let can_forward = remember_client || tcp_fd >= 0;
    if !can_forward || !forward_room(pending.len()) {
        if can_forward {
            FORWARD_FULL.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(bytes) = error_response(&query, 2) {
            replies.push((bytes, ip, port));
        }
        book.note(
            now_ms,
            ip,
            version::panel::Kind::Failed(version::panel::Fail::Servfail),
            remember_client,
        );
        return;
    }

    let upstream_id = next_upstream_id(pending);
    let mut forwarded = packet.to_vec();
    set_id(&mut forwarded, upstream_id);
    let upstream_idx = upstreams.iter().position(|ip| *ip == dest).unwrap_or(0);
    pending.push(PendingQuery {
        client_id: query.header.id,
        upstream_id,
        client_ip: ip,
        client_port: port,
        tcp_fd,
        name,
        qtype,
        qclass,
        sent_ms: now_ms,
        upstream_idx,
        walk,
        original: packet.to_vec(),
    });
    forwards.push((forwarded, dest));
}

/// Queue the next try for anything that has waited `UPSTREAM_WAIT_MS`.
/// The send itself happens on `send_worker`. Returns whether anything was
/// queued.
fn retry_expired(
    pending: &mut Vec<PendingQuery>,
    health: &mut crate::health::Health,
    replies: &mut Vec<(Vec<u8>, [u8; 4], u16)>,
    forwards: &mut Vec<(Vec<u8>, [u8; 4])>,
    tcp_reply: &mut Option<(i64, Vec<u8>)>,
    book: &mut version::panel::QueryBook,
) -> bool {
    if pending.is_empty() {
        return false;
    }
    let now = time_ms();
    let mut due = false;
    let mut index = 0;
    while index < pending.len() {
        if now.saturating_sub(pending[index].sent_ms) >= UPSTREAM_WAIT_MS {
            due = true;
            break;
        }
        index += 1;
    }
    if !due {
        return false;
    }
    let upstreams = load_upstreams();
    health.sync(&upstreams);
    let mut queued = false;
    index = 0;
    while index < pending.len() {
        if now.saturating_sub(pending[index].sent_ms) < UPSTREAM_WAIT_MS {
            index += 1;
            continue;
        }
        if forwards.len() >= MAX_PENDING {
            FORWARD_DROPS.fetch_add(1, Ordering::Relaxed);
            index += 1;
            continue;
        }
        let step = pending[index].walk.on_timeout(health, now);
        UPSTREAM_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        if step.log_down {
            note_state(false, step.failed);
        }
        if let Some(dest) = step.next {
            let id = next_upstream_id(pending);
            let mut forwarded = pending[index].original.clone();
            set_id(&mut forwarded, id);
            note_failover(Some(step.failed), dest);
            let upstream_idx = upstreams.iter().position(|ip| *ip == dest).unwrap_or(0);
            if enqueue_forward(forwards, (forwarded, dest)) {
                mark_retry_sent(&mut pending[index], id, upstream_idx, now);
                queued = true;
            }
            index += 1;
        } else {
            let item = pending.remove(index);
            note_exhausted(step.failed);
            book.note(
                now,
                item.client_ip,
                version::panel::Kind::Failed(version::panel::Fail::Servfail),
                item.tcp_fd < 0,
            );
            if let Some(bytes) = servfail_from_query(&item.original) {
                deliver_reply(
                    item.tcp_fd,
                    bytes,
                    item.client_ip,
                    item.client_port,
                    replies,
                    tcp_reply,
                );
                queued = true;
            }
        }
    }
    publish_health(health, &upstreams);
    queued
}

fn take_upstream(
    packet: &[u8],
    from_ip: [u8; 4],
    from_port: u16,
    cache: &mut DnsCache,
    pending: &mut Vec<PendingQuery>,
    health: &mut crate::health::Health,
    probes: &mut [ProbeSlot],
    replies: &mut Vec<(Vec<u8>, [u8; 4], u16)>,
    tcp_reply: &mut Option<(i64, Vec<u8>)>,
    book: &mut version::panel::QueryBook,
) {
    if !crate::health::is_dns_response(packet, from_port) {
        return;
    }
    let id = packet_id(packet);
    if crate::health::is_probe_id(id) {
        let index = crate::health::probe_index(id);
        if index < probes.len() && probes[index].ip == from_ip && probes[index].ip != [0, 0, 0, 0] {
            let ip = probes[index].ip;
            // A late reply still proves the server answered. Clearing
            // in_flight keeps the 2s timer from counting that same probe.
            probes[index].in_flight = false;
            let upstreams = load_upstreams();
            health.sync(&upstreams);
            let change = health.note_success(ip, time_ms());
            if change.log {
                note_state(true, ip);
            }
            if change.changed {
                publish_health(health, &upstreams);
            }
        }
        return;
    }
    let Some(pos) = pending
        .iter()
        .position(|item| item.upstream_id == id && item.walk.current_ip() == Some(from_ip))
    else {
        return;
    };
    let matched = {
        let item = &pending[pos];
        reply_question_matches(packet, &item.name, item.qtype, item.qclass)
    };
    if !matched {
        // A wrong question is dropped. The pending slot stays, so the
        // real reply can still arrive and be cached and returned.
        return;
    }
    let item = pending.remove(pos);
    let upstreams = load_upstreams();
    health.sync(&upstreams);
    if let Some(ip) = item.walk.current_ip() {
        let change = health.note_success(ip, time_ms());
        if change.log {
            note_state(true, ip);
        }
        if change.changed {
            publish_health(health, &upstreams);
        }
    }
    let mut packet = packet.to_vec();
    crate::tcp::restore_client_id(&mut packet, item.client_id);
    remember(cache, &item.name, item.qtype, item.qclass, &packet);
    let remembered = item.upstream_idx as u32 + 1;
    let previous = PREFERRED.swap(remembered, Ordering::Relaxed);
    if previous != remembered {
        if let Some(ip) = load_upstreams().get(item.upstream_idx).copied() {
            post_upstream(b"dns upstream ", ip, b"");
        }
    }
    let rcode = if packet.len() >= 4 {
        packet[3] & 0x0f
    } else {
        2
    };
    book.note(
        time_ms(),
        item.client_ip,
        version::panel::kind_from_rcode(rcode),
        item.tcp_fd < 0,
    );
    deliver_reply(
        item.tcp_fd,
        packet,
        item.client_ip,
        item.client_port,
        replies,
        tcp_reply,
    );
}

fn deliver_reply(
    tcp_fd: i64,
    bytes: Vec<u8>,
    ip: [u8; 4],
    port: u16,
    replies: &mut Vec<(Vec<u8>, [u8; 4], u16)>,
    tcp_reply: &mut Option<(i64, Vec<u8>)>,
) {
    if tcp_fd >= 0 {
        *tcp_reply = Some((tcp_fd, bytes));
        return;
    }
    let mut one = Vec::new();
    one.push((bytes, ip, port));
    queue_replies(replies, one);
}

fn lookup_local(name: &str, qtype: QueryType) -> Option<ResourceRecord> {
    let wanted = normalize_name(name);
    for record in load_records() {
        if normalize_name(&record.name) != wanted {
            continue;
        }
        let type_matches = match (record.kind.as_str(), qtype) {
            ("A", QueryType::A) => true,
            ("AAAA", QueryType::AAAA) => true,
            ("CNAME", QueryType::CNAME) => true,
            ("PTR", QueryType::PTR) => true,
            (_, QueryType::ANY) => true,
            _ => false,
        };
        if !type_matches {
            continue;
        }
        let Some(rdata) = parse_rdata(&record.kind, &record.value) else {
            continue;
        };
        return Some(ResourceRecord {
            name: name.to_string(),
            rtype: match record.kind.as_str() {
                "AAAA" => RecordType::AAAA,
                "CNAME" => RecordType::CNAME,
                "PTR" => RecordType::PTR,
                _ => RecordType::A,
            },
            rclass: RecordClass::IN,
            ttl: record.ttl,
            rdata,
        });
    }
    None
}

fn parse_rdata(kind: &str, value: &str) -> Option<RData> {
    match kind {
        "A" => parse_ip(value).map(RData::A),
        "AAAA" => ipv6::parse_ipv6(value).map(RData::AAAA),
        "CNAME" => Some(RData::CNAME(value.to_string())),
        "PTR" => Some(RData::PTR(value.to_string())),
        _ => None,
    }
}

fn cached_response(
    cache: &mut DnsCache,
    name: &str,
    qtype: u16,
    qclass: u16,
    now: u64,
) -> Option<Vec<u8>> {
    let mut buf = [0u8; 512];
    cache
        .get(name, qtype, qclass, now, &mut buf)
        .map(|n| buf[..n].to_vec())
}

fn remember(cache: &mut DnsCache, name: &str, qtype: u16, qclass: u16, packet: &[u8]) {
    if packet.len() < 12 || packet.len() > 512 || packet[2] & 0x02 != 0 {
        return;
    }
    let rcode = packet[3] & 0x0f;
    if rcode != 0 && rcode != 3 {
        return;
    }
    let ttl = match DnsPacket::parse(packet) {
        Ok(parsed) if !parsed.answers.is_empty() => parsed
            .answers
            .iter()
            .map(|answer| answer.ttl)
            .min()
            .unwrap_or(30)
            .max(1),
        Ok(_) => 30,
        Err(_) => 60,
    };
    let now = timer_ticks();
    let freq = timer_freq().max(1);
    let expiry = now.saturating_add((ttl as u64).saturating_mul(freq));
    let _ = cache.insert(name, qtype, qclass, packet, expiry, now);
}

extern "C" fn cache_reaper(_arg: u64) {
    let mut last_reap = 0u64;
    let mut last_top = 0u64;
    loop {
        let mut queued = false;
        crate::thread::mutex_lock(&STATE_LOCK);
        unsafe {
            if let Some(shared) = SHARED.as_mut() {
                if retry_expired(
                    &mut shared.pending,
                    &mut shared.health,
                    &mut shared.out_replies,
                    &mut shared.out_forwards,
                    &mut shared.tcp_reply,
                    &mut shared.book,
                ) {
                    poke_send();
                    queued = true;
                }
                publish_load(shared.pending.len());
            }
        }
        crate::thread::mutex_unlock(&STATE_LOCK);
        if queued {
            flush_outbound();
        }
        let now_ms = time_ms();
        if last_top == 0 || now_ms.saturating_sub(last_top) >= 200 {
            let mut raw = [0u8; 576];
            let mut book_raw = [0u8; version::panel::BOOK_LEN];
            let mut n = 0;
            let mut book_n = 0;
            let mut jobs = [None; crate::health::MAX];
            crate::thread::mutex_lock(&STATE_LOCK);
            unsafe {
                if let Some(shared) = SHARED.as_mut() {
                    n = shared.traffic.write(now_ms, &mut raw);
                    shared.book.roll(now_ms);
                    book_n = shared.book.write_book(&mut book_raw);
                    plan_probes(shared, now_ms, &mut jobs);
                }
            }
            crate::thread::mutex_unlock(&STATE_LOCK);
            if n > 0 {
                let _ = sys(SET_DNS_TOP, raw.as_ptr() as u64, n as u64, 0, 0, 0, 0);
            }
            if book_n == version::panel::BOOK_LEN {
                let _ = sys(PANEL, 1, book_raw.as_ptr() as u64, book_n as u64, 0, 0, 0);
            }
            let fd = UPSTREAM_FD.load(Ordering::Acquire);
            let mut failed = [false; crate::health::MAX];
            for (index, job) in jobs.iter().enumerate() {
                if let Some(job) = job {
                    if fd <= 0 || !udp_send(fd, &job.query, job.ip, 53) {
                        failed[index] = true;
                    }
                }
            }
            if failed.iter().any(|item| *item) {
                crate::thread::mutex_lock(&STATE_LOCK);
                unsafe {
                    if let Some(shared) = SHARED.as_mut() {
                        clear_unsent(shared, &jobs, &failed);
                    }
                }
                crate::thread::mutex_unlock(&STATE_LOCK);
            }
            last_top = now_ms;
        }
        let planted = sys(CACHE_PLANT, 1, 0, 0, 0, 0, 0);
        if planted > 0 {
            let now = timer_ticks();
            let freq = timer_freq().max(1);
            let expiry = now.saturating_add((planted as u64).saturating_mul(freq));
            crate::thread::mutex_lock(&STATE_LOCK);
            unsafe {
                if let Some(shared) = SHARED.as_mut() {
                    let _ = shared.cache.insert(
                        "reap.invalid",
                        1,
                        1,
                        b"reap-test-record!",
                        expiry,
                        now,
                    );
                    publish(&shared.cache);
                }
            }
            crate::thread::mutex_unlock(&STATE_LOCK);
        }
        let secs = sys(CONFIG_CACHE_REAP, 0, 0, 0, 0, 0, 0).max(1) as u64;
        let now_ms = time_ms();
        if last_reap == 0 || now_ms.saturating_sub(last_reap) >= secs.saturating_mul(1000) {
            let now = timer_ticks();
            crate::thread::mutex_lock(&STATE_LOCK);
            unsafe {
                if let Some(shared) = SHARED.as_mut() {
                    shared.cache.reap(now);
                    publish(&shared.cache);
                }
            }
            crate::thread::mutex_unlock(&STATE_LOCK);
            last_reap = now_ms;
        }
        yield_now();
    }
}

/// Decide which upstreams need a probe. The send itself happens after
/// the DNS lock is released, so a probe cannot stall a client lookup.
fn plan_probes(shared: &mut Shared, now: u64, jobs: &mut [Option<ProbeJob>; crate::health::MAX]) {
    // Probes need a route. Until the interface has an address they only
    // time out and condemn servers that are about to be replaced.
    if sys(NET_READY, 0, 0, 0, 0, 0, 0) == 0 {
        return;
    }
    let secs = sys(CONFIG_PROBE_SECS, 0, 0, 0, 0, 0, 0);
    let interval = if (1..=3_600).contains(&secs) {
        secs as u64 * 1_000
    } else {
        5_000
    };
    let upstreams = load_upstreams();
    shared.health.sync(&upstreams);
    let count = upstreams.len().min(crate::health::MAX);
    let mut i = 0;
    while i < count {
        let ip = upstreams[i];
        if shared.probes[i].ip != ip {
            shared.probes[i] = ProbeSlot {
                ip,
                sent_ms: 0,
                last_ms: 0,
                in_flight: false,
            };
        }
        let timed_out = shared.probes[i].in_flight
            && now.saturating_sub(shared.probes[i].sent_ms) >= UPSTREAM_WAIT_MS;
        if timed_out {
            shared.probes[i].in_flight = false;
            let change = shared.health.note_failure(ip, now);
            if change.log {
                note_state(false, ip);
            }
        }
        let due = shared.probes[i].last_ms == 0
            || now.saturating_sub(shared.probes[i].last_ms) >= interval;
        if due && !shared.probes[i].in_flight {
            shared.probes[i].in_flight = true;
            shared.probes[i].sent_ms = now;
            shared.probes[i].last_ms = now;
            jobs[i] = Some(ProbeJob {
                index: i,
                ip,
                query: crate::health::probe_query(crate::health::probe_id(i)),
            });
        }
        i += 1;
    }
    while i < crate::health::MAX {
        shared.probes[i] = ProbeSlot::empty();
        i += 1;
    }
    publish_health(&shared.health, &upstreams);
}

fn clear_unsent(
    shared: &mut Shared,
    jobs: &[Option<ProbeJob>; crate::health::MAX],
    failed: &[bool; crate::health::MAX],
) {
    let mut i = 0;
    while i < crate::health::MAX {
        if failed[i] {
            if let Some(job) = &jobs[i] {
                if shared.probes[job.index].ip == job.ip {
                    shared.probes[job.index].in_flight = false;
                    shared.probes[job.index].last_ms = 0;
                    note_busy(job.ip);
                }
            }
        }
        i += 1;
    }
}

fn servfail_from_query(original: &[u8]) -> Option<Vec<u8>> {
    let query = DnsPacket::parse(original).ok()?;
    error_response(&query, 2)
}

fn error_response(query: &DnsPacket, rcode: u8) -> Option<Vec<u8>> {
    let mut response = DnsPacket::new(query.header.id);
    response.header.qr = true;
    response.header.rd = query.header.rd;
    response.header.ra = true;
    response.header.rcode = rcode;
    if let Some(question) = query.questions.first() {
        response.questions.push(question.clone());
    }
    response.to_bytes().ok()
}

fn next_upstream_id(pending: &[PendingQuery]) -> u16 {
    choose_upstream_id(
        || random_sample(),
        |id| pending.iter().any(|item| item.upstream_id == id),
    )
}

fn random_sample() -> u16 {
    let mut buf = [0u8; 2];
    let n = sys(
        RANDOM,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    if n == 2 {
        return u16::from_le_bytes(buf);
    }
    let ticks = timer_ticks();
    let ms = time_ms();
    (ticks ^ ms.rotate_left(16) ^ ticks.rotate_left(9)) as u16
}

fn packet_id(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[0], packet[1]])
}

fn set_id(packet: &mut [u8], id: u16) {
    if packet.len() >= 2 {
        let bytes = id.to_be_bytes();
        packet[0] = bytes[0];
        packet[1] = bytes[1];
    }
}

fn block_decision(name: &str) -> i64 {
    if name.is_empty() {
        return 0;
    }
    let rc = sys(80, 3, name.as_ptr() as u64, name.len() as u64, 0, 0, 0);
    if rc < 0 {
        0
    } else {
        rc
    }
}

fn sink_response(query: &DnsPacket) -> Option<Vec<u8>> {
    let question = query.questions.first()?;
    let rdata = match question.qtype {
        QueryType::A => RData::A([0, 0, 0, 0]),
        QueryType::AAAA => RData::AAAA([0; 16]),
        _ => return error_response(query, 3),
    };
    let mut response = DnsPacket::new(query.header.id);
    response.header.qr = true;
    response.header.aa = true;
    response.header.rd = query.header.rd;
    response.header.ra = true;
    response.questions.push(question.clone());
    response.answers.push(ResourceRecord {
        name: question.name.clone(),
        rtype: question.qtype,
        rclass: RecordClass::IN,
        ttl: 60,
        rdata,
    });
    response.to_bytes().ok()
}

fn blocked(name: &str) -> bool {
    let text = match read_config(CONFIG_BLOCKLIST) {
        Some(text) => text,
        None => return false,
    };
    for line in text.lines() {
        if normalize_name(line) == *name {
            return true;
        }
    }
    false
}

fn load_records() -> Vec<Record> {
    let Some(text) = read_config(CONFIG_RECORDS) else {
        return Vec::new();
    };
    parse_record_lines(&text)
}

fn parse_record_lines(text: &str) -> Vec<Record> {
    let mut records = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(kind) = parts.next() else { continue };
        let Some(value) = parts.next() else { continue };
        let ttl = parts
            .next()
            .and_then(|text| text.parse().ok())
            .unwrap_or(300);
        records.push(Record {
            name: name.to_string(),
            kind: kind.to_string(),
            value: value.to_string(),
            ttl,
        });
    }
    records
}

fn load_upstreams() -> Vec<[u8; 4]> {
    let Some(text) = read_config(CONFIG_UPSTREAMS) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for line in text.lines() {
        if let Some(ip) = parse_ip(line) {
            list.push(ip);
        }
    }
    list
}

#[path = "ipv6.rs"]
mod ipv6;

fn parse_ip(text: &str) -> Option<[u8; 4]> {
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

fn read_config(num: u64) -> Option<String> {
    let mut buf = [0u8; 4096];
    let n = sys(num, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n < 0 {
        return None;
    }
    core::str::from_utf8(&buf[..n as usize])
        .ok()
        .map(|text| text.to_string())
}

fn publish(cache: &DnsCache) {
    let stats = cache.stats();
    let words = [
        stats.slots,
        stats.used,
        stats.free,
        stats.hits,
        stats.misses,
        stats.evictions,
        stats.reaped,
        stats.bytes,
    ];
    let mut raw = [0u8; 64];
    let mut index = 0;
    while index < words.len() {
        let bytes = words[index].to_le_bytes();
        let start = index * 8;
        raw[start..start + 8].copy_from_slice(&bytes);
        index += 1;
    }
    let _ = sys(SET_CACHE_STATS, raw.as_ptr() as u64, 0, 0, 0, 0, 0);
}

fn timer_ticks() -> u64 {
    sys(TIMER_TICKS, 0, 0, 0, 0, 0, 0) as u64
}

fn timer_freq() -> u64 {
    sys(TIMER_FREQ, 0, 0, 0, 0, 0, 0) as u64
}

fn udp_bind(port: u16) -> i64 {
    sys(UDP_BIND, port as u64, 0, 0, 0, 0, 0)
}

fn tcp_listen(port: u16) -> i64 {
    sys(TCP_LISTEN, port as u64, 0, 0, 0, 0, 0)
}

fn udp_recv(fd: i64) -> Option<(Vec<u8>, [u8; 4], u16)> {
    udp_recv_mode(fd, false)
}

/// One datagram if the socket already has one. Does not sleep.
fn udp_try_recv(fd: i64) -> Option<(Vec<u8>, [u8; 4], u16)> {
    udp_recv_mode(fd, true)
}

fn udp_recv_mode(fd: i64, try_once: bool) -> Option<(Vec<u8>, [u8; 4], u16)> {
    if fd < 0 {
        return None;
    }
    let mut buf = [0u8; 1500];
    let mut addr = [0u8; 8];
    let n = sys(
        UDP_RECV,
        fd as u64,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        addr.as_mut_ptr() as u64,
        u64::from(try_once),
        0,
    );
    if n <= 0 {
        return None;
    }
    let port = u16::from_be_bytes([addr[4], addr[5]]);
    Some((
        buf[..n as usize].to_vec(),
        [addr[0], addr[1], addr[2], addr[3]],
        port,
    ))
}

fn udp_send(fd: i64, bytes: &[u8], ip: [u8; 4], port: u16) -> bool {
    if fd < 0 || bytes.is_empty() {
        return false;
    }
    let packed = u32::from_be_bytes(ip);
    sys(
        UDP_SEND,
        fd as u64,
        bytes.as_ptr() as u64,
        bytes.len() as u64,
        packed as u64,
        port as u64,
        0,
    ) == 0
}

fn time_ms() -> u64 {
    sys(TIME_MS, 0, 0, 0, 0, 0, 0) as u64
}

fn yield_now() {
    let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
}

fn exit(code: u64) -> ! {
    let _ = sys(EXIT, code, 0, 0, 0, 0, 0);
    loop {}
}

fn note_state(up: bool, ip: [u8; 4]) {
    if up {
        post_upstream(b"dns upstream up ", ip, b"");
    } else {
        post_upstream(b"dns upstream down ", ip, b"");
    }
}

fn forward_room(pending: usize) -> bool {
    pending < MAX_PENDING
}

fn publish_load(pending: usize) {
    let _ = sys(
        SET_DNS_LOAD,
        pending as u64,
        UPSTREAM_TIMEOUTS.load(Ordering::Relaxed),
        FORWARD_FULL.load(Ordering::Relaxed),
        REPLY_DROPS.load(Ordering::Relaxed),
        0,
        0,
    );
}

fn publish_health(health: &crate::health::Health, ips: &[[u8; 4]]) {
    let mut buf = [0u8; 1 + crate::health::MAX * 5];
    let n = health.pack(ips, &mut buf);
    if n == 0 {
        return;
    }
    let _ = sys(
        SET_UPSTREAM_HEALTH,
        buf.as_ptr() as u64,
        n as u64,
        0,
        0,
        0,
        0,
    );
}

fn note_failover(from: Option<[u8; 4]>, to: [u8; 4]) {
    let Some(from) = from else {
        return;
    };
    let key = u32::from_be_bytes(from) ^ u32::from_be_bytes(to).rotate_left(1);
    if !failover_due(key) {
        return;
    }
    let mut buf = [0u8; 80];
    let mut n = 0;
    let head = b"dns upstream timeout ";
    copy_bytes(&mut buf, &mut n, head);
    push_ip(&mut buf, &mut n, from);
    copy_bytes(&mut buf, &mut n, b" -> ");
    push_ip(&mut buf, &mut n, to);
    post_bytes(&buf[..n]);
}

fn note_exhausted(ip: [u8; 4]) {
    let key = u32::from_be_bytes(ip) ^ 0x4558_0000;
    if !failover_due(key) {
        return;
    }
    post_upstream(b"dns upstream exhausted ", ip, b"");
}

fn note_busy(ip: [u8; 4]) {
    let key = u32::from_be_bytes(ip) ^ 0x4255_0000;
    if !failover_due(key) {
        return;
    }
    post_upstream(b"dns upstream busy ", ip, b"");
}

fn failover_due(key: u32) -> bool {
    let now = time_ms();
    let prev = FAILOVER_KEY.load(Ordering::Relaxed);
    let then = FAILOVER_MS.load(Ordering::Relaxed);
    if prev == key && now.saturating_sub(then) < 5_000 {
        return false;
    }
    FAILOVER_KEY.store(key, Ordering::Relaxed);
    FAILOVER_MS.store(now, Ordering::Relaxed);
    true
}

fn post_upstream(prefix: &[u8], ip: [u8; 4], suffix: &[u8]) {
    let mut buf = [0u8; 80];
    let mut n = 0;
    copy_bytes(&mut buf, &mut n, prefix);
    push_ip(&mut buf, &mut n, ip);
    copy_bytes(&mut buf, &mut n, suffix);
    post_bytes(&buf[..n]);
}

fn copy_bytes(buf: &mut [u8], n: &mut usize, bytes: &[u8]) {
    for &byte in bytes {
        if *n >= buf.len() {
            return;
        }
        buf[*n] = byte;
        *n += 1;
    }
}

fn push_ip(buf: &mut [u8], n: &mut usize, ip: [u8; 4]) {
    for (index, octet) in ip.iter().enumerate() {
        if index > 0 {
            copy_bytes(buf, n, b".");
        }
        push_dec(buf, n, *octet as u32);
    }
}

fn push_dec(buf: &mut [u8], n: &mut usize, mut value: u32) {
    let mut tmp = [0u8; 10];
    let mut i = tmp.len();
    if value == 0 {
        copy_bytes(buf, n, b"0");
        return;
    }
    while value > 0 {
        i -= 1;
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    copy_bytes(buf, n, &tmp[i..]);
}

fn post_bytes(bytes: &[u8]) {
    let len = bytes.len().min(80);
    let _ = sys(LOG_POST, bytes.as_ptr() as u64, len as u64, 0, 0, 0, 0);
}

fn log_line(text: &str) -> i64 {
    let bytes = text.as_bytes();
    let len = bytes.len().min(120);
    sys(LOG, bytes.as_ptr() as u64, len as u64, 0, 0, 0, 0)
}

#[cfg(test)]
mod tests {
    use super::forward_room;

    #[test]
    fn forward_table_accepts_until_it_is_full() {
        assert!(forward_room(0));
        assert!(forward_room(super::MAX_PENDING - 1));
        assert!(!forward_room(super::MAX_PENDING));
        assert_eq!(super::MAX_PENDING, 128);
    }

    #[test]
    fn query_names_stay_off_the_shared_log() {
        let src = include_str!("server.rs");
        let live = src.split("#[cfg(test)]").next().unwrap();
        let query_prefix = concat!("dns ", "query ");
        assert!(!live.contains(query_prefix));
        assert!(!live.contains("fn post_query"));
        assert!(live.contains("traffic.note(name.as_bytes(), qtype, &ip)"));
        assert!(live.contains("post_bytes(&buf[..n])"));
        assert!(live.contains("dns upstream timeout "));
    }

    #[test]
    fn tcp_queries_can_forward_and_keep_the_connection() {
        let src = include_str!("server.rs");
        let live = src.split("#[cfg(test)]").next().unwrap();
        assert!(live.contains("let can_forward = remember_client || tcp_fd >= 0;"));
        assert!(live.contains("tcp_fd,"));
        assert!(live.contains("crate::tcp::drop_fd(&mut shared.pending, fd, |item| item.tcp_fd)"));
        assert!(live.contains("crate::tcp::encode_frame(payload)"));
        assert!(live.contains("TcpTake::Forwarded"));
        assert!(!live.contains("if !remember_client || !forward_room"));
    }

    #[test]
    fn local_a_records_parse_strict_ipv4_and_skip_malformed_values() {
        assert_eq!(super::parse_ip("192.0.2.10"), Some([192, 0, 2, 10]));
        assert_eq!(
            super::parse_rdata("A", "192.0.2.10"),
            Some(dns_protocol::RData::A([192, 0, 2, 10]))
        );
        assert_eq!(
            super::parse_rdata("CNAME", "pi4.local"),
            Some(dns_protocol::RData::CNAME("pi4.local".into()))
        );
        for bad in ["1.2.3", "1.2.3.4.5", "999.1.1.1", "not-an-ip", ""] {
            assert!(super::parse_ip(bad).is_none(), "{bad:?}");
            assert!(super::parse_rdata("A", bad).is_none(), "{bad:?}");
        }
        assert!(super::parse_rdata("A", "1.2.3").is_none());
        assert_ne!(
            super::parse_rdata("A", "1.2.3"),
            Some(dns_protocol::RData::A([1, 2, 3, 0]))
        );
        assert_ne!(
            super::parse_rdata("A", "not-an-ip"),
            Some(dns_protocol::RData::A([0, 0, 0, 0]))
        );
    }

    fn pending_query(sent_ms: u64, upstream_id: u16) -> super::PendingQuery {
        let health = crate::health::Health::new(1);
        let walk = crate::health::start_walk(&health, &[[8, 8, 8, 8]], 0).expect("walk");
        super::PendingQuery {
            client_id: 1,
            upstream_id,
            client_ip: [10, 0, 2, 2],
            client_port: 53000,
            tcp_fd: -1,
            name: alloc::string::String::from("example.test"),
            qtype: 1,
            qclass: 1,
            sent_ms,
            upstream_idx: 0,
            walk,
            original: alloc::vec![0, 1, 2, 3],
        }
    }

    #[test]
    fn expired_forwards_beyond_64_all_enqueue_retries() {
        let mut queue = alloc::vec::Vec::new();
        let mut pending = alloc::vec::Vec::new();
        let count = 100usize;
        let mut index = 0usize;
        while index < count {
            pending.push(pending_query(1_000, index as u16 + 1));
            index += 1;
        }
        let before_drops = super::FORWARD_DROPS.load(core::sync::atomic::Ordering::Relaxed);
        index = 0;
        while index < pending.len() {
            let id = 0x1000 + index as u16;
            let packet = pending[index].original.clone();
            assert!(super::enqueue_forward(&mut queue, (packet, [8, 8, 8, 8])));
            super::mark_retry_sent(&mut pending[index], id, 0, 3_000);
            index += 1;
        }
        assert_eq!(queue.len(), count);
        assert!(queue.len() > 64);
        assert_eq!(
            super::FORWARD_DROPS.load(core::sync::atomic::Ordering::Relaxed),
            before_drops
        );
        for (slot, item) in pending.iter().enumerate() {
            assert_eq!(item.upstream_id, 0x1000 + slot as u16);
            assert_eq!(item.sent_ms, 3_000);
        }

        queue.clear();
        index = 0;
        while index < super::MAX_PENDING {
            assert!(super::enqueue_forward(
                &mut queue,
                (alloc::vec![index as u8], [1, 1, 1, 1])
            ));
            index += 1;
        }
        assert_eq!(queue.len(), super::MAX_PENDING);
        let mut leftover = pending_query(1_000, 7);
        let drops_before = super::FORWARD_DROPS.load(core::sync::atomic::Ordering::Relaxed);
        assert!(!super::enqueue_forward(
            &mut queue,
            (alloc::vec![9, 9], [8, 8, 4, 4])
        ));
        if queue.len() < super::MAX_PENDING {
            super::mark_retry_sent(&mut leftover, 99, 1, 5_000);
        }
        assert_eq!(leftover.upstream_id, 7);
        assert_eq!(leftover.sent_ms, 1_000);
        assert_eq!(leftover.upstream_idx, 0);
        assert_eq!(
            super::FORWARD_DROPS.load(core::sync::atomic::Ordering::Relaxed),
            drops_before + 1
        );
        let src = include_str!("server.rs");
        let live = src.split("#[cfg(test)]").next().unwrap();
        assert!(live.contains("if queue.len() >= MAX_PENDING"));
        assert!(!live.contains("if queue.len() >= 64"));
        assert!(live.contains("if enqueue_forward(forwards, (forwarded, dest))"));
        assert!(live.contains("mark_retry_sent(&mut pending[index], id, upstream_idx, now)"));
    }

    #[test]
    fn local_record_dump_larger_than_2048_bytes_parses() {
        let mut dump = alloc::string::String::new();
        let mut index = 0usize;
        while dump.len() <= 2048 {
            dump.push_str(&alloc::format!(
                "h{index:04}.example.test A 192.0.2.1 300\n"
            ));
            index += 1;
        }
        while dump.len() < 4096 {
            let line = alloc::format!("h{index:04}.example.test A 192.0.2.1 300\n");
            if dump.len() + line.len() > 4096 {
                break;
            }
            dump.push_str(&line);
            index += 1;
        }
        assert!(dump.len() > 2048, "len {}", dump.len());
        assert!(dump.len() <= 4096, "len {}", dump.len());
        let records = super::parse_record_lines(&dump);
        assert_eq!(records.len(), index);
        assert_eq!(records[0].name, "h0000.example.test");
        assert_eq!(records[0].kind, "A");
        assert_eq!(records[0].value, "192.0.2.1");
        let last = records.last().unwrap();
        assert_eq!(last.kind, "A");
        assert_eq!(
            super::parse_rdata(&last.kind, &last.value),
            Some(dns_protocol::RData::A([192, 0, 2, 1]))
        );
        let src = include_str!("server.rs");
        let live = src.split("#[cfg(test)]").next().unwrap();
        assert!(live.contains("let mut buf = [0u8; 4096];"));
        assert!(!live.contains("let mut buf = [0u8; 2048];"));
    }
}
