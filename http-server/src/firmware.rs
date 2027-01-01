//! Firmware upload parsers used by the EL0 HTTP task.
//!
//! Hex form fields, raw chunk headers, hex decode, read paths, and the
//! status JSON sanitizer live here so host tests can run them. CSRF, every
//! `sys(FW, …)` call, job control, and the status JSON fetch stay in EL0.

#[cfg(not(feature = "std"))]
use alloc::{string::String, vec::Vec};

use crate::{form_field, HttpRequest};

/// Hex form payload ceiling. 1792 bytes is 3584 hex digits, which keeps the
/// small-test form under the 4096-byte body limit.
pub const FW_HEX_DATA_MAX: usize = 1792;

/// Parsed firmware chunk metadata. `sha_hex` stays encoded: the digest is
/// checked only after the store syscall, and only on the final chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FwChunk<'a> {
    pub kind: u8,
    pub offset: u64,
    pub total: u64,
    pub final_: bool,
    pub sha_hex: Option<&'a str>,
}

/// One hex digit. Copied from `minfmt::hex_val`; `http-server` cannot depend
/// on `minfmt` without a Cargo.toml change.
fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode even-length hex. `None` when a digit is bad or `out` is short.
/// Copied from `minfmt::hex_decode`; `http-server` cannot depend on `minfmt`
/// without a Cargo.toml change.
pub fn decode_fw_hex(text: &str, out: &mut [u8]) -> Option<usize> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(2) || text.len() / 2 > out.len() {
        return None;
    }
    let mut n = 0;
    let mut i = 0;
    while i < text.len() {
        let hi = hex_val(text[i])?;
        let lo = hex_val(text[i + 1])?;
        out[n] = (hi << 4) | lo;
        n += 1;
        i += 2;
    }
    Some(n)
}

/// 32-byte SHA-256 digest from hex. Wrong length and bad digits share one error.
pub fn parse_fw_sha(hexed: &str) -> Result<[u8; 32], &'static str> {
    let mut sha = [0u8; 32];
    if decode_fw_hex(hexed, &mut sha) != Some(32) {
        return Err("sha256 must be 32 bytes of hex");
    }
    Ok(sha)
}

fn parse_kind_name(name: Option<&str>) -> Result<u8, &'static str> {
    match name {
        Some("test") => Ok(1),
        Some("kernel") => Ok(2),
        _ => Err("kind must be test or kernel"),
    }
}

fn parse_u64_field(text: Option<&str>, missing: &'static str) -> Result<u64, &'static str> {
    match text.and_then(|value| value.parse().ok()) {
        Some(value) => Ok(value),
        None => Err(missing),
    }
}

/// Hex form post to `/firmware/chunk`. Field names and values use [`form_field`].
pub fn parse_fw_form(body: &str) -> Result<(FwChunk<'_>, Vec<u8>), &'static str> {
    let kind = parse_kind_name(form_field(body, "kind"))?;
    let offset = parse_u64_field(form_field(body, "offset"), "offset required")?;
    let total = parse_u64_field(form_field(body, "total"), "total required")?;
    let data_hex = form_field(body, "data").unwrap_or("");
    let mut data = [0u8; FW_HEX_DATA_MAX];
    let Some(n) = decode_fw_hex(data_hex, &mut data) else {
        return Err("data must be hex");
    };
    if n == 0 {
        return Err("empty chunk");
    }
    Ok((
        FwChunk {
            kind,
            offset,
            total,
            final_: form_field(body, "final") == Some("1"),
            sha_hex: form_field(body, "sha256"),
        },
        data[..n].to_vec(),
    ))
}

/// Raw `application/octet-stream` chunk. The body is bytes, including non-UTF-8.
pub fn parse_fw_raw(request: &HttpRequest) -> Result<FwChunk<'_>, &'static str> {
    let kind = parse_kind_name(request.get_header("X-Fw-Kind"))?;
    let offset = parse_u64_field(request.get_header("X-Fw-Offset"), "offset required")?;
    let total = parse_u64_field(request.get_header("X-Fw-Total"), "total required")?;
    if request.body.is_empty() {
        return Err("empty chunk");
    }
    Ok(FwChunk {
        kind,
        offset,
        total,
        final_: request.get_header("X-Fw-Final") == Some("1"),
        sha_hex: request.get_header("X-Fw-Sha256"),
    })
}

/// `/firmware/read/<kind>/<offset>`. Unknown kinds and a bad offset are absent.
pub fn parse_fw_read(path: &str) -> Option<(u64, u64)> {
    let rest = path.strip_prefix("/firmware/read/")?;
    let (kind, offset) = rest.split_once('/')?;
    let kind = match kind {
        "test" => 1,
        "kernel" => 2,
        "tryboot" => 3,
        "live" => 6,
        "bak" => 7,
        _ => return None,
    };
    let offset = offset.parse().ok()?;
    Some((kind, offset))
}

/// Keep JSON status text inside a conservative alphabet. Empty becomes `idle`.
pub fn json_text(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == ' ' || ch == '.' || ch == '-' || ch == '_' {
            out.push(ch);
        }
    }
    if out.is_empty() {
        out.push_str("idle");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HttpRequest;

    /// Same algorithm as `minfmt::hex_val`. Pins the copied helper.
    fn minfmt_hex_val(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    /// Same algorithm as `minfmt::hex_decode`. Pins the copied helper.
    fn minfmt_hex_decode(text: &[u8], out: &mut [u8]) -> Option<usize> {
        if !text.len().is_multiple_of(2) || text.len() / 2 > out.len() {
            return None;
        }
        let mut n = 0;
        let mut i = 0;
        while i < text.len() {
            let hi = minfmt_hex_val(text[i])?;
            let lo = minfmt_hex_val(text[i + 1])?;
            out[n] = (hi << 4) | lo;
            n += 1;
            i += 2;
        }
        Some(n)
    }

    fn parse_ok(data: &[u8]) -> HttpRequest {
        HttpRequest::parse(data).expect("parse")
    }

    fn raw_request(headers: &str, body: &[u8]) -> HttpRequest {
        let mut raw = format!("POST /firmware/chunk HTTP/1.1\r\n{headers}\r\n").into_bytes();
        raw.extend_from_slice(body);
        parse_ok(&raw)
    }

    fn form_ok(body: &str) -> (FwChunk<'_>, Vec<u8>) {
        parse_fw_form(body).expect("form")
    }

    #[test]
    fn decode_fw_hex_matches_minfmt_and_rejects_bad_digits() {
        let cases: &[&[u8]] = &[
            b"", b"00", b"000aff", b"000AFF", b"0", b"0g", b"gg", b"0G", b"zz", b"0x", b" 0", b"0 ",
        ];
        for text in cases {
            let mut a = [0u8; 8];
            let mut b = [0u8; 8];
            assert_eq!(
                decode_fw_hex(core::str::from_utf8(text).unwrap(), &mut a),
                minfmt_hex_decode(text, &mut b),
                "{text:?}"
            );
            assert_eq!(a, b, "{text:?}");
        }
        let mut short = [0u8; 1];
        assert_eq!(decode_fw_hex("0001", &mut short), None);
        assert_eq!(minfmt_hex_decode(b"0001", &mut short), None);
        let mut out = [0u8; 3];
        assert_eq!(decode_fw_hex("000aff", &mut out), Some(3));
        assert_eq!(out, [0x00, 0x0a, 0xff]);
        assert_eq!(decode_fw_hex("000AFF", &mut out), Some(3));
        assert_eq!(out, [0x00, 0x0a, 0xff]);
        assert_eq!(decode_fw_hex("", &mut out), Some(0));
        assert_eq!(hex_val(b'A'), Some(10));
        assert_eq!(hex_val(b'g'), None);
        assert_eq!(FW_HEX_DATA_MAX, 1792);
    }

    #[test]
    fn parse_fw_sha_requires_32_bytes_of_hex() {
        let hexed = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sha = parse_fw_sha(hexed).unwrap();
        assert_eq!(sha[0], 0x01);
        assert_eq!(sha[31], 0xef);
        let upper = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
        assert_eq!(parse_fw_sha(upper).unwrap(), sha);
        assert_eq!(
            parse_fw_sha("").unwrap_err(),
            "sha256 must be 32 bytes of hex"
        );
        assert_eq!(
            parse_fw_sha("00").unwrap_err(),
            "sha256 must be 32 bytes of hex"
        );
        assert_eq!(
            parse_fw_sha(&"aa".repeat(31)).unwrap_err(),
            "sha256 must be 32 bytes of hex"
        );
        assert_eq!(
            parse_fw_sha(&"aa".repeat(33)).unwrap_err(),
            "sha256 must be 32 bytes of hex"
        );
        assert_eq!(
            parse_fw_sha(&("gg".to_string() + &"00".repeat(31))).unwrap_err(),
            "sha256 must be 32 bytes of hex"
        );
        assert_eq!(
            parse_fw_sha(&(hexed.to_string() + "0")).unwrap_err(),
            "sha256 must be 32 bytes of hex"
        );
    }

    #[test]
    fn parse_fw_form_reads_kind_offset_total_data_final_and_sha() {
        let (chunk, data) = form_ok("kind=test&offset=0&total=2&final=0&data=aabb");
        assert_eq!(
            chunk,
            FwChunk {
                kind: 1,
                offset: 0,
                total: 2,
                final_: false,
                sha_hex: None,
            }
        );
        assert_eq!(data, vec![0xaa, 0xbb]);

        let sha = "00".repeat(32);
        let body =
            format!("csrf=tok&kind=kernel&offset=10&total=20&final=1&data=ABcd&sha256={sha}");
        let (chunk, data) = form_ok(&body);
        assert_eq!(chunk.kind, 2);
        assert_eq!(chunk.offset, 10);
        assert_eq!(chunk.total, 20);
        assert!(chunk.final_);
        assert_eq!(chunk.sha_hex, Some(sha.as_str()));
        assert_eq!(data, vec![0xab, 0xcd]);

        let (chunk, _) = form_ok(" kind = test & offset = 4 & total = 8 & data = aa & final = 1 ");
        assert_eq!(chunk.kind, 1);
        assert_eq!(chunk.offset, 4);
        assert_eq!(chunk.total, 8);
        assert!(chunk.final_);
    }

    #[test]
    fn parse_fw_form_keeps_the_first_duplicate_and_the_old_error_text() {
        let (chunk, data) =
            form_ok("kind=test&kind=kernel&offset=1&offset=9&total=3&total=8&data=aa&data=bb");
        assert_eq!(chunk.kind, 1);
        assert_eq!(chunk.offset, 1);
        assert_eq!(chunk.total, 3);
        assert_eq!(data, vec![0xaa]);

        assert_eq!(
            parse_fw_form("").unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_form("kind=boot&offset=0&total=1&data=aa").unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_form("kind=TEST&offset=0&total=1&data=aa").unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_form("offset=0&total=1&data=aa").unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_form("kind=test&total=1&data=aa").unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=&total=1&data=aa").unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=nope&total=1&data=aa").unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=-1&total=1&data=aa").unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=1.5&total=1&data=aa").unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=18446744073709551616&total=1&data=aa").unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&data=aa").unwrap_err(),
            "total required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=nope&data=aa").unwrap_err(),
            "total required"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=18446744073709551616&data=aa").unwrap_err(),
            "total required"
        );
        // `u64` parse accepts a leading plus. Keep that so the move stays
        // byte-identical with the old EL0 helper.
        let (chunk, _) = form_ok("kind=test&offset=+3&total=+4&data=aa");
        assert_eq!(chunk.offset, 3);
        assert_eq!(chunk.total, 4);
        let (chunk, _) =
            form_ok("kind=test&offset=18446744073709551615&total=18446744073709551615&data=aa");
        assert_eq!(chunk.offset, u64::MAX);
        assert_eq!(chunk.total, u64::MAX);
    }

    #[test]
    fn parse_fw_form_rejects_bad_hex_empty_data_and_oversize_payloads() {
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=1&data=0").unwrap_err(),
            "data must be hex"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=1&data=0g").unwrap_err(),
            "data must be hex"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=1&data=zz").unwrap_err(),
            "data must be hex"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=1").unwrap_err(),
            "empty chunk"
        );
        assert_eq!(
            parse_fw_form("kind=test&offset=0&total=1&data=").unwrap_err(),
            "empty chunk"
        );
        let exact = "aa".repeat(FW_HEX_DATA_MAX);
        let body = format!("kind=test&offset=0&total={FW_HEX_DATA_MAX}&data={exact}");
        let (_, data) = form_ok(&body);
        assert_eq!(data.len(), FW_HEX_DATA_MAX);
        let over = "aa".repeat(FW_HEX_DATA_MAX + 1);
        let body = format!("kind=test&offset=0&total=1&data={over}");
        assert_eq!(parse_fw_form(&body).unwrap_err(), "data must be hex");
        // Hex form bodies stay under 4096. A 4096-byte body of hex digits
        // cannot decode into the 1792-byte payload buffer.
        let huge = "aa".repeat(2048);
        assert!(huge.len() >= 4096);
        let body = format!("kind=test&offset=0&total=1&data={huge}");
        assert!(body.len() > 4096);
        assert_eq!(parse_fw_form(&body).unwrap_err(), "data must be hex");
    }

    #[test]
    fn parse_fw_form_final_flag_is_only_the_digit_one() {
        let (chunk, _) = form_ok("kind=test&offset=0&total=1&data=aa&final=1");
        assert!(chunk.final_);
        for value in ["0", "true", "yes", "01", ""] {
            let body = format!("kind=test&offset=0&total=1&data=aa&final={value}");
            let (chunk, _) = form_ok(&body);
            assert!(!chunk.final_, "{value:?}");
        }
        let (chunk, _) = form_ok("kind=test&offset=0&total=1&data=aa");
        assert!(!chunk.final_);
        // SHA is kept as hex even when it is the wrong length. Decode happens
        // after the store syscall, and only on the final chunk.
        let (chunk, _) = form_ok("kind=test&offset=0&total=1&data=aa&final=0&sha256=zz");
        assert_eq!(chunk.sha_hex, Some("zz"));
        assert!(!chunk.final_);
    }

    #[test]
    fn parse_fw_form_does_not_reject_offset_plus_len_past_total() {
        // The kernel reports `bad offset`. The parser only reads the fields.
        let (chunk, data) = form_ok("kind=test&offset=5&total=6&data=aabb");
        assert_eq!(chunk.offset, 5);
        assert_eq!(chunk.total, 6);
        assert_eq!(data.len(), 2);
        let body = format!("kind=test&offset={}&total={}&data=aa", u64::MAX, u64::MAX);
        let (chunk, data) = form_ok(&body);
        assert_eq!(chunk.offset, u64::MAX);
        assert_eq!(data.len(), 1);
        assert!(chunk.offset.checked_add(data.len() as u64).is_none());
    }

    #[test]
    fn parse_fw_raw_reads_headers_and_keeps_a_binary_body() {
        let req = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 3\r\nX-Fw-Final: 0\r\n",
            &[0xff, 0x00, 0xfe],
        );
        let chunk = parse_fw_raw(&req).unwrap();
        assert_eq!(
            chunk,
            FwChunk {
                kind: 1,
                offset: 0,
                total: 3,
                final_: false,
                sha_hex: None,
            }
        );
        assert_eq!(req.body, vec![0xff, 0x00, 0xfe]);

        let sha = "11".repeat(32);
        let headers = format!(
            "Content-Type: application/octet-stream\r\nX-Fw-Kind: kernel\r\nX-Fw-Offset: 16\r\nX-Fw-Total: 32\r\nX-Fw-Final: 1\r\nX-Fw-Sha256: {sha}\r\n"
        );
        let req = raw_request(&headers, b"chunk");
        let chunk = parse_fw_raw(&req).unwrap();
        assert_eq!(chunk.kind, 2);
        assert_eq!(chunk.offset, 16);
        assert_eq!(chunk.total, 32);
        assert!(chunk.final_);
        assert_eq!(chunk.sha_hex, Some(sha.as_str()));
    }

    #[test]
    fn parse_fw_raw_rejects_missing_malformed_and_empty_chunks() {
        let body = b"x";
        assert_eq!(
            parse_fw_raw(&raw_request("X-Fw-Offset: 0\r\nX-Fw-Total: 1\r\n", body)).unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: boot\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1\r\n",
                body
            ))
            .unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: TEST\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1\r\n",
                body
            ))
            .unwrap_err(),
            "kind must be test or kernel"
        );
        assert_eq!(
            parse_fw_raw(&raw_request("X-Fw-Kind: test\r\nX-Fw-Total: 1\r\n", body)).unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: test\r\nX-Fw-Offset: nope\r\nX-Fw-Total: 1\r\n",
                body
            ))
            .unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: test\r\nX-Fw-Offset: -1\r\nX-Fw-Total: 1\r\n",
                body
            ))
            .unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: test\r\nX-Fw-Offset: 18446744073709551616\r\nX-Fw-Total: 1\r\n",
                body
            ))
            .unwrap_err(),
            "offset required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request("X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\n", body)).unwrap_err(),
            "total required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1.0\r\n",
                body
            ))
            .unwrap_err(),
            "total required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 18446744073709551616\r\n",
                body
            ))
            .unwrap_err(),
            "total required"
        );
        assert_eq!(
            parse_fw_raw(&raw_request(
                "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1\r\n",
                b""
            ))
            .unwrap_err(),
            "empty chunk"
        );
        let plus = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Offset: +2\r\nX-Fw-Total: +9\r\n",
            body,
        );
        let chunk = parse_fw_raw(&plus).unwrap();
        assert_eq!(chunk.offset, 2);
        assert_eq!(chunk.total, 9);
        let dup = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Kind: kernel\r\nX-Fw-Offset: 1\r\nX-Fw-Offset: 8\r\nX-Fw-Total: 3\r\nX-Fw-Total: 9\r\n",
            body,
        );
        let chunk = parse_fw_raw(&dup).unwrap();
        assert_eq!(chunk.kind, 1);
        assert_eq!(chunk.offset, 1);
        assert_eq!(chunk.total, 3);
        let max = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Offset: 18446744073709551615\r\nX-Fw-Total: 18446744073709551615\r\n",
            body,
        );
        let chunk = parse_fw_raw(&max).unwrap();
        assert_eq!(chunk.offset, u64::MAX);
        assert_eq!(chunk.total, u64::MAX);
        let piece = vec![0x5a; 16 * 1024];
        let sized = raw_request(
            "X-Fw-Kind: kernel\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 16384\r\n",
            &piece,
        );
        assert!(parse_fw_raw(&sized).is_ok());
        assert_eq!(sized.body.len(), 16 * 1024);
    }

    #[test]
    fn parse_fw_raw_final_flag_and_sha_stay_unvalidated_until_store() {
        let req = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1\r\nX-Fw-Final: 1\r\n",
            b"x",
        );
        assert!(parse_fw_raw(&req).unwrap().final_);
        for value in ["0", "true", "yes", ""] {
            let headers = format!(
                "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1\r\nX-Fw-Final: {value}\r\n"
            );
            assert!(!parse_fw_raw(&raw_request(&headers, b"x")).unwrap().final_);
        }
        let req = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Offset: 0\r\nX-Fw-Total: 1\r\nX-Fw-Sha256: zz\r\n",
            b"x",
        );
        let chunk = parse_fw_raw(&req).unwrap();
        assert_eq!(chunk.sha_hex, Some("zz"));
        assert!(!chunk.final_);
        // offset + len past total is a kernel `bad offset`, not a parse error.
        let req = raw_request(
            "X-Fw-Kind: test\r\nX-Fw-Offset: 5\r\nX-Fw-Total: 6\r\n",
            b"ab",
        );
        let chunk = parse_fw_raw(&req).unwrap();
        assert_eq!(chunk.offset, 5);
        assert_eq!(chunk.total, 6);
        assert_eq!(req.body.len(), 2);
    }

    #[test]
    fn parse_fw_read_accepts_known_kinds_and_rejects_bad_paths() {
        assert_eq!(parse_fw_read("/firmware/read/test/0"), Some((1, 0)));
        assert_eq!(parse_fw_read("/firmware/read/kernel/12"), Some((2, 12)));
        assert_eq!(parse_fw_read("/firmware/read/tryboot/0"), Some((3, 0)));
        assert_eq!(parse_fw_read("/firmware/read/live/512"), Some((6, 512)));
        assert_eq!(parse_fw_read("/firmware/read/bak/1"), Some((7, 1)));
        assert_eq!(
            parse_fw_read("/firmware/read/test/18446744073709551615"),
            Some((1, u64::MAX))
        );
        assert_eq!(parse_fw_read("/firmware/read/test/+4"), Some((1, 4)));
        assert_eq!(parse_fw_read("/firmware"), None);
        assert_eq!(parse_fw_read("/firmware/read/"), None);
        assert_eq!(parse_fw_read("/firmware/read/test"), None);
        assert_eq!(parse_fw_read("/firmware/read/test/"), None);
        assert_eq!(parse_fw_read("/firmware/read/boot/0"), None);
        assert_eq!(parse_fw_read("/firmware/read/json/0"), None);
        assert_eq!(parse_fw_read("/firmware/read/log/0"), None);
        assert_eq!(parse_fw_read("/firmware/read/TEST/0"), None);
        assert_eq!(parse_fw_read("/firmware/read/test/nope"), None);
        assert_eq!(parse_fw_read("/firmware/read/test/-1"), None);
        assert_eq!(parse_fw_read("/firmware/read/test/1.5"), None);
        assert_eq!(
            parse_fw_read("/firmware/read/test/18446744073709551616"),
            None
        );
        assert_eq!(parse_fw_read("/firmware/read/test/0/extra"), None);
        assert_eq!(parse_fw_read("/firmware/read/test/0?x=1"), None);
        assert_eq!(parse_fw_read("/firmware/read/../test/0"), None);
        assert_eq!(parse_fw_read("firmware/read/test/0"), None);
    }

    #[test]
    fn json_text_keeps_the_safe_alphabet_and_defaults_to_idle() {
        assert_eq!(json_text("staged"), "staged");
        assert_eq!(json_text("tryboot boot"), "tryboot boot");
        assert_eq!(json_text("KERNEL8.NEW"), "KERNEL8.NEW");
        assert_eq!(json_text("a_b-c.d"), "a_b-c.d");
        assert_eq!(json_text("ok\"onclick=alert(1)"), "okonclickalert1");
        assert_eq!(json_text("<>&\n\t"), "idle");
        assert_eq!(json_text(""), "idle");
        assert_eq!(json_text("café"), "caf");
        assert_eq!(json_text("verifying"), "verifying");
        assert_eq!(json_text("unknown"), "unknown");
        assert_eq!(json_text("idle"), "idle");
    }
}
