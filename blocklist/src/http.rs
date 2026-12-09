//! Redirect targets and chunked bodies for one list download.
//!
//! The downloader follows a short chain of redirects and refuses to leave
//! HTTPS. This module resolves the next URL. [`crate::redirect`] then
//! decides whether a different host may be connected, using the address
//! that connection would use. HTTP/1.1 servers may send the list as
//! chunked data with no Content-Length. Decoding happens here so the same
//! rules can be checked on the host.

use alloc::string::String;
use alloc::vec::Vec;

/// How many `Location` hops one download follows. The next response must be
/// the list. GitHub's raw URL is one hop, and an HTTP address that moves to
/// HTTPS is one more.
pub const REDIRECT_MAX: usize = 5;

/// Resolved target, including the scheme and a query. Longer than a
/// configured list URL because a redirect may add a CDN path.
pub const REDIRECT_URL_MAX: usize = 1024;

/// `200`, a redirect, or anything else (which the downloader does not save).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Ok,
    Redirect,
    Other,
}

/// Status token on the first line. `301`, `302`, `303`, `307`, and `308`
/// are followed. A `200` hidden in the reason phrase is not a success.
pub fn status_kind(headers: &[u8]) -> StatusKind {
    let Some(code) = status_code(headers) else {
        return StatusKind::Other;
    };
    match code {
        b"200" => StatusKind::Ok,
        b"301" | b"302" | b"303" | b"307" | b"308" => StatusKind::Redirect,
        _ => StatusKind::Other,
    }
}

fn status_code(headers: &[u8]) -> Option<&[u8]> {
    let line = line_at(headers, 0)?;
    let mut parts = line
        .split(|byte| *byte == b' ')
        .filter(|part| !part.is_empty());
    let _version = parts.next()?;
    let code = parts.next()?;
    if code.len() == 3 && code.iter().all(|byte| byte.is_ascii_digit()) {
        Some(code)
    } else {
        None
    }
}

/// First header value for `name`, without surrounding whitespace.
pub fn header_value<'a>(headers: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let key = name.as_bytes();
    let mut i = 0;
    while i < headers.len() {
        let start = i;
        let end = headers[i..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|rel| i + rel)
            .unwrap_or(headers.len());
        let mut line = &headers[start..end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        if line.len() > key.len() + 1
            && line[..key.len()].eq_ignore_ascii_case(key)
            && line[key.len()] == b':'
        {
            return Some(trim_ascii(&line[key.len() + 1..]));
        }
        if end == headers.len() {
            break;
        }
        i = end + 1;
    }
    None
}

/// `true` when the body is chunked. Any other transfer coding is refused.
pub fn chunked(headers: &[u8]) -> Result<bool, &'static str> {
    let Some(value) = header_value(headers, "transfer-encoding") else {
        return Ok(false);
    };
    let mut saw = false;
    for token in value.split(|byte| *byte == b',') {
        let token = trim_ascii(token);
        if token.is_empty() {
            continue;
        }
        if !token.eq_ignore_ascii_case(b"chunked") {
            return Err("http");
        }
        saw = true;
    }
    Ok(saw)
}

fn line_at(headers: &[u8], at: usize) -> Option<&[u8]> {
    if at >= headers.len() {
        return None;
    }
    let end = headers[at..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|rel| at + rel)
        .unwrap_or(headers.len());
    let mut line = &headers[at..end];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    Some(line)
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &bytes[start..end]
}

/// Streaming chunked-body decoder. `push` returns `Ok(true)` after the
/// zero chunk and its empty trailer line.
pub struct Chunked {
    state: ChunkState,
    hex: [u8; 8],
    hex_n: u8,
    skip_ext: bool,
    left: usize,
    line_mark: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    Size,
    Data,
    DataCr,
    DataLf,
    Trailer,
    Done,
}

impl Chunked {
    pub fn new() -> Self {
        Self {
            state: ChunkState::Size,
            hex: [0; 8],
            hex_n: 0,
            skip_ext: false,
            left: 0,
            line_mark: true,
        }
    }

    pub fn push(
        &mut self,
        mut input: &[u8],
        mut emit: impl FnMut(&[u8]) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        while !input.is_empty() {
            if self.state == ChunkState::Done {
                return Ok(true);
            }
            match self.state {
                ChunkState::Size => {
                    let byte = input[0];
                    input = &input[1..];
                    if self.skip_ext {
                        if byte == b'\n' {
                            self.finish_size()?;
                        }
                        continue;
                    }
                    match byte {
                        b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' => {
                            if self.hex_n as usize == self.hex.len() {
                                return Err("http");
                            }
                            self.hex[self.hex_n as usize] = byte;
                            self.hex_n += 1;
                        }
                        b';' => {
                            if self.hex_n == 0 {
                                return Err("http");
                            }
                            self.skip_ext = true;
                        }
                        b'\r' => {}
                        b'\n' => self.finish_size()?,
                        _ => return Err("http"),
                    }
                }
                ChunkState::Data => {
                    let take = self.left.min(input.len());
                    emit(&input[..take])?;
                    input = &input[take..];
                    self.left -= take;
                    if self.left == 0 {
                        self.state = ChunkState::DataCr;
                    }
                }
                ChunkState::DataCr => {
                    if input[0] != b'\r' {
                        return Err("http");
                    }
                    input = &input[1..];
                    self.state = ChunkState::DataLf;
                }
                ChunkState::DataLf => {
                    if input[0] != b'\n' {
                        return Err("http");
                    }
                    input = &input[1..];
                    self.state = ChunkState::Size;
                    self.hex_n = 0;
                    self.skip_ext = false;
                }
                ChunkState::Trailer => {
                    let byte = input[0];
                    input = &input[1..];
                    if byte == b'\n' {
                        if self.line_mark {
                            self.state = ChunkState::Done;
                        }
                        self.line_mark = true;
                    } else if byte != b'\r' {
                        self.line_mark = false;
                    }
                }
                ChunkState::Done => return Ok(true),
            }
        }
        Ok(self.state == ChunkState::Done)
    }

    fn finish_size(&mut self) -> Result<(), &'static str> {
        if self.hex_n == 0 {
            return Err("http");
        }
        let text = core::str::from_utf8(&self.hex[..self.hex_n as usize]).map_err(|_| "http")?;
        let size = usize::from_str_radix(text, 16).map_err(|_| "http")?;
        if size > crate::LIST_MAX_BYTES {
            return Err("http");
        }
        self.skip_ext = false;
        self.hex_n = 0;
        if size == 0 {
            self.state = ChunkState::Trailer;
            self.line_mark = true;
        } else {
            self.left = size;
            self.state = ChunkState::Data;
        }
        Ok(())
    }
}

impl Default for Chunked {
    fn default() -> Self {
        Self::new()
    }
}

/// `location` applied to `current`. `https_only` is set once any hop was
/// HTTPS, so a later `http://` target is refused.
pub fn resolve_redirect(
    current: &str,
    location: &str,
    https_only: bool,
) -> Result<String, &'static str> {
    let location = location.split('#').next().unwrap_or("").trim();
    if location.is_empty() || location.len() > REDIRECT_URL_MAX {
        return Err("redirect");
    }
    if location
        .bytes()
        .any(|byte| !(0x21..0x7f).contains(&byte) || byte == b'\\')
    {
        return Err("redirect");
    }
    let base = parse_abs(current)?;
    if let Some(rest) = strip_scheme(location, "https://") {
        return finish(true, rest, https_only);
    }
    if let Some(rest) = strip_scheme(location, "http://") {
        return finish(false, rest, https_only);
    }
    if let Some(rest) = location.strip_prefix("//") {
        return finish(base.https, rest, https_only);
    }
    if let Some(query) = location.strip_prefix('?') {
        let merged = merge_query(&base, query);
        return build(
            base.https,
            base.host,
            base.port,
            &remove_dots(&merged)?,
            https_only,
        );
    }
    let (path, query) = split_query(location);
    let merged = if path.starts_with('/') {
        join_query(path, query)
    } else if path.is_empty() {
        return Err("redirect");
    } else {
        join_query(&merge_relative(base.path, path)?, query)
    };
    build(
        base.https,
        base.host,
        base.port,
        &remove_dots(&merged)?,
        https_only,
    )
}

struct Abs<'a> {
    https: bool,
    host: &'a str,
    port: Option<u16>,
    path: &'a str,
}

fn parse_abs(url: &str) -> Result<Abs<'_>, &'static str> {
    let (https, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err("redirect");
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = split_host(authority)?;
    Ok(Abs {
        https,
        host,
        port,
        path,
    })
}

fn strip_scheme<'a>(location: &'a str, scheme: &str) -> Option<&'a str> {
    if location.len() >= scheme.len()
        && location.as_bytes()[..scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
    {
        Some(&location[scheme.len()..])
    } else {
        None
    }
}

fn finish(https: bool, rest: &str, https_only: bool) -> Result<String, &'static str> {
    if rest.is_empty() || rest.contains('@') {
        return Err("redirect");
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => {
            let (authority, query) = split_query(rest);
            let (host, port) = split_host(authority)?;
            let path = match query {
                Some(query) => join_query("/", Some(query)),
                None => String::from("/"),
            };
            return build(https, host, port, &path, https_only);
        }
    };
    let (path, query) = split_query(path);
    let path = if path.is_empty() { "/" } else { path };
    let (host, port) = split_host(authority)?;
    let joined = join_query(path, query);
    build(https, host, port, &remove_dots(&joined)?, https_only)
}

fn split_host(authority: &str) -> Result<(&str, Option<u16>), &'static str> {
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return Err("redirect");
    }
    let (host, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("redirect");
        }
        let port: u16 = port.parse().map_err(|_| "redirect")?;
        if port == 0 {
            return Err("redirect");
        }
        (host, Some(port))
    } else {
        (authority, None)
    };
    if host.is_empty() || host.len() > 63 || host.bytes().any(|byte| byte == b'/') {
        return Err("redirect");
    }
    Ok((host, port))
}

fn split_query(text: &str) -> (&str, Option<&str>) {
    match text.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (text, None),
    }
}

fn join_query(path: &str, query: Option<&str>) -> String {
    let mut out = String::from(path);
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out
}

fn merge_query(base: &Abs<'_>, query: &str) -> String {
    let path = split_query(base.path).0;
    join_query(path, Some(query))
}

fn merge_relative(base_path: &str, rel: &str) -> Result<String, &'static str> {
    let (base_path, _) = split_query(base_path);
    let dir = match base_path.rfind('/') {
        Some(index) => &base_path[..=index],
        None => "/",
    };
    let mut out = String::from(dir);
    out.push_str(rel);
    Ok(out)
}

fn remove_dots(path: &str) -> Result<String, &'static str> {
    let (path, query) = split_query(path);
    if !path.starts_with('/') {
        return Err("redirect");
    }
    let keep_slash = path.ends_with('/') && path != "/";
    let mut segs: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            segs.pop();
            continue;
        }
        segs.push(seg);
    }
    let mut out = String::from("/");
    for (index, seg) in segs.iter().enumerate() {
        if index > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    if keep_slash && out != "/" {
        out.push('/');
    }
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    Ok(out)
}

fn build(
    https: bool,
    host: &str,
    port: Option<u16>,
    path: &str,
    https_only: bool,
) -> Result<String, &'static str> {
    if https_only && !https {
        return Err("downgrade");
    }
    if host.is_empty() || host.len() > 63 {
        return Err("redirect");
    }
    let mut out = String::new();
    out.push_str(if https { "https://" } else { "http://" });
    out.push_str(host);
    if let Some(port) = port {
        let usual = if https { 443 } else { 80 };
        if port != usual {
            out.push(':');
            let mut buf = [0u8; 8];
            let end = minfmt::push_dec(&mut buf, 0, port as u64);
            out.push_str(core::str::from_utf8(&buf[..end]).map_err(|_| "redirect")?);
        }
    }
    if path.is_empty() {
        out.push('/');
    } else if path.starts_with('/') {
        out.push_str(path);
    } else {
        out.push('/');
        out.push_str(path);
    }
    if out.len() > REDIRECT_URL_MAX {
        return Err("redirect");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_token_is_not_the_reason_phrase() {
        assert_eq!(
            status_kind(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n"),
            StatusKind::Ok
        );
        assert_eq!(status_kind(b"HTTP/1.0 301 Moved\r\n"), StatusKind::Redirect);
        assert_eq!(status_kind(b"HTTP/1.1 302 Found\r\n"), StatusKind::Redirect);
        assert_eq!(
            status_kind(b"HTTP/1.1 303 See Other\r\n"),
            StatusKind::Redirect
        );
        assert_eq!(
            status_kind(b"HTTP/1.1 307 Temporary\r\n"),
            StatusKind::Redirect
        );
        assert_eq!(
            status_kind(b"HTTP/1.1 308 Permanent\r\n"),
            StatusKind::Redirect
        );
        assert_eq!(status_kind(b"HTTP/1.1 404 Not 200\r\n"), StatusKind::Other);
        assert_eq!(
            status_kind(b"HTTP/1.1 400 Bad Request\r\n"),
            StatusKind::Other
        );
        assert_eq!(status_kind(b"not http"), StatusKind::Other);
    }

    #[test]
    fn location_and_chunked_headers() {
        let headers =
            b"HTTP/1.1 302 Found\r\nLocation: https://cdn.example/a\r\nX-Location: no\r\n";
        assert_eq!(
            header_value(headers, "location"),
            Some(b"https://cdn.example/a".as_slice())
        );
        assert_eq!(
            header_value(
                b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n",
                "Transfer-Encoding"
            ),
            Some(b"chunked".as_slice())
        );
        assert_eq!(chunked(b"HTTP/1.0 200 OK\r\n\r\n"), Ok(false));
        assert_eq!(
            chunked(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n"),
            Ok(true)
        );
        assert_eq!(
            chunked(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n"),
            Err("http")
        );
    }

    #[test]
    fn redirects_cross_host_and_stay_on_https() {
        assert_eq!(REDIRECT_MAX, 5);
        assert_eq!(
            resolve_redirect(
                "https://github.com/StevenBlack/hosts/raw/master/hosts",
                "https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts",
                true,
            )
            .unwrap(),
            "https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts"
        );
        assert_eq!(
            resolve_redirect(
                "http://someonewhocares.org/hosts/zero/hosts",
                "https://someonewhocares.org/hosts/zero/hosts",
                false,
            )
            .unwrap(),
            "https://someonewhocares.org/hosts/zero/hosts"
        );
        assert_eq!(
            resolve_redirect("https://lists.example/a", "http://lists.example/a", true,),
            Err("downgrade")
        );
        assert_eq!(
            resolve_redirect("http://h.example/a", "http://other.example/b", false).unwrap(),
            "http://other.example/b"
        );
        assert_eq!(
            resolve_redirect(
                "http://10.0.2.2:18098/go",
                "http://10.0.2.2:18099/mid",
                false
            )
            .unwrap(),
            "http://10.0.2.2:18099/mid"
        );
        assert_eq!(
            resolve_redirect("http://10.0.2.2:18099/mid", "/final", false).unwrap(),
            "http://10.0.2.2:18099/final"
        );
        assert_eq!(
            resolve_redirect("https://h.example:8443/a/b", "c", true).unwrap(),
            "https://h.example:8443/a/c"
        );
        assert_eq!(
            resolve_redirect("http://h.example/a/b/c", "../d", false).unwrap(),
            "http://h.example/a/d"
        );
        assert_eq!(
            resolve_redirect("https://h.example/a/b?x=1", "?y=2", true).unwrap(),
            "https://h.example/a/b?y=2"
        );
        assert_eq!(
            resolve_redirect("http://h.example/a", "//cdn.example/b#frag", false).unwrap(),
            "http://cdn.example/b"
        );
        assert_eq!(
            resolve_redirect("https://h.example/a", "https://user:pass@h.example/a", true),
            Err("redirect")
        );
        assert_eq!(
            resolve_redirect("https://h.example/a", "", true),
            Err("redirect")
        );
        assert_eq!(
            resolve_redirect("http://h.example/dir/", "list.txt", false).unwrap(),
            "http://h.example/dir/list.txt"
        );
    }

    #[test]
    fn chunked_body_survives_a_split_read() {
        let raw = b"a\r\n0.0.0.0 ad\r\n1f\r\ns.example\n0.0.0.0 kept.example\n\r\n0\r\n\r\n";
        let mut dec = Chunked::new();
        let mut out = Vec::new();
        let mut at = 0;
        let mut done = false;
        while at < raw.len() {
            let end = (at + 3).min(raw.len());
            done = dec
                .push(&raw[at..end], |part| {
                    out.extend_from_slice(part);
                    Ok(())
                })
                .unwrap();
            at = end;
        }
        assert!(done);
        assert_eq!(out, b"0.0.0.0 ads.example\n0.0.0.0 kept.example\n");
        let mut one = Chunked::new();
        let mut full = Vec::new();
        assert!(one
            .push(b"5\r\nhello\r\n0\r\nX-Ignore: 1\r\n\r\n", |part| {
                full.extend_from_slice(part);
                Ok(())
            })
            .unwrap());
        assert_eq!(full, b"hello");
        let mut ext = Chunked::new();
        let mut body = Vec::new();
        assert!(ext
            .push(b"4;ext=1\r\nlist\r\n0\r\n\r\n", |part| {
                body.extend_from_slice(part);
                Ok(())
            })
            .unwrap());
        assert_eq!(body, b"list");
        let mut bad = Chunked::new();
        assert!(bad.push(b"zz\r\n", |_| Ok(())).is_err());
        let mut short = Chunked::new();
        assert!(!short.push(b"5\r\nabc", |_| Ok(())).unwrap());
    }
}
