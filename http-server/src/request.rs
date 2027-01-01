#[cfg(not(feature = "std"))]
use alloc::{
    str,
    string::{String, ToString},
    vec::Vec,
};

#[derive(Debug, PartialEq)]
pub enum HttpMethod {
    GET,
    POST,
    PUT,
    DELETE,
}

#[derive(Debug)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub path: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum ParseError {
    Invalid,
    Incomplete,
}

impl HttpRequest {
    pub fn parse(data: &[u8]) -> Result<Self, ParseError> {
        // Headers are text. The body is raw bytes: a firmware chunk is not
        // UTF-8, and requiring the whole request to be text rejected it.
        let pos = data
            .windows(4)
            .position(|mark| mark == b"\r\n\r\n")
            .ok_or(ParseError::Incomplete)?;
        let text = core::str::from_utf8(&data[..pos]).map_err(|_| ParseError::Invalid)?;
        let header_part = text;
        let body = data[pos + 4..].to_vec();

        let mut lines = header_part.lines();
        let request_line = lines.next().ok_or(ParseError::Invalid)?;

        // Parse request line
        let parts: Vec<&str> = request_line.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(ParseError::Invalid);
        }

        let method = match parts[0] {
            "GET" => HttpMethod::GET,
            "POST" => HttpMethod::POST,
            "PUT" => HttpMethod::PUT,
            "DELETE" => HttpMethod::DELETE,
            _ => return Err(ParseError::Invalid),
        };

        let path = parts[1].to_string();
        let version = parts[2].to_string();

        // Parse headers
        let mut headers = Vec::new();
        for line in lines {
            if let Some(pos) = line.find(':') {
                let key = line[..pos].trim().to_string();
                let value = line[pos + 1..].trim().to_string();
                headers.push((key, value));
            }
        }

        Ok(HttpRequest {
            method,
            path,
            version,
            headers,
            body,
        })
    }

    pub fn get_header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(data: &[u8]) -> HttpRequest {
        match HttpRequest::parse(data) {
            Ok(request) => request,
            Err(err) => panic!("parse failed: {err:?}"),
        }
    }

    #[test]
    fn parse_accepts_get_post_put_and_delete() {
        assert_eq!(parse_ok(b"GET / HTTP/1.1\r\n\r\n").method, HttpMethod::GET);
        assert_eq!(
            parse_ok(b"POST / HTTP/1.1\r\n\r\n").method,
            HttpMethod::POST
        );
        assert_eq!(parse_ok(b"PUT / HTTP/1.1\r\n\r\n").method, HttpMethod::PUT);
        assert_eq!(
            parse_ok(b"DELETE / HTTP/1.1\r\n\r\n").method,
            HttpMethod::DELETE
        );
    }

    #[test]
    fn parse_rejects_unknown_lowercase_and_empty_methods() {
        assert!(matches!(
            HttpRequest::parse(b"PATCH / HTTP/1.1\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b"get / HTTP/1.1\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b"HEAD / HTTP/1.1\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b" / HTTP/1.1\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b"\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
    }

    #[test]
    fn parse_rejects_a_request_line_missing_target_or_version() {
        assert!(matches!(
            HttpRequest::parse(b"GET\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET /status\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET /status HTTP/1.1 extra\r\n\r\n"),
            Err(ParseError::Invalid)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET  \r\n\r\n"),
            Err(ParseError::Invalid)
        ));
    }

    #[test]
    fn parse_accepts_extra_spaces_and_keeps_the_query_on_the_path() {
        let req = parse_ok(b"GET   /status?format=json&x=1   HTTP/1.1\r\n\r\n");
        assert_eq!(req.method, HttpMethod::GET);
        assert_eq!(req.path, "/status?format=json&x=1");
        assert_eq!(req.version, "HTTP/1.1");

        let req = parse_ok(b"GET\t/dns-query?dns=abc\tHTTP/1.0\r\n\r\n");
        assert_eq!(req.path, "/dns-query?dns=abc");
        assert_eq!(req.version, "HTTP/1.0");
    }

    #[test]
    fn parse_keeps_an_overlong_target() {
        let target = format!("/{}", "a".repeat(4096));
        let raw = format!("GET {target} HTTP/1.1\r\n\r\n");
        let req = parse_ok(raw.as_bytes());
        assert_eq!(req.path, target);
    }

    #[test]
    fn headers_are_case_insensitive_and_keep_duplicates() {
        let req = parse_ok(
            b"GET / HTTP/1.1\r\nHost: localhost\r\nHOST: other\r\nX-Empty:\r\nX-Pad:  value  \r\n\r\n",
        );
        assert_eq!(req.get_header("host"), Some("localhost"));
        assert_eq!(req.get_header("HOST"), Some("localhost"));
        assert_eq!(req.get_header("x-empty"), Some(""));
        assert_eq!(req.get_header("X-Pad"), Some("value"));
        assert_eq!(req.get_header("Missing"), None);
        assert_eq!(req.headers.len(), 4);
        assert_eq!(req.headers[1], ("HOST".into(), "other".into()));
    }

    #[test]
    fn parse_skips_a_header_line_without_a_colon() {
        let req = parse_ok(b"GET / HTTP/1.1\r\nHost: localhost\r\nnot-a-header\r\n\r\n");
        assert_eq!(req.get_header("Host"), Some("localhost"));
        assert_eq!(req.headers.len(), 1);
    }

    #[test]
    fn parse_does_not_unfold_obs_fold() {
        let req = parse_ok(b"GET / HTTP/1.1\r\nX-Long: one\r\n two\r\nHost: localhost\r\n\r\n");
        assert_eq!(req.get_header("X-Long"), Some("one"));
        assert_eq!(req.get_header("Host"), Some("localhost"));
        assert_eq!(req.headers.len(), 2);
    }

    #[test]
    fn parse_reports_incomplete_without_crlf_or_with_bare_lf() {
        assert!(matches!(
            HttpRequest::parse(b"GET / HTTP/1.1\r\nHost: localhost\r\n"),
            Err(ParseError::Incomplete)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET / HTTP/1.1\nHost: localhost\n\n"),
            Err(ParseError::Incomplete)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET / HTTP/1.1"),
            Err(ParseError::Incomplete)
        ));
        assert!(matches!(
            HttpRequest::parse(b""),
            Err(ParseError::Incomplete)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET"),
            Err(ParseError::Incomplete)
        ));
        assert!(matches!(
            HttpRequest::parse(b"GET / HTTP/1.1\r\n\r"),
            Err(ParseError::Incomplete)
        ));
    }

    #[test]
    fn parse_rejects_non_utf8_headers_and_keeps_a_binary_body() {
        let mut raw = b"POST /firmware/chunk HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec();
        raw.extend_from_slice(&[0xff, 0x00, 0xfe, b'\r', b'\n', b'\r', b'\n']);
        let req = parse_ok(&raw);
        assert_eq!(req.body, vec![0xff, 0x00, 0xfe, b'\r', b'\n', b'\r', b'\n']);

        let mut bad = b"GET / HTTP/1.1\r\nX: ".to_vec();
        bad.extend_from_slice(&[0xff, b'\r', b'\n', b'\r', b'\n']);
        assert!(matches!(HttpRequest::parse(&bad), Err(ParseError::Invalid)));
    }

    #[test]
    fn parse_keeps_many_headers() {
        let mut raw = String::from("GET / HTTP/1.1\r\n");
        for i in 0..64 {
            raw.push_str(&format!("X-{i}: {i}\r\n"));
        }
        raw.push_str("\r\n");
        let req = parse_ok(raw.as_bytes());
        assert_eq!(req.headers.len(), 64);
        assert_eq!(req.get_header("X-0"), Some("0"));
        assert_eq!(req.get_header("X-63"), Some("63"));
    }

    #[test]
    fn content_length_is_an_ordinary_header() {
        // Body limits and Content-Length checks live in the form parsers.
        // The request parser stores the header text and whatever bytes
        // followed the blank line.
        let absent = parse_ok(b"POST / HTTP/1.1\r\n\r\nabc");
        assert_eq!(absent.get_header("Content-Length"), None);
        assert_eq!(absent.body, b"abc");

        let zero = parse_ok(b"POST / HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(zero.get_header("Content-Length"), Some("0"));
        assert!(zero.body.is_empty());

        let mismatch = parse_ok(b"POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nabc");
        assert_eq!(mismatch.get_header("content-length"), Some("9"));
        assert_eq!(mismatch.body, b"abc");

        for value in ["-1", "nope", "999999999999999999999", "4097", ""] {
            let raw = format!("POST / HTTP/1.1\r\nContent-Length: {value}\r\n\r\nxx");
            let req = parse_ok(raw.as_bytes());
            assert_eq!(req.get_header("Content-Length"), Some(value));
            assert_eq!(req.body, b"xx");
        }
    }

    #[test]
    fn form_bodies_are_kept_as_raw_bytes() {
        // Form decoding (`+`, `%xx`, malformed `%`) lives in config, not here.
        let body = b"name=a+b&note=%2F&bad=%&trunc=%2&empty=&dup=1&dup=2";
        let mut raw = format!(
            "POST /block HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        let req = parse_ok(&raw);
        assert_eq!(req.body, body);
        assert_eq!(
            req.get_header("Content-Type"),
            Some("application/x-www-form-urlencoded")
        );
    }

    #[test]
    fn debug_impls_name_the_parsed_types() {
        let req = parse_ok(b"GET / HTTP/1.1\r\n\r\n");
        let rendered = format!("{req:?} {:?} {:?}", req.method, ParseError::Incomplete);
        assert!(rendered.contains("GET"));
        assert!(rendered.contains("Incomplete"));
        assert_eq!(format!("{:?}", ParseError::Invalid), "Invalid");
        assert_ne!(HttpMethod::GET, HttpMethod::POST);
    }
}
