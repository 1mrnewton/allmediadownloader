//! Which addresses are private, and asking the caller before a connection to
//! one is opened.
//!
//! See [`Net::send_once`](crate::Net::send_once).

use std::{
    error::Error,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use hyper_util::client::legacy::connect::dns::GaiResolver;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tower_service::Service;
use url::{Host, Url};

/// Whether `address` is this machine, belongs to the user's own network or the
/// provider's inner one, or is no address of the internet at all. Nobody out
/// there can reach it, so a link from a stranger has no business there.
///
/// These count, by the registries of IANA:
///
/// - this machine: `127.0.0.0/8`, `::1`, and the unspecified `0.0.0.0/8` and
///   `::`, for which systems connect to themselves;
/// - private networks: `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, unique
///   local `fc00::/7` and the older site-local `fec0::/10`;
/// - link-local `169.254.0.0/16` and `fe80::/10`, where clouds keep the keys of
///   a server;
/// - shared address space, `100.64.0.0/10`, between a provider and its
///   customers, which private VPNs use too;
/// - multicast and broadcast, `224.0.0.0/4`, `ff00::/8`, `255.255.255.255`;
/// - what is set aside for protocols: `192.0.0.0/24`, `192.88.99.0/24` and
///   `2001::/23`;
/// - documentation: `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`,
///   `2001:db8::/32` and `3fff::/20`;
/// - reserved: `240.0.0.0/4`, and all of IPv6 outside `2000::/3`, the only part
///   that is given out for the internet.
///
/// An IPv6 address that leads to an IPv4 address is judged by that one: mapped
/// `::ffff:a.b.c.d`, compatible `::a.b.c.d`, NAT64 `64:ff9b::/96`, 6to4
/// `2002::/16` and Teredo `2001::/32`. Teredo names two, a server and a client,
/// and one that is private is enough.
///
/// The blocks for measuring devices, `198.18.0.0/15` and `2001:2::/48`, do not
/// count. Some VPN and proxy programs give every public name an address from
/// the first, and their users would get nothing at all.
///
/// ```
/// use allmedia_net::is_private;
///
/// assert!(is_private("192.168.1.1".parse()?));
/// assert!(is_private("::ffff:127.0.0.1".parse()?));
/// assert!(!is_private("1.1.1.1".parse()?));
/// # Ok::<(), std::net::AddrParseError>(())
/// ```
pub fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_private_v4(address),
        IpAddr::V6(address) => is_private_v6(address),
    }
}

fn is_private_v4(address: Ipv4Addr) -> bool {
    address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_documentation()
        || matches!(
            address.octets(),
            [0 | 224.., ..] | [100, 64..=127, ..] | [192, 0, 0, _] | [192, 88, 99, _]
        )
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    let v4 =
        |high: u16, low: u16| is_private_v4(Ipv4Addr::from(u32::from(high) << 16 | u32::from(low)));
    match address.segments() {
        // Mapped and compatible, NAT64, and 6to4. `::` and `::1` are in the
        // first as well, as 0.0.0.0 and 0.0.0.1.
        [0, 0, 0, 0, 0, 0xffff | 0, high, low]
        | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
        | [0x2002, high, low, ..] => v4(high, low),
        // Teredo. The address of the client has all its bits turned over.
        [0x2001, 0, server_high, server_low, _, _, high, low] => {
            v4(server_high, server_low) || v4(!high, !low)
        }
        // For measuring devices.
        [0x2001, 2, 0, ..] => false,
        // For protocols, and for documentation.
        [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x3fff, 0..=0xfff, ..] => true,
        [0x2000..=0x3fff, ..] => false,
        _ => true,
    }
}

/// Whether `host`, as it is in a link, is this machine or in a private network,
/// as far as it says so itself:
///
/// - an address for which [`is_private`] is true. IPv6 may be in brackets, and
///   IPv4 in any form that [`Url`] reads: `127.1`, `0x7f.0.0.1`, `2130706433`;
/// - a name that is known only there: one without a dot (`localhost`,
///   `router`), and those that end in `.localhost`, `.local`, `.internal` or
///   `.home.arpa`.
///
/// Capital letters and a dot at the end make no difference. What can't be read
/// as a host counts as local, since nobody can say where it leads.
///
/// Nothing is looked up. An ordinary name can stand for a private address all
/// the same. To find out, give [`is_private`] to
/// [`Net::send_once`](crate::Net::send_once), which asks when it connects.
///
/// ```
/// use allmedia_net::is_local_host;
///
/// assert!(is_local_host("nas.local"));
/// assert!(is_local_host("[::1]"));
/// assert!(!is_local_host("local.example"));
/// ```
pub fn is_local_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    // `Host` reads these only in brackets.
    if let Ok(address) = host.parse::<Ipv6Addr>() {
        return is_private(address.into());
    }
    let name = match Host::parse(host) {
        Ok(Host::Domain(name)) => name,
        Ok(Host::Ipv4(address)) => return is_private(address.into()),
        Ok(Host::Ipv6(address)) => return is_private(address.into()),
        Err(_) => return true,
    };
    // There can be one again: other scripts have full stops of their own.
    let name = name.trim_end_matches('.');
    let ending = name.rsplit_once('.').map(|(_, ending)| ending);
    matches!(ending, None | Some("localhost" | "local" | "internal"))
        || name == "home.arpa"
        || name.ends_with(".home.arpa")
}

/// Says whether a connection to an address may be opened.
pub(crate) type Allowed = fn(IpAddr) -> bool;

tokio::task_local! {
    /// The rule for the request being sent in this task.
    static ALLOWED: Allowed;
}

/// Runs `request`, in which a name stands only for the addresses that
/// `allowed` accepts.
pub(crate) async fn guarded<F: Future>(allowed: Allowed, request: F) -> F::Output {
    ALLOWED.scope(allowed, request).await
}

/// Whether `allowed` accepts the address in `url`. `reqwest` connects to that
/// without asking [`Resolver`]. A name is left to it.
pub(crate) fn is_allowed(url: &Url, allowed: Allowed) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => allowed(ip.into()),
        Some(Host::Ipv6(ip)) => allowed(ip.into()),
        _ => true,
    }
}

/// Asks the system for the addresses of a name, as `reqwest` does by default,
/// and keeps those that the rule of the request accepts.
///
/// It is asked only when a connection is opened. So it belongs to a client
/// that opens one for every request.
pub(crate) struct Resolver;

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        // Read here and not in the future, which may move to another task.
        // Should the rule ever get lost on the way, nothing is allowed.
        let allowed = ALLOWED.try_get().unwrap_or(|_| false);
        Box::pin(async move {
            let all = GaiResolver::new().call(name.as_str().parse()?).await?;
            let all: Vec<SocketAddr> = all.filter(|address| allowed(address.ip())).collect();
            if all.is_empty() {
                return Err(NotAllowed.into());
            }
            Ok(Box::new(all.into_iter()) as Addrs)
        })
    }
}

/// Whether `e` is the refusal of [`Resolver`].
pub(crate) fn is_refusal(e: &reqwest::Error) -> bool {
    std::iter::successors(e.source(), |e| (*e).source()).any(|e| e.is::<NotAllowed>())
}

#[derive(Debug)]
struct NotAllowed;

impl fmt::Display for NotAllowed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("none of the host's addresses is allowed")
    }
}

impl Error for NotAllowed {}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(address: &str) -> Ipv4Addr {
        address.parse().expect(address)
    }

    fn v6(address: &str) -> Ipv6Addr {
        address.parse().expect(address)
    }

    /// The first and the last address of every private range of IPv4, and
    /// between which public ones it lies.
    const V4: [(Option<&str>, &str, &str, Option<&str>); 14] = [
        (None, "0.0.0.0", "0.255.255.255", Some("1.0.0.0")),
        (
            Some("9.255.255.255"),
            "10.0.0.0",
            "10.255.255.255",
            Some("11.0.0.0"),
        ),
        (
            Some("100.63.255.255"),
            "100.64.0.0",
            "100.127.255.255",
            Some("100.128.0.0"),
        ),
        (
            Some("126.255.255.255"),
            "127.0.0.0",
            "127.255.255.255",
            Some("128.0.0.0"),
        ),
        (
            Some("169.253.255.255"),
            "169.254.0.0",
            "169.254.255.255",
            Some("169.255.0.0"),
        ),
        (
            Some("172.15.255.255"),
            "172.16.0.0",
            "172.31.255.255",
            Some("172.32.0.0"),
        ),
        (
            Some("191.255.255.255"),
            "192.0.0.0",
            "192.0.0.255",
            Some("192.0.1.0"),
        ),
        (
            Some("192.0.1.255"),
            "192.0.2.0",
            "192.0.2.255",
            Some("192.0.3.0"),
        ),
        (
            Some("192.88.98.255"),
            "192.88.99.0",
            "192.88.99.255",
            Some("192.88.100.0"),
        ),
        (
            Some("192.167.255.255"),
            "192.168.0.0",
            "192.168.255.255",
            Some("192.169.0.0"),
        ),
        (
            Some("198.51.99.255"),
            "198.51.100.0",
            "198.51.100.255",
            Some("198.51.101.0"),
        ),
        (
            Some("203.0.112.255"),
            "203.0.113.0",
            "203.0.113.255",
            Some("203.0.114.0"),
        ),
        // Multicast, and right behind it what is reserved, up to broadcast.
        (
            Some("223.255.255.255"),
            "224.0.0.0",
            "239.255.255.255",
            None,
        ),
        (None, "240.0.0.0", "255.255.255.255", None),
    ];

    /// All of the table, and whether each is private.
    fn table() -> impl Iterator<Item = (Ipv4Addr, bool)> {
        let public = ["1.1.1.1", "8.8.8.8", "198.18.0.0", "198.19.255.255"];
        let rows = V4.iter().flat_map(|&(before, first, last, after)| {
            let outside = [before, after].into_iter().flatten();
            let inside = [first, last].map(|address| (v4(address), true));
            inside.into_iter().chain(outside.map(|a| (v4(a), false)))
        });
        rows.chain(public.map(|address| (v4(address), false)))
    }

    #[test]
    fn private_ranges_of_ipv4_end_where_they_should() {
        for (address, expected) in table() {
            assert_eq!(is_private(address.into()), expected, "{address}");
        }
    }

    #[test]
    fn private_ranges_of_ipv6_end_where_they_should() {
        for private in [
            // Unspecified and loopback.
            "::",
            "::1",
            // NAT64 within a network of one's own.
            "64:ff9b:1::",
            "64:ff9b:1:ffff:ffff:ffff:ffff:ffff",
            "64:ff9b:1::808:808",
            // To be thrown away, and a dummy.
            "100::1",
            "100:0:0:1::1",
            // For protocols, but for Teredo and the block for measurements.
            "2001:1::",
            "2001:1:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:2:1::",
            "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff",
            // Documentation.
            "2001:db8::",
            "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff",
            "3fff::",
            "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff",
            // Segment routing.
            "5f00::1",
            // Unique local, link-local, site-local, multicast. What lies
            // between them is reserved, so there is no public one beside them.
            "fbff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fc00::",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fe00::",
            "fe80::",
            "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fec0::",
            "feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "ff00::",
            "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            // Around the part for the internet.
            "1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "4000::",
        ] {
            assert!(is_private(v6(private).into()), "{private}");
        }
        for public in [
            "2000::",
            "2000:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:2::",
            "2001:2:0:ffff:ffff:ffff:ffff:ffff",
            "2001:200::",
            "2001:db7:ffff:ffff:ffff:ffff:ffff:ffff",
            "2001:db9::",
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
            "3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "3fff:1000::",
            "3fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        ] {
            assert!(!is_private(v6(public).into()), "{public}");
        }
    }

    #[test]
    fn an_ipv4_address_in_an_ipv6_one_is_judged_like_itself() {
        let public = u128::from(u32::from(v4("8.8.8.8")));
        for (inner, expected) in table() {
            let bits = u128::from(u32::from(inner));
            let prefix = |address: &str| u128::from(v6(address));
            // The client is turned over, here as well as in the address.
            let teredo = |server: u128, client: u128| {
                prefix("2001::") | server << 64 | (client ^ 0xffff_ffff)
            };
            for (form, address) in [
                ("mapped", prefix("::ffff:0:0") | bits),
                ("compatible", bits),
                ("NAT64", prefix("64:ff9b::") | bits),
                ("6to4", prefix("2002::1") | bits << 80),
                ("Teredo, the client", teredo(public, bits)),
                ("Teredo, the server", teredo(bits, public)),
            ] {
                let address = Ipv6Addr::from(address);
                let is_private = is_private(address.into());
                assert_eq!(is_private, expected, "{form} {inner}: {address}");
            }
        }
        // Written out, with the client of each Teredo address.
        for (address, expected) in [
            ("2001:0:4136:e378:8000:63bf:3fff:fdd2", true), // 192.0.2.45
            ("2001:0:4136:e378:8000:63bf:3f57:fefe", true), // 192.168.1.1
            ("2001:0:4136:e378:8000:63bf:f7f7:f7f7", false), // 8.8.8.8
            ("2002:c0a8:101::1", true),
            ("2002:808:808::1", false),
        ] {
            assert_eq!(is_private(v6(address).into()), expected, "{address}");
        }
    }

    #[test]
    fn beside_the_forms_with_an_ipv4_address_nothing_counts_as_one() {
        for private in [
            "::1:808:808",
            "::fffe:808:808",
            "::ffff:0:808:808",
            "64:ff9a::808:808",
            "64:ff9b::1:808:808",
            "64:ff9c::808:808",
        ] {
            assert!(is_private(v6(private).into()), "{private}");
        }
        // Here they would be private ones.
        for public in ["2003:a00:1::", "2003:7f00:1::1"] {
            assert!(!is_private(v6(public).into()), "{public}");
        }
    }

    #[test]
    fn hosts_that_say_that_they_are_local() {
        for local in [
            "localhost",
            "LOCALHOST.",
            "a.localhost",
            "a.b.LocalHost",
            "router",
            "nas.local",
            "nas.local.",
            "nas.local..",
            "NAS.Local",
            "metadata.google.internal",
            "home.arpa",
            "tv.home.arpa",
            "tv.home.arpa.",
            "127.0.0.1",
            "127.0.0.1.",
            "192.168.1.1",
            "::1",
            "[::1]",
            "fe80::1",
            "[FD00::1]",
            "[::ffff:10.0.0.1]",
            "::ffff:10.0.0.1",
            // IPv4 in odd ways.
            "127.1",
            "127.0.1",
            "2130706433",
            "0x7f000001",
            "0x7f.0.0.1",
            "0X7F.1",
            "0177.0.0.1",
            "017700000001",
            "0300.0250.1.1",
            "0",
            // With letters, digits and full stops of other scripts.
            "ｌｏｃａｌｈｏｓｔ",
            "nas。local。",
            "１２７.0.0.1",
            // No host at all.
            "",
            ".",
            "a b.example",
            "1.2.3.256",
            "[::1",
            "fe80::1%en0",
        ] {
            assert!(is_local_host(local), "{local:?}");
        }
        for public in [
            "h.example",
            "H.example.",
            "local.example",
            "localhost.example",
            "internal.example",
            "home.arpa.example",
            "xhome.arpa",
            "my.arpa",
            "nas.localx",
            "a_b.example",
            "bücher.example",
            "1.1.1.1",
            "1.1.1.1.",
            "0x01010101",
            "16843009",
            "127.0.0.1.example",
            "2606:4700::1",
            "[2606:4700::1]",
            "[::ffff:1.1.1.1]",
        ] {
            assert!(!is_local_host(public), "{public:?}");
        }
    }

    #[test]
    fn a_link_and_its_host_get_the_same_answer() {
        for (link, expected) in [
            ("http://0300.0250.1.1./", true),
            ("http://[::FFFF:127.0.0.1]:80/", true),
            ("http://me@LOCALHOST./", true),
            ("udp://Tracker.LOCAL:80/", true),
            ("http://0x01010101/", false),
            ("udp://Tracker.Example:80/", false),
        ] {
            let url = Url::parse(link).expect(link);
            let host = url.host_str().expect(link);
            assert_eq!(is_local_host(host), expected, "{link}");
        }
    }
}
