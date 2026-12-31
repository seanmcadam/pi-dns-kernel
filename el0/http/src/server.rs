//! Web UI. Records, upstreams, the blocklist, and the login check go
//! through syscalls, so a change is visible to the DNS task on its next
//! lookup and is saved by the kernel.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use http_server::{listen_port, parse_basic_auth, HttpMethod, HttpRequest, HttpResponse};

#[path = "firmware.rs"]
mod firmware;

const HTTP_WORKERS: usize = crate::WORKERS;
static JOB: [AtomicU32; HTTP_WORKERS] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
static WAITING: [AtomicU32; HTTP_WORKERS] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
/// Port passed to `TCP_LISTEN`. `/status` reports this active value.
/// Zero means unset so the static lives in `.bss`; the getter reports 80.
static ACTIVE_HTTP_PORT: AtomicU16 = AtomicU16::new(0);

use crate::syscall::{
    sys, time_ms, yield_now, AUTH, BLOCK, BLOCK_ABSENT, BOARD, BOOT, CACHE_ENTRIES, CACHE_PLANT,
    CLOCK, CONFIG_ADD, CONFIG_READ, CONFIG_RECORDS, CONFIG_REMOVE, CONFIG_SET_CACHE, CONFIG_WRITE,
    CRASH, CSRF, DEBUG_STATUS, DISPLAY_IO, DISPLAY_SET, EAGAIN, EXIT, HDMI_CONSOLE, HEAP, HTTP_HOLD,
    HTTP_INFO, LOG_FILE, LOG_FILL, LOG_RECENT, LOG_RELOAD, NET_ARM, NET_COUNTERS, NET_EXTRA, PANEL,
    POWER, SD_FILES, SD_STATUS, TCP_ACCEPT, TCP_LISTEN, TCP_RECV, TCP_SEND, TICK_HZ,
    UPSTREAM_HEALTH, UPTIME_SECS, VCLOG_READ, VNC_CTRL, WATCHDOG,
};
#[cfg(lab_halt)]
use crate::syscall::{DEBUG_CRASH, DEBUG_SPIN, FAULT_GUARD, FAULT_TEXT};
#[cfg(first_boot_setup)]
use crate::syscall::SETUP;

fn configured_http_port() -> u16 {
    listen_port(http_info())
}

fn active_http_port() -> u16 {
    match ACTIVE_HTTP_PORT.load(Ordering::Acquire) {
        0 => 80,
        port => listen_port(port),
    }
}

pub fn run() -> ! {
    let port = configured_http_port();
    ACTIVE_HTTP_PORT.store(port, Ordering::Release);
    let listen = sys(TCP_LISTEN, u64::from(port), 0, 0, 0, 0, 0);
    if listen < 0 {
        panic_rt::note_text(b"http listen failed");
        exit(1);
    }
    let mut worker = 0;
    while worker < HTTP_WORKERS {
        let top = (crate::HEAP_VA + crate::HEAP_SIZE
            - crate::PAGE
            - worker * (crate::STACK_BYTES + crate::PAGE)) as u64;
        let _ = crate::thread::spawn(conn_worker, top, worker as u64);
        worker += 1;
    }
    loop {
        let conn = sys(TCP_ACCEPT, listen as u64, 0, 0, 0, 0, 0);
        if conn < 0 {
            yield_now();
            continue;
        }
        if !handoff(conn as u32) {
            serve(conn);
            close_conn(conn);
        }
        yield_now();
    }
}

extern "C" fn conn_worker(index: u64) {
    let slot = index as usize;
    let job = &JOB[slot];
    let waiting = &WAITING[slot];
    loop {
        waiting.store(1, Ordering::Release);
        let value = job.load(Ordering::Acquire);
        if value == 0 {
            let _ = crate::thread::futex_wait(job, 0);
            continue;
        }
        waiting.store(0, Ordering::Release);
        if job
            .compare_exchange(value, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            continue;
        }
        serve((value - 1) as i64);
        close_conn((value - 1) as i64);
    }
}

fn handoff(conn: u32) -> bool {
    let mut index = 0;
    while index < HTTP_WORKERS {
        if WAITING[index]
            .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            JOB[index].store(conn + 1, Ordering::Release);
            let _ = crate::thread::futex_wake(&JOB[index], 1);
            return true;
        }
        index += 1;
    }
    false
}

/// Headers stay inside this until `Authorization` has been checked.
/// A caller that is not logged in cannot make a worker hold a large body.
const HEADER_LIMIT: usize = 4096;

/// Pause after a rejected login, before the 401 is sent. A correct password
/// never reaches this. The wait yields on the kernel timer, so DNS, the NIC,
/// and the other HTTP workers keep running. The listen socket budget already
/// caps how many guesses can be in flight at once.
const FAILED_LOGIN_DELAY_MS: u64 = 250;

fn serve(conn: i64) {
    let mut buf: Vec<u8> = Vec::new();
    let header_len = loop {
        if let Some(mark) = header_mark(&buf) {
            break mark + 4;
        }
        if buf.len() >= HEADER_LIMIT {
            send_response(conn, &HttpResponse::new(400, "Bad Request"));
            return;
        }
        let room = HEADER_LIMIT - buf.len();
        let mut tmp = [0u8; 512];
        let take = room.min(tmp.len());
        let n = recv_some(conn, &mut tmp[..take]);
        if n <= 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n as usize]);
    };
    // Parse the header block only. The body is not copied yet.
    let Ok(mut request) = HttpRequest::parse(&buf[..header_len]) else {
        send_response(conn, &HttpResponse::new(400, "Bad Request"));
        return;
    };
    #[cfg(first_boot_setup)]
    if setup_active() {
        serve_first_boot(conn, request, &buf, header_len);
        return;
    }
    if !check_auth(&request) {
        pause_failed_login();
        send_response(conn, &HttpResponse::unauthorized());
        return;
    }
    let (path, _) = http_server::split_target(&request.path);
    let max = body_max(&request, path);
    let already = buf.len().saturating_sub(header_len);
    let body = if let Some(length) = content_length(&request) {
        if length > max {
            send_response(conn, &oversize_response(path));
            return;
        }
        // One buffer, sized from Content-Length. No geometric doubling
        // and no second copy of the body inside the parser.
        let mut body = Vec::new();
        body.reserve_exact(length);
        let take = already.min(length);
        body.extend_from_slice(&buf[header_len..header_len + take]);
        drop(buf);
        while body.len() < length {
            let mut tmp = [0u8; 512];
            let room = (length - body.len()).min(tmp.len());
            let n = recv_some(conn, &mut tmp[..room]);
            if n <= 0 {
                return;
            }
            body.extend_from_slice(&tmp[..n as usize]);
        }
        body
    } else {
        buf[header_len..].to_vec()
    };
    request.body = body;
    if let Some(name) = log_download(&request) {
        send_log_file(conn, name);
        return;
    }
    let response = handle(&request);
    send_response(conn, &response);
}

fn header_mark(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|mark| mark == b"\r\n\r\n")
}

fn recv_some(conn: i64, dst: &mut [u8]) -> i64 {
    if dst.is_empty() {
        return 0;
    }
    loop {
        let n = sys(
            TCP_RECV,
            conn as u64,
            dst.as_mut_ptr() as u64,
            dst.len() as u64,
            0,
            0,
            0,
        );
        if n == EAGAIN {
            yield_now();
            continue;
        }
        return n;
    }
}

fn content_length(request: &HttpRequest) -> Option<usize> {
    request
        .get_header("Content-Length")
        .and_then(|value| value.parse().ok())
}

/// Body ceiling after the caller is logged in.
///
/// A raw `BLOCK.JSN` upload is [`config::BLOCK_DOC_MAX`]. The larger
/// allowance is only for a percent-encoded form, which is what the
/// paste box submits. An `adlists.list` paste is the same idea on its
/// own route: the raw file is [`config::ADLISTS_TEXT_MAX`], and the form
/// is about three times that.
fn body_max(request: &HttpRequest, path: &str) -> usize {
    if path == "/firmware/chunk" {
        16 * 1024
    } else if path == "/config/file/block" {
        if form_body(request) {
            config::BLOCK_DOC_MAX * 3 + 256
        } else {
            config::BLOCK_DOC_MAX
        }
    } else if path == "/block/import" {
        if form_body(request) {
            config::ADLISTS_TEXT_MAX * 3 + 256
        } else {
            config::ADLISTS_TEXT_MAX
        }
    } else {
        4096
    }
}

fn form_body(request: &HttpRequest) -> bool {
    request.get_header("Content-Type").is_some_and(|value| {
        value
            .to_ascii_lowercase()
            .contains("application/x-www-form-urlencoded")
    })
}

fn oversize_response(path: &str) -> HttpResponse {
    let mut response = HttpResponse::new(400, "Bad Request");
    if path == "/config/file/block" {
        response.set_body(b"block config exceeds 32768 bytes");
    } else if path == "/block/import" {
        let message = alloc::format!("adlists: exceeds {} bytes", config::ADLISTS_TEXT_MAX);
        response.set_body(message.as_bytes());
    } else if path == "/firmware/chunk" {
        response.set_body(b"firmware chunk exceeds 16384 bytes");
    } else {
        response.set_body(b"upload exceeds 4096 bytes");
    }
    response
}

#[cfg(first_boot_setup)]
fn setup_active() -> bool {
    sys(SETUP, 0, 0, 0, 0, 0, 0) == 1
}

#[cfg(first_boot_setup)]
fn serve_first_boot(conn: i64, mut request: HttpRequest, buf: &[u8], header_len: usize) {
    let (path, query) = http_server::split_target(&request.path);
    let wants_html = http_server::wants_html(query, request.get_header("Accept"));
    match config::first_boot::route(true, path, wants_html) {
        config::first_boot::Route::Setup => {
            let body = match read_body(conn, &request, buf, header_len, path) {
                Ok(body) => body,
                Err(response) => {
                    send_response(conn, &response);
                    return;
                }
            };
            request.body = body;
            send_response(conn, &handle_setup(&request));
        }
        config::first_boot::Route::RedirectSetup => {
            let mut response = HttpResponse::new(303, "See Other");
            response.add_header("Location", "/setup");
            response.set_body(b"first-boot setup required");
            send_response(conn, &response);
        }
        _ => {
            let mut response = HttpResponse::new(503, "Service Unavailable");
            response.set_body(b"first-boot setup required");
            send_response(conn, &response);
        }
    }
}

#[cfg(first_boot_setup)]
fn read_body(
    conn: i64,
    request: &HttpRequest,
    buf: &[u8],
    header_len: usize,
    path: &str,
) -> Result<Vec<u8>, HttpResponse> {
    let max = body_max(request, path);
    let already = buf.len().saturating_sub(header_len);
    if let Some(length) = content_length(request) {
        if length > max {
            return Err(oversize_response(path));
        }
        let mut body = Vec::new();
        body.reserve_exact(length);
        let take = already.min(length);
        body.extend_from_slice(&buf[header_len..header_len + take]);
        while body.len() < length {
            let mut tmp = [0u8; 512];
            let room = (length - body.len()).min(tmp.len());
            let n = recv_some(conn, &mut tmp[..room]);
            if n <= 0 {
                return Err(HttpResponse::new(400, "Bad Request"));
            }
            body.extend_from_slice(&tmp[..n as usize]);
        }
        Ok(body)
    } else {
        Ok(buf[header_len..].to_vec())
    }
}

#[cfg(first_boot_setup)]
fn handle_setup(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => setup_page(""),
        HttpMethod::POST => setup_save(request),
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

#[cfg(first_boot_setup)]
fn setup_page(error: &str) -> HttpResponse {
    let error_html = if error.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", html_escape(error))
    };
    let html = format!(
        r#"<!DOCTYPE html>
<html><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>First-boot setup</title>
</head><body>
<h1>First-boot setup</h1>
<p>Enter the one-time setup token from the console, then choose an admin password of at least 8 characters. The password <code>admin</code> is not accepted.</p>
{error_html}
<form method="POST" action="/setup">
<label>token <input name="token"></label>
<label>password <input name="password" type="password"></label>
<button type="submit">Save password</button>
</form>
</body></html>"#
    );
    let mut response = HttpResponse::ok(&html);
    response.add_header("Content-Type", "text/html; charset=utf-8");
    response
}

#[cfg(first_boot_setup)]
fn setup_save(request: &HttpRequest) -> HttpResponse {
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    let Ok((token, password)) = config::first_boot::posted_setup(body) else {
        return setup_fail(400, "malformed form");
    };
    if let Err(err) = config::first_boot::validate_password(&password, token.as_bytes()) {
        return setup_fail(400, err.text());
    }
    let mut err = [0u8; 160];
    let rc = sys(
        SETUP,
        1,
        token.as_ptr() as u64,
        token.len() as u64,
        password.as_ptr() as u64,
        password.len() as u64,
        err.as_mut_ptr() as u64,
    );
    if rc == 0 {
        let mut response = HttpResponse::ok("password set");
        response.add_header("Content-Type", "text/plain; charset=utf-8");
        return response;
    }
    pause_failed_login();
    let message = core::str::from_utf8(&err)
        .unwrap_or("setup token rejected")
        .trim_end_matches('\0')
        .trim();
    let status = if rc == -1 { 403 } else { 400 };
    setup_fail(status, if message.is_empty() { "setup token rejected" } else { message })
}

#[cfg(first_boot_setup)]
fn setup_fail(status: u16, message: &str) -> HttpResponse {
    let text = if status == 403 {
        "Forbidden"
    } else {
        "Bad Request"
    };
    let mut response = HttpResponse::new(status, text);
    response.set_body(message.as_bytes());
    response
}

fn handle(request: &HttpRequest) -> HttpResponse {
    if !check_auth(request) {
        return HttpResponse::unauthorized();
    }
    let (path, query) = http_server::split_target(&request.path);
    #[cfg(first_boot_setup)]
    if path == "/setup" {
        return HttpResponse::not_found();
    }
    if path == "/firmware" || path.starts_with("/firmware/") {
        return firmware::handle(request);
    }
    if path == "/logfiles" || path.starts_with("/logfiles/") {
        return handle_log_files(request, path, query);
    }
    match path {
        "/" => handle_index(),
        "/status" => {
            if http_server::wants_html(query, request.get_header("Accept")) {
                status_html()
            } else {
                status_json()
            }
        }
        "/json/status" => {
            if http_server::wants_html(query, request.get_header("Accept")) {
                status_json_page()
            } else {
                status_json()
            }
        }
        "/vclog" => handle_vclog(),
        "/config" => handle_config(request),
        "/records" => handle_records(request),
        "/records/delete" => handle_record_delete(request),
        "/logs" => handle_logs(),
        "/log-config" => handle_log_config(request),
        "/dns-config" => handle_dns_config(request),
        "/block" => handle_block(request),
        "/block/import" => handle_block_import(request),
        "/display" => handle_display(request),
        "/vnc" => handle_vnc(request),
        "/power" => handle_power(request),
        "/config/file/config" => handle_config_file(request, 0),
        "/config/file/log" => handle_config_file(request, 1),
        "/config/file/block" => handle_block_file(request),
        "/debug/log-fill" => handle_log_fill(request),
        "/debug/hold-close" => handle_hold_close(request),
        "/debug/cache-plant" => handle_cache_plant(request),
        "/debug" => handle_debug(),
        #[cfg(lab_halt)]
        "/debug/spin" => handle_spin(request),
        #[cfg(lab_halt)]
        "/debug/crash/dns" => handle_crash(request, 0, 0),
        #[cfg(lab_halt)]
        "/debug/crash/http" => handle_crash(request, 1, 0),
        #[cfg(lab_halt)]
        "/debug/crash/spin" => handle_crash(request, 2, 0),
        #[cfg(lab_halt)]
        "/debug/crash/log" => handle_crash(request, 3, 0),
        #[cfg(lab_halt)]
        "/debug/crash/telnet" => handle_crash(request, 4, 0),
        #[cfg(lab_halt)]
        "/debug/crash/block" => handle_crash(request, 7, 0),
        #[cfg(lab_halt)]
        "/debug/crash/ntp" => handle_crash(request, 8, 0),
        "/blocklist" => blocklist_json(),
        #[cfg(lab_halt)]
        "/debug/crash/telnet-worker" => handle_crash(request, 4, 1),
        #[cfg(lab_halt)]
        "/debug/fault/guard" => handle_fault(request, FAULT_GUARD),
        #[cfg(lab_halt)]
        "/debug/fault/text" => handle_fault(request, FAULT_TEXT),
        "/debug/crash" => handle_debug_crash(request),
        "/debug/boot" => handle_debug_boot(request),
        "/crash/last" => handle_crash_body(2),
        "/crash/list" => handle_crash_body(3),
        "/crash/clear" => handle_crash_clear(request),
        "/sd" => handle_sd(request, query),
        "/sd/clean" => handle_sd_clean(request),
        _ => HttpResponse::not_found(),
    }
}

fn handle_log_config(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => log_config_page(),
        HttpMethod::POST => {
            let body = core::str::from_utf8(&request.body).unwrap_or("");
            if let Some(response) = csrf_form_denied(body) {
                return response;
            }
            let max = form_value(body, "max_bytes").unwrap_or("");
            let archives = form_value(body, "archives").unwrap_or("");
            let json = format!("{{\"version\":1,\"max_bytes\":{max},\"archives\":{archives}}}");
            store_config(1, &json)
        }
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn log_config_page() -> HttpResponse {
    let current = json_block(&read_config_file(1).unwrap_or_default());
    let token = csrf_token();
    let html = format!(
        r#"<!DOCTYPE html>
<html><body>
<h1>Log configuration</h1>
<p>File <code>LOG.JSN</code>. Schema version 1.</p>
<p>max_bytes 4096..=65536. archives 0..=16. max_bytes * (archives + 1) must be &lt;= 1048576.</p>
<p>Current:</p>
{current}
<form method="POST" action="/log-config">
<input type="hidden" name="csrf" value="{token}">
<label>max_bytes <input name="max_bytes" required></label>
<label>archives <input name="archives" required></label>
<button type="submit">Save</button>
</form>
<p><a href="/config/file/log">Download LOG.JSN</a></p>
<p><a href="/config/file/config">Download CONFIG.JSN</a></p>
</body></html>"#
    );
    html_response(&html)
}

fn handle_dns_config(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => dns_config_page(),
        HttpMethod::POST => {
            let body = core::str::from_utf8(&request.body).unwrap_or("");
            if let Some(response) = csrf_form_denied(body) {
                return response;
            }
            let slots = form_value(body, "cache_size")
                .and_then(|text| text.parse().ok())
                .unwrap_or(0u64);
            let reap = form_value(body, "cache_reap_interval_secs")
                .and_then(|text| text.parse().ok())
                .unwrap_or(0u64);
            let mut err = [0u8; 240];
            let rc = sys(
                CONFIG_SET_CACHE,
                slots,
                reap,
                err.as_mut_ptr() as u64,
                err.len() as u64,
                0,
                0,
            );
            if rc < 0 {
                let end = err.iter().position(|byte| *byte == 0).unwrap_or(err.len());
                let message = core::str::from_utf8(&err[..end]).unwrap_or("rejected");
                return bad_json(message);
            }
            let body = if rc == 1 {
                "{\"status\":\"applied\",\"restart\":true}\n"
            } else {
                "{\"status\":\"applied\",\"restart\":false}\n"
            };
            let mut response = HttpResponse::ok(body);
            response.add_header("Content-Type", "application/json");
            response
        }
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn dns_config_page() -> HttpResponse {
    let current = json_block(&read_config_file(0).unwrap_or_default());
    let token = csrf_token();
    let html = format!(
        r#"<!DOCTYPE html>
<html><body>
<h1>DNS cache</h1>
<p>File <code>CONFIG.JSN</code>, field <code>dns</code>. Schema version 1.</p>
<p>cache_size 1..=1024. Each slot reserves 800 bytes for a 255-byte name and a 512-byte response. 1024 slots reserve 823296 bytes, which fits the DNS task heap.</p>
<p>cache_reap_interval_secs 1..=3600. Default 5. The reaper returns expired slots to the free list. Eviction, when the free list is empty, drops the least recently used live entry.</p>
<p>cache_size is reserved when dns-el0 starts. A change reports restart. The reap interval is read on each pass.</p>
<p>Current:</p>
{current}
<form method="POST" action="/dns-config">
<input type="hidden" name="csrf" value="{token}">
<label>cache_size <input name="cache_size" required></label>
<label>cache_reap_interval_secs <input name="cache_reap_interval_secs" required></label>
<button type="submit">Save</button>
</form>
<p><a href="/config/file/config">Download CONFIG.JSN</a></p>
</body></html>"#
    );
    html_response(&html)
}

fn handle_block(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => block_page(),
        HttpMethod::POST => block_save(request),
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn block_page() -> HttpResponse {
    block_page_notice("")
}

fn block_page_notice(notice: &str) -> HttpResponse {
    let (summary, rows) = block_snapshot();
    let token = csrf_token();
    let loaded = load_block_doc();
    let html = render_block_page(&summary, &rows, &token, &loaded, notice);
    html_response(&html)
}

enum BlockRaw {
    Absent,
    Error,
    Text(String),
}

enum BlockView {
    Absent,
    Unreadable,
    Ready(config::BlockDoc),
}

fn load_block_doc() -> BlockView {
    match read_block_raw() {
        BlockRaw::Absent => BlockView::Absent,
        BlockRaw::Error => BlockView::Unreadable,
        BlockRaw::Text(text) => match config::BlockDoc::from_text(&text) {
            Ok(doc) => BlockView::Ready(doc),
            Err(_) => BlockView::Unreadable,
        },
    }
}

fn read_block_raw() -> BlockRaw {
    let mut buf = Vec::new();
    buf.resize(config::BLOCK_DOC_MAX, 0);
    let n = sys(
        CONFIG_READ,
        2,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    if n == BLOCK_ABSENT {
        return BlockRaw::Absent;
    }
    if n < 0 || n as usize > buf.len() {
        return BlockRaw::Error;
    }
    buf.truncate(n as usize);
    match String::from_utf8(buf) {
        Ok(text) => BlockRaw::Text(text),
        Err(_) => BlockRaw::Error,
    }
}

fn write_block_text(text: &str) -> Result<(), String> {
    let mut err = [0u8; 240];
    let rc = sys(
        CONFIG_WRITE,
        2,
        text.as_ptr() as u64,
        text.len() as u64,
        err.as_mut_ptr() as u64,
        err.len() as u64,
        0,
    );
    if rc < 0 {
        let end = err.iter().position(|byte| *byte == 0).unwrap_or(err.len());
        let message = core::str::from_utf8(&err[..end]).unwrap_or("rejected");
        return Err(message.to_string());
    }
    Ok(())
}

struct Listed {
    url: String,
    entries: u32,
    updated: i64,
    error: String,
}

fn read_block_blob() -> Option<Vec<u8>> {
    let mut buf = alloc::vec![0u8; config::BLOCK_STATS_MAX];
    let n = sys(BLOCK, 4, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    if n < 48 {
        return None;
    }
    buf.truncate(n as usize);
    Some(buf)
}

fn block_snapshot() -> (String, Option<Vec<Listed>>) {
    let Some(buf) = read_block_blob() else {
        return (String::from("<p>Block status unavailable</p>"), None);
    };
    let n = buf.len();
    let state_text = block_state_name(buf[0]);
    let (stage, percent) = block_progress(&buf);
    let state_line = if stage.is_empty() {
        String::from(state_text)
    } else {
        format!("{state_text} {stage} {percent}%")
    };
    let domains = u64::from_le_bytes(buf[8..16].try_into().unwrap_or([0; 8]));
    let blocked = u64::from_le_bytes(buf[16..24].try_into().unwrap_or([0; 8]));
    let used = u64::from_le_bytes(buf[24..32].try_into().unwrap_or([0; 8]));
    let size = u64::from_le_bytes(buf[32..40].try_into().unwrap_or([0; 8]));
    let summary = format!(
        "<p><b>State:</b> {state_line}</p>\n\
         <p><b>Blocked domains:</b> {domains}</p>\n\
         <p><b>Block hits:</b> {blocked}</p>\n\
         <p><b>Memory used:</b> {used} of {size} bytes</p>\n"
    );
    let count = buf[40] as usize;
    if count == 0 {
        return (summary, Some(Vec::new()));
    }
    let mut rows = Vec::new();
    let mut off = 48;
    let mut index = 0;
    while index < count && off + 36 <= n.min(buf.len()) {
        let url_len = buf[off + 12] as usize;
        let err_len = buf[off + 13] as usize;
        let entries = u32::from_le_bytes(buf[off + 16..off + 20].try_into().unwrap_or([0; 4]));
        let updated = i64::from_le_bytes(buf[off + 20..off + 28].try_into().unwrap_or([0; 8]));
        off += 36;
        if off + url_len + err_len > n.min(buf.len()) {
            break;
        }
        let url = core::str::from_utf8(&buf[off..off + url_len])
            .unwrap_or("")
            .to_string();
        off += url_len;
        let error = core::str::from_utf8(&buf[off..off + err_len])
            .unwrap_or("")
            .to_string();
        off += err_len;
        if !url.is_empty() {
            rows.push(Listed {
                url,
                entries,
                updated,
                error,
            });
        }
        index += 1;
    }
    (summary, Some(rows))
}

fn render_block_page(
    summary: &str,
    rows: &Option<Vec<Listed>>,
    token: &str,
    loaded: &BlockView,
    notice: &str,
) -> String {
    let show_stats = rows.as_ref().is_some_and(|items| !items.is_empty());
    let mut html = String::from(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>DNS Blocking</title></head><body>\n\
         <h1>DNS Blocking</h1>\n\
         <p>Downloaded domain block lists. Each list can be turned on or off, noted, removed, or downloaded now.</p>\n\
         <h2>Status</h2>\n",
    );
    html.push_str(summary);
    let (phase, kind, requested) = fetch_slot();
    if phase == 1 || phase == 2 {
        html.push_str("<p><b>Download:</b> ");
        html.push_str(config::block_fetch_word(phase));
        html.push_str("</p>\n");
    }
    html.push_str("<h2>Lists</h2>\n");
    if !notice.is_empty() {
        html.push_str("<p>");
        html.push_str(notice);
        html.push_str("</p>\n");
    }
    match loaded {
        BlockView::Absent => html.push_str(
            "<p>File <code>BLOCK.JSN</code> is not on the card. Schema version 2. \
             Saving a list, importing adlists.list, or the settings below creates the file. \
             CONFIG.JSN is not changed.</p>\n",
        ),
        BlockView::Unreadable => html.push_str(
            "<p>File <code>BLOCK.JSN</code> is on the card but could not be read. \
             It was left unchanged. Upload a valid file to replace it.</p>\n",
        ),
        BlockView::Ready(_) => html.push_str(
            "<p>File <code>BLOCK.JSN</code>. Schema version 2. \
             enabled is 0 or 1. refresh_secs is 3600..=604800. \
             Up to 64 lists. A URL is http or https, the same check the file uses. \
             allow is up to 32 hostnames.</p>\n",
        ),
    }
    if let BlockView::Ready(doc) = loaded {
        html.push_str(&download_all_form(token));
        html.push_str(&list_table(
            doc,
            rows,
            show_stats,
            token,
            phase,
            kind,
            &requested,
        ));
        html.push_str(&settings_form(doc, token));
        html.push_str(&add_form(token));
        html.push_str(&import_form(token));
    } else if matches!(loaded, BlockView::Absent) {
        let doc = config::BlockDoc::empty();
        html.push_str(&download_all_form(token));
        html.push_str(&settings_form(&doc, token));
        html.push_str(&add_form(token));
        html.push_str(&import_form(token));
    }
    html.push_str(
        "<h2>Save and restore</h2>\n<p><a href=\"/config/file/block\">Download BLOCK.JSN</a></p>\n",
    );
    html.push_str(&upload_form(token));
    html.push_str("<p><a href=\"/\">Home</a></p>\n</body></html>\n");
    html
}

fn list_table(
    doc: &config::BlockDoc,
    rows: &Option<Vec<Listed>>,
    show_stats: bool,
    token: &str,
    phase: u8,
    kind: u8,
    requested: &str,
) -> String {
    let mut html = String::from("<table border=\"1\">\n<tr><th>URL</th><th>Note</th><th>On</th>");
    if show_stats {
        html.push_str("<th>Entries</th><th>Last update</th><th>Error</th>");
    }
    html.push_str("<th>Fetch</th><th></th></tr>\n");
    for list in &doc.lists {
        let url = html_escape(&list.url);
        let note = html_escape(&list.note);
        let on = if list.enabled { "1" } else { "0" };
        let off = if list.enabled { "0" } else { "1" };
        let fetch = config::block_fetch_label(phase, kind, requested, &list.url, list.enabled);
        html.push_str(&format!("<tr><td>{url}</td><td>"));
        html.push_str(&format!(
            "<form method=\"POST\" action=\"/block\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
             <input type=\"hidden\" name=\"op\" value=\"note\">\
             <input type=\"hidden\" name=\"url\" value=\"{url}\">\
             <input name=\"note\" value=\"{note}\" maxlength=\"80\">\
             <button type=\"submit\">Save note</button></form>"
        ));
        html.push_str("</td><td>");
        html.push_str(&format!(
            "<form method=\"POST\" action=\"/block\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
             <input type=\"hidden\" name=\"op\" value=\"enable\">\
             <input type=\"hidden\" name=\"url\" value=\"{url}\">\
             <select name=\"enabled\"><option value=\"{on}\" selected>{on}</option>\
             <option value=\"{off}\">{off}</option></select>\
             <button type=\"submit\">Save</button></form>"
        ));
        html.push_str("</td>");
        if show_stats {
            html.push_str(&stat_cells(rows, &list.url));
        }
        html.push_str(&format!("<td>{fetch}</td>"));
        html.push_str(&format!(
            "<td><form method=\"POST\" action=\"/block\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
             <input type=\"hidden\" name=\"op\" value=\"fetch\">\
             <input type=\"hidden\" name=\"url\" value=\"{url}\">\
             <button type=\"submit\">Download now</button></form>\
             <form method=\"POST\" action=\"/block\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
             <input type=\"hidden\" name=\"op\" value=\"remove\">\
             <input type=\"hidden\" name=\"url\" value=\"{url}\">\
             <button type=\"submit\">Remove</button></form></td></tr>\n"
        ));
    }
    html.push_str("</table>\n");
    html
}

fn stat_cells(rows: &Option<Vec<Listed>>, url: &str) -> String {
    let Some(rows) = rows else {
        return String::new();
    };
    let Some(row) = rows.iter().find(|row| row.url == url) else {
        return String::from("<td></td><td></td><td></td>");
    };
    let error = html_escape(&row.error);
    format!(
        "<td>{}</td><td>Unix {}</td><td>{}</td>",
        row.entries, row.updated, error
    )
}

fn settings_form(doc: &config::BlockDoc, token: &str) -> String {
    let enabled = if doc.enabled { "1" } else { "0" };
    let other = if doc.enabled { "0" } else { "1" };
    let allow = html_escape(&doc.allow.join("\n"));
    format!(
        "<h2>Settings</h2>\n\
         <form method=\"POST\" action=\"/block\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
         <input type=\"hidden\" name=\"op\" value=\"settings\">\
         <label>enabled <select name=\"enabled\">\
         <option value=\"{enabled}\" selected>{enabled}</option>\
         <option value=\"{other}\">{other}</option></select></label>\
         <label>refresh_secs <input name=\"refresh_secs\" value=\"{}\"></label>\
         <label>allow, one hostname per line <textarea name=\"allow\">{allow}</textarea></label>\
         <button type=\"submit\">Save settings</button></form>\n",
        doc.refresh_secs
    )
}

fn download_all_form(token: &str) -> String {
    format!(
        "<h2>Download</h2>\n\
         <p>Download now fetches the lists that are on. It does not change <code>BLOCK.JSN</code>.</p>\n\
         <form method=\"POST\" action=\"/block\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
         <input type=\"hidden\" name=\"op\" value=\"fetch\">\
         <button type=\"submit\">Download now</button></form>\n"
    )
}

fn add_form(token: &str) -> String {
    format!(
        "<h2>Add a list</h2>\n\
         <form method=\"POST\" action=\"/block\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
         <input type=\"hidden\" name=\"op\" value=\"add\">\
         <label>url <input name=\"url\" size=\"80\"></label>\
         <label>note <input name=\"note\" maxlength=\"80\"></label>\
         <label>enabled <select name=\"enabled\"><option value=\"1\" selected>1</option>\
         <option value=\"0\">0</option></select></label>\
         <button type=\"submit\">Add</button></form>\n"
    )
}

fn import_form(token: &str) -> String {
    format!(
        "<h2>Import adlists.list</h2>\n\
         <p>Paste Pi-hole's <code>adlists.list</code>. One URL per line. \
         Spaces and tabs around a line are removed, and a CR at the end of a line is removed. \
         A leading UTF-8 BOM is ignored. A blank line is skipped. \
         A line that then starts with # is a comment and is skipped, \
         including a list the file has turned off with a hash. \
         Every other line must be an http or https URL, the same check <code>BLOCK.JSN</code> uses. \
         A line that fails that check rejects the paste, and <code>BLOCK.JSN</code> is left unchanged. \
         A URL already stored stays on its row, with the same note and enabled flag. \
         A URL repeated in the paste is stored once. \
         A new URL is appended, enabled, with an empty note. \
         The master enabled flag, refresh_secs, and allow stay as they are. \
         The file holds at most 64 lists. The paste holds at most {} bytes. \
         A paste that would pass 64 lists writes nothing.</p>\n\
         <form method=\"POST\" action=\"/block/import\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
         <label>adlists.list <textarea name=\"adlists\"></textarea></label>\
         <button type=\"submit\">Import</button></form>\n\
         <p>A raw body with <code>Content-Type: text/plain</code> and header \
         <code>X-CSRF</code> uses the same token.</p>\n",
        config::ADLISTS_TEXT_MAX
    )
}

fn upload_form(token: &str) -> String {
    format!(
        "<form method=\"POST\" action=\"/config/file/block\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
         <label>Paste BLOCK.JSN <textarea name=\"json\"></textarea></label>\
         <button type=\"submit\">Upload</button></form>\n\
         <p>A raw JSON body with header <code>X-CSRF</code> uses the same token.</p>\n"
    )
}

fn block_save(request: &HttpRequest) -> HttpResponse {
    let Ok(body) = core::str::from_utf8(&request.body) else {
        return bad_request("malformed form");
    };
    let token = csrf_token();
    if !config::csrf_matches(&token, body) {
        return csrf_rejected();
    }
    if let Some(response) = block_fetch(body) {
        return response;
    }
    let loaded = load_block_doc();
    let doc = match loaded {
        BlockView::Unreadable => {
            return bad_request("BLOCK.JSN could not be read and was left unchanged");
        }
        BlockView::Absent => config::BlockDoc::empty(),
        BlockView::Ready(doc) => doc,
    };
    let edit = match block_edit(body) {
        Ok(edit) => edit,
        Err(message) => return bad_request(&message),
    };
    let next = match config::apply_block_edit(&doc, edit) {
        Ok(next) => next,
        Err(err) => return bad_request(&err.text()),
    };
    let pretty = match next.render() {
        Ok(text) => text,
        Err(err) => return bad_request(&err.text()),
    };
    if let Err(message) = write_block_text(&pretty) {
        return bad_request(&message);
    }
    block_page()
}

fn handle_block_import(request: &HttpRequest) -> HttpResponse {
    if !matches!(request.method, HttpMethod::POST) {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let Ok(body) = core::str::from_utf8(&request.body) else {
        return bad_request("malformed form");
    };
    let token = csrf_token();
    let text = if import_is_form(request, body) {
        if !config::csrf_matches(&token, body) {
            return csrf_rejected();
        }
        match config::posted_adlists(body) {
            Ok(text) => text,
            Err(err) => return bad_request(&err.text()),
        }
    } else if !config::csrf_header_matches(&token, request.get_header("X-CSRF")) {
        return csrf_rejected();
    } else {
        body.to_string()
    };
    let doc = match load_block_doc() {
        BlockView::Unreadable => {
            return bad_request("BLOCK.JSN could not be read and was left unchanged");
        }
        BlockView::Absent => config::BlockDoc::empty(),
        BlockView::Ready(doc) => doc,
    };
    let imported = match config::import_adlists(&doc, &text) {
        Ok(imported) => imported,
        Err(err) => return bad_request(&err.text()),
    };
    if imported.added > 0 {
        let pretty = match imported.doc.render() {
            Ok(text) => text,
            Err(err) => return bad_request(&err.text()),
        };
        if let Err(message) = write_block_text(&pretty) {
            return bad_request(&message);
        }
    }
    block_page_notice(&import_notice(&imported))
}

fn import_is_form(request: &HttpRequest, body: &str) -> bool {
    if form_body(request) {
        return true;
    }
    let kind = request
        .get_header("Content-Type")
        .unwrap_or("")
        .to_ascii_lowercase();
    if kind.contains("text/plain") || kind.contains("application/octet-stream") {
        return false;
    }
    config::form_value(body, "adlists").is_some()
}

fn import_notice(imported: &config::AdlistImport) -> String {
    let lists = if imported.added == 1 { "list" } else { "lists" };
    let lines = if imported.repeated == 1 {
        "line"
    } else {
        "lines"
    };
    alloc::format!(
        "Import added {} {lists}. {} already stored. {} repeated {lines} kept once.",
        imported.added,
        imported.already,
        imported.repeated,
    )
}

/// `op=fetch` queues a download and does not write `BLOCK.JSN`.
/// `None` means this post is one of the saved edits.
fn block_fetch(body: &str) -> Option<HttpResponse> {
    let ask = match config::parse_download_ask(body) {
        Ok(Some(ask)) => ask,
        Ok(None) => return None,
        Err(err) => return Some(bad_request(&err.text())),
    };
    Some(queue_download(ask))
}

fn queue_download(ask: config::DownloadAsk) -> HttpResponse {
    let doc = match load_block_doc() {
        BlockView::Unreadable => {
            return bad_request("BLOCK.JSN could not be read and was left unchanged");
        }
        BlockView::Absent => config::BlockDoc::empty(),
        BlockView::Ready(doc) => doc,
    };
    if let Err(err) = config::accept_download(&doc, &ask) {
        return bad_request(&err.text());
    }
    let (kind, url) = match &ask {
        config::DownloadAsk::All => (0u64, ""),
        config::DownloadAsk::One(url) => (1u64, url.as_str()),
    };
    // Block op 19. The block task fetches. This returns before that starts.
    let rc = sys(
        BLOCK,
        19,
        kind,
        url.as_ptr() as u64,
        url.len() as u64,
        0,
        0,
    );
    match rc {
        0 => block_page_notice("Download queued."),
        1 => block_page_notice("A download is already running."),
        _ => bad_request("download was rejected"),
    }
}

/// Block op 22. Phase, kind, and the URL of a one-list request.
fn fetch_slot() -> (u8, u8, String) {
    let mut buf = [0u8; 164];
    let n = sys(
        BLOCK,
        22,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    if n < 4 {
        return (0, 0, String::new());
    }
    let n = n as usize;
    let phase = buf[0];
    let kind = buf[1];
    let ul = (buf[2] as usize).min(160);
    if 4 + ul > n.min(buf.len()) {
        return (0, 0, String::new());
    }
    let url = core::str::from_utf8(&buf[4..4 + ul])
        .unwrap_or("")
        .to_string();
    (phase, kind, url)
}

fn block_edit(body: &str) -> Result<config::BlockEdit, String> {
    match form_value(body, "op").unwrap_or("") {
        "settings" => Ok(config::BlockEdit::Settings {
            enabled: form_flag(body, "enabled")?,
            refresh_secs: form_number(body, "refresh_secs")?,
            allow: split_allow(&form_decoded(body, "allow")?),
        }),
        "add" => Ok(config::BlockEdit::Add {
            url: form_decoded(body, "url")?,
            note: form_decoded(body, "note")?,
            enabled: match form_value(body, "enabled") {
                Some(_) => form_flag(body, "enabled")?,
                None => true,
            },
        }),
        "remove" => Ok(config::BlockEdit::Remove {
            url: form_decoded(body, "url")?,
        }),
        "note" => Ok(config::BlockEdit::Note {
            url: form_decoded(body, "url")?,
            note: form_decoded(body, "note")?,
        }),
        "enable" => Ok(config::BlockEdit::ListEnabled {
            url: form_decoded(body, "url")?,
            enabled: form_flag(body, "enabled")?,
        }),
        _ => Err(String::from("op")),
    }
}

fn form_decoded(body: &str, key: &str) -> Result<String, String> {
    let raw = form_value(body, key).unwrap_or("");
    config::decode_form_value(raw).map_err(|err| err.text())
}

fn form_flag(body: &str, key: &str) -> Result<bool, String> {
    match form_value(body, key).unwrap_or("") {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(alloc::format!("{key} out of bounds")),
    }
}

fn form_number(body: &str, key: &str) -> Result<u64, String> {
    form_value(body, key)
        .unwrap_or("")
        .parse()
        .map_err(|_| alloc::format!("{key} out of bounds"))
}

fn split_allow(text: &str) -> Vec<String> {
    text.split(|ch: char| ch == '\n' || ch == '\r' || ch == ',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn csrf_rejected() -> HttpResponse {
    let mut response = HttpResponse::new(403, "Forbidden");
    response.set_body(b"csrf");
    response
}

pub(super) fn csrf_form_denied(body: &str) -> Option<HttpResponse> {
    if config::csrf_matches(&csrf_token(), body) {
        None
    } else {
        Some(csrf_rejected())
    }
}

pub(super) fn csrf_header_denied(request: &HttpRequest) -> Option<HttpResponse> {
    if config::csrf_header_matches(&csrf_token(), request.get_header("X-CSRF")) {
        None
    } else {
        Some(csrf_rejected())
    }
}

fn handle_block_file(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => block_download(),
        HttpMethod::POST | HttpMethod::PUT => block_upload(request),
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn block_download() -> HttpResponse {
    match read_block_raw() {
        BlockRaw::Absent => {
            let mut response = HttpResponse::new(404, "Not Found");
            response.set_body(b"BLOCK.JSN is not on the card\n");
            response.add_header("Content-Type", "text/plain; charset=utf-8");
            response
        }
        BlockRaw::Error => {
            let mut response = HttpResponse::new(500, "Internal Server Error");
            response.set_body(b"BLOCK.JSN could not be read\n");
            response.add_header("Content-Type", "text/plain; charset=utf-8");
            response
        }
        BlockRaw::Text(text) => {
            let mut response = HttpResponse::ok(&text);
            response.add_header("Content-Type", "application/json");
            response.add_header("Content-Disposition", "attachment; filename=\"BLOCK.JSN\"");
            response
        }
    }
}

fn block_upload(request: &HttpRequest) -> HttpResponse {
    let Ok(body) = core::str::from_utf8(&request.body) else {
        return bad_request("malformed json");
    };
    let token = csrf_token();
    let text = if block_body_is_json(request, body) {
        if !config::csrf_header_matches(&token, request.get_header("X-CSRF")) {
            return csrf_rejected();
        }
        body.to_string()
    } else if !config::csrf_matches(&token, body) {
        return csrf_rejected();
    } else {
        match config::posted_json_max(body, config::BLOCK_DOC_MAX) {
            Ok(text) => text,
            Err(err) => return bad_request(&err.text()),
        }
    };
    if let Err(message) = write_block_text(&text) {
        return bad_request(&message);
    }
    block_page()
}

fn block_body_is_json(request: &HttpRequest, body: &str) -> bool {
    if request
        .get_header("Content-Type")
        .is_some_and(|value| value.to_ascii_lowercase().contains("application/json"))
    {
        return true;
    }
    body.trim_start().starts_with('{')
}

fn handle_display(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => display_page(),
        HttpMethod::POST => {
            let body = core::str::from_utf8(&request.body).unwrap_or("");
            if let Some(response) = csrf_form_denied(body) {
                return response;
            }
            let vnc = form_value(body, "vnc")
                .and_then(|text| text.parse().ok())
                .unwrap_or(2u64);
            let port = form_value(body, "vnc_port")
                .and_then(|text| text.parse().ok())
                .unwrap_or(0u64);
            let password = form_value(body, "vnc_password").unwrap_or("");
            let hdmi = form_value(body, "hdmi")
                .and_then(|text| text.parse().ok())
                .unwrap_or(2u64);
            let mut raw = [0u8; 8];
            let n = password.len().min(raw.len());
            raw[..n].copy_from_slice(&password.as_bytes()[..n]);
            let pass_len = if password.len() > 8 {
                9
            } else {
                password.len() as u64
            };
            let mut err = [0u8; 160];
            let rc = sys(
                DISPLAY_SET,
                vnc,
                port,
                raw.as_ptr() as u64,
                pass_len,
                hdmi,
                err.as_mut_ptr() as u64,
            );
            if rc < 0 {
                let end = err.iter().position(|byte| *byte == 0).unwrap_or(err.len());
                let message = core::str::from_utf8(&err[..end]).unwrap_or("rejected");
                return bad_json(message);
            }
            let present = sys(DISPLAY_IO, 7, 0, 0, 0, 0, 0);
            let hdmi_state = if present == 1 {
                "queued"
            } else {
                "unavailable"
            };
            let body = format!(
                "{{\"status\":\"applied\",\"vnc\":\"queued\",\"hdmi\":\"{hdmi_state}\"}}\n"
            );
            let mut response = HttpResponse::ok(&body);
            response.add_header("Content-Type", "application/json");
            response
        }
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn handle_vnc(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let op = match form_value(body, "action") {
        Some("start") => 1,
        Some("stop") => 2,
        _ => return bad_request("action must be start or stop"),
    };
    if sys(VNC_CTRL, op, 0, 0, 0, 0, 0) < 0 {
        return bad_request("VNC request was rejected");
    }
    handle_index()
}

fn handle_power(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let action = form_value(body, "action").unwrap_or("");
    let confirm = form_value(body, "confirm").unwrap_or("");
    let op = if action == "shutdown" && confirm == "shutdown" {
        1
    } else if action == "reboot" && confirm == "reboot" {
        2
    } else {
        return bad_request("Confirmation required");
    };
    let rc = sys(POWER, op, 0, 0, 0, 0, 0);
    if rc < 0 {
        return bad_request("Power request was rejected");
    }
    if rc == 1 {
        return html_ok("A power change is already requested.");
    }
    let word = if op == 1 { "Shutdown" } else { "Reboot" };
    html_ok(&format!("{word} requested."))
}

pub(super) fn bad_request(message: &str) -> HttpResponse {
    let mut response = HttpResponse::new(400, "Bad Request");
    response.set_body(message.as_bytes());
    response
}

fn vnc_block(token: &str) -> String {
    let state = sys(VNC_CTRL, 0, 0, 0, 0, 0, 0);
    let (word, button) = match state {
        1 => (
            "running",
            format!(
                "<form method=\"POST\" action=\"/vnc\"><input type=\"hidden\" name=\"csrf\" value=\"{token}\"><button type=\"submit\" name=\"action\" value=\"stop\">Stop</button></form>"
            ),
        ),
        2 => (
            "starting",
            String::from("<button type=\"button\" disabled>Starting</button>"),
        ),
        3 => (
            "stopping",
            String::from("<button type=\"button\" disabled>Stopping</button>"),
        ),
        4 => (
            "failed",
            format!(
                "<form method=\"POST\" action=\"/vnc\"><input type=\"hidden\" name=\"csrf\" value=\"{token}\"><p>The VNC process failed.</p><button type=\"submit\" name=\"action\" value=\"start\">Start</button></form>"
            ),
        ),
        _ => (
            "off",
            format!(
                "<form method=\"POST\" action=\"/vnc\"><input type=\"hidden\" name=\"csrf\" value=\"{token}\"><button type=\"submit\" name=\"action\" value=\"start\">Start</button></form>"
            ),
        ),
    };
    format!("<h2>VNC</h2><p>VNC process: {word}</p>{button}")
}

fn power_block(token: &str) -> String {
    let state = sys(POWER, 0, 0, 0, 0, 0, 0);
    let banner = match state {
        1 => "<p>Shutdown requested.</p>",
        2 => "<p>Reboot requested.</p>",
        3 => "<p>Shutdown failed on this board. The machine is still running.</p>",
        4 => "<p>Reboot failed on this board. The machine is still running.</p>",
        _ => "",
    };
    let forms = if state == 1 || state == 2 {
        String::new()
    } else {
        format!(
            "<form method=\"POST\" action=\"/power\" onsubmit=\"return confirm('Shut down this DNS server?');\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<label><input type=\"checkbox\" name=\"confirm\" value=\"shutdown\" required> Confirm shutdown</label>\
<button type=\"submit\" name=\"action\" value=\"shutdown\">Shutdown</button></form>\
<form method=\"POST\" action=\"/power\" onsubmit=\"return confirm('Reboot this DNS server?');\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<label><input type=\"checkbox\" name=\"confirm\" value=\"reboot\" required> Confirm reboot</label>\
<button type=\"submit\" name=\"action\" value=\"reboot\">Reboot</button></form>"
        )
    };
    format!(
        "<h2>Power</h2><p>Shutdown and reboot act on this machine. They do not affect the computer showing this page.</p>{banner}{forms}"
    )
}

fn display_page() -> HttpResponse {
    let current = json_block(&read_config_file(0).unwrap_or_default());
    let token = csrf_token();
    let present = sys(DISPLAY_IO, 7, 0, 0, 0, 0, 0);
    let vnc_block = vnc_block(&token);
    let hdmi = if present == 1 {
        "this board has an HDMI process"
    } else {
        "this board has no HDMI process"
    };
    let html = format!(
        r#"<!DOCTYPE html>
<html><body>
<h1>Display</h1>
<p>VNC is an EL0 RFB 3.8 server. It is off until this form enables it. Default port 5900, bounds 1..=65535. Password 0..=8 printable bytes; empty means no authentication. The console is 640 by 480.</p>
<p>HDMI is a separate process on Pi 4 and Pi 5. {hdmi}. vnc and hdmi are 0 or 1.</p>
{vnc_block}
<p>Current:</p>
{current}
<form method="POST" action="/display">
<input type="hidden" name="csrf" value="{token}">
<label>vnc <input name="vnc" required></label>
<label>vnc_port <input name="vnc_port" required></label>
<label>vnc_password <input name="vnc_password"></label>
<label>hdmi <input name="hdmi" required></label>
<button type="submit">Save</button>
</form>
<p><a href="/debug">Supervisor</a></p>
</body></html>"#
    );
    html_response(&html)
}

fn handle_cache_plant(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let ttl = form_value(body, "ttl")
        .and_then(|text| text.parse().ok())
        .unwrap_or(0u64);
    if ttl == 0 || ttl > 5 {
        return bad_json("ttl out of bounds");
    }
    let rc = sys(CACHE_PLANT, 0, ttl, 0, 0, 0, 0);
    if rc < 0 {
        return bad_json("plant rejected");
    }
    let mut response = HttpResponse::ok("planted\n");
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn handle_config_file(request: &HttpRequest, which: u64) -> HttpResponse {
    match request.method {
        HttpMethod::GET => {
            let Some(text) = read_config_file(which) else {
                return HttpResponse::internal_error();
            };
            let mut response = HttpResponse::ok(&text);
            response.add_header("Content-Type", "application/json");
            response
        }
        HttpMethod::POST | HttpMethod::PUT => {
            if let Some(response) = csrf_header_denied(request) {
                return response;
            }
            let Ok(text) = core::str::from_utf8(&request.body) else {
                return bad_json("malformed json");
            };
            store_config(which, text)
        }
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn handle_hold_close(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let op = match form_value(body, "confirm") {
        Some("hold") => 1,
        Some("release") => 0,
        _ => return bad_request("confirm=hold required\n"),
    };
    let rc = sys(HTTP_HOLD, op, 0, 0, 0, 0, 0);
    if rc < 0 {
        return HttpResponse::internal_error();
    }
    let mut response = HttpResponse::ok(if op == 1 { "holding\n" } else { "released\n" });
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn handle_log_fill(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let count = form_value(body, "n")
        .and_then(|text| text.parse().ok())
        .unwrap_or(0u64);
    if count == 0 || count > 200 {
        return bad_json("n out of bounds");
    }
    let _ = sys(LOG_FILL, count, 0, 0, 0, 0, 0);
    let mut response = HttpResponse::ok("filled\n");
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn store_config(which: u64, text: &str) -> HttpResponse {
    let mut err = [0u8; 240];
    let rc = sys(
        CONFIG_WRITE,
        which,
        text.as_ptr() as u64,
        text.len() as u64,
        err.as_mut_ptr() as u64,
        err.len() as u64,
        0,
    );
    if rc < 0 {
        let end = err.iter().position(|byte| *byte == 0).unwrap_or(err.len());
        let message = core::str::from_utf8(&err[..end]).unwrap_or("rejected");
        return bad_json(message);
    }
    let body = if rc == 1 {
        "{\"status\":\"applied\",\"restart\":true}\n"
    } else {
        "{\"status\":\"applied\",\"restart\":false}\n"
    };
    let mut response = HttpResponse::ok(body);
    response.add_header("Content-Type", "application/json");
    response
}

fn bad_json(message: &str) -> HttpResponse {
    let body = format!("{{\"field\":\"{message}\"}}");
    let mut response = HttpResponse::new(400, "Bad Request");
    response.set_body(body.as_bytes());
    response.add_header("Content-Type", "application/json");
    response
}

fn read_config_file(which: u64) -> Option<String> {
    let mut buf = [0u8; 8192];
    let n = sys(
        CONFIG_READ,
        which,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    if n < 0 {
        return None;
    }
    core::str::from_utf8(&buf[..n as usize])
        .ok()
        .map(|text| text.into())
}

fn handle_logs() -> HttpResponse {
    let mut buf = [0u8; 1024];
    let n = sys(
        LOG_RECENT,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    let text = if n > 0 {
        core::str::from_utf8(&buf[..n as usize]).unwrap_or("")
    } else {
        ""
    };
    let mut response = HttpResponse::ok(text);
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn handle_debug_crash(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    if form_value(body, "confirm") != Some("crash") {
        return bad_request("confirm=crash required\n");
    }
    let kind = match form_value(body, "kind").unwrap_or("") {
        "abort" | "data-abort" | "data abort" => 1,
        "panic" => 2,
        "hang" => 3,
        _ => return bad_request("kind must be abort, panic, or hang\n"),
    };
    let rc = sys(CRASH, 0, kind, 0, 0, 0, 0);
    if rc < 0 {
        return HttpResponse::internal_error();
    }
    let mut response = HttpResponse::ok("crashing\n");
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn handle_crash_clear(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    if form_value(body, "confirm") != Some("clear") {
        return bad_request("confirm=clear required\n");
    }
    let rc = sys(CRASH, 4, 0, 0, 0, 0, 0);
    if rc < 0 {
        return bad_request("could not clear crash logs\n");
    }
    html_ok("Crash logs cleared.")
}

fn handle_sd(request: &HttpRequest, query: &str) -> HttpResponse {
    if request.method != HttpMethod::GET {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let text = sd_inventory();
    if sd_wants_json(query, request.get_header("Accept")) {
        sd_json(&text)
    } else {
        sd_html(&text)
    }
}

fn handle_sd_clean(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let mut mask = 0u32;
    let mut oldlog = false;
    let mut other = false;
    for pair in body.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name.trim() != "category" {
            continue;
        }
        match value.trim() {
            "scratch" => {
                mask |= 1;
                other = true;
            }
            "orphan" => {
                mask |= 2;
                other = true;
            }
            "oldlog" => {
                mask |= 4;
                oldlog = true;
            }
            _ => return bad_request("unknown category\n"),
        }
    }
    if mask == 0 {
        return bad_request("category required\n");
    }
    if oldlog && other {
        return bad_request("old log archives need a separate confirmation\n");
    }
    if oldlog {
        if form_value(body, "confirm") != Some("logs") {
            return bad_request("confirm=logs required\n");
        }
    } else if form_value(body, "confirm") != Some("clean") {
        return bad_request("confirm=clean required\n");
    }
    let rc = sys(SD_FILES, 1, mask as u64, 0, 0, 0, 0);
    if rc == -16 {
        let mut response = HttpResponse::new(409, "Conflict");
        response.set_body(b"busy\n");
        return response;
    }
    if rc < 0 {
        return bad_request("could not clean SD files\n");
    }
    html_ok(&format!("Removed {rc} file(s)."))
}

fn sd_wants_json(query: &str, accept: Option<&str>) -> bool {
    if query.split('&').any(|part| part == "format=json") {
        return true;
    }
    match accept {
        Some(accept) => {
            let lower = accept.to_ascii_lowercase();
            lower.contains("application/json") && !lower.contains("text/html")
        }
        None => false,
    }
}

fn sd_inventory() -> String {
    let mut body = String::new();
    let mut off = 0u64;
    let mut chunk = [0u8; 1024];
    loop {
        if body.len() >= 32 * 1024 {
            break;
        }
        let n = sys(
            SD_FILES,
            0,
            chunk.as_mut_ptr() as u64,
            chunk.len() as u64,
            off,
            0,
            0,
        );
        if n <= 0 {
            break;
        }
        let take = (n as usize).min(chunk.len());
        if let Ok(text) = core::str::from_utf8(&chunk[..take]) {
            body.push_str(text);
        }
        off += take as u64;
        if take < chunk.len() {
            break;
        }
    }
    body
}

struct SdRow {
    category: String,
    name: String,
    size: u32,
}

fn sd_parse(text: &str) -> (bool, u32, Vec<SdRow>) {
    let mut busy = false;
    let mut crash = 0u32;
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.split(' ');
        let Some(first) = parts.next() else {
            continue;
        };
        if first == "busy" {
            busy = parts.next() == Some("1");
            continue;
        }
        if first == "crash" {
            let _ = parts.next();
            crash = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            continue;
        }
        let Some(name) = parts.next() else {
            continue;
        };
        let size = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        rows.push(SdRow {
            category: String::from(first),
            name: String::from(name),
            size,
        });
    }
    (busy, crash, rows)
}

fn sd_json(text: &str) -> HttpResponse {
    let (busy, crash, rows) = sd_parse(text);
    let mut files = String::from("[");
    let mut scratch = 0u32;
    let mut orphan = 0u32;
    let mut oldlog = 0u32;
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            files.push(',');
        }
        files.push_str(&format!(
            "{{\"category\":\"{}\",\"name\":\"{}\",\"size\":{}}}",
            row.category, row.name, row.size
        ));
        match row.category.as_str() {
            "scratch" => scratch = scratch.saturating_add(row.size),
            "orphan" => orphan = orphan.saturating_add(row.size),
            "oldlog" => oldlog = oldlog.saturating_add(row.size),
            _ => {}
        }
    }
    files.push(']');
    let body = format!(
        "{{\"busy\":{},\"crash_count\":{},\"files\":{},\"totals\":{{\"scratch\":{},\"orphan\":{},\"oldlog\":{}}}}}\n",
        busy, crash, files, scratch, orphan, oldlog
    );
    let mut response = HttpResponse::ok(&body);
    response.add_header("Content-Type", "application/json; charset=utf-8");
    response
}

fn sd_html(text: &str) -> HttpResponse {
    let (busy, crash, rows) = sd_parse(text);
    let token = csrf_token();
    let banner = if busy {
        "<p><strong>Cleanup is paused</strong> while firmware, the block list, or a network change is writing the card.</p>"
    } else {
        ""
    };
    let mut tables = String::new();
    for (category, title) in [
        ("scratch", "Scratch files"),
        ("orphan", "Orphan block-list caches"),
        ("oldlog", "Old log archives"),
        ("protected", "Protected"),
        ("unknown", "Unknown"),
    ] {
        tables.push_str(&sd_table(category, title, &rows));
    }
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>SD card files</title></head><body>\
<h1>SD card files</h1>\
{banner}\
<p>Crash logs: {crash} file(s) in <code>CRASH/</code>. \
<a href=\"/crash/list\">Crash list</a> · clear them from the <a href=\"/status\">status</a> page \
(<code>POST /crash/clear</code>).</p>\
{tables}\
<h2>Clean scratch and orphan caches</h2>\
<form method=\"POST\" action=\"/sd/clean\" onsubmit=\"return confirm('Delete scratch files and orphan caches?');\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<label><input type=\"checkbox\" name=\"category\" value=\"scratch\" checked> Scratch</label> \
<label><input type=\"checkbox\" name=\"category\" value=\"orphan\" checked> Orphan caches</label><br>\
<label><input type=\"checkbox\" name=\"confirm\" value=\"clean\" required> Confirm clean</label> \
<button type=\"submit\">Clean selected</button>\
</form>\
<h2>Clean old log archives</h2>\
<form method=\"POST\" action=\"/sd/clean\" onsubmit=\"return confirm('Delete log archives above the configured count?');\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<input type=\"hidden\" name=\"category\" value=\"oldlog\">\
<label><input type=\"checkbox\" name=\"confirm\" value=\"logs\" required> Confirm delete old log archives</label> \
<button type=\"submit\">Clean old log archives</button>\
</form>\
<p><a href=\"/\">Home</a></p>\
</body></html>"
    );
    html_response(&html)
}

fn sd_table(category: &str, title: &str, rows: &[SdRow]) -> String {
    let mut total = 0u32;
    let mut body = String::new();
    for row in rows {
        if row.category != category {
            continue;
        }
        total = total.saturating_add(row.size);
        body.push_str(&format!(
            "<tr><td>{}</td><td>{}</td></tr>",
            html_escape(&row.name),
            row.size
        ));
    }
    if body.is_empty() {
        return format!("<h2>{title}</h2><p>None. Total 0 bytes.</p>");
    }
    format!(
        "<h2>{title}</h2><table><tr><th>Name</th><th>Size</th></tr>{body}\
<tr><td>Total</td><td>{total}</td></tr></table>"
    )
}

fn handle_crash_body(op: u64) -> HttpResponse {
    let mut buf = [0u8; 4096];
    let n = sys(
        CRASH,
        op,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    let text = if n > 0 {
        core::str::from_utf8(&buf[..n as usize]).unwrap_or("none\n")
    } else {
        "none\n"
    };
    let mut response = HttpResponse::ok(text);
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn json_text(raw: &[u8]) -> String {
    let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
    let mut out = String::new();
    for byte in &raw[..end] {
        match *byte {
            b'\n' | b'\r' => out.push(' '),
            b'\\' | b'"' => {
                out.push('\\');
                out.push(*byte as char);
            }
            0x20..=0x7e => out.push(*byte as char),
            _ => {}
        }
    }
    out
}

fn crash_token(raw: &[u8]) -> String {
    let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
    let mut out = String::new();
    for byte in &raw[..end] {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric()
            || ch == ' '
            || ch == '-'
            || ch == '.'
            || ch == '='
            || ch == ':'
        {
            out.push(ch);
        }
    }
    out
}

fn crash_fields() -> String {
    let mut buf = [0u8; 128];
    let n = sys(CRASH, 1, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    if n < 128 {
        return String::from("\"crash_count\":0,\"safe_mode\":0,\"last_crash\":\"\"");
    }
    let count = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let safe = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let uptime = u64::from_le_bytes([
        buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
    ]);
    let file = crash_token(&buf[16..32]);
    let summary = json_text(&buf[32..128]);
    let last = if file.is_empty() {
        String::new()
    } else {
        format!("{file} {uptime}ms {summary}")
    };
    format!("\"crash_count\":{count},\"safe_mode\":{safe},\"last_crash\":\"{last}\"")
}

fn handle_debug_boot(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    if form_value(body, "confirm") != Some("boot") {
        return bad_request("confirm=boot required\n");
    }
    let kind = match form_value(body, "kind").unwrap_or("") {
        "hang" => 1,
        "fail" => 2,
        _ => return bad_request("kind must be hang or fail\n"),
    };
    let rc = sys(BOOT, 0, kind, 0, 0, 0, 0);
    if rc < 0 {
        return HttpResponse::internal_error();
    }
    let mut response = HttpResponse::ok("armed\n");
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn board_fields() -> String {
    let mut buf = [0u8; 40];
    let n = sys(BOARD, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n < 40 {
        return String::from("\"board\":\"\",\"board_revision\":\"\",\"board_source\":\"build\"");
    }
    let rev = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let model = crash_token(&buf[4..20]);
    let source = crash_token(&buf[20..36]);
    let revision = if rev == 0 {
        String::new()
    } else {
        format!("{rev:08x}")
    };
    format!("\"board\":\"{model}\",\"board_revision\":\"{revision}\",\"board_source\":\"{source}\"")
}

fn boot_fields() -> String {
    let mut buf = [0u8; 80];
    let n = sys(BOOT, 1, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    if n < 80 {
        return String::from(
            "\"boot_attempts\":0,\"boot_good\":0,\"fallback_active\":0,\"booted_kernel\":\"\",\"boot_stopped\":\"unknown\",\"last_reset\":\"unknown\"",
        );
    }
    let attempts = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let good = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let fallback = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let kernel = crash_token(&buf[20..36]);
    let stopped = crash_token(&buf[36..52]);
    let reset = match u32::from_le_bytes([buf[68], buf[69], buf[70], buf[71]]) {
        1 => "watchdog",
        2 => "reboot",
        3 => "power",
        _ => "unknown",
    };
    format!(
        "\"boot_attempts\":{attempts},\"boot_good\":{good},\"fallback_active\":{fallback},\"booted_kernel\":\"{kernel}\",\"boot_stopped\":\"{stopped}\",\"last_reset\":\"{reset}\""
    )
}

/// POST plus the same form csrf check as the other `/debug/*` writes.
#[cfg(lab_halt)]
fn lab_halt_gate(request: &HttpRequest) -> Result<(), HttpResponse> {
    if request.method != HttpMethod::POST {
        return Err(HttpResponse::new(405, "Method Not Allowed"));
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return Err(response);
    }
    Ok(())
}

#[cfg(lab_halt)]
fn handle_fault(request: &HttpRequest, call: u64) -> HttpResponse {
    if let Err(response) = lab_halt_gate(request) {
        return response;
    }
    let _ = sys(call, 0, 0, 0, 0, 0, 0);
    loop {}
}

#[cfg(lab_halt)]
fn handle_spin(request: &HttpRequest) -> HttpResponse {
    if let Err(response) = lab_halt_gate(request) {
        return response;
    }
    let _ = sys(DEBUG_SPIN, 0, 0, 0, 0, 0, 0);
    HttpResponse::ok("spinning\n")
}

fn handle_debug() -> HttpResponse {
    // `kernel/src/debug_page.rs` `DEBUG_PAGE_CAP`. A shorter buffer drops
    // the cpu, heap, net, and cache lines after a warm reprobe.
    let mut buf = [0u8; 5303];
    let n = sys(
        DEBUG_STATUS,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    let text = if n > 0 {
        core::str::from_utf8(&buf[..n as usize]).unwrap_or("")
    } else {
        ""
    };
    let mut response = HttpResponse::ok(text);
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

#[cfg(lab_halt)]
fn handle_crash(request: &HttpRequest, slot: u64, worker: u64) -> HttpResponse {
    if let Err(response) = lab_halt_gate(request) {
        return response;
    }
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if form_value(body, "confirm") != Some("crash") {
        return bad_request("confirm=crash required\n");
    }
    let rc = sys(DEBUG_CRASH, slot, worker, 0, 0, 0, 0);
    if rc < 0 {
        return HttpResponse::internal_error();
    }
    let mut response = HttpResponse::ok("armed\n");
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn check_auth(request: &HttpRequest) -> bool {
    let Some(header) = request.get_header("Authorization") else {
        return false;
    };
    let Some((user, pass)) = parse_basic_auth(header) else {
        return false;
    };
    sys(
        AUTH,
        user.as_ptr() as u64,
        user.len() as u64,
        pass.as_ptr() as u64,
        pass.len() as u64,
        0,
        0,
    ) == 0
}

fn handle_index() -> HttpResponse {
    let token = csrf_token();
    let mut rows = String::new();
    for record in load_records() {
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>\
<form method=\"POST\" action=\"/records/delete\" style=\"display:inline\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<input type=\"hidden\" name=\"name\" value=\"{}\"><button type=\"submit\">Remove</button></form>\
</td></tr>",
            record.name, record.kind, record.value, record.ttl, record.name
        ));
    }
    let vnc_block = vnc_block(&token);
    let power_block = power_block(&token);
    let version = version::VERSION;
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
    <title>Pi4 DNS Server</title>
    <style>
        body {{ font-family: Arial, sans-serif; margin: 40px; }}
        h1 {{ color: #333; }}
        .status {{ background: #e8f5e9; padding: 10px; border-radius: 5px; }}
        a {{ color: #1976d2; text-decoration: none; }}
        table {{ border-collapse: collapse; }}
        td, th {{ border: 1px solid #ccc; padding: 6px 10px; }}
    </style>
</head>
<body>
    <h1>Raspberry Pi 4 DNS Server</h1>
    <div class="status">
        <p><strong>Status:</strong> Running</p>
        <p><strong>Version:</strong> {version}</p>
        <p><strong>Kernel:</strong> Bare-metal Rust (no_std)</p>
    </div>
    <h2>DNS records</h2>
    <table>
        <tr><th>Name</th><th>Type</th><th>Value</th><th>TTL</th><th></th></tr>
        {rows}
    </table>
    <h2>Add a record</h2>
    <form method="POST" action="/records">
        <input type="hidden" name="csrf" value="{token}">
        <input name="name" placeholder="name" required>
        <select name="type"><option>A</option><option>AAAA</option><option>CNAME</option><option>PTR</option></select>
        <input name="value" placeholder="value" required>
        <input name="ttl" value="300">
        <button type="submit">Add record</button>
    </form>
    {vnc_block}
    {power_block}
    <h2>Management</h2>
    <ul>
        <li><a href="/status">System status</a></li>
        <li><a href="/json/status">System status (JSON)</a></li>
        <li><a href="/vclog">Firmware log</a></li>
        <li><a href="/firmware">Firmware update</a></li>
        <li><a href="/config">Configuration</a></li>
        <li><a href="/records">DNS Records (JSON)</a></li>
        <li><a href="/logs">Log</a></li>
        <li><a href="/logfiles">Saved logs</a></li>
        <li><a href="/sd">SD card files</a></li>
        <li><a href="/log-config">Log configuration</a></li>
        <li><a href="/display">Display</a></li>
        <li><a href="/dns-config">DNS cache</a></li>
        <li><a href="/block">DNS Blocking</a></li>
        <li><a href="/config/file/config">Download CONFIG.JSN</a></li>
        <li><a href="/config/file/log">Download LOG.JSN</a></li>
    </ul>
</body>
</html>"#
    );
    html_response(&html)
}

fn status_html() -> HttpResponse {
    let version = version::VERSION;
    let script = http_server::STATUS_SCRIPT;
    let token = csrf_token();
    let panel = panel_html();
    let html = format!(
        r#"<!DOCTYPE html>
<html><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="refresh" content="30">
<title>Status {version}</title>
<style>
body{{font:16px/1.45 sans-serif;margin:1rem;max-width:42rem}}
h1{{font-size:1.35rem;margin:0 0 .4rem}}
h2{{font-size:1.05rem;margin:1rem 0 .3rem}}
dl{{margin:0}} dt{{font-weight:600}} dd{{margin:0 0 .35rem}}
table{{border-collapse:collapse}}
td,th{{border:1px solid #ccc;padding:.15rem .45rem;text-align:left}}
pre{{white-space:pre-wrap;font:14px/1.4 ui-monospace,monospace;background:#f6f6f6;padding:.6rem}}
a{{color:#0645ad}}
</style>
</head><body>
<h1>Status <span id="version">{version}</span></h1>
<p><a href="/">Home</a> · <a href="/config">Config</a> · <a href="/json/status">JSON</a></p>
{panel}
<h2>System</h2>
<dl>
<dt>Uptime</dt><dd id="uptime">…</dd>
<dt>UTC</dt><dd id="utc">…</dd>
<dt>NTP</dt><dd id="ntp">…</dd>
<dt>Watchdog</dt><dd id="watchdog">…</dd>
<dt>Heap</dt><dd id="heap">…</dd>
<dt>Blocker</dt><dd id="block">…</dd>
<dt>Board</dt><dd id="board">…</dd>
</dl>
<h2>Network</h2>
<dl>
<dt>NIC IRQs</dt><dd id="nic_irqs">…</dd>
<dt>Block IRQs</dt><dd id="blk_irqs">…</dd>
<dt>RX / TX</dt><dd id="rxtx">…</dd>
<dt>Busy / idle ms</dt><dd id="busy">…</dd>
<dt>Upstreams</dt><dd id="upstreams">…</dd>
</dl>
<h2>DNS</h2>
<dl>
<dt>Cache entries</dt><dd id="cache_entries">…</dd>
<dt>In flight</dt><dd id="dns_inflight">…</dd>
<dt>Upstream timeouts</dt><dd id="upstream_timeouts">…</dd>
</dl>
<h2>SD</h2>
<dl>
<dt>Mode</dt><dd id="sd_mode">…</dd>
<dt>Clock</dt><dd id="sd_clock_hz">…</dd>
<dt>Mounted</dt><dd id="fs_mounted">…</dd>
</dl>
<h2>Boot</h2>
<dl>
<dt>boot_good</dt><dd id="boot_good">…</dd>
<dt>fallback</dt><dd id="fallback_active">…</dd>
<dt>boot_stopped</dt><dd id="boot_stopped">…</dd>
<dt>last_reset</dt><dd id="last_reset">…</dd>
<dt>Kernel</dt><dd id="booted_kernel">…</dd>
</dl>
<h2>Crash</h2>
<dl>
<dt>Count</dt><dd id="crash_count">…</dd>
<dt>Last</dt><dd id="last_crash">…</dd>
</dl>
<p><a href="/crash/list">Crash list</a> · <a href="/crash/last">Last crash</a></p>
<form method="POST" action="/crash/clear" onsubmit="return confirm('Clear crash logs on this machine?');">
<input type="hidden" name="csrf" value="{token}">
<label><input type="checkbox" name="confirm" value="clear" required> Confirm clear</label>
<button type="submit">Clear crash logs</button>
</form>
<h2>JSON</h2>
<pre id="status_json"></pre>
<script>
{script}
function text(id, value) {{
  var el = document.getElementById(id);
  if (el) el.textContent = value;
}}
function fill(d) {{
  text("version", d.version);
  text("uptime", d.uptime + " s");
  text("utc", d.time_synced ? d.utc : "not synced");
  text("ntp", (d.ntp_server || "") + " stratum " + d.stratum + " offset " + d.offset_ms + " last " + (d.last_sync || ""));
  text("watchdog", d.watchdog_enabled ? ((d.watchdog_ok ? "ok " : "wait ") + (d.watchdog_target || "") + " last " + d.watchdog_last_reply_ms) : "disabled");
  text("heap", d.heap_used + " / " + d.heap_peak + " / " + d.heap_size);
  var state = d.block_state || "down";
  if (state === "loading" && d.block_stage) {{
    var pct = d.block_percent;
    if (typeof pct !== "number") {{
      pct = 0;
    }}
    state = state + " " + d.block_stage + " " + pct + "%";
  }}
  var urls = d.block_urls || [];
  var lines = state + " domains " + d.block_domains + " blocked " + d.block_queries + " mem " + d.block_used + "/" + d.block_size + " lists " + urls.length;
  for (var i = 0; i < urls.length; i++) {{
    var u = urls[i];
    lines += "\\n" + u.url + " entries " + u.entries + " mtime " + u.mtime + " next " + u.next;
    if (u.error) lines += " " + u.error;
    if (u.fetch && u.fetch !== "idle") lines += " " + u.fetch;
  }}
  text("block", lines);
  text("board", d.board + " " + d.board_revision + " " + d.board_source);
  text("nic_irqs", d.nic_irqs);
  text("blk_irqs", d.blk_irqs);
  text("rxtx", d.rx_packets + " / " + d.tx_packets);
  text("busy", d.net_busy_ms + " / " + d.net_idle_ms);
  renderUpstreams(d.upstreams);
  text("cache_entries", d.cache_entries);
  text("dns_inflight", d.dns_inflight);
  text("upstream_timeouts", d.upstream_timeouts);
  text("sd_mode", d.sd_mode);
  text("sd_clock_hz", d.sd_clock_hz);
  text("fs_mounted", d.fs_mounted);
  text("boot_good", d.boot_good);
  text("fallback_active", d.fallback_active);
  text("boot_stopped", d.boot_stopped);
  text("last_reset", d.last_reset);
  text("booted_kernel", d.booted_kernel);
  text("crash_count", d.crash_count);
  text("last_crash", d.last_crash);
  prettyStatus(d);
}}
function load() {{
  fetch("/json/status", {{headers: {{Accept: "application/json"}}}})
    .then(function(res) {{ return res.json(); }})
    .then(fill);
}}
function loadPanel() {{
  fetch("/status", {{headers: {{Accept: "text/html"}}}})
    .then(function(res) {{ return res.text(); }})
    .then(function(html) {{
      var at = html.indexOf('id="state-panel"');
      if (at < 0) return;
      var start = html.lastIndexOf("<section", at);
      var end = html.indexOf("</section>", at);
      var cur = document.getElementById("state-panel");
      if (start < 0 || end < 0 || !cur || !cur.parentNode) return;
      var holder = document.createElement("div");
      holder.innerHTML = html.slice(start, end + 10);
      if (holder.firstChild) cur.parentNode.replaceChild(holder.firstChild, cur);
    }});
}}
load();
setInterval(function() {{ load(); loadPanel(); }}, 5000);
</script>
</body></html>"#
    );
    html_response(&html)
}

fn block_stats() -> Option<Vec<u8>> {
    read_block_blob()
}

fn json_escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        match byte {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(*byte as char);
            }
            0x20..=0x7e => out.push(*byte as char),
            _ => {}
        }
    }
    out
}

fn block_fields() -> String {
    let Some(buf) = block_stats() else {
        return String::from(
            r#""block_state":"down","block_stage":"","block_percent":0,"block_domains":0,"block_queries":0,"block_used":0,"block_size":0,"block_urls":[],"block_fetch":"idle""#,
        );
    };
    block_json(&buf, true)
}

fn blocklist_json() -> HttpResponse {
    let body = match block_stats() {
        Some(buf) => block_json(&buf, false),
        None => String::from(
            r#"{"block_state":"down","block_stage":"","block_percent":0,"block_domains":0,"block_queries":0,"block_used":0,"block_size":0,"block_urls":[],"block_fetch":"idle"}"#,
        ),
    };
    let mut response = HttpResponse::ok(&body);
    response.add_header("Content-Type", "application/json");
    response
}

fn block_state_name(state: u8) -> &'static str {
    match state {
        1 => "loading",
        2 => "up",
        _ => "down",
    }
}

/// Codes match `blocklist::compact`. Reported words: 1 reading cached lists,
/// 2 preparing to sort, 3 sorting, 4 removing duplicates, 5 finishing.
/// Any other code is not a stage.
fn block_stage_name(code: u8) -> &'static str {
    match code {
        1 => "reading cached lists",
        2 => "preparing to sort",
        3 => "sorting",
        4 => "removing duplicates",
        5 => "finishing",
        _ => "",
    }
}

/// Stage name and percent while `buf[0]` is loading. Both are empty once
/// the rebuild has finished, even if the stage bytes were not cleared.
fn block_progress(buf: &[u8]) -> (&'static str, u8) {
    if buf.first().copied().unwrap_or(0) != 1 {
        return ("", 0);
    }
    let name = block_stage_name(buf.get(1).copied().unwrap_or(0));
    if name.is_empty() {
        return ("", 0);
    }
    let percent = buf.get(2).copied().unwrap_or(0).min(100);
    (name, percent)
}

fn block_json(buf: &[u8], fragment: bool) -> String {
    let state = block_state_name(buf[0]);
    let (stage, percent) = block_progress(buf);
    let domains = u64::from_le_bytes(buf[8..16].try_into().unwrap_or([0; 8]));
    let queries = u64::from_le_bytes(buf[16..24].try_into().unwrap_or([0; 8]));
    let used = u64::from_le_bytes(buf[24..32].try_into().unwrap_or([0; 8]));
    let size = u64::from_le_bytes(buf[32..40].try_into().unwrap_or([0; 8]));
    let count = buf[40] as usize;
    let (phase, kind, requested) = fetch_slot();
    let fetch_word = config::block_fetch_word(phase);
    let mut urls = String::from("[");
    let mut n = 48;
    let mut seen = 0;
    while seen < count && n + 36 <= buf.len() {
        let name = json_escape(&buf[n..n + 12]);
        let ul = buf[n + 12] as usize;
        let el = buf[n + 13] as usize;
        let entries = u32::from_le_bytes(buf[n + 16..n + 20].try_into().unwrap_or([0; 4]));
        let mtime = i64::from_le_bytes(buf[n + 20..n + 28].try_into().unwrap_or([0; 8]));
        let next = i64::from_le_bytes(buf[n + 28..n + 36].try_into().unwrap_or([0; 8]));
        n += 36;
        if n + ul + el > buf.len() {
            break;
        }
        let raw_url = core::str::from_utf8(&buf[n..n + ul]).unwrap_or("");
        let row_fetch = config::block_fetch_label(phase, kind, &requested, raw_url, true);
        let url = json_escape(raw_url.as_bytes());
        n += ul;
        let err = json_escape(&buf[n..n + el]);
        n += el;
        if seen > 0 {
            urls.push(',');
        }
        urls.push_str(&format!(
            r#"{{"name":"{}","url":"{}","entries":{},"mtime":{},"next":{},"error":"{}","fetch":"{}"}}"#,
            name.trim_end_matches('\u{0}'),
            url,
            entries,
            mtime,
            next,
            err,
            row_fetch
        ));
        seen += 1;
    }
    urls.push(']');
    let body = format!(
        r#""block_state":"{}","block_stage":"{}","block_percent":{},"block_domains":{},"block_queries":{},"block_used":{},"block_size":{},"block_urls":{},"block_fetch":"{}""#,
        state, stage, percent, domains, queries, used, size, urls, fetch_word
    );
    if fragment {
        body
    } else {
        format!("{{{body}}}")
    }
}

fn heap_fields() -> String {
    let mut buf = [0u8; 24];
    let n = sys(HEAP, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n != 24 {
        return String::from(r#""heap_used":0,"heap_peak":0,"heap_size":0"#);
    }
    let used = u64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));
    let peak = u64::from_le_bytes(buf[8..16].try_into().unwrap_or([0; 8]));
    let size = u64::from_le_bytes(buf[16..24].try_into().unwrap_or([0; 8]));
    format!(
        r#""heap_used":{},"heap_peak":{},"heap_size":{}"#,
        used, peak, size
    )
}

fn time_fields() -> String {
    let mut buf = [0u8; 116];
    let n = sys(CLOCK, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n != 116 {
        return String::from(
            r#""time_synced":0,"utc":"","last_sync":"","ntp_server":"","offset_ms":0,"stratum":0"#,
        );
    }
    let synced = u64::from(buf[0]);
    let stratum = u64::from(buf[1]);
    let offset = i64::from_le_bytes(buf[4..12].try_into().unwrap_or([0; 8]));
    let utc = text_field(&buf[12..32]);
    let last = text_field(&buf[32..52]);
    let server = text_field(&buf[52..116]);
    format!(
        r#""time_synced":{},"utc":"{}","last_sync":"{}","ntp_server":"{}","offset_ms":{},"stratum":{}"#,
        synced, utc, last, server, offset, stratum
    )
}

fn watchdog_fields() -> String {
    let mut buf = [0u8; 16];
    let n = sys(
        WATCHDOG,
        5,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    if n != 16 {
        return String::from(
            r#""watchdog_enabled":0,"watchdog_target":"","watchdog_ok":0,"watchdog_last_reply_ms":0"#,
        );
    }
    let enabled = u64::from(buf[0]);
    let ok = u64::from(buf[1]);
    let last = u64::from_le_bytes(buf[4..12].try_into().unwrap_or([0; 8]));
    let target = if buf[12] == 0 && buf[13] == 0 && buf[14] == 0 && buf[15] == 0 {
        String::new()
    } else {
        format!("{}.{}.{}.{}", buf[12], buf[13], buf[14], buf[15])
    };
    format!(
        r#""watchdog_enabled":{},"watchdog_target":"{}","watchdog_ok":{},"watchdog_last_reply_ms":{}"#,
        enabled, target, ok, last
    )
}

fn status_json() -> HttpResponse {
    let json = status_document();
    let mut response = HttpResponse::ok(&json);
    response.add_header("Content-Type", "application/json");
    response
}

fn status_document() -> String {
    let (nic_irqs, blk_irqs, rx_packets, tx_packets, net_busy_ms, net_idle_ms) = net_counters();
    let (
        arp_requests_tx,
        arp_replies_rx,
        arp_cache_hits,
        arp_cache_misses,
        dns_inflight,
        upstream_timeouts,
        rx_drops,
        rx_overruns,
        rx_queued,
        forward_full,
        reply_drops,
        poll_count,
        poll_us,
        poll_max_us,
        irq_rearms,
        tx_full,
        tx_slow,
    ) = net_extra();
    let (
        hdmi_state,
        hdmi_mode,
        hdmi_recoveries,
        hdmi_diag,
        hdmi_last_shut,
        hdmi_regs,
        hdmi_port,
        vclog,
        vclog_bytes,
        vclog_status,
    ) = hdmi_status();
    format!(
        r#"{{"status":"running","uptime":{},"ticks":{},"tick_hz":{},"dns_port":53,"http_port":{},"cache_entries":{},"upstreams":{},"nic_irqs":{},"blk_irqs":{},"rx_packets":{},"tx_packets":{},"net_busy_ms":{},"net_idle_ms":{},"arp_requests_tx":{},"arp_replies_rx":{},"arp_cache_hits":{},"arp_cache_misses":{},"dns_inflight":{},"upstream_timeouts":{},"rx_drops":{},"rx_overruns":{},"rx_queued":{},"forward_full":{},"reply_drops":{},"poll_count":{},"poll_us":{},"poll_max_us":{},"irq_rearms":{},"tx_full":{},"tx_slow":{},"hdmi_state":"{}","hdmi_mode":"{}","hdmi_recoveries":{},"hdmi_diag":"{}","hdmi_last_shut":"{}","hdmi_regs":"{}","hdmi_port":"{}","vclog":"{}","vclog_bytes":{},"vclog_status":"{}",{},{},{},{},{},{},{},{},{},{}}}"#,
        sys(UPTIME_SECS, 0, 0, 0, 0, 0, 0),
        sys(2, 0, 0, 0, 0, 0, 0),
        sys(TICK_HZ, 0, 0, 0, 0, 0, 0),
        active_http_port(),
        sys(CACHE_ENTRIES, 0, 0, 0, 0, 0, 0),
        upstream_status(),
        nic_irqs,
        blk_irqs,
        rx_packets,
        tx_packets,
        net_busy_ms,
        net_idle_ms,
        arp_requests_tx,
        arp_replies_rx,
        arp_cache_hits,
        arp_cache_misses,
        dns_inflight,
        upstream_timeouts,
        rx_drops,
        rx_overruns,
        rx_queued,
        forward_full,
        reply_drops,
        poll_count,
        poll_us,
        poll_max_us,
        irq_rearms,
        tx_full,
        tx_slow,
        hdmi_state,
        hdmi_mode,
        hdmi_recoveries,
        hdmi_diag,
        hdmi_last_shut,
        hdmi_regs,
        hdmi_port,
        vclog,
        vclog_bytes,
        vclog_status,
        firmware::fields(),
        sd_fields(),
        crash_fields(),
        boot_fields(),
        board_fields(),
        time_fields(),
        watchdog_fields(),
        heap_fields(),
        block_fields(),
        panel_fields(),
    )
}

fn read_panel() -> version::panel::Snapshot {
    let mut buf = [0u8; version::panel::SNAP_LEN];
    let n = sys(PANEL, 0, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    if n == buf.len() as i64 {
        if let Some(snap) = version::panel::Snapshot::read(&buf) {
            return snap;
        }
    }
    version::panel::Snapshot::empty()
}

fn panel_fields() -> String {
    let snap = read_panel();
    let mut buf = [0u8; version::panel::JSON_CAP];
    let n = version::panel::write_json(&snap, &mut buf);
    String::from(core::str::from_utf8(&buf[..n]).unwrap_or(""))
}

fn panel_html() -> String {
    let snap = read_panel();
    let model = version::panel::layout(&snap);
    let mut buf = alloc::vec![0u8; version::panel::HTML_CAP];
    let n = version::panel::render_html(&model, &mut buf);
    String::from(core::str::from_utf8(&buf[..n]).unwrap_or(""))
}

/// Browser view of `/json/status`. The JSON API stays one compact line.
fn status_json_page() -> HttpResponse {
    let safe = status_document().replace('<', "\\u003c");
    let html = format!(
        r#"<!DOCTYPE html>
<html><head>
<meta charset="utf-8">
<title>Status JSON</title>
<style>body{{font:16px/1.45 sans-serif;margin:1rem}} pre{{white-space:pre-wrap;font:14px/1.4 ui-monospace,monospace}}</style>
</head><body>
<pre id="doc"></pre>
<script type="application/json" id="src">{safe}</script>
<script>
var raw = document.getElementById("src").textContent;
document.getElementById("doc").textContent = JSON.stringify(JSON.parse(raw), null, 2);
</script>
</body></html>"#
    );
    html_response(&html)
}

/// `hdmi_state` is none, up, fallback, or released. `hdmi_mode` is `WxH`.
/// `hdmi_diag` is the Pi 4 EDID summary for HDMI1 when that port returned
/// a block, otherwise the HDMI0 line. `hdmi_last_shut` is the
/// previous reboot's pre-write register dump. `hdmi_regs` is this boot's
/// read-only dump, sampled again when the console becomes driving.
/// `hdmi_port` is the driving port (`hdmi0`, `hdmi1`, `hdmi0+hdmi1`)
/// while a display is up, otherwise `none`. `vclog` is the first firmware-log line. `vclog_bytes` is the
/// rendered log `GET /vclog` returns. `vclog_status` says whether that
/// copy wrapped or was truncated, and the `/chosen/log` size. Virt and
/// Pi 5 report none, 0x0, zero recoveries, and `none`.
fn hdmi_status() -> (
    String,
    String,
    u64,
    String,
    String,
    String,
    String,
    String,
    u64,
    String,
) {
    let mut buf = [0u8; 836];
    let n = sys(
        HDMI_CONSOLE,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    if n != 836 {
        return (
            String::from("none"),
            String::from("0x0"),
            0,
            String::from("none"),
            String::from("none"),
            String::from("none"),
            String::from("none"),
            String::from("none"),
            0,
            String::from("none"),
        );
    }
    let word = |index: usize| {
        let off = index * 4;
        let mut raw = [0u8; 4];
        raw.copy_from_slice(&buf[off..off + 4]);
        u32::from_le_bytes(raw)
    };
    let state = match word(0) {
        1 => "up",
        2 => "fallback",
        3 => "released",
        _ => "none",
    };
    let diag = text_field(&buf[16..96]);
    let last = text_field(&buf[96..288]);
    let regs = text_field(&buf[288..480]);
    let port = text_field(&buf[480..496]);
    let vclog = text_field(&buf[496..736]);
    let vclog_bytes = u32::from_le_bytes([buf[736], buf[737], buf[738], buf[739]]);
    let vclog_status = text_field(&buf[740..836]);
    (
        String::from(state),
        format!("{}x{}", word(1), word(2)),
        u64::from(word(3)),
        diag,
        last,
        regs,
        port,
        vclog,
        u64::from(vclog_bytes),
        vclog_status,
    )
}

fn handle_vclog() -> HttpResponse {
    let mut body = Vec::new();
    let mut off = 0u64;
    loop {
        let mut buf = [0u8; 2048];
        let n = sys(
            VCLOG_READ,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            off,
            0,
            0,
            0,
        );
        if n <= 0 {
            break;
        }
        let n = n as usize;
        if n > buf.len() {
            break;
        }
        body.extend_from_slice(&buf[..n]);
        off += n as u64;
        if body.len() > 256 * 1024 {
            break;
        }
    }
    if body.is_empty() {
        let (_, _, _, _, _, _, _, vclog, _, _) = hdmi_status();
        body.extend_from_slice(vclog.as_bytes());
        if !vclog.ends_with('\n') {
            body.push(b'\n');
        }
    }
    let mut response = HttpResponse::new(200, "OK");
    response.set_body(&body);
    response.add_header("Content-Type", "text/plain; charset=utf-8");
    response
}

fn text_field(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from(core::str::from_utf8(&bytes[..end]).unwrap_or("none"))
}

/// nic_irqs, blk_irqs, rx_packets, tx_packets, net_busy_ms, net_idle_ms.
/// Zeros if the kernel did not return the 48-byte counter block.
fn net_counters() -> (u64, u64, u64, u64, u64, u64) {
    let mut buf = [0u8; 48];
    let n = sys(
        NET_COUNTERS,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    if n != 48 {
        return (0, 0, 0, 0, 0, 0);
    }
    let word = |index: usize| {
        let off = index * 8;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&buf[off..off + 8]);
        u64::from_le_bytes(raw)
    };
    (word(0), word(1), word(2), word(3), word(4), word(5))
}

/// arp_requests_tx, arp_replies_rx, arp_cache_hits, arp_cache_misses,
/// dns_inflight, upstream_timeouts, rx_drops, rx_overruns, rx_queued,
/// forward_full, reply_drops, poll_count, poll_us, poll_max_us,
/// irq_rearms, tx_full, tx_slow. Zeros if the kernel did not return the
/// 136-byte block. `dns_inflight` is the forward-table depth.
fn net_extra() -> (
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
) {
    let mut buf = [0u8; 136];
    let n = sys(
        NET_EXTRA,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    if n != 136 {
        return (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    }
    let word = |index: usize| {
        let off = index * 8;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&buf[off..off + 8]);
        u64::from_le_bytes(raw)
    };
    (
        word(0),
        word(1),
        word(2),
        word(3),
        word(4),
        word(5),
        word(6),
        word(7),
        word(8),
        word(9),
        word(10),
        word(11),
        word(12),
        word(13),
        word(14),
        word(15),
        word(16),
    )
}

/// SD probe outcome. The kernel records this before the log task exists,
/// so `/status` is the copy that does not scroll off the HDMI console.
fn sd_fields() -> String {
    let mut buf = [0u8; 80];
    let n = sys(
        SD_STATUS,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    if n < 56 {
        return String::from(
            "\"sd_state\":\"absent\",\"sd_error\":\"unavailable\",\"sd_blocks\":0,\"fs_mounted\":0,\"sd_mode\":\"none\",\"sd_clock_hz\":0",
        );
    }
    let blocks = u32::from_le_bytes([buf[48], buf[49], buf[50], buf[51]]);
    let mounted = u32::from_le_bytes([buf[52], buf[53], buf[54], buf[55]]);
    let mode = if n >= 76 {
        let mode = json_token(&buf[56..72]);
        if mode.is_empty() {
            String::from("none")
        } else {
            mode
        }
    } else {
        String::from("none")
    };
    let clock_hz = if n >= 76 {
        u32::from_le_bytes([buf[72], buf[73], buf[74], buf[75]])
    } else {
        0
    };
    format!(
        "\"sd_state\":\"{}\",\"sd_error\":\"{}\",\"sd_blocks\":{},\"fs_mounted\":{},\"sd_mode\":\"{}\",\"sd_clock_hz\":{}",
        json_token(&buf[..16]),
        json_token(&buf[16..48]),
        blocks,
        mounted,
        mode,
        clock_hz
    )
}

fn json_token(raw: &[u8]) -> String {
    let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
    let mut out = String::new();
    for byte in &raw[..end] {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || ch == ' ' || ch == '-' {
            out.push(ch);
        }
    }
    out
}

/// `[{"ip":"a.b.c.d","up":true}, ...]`. Empty until the DNS task publishes.
fn upstream_status() -> String {
    let mut buf = [0u8; 41];
    let n = sys(
        UPSTREAM_HEALTH,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
        0,
    );
    if n <= 0 {
        return String::from("[]");
    }
    let n = n as usize;
    let count = buf[0] as usize;
    let mut json = String::from("[");
    let mut i = 0;
    while i < count && 1 + (i + 1) * 5 <= n.min(buf.len()) {
        if i != 0 {
            json.push(',');
        }
        let off = 1 + i * 5;
        let up = if buf[off + 4] != 0 { "true" } else { "false" };
        json.push_str(&format!(
            "{{\"ip\":\"{}.{}.{}.{}\",\"up\":{}}}",
            buf[off],
            buf[off + 1],
            buf[off + 2],
            buf[off + 3],
            up
        ));
        i += 1;
    }
    json.push(']');
    json
}

fn handle_config(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => config_page(),
        HttpMethod::POST => config_save(request),
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn csrf_token() -> String {
    let mut buf = [0u8; 16];
    let n = sys(CSRF, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n != 16 {
        return String::new();
    }
    String::from(core::str::from_utf8(&buf).unwrap_or(""))
}

fn json_block(text: &str) -> String {
    format!("<pre>{}</pre>", html_escape(&config::indent_json(text)))
}

fn html_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn config_page() -> HttpResponse {
    let current = read_config_file(0).unwrap_or_else(|| String::from("{}"));
    let token = csrf_token();
    let escaped = html_escape(&current);
    let html = format!(
        r#"<!DOCTYPE html>
<html><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Config</title>
<style>
body{{font:16px/1.4 sans-serif;margin:1rem;max-width:42rem}}
label{{display:block;margin:.4rem 0}} input,select,textarea{{width:100%;box-sizing:border-box}}
textarea{{min-height:8rem;font-family:monospace}}
button{{margin-top:.6rem;padding:.4rem .8rem}}
input:disabled{{background:#eee;color:#777;cursor:not-allowed}}
label.static-off{{color:#777}}
</style>
</head><body>
<h1>Configuration</h1>
<p><a href="/">Home</a> · <a href="/status">Status</a> · <a href="/config/file/config">CONFIG.JSN</a></p>
<p id="msg"></p>
<form method="POST" action="/config" id="form">
<input type="hidden" name="csrf" value="{token}">
<label>Network mode <select id="mode" name="mode"><option>dhcp</option><option>static</option></select></label>
<label class="static-net">IP <input id="ip" name="ip" required></label>
<label class="static-net">Netmask <input id="netmask" name="netmask" required></label>
<label class="static-net">Gateway <input id="gateway" name="gateway" required></label>
<label>Timeout ms (100..=60000) <input id="timeout_ms" name="timeout_ms" required></label>
<label>Cache size (1..=1024) <input id="cache_size" name="cache_size" required></label>
<label>Reap seconds (1..=3600) <input id="reap" name="reap" required></label>
<label>Probe seconds (1..=3600) <input id="probe" name="probe" required></label>
<label>Upstreams, one address per line <textarea id="upstreams" name="upstreams"></textarea></label>
<label>Local records, one per line: name type value ttl <textarea id="records" name="records"></textarea></label>
<label>Block list, one name per line <textarea id="blocklist" name="blocklist"></textarea></label>
<label>Block lists enabled (0 or 1) <input id="block_enabled" name="block_enabled" value="0" required></label>
<label>Block list refresh seconds (3600..=604800, default 86400) <input id="block_refresh" name="block_refresh" value="86400" required></label>
<label>Block list URLs, one http(s) URL per line (at most 8) <textarea id="block_urls" name="block_urls"></textarea></label>
<label>Allow list, one domain per line <textarea id="block_allow" name="block_allow"></textarea></label>
<label>board.detect (0 or 1, 1 is the default) <input id="detect" name="detect" value="1" required></label>
<label>HTTP port <input id="port" name="port" required></label>
<label>HTTP user <input id="user" name="user" required></label>
<label>HTTP password <input id="password" name="password" required></label>
<label>NTP servers, one host per line (1..=4) <textarea id="ntp_servers" name="ntp_servers"></textarea></label>
<label>NTP interval seconds (30..=86400) <input id="ntp_interval" name="ntp_interval" required></label>
<label>Answer NTP on the LAN (0 or 1) <input id="ntp_serve" name="ntp_serve" value="1" required></label>
<label>Watchdog enabled (0 or 1) <input id="wd_enabled" name="wd_enabled" value="0" required></label>
<label>Watchdog target IPv4 <input id="wd_target" name="wd_target"></label>
<label>Watchdog ping interval seconds (5..=300) <input id="wd_interval" name="wd_interval" value="30" required></label>
<label>Watchdog timeout seconds (60..=86400) <input id="wd_timeout" name="wd_timeout" value="900" required></label>
<label>Watchdog boot grace seconds (30..=600) <input id="wd_grace" name="wd_grace" value="60" required></label>
<label><input id="reboot" name="reboot" type="checkbox" value="1" style="width:auto"> Reboot now. Required before a new static address, HTTP port, or cache size is used. A static address that does not come up within 20 seconds is restored from CONFIG.BAK.</label>
<textarea id="json" name="json">{escaped}</textarea>
<button type="submit">Save</button>
</form>
<script type="application/json" id="base">{escaped}</script>
<script>
var base = JSON.parse(document.getElementById("base").textContent);
function val(id) {{ return document.getElementById(id).value; }}
function setv(id, value) {{ document.getElementById(id).value = value; }}
function lines(text) {{
  return text.split(/\n/).map(function(s) {{ return s.trim(); }}).filter(Boolean);
}}
function fill() {{
  var net = base.network || {{}};
  var dns = base.dns || {{}};
  var http = base.http || {{}};
  setv("mode", net.mode || "dhcp");
  setv("ip", net.ip || "");
  setv("netmask", net.netmask || "");
  setv("gateway", net.gateway || "");
  setv("timeout_ms", net.timeout_ms || 3000);
  setv("cache_size", dns.cache_size || 1);
  setv("reap", dns.cache_reap_interval_secs || 5);
  setv("probe", dns.probe_interval_secs || 5);
  setv("upstreams", (dns.upstreams || []).join("\n"));
  setv("blocklist", (dns.blocklist || []).join("\n"));
  var block = base.block || {{}};
  setv("block_enabled", block.enabled === 1 ? "1" : "0");
  setv("block_refresh", block.refresh_secs || 86400);
  setv("block_urls", (block.urls || []).join("\n"));
  setv("block_allow", (block.allow || []).join("\n"));
  setv("records", (dns.records || []).map(function(r) {{
    return r.name + " " + r.type + " " + r.value + " " + r.ttl;
  }}).join("\n"));
  setv("detect", base.board && base.board.detect === 0 ? "0" : "1");
  setv("port", http.port || 80);
  setv("user", http.username || "");
  setv("password", http.password || "");
  var ntp = base.ntp || {{}};
  var servers = ntp.servers || ["0.pool.ntp.org", "1.pool.ntp.org", "2.pool.ntp.org"];
  setv("ntp_servers", servers.join("\n"));
  setv("ntp_interval", ntp.interval_secs || 3600);
  setv("ntp_serve", ntp.serve === 0 ? "0" : "1");
  var wd = base.watchdog || {{}};
  setv("wd_enabled", wd.enabled === 1 ? "1" : "0");
  setv("wd_target", wd.target || "");
  setv("wd_interval", wd.interval_secs || 30);
  setv("wd_timeout", wd.timeout_secs || 900);
  setv("wd_grace", wd.boot_grace_secs || 60);
  syncStaticNet();
}}
function ipv4(text) {{
  if (!/^[0-9]{{1,3}}(\.[0-9]{{1,3}}){{3}}$/.test(text)) return false;
  var parts = text.split(".");
  for (var i = 0; i < 4; i++) {{
    if (Number(parts[i]) > 255) return false;
  }}
  return true;
}}
function syncStaticNet() {{
  var dhcp = val("mode") === "dhcp";
  var ids = ["ip", "netmask", "gateway"];
  for (var i = 0; i < ids.length; i++) {{
    var el = document.getElementById(ids[i]);
    el.disabled = dhcp;
    el.required = !dhcp;
    var label = el.parentNode;
    if (label && label.classList) {{
      if (dhcp) label.classList.add("static-off");
      else label.classList.remove("static-off");
    }}
  }}
}}
function netField(id) {{
  var text = val(id).trim();
  if (val("mode") === "dhcp" && text === "") {{
    var prev = base.network && base.network[id];
    return prev || "";
  }}
  return text;
}}
function syncFromJson() {{
  try {{
    var next = JSON.parse(val("json"));
    if (next && typeof next === "object") {{
      base = next;
      fill();
    }}
  }} catch (e) {{
  }}
}}
function bounds(n, lo, hi, name) {{
  if (!Number.isInteger(n) || n < lo || n > hi) return name + " out of bounds";
  return "";
}}
function build() {{
  var err = bounds(Number(val("timeout_ms")), 100, 60000, "timeout_ms")
    || bounds(Number(val("cache_size")), 1, 1024, "cache_size")
    || bounds(Number(val("reap")), 1, 3600, "reap")
    || bounds(Number(val("probe")), 1, 3600, "probe")
    || bounds(Number(val("port")), 1, 65535, "port")
    || bounds(Number(val("detect")), 0, 1, "detect")
    || bounds(Number(val("ntp_interval")), 30, 86400, "ntp_interval")
    || bounds(Number(val("ntp_serve")), 0, 1, "ntp_serve")
    || bounds(Number(val("wd_enabled")), 0, 1, "wd_enabled")
    || bounds(Number(val("wd_interval")), 5, 300, "wd_interval")
    || bounds(Number(val("wd_timeout")), 60, 86400, "wd_timeout")
    || bounds(Number(val("wd_grace")), 30, 600, "wd_grace")
    || bounds(Number(val("block_enabled")), 0, 1, "block_enabled")
    || bounds(Number(val("block_refresh")), 3600, 604800, "block_refresh")
    || ntpServers(lines(val("ntp_servers")))
    || watchdogTarget(Number(val("wd_enabled")), val("wd_target").trim(), Number(val("wd_interval")), Number(val("wd_timeout")))
    || blockUrls(lines(val("block_urls")))
    || blockAllow(lines(val("block_allow")));
  if (val("mode") !== "dhcp" && val("mode") !== "static") err = err || "mode";
  if (val("mode") === "static") {{
    if (!ipv4(val("ip").trim())) err = err || "ip";
    if (!ipv4(val("netmask").trim())) err = err || "netmask";
    if (!ipv4(val("gateway").trim())) err = err || "gateway";
  }}
  if (err) return err;
  if (!base.network) base.network = {{}};
  base.network.mode = val("mode");
  base.network.ip = netField("ip");
  base.network.netmask = netField("netmask");
  base.network.gateway = netField("gateway");
  base.network.timeout_ms = Number(val("timeout_ms"));
  base.dns.cache_size = Number(val("cache_size"));
  base.dns.cache_reap_interval_secs = Number(val("reap"));
  base.dns.probe_interval_secs = Number(val("probe"));
  base.dns.upstreams = lines(val("upstreams"));
  base.dns.blocklist = lines(val("blocklist"));
  base.dns.records = lines(val("records")).map(function(line) {{
    var p = line.split(/\s+/);
    return {{name:p[0], type:p[1], value:p[2], ttl:Number(p[3] || 300)}};
  }});
  base.http.port = Number(val("port"));
  base.http.username = val("user");
  base.http.password = val("password");
  if (Number(val("detect")) === 0) base.board = {{detect:0}};
  else delete base.board;
  base.ntp = {{
    servers: lines(val("ntp_servers")),
    interval_secs: Number(val("ntp_interval")),
    serve: Number(val("ntp_serve"))
  }};
  var urls = lines(val("block_urls"));
  var allow = lines(val("block_allow"));
  var enabled = Number(val("block_enabled"));
  var refresh = Number(val("block_refresh"));
  if (enabled === 0 && refresh === 86400 && urls.length === 0 && allow.length === 0) delete base.block;
  else base.block = {{enabled: enabled, refresh_secs: refresh, urls: urls, allow: allow}};
  var wdEnabled = Number(val("wd_enabled"));
  var wdTarget = val("wd_target").trim();
  var wdInterval = Number(val("wd_interval"));
  var wdTimeout = Number(val("wd_timeout"));
  var wdGrace = Number(val("wd_grace"));
  if (wdEnabled === 0 && wdTarget === "" && wdInterval === 30 && wdTimeout === 900 && wdGrace === 60) delete base.watchdog;
  else base.watchdog = {{enabled: wdEnabled, target: wdTarget, interval_secs: wdInterval, timeout_secs: wdTimeout, boot_grace_secs: wdGrace}};
  return "";
}}
function watchdogTarget(enabled, target, interval, timeout) {{
  if (timeout < interval * 2) return "wd_timeout";
  if (enabled === 1 && !/^[0-9]{{1,3}}(\.[0-9]{{1,3}}){{3}}$/.test(target)) return "wd_target";
  if (target !== "" && !/^[0-9]{{1,3}}(\.[0-9]{{1,3}}){{3}}$/.test(target)) return "wd_target";
  return "";
}}
function blockUrls(list) {{
  if (list.length > 8) return "block urls";
  for (var i = 0; i < list.length; i++) {{
    var url = list[i];
    if (url.length < 8 || url.length > 160) return "block url";
    if (url.indexOf("@") >= 0 || url.indexOf(" ") >= 0) return "block url";
    if (!/^https?:\/\/[A-Za-z0-9.-]+(:[0-9]{{1,5}})?(\/[A-Za-z0-9._~/?=&%+-]*)?$/.test(url)) return "block url";
    var port = url.replace(/^https?:\/\//, "").split("/")[0].split(":")[1];
    if (port && (Number(port) < 1 || Number(port) > 65535)) return "block url";
  }}
  return "";
}}
function blockAllow(list) {{
  if (list.length > 32) return "block allow";
  for (var i = 0; i < list.length; i++) {{
    if (list[i].length < 1 || list[i].length > 253) return "block allow";
    if (!/^[A-Za-z0-9.-]+$/.test(list[i])) return "block allow";
  }}
  return "";
}}
function ntpServers(list) {{
  if (list.length < 1 || list.length > 4) return "ntp servers";
  for (var i = 0; i < list.length; i++) {{
    if (list[i].length < 1 || list[i].length > 64) return "ntp server";
    if (!/^[A-Za-z0-9.-]+(?::[0-9]{{1,5}})?$/.test(list[i])) return "ntp server";
    var port = list[i].split(":")[1];
    if (port && (Number(port) < 1 || Number(port) > 65535)) return "ntp port";
  }}
  return "";
}}
fill();
document.getElementById("mode").addEventListener("change", syncStaticNet);
document.getElementById("json").addEventListener("change", syncFromJson);
document.getElementById("form").addEventListener("submit", function(ev) {{
  var err = build();
  if (err) {{
    ev.preventDefault();
    document.getElementById("msg").textContent = err;
    return;
  }}
  document.getElementById("json").value = JSON.stringify(base);
}});
</script>
</body></html>"#
    );
    html_response(&html)
}

fn config_save(request: &HttpRequest) -> HttpResponse {
    let Ok(body) = core::str::from_utf8(&request.body) else {
        return bad_request("malformed form");
    };
    let token = csrf_token();
    if !config::csrf_matches(&token, body) {
        let mut response = HttpResponse::new(403, "Forbidden");
        response.set_body(b"csrf");
        return response;
    }
    let json = match config::posted_json(body) {
        Ok(json) => json,
        Err(err) => return bad_request(&err.text()),
    };
    let mut err = [0u8; 240];
    let rc = sys(
        CONFIG_WRITE,
        0,
        json.as_ptr() as u64,
        json.len() as u64,
        err.as_mut_ptr() as u64,
        err.len() as u64,
        0,
    );
    if rc < 0 {
        let end = err.iter().position(|byte| *byte == 0).unwrap_or(err.len());
        let message = core::str::from_utf8(&err[..end]).unwrap_or("rejected");
        return bad_request(message);
    }
    if rc == 1 && config::reboot_confirmed(body) {
        let _ = sys(NET_ARM, 0, 0, 0, 0, 0, 0);
        let _ = sys(POWER, 2, 0, 0, 0, 0, 0);
        return html_ok(
            "Saved. Reboot requested. A static address that does not come up in 20 seconds is restored from CONFIG.BAK.",
        );
    }
    if rc == 1 {
        return html_ok(
            "Saved. Reboot required before network, port, or cache size changes apply. Not rebooted.",
        );
    }
    html_ok("Saved and applied.")
}

fn handle_records(request: &HttpRequest) -> HttpResponse {
    match request.method {
        HttpMethod::GET => records_json(),
        HttpMethod::POST => add_record_from_body(request),
        HttpMethod::DELETE => delete_record_from_body(request),
        _ => HttpResponse::new(405, "Method Not Allowed"),
    }
}

fn handle_record_delete(request: &HttpRequest) -> HttpResponse {
    if request.method != HttpMethod::POST {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    delete_record_from_body(request)
}

fn records_json() -> HttpResponse {
    let mut json = String::from("{\"records\":[");
    for (index, record) in load_records().iter().enumerate() {
        if index != 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"name\":\"{}\",\"type\":\"{}\",\"value\":\"{}\",\"ttl\":{}}}",
            record.name, record.kind, record.value, record.ttl
        ));
    }
    json.push_str("]}");
    let mut response = HttpResponse::ok(&json);
    response.add_header("Content-Type", "application/json");
    response
}

fn add_record_from_body(request: &HttpRequest) -> HttpResponse {
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let name = form_value(body, "name").unwrap_or("");
    let record_type = form_value(body, "type").unwrap_or("A");
    let value = form_value(body, "value").unwrap_or("");
    let ttl = form_value(body, "ttl").unwrap_or("300");
    let line = format!("{name} {record_type} {value} {ttl}");
    match sys(
        CONFIG_ADD,
        line.as_ptr() as u64,
        line.len() as u64,
        0,
        0,
        0,
        0,
    ) {
        0 => html_ok(&format!("Record added: {name}")),
        _ => {
            let mut response = HttpResponse::new(400, "Bad Request");
            response.set_body(b"invalid record");
            response
        }
    }
}

fn delete_record_from_body(request: &HttpRequest) -> HttpResponse {
    let body = core::str::from_utf8(&request.body).unwrap_or("");
    if let Some(response) = csrf_form_denied(body) {
        return response;
    }
    let name = form_value(body, "name").unwrap_or("");
    match sys(
        CONFIG_REMOVE,
        name.as_ptr() as u64,
        name.len() as u64,
        0,
        0,
        0,
        0,
    ) {
        0 => html_ok(&format!("Record removed: {name}")),
        1 => HttpResponse::not_found(),
        _ => {
            let mut response = HttpResponse::new(400, "Bad Request");
            response.set_body(b"invalid record");
            response
        }
    }
}

pub(super) fn html_ok(text: &str) -> HttpResponse {
    let body = format!(
        "<!DOCTYPE html><html><body><p>{text}</p><p><a href=\"/\">Back</a></p></body></html>"
    );
    html_response(&body)
}

pub(super) fn html_response(body: &str) -> HttpResponse {
    let mut response = HttpResponse::ok(body);
    response.add_header("Content-Type", "text/html; charset=utf-8");
    response
}

/// Form value with the name and the value trimmed.
///
/// `config::form_value` matches the raw name and does not trim. The trim
/// stays here so `confirm=crash`, `clear`, `promote`, and `reboot` still
/// match spaces around the token. A pair with no `=` is ignored.
pub(super) fn form_value<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    for pair in body.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let raw = config::form_value(body, name).unwrap_or(value);
        return Some(raw.trim());
    }
    None
}

struct Record {
    name: String,
    kind: String,
    value: String,
    ttl: u32,
}

fn load_records() -> Vec<Record> {
    let Some(text) = read_config(CONFIG_RECORDS) else {
        return Vec::new();
    };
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
            name: name.into(),
            kind: kind.into(),
            value: value.into(),
            ttl,
        });
    }
    records
}

fn http_info() -> u16 {
    let Some(text) = read_config(HTTP_INFO) else {
        return 80;
    };
    text.split_whitespace()
        .next()
        .and_then(|text| text.parse().ok())
        .unwrap_or(80)
}

fn read_config(num: u64) -> Option<String> {
    let mut buf = [0u8; 4096];
    let n = sys(num, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0);
    if n < 0 {
        return None;
    }
    core::str::from_utf8(&buf[..n as usize])
        .ok()
        .map(|text| text.into())
}

fn send_response(conn: i64, response: &HttpResponse) {
    let bytes = response.to_bytes();
    let _ = send_bytes(conn, &bytes);
}

fn send_bytes(conn: i64, bytes: &[u8]) -> bool {
    let mut off = 0;
    while off < bytes.len() {
        let end = (off + 1024).min(bytes.len());
        let n = sys(
            TCP_SEND,
            conn as u64,
            bytes[off..end].as_ptr() as u64,
            (end - off) as u64,
            0,
            0,
            0,
        );
        if n > 0 {
            off += n as usize;
        } else if n == EAGAIN {
            yield_now();
        } else {
            return false;
        }
    }
    true
}

fn log_download<'a>(request: &'a HttpRequest) -> Option<&'a str> {
    if request.method != HttpMethod::GET {
        return None;
    }
    let (path, query) = http_server::split_target(&request.path);
    if !query.split('&').any(|part| part == "download=1") {
        return None;
    }
    log_disk_name(path)
}

fn log_disk_name(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/logfiles/")?;
    if rest.len() > 12 || rest.is_empty() || rest.contains('/') {
        return None;
    }
    if rest == "LOG.TXT" {
        return Some(rest);
    }
    let num = rest.strip_prefix("LOG")?.strip_suffix(".TXT")?;
    if num.is_empty() || num.len() > 2 || num.starts_with('0') {
        return None;
    }
    if !num.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let n: u32 = num.parse().ok()?;
    if (1..=16).contains(&n) {
        Some(rest)
    } else {
        None
    }
}

fn handle_log_files(request: &HttpRequest, path: &str, query: &str) -> HttpResponse {
    if request.method != HttpMethod::GET {
        return HttpResponse::new(405, "Method Not Allowed");
    }
    if path == "/logfiles" {
        return log_file_index();
    }
    if query.split('&').any(|part| part == "download=1") {
        return HttpResponse::not_found();
    }
    match log_disk_name(path) {
        Some(name) => log_file_view(name),
        None => HttpResponse::not_found(),
    }
}

fn log_file_index() -> HttpResponse {
    let mut buf = [0u8; 512];
    let n = sys(
        LOG_FILE,
        0,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
        0,
    );
    let text = if n > 0 {
        core::str::from_utf8(&buf[..n as usize]).unwrap_or("")
    } else {
        ""
    };
    let mut rows = String::new();
    if text.is_empty() {
        rows.push_str("<p>No saved log files.</p>");
    } else {
        rows.push_str("<ul>");
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(name) = parts.next() else {
                continue;
            };
            if log_disk_name(&format!("/logfiles/{name}")).is_none() {
                continue;
            }
            let len = parts.next().unwrap_or("0");
            rows.push_str(&format!(
                "<li><a href=\"/logfiles/{name}\">{name}</a> ({len} bytes) <a href=\"/logfiles/{name}?download=1\">download</a></li>"
            ));
        }
        rows.push_str("</ul>");
    }
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Saved logs</title></head><body><h1>Saved logs</h1><p>Read only. LOG.TXT and the LOG1.TXT through LOG16.TXT archives from LOG.JSN.</p>{rows}<p><a href=\"/\">Home</a></p></body></html>"
    );
    html_response(&html)
}

fn log_file_view(name: &str) -> HttpResponse {
    const SHOW: usize = 24 * 1024;
    let mut body = String::new();
    let mut off = 0u64;
    let mut chunk = [0u8; 1024];
    loop {
        if body.len() >= SHOW {
            break;
        }
        let n = sys(
            LOG_FILE,
            1,
            name.as_ptr() as u64,
            name.len() as u64,
            chunk.as_mut_ptr() as u64,
            chunk.len() as u64,
            off,
        );
        if n < 0 {
            return HttpResponse::not_found();
        }
        if n == 0 {
            break;
        }
        let take = (n as usize).min(SHOW - body.len());
        let piece = alloc::string::String::from_utf8_lossy(&chunk[..take]);
        body.push_str(&piece);
        off += n as u64;
        if (n as usize) < chunk.len() {
            break;
        }
    }
    let more = if body.len() >= SHOW {
        "<p>Showing the first 24576 bytes. Use download for the rest.</p>"
    } else {
        ""
    };
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{name}</title></head><body><h1>{name}</h1><p><a href=\"/logfiles/{name}?download=1\">Download</a> · <a href=\"/logfiles\">All logs</a></p>{more}<pre>{}</pre></body></html>",
        html_escape(&body)
    );
    html_response(&html)
}

fn send_log_file(conn: i64, name: &str) {
    let len = sys(
        LOG_FILE,
        2,
        name.as_ptr() as u64,
        name.len() as u64,
        0,
        0,
        0,
    );
    if len < 0 {
        send_response(conn, &HttpResponse::not_found());
        return;
    }
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    if !send_bytes(conn, header.as_bytes()) {
        return;
    }
    let mut off = 0u64;
    let mut chunk = [0u8; 1024];
    loop {
        let n = sys(
            LOG_FILE,
            1,
            name.as_ptr() as u64,
            name.len() as u64,
            chunk.as_mut_ptr() as u64,
            chunk.len() as u64,
            off,
        );
        if n < 0 {
            let _ = send_bytes(conn, b"0\r\n\r\n");
            return;
        }
        if n == 0 {
            break;
        }
        let piece = &chunk[..n as usize];
        let prefix = format!("{:x}\r\n", piece.len());
        if !send_bytes(conn, prefix.as_bytes())
            || !send_bytes(conn, piece)
            || !send_bytes(conn, b"\r\n")
        {
            return;
        }
        off += n as u64;
        if (n as usize) < chunk.len() {
            break;
        }
    }
    let _ = send_bytes(conn, b"0\r\n\r\n");
}

fn pause_failed_login() {
    let end = time_ms().saturating_add(FAILED_LOGIN_DELAY_MS);
    while time_ms() < end {
        yield_now();
    }
}

/// A full job ring returns EAGAIN and puts the descriptor back. Leaving
/// that unread leaks the fd, so the close is tried again.
fn close_conn(conn: i64) {
    crate::syscall::close_tcp(conn);
}

fn exit(code: u64) -> ! {
    let _ = sys(EXIT, code, 0, 0, 0, 0, 0);
    loop {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    #[test]
    fn test_block_state_mapping_down() {
        // State 0 should map to "down"
        let buf = [0u8; 48];
        let json = block_json(&buf, true);
        assert!(json.contains(r#""block_state":"down""#));
        assert!(json.contains(r#""block_stage":"""#));
        assert!(json.contains(r#""block_percent":0"#));
    }

    #[test]
    fn test_block_state_mapping_loading() {
        // State 1 should map to "loading"
        let mut buf = [0u8; 48];
        buf[0] = 1;
        buf[1] = 1;
        buf[2] = 40;
        let json = block_json(&buf, true);
        assert!(json.contains(r#""block_state":"loading""#));
        assert!(json.contains(r#""block_stage":"reading cached lists""#));
        assert!(json.contains(r#""block_percent":40"#));
    }

    #[test]
    fn test_block_state_mapping_up() {
        // State 2 should map to "up" (not "busy"), and a leftover stage
        // sample must not stay in the document.
        let mut buf = [0u8; 48];
        buf[0] = 2;
        buf[1] = 2;
        buf[2] = 37;
        let json = block_json(&buf, true);
        assert!(json.contains(r#""block_state":"up""#));
        assert!(json.contains(r#""block_stage":"""#));
        assert!(json.contains(r#""block_percent":0"#));
        assert!(!json.contains("preparing to sort"));
    }

    #[test]
    fn listen_uses_the_configured_http_port() {
        assert_eq!(listen_port(80), 80);
        assert_eq!(listen_port(8080), 8080);
        assert_eq!(listen_port(0), 80);
        ACTIVE_HTTP_PORT.store(8080, Ordering::Release);
        assert_eq!(active_http_port(), 8080);
        ACTIVE_HTTP_PORT.store(0, Ordering::Release);
        assert_eq!(active_http_port(), 80);
        ACTIVE_HTTP_PORT.store(80, Ordering::Release);
        assert_eq!(active_http_port(), 80);
    }

    #[test]
    fn test_block_state_mapping_unknown() {
        // State 3+ should map to "down"
        let mut buf = [0u8; 48];
        buf[0] = 3;
        buf[1] = 4;
        buf[2] = 10;
        let json = block_json(&buf, true);
        assert!(json.contains(r#""block_state":"down""#));
        assert!(json.contains(r#""block_stage":"""#));
        assert!(json.contains(r#""block_percent":0"#));
    }

    #[test]
    fn test_block_stage_names() {
        let mut buf = [0u8; 48];
        buf[0] = 1;
        let names = [
            "",
            "reading cached lists",
            "preparing to sort",
            "sorting",
            "removing duplicates",
            "finishing",
        ];
        let mut code = 0u8;
        while (code as usize) < names.len() {
            buf[1] = code;
            buf[2] = 15;
            let json = block_json(&buf, false);
            if code == 0 {
                assert!(json.contains(r#""block_stage":"""#));
                assert!(json.contains(r#""block_percent":0"#));
            } else {
                let needle = format!(r#""block_stage":"{}""#, names[code as usize]);
                assert!(json.contains(&needle));
                assert!(json.contains(r#""block_percent":15"#));
            }
            code += 1;
        }
        buf[2] = 250;
        buf[1] = 3;
        let json = block_json(&buf, true);
        assert!(json.contains(r#""block_stage":"sorting""#));
        assert!(json.contains(r#""block_percent":100"#));
    }
}
