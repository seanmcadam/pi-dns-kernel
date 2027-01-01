//! Request assembly and form parsers used by the EL0 HTTP task.
//!
//! Header and body ceilings, Content-Length, form fields, block-page
//! edits, and log-file names live here so host tests can run them. The
//! recv loop, CSRF token fetch, and every syscall stay in EL0.

#[cfg(not(feature = "std"))]
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use crate::{HttpMethod, HttpRequest, HttpResponse};

/// Headers stay inside this until `Authorization` has been checked.
/// A caller that is not logged in cannot make a worker hold a large body.
pub const HEADER_LIMIT: usize = 4096;

/// Default body ceiling after login. Matches `config::UPLOAD_MAX`.
pub const UPLOAD_MAX: usize = 4096;

/// Raw `BLOCK.JSN` upload ceiling. Matches `config::BLOCK_DOC_MAX`.
pub const BLOCK_DOC_MAX: usize = 32 * 1024;

/// Raw `adlists.list` paste ceiling. Matches `config::ADLISTS_TEXT_MAX`.
pub const ADLISTS_TEXT_MAX: usize = 16 * 1024;

/// Firmware chunk ceiling. The page posts raw 16 KiB pieces.
pub const FIRMWARE_CHUNK_MAX: usize = 16 * 1024;

/// Index of the `\r\n\r\n` header terminator, or `None` when it is missing.
pub fn header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|mark| mark == b"\r\n\r\n")
}

/// Parsed `Content-Length`. Missing, non-numeric, negative, and overflowing
/// values are treated as absent so the leftover bytes become the body.
pub fn content_length(request: &HttpRequest) -> Option<usize> {
    request
        .get_header("Content-Length")
        .and_then(|value| value.parse().ok())
}

/// True when `Content-Type` names `application/x-www-form-urlencoded`.
pub fn form_body(request: &HttpRequest) -> bool {
    request.get_header("Content-Type").is_some_and(|value| {
        value
            .to_ascii_lowercase()
            .contains("application/x-www-form-urlencoded")
    })
}

/// Body ceiling after the caller is logged in.
///
/// A raw `BLOCK.JSN` upload is [`BLOCK_DOC_MAX`]. The larger allowance is
/// only for a percent-encoded form, which is what the paste box submits.
/// An `adlists.list` paste is the same idea on its own route: the raw file
/// is [`ADLISTS_TEXT_MAX`], and the form is about three times that.
pub fn body_limit(path: &str, form: bool) -> usize {
    if path == "/firmware/chunk" {
        FIRMWARE_CHUNK_MAX
    } else if path == "/config/file/block" {
        if form {
            BLOCK_DOC_MAX * 3 + 256
        } else {
            BLOCK_DOC_MAX
        }
    } else if path == "/block/import" {
        if form {
            ADLISTS_TEXT_MAX * 3 + 256
        } else {
            ADLISTS_TEXT_MAX
        }
    } else {
        UPLOAD_MAX
    }
}

/// 400 response whose body names the ceiling that was exceeded.
pub fn oversize_response(path: &str) -> HttpResponse {
    let mut response = HttpResponse::new(400, "Bad Request");
    if path == "/config/file/block" {
        response.set_body(b"block config exceeds 32768 bytes");
    } else if path == "/block/import" {
        let message = format!("adlists: exceeds {} bytes", ADLISTS_TEXT_MAX);
        response.set_body(message.as_bytes());
    } else if path == "/firmware/chunk" {
        response.set_body(b"firmware chunk exceeds 16384 bytes");
    } else {
        response.set_body(b"upload exceeds 4096 bytes");
    }
    response
}

/// Raw form value. The name is matched as written, and a pair with no `=`
/// is treated as that name with an empty value. Same rule as `config::form_value`.
fn raw_form_value<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    for pair in body.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if name == key {
            return Some(value);
        }
    }
    None
}

/// Form value with the name and the value trimmed.
///
/// `config::form_value` matches the raw name and does not trim. The trim
/// stays here so `confirm=crash`, `clear`, `promote`, and `reboot` still
/// match spaces around the token. A pair with no `=` is ignored.
pub fn form_field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    for pair in body.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let raw = raw_form_value(body, name).unwrap_or(value);
        return Some(raw.trim());
    }
    None
}

fn hex_byte(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(String::from("malformed form")),
    }
}

/// Percent-decode one form value. `+` is a space. The result must fit in
/// [`UPLOAD_MAX`]. Same algorithm and error text as `config::decode_form_value`.
fn decode_form_value(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if out.len() >= UPLOAD_MAX {
            return Err(format!("upload exceeds {UPLOAD_MAX} bytes"));
        }
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_byte(bytes[i + 1])?;
                let lo = hex_byte(bytes[i + 2])?;
                out.push(hi << 4 | lo);
                i += 3;
            }
            b'%' => return Err(String::from("malformed form")),
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| String::from("malformed form"))
}

/// Decoded form field. A missing key is the empty string.
pub fn form_decoded(body: &str, key: &str) -> Result<String, String> {
    let raw = form_field(body, key).unwrap_or("");
    decode_form_value(raw)
}

/// `0` or `1`. Any other token is out of bounds.
pub fn form_flag(body: &str, key: &str) -> Result<bool, String> {
    match form_field(body, key).unwrap_or("") {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("{key} out of bounds")),
    }
}

/// Decimal `u64`. Empty, signed, and overflowing tokens are out of bounds.
pub fn form_number(body: &str, key: &str) -> Result<u64, String> {
    form_field(body, key)
        .unwrap_or("")
        .parse()
        .map_err(|_| format!("{key} out of bounds"))
}

/// Allow-list names separated by newline, carriage return, or comma.
pub fn split_allow(text: &str) -> Vec<String> {
    text.split(['\n', '\r', ','])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// A change from the block page. EL0 maps this onto `config::BlockEdit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockEdit {
    Settings {
        enabled: bool,
        refresh_secs: u64,
        allow: Vec<String>,
    },
    Add {
        url: String,
        note: String,
        enabled: bool,
    },
    Remove {
        url: String,
    },
    Note {
        url: String,
        note: String,
    },
    ListEnabled {
        url: String,
        enabled: bool,
    },
}

/// Parse a block-page form. Range checks on `refresh_secs` stay in config.
pub fn parse_block_edit(body: &str) -> Result<BlockEdit, String> {
    match form_field(body, "op").unwrap_or("") {
        "settings" => Ok(BlockEdit::Settings {
            enabled: form_flag(body, "enabled")?,
            refresh_secs: form_number(body, "refresh_secs")?,
            allow: split_allow(&form_decoded(body, "allow")?),
        }),
        "add" => Ok(BlockEdit::Add {
            url: form_decoded(body, "url")?,
            note: form_decoded(body, "note")?,
            enabled: match form_field(body, "enabled") {
                Some(_) => form_flag(body, "enabled")?,
                None => true,
            },
        }),
        "remove" => Ok(BlockEdit::Remove {
            url: form_decoded(body, "url")?,
        }),
        "note" => Ok(BlockEdit::Note {
            url: form_decoded(body, "url")?,
            note: form_decoded(body, "note")?,
        }),
        "enable" => Ok(BlockEdit::ListEnabled {
            url: form_decoded(body, "url")?,
            enabled: form_flag(body, "enabled")?,
        }),
        _ => Err(String::from("op")),
    }
}

/// Disk name for `/logfiles/LOG.TXT` and `/logfiles/LOG1.TXT`..`LOG16.TXT`.
pub fn log_name(path: &str) -> Option<&str> {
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

/// `GET` with `download=1` for a known log file. Other methods stay on the page.
pub fn log_download(request: &HttpRequest) -> Option<&str> {
    if request.method != HttpMethod::GET {
        return None;
    }
    let (path, query) = crate::split_target(&request.path);
    if !query.split('&').any(|part| part == "download=1") {
        return None;
    }
    log_name(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HttpRequest;

    fn parse_ok(data: &[u8]) -> HttpRequest {
        HttpRequest::parse(data).expect("parse")
    }

    fn body_of(response: &HttpResponse) -> &[u8] {
        &response.body
    }

    #[test]
    fn header_end_finds_the_terminator_and_rejects_truncation() {
        assert_eq!(header_end(b""), None);
        assert_eq!(header_end(b"GET / HTTP/1.1"), None);
        assert_eq!(header_end(b"GET / HTTP/1.1\r\n"), None);
        assert_eq!(header_end(b"GET / HTTP/1.1\r\n\r"), None);
        assert_eq!(header_end(b"GET / HTTP/1.1\n\n"), None);
        assert_eq!(header_end(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"), Some(23));
        assert_eq!(header_end(b"\r\n\r\nbody"), Some(0));
        let mut exact = vec![b'A'; HEADER_LIMIT - 4];
        exact.extend_from_slice(b"\r\n\r\n");
        assert_eq!(exact.len(), HEADER_LIMIT);
        assert_eq!(header_end(&exact), Some(HEADER_LIMIT - 4));
        let mut over = vec![b'B'; HEADER_LIMIT];
        over.extend_from_slice(b"\r\n\r\n");
        assert_eq!(over.len(), HEADER_LIMIT + 4);
        assert_eq!(header_end(&over), Some(HEADER_LIMIT));
        let missing = vec![b'C'; HEADER_LIMIT];
        assert_eq!(header_end(&missing), None);
        let plus_one = vec![b'D'; HEADER_LIMIT + 1];
        assert_eq!(header_end(&plus_one), None);
        assert_eq!(HEADER_LIMIT, 4096);
    }

    #[test]
    fn content_length_accepts_a_number_and_drops_bad_values() {
        let missing = parse_ok(b"POST / HTTP/1.1\r\n\r\nabc");
        assert_eq!(content_length(&missing), None);

        let zero = parse_ok(b"POST / HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(content_length(&zero), Some(0));

        let sized = parse_ok(b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc");
        assert_eq!(content_length(&sized), Some(3));

        let dup = parse_ok(b"POST / HTTP/1.1\r\nContent-Length: 3\r\nContent-Length: 9\r\n\r\nabc");
        assert_eq!(content_length(&dup), Some(3));

        for value in ["", "nope", "-1", "3.0", "3x"] {
            let raw = format!("POST / HTTP/1.1\r\nContent-Length: {value}\r\n\r\nxx");
            let req = parse_ok(raw.as_bytes());
            assert_eq!(content_length(&req), None, "{value:?}");
        }
        // `usize` parse accepts a leading plus. Keep that so the move stays
        // byte-identical with the old EL0 helper.
        let plus = parse_ok(b"POST / HTTP/1.1\r\nContent-Length: +3\r\n\r\nabc");
        assert_eq!(content_length(&plus), Some(3));

        let overflow =
            parse_ok(b"POST / HTTP/1.1\r\nContent-Length: 999999999999999999999\r\n\r\nxx");
        assert_eq!(content_length(&overflow), None);

        let huge = format!(
            "POST / HTTP/1.1\r\nContent-Length: 1{}\r\n\r\n",
            "0".repeat(40)
        );
        assert_eq!(content_length(&parse_ok(huge.as_bytes())), None);
    }

    #[test]
    fn form_body_reads_the_urlencoded_content_type() {
        let plain = parse_ok(b"POST / HTTP/1.1\r\n\r\n");
        assert!(!form_body(&plain));
        let form =
            parse_ok(b"POST / HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\n\r\n");
        assert!(form_body(&form));
        let mixed = parse_ok(
            b"POST / HTTP/1.1\r\nContent-Type: Application/X-WWW-Form-Urlencoded; charset=UTF-8\r\n\r\n",
        );
        assert!(form_body(&mixed));
        let json = parse_ok(b"POST / HTTP/1.1\r\nContent-Type: application/json\r\n\r\n");
        assert!(!form_body(&json));
    }

    #[test]
    fn body_limit_raises_only_form_block_and_adlist_uploads() {
        assert_eq!(body_limit("/firmware/chunk", false), FIRMWARE_CHUNK_MAX);
        assert_eq!(body_limit("/firmware/chunk", true), 16 * 1024);
        assert_eq!(body_limit("/config/file/block", false), BLOCK_DOC_MAX);
        assert_eq!(
            body_limit("/config/file/block", true),
            BLOCK_DOC_MAX * 3 + 256
        );
        assert_eq!(body_limit("/block/import", false), ADLISTS_TEXT_MAX);
        assert_eq!(
            body_limit("/block/import", true),
            ADLISTS_TEXT_MAX * 3 + 256
        );
        assert_eq!(body_limit("/config", false), UPLOAD_MAX);
        assert_eq!(body_limit("/config", true), 4096);
        assert_eq!(body_limit("/config/file/config", false), 4096);
        assert_eq!(BLOCK_DOC_MAX, 32768);
        assert_eq!(ADLISTS_TEXT_MAX, 16384);
        assert_eq!(UPLOAD_MAX, 4096);
    }

    #[test]
    fn oversize_response_keeps_the_route_text() {
        let block = oversize_response("/config/file/block");
        assert_eq!(block.status_code, 400);
        assert_eq!(body_of(&block), b"block config exceeds 32768 bytes");
        let adlists = oversize_response("/block/import");
        assert_eq!(body_of(&adlists), b"adlists: exceeds 16384 bytes");
        let chunk = oversize_response("/firmware/chunk");
        assert_eq!(body_of(&chunk), b"firmware chunk exceeds 16384 bytes");
        let other = oversize_response("/config");
        assert_eq!(body_of(&other), b"upload exceeds 4096 bytes");
        assert_eq!(
            body_of(&oversize_response("/config/file/config")),
            b"upload exceeds 4096 bytes"
        );
    }

    #[test]
    fn form_field_trims_names_and_values_and_keeps_confirm_tokens() {
        assert_eq!(form_field("", "confirm"), None);
        assert_eq!(form_field("confirm", "confirm"), None);
        assert_eq!(form_field("other=1", "confirm"), None);
        assert_eq!(form_field("confirm=crash", "confirm"), Some("crash"));
        assert_eq!(form_field("confirm= crash ", "confirm"), Some("crash"));
        assert_eq!(form_field(" confirm = crash ", "confirm"), Some("crash"));
        assert_eq!(form_field("confirm=clear", "confirm"), Some("clear"));
        assert_eq!(form_field("confirm=promote", "confirm"), Some("promote"));
        assert_eq!(form_field("confirm=reboot", "confirm"), Some("reboot"));
        assert_eq!(
            form_field("a=1&confirm=crash&b=2", "confirm"),
            Some("crash")
        );
        assert_eq!(
            form_field("confirm=first&confirm=second", "confirm"),
            Some("first")
        );
        assert_eq!(form_field("confirm=", "confirm"), Some(""));
        assert_eq!(form_field("confirm=crash&", "confirm"), Some("crash"));
        // A bare name is skipped by the trim loop, then the raw lookup still
        // sees that first pair and returns the empty value.
        assert_eq!(form_field("confirm&confirm=crash", "confirm"), Some(""));
        assert_eq!(form_field("Confirm=crash", "confirm"), None);
        assert_eq!(raw_form_value("a=1", "missing"), None);
        assert_eq!(raw_form_value("bare", "bare"), Some(""));
        assert_eq!(raw_form_value("bare&bare=2", "bare"), Some(""));
    }

    #[test]
    fn form_decoded_handles_plus_percent_and_bad_escapes() {
        assert_eq!(form_decoded("", "note").unwrap(), "");
        assert_eq!(form_decoded("note=", "note").unwrap(), "");
        assert_eq!(form_decoded("note=a+b", "note").unwrap(), "a b");
        assert_eq!(form_decoded("note=%2F", "note").unwrap(), "/");
        assert_eq!(form_decoded("note=%2f", "note").unwrap(), "/");
        assert_eq!(form_decoded("note=%C3%A9", "note").unwrap(), "é");
        assert_eq!(form_decoded("note=café", "note").unwrap(), "café");
        assert_eq!(form_decoded("note=%20x", "note").unwrap(), " x");
        assert!(form_decoded("note=%", "note").is_err());
        assert!(form_decoded("note=%2", "note").is_err());
        assert!(form_decoded("note=%GG", "note").is_err());
        assert!(form_decoded("note=%2G", "note").is_err());
        assert_eq!(
            form_decoded("note=%", "note").unwrap_err(),
            "malformed form"
        );
        assert!(form_decoded("note=%FF", "note").is_err());
        assert!(form_decoded("note=%C3", "note").is_err());
        assert!(form_decoded("note=%C3%28", "note").is_err());
        let too_long = format!("note={}", "a".repeat(UPLOAD_MAX + 1));
        assert_eq!(
            form_decoded(&too_long, "note").unwrap_err(),
            "upload exceeds 4096 bytes"
        );
        let exact = format!("note={}", "b".repeat(UPLOAD_MAX));
        assert_eq!(form_decoded(&exact, "note").unwrap().len(), UPLOAD_MAX);
    }

    /// Same cases as `config` `form_decoder_matches_the_http_server_copy`.
    /// `http-server` cannot depend on `config` without changing `Cargo.lock`.
    #[test]
    fn form_decoder_matches_the_config_copy() {
        assert_eq!(raw_form_value("note=a+b", "note"), Some("a+b"));
        assert_eq!(raw_form_value("bare", "bare"), Some(""));
        assert_eq!(raw_form_value("a=1", "missing"), None);
        assert_eq!(decode_form_value("").unwrap(), "");
        assert_eq!(decode_form_value("a+b").unwrap(), "a b");
        assert_eq!(decode_form_value("%2F").unwrap(), "/");
        assert_eq!(decode_form_value("%2f").unwrap(), "/");
        assert_eq!(decode_form_value("%C3%A9").unwrap(), "é");
        assert_eq!(decode_form_value("%20x").unwrap(), " x");
        assert_eq!(decode_form_value("%").unwrap_err(), "malformed form");
        assert!(decode_form_value("%2").is_err());
        assert!(decode_form_value("%GG").is_err());
        assert!(decode_form_value("%2G").is_err());
        assert!(decode_form_value("%FF").is_err());
        let too_long = "a".repeat(UPLOAD_MAX + 1);
        assert_eq!(
            decode_form_value(&too_long).unwrap_err(),
            "upload exceeds 4096 bytes"
        );
        assert_eq!(
            decode_form_value(&"b".repeat(UPLOAD_MAX)).unwrap().len(),
            UPLOAD_MAX
        );
    }

    #[test]
    fn form_flag_and_number_reject_values_outside_the_tokens() {
        assert_eq!(form_flag("enabled=0", "enabled"), Ok(false));
        assert_eq!(form_flag("enabled=1", "enabled"), Ok(true));
        assert_eq!(form_flag("enabled= 1 ", "enabled"), Ok(true));
        assert_eq!(
            form_flag("enabled=2", "enabled").unwrap_err(),
            "enabled out of bounds"
        );
        assert_eq!(
            form_flag("enabled=true", "enabled").unwrap_err(),
            "enabled out of bounds"
        );
        assert_eq!(
            form_flag("", "enabled").unwrap_err(),
            "enabled out of bounds"
        );
        assert_eq!(form_number("refresh_secs=3600", "refresh_secs"), Ok(3600));
        assert_eq!(
            form_number("refresh_secs=604800", "refresh_secs"),
            Ok(604800)
        );
        assert_eq!(form_number("refresh_secs=0", "refresh_secs"), Ok(0));
        assert_eq!(form_number("refresh_secs=3599", "refresh_secs"), Ok(3599));
        assert_eq!(
            form_number("refresh_secs=604801", "refresh_secs"),
            Ok(604801)
        );
        assert_eq!(
            form_number("", "refresh_secs").unwrap_err(),
            "refresh_secs out of bounds"
        );
        assert_eq!(
            form_number("refresh_secs=", "refresh_secs").unwrap_err(),
            "refresh_secs out of bounds"
        );
        assert_eq!(
            form_number("refresh_secs=-1", "refresh_secs").unwrap_err(),
            "refresh_secs out of bounds"
        );
        assert_eq!(
            form_number("refresh_secs=1.5", "refresh_secs").unwrap_err(),
            "refresh_secs out of bounds"
        );
        assert_eq!(
            form_number("refresh_secs=99999999999999999999", "refresh_secs").unwrap_err(),
            "refresh_secs out of bounds"
        );
        assert_eq!(
            form_number("refresh_secs=nope", "refresh_secs").unwrap_err(),
            "refresh_secs out of bounds"
        );
    }

    #[test]
    fn split_allow_drops_empty_pieces() {
        assert!(split_allow("").is_empty());
        assert_eq!(split_allow("a.com"), vec!["a.com".to_string()]);
        assert_eq!(
            split_allow(" a.com, b.com\nc.com\r\nd.com,, "),
            vec![
                "a.com".to_string(),
                "b.com".to_string(),
                "c.com".to_string(),
                "d.com".to_string()
            ]
        );
    }

    #[test]
    fn parse_block_edit_reads_each_op_and_rejects_bad_tokens() {
        assert_eq!(
            parse_block_edit("op=settings&enabled=1&refresh_secs=86400&allow=a.com%0Ab.com")
                .unwrap(),
            BlockEdit::Settings {
                enabled: true,
                refresh_secs: 86400,
                allow: vec!["a.com".to_string(), "b.com".to_string()],
            }
        );
        assert_eq!(
            parse_block_edit("op=add&url=http%3A%2F%2Fx&note=n").unwrap(),
            BlockEdit::Add {
                url: "http://x".to_string(),
                note: "n".to_string(),
                enabled: true,
            }
        );
        assert_eq!(
            parse_block_edit("op=add&url=http%3A%2F%2Fx&note=&enabled=0").unwrap(),
            BlockEdit::Add {
                url: "http://x".to_string(),
                note: String::new(),
                enabled: false,
            }
        );
        assert_eq!(
            parse_block_edit("op=remove&url=http%3A%2F%2Fx").unwrap(),
            BlockEdit::Remove {
                url: "http://x".to_string(),
            }
        );
        assert_eq!(
            parse_block_edit("op=note&url=http%3A%2F%2Fx&note=hi").unwrap(),
            BlockEdit::Note {
                url: "http://x".to_string(),
                note: "hi".to_string(),
            }
        );
        assert_eq!(
            parse_block_edit("op=enable&url=http%3A%2F%2Fx&enabled=1").unwrap(),
            BlockEdit::ListEnabled {
                url: "http://x".to_string(),
                enabled: true,
            }
        );
        assert_eq!(parse_block_edit("").unwrap_err(), "op");
        assert_eq!(parse_block_edit("op=fetch").unwrap_err(), "op");
        assert_eq!(parse_block_edit("op=SETTINGS").unwrap_err(), "op");
        assert_eq!(
            parse_block_edit("op=settings&enabled=2&refresh_secs=86400").unwrap_err(),
            "enabled out of bounds"
        );
        assert_eq!(
            parse_block_edit("op=settings&enabled=1&refresh_secs=nope").unwrap_err(),
            "refresh_secs out of bounds"
        );
        assert_eq!(
            parse_block_edit("op=add&url=http%3A%2F%2Fx&enabled=yes").unwrap_err(),
            "enabled out of bounds"
        );
        assert_eq!(
            parse_block_edit("op=enable&url=http%3A%2F%2Fx").unwrap_err(),
            "enabled out of bounds"
        );
        assert_eq!(
            parse_block_edit("op=add&url=%").unwrap_err(),
            "malformed form"
        );
        assert_eq!(
            parse_block_edit("op=settings&enabled=0&refresh_secs=3600&allow=").unwrap(),
            BlockEdit::Settings {
                enabled: false,
                refresh_secs: 3600,
                allow: Vec::new(),
            }
        );
        assert_eq!(
            parse_block_edit("op=settings&enabled=1&refresh_secs=604800").unwrap(),
            BlockEdit::Settings {
                enabled: true,
                refresh_secs: 604800,
                allow: Vec::new(),
            }
        );
    }

    #[test]
    fn log_name_accepts_the_current_file_and_sixteen_archives() {
        assert_eq!(log_name("/logfiles/LOG.TXT"), Some("LOG.TXT"));
        for n in 1..=16 {
            let path = format!("/logfiles/LOG{n}.TXT");
            let name = format!("LOG{n}.TXT");
            assert_eq!(log_name(&path), Some(name.as_str()), "{path}");
        }
        assert_eq!(log_name("/logfiles/LOG0.TXT"), None);
        assert_eq!(log_name("/logfiles/LOG17.TXT"), None);
        assert_eq!(log_name("/logfiles/LOG01.TXT"), None);
        assert_eq!(log_name("/logfiles/log.txt"), None);
        assert_eq!(log_name("/logfiles/LOG.txt"), None);
        assert_eq!(log_name("/logfiles/LOG1.txt"), None);
        assert_eq!(log_name("/logfiles/"), None);
        assert_eq!(log_name("/logfiles"), None);
        assert_eq!(log_name("/LOG.TXT"), None);
        assert_eq!(log_name("/logfiles/LOG.TXT/"), None);
        assert_eq!(log_name("/logfiles/../LOG.TXT"), None);
        assert_eq!(log_name("/logfiles/LOG.TXT/../LOG.TXT"), None);
        assert_eq!(log_name("/logfiles/%2e%2e/LOG.TXT"), None);
        assert_eq!(log_name("/logfiles/%2e%2e"), None);
        assert_eq!(log_name("/logfiles/LOG.TXT%00"), None);
        assert_eq!(log_name("/logfiles/LOGA.TXT"), None);
        assert_eq!(log_name("/logfiles/LOG1.TXT.bak"), None);
        assert_eq!(log_name("/logfiles/VERYLONGNAME"), None);
    }

    #[test]
    fn log_download_requires_get_and_download_query() {
        let get = parse_ok(b"GET /logfiles/LOG.TXT?download=1 HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&get), Some("LOG.TXT"));
        let archive = parse_ok(b"GET /logfiles/LOG16.TXT?x=1&download=1 HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&archive), Some("LOG16.TXT"));
        let view = parse_ok(b"GET /logfiles/LOG.TXT HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&view), None);
        let post = parse_ok(b"POST /logfiles/LOG.TXT?download=1 HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&post), None);
        let bad = parse_ok(b"GET /logfiles/LOG17.TXT?download=1 HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&bad), None);
        let trav = parse_ok(b"GET /logfiles/../LOG.TXT?download=1 HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&trav), None);
        let spaced = parse_ok(b"GET /logfiles/LOG1.TXT?download=1+x HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&spaced), None);
        let encoded = parse_ok(b"GET /logfiles/LOG.TXT?download=%31 HTTP/1.1\r\n\r\n");
        assert_eq!(log_download(&encoded), None);
    }
}
