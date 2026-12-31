#[cfg(not(feature = "std"))]
use alloc::{
    string::{String, ToString},
    vec::Vec,
};

pub fn parse_basic_auth(auth_header: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = auth_header.split_whitespace().collect();
    if parts.len() != 2 || parts[0] != "Basic" {
        return None;
    }

    let decoded = base64_decode(parts[1])?;
    let credentials = String::from_utf8(decoded).ok()?;

    let mut split = credentials.splitn(2, ':');
    let username = split.next()?.to_string();
    let password = split.next()?.to_string();

    Some((username, password))
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    const DECODE_TABLE: [u8; 128] = [
        255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 255, 255, 255, 62, 255, 255, 255, 63, 52, 53, 54, 55, 56, 57, 58, 59,
        60, 61, 255, 255, 255, 255, 255, 255, 255, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13,
        14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 255, 255, 255, 255, 255, 255, 26, 27, 28,
        29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51,
        255, 255, 255, 255, 255,
    ];

    let input = input.trim_end_matches('=');
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;

    for &byte in input.as_bytes() {
        if byte >= 128 {
            return None;
        }

        let value = DECODE_TABLE[byte as usize];
        if value == 255 {
            return None;
        }

        buffer = (buffer << 6) | (value as u32);
        bits += 6;

        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }

    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(data: &[u8]) -> String {
        const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        let mut i = 0;
        while i < data.len() {
            let b0 = data[i];
            let b1 = data.get(i + 1).copied().unwrap_or(0);
            let b2 = data.get(i + 2).copied().unwrap_or(0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if i + 1 < data.len() {
                out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            } else {
                out.push('=');
            }
            if i + 2 < data.len() {
                out.push(TABLE[(b2 & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
            i += 3;
        }
        out
    }

    fn basic(user_pass: &[u8]) -> String {
        format!("Basic {}", b64(user_pass))
    }

    #[test]
    fn test_base64_decode() {
        assert_eq!(
            base64_decode("YWRtaW46cGFzc3dvcmQ="),
            Some(b"admin:password".to_vec())
        );
        assert_eq!(base64_decode("SGVsbG8="), Some(b"Hello".to_vec()));
        assert_eq!(base64_decode(""), Some(Vec::new()));
    }

    #[test]
    fn parse_basic_auth_accepts_a_correct_credential() {
        assert_eq!(
            parse_basic_auth("Basic YWRtaW46cGFzc3dvcmQ="),
            Some(("admin".into(), "password".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(b"admin:password")),
            Some(("admin".into(), "password".into()))
        );
    }

    #[test]
    fn parse_basic_auth_rejects_a_missing_or_empty_header() {
        assert_eq!(parse_basic_auth(""), None);
        assert_eq!(parse_basic_auth("   "), None);
        assert_eq!(parse_basic_auth("Basic"), None);
        assert_eq!(parse_basic_auth("Basic "), None);
    }

    #[test]
    fn parse_basic_auth_requires_the_basic_scheme() {
        let token = b64(b"admin:password");
        assert_eq!(parse_basic_auth(&format!("Bearer {token}")), None);
        assert_eq!(parse_basic_auth(&format!("basic {token}")), None);
        assert_eq!(parse_basic_auth(&format!("BASIC {token}")), None);
        assert_eq!(parse_basic_auth(&format!("Basic{token}")), None);
        assert_eq!(
            parse_basic_auth(&format!("Basic  {token}")),
            Some(("admin".into(), "password".into()))
        );
        assert_eq!(
            parse_basic_auth(&format!("Basic\t{token}")),
            Some(("admin".into(), "password".into()))
        );
        assert_eq!(
            parse_basic_auth(&format!(" Basic {token} ")),
            Some(("admin".into(), "password".into()))
        );
        assert_eq!(parse_basic_auth(&format!("Basic {token} extra")), None);
    }

    #[test]
    fn parse_basic_auth_rejects_invalid_base64() {
        assert_eq!(parse_basic_auth("Basic !!!!"), None);
        assert_eq!(parse_basic_auth("Basic ****"), None);
        assert_eq!(parse_basic_auth("Basic YWRtaW4$"), None);
        assert_eq!(parse_basic_auth("Basic YWRtaW4 "), None);
        assert_eq!(base64_decode("!!!!"), None);
        assert_eq!(base64_decode("abc$"), None);
        assert_eq!(base64_decode("YQ==YQ=="), None);
        assert_eq!(parse_basic_auth("Basic YQ==YQ=="), None);
        // Interior padding used to decode as 'A' (value 0) and could turn a
        // malformed token into a different credential string.
        assert_eq!(base64_decode("YWRtaW4=OnBhc3N3b3Jk"), None);
    }

    #[test]
    fn parse_basic_auth_rejects_base64_without_a_colon() {
        assert_eq!(parse_basic_auth("Basic YWRtaW4="), None);
        assert_eq!(parse_basic_auth(&basic(b"admin")), None);
        assert_eq!(parse_basic_auth(&basic(b"")), None);
    }

    #[test]
    fn parse_basic_auth_keeps_an_empty_user_or_password() {
        assert_eq!(
            parse_basic_auth(&basic(b":password")),
            Some(("".into(), "password".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(b"admin:")),
            Some(("admin".into(), "".into()))
        );
        assert_eq!(parse_basic_auth(&basic(b":")), Some(("".into(), "".into())));
    }

    #[test]
    fn parse_basic_auth_keeps_a_colon_inside_the_password() {
        assert_eq!(
            parse_basic_auth(&basic(b"admin:p:ass:word")),
            Some(("admin".into(), "p:ass:word".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(b"user:")),
            Some(("user".into(), "".into()))
        );
    }

    #[test]
    fn parse_basic_auth_rejects_non_utf8_credentials() {
        assert_eq!(parse_basic_auth(&basic(&[0xff, b':', b'x'])), None);
        assert_eq!(parse_basic_auth(&basic(&[b'a', b':', 0xfe])), None);
        assert_eq!(parse_basic_auth("Basic //4="), None);
        assert_eq!(base64_decode("café"), None);
        assert_eq!(base64_decode("YWRtaW4\u{80}"), None);
    }

    #[test]
    fn parse_basic_auth_has_no_length_cap_of_its_own() {
        // The AUTH syscall rejects a guess longer than AUTH_SECRET_MAX (64).
        // This parser only splits the header, so a 64-byte and a 65-byte
        // secret both come back as the decoded pair.
        let at_cap = "a".repeat(64);
        let over_cap = "a".repeat(65);
        let long_user = format!("{at_cap}:pw");
        let over_user = format!("{over_cap}:pw");
        let long_pass = format!("admin:{at_cap}");
        let over_pass = format!("admin:{over_cap}");
        assert_eq!(
            parse_basic_auth(&basic(long_user.as_bytes())),
            Some((at_cap.clone(), "pw".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(over_user.as_bytes())),
            Some((over_cap.clone(), "pw".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(long_pass.as_bytes())),
            Some(("admin".into(), at_cap))
        );
        assert_eq!(
            parse_basic_auth(&basic(over_pass.as_bytes())),
            Some(("admin".into(), over_cap))
        );
        let huge = format!("Basic {}", "A".repeat(4096));
        assert_eq!(parse_basic_auth(&huge), None);
    }

    #[test]
    fn parse_basic_auth_returns_the_pair_without_comparing_it() {
        // Credential compare, including the constant-time walk, lives in the
        // kernel AUTH syscall. A wrong user or password still parses.
        assert_eq!(
            parse_basic_auth(&basic(b"other:password")),
            Some(("other".into(), "password".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(b"admin:wrong")),
            Some(("admin".into(), "wrong".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(b"admin:admin")),
            Some(("admin".into(), "admin".into()))
        );
        assert_eq!(
            parse_basic_auth(&basic(b"admin:")),
            Some(("admin".into(), "".into()))
        );
    }

    #[test]
    fn base64_decode_covers_the_alphabet_and_padding() {
        assert_eq!(base64_decode("Zg=="), Some(b"f".to_vec()));
        assert_eq!(base64_decode("Zm8="), Some(b"fo".to_vec()));
        assert_eq!(base64_decode("Zm9v"), Some(b"foo".to_vec()));
        assert_eq!(base64_decode("Zm9vYg=="), Some(b"foob".to_vec()));
        assert_eq!(base64_decode("Zm9vYmE="), Some(b"fooba".to_vec()));
        assert_eq!(base64_decode("Zm9vYmFy"), Some(b"foobar".to_vec()));
        assert_eq!(base64_decode("+w=="), Some(vec![0xfb]));
        assert_eq!(base64_decode("/w=="), Some(vec![0xff]));
        assert_eq!(base64_decode("Zg"), Some(b"f".to_vec()));
        assert_eq!(base64_decode("A"), Some(Vec::new()));
        assert_eq!(base64_decode("===="), Some(Vec::new()));
    }
}
