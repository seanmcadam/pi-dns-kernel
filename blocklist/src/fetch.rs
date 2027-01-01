//! URL, request, and response-body parsing for one list download.
//!
//! `block-el0` still opens TCP and TLS, resolves names, and follows the
//! redirect permit rules. This module only turns a URL into a request and
//! turns response bytes into a body or a `Location`. Header fields and
//! chunked decoding stay in [`crate::http`].

use alloc::string::String;
use alloc::vec::Vec;

/// GitHub's raw redirect carries about 5 KiB of response headers.
pub const HEADER_MAX: usize = 8192;

/// One `http://` or `https://` list URL after [`parse_list_url`].
///
/// `path` has no leading slash unless the URL path was empty, in which
/// case it is `"/"`. [`get_request`] puts the slash back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListUrl<'a> {
    pub https: bool,
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

/// How a download read ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// TLS close_notify. The bytes already received may be the whole body.
    Clean,
    /// Timeout or a broken record. A partial body must not be published.
    Fail,
}

/// Finished body, or a redirect the downloader may follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Done,
    Redirect(String),
}

/// `http://` or `https://`, then host, optional port, and path.
///
/// The scheme is case-sensitive. Port `0` is refused. A missing path is
/// `"/"`. CR or LF anywhere in `url` is refused so those bytes cannot
/// become extra request headers.
pub fn parse_list_url(url: &str) -> Result<ListUrl<'_>, &'static str> {
    if url.bytes().any(|byte| byte == b'\r' || byte == b'\n') {
        return Err("url");
    }
    let (https, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err("url");
    };
    let (authority, path) = match rest.split_once('/') {
        Some((host, path)) => (host, path),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.len() > 63 {
        return Err("host");
    }
    let (host, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        let port: u16 = port.parse().map_err(|_| "port")?;
        if port == 0 {
            return Err("port");
        }
        (host, port)
    } else {
        (authority, if https { 443 } else { 80 })
    };
    if host.is_empty() {
        return Err("host");
    }
    let path = if path.is_empty() { "/" } else { path };
    Ok(ListUrl {
        https,
        host,
        port,
        path,
    })
}

/// IPv4 literal for a list host. Exactly four decimal octets, each
/// `0..=255`, and no leading zeros except a lone `0`.
pub fn ipv4(text: &str) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4];
    let mut n = 0;
    for part in text.split('.') {
        if n == 4 {
            return None;
        }
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        ip[n] = part.parse().ok()?;
        n += 1;
    }
    if n == 4 {
        Some(ip)
    } else {
        None
    }
}

fn push_port(out: &mut Vec<u8>, port: u16) {
    let mut buf = [0u8; 5];
    let mut n = port;
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

/// HTTP/1.1 GET for `url`. Default ports stay off the `Host` line.
pub fn get_request(url: &ListUrl<'_>) -> Vec<u8> {
    let mut req = Vec::new();
    req.extend_from_slice(b"GET ");
    if url.path.starts_with('/') {
        req.extend_from_slice(url.path.as_bytes());
    } else {
        req.extend_from_slice(b"/");
        req.extend_from_slice(url.path.as_bytes());
    }
    req.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    req.extend_from_slice(url.host.as_bytes());
    let usual = if url.https { 443 } else { 80 };
    if url.port != usual {
        req.push(b':');
        push_port(&mut req, url.port);
    }
    req.extend_from_slice(b"\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n");
    req
}

/// Read response headers, then the body or a redirect `Location`.
pub fn http_body(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, Stop>,
    mut emit: impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = match read(&mut buf) {
            Ok(0) | Err(Stop::Clean) | Err(Stop::Fail) => return Err("http"),
            Ok(n) => n,
        };
        if raw.len() + n > HEADER_MAX {
            return Err("http");
        }
        raw.extend_from_slice(&buf[..n]);
        let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let headers = raw[..split].to_vec();
        let first = raw[split + 4..].to_vec();
        return match crate::http::status_kind(&headers) {
            crate::http::StatusKind::Redirect => {
                let loc = crate::http::header_value(&headers, "location").ok_or("redirect")?;
                let text = core::str::from_utf8(loc).map_err(|_| "redirect")?;
                Ok(Body::Redirect(String::from(text)))
            }
            crate::http::StatusKind::Other => Err("http"),
            crate::http::StatusKind::Ok => {
                if crate::http::chunked(&headers)? {
                    read_chunked(&first, &mut read, &mut emit)
                } else {
                    read_plain(
                        &first,
                        crate::content_length(&headers),
                        &mut read,
                        &mut emit,
                    )
                }
            }
        };
    }
}

fn read_plain(
    first: &[u8],
    expect: Option<usize>,
    read: &mut impl FnMut(&mut [u8]) -> Result<usize, Stop>,
    emit: &mut impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let mut got = 0usize;
    let mut take = first;
    if let Some(max) = expect {
        take = &take[..take.len().min(max)];
    }
    if !take.is_empty() {
        emit(take)?;
        got = take.len();
    }
    let mut buf = [0u8; 1024];
    loop {
        if expect.is_some_and(|max| got >= max) {
            return Ok(Body::Done);
        }
        match read(&mut buf) {
            Ok(0) | Err(Stop::Clean) => {
                return if crate::body_complete(expect, got, crate::ReadEnd::Clean) {
                    Ok(Body::Done)
                } else {
                    Err("short")
                };
            }
            Ok(n) => {
                let mut take = n;
                if let Some(max) = expect {
                    take = take.min(max.saturating_sub(got));
                }
                if take > 0 {
                    emit(&buf[..take])?;
                    got += take;
                }
            }
            Err(Stop::Fail) => return Err("io"),
        }
    }
}

fn read_chunked(
    first: &[u8],
    read: &mut impl FnMut(&mut [u8]) -> Result<usize, Stop>,
    emit: &mut impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let mut dec = crate::http::Chunked::new();
    if !first.is_empty() && dec.push(first, &mut *emit)? {
        return Ok(Body::Done);
    }
    let mut buf = [0u8; 1024];
    loop {
        match read(&mut buf) {
            Ok(0) | Err(Stop::Clean) => return Err("short"),
            Err(Stop::Fail) => return Err("io"),
            Ok(n) => {
                if dec.push(&buf[..n], &mut *emit)? {
                    return Ok(Body::Done);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn req(url: &str) -> Vec<u8> {
        get_request(&parse_list_url(url).unwrap())
    }

    fn collect(raw: &[u8]) -> Result<(Body, Vec<u8>), &'static str> {
        collect_reads(raw, raw.len().max(1))
    }

    fn collect_reads(raw: &[u8], step: usize) -> Result<(Body, Vec<u8>), &'static str> {
        let mut at = 0usize;
        let mut out = Vec::new();
        let body = http_body(
            |buf| {
                if at >= raw.len() {
                    return Ok(0);
                }
                let n = step.min(buf.len()).min(raw.len() - at);
                buf[..n].copy_from_slice(&raw[at..at + n]);
                at += n;
                Ok(n)
            },
            |part| {
                out.extend_from_slice(part);
                Ok(())
            },
        )?;
        Ok((body, out))
    }

    #[test]
    fn http_and_https_keep_default_ports_off_the_host_line() {
        let http = parse_list_url("http://example.com/hosts").unwrap();
        assert_eq!(
            http,
            ListUrl {
                https: false,
                host: "example.com",
                port: 80,
                path: "hosts",
            }
        );
        assert_eq!(
            get_request(&http),
            b"GET /hosts HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        let https = parse_list_url("https://example.com/hosts").unwrap();
        assert!(https.https);
        assert_eq!(https.port, 443);
        assert_eq!(
            get_request(&https),
            b"GET /hosts HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:80/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("https://example.com:443/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn explicit_ports_and_missing_path() {
        assert_eq!(parse_list_url("http://example.com").unwrap().path, "/");
        assert_eq!(
            req("http://example.com"),
            b"GET / HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(parse_list_url("http://example.com/").unwrap().path, "/");
        let p8080 = parse_list_url("http://example.com:8080/a").unwrap();
        assert_eq!(p8080.port, 8080);
        assert_eq!(
            get_request(&p8080),
            b"GET /a HTTP/1.1\r\nHost: example.com:8080\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("https://example.com:8443"),
            b"GET / HTTP/1.1\r\nHost: example.com:8443\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:443/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:443\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("https://example.com:80/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:80\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(parse_list_url("http://example.com:1/a").unwrap().port, 1);
        assert_eq!(
            req("http://example.com:1/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:1\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:65535/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:65535\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://10.0.2.2:18098/go"),
            b"GET /go HTTP/1.1\r\nHost: 10.0.2.2:18098\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn bad_ports_schemes_and_hosts() {
        assert_eq!(parse_list_url("http://example.com:0/a"), Err("port"));
        assert_eq!(parse_list_url("http://example.com:65536/a"), Err("port"));
        assert_eq!(parse_list_url("http://example.com:abc/a"), Err("port"));
        assert_eq!(parse_list_url("http://example.com:/a"), Err("port"));
        assert_eq!(parse_list_url("HTTP://example.com/a"), Err("url"));
        assert_eq!(parse_list_url("HTTPS://example.com/a"), Err("url"));
        assert_eq!(parse_list_url("example.com/a"), Err("url"));
        assert_eq!(parse_list_url("ftp://example.com/a"), Err("url"));
        assert_eq!(parse_list_url("http://"), Err("host"));
        assert_eq!(parse_list_url("https://"), Err("host"));
        assert_eq!(parse_list_url("http:///path"), Err("host"));
        assert_eq!(parse_list_url("http://:80/a"), Err("host"));
        let host63 = format!("http://{}/a", "a".repeat(63));
        assert_eq!(parse_list_url(&host63).unwrap().host.len(), 63);
        let host64 = format!("http://{}/a", "a".repeat(64));
        assert_eq!(parse_list_url(&host64), Err("host"));
        let with_port = format!("http://{}:8080/a", "a".repeat(59));
        assert_eq!(parse_list_url(&with_port), Err("host"));
    }

    #[test]
    fn query_userinfo_ipv6_and_literal_hosts() {
        let q = parse_list_url("http://example.com/a?x=1&y=2").unwrap();
        assert_eq!(q.path, "a?x=1&y=2");
        assert_eq!(
            get_request(&q),
            b"GET /a?x=1&y=2 HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        let no_slash = parse_list_url("http://example.com?x=1").unwrap();
        assert_eq!(no_slash.host, "example.com?x=1");
        assert_eq!(no_slash.path, "/");
        let user = parse_list_url("http://user@example.com/a").unwrap();
        assert_eq!(user.host, "user@example.com");
        assert_eq!(
            get_request(&user),
            b"GET /a HTTP/1.1\r\nHost: user@example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            parse_list_url("http://user:pass@example.com/a"),
            Err("port")
        );
        assert_eq!(parse_list_url("http://[::1]/a"), Err("port"));
        assert_eq!(parse_list_url("https://[2001:db8::1]/a"), Err("port"));
        let v6 = parse_list_url("http://[::1]:80/a").unwrap();
        assert_eq!(v6.host, "[::1]");
        assert_eq!(v6.port, 80);
        assert_eq!(
            get_request(&v6),
            b"GET /a HTTP/1.1\r\nHost: [::1]\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            parse_list_url("http://10.0.2.2/list").unwrap().host,
            "10.0.2.2"
        );
        assert_eq!(ipv4("10.0.2.2"), Some([10, 0, 2, 2]));
        assert_eq!(ipv4("example.com"), None);
        let long_path = format!("http://example.com/{}", "p".repeat(200));
        assert_eq!(parse_list_url(&long_path).unwrap().path.len(), 200);
        assert_eq!(
            parse_list_url("http://EXAMPLE.com/A").unwrap().host,
            "EXAMPLE.com"
        );
        assert_eq!(
            parse_list_url("http://example.com/a#frag").unwrap().path,
            "a#frag"
        );
        assert_eq!(parse_list_url("http://example.com:080/a").unwrap().port, 80);
        assert_eq!(parse_list_url("http://example.com:+80/a").unwrap().port, 80);
        let two_colons = parse_list_url("http://example.com:80:90/a").unwrap();
        assert_eq!(two_colons.host, "example.com:80");
        assert_eq!(two_colons.port, 90);
    }

    #[test]
    fn spaces_stay_and_crlf_cannot_enter_the_request() {
        let trail = parse_list_url("http://example.com/hosts ").unwrap();
        assert_eq!(trail.path, "hosts ");
        assert_eq!(
            get_request(&trail),
            b"GET /hosts  HTTP/1.1\r\nHost: example.com\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        let host_space = parse_list_url("http://example.com /hosts").unwrap();
        assert_eq!(host_space.host, "example.com ");
        assert_eq!(
            get_request(&host_space),
            b"GET /hosts HTTP/1.1\r\nHost: example.com \r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            parse_list_url("http://example.com/hosts\r\nX-Injected: 1"),
            Err("url")
        );
        assert_eq!(parse_list_url("http://h\r\nX:1:80/p"), Err("url"));
        assert_eq!(parse_list_url("http://example.com/list\nX: 1"), Err("url"));
        assert_eq!(parse_list_url("http://example.com/a\r\nb"), Err("url"));
        assert_eq!(parse_list_url("http://example.com/\r/hosts"), Err("url"));
        let built = get_request(&ListUrl {
            https: false,
            host: "example.com",
            port: 80,
            path: "hosts",
        });
        assert!(!built.windows(2).any(|window| window == b"\r\nX-"));
        assert_eq!(
            built
                .windows(4)
                .filter(|window| *window == b"\r\n\r\n")
                .count(),
            1
        );
    }

    #[test]
    fn ipv4_literals_reject_leading_zeros_and_junk() {
        assert_eq!(ipv4("0.0.0.0"), Some([0, 0, 0, 0]));
        assert_eq!(ipv4("255.255.255.255"), Some([255, 255, 255, 255]));
        assert_eq!(ipv4("1.2.3.4"), Some([1, 2, 3, 4]));
        assert_eq!(ipv4("01.2.3.4"), None);
        assert_eq!(ipv4("1.02.3.4"), None);
        assert_eq!(ipv4("1.2.3"), None);
        assert_eq!(ipv4("1.2.3.4.5"), None);
        assert_eq!(ipv4("1.2.3."), None);
        assert_eq!(ipv4(".1.2.3"), None);
        assert_eq!(ipv4(""), None);
        assert_eq!(ipv4("256.0.0.1"), None);
        assert_eq!(ipv4("1.2.3.4a"), None);
        assert_eq!(ipv4(" 1.2.3.4"), None);
    }

    #[test]
    fn get_request_puts_a_slash_on_a_bare_path() {
        let bare = ListUrl {
            https: false,
            host: "h",
            port: 80,
            path: "list",
        };
        assert_eq!(
            get_request(&bare),
            b"GET /list HTTP/1.1\r\nHost: h\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        let rooted = ListUrl {
            https: true,
            host: "h",
            port: 443,
            path: "/",
        };
        assert_eq!(
            get_request(&rooted),
            b"GET / HTTP/1.1\r\nHost: h\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:9/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:9\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:10/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:10\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:100/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:100\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            req("http://example.com:1000/a"),
            b"GET /a HTTP/1.1\r\nHost: example.com:1000\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn plain_body_honors_content_length_and_clean_close() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcdXXXX";
        let (body, out) = collect(raw).unwrap();
        assert_eq!(body, Body::Done);
        assert_eq!(out, b"abcd");
        let split = collect_reads(raw, 3).unwrap();
        assert_eq!(split.1, b"abcd");
        let no_len = b"HTTP/1.0 200 OK\r\n\r\nhello";
        let (body, out) = collect(no_len).unwrap();
        assert_eq!(body, Body::Done);
        assert_eq!(out, b"hello");
        let empty = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n leftover";
        let (body, out) = collect(empty).unwrap();
        assert_eq!(body, Body::Done);
        assert!(out.is_empty());
        let short = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc";
        assert_eq!(collect(short), Err("short"));
        let headers_only = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n";
        let mut at = 0usize;
        let err = http_body(
            |buf| {
                if at >= headers_only.len() {
                    return Err(Stop::Clean);
                }
                let n = buf.len().min(headers_only.len() - at);
                buf[..n].copy_from_slice(&headers_only[at..at + n]);
                at += n;
                Ok(n)
            },
            |_| Ok(()),
        );
        assert_eq!(err, Err("short"));
        let mut sent = false;
        let fail = http_body(
            |buf| {
                if !sent {
                    sent = true;
                    let raw = b"HTTP/1.1 200 OK\r\n\r\nab";
                    buf[..raw.len()].copy_from_slice(raw);
                    return Ok(raw.len());
                }
                Err(Stop::Fail)
            },
            |_| Ok(()),
        );
        assert_eq!(fail, Err("io"));
    }

    #[test]
    fn redirects_other_status_and_header_limits() {
        let raw = b"HTTP/1.1 302 Found\r\nLocation: https://cdn.example/a\r\n\r\n";
        let (body, out) = collect(raw).unwrap();
        assert_eq!(body, Body::Redirect(String::from("https://cdn.example/a")));
        assert!(out.is_empty());
        assert_eq!(collect(b"HTTP/1.1 302 Found\r\n\r\n"), Err("redirect"));
        let mut bad = b"HTTP/1.1 301 Moved\r\nLocation: ".to_vec();
        bad.extend_from_slice(&[0xff, 0xfe]);
        bad.extend_from_slice(b"\r\n\r\n");
        assert_eq!(collect(&bad), Err("redirect"));
        assert_eq!(collect(b"HTTP/1.1 404 Not Found\r\n\r\n"), Err("http"));
        assert_eq!(collect(b""), Err("http"));
        assert_eq!(http_body(|_| Err(Stop::Clean), |_| Ok(())), Err("http"));
        assert_eq!(http_body(|_| Err(Stop::Fail), |_| Ok(())), Err("http"));
        let mut huge = vec![b'A'; HEADER_MAX + 1];
        huge[..12].copy_from_slice(b"HTTP/1.1 200");
        assert_eq!(collect(&huge), Err("http"));
        assert_eq!(
            collect(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"),
            Err("http")
        );
        let emit_fail = http_body(
            {
                let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                let mut at = 0usize;
                move |buf| {
                    if at >= raw.len() {
                        return Ok(0);
                    }
                    let n = buf.len().min(raw.len() - at);
                    buf[..n].copy_from_slice(&raw[at..at + n]);
                    at += n;
                    Ok(n)
                }
            },
            |_| Err("size"),
        );
        assert_eq!(emit_fail, Err("size"));
    }

    #[test]
    fn chunked_body_and_decoder_edge_cases() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let (body, out) = collect(raw).unwrap();
        assert_eq!(body, Body::Done);
        assert_eq!(out, b"hello");
        let split = collect_reads(raw, 2).unwrap();
        assert_eq!(split.1, b"hello");
        let trail = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nlist\r\n0\r\nX-Ignore: 1\r\n\r\n";
        assert_eq!(collect(trail).unwrap().1, b"list");
        let ext =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;ext=1\r\nlist\r\n0\r\n\r\n";
        assert_eq!(collect(ext).unwrap().1, b"list");
        assert_eq!(
            collect(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"),
            Err("http")
        );
        assert_eq!(
            collect(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhelloXX"),
            Err("http")
        );
        assert_eq!(
            collect(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\nabc"),
            Err("short")
        );
        let mut nine = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        nine.extend_from_slice(b"123456789\r\n");
        assert_eq!(collect(&nine), Err("http"));
        let mut over = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        over.extend_from_slice(format!("{:x}\r\n", crate::LIST_MAX_BYTES + 1).as_bytes());
        assert_eq!(collect(&over), Err("http"));
        assert_eq!(
            collect(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").unwrap(),
            (Body::Done, Vec::new())
        );
        let mut sent = 0u8;
        let fail = http_body(
            |buf| {
                if sent == 0 {
                    sent = 1;
                    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab";
                    buf[..raw.len()].copy_from_slice(raw);
                    return Ok(raw.len());
                }
                Err(Stop::Fail)
            },
            |_| Ok(()),
        );
        assert_eq!(fail, Err("io"));
        let mut sent = 0u8;
        let clean = http_body(
            |buf| {
                if sent == 0 {
                    sent = 1;
                    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab";
                    buf[..raw.len()].copy_from_slice(raw);
                    return Ok(raw.len());
                }
                Err(Stop::Clean)
            },
            |_| Ok(()),
        );
        assert_eq!(clean, Err("short"));
        let emit_fail = http_body(
            {
                let raw =
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n";
                let mut at = 0usize;
                move |buf| {
                    if at >= raw.len() {
                        return Ok(0);
                    }
                    buf[0] = raw[at];
                    at += 1;
                    Ok(1)
                }
            },
            |_| Err("size"),
        );
        assert_eq!(emit_fail, Err("size"));
        let first_done =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n0\r\n\r\n";
        assert_eq!(collect(first_done).unwrap().1, b"x");
    }

    #[test]
    fn header_split_across_reads_and_body_after_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc";
        assert_eq!(collect_reads(raw, 1).unwrap().1, b"abc");
        let mut reads = 0u8;
        let done = http_body(
            |buf| {
                reads += 1;
                if reads == 1 {
                    let part = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab";
                    buf[..part.len()].copy_from_slice(part);
                    return Ok(part.len());
                }
                if reads == 2 {
                    buf[..3].copy_from_slice(b"cde");
                    return Ok(3);
                }
                Ok(0)
            },
            |_| Ok(()),
        );
        assert_eq!(done, Ok(Body::Done));
        let mut leftover = Vec::new();
        let mut reads = 0u8;
        http_body(
            |buf| {
                reads += 1;
                if reads == 1 {
                    let part = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nabEXTRA";
                    buf[..part.len()].copy_from_slice(part);
                    return Ok(part.len());
                }
                Ok(0)
            },
            |part| {
                leftover.extend_from_slice(part);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(leftover, b"ab");
    }
}
