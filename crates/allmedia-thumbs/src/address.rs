//! Which addresses a page from the internet may not send us to.

use allmedia_net::{Url, is_local_host};

/// Whether `url` leads to this machine or into a private network, as far as
/// the link itself says: by a private address, or by a name that is only
/// known there (`localhost`, `nas.local`, `router`).
///
/// For [`ThumbRequest::page_is_local`](crate::ThumbRequest::page_is_local). An
/// ordinary name that stands for a private address is not recognised, because
/// nothing is looked up here.
pub fn is_local(url: &Url) -> bool {
    url.host_str().is_some_and(is_local_host)
}

#[cfg(test)]
mod tests {
    use allmedia_net::is_private;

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
