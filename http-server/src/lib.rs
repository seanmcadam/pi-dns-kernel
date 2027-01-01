#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(feature = "std")]
extern crate std;

#[cfg(not(feature = "std"))]
extern crate alloc;

mod auth;
mod firmware;
mod form;
mod format;
mod request;
mod response;

pub use auth::*;
pub use firmware::*;
pub use form::*;
pub use format::*;
pub use request::*;
pub use response::*;

/// Default HTTP listen port. Config and the settings page use the same value.
pub const HTTP_PORT_DEFAULT: u16 = 80;

/// Listen port from config. Port 0 is not a TCP listen port, so it falls
/// back to [`HTTP_PORT_DEFAULT`].
pub fn listen_port(configured: u16) -> u16 {
    if configured == 0 {
        HTTP_PORT_DEFAULT
    } else {
        configured
    }
}

/// Status-page helpers. The page calls these after it parses `/json/status`.
/// Upstream rows are a table. The whole document is indented into a `<pre>`.
pub const STATUS_SCRIPT: &str = r#"
function renderUpstreams(list) {
  var el = document.getElementById("upstreams");
  if (!el) return;
  while (el.firstChild) el.removeChild(el.firstChild);
  if (!list || !list.length) {
    el.textContent = "none";
    return;
  }
  var table = document.createElement("table");
  var head = document.createElement("tr");
  ["Address", "Status"].forEach(function(name) {
    var th = document.createElement("th");
    th.textContent = name;
    head.appendChild(th);
  });
  table.appendChild(head);
  for (var i = 0; i < list.length; i++) {
    var entry = list[i] || {};
    var row = document.createElement("tr");
    var ip = document.createElement("td");
    ip.textContent = entry.ip || "";
    var state = document.createElement("td");
    state.textContent = entry.up ? "up" : "down";
    row.appendChild(ip);
    row.appendChild(state);
    table.appendChild(row);
  }
  el.appendChild(table);
}
function prettyStatus(d) {
  var el = document.getElementById("status_json");
  if (el) el.textContent = JSON.stringify(d, null, 2);
}
"#;

/// Path and query from a request target. The query is empty when there is none.
pub fn split_target(target: &str) -> (&str, &str) {
    match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    }
}

/// Browsers send `Accept: text/html`. Scripts and `format=json` stay on JSON.
/// `format=html` forces the page. `*/*` alone does not.
pub fn wants_html(query: &str, accept: Option<&str>) -> bool {
    if query_is(query, "format", "json") {
        return false;
    }
    if query_is(query, "format", "html") {
        return true;
    }
    match accept {
        Some(accept) => {
            let lower = accept.to_ascii_lowercase();
            lower.split(',').any(|part| {
                let media = part.split(';').next().unwrap_or("").trim();
                media == "text/html"
            })
        }
        None => false,
    }
}

fn query_is(query: &str, key: &str, value: &str) -> bool {
    query.split('&').any(|part| {
        let (got_key, got_value) = part.split_once('=').unwrap_or((part, ""));
        got_key == key && got_value == value
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_get_request() {
        let data = b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let req = HttpRequest::parse(data).expect("Failed to parse request");

        assert_eq!(req.method, HttpMethod::GET);
        assert_eq!(req.path, "/status");
        assert_eq!(req.version, "HTTP/1.1");
    }

    #[test]
    fn test_parse_post_request() {
        let data = b"POST /config HTTP/1.1\r\nHost: localhost\r\nContent-Length: 13\r\n\r\n{\"key\":\"val\"}";
        let req = HttpRequest::parse(data).expect("Failed to parse request");

        assert_eq!(req.method, HttpMethod::POST);
        assert_eq!(req.path, "/config");
        assert_eq!(req.body, b"{\"key\":\"val\"}");
    }

    #[test]
    fn test_build_response() {
        let response = HttpResponse::ok("Hello, world!");
        let bytes = response.to_bytes();
        let output = String::from_utf8_lossy(&bytes);

        assert!(output.contains("HTTP/1.1 200 OK"));
        assert!(output.contains("Connection: close"));
        assert!(output.contains("Hello, world!"));
    }

    #[test]
    fn an_explicit_connection_header_is_kept() {
        let mut response = HttpResponse::ok("x");
        response.add_header("Connection", "keep-alive");
        let bytes = response.to_bytes();
        let output = String::from_utf8_lossy(&bytes);
        assert!(output.contains("Connection: keep-alive"));
        assert_eq!(output.matches("Connection:").count(), 1);
    }

    #[test]
    fn accept_negotiation_keeps_scripts_on_json() {
        assert!(!wants_html("", None));
        assert!(!wants_html("", Some("*/*")));
        assert!(!wants_html("", Some("application/json")));
        assert!(wants_html("", Some("text/html")));
        assert!(wants_html(
            "",
            Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        ));
        assert!(!wants_html("format=json", Some("text/html")));
        assert!(wants_html("format=html", None));
        assert!(wants_html("format=html&x=1", Some("application/json")));
        let (path, query) = split_target("/status?format=json");
        assert_eq!(path, "/status");
        assert_eq!(query, "format=json");
        assert_eq!(split_target("/json/status"), ("/json/status", ""));
    }

    #[test]
    fn split_target_keeps_the_first_question_mark() {
        assert_eq!(split_target("/status?"), ("/status", ""));
        assert_eq!(split_target("/status?a=1?b=2"), ("/status", "a=1?b=2"));
        assert_eq!(split_target("?format=html"), ("", "format=html"));
        assert_eq!(split_target(""), ("", ""));
    }

    #[test]
    fn wants_html_reads_query_pairs_and_accept_tokens() {
        assert!(!wants_html("format", None));
        assert!(wants_html("format", Some("text/html")));
        assert!(!wants_html("format=htmlx", None));
        assert!(wants_html("x=1&format=html", None));
        assert!(!wants_html("format=json&format=html", Some("text/html")));
        assert!(wants_html("", Some("TEXT/HTML")));
        assert!(wants_html("", Some("application/json, text/html;q=0.8")));
        assert!(!wants_html("", Some("text/htmlx")));
        assert!(!wants_html("other=html", None));
        assert!(STATUS_SCRIPT.contains("prettyStatus"));
        assert!(STATUS_SCRIPT.contains("renderUpstreams"));
    }

    #[test]
    fn listen_port_keeps_a_configured_port() {
        assert_eq!(listen_port(80), 80);
        assert_eq!(listen_port(8080), 8080);
        assert_eq!(listen_port(1), 1);
        assert_eq!(listen_port(65535), 65535);
    }

    #[test]
    fn listen_port_falls_back_from_zero() {
        assert_eq!(listen_port(0), HTTP_PORT_DEFAULT);
        assert_eq!(HTTP_PORT_DEFAULT, 80);
    }
}
