//! Which addresses the DHT deals with, and how many of one owner.

use std::net::{Ipv4Addr, SocketAddrV4};

/// The most nodes with one IP address in the routing table, and among the
/// eight closest of a lookup.
pub(super) const MAX_PER_ADDRESS: usize = 2;

/// The most nodes from one /24 network, in the same places.
pub(super) const MAX_PER_NETWORK: usize = 4;

/// Which addresses are dealt with, and what counts as one owner.
///
/// A node can call itself whatever it likes, so ids say nothing about who is
/// behind them. Addresses do: they are harder to come by. The default holds
/// everybody to that. It has to be switched off for nodes that all run on
/// one machine or in one private network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddressRules {
    /// For the internet, and the default. Only public addresses are dealt
    /// with: packets from others are dropped, and nodes and peers with
    /// others are passed over, so that no stranger can point this client at
    /// its own local network. One IP address may have 2 nodes in the routing
    /// table and a /24 network 4, and the limits on replies and on stored
    /// peers count for each IP address.
    #[default]
    Strict,
    /// For tests on one machine, and for a DHT within a private network.
    /// Every address a packet can be sent to is dealt with, there is no
    /// limit to the nodes of one address, and all other limits count for
    /// each IP address and port. Never use it on the internet.
    Local,
}

impl AddressRules {
    /// True if nodes and peers at this address are dealt with.
    pub fn allow(self, address: SocketAddrV4) -> bool {
        let ip = address.ip();
        let possible = !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast();
        address.port() != 0
            && possible
            && match self {
                Self::Strict => is_public(*ip),
                Self::Local => true,
            }
    }

    /// Who a limit counts for: the IP address (with port 0), or under
    /// [`Local`](Self::Local) the address with its port.
    pub(super) fn owner(self, address: SocketAddrV4) -> SocketAddrV4 {
        match self {
            Self::Strict => SocketAddrV4::new(*address.ip(), 0),
            Self::Local => address,
        }
    }

    /// True if `others` hold as many nodes of the owner of `address` as are
    /// allowed.
    pub(super) fn crowded(
        self,
        address: SocketAddrV4,
        others: impl Iterator<Item = SocketAddrV4>,
    ) -> bool {
        self.crowded_by(1, address, others)
    }

    /// The same with limits that are `times` as high.
    pub(super) fn crowded_by(
        self,
        times: usize,
        address: SocketAddrV4,
        others: impl Iterator<Item = SocketAddrV4>,
    ) -> bool {
        if self == Self::Local {
            return false;
        }
        let (mut same_address, mut same_network) = (0, 0);
        for other in others {
            same_address += usize::from(other.ip() == address.ip());
            same_network += usize::from(same_24(other, address));
        }
        same_address >= times * MAX_PER_ADDRESS || same_network >= times * MAX_PER_NETWORK
    }
}

/// True if both are in one /24 network.
pub(super) fn same_24(one: SocketAddrV4, other: SocketAddrV4) -> bool {
    one.ip().octets()[..3] == other.ip().octets()[..3]
}

/// True for addresses that are routed on the internet: none of the blocks
/// that IANA sets aside.
fn is_public(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let reserved = ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        // Shared by the customers of one provider (RFC 6598).
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        // For measuring network devices (RFC 2544).
        || (a == 198 && (18..20).contains(&b));
    !reserved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(address: &str) -> SocketAddrV4 {
        address.parse().unwrap()
    }

    #[test]
    fn strict_is_the_default_and_takes_public_addresses_only() {
        let rules = AddressRules::default();
        assert_eq!(rules, AddressRules::Strict);
        for good in ["1.1.1.1:1", "100.63.0.1:6881", "223.255.255.1:65535"] {
            assert!(rules.allow(at(good)), "{good}");
        }
        for bad in [
            "1.1.1.1:0",
            "0.0.0.0:1",
            "0.1.2.3:1",
            "10.0.0.1:1",
            "100.64.0.1:1",
            "100.127.255.255:1",
            "127.0.0.1:1",
            "169.254.1.1:1",
            "172.16.0.1:1",
            "192.0.0.1:1",
            "192.0.2.1:1",
            "192.168.1.1:1",
            "198.18.0.1:1",
            "198.19.255.255:1",
            "224.0.0.1:1",
            "240.0.0.1:1",
            "255.255.255.255:1",
        ] {
            assert!(!rules.allow(at(bad)), "{bad}");
        }
    }

    #[test]
    fn local_takes_whatever_a_packet_can_be_sent_to() {
        let rules = AddressRules::Local;
        for good in ["127.0.0.1:1", "192.168.1.1:1", "1.1.1.1:1"] {
            assert!(rules.allow(at(good)), "{good}");
        }
        for bad in ["127.0.0.1:0", "0.0.0.0:1", "224.0.0.1:1"] {
            assert!(!rules.allow(at(bad)), "{bad}");
        }
    }

    #[test]
    fn an_address_and_a_network_are_crowded_at_their_limits() {
        let same_address = [at("1.2.3.4:1"), at("1.2.3.4:2")];
        let same_network = [
            at("1.2.3.4:1"),
            at("1.2.3.5:1"),
            at("1.2.3.6:1"),
            at("1.2.3.7:1"),
        ];
        let crowded = |rules: AddressRules, address, others: &[SocketAddrV4]| {
            rules.crowded(at(address), others.iter().copied())
        };
        let strict = AddressRules::Strict;
        assert!(!crowded(strict, "1.2.3.4:3", &same_address[..1]));
        assert!(crowded(strict, "1.2.3.4:3", &same_address));
        assert!(!crowded(strict, "1.2.3.9:3", &same_address));
        assert!(!crowded(strict, "1.2.3.9:3", &same_network[..3]));
        assert!(crowded(strict, "1.2.3.9:3", &same_network));
        assert!(!crowded(strict, "1.2.4.9:3", &same_network));
        assert!(!crowded(AddressRules::Local, "1.2.3.4:3", &same_network));

        let twice =
            |others: &[SocketAddrV4]| strict.crowded_by(2, at("1.2.3.9:3"), others.iter().copied());
        assert!(!twice(&same_network));
        assert!(twice(&[same_network, same_network].concat()));
    }
}
