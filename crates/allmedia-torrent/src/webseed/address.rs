//! Where the files are, and where nobody may send us.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::Info;
use crate::magnet::percent;

/// The address of a web seed, as a torrent or a magnet link gives it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WebSeed(String);

impl WebSeed {
    /// `None` if it is neither `http` nor `https`. BEP 19 also has FTP, which
    /// is not spoken here.
    pub fn new(link: &str) -> Option<Self> {
        let link = link.trim();
        // What is behind a `#` is not sent to servers.
        let link = link.split_once('#').map_or(link, |(link, _)| link);
        let (scheme, rest) = link.split_once("://")?;
        let is_http = ["http", "https"]
            .iter()
            .any(|known| scheme.eq_ignore_ascii_case(known));
        (is_http && !rest.is_empty()).then(|| Self(link.to_owned()))
    }

    /// The address as it was given. It can hold a login or a key.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The address of file `index` of the torrent. `None` if there is no such
    /// file, and for padding.
    ///
    /// For a torrent of one file the address is that of the file, unless it
    /// ends in `/`: then the name of the torrent is added. For several files
    /// the name of the torrent and the path of the file are added, and a `/`
    /// before them if there is none.
    ///
    /// Names are added byte for byte as the torrent has them, also if they are
    /// not UTF-8, with everything escaped but letters, digits, `-`, `.`, `_`
    /// and `~`. The rest of the address stays as it is, a query as well.
    pub fn file(&self, info: &Info, index: usize) -> Option<String> {
        let path = info.raw_path(index)?;
        let mut address = self.0.clone();
        if info.is_single_file() && !address.ends_with('/') {
            return Some(address);
        }
        if !address.ends_with('/') {
            address.push('/');
        }
        for (at, part) in path.iter().enumerate() {
            if at > 0 {
                address.push('/');
            }
            // Writing to a string does not fail.
            let _ = percent::encode_bytes(&mut address, part, b"");
        }
        Some(address)
    }
}

/// Whether `address` is this machine, or belongs to the user's own network or
/// the provider's inner one. Whoever makes a torrent could otherwise have us
/// ask the devices there for something.
///
/// `198.18.0.0/15` is not counted, although it is set aside for tests of
/// devices: some VPN and proxy programs give every public name an address from
/// it.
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
        // Between a provider and its customers. Private VPNs use it too.
        || (a == 100 && (64..128).contains(&b))
        || (a, b, c) == (192, 0, 0)
        // Groups, and what is reserved, up to the broadcast address.
        || a >= 224
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    let segments = address.segments();
    address.is_unspecified()
        || address.is_loopback()
        || address.is_unique_local()
        || address.is_unicast_link_local()
        || address.is_multicast()
        // `fec0::/10`, the private addresses of old.
        || segments[0] & 0xffc0 == 0xfec0
        // Translation to IPv4 within one's own network.
        || segments[..3] == [0x64, 0xff9b, 1]
}

/// The IPv4 address that an IPv6 address leads to, if it is of such a kind.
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

/// Whether the host of a link is this machine or in a private network, as far
/// as the link itself says: by a private address, or by a name that is only
/// known there (`localhost`, `nas.local`, `router`).
///
/// An ordinary name can stand for a private address all the same. That shows
/// only when it is looked up, and then [`is_private`] has the answer.
pub fn is_local_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = bare.parse() {
        return is_private(address);
    }
    let host = host.to_ascii_lowercase();
    match host.rsplit_once('.') {
        None => true,
        Some((_, ending)) => {
            matches!(ending, "localhost" | "local" | "internal") || host.ends_with(".home.arpa")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bencode::Item;

    fn info(name: &[u8], files: Option<&[&[&[u8]]]>) -> Info {
        let mut dict = vec![
            ("name", Item::from(name.to_vec())),
            ("piece length", Item::from(16_384)),
            ("pieces", Item::from(vec![0; 20])),
        ];
        match files {
            None => dict.push(("length", Item::from(5))),
            Some(files) => {
                let file = |path: &&[&[u8]]| {
                    let parts = path.iter().map(|part| Item::from(part.to_vec()));
                    Item::dict([("length", Item::from(5)), ("path", Item::list(parts))])
                };
                dict.push(("files", Item::list(files.iter().map(file))));
            }
        }
        Info::from_bytes(&Item::dict(dict).encode()).expect("a torrent")
    }

    fn file(link: &str, info: &Info, index: usize) -> String {
        let seed = WebSeed::new(link).expect("a web seed");
        seed.file(info, index).expect("a file")
    }

    #[test]
    fn a_single_file_is_at_the_address_or_below_a_folder() {
        let info = info(b"file.exe", None);
        // The examples of BEP 19.
        let link = "http://mirror.com/file.exe";
        assert_eq!(file(link, &info, 0), link);
        assert_eq!(file("http://mirror.com/", &info, 0), link);
        // Not even the name has to be the same.
        let link = "https://h/get?id=7";
        assert_eq!(file(link, &info, 0), link);
        assert_eq!(WebSeed::new(link).expect("one").file(&info, 1), None);
    }

    #[test]
    fn several_files_are_in_a_folder_with_the_name_of_the_torrent() {
        let info = info(b"michael", Some(&[&[b"Readme.txt"], &[b"a", b"b"]]));
        let readme = "http://mirror.com/pub/michael/Readme.txt";
        assert_eq!(file("http://mirror.com/pub/", &info, 0), readme);
        // Many torrents forget the slash.
        assert_eq!(file("http://mirror.com/pub", &info, 0), readme);
        let other = "http://mirror.com/pub/michael/a/b";
        assert_eq!(file("http://mirror.com/pub/", &info, 1), other);
    }

    #[test]
    fn names_are_escaped_part_by_part_as_the_bytes_they_are() {
        let info = info(
            "50% & more?".as_bytes(),
            Some(&[
                &["ä b".as_bytes(), b"#1+1=2;[x].txt"],
                // Not UTF-8, with a byte that a disk cannot hold, one that
                // looks like an escape already, and a dot at the end.
                &[b"caf\xe9", b"a:%41\xff."],
            ]),
        );
        assert_eq!(
            file("http://h/", &info, 0),
            "http://h/50%25%20%26%20more%3F/%C3%A4%20b/%231%2B1%3D2%3B%5Bx%5D.txt"
        );
        assert_eq!(
            file("http://h/", &info, 1),
            "http://h/50%25%20%26%20more%3F/caf%E9/a%3A%2541%FF."
        );
    }

    #[test]
    fn a_name_of_one_file_that_is_not_utf_8_is_kept_too() {
        let info = info(b"\xe9.bin", None);
        assert_eq!(file("http://h/", &info, 0), "http://h/%E9.bin");
    }

    #[test]
    fn only_http_is_spoken() {
        for link in ["ftp://h/x", "h/x", "", "http://", "file:///etc/hosts"] {
            assert_eq!(WebSeed::new(link), None, "{link}");
        }
        let seed = WebSeed::new(" HTTPS://H/x#part ").expect("a web seed");
        assert_eq!(seed.as_str(), "HTTPS://H/x");
    }

    #[test]
    fn private_addresses_are_told_from_public_ones() {
        for private in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.1",
            "192.168.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::10.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::1",
            "2002:c0a8:101::1",
            "fc00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(is_private(private.parse().expect(private)), "{private}");
        }
        for public in [
            "1.1.1.1",
            "100.63.0.1",
            "100.128.0.1",
            "172.32.0.1",
            "198.18.0.1",
            "223.255.255.255",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "2002:101:101::1",
            "2606:4700::1",
        ] {
            assert!(!is_private(public.parse().expect(public)), "{public}");
        }
    }

    #[test]
    fn some_names_say_that_they_are_local() {
        for local in [
            "localhost",
            "LOCALHOST.",
            "a.localhost",
            "router",
            "nas.local",
            "x.internal",
            "x.home.arpa",
            "127.0.0.1",
            "[::1]",
            "::1",
        ] {
            assert!(is_local_host(local), "{local}");
        }
        for public in ["h.example", "1.1.1.1", "[2606:4700::1]", "local.example"] {
            assert!(!is_local_host(public), "{public}");
        }
    }
}
