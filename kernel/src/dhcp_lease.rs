//! DHCPv4 lease bookkeeping shared by the kernel and the host tests.
//!
//! smoltcp's client stays in the socket set after `Event::Configured` so
//! T1 renew, T2 rebind, and expiry still run. The earlier workaround
//! dropped that socket because a renew whose unicast emit failed left
//! `poll_delay` at zero: the neighbor was gone, `renew_at` stayed in the
//! past, and the owner never reached `wfi`. An undrained `socket.poll()`
//! does not cause that spin. `poll_at` follows the retry and lease timers,
//! not the configuration-changed flag. After a lease those timers sit at
//! T1, so idle polling stays asleep. A failed renew emit is a missing
//! neighbor: the next poll sends ARP, and the delay returns to the retry
//! once the REQUEST leaves.

/// Address, mask, gateway, and the DNS list installed with one lease.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lease {
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [[u8; 4]; 3],
    pub dns_n: u8,
}

impl Lease {
    pub fn prefix(self) -> u32 {
        self.mask.iter().map(|byte| byte.count_ones()).sum()
    }
}

/// `socket.poll()` on a fresh client returns `Deconfigured` because the
/// configuration-changed flag starts set. That event is not a lost lease.
pub fn lost_lease(leased: bool) -> bool {
    leased
}

/// A renew that keeps the same address, mask, gateway, and DNS is silent.
pub fn lease_changed(previous: Option<Lease>, next: Lease) -> bool {
    previous != Some(next)
}

pub fn prefix_to_mask(prefix: u8) -> [u8; 4] {
    let prefix = prefix.min(32);
    if prefix == 0 {
        return [0; 4];
    }
    let mask = u32::MAX << (32 - prefix);
    mask.to_be_bytes()
}

pub fn dns_from_config(servers: &[[u8; 4]]) -> ([[u8; 4]; 3], u8) {
    let mut dns = [[0u8; 4]; 3];
    let mut count = 0u8;
    for server in servers {
        if count as usize >= dns.len() {
            break;
        }
        dns[count as usize] = *server;
        count += 1;
    }
    (dns, count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smoltcp::iface::{Config, Interface, SocketSet};
    use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
    use smoltcp::socket::dhcpv4;
    use smoltcp::time::Instant;
    use smoltcp::wire::{EthernetAddress, IpCidr, Ipv4Address};
    use std::vec::Vec;

    const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    const SERVER_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
    const SERVER_IP: [u8; 4] = [192, 168, 1, 1];
    const OFFER_IP: [u8; 4] = [192, 168, 1, 50];
    const MASK: [u8; 4] = [255, 255, 255, 0];
    const DNS: [u8; 4] = [192, 168, 1, 1];

    #[test]
    fn a_fresh_client_reports_deconfigured_once() {
        let mut socket = dhcpv4::Socket::new();
        assert_eq!(socket.poll(), Some(dhcpv4::Event::Deconfigured));
        assert_eq!(socket.poll(), None);
        assert!(!lost_lease(false));
        assert!(lost_lease(true));
    }

    #[test]
    fn prefix_and_dns_helpers_match_the_kernel() {
        assert_eq!(prefix_to_mask(24), [255, 255, 255, 0]);
        assert_eq!(prefix_to_mask(0), [0, 0, 0, 0]);
        assert_eq!(prefix_to_mask(32), [255, 255, 255, 255]);
        let (dns, n) = dns_from_config(&[[1, 1, 1, 1], [8, 8, 8, 8], [9, 9, 9, 9], [4, 4, 4, 4]]);
        assert_eq!(n, 3);
        assert_eq!(dns[2], [9, 9, 9, 9]);
        let lease = Lease {
            ip: OFFER_IP,
            mask: MASK,
            gateway: SERVER_IP,
            dns: [DNS, [0; 4], [0; 4]],
            dns_n: 1,
        };
        assert!(!lease_changed(Some(lease), lease));
        let mut moved = lease;
        moved.ip = [192, 168, 1, 51];
        assert!(lease_changed(Some(lease), moved));
        assert_eq!(lease.prefix(), 24);
    }

    #[test]
    fn configured_lease_does_not_leave_poll_delay_at_zero() {
        let mut client = Client::boot();
        client.acquire(8);
        let delay = client.poll_delay_ms(client.now);
        assert!(
            delay >= 1_000,
            "poll_delay after Configured was {delay} ms, which would spin"
        );
        let mut polls = 0u32;
        let start = client.now;
        while client.now < start + 500 {
            client.now += 10;
            client.poll();
            polls += 1;
            let delay = client.poll_delay_ms(client.now);
            assert!(
                delay > 0,
                "idle poll_delay dropped to zero at t={} ms",
                client.now
            );
        }
        assert!(polls < 80, "idle DHCP polling ran {polls} times in 500 ms");
        assert!(client.renew_requests().is_empty(), "a renew left before T1");
    }

    #[test]
    fn dropping_the_socket_skips_renewal() {
        let mut client = Client::boot();
        client.acquire(8);
        client.sockets.remove(client.handle);
        client.now += client.poll_delay_ms(client.now) as i64;
        client.poll();
        client.answer_arp();
        client.poll();
        assert!(
            client.renew_requests().is_empty(),
            "a removed DHCP socket still renewed"
        );
    }

    #[test]
    fn t1_renew_sends_unicast_request_and_keeps_the_lease() {
        let mut client = Client::boot();
        client.acquire(8);
        client.seed_server_neighbor();
        client.now += client.poll_delay_ms(client.now) as i64;
        client.server.lease_secs = 8;
        client.poll();
        let renews = client.renew_requests();
        assert_eq!(renews.len(), 1, "T1 did not unicast a DHCPREQUEST");
        assert_eq!(&renews[0][30..34], &SERVER_IP);
        assert_eq!(dhcp_ciaddr(&renews[0]), OFFER_IP);
        client.serve();
        client.poll();
        match client.socket_poll() {
            None => {}
            Some(dhcpv4::Event::Configured(config)) => {
                assert_eq!(config.address.address().0, OFFER_IP);
            }
            other => panic!("renew produced {other:?}"),
        }
        let delay = client.poll_delay_ms(client.now);
        assert!(delay >= 1_000, "poll_delay after renew was {delay} ms");
        assert_eq!(client.iface_ip(), Some(OFFER_IP));
    }

    #[test]
    fn renew_can_move_address_prefix_gateway_and_dns() {
        let mut client = Client::boot();
        client.acquire(8);
        client.seed_server_neighbor();
        client.now += client.poll_delay_ms(client.now) as i64;
        client.server.yiaddr = [192, 168, 1, 77];
        client.server.mask = [255, 255, 0, 0];
        client.server.router = [192, 168, 1, 254];
        client.server.dns = [8, 8, 8, 8];
        client.server.lease_secs = 8;
        client.poll();
        client.serve();
        client.poll();
        let (ip, prefix, router, dns) = {
            let event = client.socket_poll().expect("changed renew");
            let dhcpv4::Event::Configured(config) = event else {
                panic!("renew with a new address deconfigured");
            };
            (
                config.address.address().0,
                config.address.prefix_len(),
                config.router.map(|addr| addr.0),
                config.dns_servers[0].0,
            )
        };
        assert_eq!(ip, [192, 168, 1, 77]);
        assert_eq!(prefix, 16);
        assert_eq!(router, Some([192, 168, 1, 254]));
        assert_eq!(dns, [8, 8, 8, 8]);
        client.apply(ip, prefix, router);
        assert_eq!(client.iface_ip(), Some([192, 168, 1, 77]));
    }

    #[test]
    fn t2_rebind_broadcasts_when_renew_is_ignored() {
        let mut client = Client::boot();
        client.acquire(8);
        client.seed_server_neighbor();
        client.server.ignore_renew = true;
        client.now += client.poll_delay_ms(client.now) as i64;
        client.poll();
        assert_eq!(client.renew_requests().len(), 1);
        client.now += 3_000;
        client.server.ignore_renew = false;
        client.server.lease_secs = 8;
        client.poll();
        let rebinds = client.rebind_requests();
        assert!(
            !rebinds.is_empty(),
            "T2 did not broadcast a DHCPREQUEST, tx={:?}",
            client
                .dev
                .tx
                .iter()
                .map(|frame| dhcp_type(frame))
                .collect::<Vec<_>>()
        );
        client.serve();
        client.poll();
        let _ = client.socket_poll();
        assert_eq!(client.iface_ip(), Some(OFFER_IP));
        let delay = client.poll_delay_ms(client.now);
        assert!(delay > 0, "poll_delay after rebind was {delay} ms");
    }

    #[test]
    fn expiry_deconfigures_and_the_client_discovers_again() {
        let mut client = Client::boot();
        client.acquire(8);
        client.server.silent = true;
        client.now += 8_000;
        client.poll();
        assert_eq!(client.socket_poll(), Some(dhcpv4::Event::Deconfigured));
        client.deconfigure();
        assert_eq!(client.iface_ip(), None);
        client.server.silent = false;
        client.server.yiaddr = [192, 168, 1, 60];
        client.now = 8_100;
        client.poll();
        client.serve();
        client.poll();
        client.serve();
        client.poll();
        let (ip, prefix, router) = {
            let event = client.socket_poll().expect("re-acquired");
            let dhcpv4::Event::Configured(config) = event else {
                panic!("discovery after expiry did not configure");
            };
            (
                config.address.address().0,
                config.address.prefix_len(),
                config.router.map(|addr| addr.0),
            )
        };
        assert_eq!(ip, [192, 168, 1, 60]);
        client.apply(ip, prefix, router);
        assert_eq!(client.iface_ip(), Some([192, 168, 1, 60]));
        let delay = client.poll_delay_ms(client.now);
        assert!(delay > 0, "poll_delay after re-acquire was {delay} ms");
    }

    #[test]
    fn nak_during_renew_deconfigures() {
        let mut client = Client::boot();
        client.acquire(8);
        client.seed_server_neighbor();
        client.server.nak_renew = true;
        client.now += client.poll_delay_ms(client.now) as i64;
        client.poll();
        client.serve();
        client.poll();
        assert_eq!(client.socket_poll(), Some(dhcpv4::Event::Deconfigured));
        client.deconfigure();
        assert_eq!(client.iface_ip(), None);
    }

    #[test]
    fn undrained_configured_event_does_not_zero_poll_delay() {
        let mut client = Client::boot();
        client.handshake(8);
        // Leave the Configured event sitting in the socket. poll_at still
        // follows T1, so the delay is not zero.
        let delay = client.poll_delay_ms(client.now);
        assert!(
            delay >= 1_000,
            "undrained Configured left poll_delay at {delay} ms"
        );
        assert!(matches!(
            client.socket_poll(),
            Some(dhcpv4::Event::Configured(_))
        ));
    }

    struct Server {
        yiaddr: [u8; 4],
        mask: [u8; 4],
        router: [u8; 4],
        dns: [u8; 4],
        lease_secs: u32,
        ignore_renew: bool,
        nak_renew: bool,
        silent: bool,
    }

    struct Client {
        now: i64,
        dev: Pipe,
        iface: Interface,
        sockets: SocketSet<'static>,
        handle: smoltcp::iface::SocketHandle,
        server: Server,
        seen_tx: usize,
    }

    impl Client {
        fn boot() -> Self {
            let mut dev = Pipe::default();
            let eth = EthernetAddress::from_bytes(&MAC);
            let mut config = Config::new(eth.into());
            config.random_seed = 0x1234_5678_9abc_def0;
            let iface = Interface::new(config, &mut dev, Instant::from_millis(0));
            let mut sockets = SocketSet::new(Vec::new());
            let mut dhcp = dhcpv4::Socket::new();
            dhcp.set_parameter_request_list(&[1, 3, 6]);
            let mut retry = dhcpv4::RetryConfig::default();
            retry.discover_timeout = smoltcp::time::Duration::from_secs(1);
            retry.initial_request_timeout = smoltcp::time::Duration::from_secs(1);
            retry.request_retries = 4;
            dhcp.set_retry_config(retry);
            let handle = sockets.add(dhcp);
            // Drain the startup Deconfigured so later polls see lease events.
            let _ = sockets.get_mut::<dhcpv4::Socket>(handle).poll();
            Self {
                now: 0,
                dev,
                iface,
                sockets,
                handle,
                server: Server {
                    yiaddr: OFFER_IP,
                    mask: MASK,
                    router: SERVER_IP,
                    dns: DNS,
                    lease_secs: 8,
                    ignore_renew: false,
                    nak_renew: false,
                    silent: false,
                },
                seen_tx: 0,
            }
        }

        fn handshake(&mut self, lease_secs: u32) {
            self.server.lease_secs = lease_secs;
            self.poll();
            self.serve();
            self.now += 1;
            self.poll();
            self.serve();
            self.now += 1;
            self.poll();
        }

        fn acquire(&mut self, lease_secs: u32) {
            self.handshake(lease_secs);
            let (ip, prefix, router) = {
                let event = self.socket_poll().expect("lease");
                let dhcpv4::Event::Configured(config) = event else {
                    panic!("expected Configured");
                };
                (
                    config.address.address().0,
                    config.address.prefix_len(),
                    config.router.map(|addr| addr.0),
                )
            };
            assert_eq!(ip, OFFER_IP);
            self.apply(ip, prefix, router);
        }

        fn apply(&mut self, ip: [u8; 4], prefix: u8, router: Option<[u8; 4]>) {
            let addr = Ipv4Address::from_bytes(&ip);
            self.iface.update_ip_addrs(|addrs| {
                addrs.clear();
                addrs.push(IpCidr::new(addr.into(), prefix)).ok();
            });
            let _ = self.iface.routes_mut().remove_default_ipv4_route();
            if let Some(router) = router {
                self.iface
                    .routes_mut()
                    .add_default_ipv4_route(Ipv4Address::from_bytes(&router))
                    .ok();
            }
        }

        fn deconfigure(&mut self) {
            self.iface.update_ip_addrs(|addrs| {
                addrs.clear();
            });
            let _ = self.iface.routes_mut().remove_default_ipv4_route();
        }

        fn poll(&mut self) {
            let _ = self.iface.poll(
                Instant::from_millis(self.now),
                &mut self.dev,
                &mut self.sockets,
            );
        }

        fn socket_poll(&mut self) -> Option<dhcpv4::Event<'_>> {
            self.sockets.get_mut::<dhcpv4::Socket>(self.handle).poll()
        }

        fn poll_delay_ms(&mut self, now: i64) -> u64 {
            self.iface
                .poll_delay(Instant::from_millis(now), &self.sockets)
                .map(|delay| delay.total_millis())
                .unwrap_or(u64::MAX)
        }

        fn serve(&mut self) {
            if self.server.silent {
                self.seen_tx = self.dev.tx.len();
                return;
            }
            let pending: Vec<Vec<u8>> = self.dev.tx[self.seen_tx..].to_vec();
            self.seen_tx = self.dev.tx.len();
            for frame in pending {
                if let Some(reply) = arp_reply(&frame) {
                    self.dev.rx.push(reply);
                    continue;
                }
                let Some(kind) = dhcp_type(&frame) else {
                    continue;
                };
                let xid = dhcp_xid(&frame);
                match kind {
                    1 => self.dev.rx.push(boot_reply(
                        2,
                        xid,
                        self.server.yiaddr,
                        self.server.mask,
                        self.server.router,
                        self.server.dns,
                        self.server.lease_secs,
                    )),
                    3 if dhcp_ciaddr(&frame) == [0, 0, 0, 0] => self.dev.rx.push(boot_reply(
                        5,
                        xid,
                        self.server.yiaddr,
                        self.server.mask,
                        self.server.router,
                        self.server.dns,
                        self.server.lease_secs,
                    )),
                    3 if self.server.nak_renew => {
                        self.dev.rx.push(boot_reply(
                            6,
                            xid,
                            [0, 0, 0, 0],
                            self.server.mask,
                            self.server.router,
                            self.server.dns,
                            0,
                        ));
                    }
                    3 if !self.server.ignore_renew => self.dev.rx.push(boot_reply(
                        5,
                        xid,
                        self.server.yiaddr,
                        self.server.mask,
                        self.server.router,
                        self.server.dns,
                        self.server.lease_secs,
                    )),
                    _ => {}
                }
            }
        }

        fn seed_server_neighbor(&mut self) {
            self.dev.rx.push(arp_reply_for(SERVER_IP, SERVER_MAC));
            self.poll();
        }

        fn answer_arp(&mut self) {
            self.serve();
        }

        fn renew_requests(&self) -> Vec<Vec<u8>> {
            self.dev
                .tx
                .iter()
                .filter(|frame| dhcp_type(frame) == Some(3) && dhcp_ciaddr(frame) == OFFER_IP)
                .filter(|frame| frame[0] != 0xff)
                .cloned()
                .collect()
        }

        fn rebind_requests(&self) -> Vec<Vec<u8>> {
            self.dev
                .tx
                .iter()
                .filter(|frame| dhcp_type(frame) == Some(3) && dhcp_ciaddr(frame) == OFFER_IP)
                .filter(|frame| frame[..6] == [0xff; 6])
                .cloned()
                .collect()
        }

        fn iface_ip(&self) -> Option<[u8; 4]> {
            self.iface.ipv4_addr().map(|addr| addr.0)
        }
    }

    fn dhcp_type(frame: &[u8]) -> Option<u8> {
        if frame.len() < 42 + 240 || frame[12] != 0x08 || frame[13] != 0x00 {
            return None;
        }
        if frame[23] != 17 || frame[34] != 0 || frame[35] != 68 {
            return None;
        }
        let mut o = 42 + 240;
        while o + 2 < frame.len() {
            let kind = frame[o];
            if kind == 255 {
                return None;
            }
            if kind == 0 {
                o += 1;
                continue;
            }
            let n = frame[o + 1] as usize;
            if kind == 53 && n == 1 {
                return Some(frame[o + 2]);
            }
            o += 2 + n;
        }
        None
    }

    fn dhcp_xid(frame: &[u8]) -> u32 {
        u32::from_be_bytes([frame[46], frame[47], frame[48], frame[49]])
    }

    fn dhcp_ciaddr(frame: &[u8]) -> [u8; 4] {
        [frame[54], frame[55], frame[56], frame[57]]
    }

    fn arp_reply(frame: &[u8]) -> Option<Vec<u8>> {
        if frame.len() < 42 || frame[12] != 0x08 || frame[13] != 0x06 {
            return None;
        }
        if frame[20] != 0 || frame[21] != 1 {
            return None;
        }
        let tpa = [frame[38], frame[39], frame[40], frame[41]];
        if tpa != SERVER_IP {
            return None;
        }
        Some(arp_reply_for(SERVER_IP, SERVER_MAC))
    }

    fn arp_reply_for(ip: [u8; 4], mac: [u8; 6]) -> Vec<u8> {
        let mut dst = vec![0u8; 60];
        dst[..6].copy_from_slice(&MAC);
        dst[6..12].copy_from_slice(&mac);
        dst[12] = 0x08;
        dst[13] = 0x06;
        dst[14] = 0x00;
        dst[15] = 0x01;
        dst[16] = 0x08;
        dst[17] = 0x00;
        dst[18] = 6;
        dst[19] = 4;
        dst[20] = 0x00;
        dst[21] = 0x02;
        dst[22..28].copy_from_slice(&mac);
        dst[28..32].copy_from_slice(&ip);
        dst[32..38].copy_from_slice(&MAC);
        dst[38..42].copy_from_slice(&OFFER_IP);
        dst
    }

    fn boot_reply(
        msg: u8,
        xid: u32,
        yiaddr: [u8; 4],
        mask: [u8; 4],
        router: [u8; 4],
        dns: [u8; 4],
        lease_secs: u32,
    ) -> Vec<u8> {
        let mut dst = vec![0u8; 316];
        dst[..6].copy_from_slice(&MAC);
        dst[6..12].copy_from_slice(&SERVER_MAC);
        dst[12] = 0x08;
        dst[13] = 0x00;
        dst[14] = 0x45;
        let ip_total: u16 = 302;
        dst[16] = (ip_total >> 8) as u8;
        dst[17] = ip_total as u8;
        dst[22] = 64;
        dst[23] = 17;
        dst[26..30].copy_from_slice(&SERVER_IP);
        dst[30..34].copy_from_slice(&[255, 255, 255, 255]);
        dst[34] = 0;
        dst[35] = 67;
        dst[36] = 0;
        dst[37] = 68;
        let udp_len: u16 = 282;
        dst[38] = (udp_len >> 8) as u8;
        dst[39] = udp_len as u8;
        let dhcp = 42;
        dst[dhcp] = 2;
        dst[dhcp + 1] = 1;
        dst[dhcp + 2] = 6;
        dst[dhcp + 4] = (xid >> 24) as u8;
        dst[dhcp + 5] = (xid >> 16) as u8;
        dst[dhcp + 6] = (xid >> 8) as u8;
        dst[dhcp + 7] = xid as u8;
        dst[dhcp + 16..dhcp + 20].copy_from_slice(&yiaddr);
        dst[dhcp + 20..dhcp + 24].copy_from_slice(&SERVER_IP);
        dst[dhcp + 28..dhcp + 34].copy_from_slice(&MAC);
        dst[dhcp + 236] = 0x63;
        dst[dhcp + 237] = 0x82;
        dst[dhcp + 238] = 0x53;
        dst[dhcp + 239] = 0x63;
        let mut o = dhcp + 240;
        o = put_opt(&mut dst, o, 53, &[msg]);
        o = put_opt(&mut dst, o, 54, &SERVER_IP);
        if msg != 6 {
            o = put_opt(&mut dst, o, 1, &mask);
            o = put_opt(&mut dst, o, 3, &router);
            o = put_opt(&mut dst, o, 6, &dns);
            o = put_opt(&mut dst, o, 51, &lease_secs.to_be_bytes());
        }
        dst[o] = 255;
        let ip_sum = finish(add(0, &dst[14..34]));
        dst[24] = (ip_sum >> 8) as u8;
        dst[25] = ip_sum as u8;
        let mut sum = add(0, &dst[26..34]);
        sum += 17;
        sum += udp_len as u32;
        sum = add(sum, &dst[34..34 + udp_len as usize]);
        let udp_sum = finish(sum);
        let udp_sum = if udp_sum == 0 { 0xffff } else { udp_sum };
        dst[40] = (udp_sum >> 8) as u8;
        dst[41] = udp_sum as u8;
        dst
    }

    fn put_opt(dst: &mut [u8], at: usize, kind: u8, data: &[u8]) -> usize {
        dst[at] = kind;
        dst[at + 1] = data.len() as u8;
        dst[at + 2..at + 2 + data.len()].copy_from_slice(data);
        at + 2 + data.len()
    }

    fn add(mut sum: u32, data: &[u8]) -> u32 {
        let mut i = 0;
        while i + 1 < data.len() {
            sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
            i += 2;
        }
        if i < data.len() {
            sum += (data[i] as u32) << 8;
        }
        sum
    }

    fn finish(mut sum: u32) -> u16 {
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !sum as u16
    }

    #[derive(Default)]
    struct Pipe {
        rx: Vec<Vec<u8>>,
        tx: Vec<Vec<u8>>,
    }

    struct RxTok {
        pkt: Vec<u8>,
    }

    struct TxTok<'a> {
        tx: &'a mut Vec<Vec<u8>>,
    }

    impl Device for Pipe {
        type RxToken<'a> = RxTok;
        type TxToken<'a> = TxTok<'a>;

        fn receive(
            &mut self,
            _timestamp: Instant,
        ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
            let pkt = self.rx.pop()?;
            Some((RxTok { pkt }, TxTok { tx: &mut self.tx }))
        }

        fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
            Some(TxTok { tx: &mut self.tx })
        }

        fn capabilities(&self) -> DeviceCapabilities {
            let mut caps = DeviceCapabilities::default();
            caps.max_transmission_unit = 1514;
            caps.medium = Medium::Ethernet;
            caps
        }
    }

    impl RxToken for RxTok {
        fn consume<R, F>(mut self, f: F) -> R
        where
            F: FnOnce(&mut [u8]) -> R,
        {
            f(&mut self.pkt)
        }
    }

    impl TxToken for TxTok<'_> {
        fn consume<R, F>(self, len: usize, f: F) -> R
        where
            F: FnOnce(&mut [u8]) -> R,
        {
            let mut buf = vec![0u8; len];
            let result = f(&mut buf);
            self.tx.push(buf);
            result
        }
    }
}
