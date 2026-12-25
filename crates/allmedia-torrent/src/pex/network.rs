//! Which addresses are of use to whom.

use std::net::{IpAddr, SocketAddr};

/// Where an address can be reached from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Network {
    /// Everywhere.
    Public,
    /// The same machine.
    Loopback,
    /// 10.0.0.0/8 (RFC 1918).
    Ten,
    /// 172.16.0.0/12.
    OneSevenTwo,
    /// 192.168.0.0/16.
    OneNineTwo,
    /// 100.64.0.0/10, between a provider and its customers (RFC 6598).
    Shared,
    /// 169.254.0.0/16, one cable.
    Link,
    /// fc00::/7. The first 48 bits are drawn at random for each network (RFC
    /// 4193).
    UniqueLocal([u16; 3]),
}

impl Network {
    /// `None` if nothing can be connected to at `ip`.
    fn of(ip: IpAddr) -> Option<Self> {
        match ip.to_canonical() {
            IpAddr::V4(ip) => match ip.octets() {
                // "This network", multicast, and reserved up to the broadcast
                // address.
                [0 | 224.., ..] => None,
                [127, ..] => Some(Self::Loopback),
                [10, ..] => Some(Self::Ten),
                [172, 16..=31, ..] => Some(Self::OneSevenTwo),
                [192, 168, ..] => Some(Self::OneNineTwo),
                [100, 64..=127, ..] => Some(Self::Shared),
                [169, 254, ..] => Some(Self::Link),
                _ => Some(Self::Public),
            },
            IpAddr::V6(ip) => match ip.segments() {
                // A link-local address (fe80::/10) needs the name of an
                // interface, which a message does not have.
                [0xfe80..=0xfebf | 0xff00.., ..] => None,
                _ if ip.is_unspecified() => None,
                _ if ip.is_loopback() => Some(Self::Loopback),
                [a @ 0xfc00..=0xfdff, b, c, ..] => Some(Self::UniqueLocal([a, b, c])),
                _ => Some(Self::Public),
            },
        }
    }
}

/// True if someone at `ip` can be expected to reach `address`.
pub(super) fn is_reachable(address: SocketAddr, ip: IpAddr) -> bool {
    let network = Network::of(address.ip());
    let same = || network == Network::of(ip);
    address.port() != 0 && network.is_some_and(|network| network == Network::Public || same())
}

/// True for an address that is one host for the whole world.
pub(super) fn is_public(ip: IpAddr) -> bool {
    Network::of(ip) == Some(Network::Public)
}

/// The address with an IPv4 address in IPv6 clothes made a plain one, and
/// without what a message cannot carry.
pub(super) fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const SOMEWHERE: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 77));

    #[test]
    fn who_can_reach_what() {
        let everybody = [
            "1.2.3.4:1",
            "172.15.0.1:80",
            "172.32.0.1:80",
            "192.169.0.1:80",
            "100.63.0.1:80",
            "100.128.0.1:80",
            "223.255.255.255:65535",
            "[2001:db8::1]:6881",
        ];
        for address in everybody {
            let address = address.parse().unwrap();
            assert!(is_reachable(address, SOMEWHERE), "{address}");
            assert!(is_public(address.ip()));
        }
        let nobody = [
            "1.2.3.4:0",
            "0.0.0.0:80",
            "0.1.2.3:80",
            "224.0.0.1:80",
            "239.255.255.255:80",
            "240.0.0.1:80",
            "255.255.255.255:80",
            "[::]:80",
            "[ff02::1]:80",
            "[fe80::1]:80",
            "[::ffff:224.0.0.1]:80",
            "[::ffff:0.0.0.0]:80",
            "[2001:db8::1]:0",
        ];
        for address in nobody {
            let address: SocketAddr = address.parse().unwrap();
            assert!(!is_reachable(address, SOMEWHERE), "{address}");
            assert!(!is_reachable(address, address.ip()), "{address}");
        }
    }

    #[test]
    fn a_private_address_is_for_its_own_network() {
        let networks = [
            ["127.0.0.1", "127.9.9.9"],
            ["10.0.0.1", "10.255.0.1"],
            ["172.16.0.1", "172.31.0.1"],
            ["192.168.0.1", "192.168.99.1"],
            ["100.64.0.1", "100.127.0.1"],
            ["169.254.0.1", "169.254.9.9"],
            ["fd12:3456:789a::1", "fd12:3456:789a:9::1"],
            ["fd12:3456:789b::1", "fd12:3456:789b:9::1"],
        ];
        for (at, [one, other]) in networks.iter().enumerate() {
            let address = SocketAddr::new(one.parse().unwrap(), 6881);
            assert!(is_reachable(address, other.parse().unwrap()), "{address}");
            assert!(!is_reachable(address, SOMEWHERE), "{address}");
            assert!(!is_public(address.ip()));
            for (_, [stranger, _]) in networks.iter().enumerate().filter(|(n, _)| *n != at) {
                assert!(!is_reachable(address, stranger.parse().unwrap()));
            }
        }
        // `::1` and an IPv4 address in IPv6 clothes.
        let address = "[::1]:80".parse().unwrap();
        assert!(is_reachable(address, "127.0.0.1".parse().unwrap()));
        let address = "[::ffff:10.0.0.1]:80".parse().unwrap();
        assert!(is_reachable(address, "10.0.0.2".parse().unwrap()));
        assert!(!is_reachable(address, SOMEWHERE));
    }
}
