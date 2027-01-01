/// Parse a configured IPv6 address.
///
/// `dns-protocol::parse_rdata` copies this helper because that crate cannot
/// depend on the EL0 DNS binary. Host tests pin the same texts.
pub(super) fn parse_ipv6(text: &str) -> Option<[u8; 16]> {
    text.parse::<core::net::Ipv6Addr>()
        .ok()
        .map(|addr| addr.octets())
}

#[cfg(test)]
mod tests {
    use super::parse_ipv6;

    #[test]
    fn configured_text_is_the_address() {
        assert_eq!(
            parse_ipv6("2001:db8::1"),
            Some([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,])
        );
        assert_eq!(
            parse_ipv6("::1"),
            Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])
        );
        assert_eq!(
            parse_ipv6("::ffff:192.0.2.1"),
            Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 0, 2, 1])
        );
        assert!(parse_ipv6("not-an-ip").is_none());
    }
}
