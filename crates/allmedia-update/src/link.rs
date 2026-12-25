//! Which addresses may be asked.

use std::net::IpAddr;

use allmedia_net::Url;

/// Whether `url` may be asked, or may have given an answer, when it all began
/// with `source`: over `https`. A server on this very machine may use `http`,
/// for tests, but a site may not send the app there.
pub(crate) fn may_fetch(url: &Url, source: &Url) -> bool {
    url.scheme() == "https" || (is_this_machine(source) && is_this_machine(url))
}

/// Whether it is plain `http` to a loopback address. A name such as
/// `localhost` does not count: what it means is up to others.
pub(crate) fn is_this_machine(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let address = host.trim_matches(['[', ']']).parse::<IpAddr>();
    url.scheme() == "http" && address.is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_this_machine() {
        let may = |url: &str, source: &str| {
            may_fetch(&Url::parse(url).unwrap(), &Url::parse(source).unwrap())
        };
        let site = "https://files.example/f";
        assert!(may(site, site));
        assert!(may("https://cdn.example/f", site));
        assert!(!may("http://files.example/f", site));
        assert!(!may("http://127.0.0.1/f", site));
        for here in [
            "http://127.0.0.1:80/f",
            "http://127.9.9.9/f",
            "http://[::1]:8/f",
        ] {
            assert!(may(here, here), "{here}");
            assert!(may(site, here), "{here}");
            assert!(!may("http://files.example/f", here), "{here}");
        }
        for elsewhere in [
            "http://files.example/f",
            "http://localhost/f",
            "http://127.0.0.1.example/f",
            "http://10.0.0.1/f",
            "http://0.0.0.0/f",
            "ftp://127.0.0.1/f",
            "file:///f",
        ] {
            assert!(!may(elsewhere, elsewhere), "{elsewhere}");
        }
    }
}
