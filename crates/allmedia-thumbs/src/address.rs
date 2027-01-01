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
    use super::*;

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
