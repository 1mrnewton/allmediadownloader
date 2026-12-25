//! Which addresses are of use to whom.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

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
            IpAddr::V6(Ipv6Addr::LOCALHOST) => Some(Self::Loopback),
            IpAddr::V6(ip) => match ip.segments() {
                [a @ 0xfc00..=0xfdff, b, c, ..] => Some(Self::UniqueLocal([a, b, c])),
                // Through a gateway to IPv4 (RFC 6052), and from one (6to4, RFC
                // 3056). Both are only for addresses that are public.
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] | [0x2002, high, low, ..] => {
                    let [a, b] = high.to_be_bytes();
                    let [c, d] = low.to_be_bytes();
                    let inside = Self::of(IpAddr::from([a, b, c, d]));
                    inside.filter(|network| *network == Self::Public)
                }
                // All that has been given out so far for the whole world.
                [0x2000..=0x3fff, ..] => Some(Self::Public),
                // Among the rest are the unspecified address, multicast, old
                // forms with an IPv4 address (::/96), site-local ones
                // (fec0::/10), and link-local ones (fe80::/10), which need the
                // name of an interface that a message does not have.
                _ => None,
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
            "[3fff:ffff::1]:80",
            "[64:ff9b::102:304]:80",
            "[2002:102:304::1]:80",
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
            // 127.0.0.1, 10.0.0.1 and 1.2.3.4 in the oldest form.
            "[::7f00:1]:80",
            "[::a00:1]:80",
            "[::102:304]:80",
            // 10.0.0.1, 192.168.0.1, 127.0.0.1 and 224.0.0.1 behind gateways.
            "[64:ff9b::a00:1]:80",
            "[64:ff9b::c0a8:1]:80",
            "[64:ff9b::7f00:1]:80",
            "[2002:a00:1::]:80",
            "[2002:7f00:1::1]:80",
            "[2002:e000:1::1]:80",
            // A gateway of a private network (RFC 8215).
            "[64:ff9b:1::102:304]:80",
            "[fec0::1]:80",
            "[feff::1]:80",
            "[100::1]:80",
            "[4000::1]:80",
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
