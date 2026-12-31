#[cfg(not(feature = "std"))]
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

pub struct HttpResponse {
    pub status_code: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status_code: u16, status_text: &str) -> Self {
        Self {
            status_code,
            status_text: status_text.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn ok(body: &str) -> Self {
        let mut response = Self::new(200, "OK");
        response.set_body(body.as_bytes());
        response
    }

    pub fn not_found() -> Self {
        let mut response = Self::new(404, "Not Found");
        response.set_body(b"404 Not Found");
        response
    }

    pub fn unauthorized() -> Self {
        let mut response = Self::new(401, "Unauthorized");
        response.add_header("WWW-Authenticate", "Basic realm=\"DNS Server\"");
        response.set_body(b"401 Unauthorized");
        response
    }

    pub fn internal_error() -> Self {
        let mut response = Self::new(500, "Internal Server Error");
        response.set_body(b"500 Internal Server Error");
        response
    }

    pub fn add_header(&mut self, key: &str, value: &str) {
        self.headers.push((key.into(), value.into()));
    }

    pub fn set_body(&mut self, body: &[u8]) {
        self.body = body.to_vec();
        self.add_header("Content-Length", &self.body.len().to_string());
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut response =
            format!("HTTP/1.1 {} {}\r\n", self.status_code, self.status_text).into_bytes();

        let mut connection = false;
        for (key, value) in &self.headers {
            if key.eq_ignore_ascii_case("connection") {
                connection = true;
            }
            response.extend_from_slice(format!("{}: {}\r\n", key, value).as_bytes());
        }
        // The server closes after every response. Without this header a
        // client pipelines the next request onto a socket that is already
        // finished, and the retry sees a reset instead of a status line.
        if !connection {
            response.extend_from_slice(b"Connection: close\r\n");
        }

        response.extend_from_slice(b"\r\n");
        response.extend_from_slice(&self.body);

        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(response: &HttpResponse) -> String {
        String::from_utf8(response.to_bytes()).expect("response is text")
    }

    #[test]
    fn status_helpers_write_the_reason_and_body() {
        let ok = HttpResponse::ok("Hello");
        assert_eq!(ok.status_code, 200);
        assert_eq!(ok.status_text, "OK");
        assert_eq!(ok.body, b"Hello");
        let ok_text = text(&ok);
        assert!(ok_text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(ok_text.contains("Content-Length: 5\r\n"));
        assert!(ok_text.contains("Connection: close\r\n"));
        assert!(ok_text.ends_with("\r\n\r\nHello"));

        let missing = HttpResponse::not_found();
        assert_eq!(missing.status_code, 404);
        assert_eq!(missing.status_text, "Not Found");
        assert_eq!(missing.body, b"404 Not Found");
        assert!(text(&missing).starts_with("HTTP/1.1 404 Not Found\r\n"));

        let denied = HttpResponse::unauthorized();
        assert_eq!(denied.status_code, 401);
        assert_eq!(denied.status_text, "Unauthorized");
        assert_eq!(denied.body, b"401 Unauthorized");
        assert!(denied
            .headers
            .iter()
            .any(|(k, v)| k == "WWW-Authenticate" && v == "Basic realm=\"DNS Server\""));
        let denied_text = text(&denied);
        assert!(denied_text.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(denied_text.contains("WWW-Authenticate: Basic realm=\"DNS Server\"\r\n"));

        let failed = HttpResponse::internal_error();
        assert_eq!(failed.status_code, 500);
        assert_eq!(failed.status_text, "Internal Server Error");
        assert_eq!(failed.body, b"500 Internal Server Error");
        assert!(text(&failed).starts_with("HTTP/1.1 500 Internal Server Error\r\n"));
    }

    #[test]
    fn new_serializes_a_custom_status_without_a_body() {
        let response = HttpResponse::new(400, "Bad Request");
        assert!(response.body.is_empty());
        assert!(response.headers.is_empty());
        assert_eq!(
            text(&response),
            "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n"
        );

        let forbidden = HttpResponse::new(403, "Forbidden");
        assert!(text(&forbidden).starts_with("HTTP/1.1 403 Forbidden\r\n"));
    }

    #[test]
    fn add_header_serializes_content_type_and_other_fields() {
        let mut response = HttpResponse::ok("{}");
        response.add_header("Content-Type", "application/json");
        response.add_header("Cache-Control", "no-store");
        let rendered = text(&response);
        assert!(rendered.contains("Content-Type: application/json\r\n"));
        assert!(rendered.contains("Cache-Control: no-store\r\n"));
        assert!(rendered.contains("Content-Length: 2\r\n"));
    }

    #[test]
    fn set_body_records_the_length_including_empty_and_binary() {
        let mut empty = HttpResponse::new(204, "No Content");
        empty.set_body(b"");
        assert!(empty.body.is_empty());
        assert!(text(&empty).contains("Content-Length: 0\r\n"));
        assert!(text(&empty).ends_with("\r\n\r\n"));

        let mut binary = HttpResponse::new(200, "OK");
        binary.set_body(&[0x00, 0xff, b'\r', b'\n']);
        assert_eq!(binary.body, vec![0x00, 0xff, b'\r', b'\n']);
        let bytes = binary.to_bytes();
        assert!(bytes.ends_with(&[0x00, 0xff, b'\r', b'\n']));
        let header = String::from_utf8_lossy(&bytes);
        assert!(header.contains("Content-Length: 4\r\n"));
    }

    #[test]
    fn set_body_twice_appends_a_second_content_length() {
        let mut response = HttpResponse::ok("one");
        response.set_body(b"two-two");
        let rendered = text(&response);
        assert_eq!(rendered.matches("Content-Length:").count(), 2);
        assert!(rendered.contains("Content-Length: 3\r\n"));
        assert!(rendered.contains("Content-Length: 7\r\n"));
        assert!(rendered.ends_with("two-two"));
    }

    #[test]
    fn connection_header_match_is_case_insensitive() {
        let mut response = HttpResponse::ok("x");
        response.add_header("CONNECTION", "keep-alive");
        let rendered = text(&response);
        assert!(rendered.contains("CONNECTION: keep-alive\r\n"));
        assert!(!rendered.contains("Connection: close"));
    }

    #[test]
    fn a_large_body_near_the_upload_cap_keeps_its_length() {
        let body = "x".repeat(4096);
        let response = HttpResponse::ok(&body);
        assert_eq!(response.body.len(), 4096);
        let rendered = text(&response);
        assert!(rendered.contains("Content-Length: 4096\r\n"));
        assert!(rendered.ends_with(&body));

        let over = vec![b'y'; 4097];
        let mut response = HttpResponse::new(200, "OK");
        response.set_body(&over);
        assert_eq!(response.body.len(), 4097);
        assert!(String::from_utf8_lossy(&response.to_bytes()).contains("Content-Length: 4097\r\n"));
    }

    #[test]
    fn header_order_follows_insertion() {
        let mut response = HttpResponse::new(200, "OK");
        response.add_header("X-First", "1");
        response.set_body(b"z");
        response.add_header("X-Last", "2");
        let rendered = text(&response);
        let first = rendered.find("X-First: 1").unwrap();
        let length = rendered.find("Content-Length: 1").unwrap();
        let last = rendered.find("X-Last: 2").unwrap();
        assert!(first < length && length < last);
    }
}
