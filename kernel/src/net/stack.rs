use super::EthernetDevice;
use alloc::vec;
use alloc::vec::Vec;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::icmp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, Icmpv4Packet, Icmpv4Repr, IpAddress, IpCidr, Ipv4Address};

/// ICMP identifier bound on the watchdog echo socket.
pub const ICMP_IDENT: u16 = config::watchdog::IDENT;
const ICMP_ECHO_DATA: &[u8] = b"piwd";

pub struct NetworkStack {
    iface: Interface,
    sockets: SocketSet<'static>,
    icmp: Option<SocketHandle>,
}

impl NetworkStack {
    pub fn new(device: &mut EthernetDevice) -> Self {
        let mac = device.mac_address();
        let ethernet_addr = EthernetAddress::from_bytes(&mac);

        let mut config = Config::new(ethernet_addr.into());
        // A zero seed makes every board pick the same DHCP xid and TCP ISN.
        let mut seed = 0xA5A5_u64;
        for (shift, byte) in mac.iter().enumerate() {
            seed |= (*byte as u64) << (shift * 8);
        }
        config.random_seed = seed;
        let iface = Interface::new(config, device, Instant::ZERO);

        let sockets = SocketSet::new(Vec::new());

        Self {
            iface,
            sockets,
            icmp: None,
        }
    }

    fn icmp_handle(&mut self) -> SocketHandle {
        if let Some(handle) = self.icmp {
            return handle;
        }
        let rx = icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 4], vec![0; 256]);
        let tx = icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 4], vec![0; 256]);
        let mut socket = icmp::Socket::new(rx, tx);
        let _ = socket.bind(icmp::Endpoint::Ident(ICMP_IDENT));
        let handle = self.sockets.add(socket);
        self.icmp = Some(handle);
        handle
    }

    pub fn configure_static(&mut self, ip: [u8; 4], netmask: [u8; 4], gateway: [u8; 4]) {
        let ip_addr = Ipv4Address::from_bytes(&ip);
        let prefix_len = netmask_to_prefix_len(netmask);

        self.iface.update_ip_addrs(|addrs| {
            addrs.clear();
            addrs.push(IpCidr::new(ip_addr.into(), prefix_len)).ok();
        });

        let _ = self.iface.routes_mut().remove_default_ipv4_route();
        self.iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::from_bytes(&gateway))
            .ok();
    }

    /// Drop the leased address and the default route. DHCP calls this on
    /// `Event::Deconfigured` before it asks for a new lease.
    pub fn deconfigure(&mut self) {
        self.iface.update_ip_addrs(|addrs| {
            addrs.clear();
        });
        let _ = self.iface.routes_mut().remove_default_ipv4_route();
    }

    /// `Interface::poll` answers ARP and ICMPv4 echo for the configured
    /// address. No extra socket is required.
    pub fn poll(&mut self, timestamp: Instant, device: &mut EthernetDevice) {
        self.iface.poll(timestamp, device, &mut self.sockets);
    }

    pub fn poll_delay(&mut self, timestamp: Instant) -> Option<smoltcp::time::Duration> {
        self.iface.poll_delay(timestamp, &self.sockets)
    }

    pub fn sockets_mut(&mut self) -> &mut SocketSet<'static> {
        &mut self.sockets
    }

    pub fn connect_tcp(
        &mut self,
        handle: smoltcp::iface::SocketHandle,
        ip: [u8; 4],
        port: u16,
        local: u16,
    ) -> Result<(), ()> {
        use smoltcp::socket::tcp;
        use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint, Ipv4Address};
        let remote = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address(ip)), port);
        let local_ep = IpListenEndpoint {
            addr: None,
            port: local,
        };
        let cx = self.iface.context();
        let socket = self.sockets.get_mut::<tcp::Socket>(handle);
        socket.connect(cx, remote, local_ep).map_err(|_| ())
    }

    /// Queue one ICMPv4 echo request to `ip`. The identifier is the bound
    /// watchdog ident. `seq` is the echo sequence.
    pub fn icmp_send(&mut self, ip: [u8; 4], seq: u16) -> Result<(), ()> {
        let repr = Icmpv4Repr::EchoRequest {
            ident: ICMP_IDENT,
            seq_no: seq,
            data: ICMP_ECHO_DATA,
        };
        let mut payload = [0u8; 32];
        let len = repr.buffer_len();
        if len > payload.len() {
            return Err(());
        }
        let mut packet = Icmpv4Packet::new_unchecked(&mut payload[..len]);
        repr.emit(&mut packet, &smoltcp::phy::ChecksumCapabilities::default());
        let handle = self.icmp_handle();
        let socket = self.sockets.get_mut::<icmp::Socket>(handle);
        if !socket.can_send() {
            return Err(());
        }
        socket
            .send_slice(
                &payload[..len],
                IpAddress::Ipv4(Ipv4Address::from_bytes(&ip)),
            )
            .map_err(|_| ())
    }

    /// Take one ICMP packet. `Ok(Some((src, seq)))` is an echo reply for
    /// the watchdog ident. `Ok(None)` is a packet that did not match.
    /// `Err(())` means the receive buffer is empty.
    pub fn icmp_recv(&mut self) -> Result<Option<([u8; 4], u16)>, ()> {
        let Some(handle) = self.icmp else {
            return Err(());
        };
        let socket = self.sockets.get_mut::<icmp::Socket>(handle);
        if !socket.can_recv() {
            return Err(());
        }
        match socket.recv() {
            Ok((data, IpAddress::Ipv4(src))) => {
                let Ok(packet) = Icmpv4Packet::new_checked(data) else {
                    return Ok(None);
                };
                let Ok(repr) =
                    Icmpv4Repr::parse(&packet, &smoltcp::phy::ChecksumCapabilities::default())
                else {
                    return Ok(None);
                };
                match repr {
                    Icmpv4Repr::EchoReply { ident, seq_no, .. } if ident == ICMP_IDENT => {
                        Ok(Some((src.0, seq_no)))
                    }
                    _ => Ok(None),
                }
            }
            Err(_) => Err(()),
        }
    }
}

fn netmask_to_prefix_len(netmask: [u8; 4]) -> u8 {
    let mask = u32::from_be_bytes(netmask);
    let ones = mask.leading_ones();
    if ones + mask.trailing_zeros() == 32 {
        ones as u8
    } else {
        // A holey mask is not a prefix. Keep the usual LAN length rather
        // than treating the leading run as the installed prefix.
        24
    }
}

#[cfg(test)]
mod tests {
    use super::netmask_to_prefix_len;

    #[test]
    fn contiguous_netmasks_become_their_prefix_length() {
        assert_eq!(netmask_to_prefix_len([255, 255, 255, 0]), 24);
        assert_eq!(netmask_to_prefix_len([255, 255, 0, 0]), 16);
        assert_eq!(netmask_to_prefix_len([255, 0, 0, 0]), 8);
        assert_eq!(netmask_to_prefix_len([255, 255, 255, 128]), 25);
        assert_eq!(netmask_to_prefix_len([255, 255, 255, 252]), 30);
        assert_eq!(netmask_to_prefix_len([255, 255, 255, 255]), 32);
        assert_eq!(netmask_to_prefix_len([0, 0, 0, 0]), 0);
    }

    #[test]
    fn holey_netmasks_do_not_use_leading_ones() {
        assert_eq!(netmask_to_prefix_len([255, 0, 255, 0]), 24);
        assert_eq!(netmask_to_prefix_len([0, 255, 255, 0]), 24);
        assert_eq!(netmask_to_prefix_len([255, 255, 0, 255]), 24);
        assert_ne!(netmask_to_prefix_len([255, 0, 255, 0]), 8);
    }
}
