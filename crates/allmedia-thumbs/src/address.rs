//! Which addresses a page from the internet may not send us to.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use allmedia_net::Url;

/// Whether `address` is this machine, or belongs to the user's own network or
/// the provider's inner one: nothing that a page on the internet could reach
/// itself.
///
/// `198.18.0.0/15` is not counted, although it is set aside for tests of
/// devices. Some VPN and proxy programs give every public name an address from
/// it, and their users would see no picture at all.
pub fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_private_v4(address),
        IpAddr::V6(address) => match embedded_v4(address) {
            Some(inner) => is_private_v4(inner),
            None => is_private_v6(address),
        },
    }
}

fn is_private_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        // "This network": systems connect to themselves for 0.0.0.0.
        || a == 0
        // Between a provider and its customers. Also used by private VPNs.
        || (a == 100 && (64..128).contains(&b))
        || (a, b, c) == (192, 0, 0)
        // Groups, and what is reserved, up to the broadcast address.
        || a >= 224
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    let first = address.segments()[0];
    address.is_unspecified()
        || address.is_loopback()
        || address.is_unique_local()
        || address.is_unicast_link_local()
        || address.is_multicast()
        // `fec0::/10`, the private addresses of old.
        || first & 0xffc0 == 0xfec0
        // Translation to IPv4 within one's own network.
        || address.segments()[..3] == [0x64, 0xff9b, 1]
}

/// The IPv4 address that an IPv6 address stands for, if it is of a kind that
/// ends up there.
fn embedded_v4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let v4 = |high: u16, low: u16| Some(Ipv4Addr::from(u32::from(high) << 16 | u32::from(low)));
    match address.segments() {
        // `::` and `::1` are addresses of their own.
        [0, 0, 0, 0, 0, 0, 0, 0 | 1] => None,
        // `::ffff:a.b.c.d`, and the older `::a.b.c.d`.
        [0, 0, 0, 0, 0, 0xffff | 0, high, low] => v4(high, low),
        // NAT64: how a network without IPv4 reaches such addresses.
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => v4(high, low),
        // 6to4.
        [0x2002, high, low, ..] => v4(high, low),
        _ => None,
    }
}

/// Whether `url` leads to this machine or into a private network, as far as
/// the link itself says: by a private address, or by a name that is only
/// known there (`localhost`, `nas.local`, `router`).
///
/// For [`ThumbRequest::page_is_local`](crate::ThumbRequest::page_is_local). An
/// ordinary name that stands for a private address is not recognised, because
/// nothing is looked up here.
pub fn is_local(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = bare.parse() {
        return is_private(address);
    }
    // `Url` has made the name lower case.
    let ending = host.rsplit_once('.').map(|(_, ending)| ending);
    matches!(ending, None | Some("localhost" | "local" | "internal"))
        || host.ends_with(".home.arpa")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses() {
        for address in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.9.9.9",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.168.0.1",
            "192.168.255.255",
            "224.0.0.251",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::7f00:1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
            "64:ff9b::10.0.0.1",
            "64:ff9b:1::808:808",
            "2002:c0a8:0101::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "ff02::fb",
        ] {
            assert!(is_private(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn public_addresses() {
        for address in [
            "1.1.1.1",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "126.255.255.255",
            "128.0.0.1",
            "169.253.255.255",
            "172.15.255.255",
            "172.32.0.1",
            "192.0.1.1",
            "192.167.255.255",
            "192.169.0.1",
            "198.18.0.7",
            "223.255.255.255",
            "::ffff:8.8.8.8",
            "64:ff9b::8.8.8.8",
            "2002:808:808::1",
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
            "2a00:1450:4009::1",
        ] {
            assert!(!is_private(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn local_links() {
        let is_local = |link: &str| is_local(&Url::parse(link).unwrap());
        for link in [
            "http://localhost:8080/a.jpg",
            "http://LOCALHOST./a.jpg",
            "http://media.localhost/a.jpg",
            "http://nas.local/a.jpg",
            "http://nas.local./a.jpg",
            "http://router/a.jpg",
            "http://metadata.google.internal/a.jpg",
            "http://tv.home.arpa/a.jpg",
            "http://127.0.0.1/a.jpg",
            "http://127.1/a.jpg",
            "http://2130706433/a.jpg",
            "http://0x7f.0.0.1/a.jpg",
            "http://0300.0250.1.1/a.jpg",
            "http://192.168.1.1./a.jpg",
            "http://[::1]:80/a.jpg",
            "http://[::ffff:10.0.0.1]/a.jpg",
        ] {
            assert!(is_local(link), "{link}");
        }
        for link in [
            "https://cdn.example/a.jpg",
            "https://local.example/a.jpg",
            "https://localhost.example/a.jpg",
            "https://8.8.8.8/a.jpg",
            "https://[2606:4700:4700::1111]/a.jpg",
            "data:image/png;base64,AAAA",
        ] {
            assert!(!is_local(link), "{link}");
        }
    }
}
