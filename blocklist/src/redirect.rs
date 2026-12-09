//! Which redirect targets a list download may connect to.
//!
//! The configured URL is not judged here. A hop that stays on the same host
//! (the same hostname, compared without case, or the same IP literal) is
//! allowed, including a plain-HTTP server on the Pi's own LAN. A hop that
//! names a different host is judged by the address that would be connected,
//! after a literal parse or the DNS lookup, not by the text alone.
//!
//! The interface address and mask come from the DHCP lease or the static
//! config. Each configured upstream and each DHCP option 6 address is placed
//! in a subnet with that same mask. A missing or non-contiguous mask does
//! not invent a LAN: the resolver itself is still refused, and the special
//! ranges below are still refused.

/// `kernel/src/block_tab.rs` `ERR_KEEP`. A longer status error is dropped.
pub const ERROR_MAX: usize = 48;

/// Address and prefix installed on the interface. A zero address means no
/// lease and no static config yet. A zero or non-contiguous mask means the
/// prefix is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub own: [u8; 4],
    pub mask: [u8; 4],
}

/// Why a cross-host redirect must not be followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refuse {
    Loopback,
    Unspecified,
    LinkLocal,
    Multicast,
    Broadcast,
    OwnAddress,
    OwnSubnet,
    Resolver,
}

impl Refuse {
    /// Status-row text. Each arm fits in [`ERROR_MAX`].
    pub const fn error(self) -> &'static str {
        match self {
            Self::Loopback => "redirect loopback",
            Self::Unspecified => "redirect unspecified",
            Self::LinkLocal => "redirect link-local",
            Self::Multicast => "redirect multicast",
            Self::Broadcast => "redirect broadcast",
            Self::OwnAddress => "redirect own address",
            Self::OwnSubnet => "redirect own subnet",
            Self::Resolver => "redirect resolver",
        }
    }

    /// One console line. No URL, so a query string on the list is not printed.
    pub const fn log_line(self) -> &'static str {
        match self {
            Self::Loopback => "block redirect refused: loopback\n",
            Self::Unspecified => "block redirect refused: unspecified\n",
            Self::LinkLocal => "block redirect refused: link-local\n",
            Self::Multicast => "block redirect refused: multicast\n",
            Self::Broadcast => "block redirect refused: broadcast\n",
            Self::OwnAddress => "block redirect refused: own address\n",
            Self::OwnSubnet => "block redirect refused: own subnet\n",
            Self::Resolver => "block redirect refused: resolver\n",
        }
    }
}

/// The log line for a [`Refuse::error`] string, when `err` is one of them.
pub fn log_for(err: &str) -> Option<&'static str> {
    Some(from_error(err)?.log_line())
}

fn from_error(err: &str) -> Option<Refuse> {
    Some(match err {
        "redirect loopback" => Refuse::Loopback,
        "redirect unspecified" => Refuse::Unspecified,
        "redirect link-local" => Refuse::LinkLocal,
        "redirect multicast" => Refuse::Multicast,
        "redirect broadcast" => Refuse::Broadcast,
        "redirect own address" => Refuse::OwnAddress,
        "redirect own subnet" => Refuse::OwnSubnet,
        "redirect resolver" => Refuse::Resolver,
        _ => return None,
    })
}

/// `true` when both hosts are the same name or the same IP literal.
pub fn same_host(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// `Ok` when the hop from `from_host` to `to_host` may connect to `ip`.
///
/// `ip` is the address `connect` would use. `resolvers` are the configured
/// upstreams and the DHCP option 6 addresses, with no separate prefix of
/// their own.
pub fn permit(
    from_host: &str,
    to_host: &str,
    ip: [u8; 4],
    scope: Scope,
    resolvers: &[[u8; 4]],
) -> Result<(), Refuse> {
    if same_host(from_host, to_host) {
        return Ok(());
    }
    classify(ip, scope, resolvers)
}

/// Judge `ip` with no host comparison. A same-host hop does not call this.
pub fn classify(ip: [u8; 4], scope: Scope, resolvers: &[[u8; 4]]) -> Result<(), Refuse> {
    let value = u32::from_be_bytes(ip);
    if value & 0xff00_0000 == 0x7f00_0000 {
        return Err(Refuse::Loopback);
    }
    if value & 0xff00_0000 == 0 {
        return Err(Refuse::Unspecified);
    }
    if value & 0xffff_0000 == 0xa9fe_0000 {
        return Err(Refuse::LinkLocal);
    }
    if value & 0xf000_0000 == 0xe000_0000 {
        return Err(Refuse::Multicast);
    }
    // 240.0.0.0/4 includes the limited broadcast 255.255.255.255.
    if value & 0xf000_0000 == 0xf000_0000 {
        return Err(Refuse::Broadcast);
    }
    if scope.own != [0, 0, 0, 0] && ip == scope.own {
        return Err(Refuse::OwnAddress);
    }
    if let Some(mask) = prefix_mask(scope.mask) {
        if scope.own != [0, 0, 0, 0] && same_net(ip, scope.own, mask) {
            return Err(Refuse::OwnSubnet);
        }
        for resolver in resolvers {
            if *resolver != [0, 0, 0, 0] && same_net(ip, *resolver, mask) {
                return Err(Refuse::Resolver);
            }
        }
    } else {
        for resolver in resolvers {
            if *resolver != [0, 0, 0, 0] && ip == *resolver {
                return Err(Refuse::Resolver);
            }
        }
    }
    Ok(())
}

/// Contiguous prefix of at least one bit. `0.0.0.0` and a holey mask are
/// not a LAN prefix the interface actually installed.
fn prefix_mask(mask: [u8; 4]) -> Option<[u8; 4]> {
    let value = u32::from_be_bytes(mask);
    if value == 0 {
        return None;
    }
    let ones = value.leading_ones();
    let zeros = value.trailing_zeros();
    if ones + zeros == 32 {
        Some(mask)
    } else {
        None
    }
}

fn same_net(ip: [u8; 4], base: [u8; 4], mask: [u8; 4]) -> bool {
    let mask = u32::from_be_bytes(mask);
    u32::from_be_bytes(ip) & mask == u32::from_be_bytes(base) & mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch_log::{LOGGER_CAP, TEXT_MAX, USER_PREFIX};

    fn lab() -> Scope {
        Scope {
            own: [172, 18, 3, 137],
            mask: [255, 255, 255, 0],
        }
    }

    fn resolvers() -> [[u8; 4]; 2] {
        [[8, 8, 8, 8], [172, 18, 50, 10]]
    }

    fn refused(ip: [u8; 4]) -> Refuse {
        permit("lists.example", "other.example", ip, lab(), &resolvers()).unwrap_err()
    }

    #[test]
    fn each_special_range_is_refused() {
        assert_eq!(refused([127, 0, 0, 1]), Refuse::Loopback);
        assert_eq!(refused([127, 255, 255, 255]), Refuse::Loopback);
        assert_eq!(refused([0, 0, 0, 0]), Refuse::Unspecified);
        assert_eq!(refused([0, 255, 255, 255]), Refuse::Unspecified);
        assert_eq!(refused([169, 254, 0, 0]), Refuse::LinkLocal);
        assert_eq!(refused([169, 254, 255, 255]), Refuse::LinkLocal);
        assert_eq!(refused([224, 0, 0, 1]), Refuse::Multicast);
        assert_eq!(refused([239, 255, 255, 255]), Refuse::Multicast);
        assert_eq!(refused([240, 0, 0, 1]), Refuse::Broadcast);
        assert_eq!(refused([255, 255, 255, 254]), Refuse::Broadcast);
        assert_eq!(refused([255, 255, 255, 255]), Refuse::Broadcast);
    }

    #[test]
    fn own_address_own_subnet_and_resolver_subnet() {
        assert_eq!(refused([172, 18, 3, 137]), Refuse::OwnAddress);
        assert_eq!(refused([172, 18, 3, 16]), Refuse::OwnSubnet);
        assert_eq!(refused([172, 18, 3, 0]), Refuse::OwnSubnet);
        assert_eq!(refused([172, 18, 3, 255]), Refuse::OwnSubnet);
        assert_eq!(refused([172, 18, 50, 10]), Refuse::Resolver);
        assert_eq!(refused([172, 18, 50, 20]), Refuse::Resolver);
        assert_eq!(refused([8, 8, 8, 8]), Refuse::Resolver);
        assert_eq!(refused([8, 8, 8, 4]), Refuse::Resolver);
    }

    #[test]
    fn a_public_address_and_a_different_private_subnet_are_allowed() {
        let dns = resolvers();
        assert!(permit(
            "lists.example",
            "cdn.example",
            [93, 184, 216, 34],
            lab(),
            &dns
        )
        .is_ok());
        assert!(permit(
            "lists.example",
            "one.one.one.one",
            [1, 1, 1, 1],
            lab(),
            &dns
        )
        .is_ok());
        // 8.8.4.4 is not inside 8.8.8.0/24. The interface prefix is the only
        // mask applied to a resolver.
        assert!(permit("lists.example", "dns.example", [8, 8, 4, 4], lab(), &dns).is_ok());
        assert!(permit("lists.example", "other.lan", [172, 18, 4, 1], lab(), &dns).is_ok());
        assert!(permit(
            "lists.example",
            "edge.example",
            [223, 255, 255, 255],
            lab(),
            &dns
        )
        .is_ok());
        assert!(permit(
            "lists.example",
            "near.example",
            [169, 253, 1, 1],
            lab(),
            &dns
        )
        .is_ok());
    }

    #[test]
    fn a_same_host_redirect_is_allowed_on_the_lan_and_on_loopback() {
        let dns = resolvers();
        assert!(permit("172.18.3.16", "172.18.3.16", [172, 18, 3, 16], lab(), &dns).is_ok());
        assert!(permit("GitHub.com", "github.com", [127, 0, 0, 1], lab(), &dns).is_ok());
        assert!(permit(
            "10.0.2.2",
            "10.0.2.2",
            [10, 0, 2, 2],
            qemu(),
            &[[10, 0, 2, 3]]
        )
        .is_ok());
        assert_eq!(
            permit("cdn.example", "172.18.3.16", [172, 18, 3, 16], lab(), &dns),
            Err(Refuse::OwnSubnet)
        );
        assert_eq!(
            permit(
                "10.0.2.2",
                "10.0.2.15",
                [10, 0, 2, 15],
                qemu(),
                &[[8, 8, 8, 8]]
            ),
            Err(Refuse::OwnAddress)
        );
        assert_eq!(
            permit(
                "10.0.2.2",
                "10.0.2.4",
                [10, 0, 2, 4],
                qemu(),
                &[[8, 8, 8, 8]]
            ),
            Err(Refuse::OwnSubnet)
        );
    }

    #[test]
    fn a_missing_mask_refuses_the_resolver_itself_and_not_its_neighbors() {
        let scope = Scope {
            own: [10, 0, 2, 15],
            mask: [0, 0, 0, 0],
        };
        let dns = [[8, 8, 8, 8]];
        assert_eq!(
            permit("a.example", "b.example", [10, 0, 2, 15], scope, &dns),
            Err(Refuse::OwnAddress)
        );
        assert_eq!(
            permit("a.example", "b.example", [8, 8, 8, 8], scope, &dns),
            Err(Refuse::Resolver)
        );
        assert!(permit("a.example", "b.example", [8, 8, 8, 4], scope, &dns).is_ok());
        assert!(permit("a.example", "b.example", [10, 0, 2, 2], scope, &dns).is_ok());
        let holey = Scope {
            own: [172, 18, 3, 137],
            mask: [255, 0, 255, 0],
        };
        assert!(permit("a.example", "b.example", [172, 18, 3, 16], holey, &dns).is_ok());
    }

    #[test]
    fn status_and_log_lines_fit_and_carry_no_query() {
        let kinds = [
            Refuse::Loopback,
            Refuse::Unspecified,
            Refuse::LinkLocal,
            Refuse::Multicast,
            Refuse::Broadcast,
            Refuse::OwnAddress,
            Refuse::OwnSubnet,
            Refuse::Resolver,
        ];
        for why in kinds {
            let err = why.error();
            assert!(err.len() <= ERROR_MAX, "{err}");
            assert!(!err.contains('?'), "{err}");
            assert_eq!(from_error(err), Some(why));
            let line = why.log_line();
            assert!(line.ends_with('\n'), "{line:?}");
            assert_eq!(line.matches('\n').count(), 1, "{line:?}");
            assert!(log_for(err) == Some(line));
            let text = &line[..line.len() - 1];
            assert!(!text.contains('?'), "{text}");
            assert!(!text.contains("http"), "{text}");
            assert!(!text.contains('@'), "{text}");
            assert!(text.len() <= TEXT_MAX, "{} > {TEXT_MAX}", text.len());
            assert!(USER_PREFIX.len() + text.len() <= LOGGER_CAP);
        }
        assert_eq!(log_for("redirect"), None);
        assert_eq!(log_for("downgrade"), None);
    }

    fn qemu() -> Scope {
        Scope {
            own: [10, 0, 2, 15],
            mask: [255, 255, 255, 0],
        }
    }
}
