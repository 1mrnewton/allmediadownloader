//! Which links a script may take and which hosts it may ask.

use allmedia_extract::{Url, host_matches};

/// The test door: the only address a file may name in place of a domain, and
/// the only one that is asked over plain `http`.
const THIS_MACHINE: &str = "127.0.0.1";

/// Whether `text` can stand in a list of hosts: a domain with a dot in it, as
/// it is written in a link, or the test door.
pub(crate) fn is_host(text: &str) -> bool {
    let plain = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.');
    let domain = || {
        // Numbers such as `10.1` and `0x7f.1` are read as an address.
        let link = Url::parse(&format!("https://{text}/")).ok();
        link.is_some_and(|link| link.domain() == Some(text))
    };
    text == THIS_MACHINE
        || (text.len() <= 253
            && text.contains('.')
            && text.bytes().all(plain)
            && text.split('.').all(|label| !label.is_empty())
            && domain())
}

/// Whether `hosts` lets scripts out to this very machine. For tests only.
pub(crate) fn has_test_door(hosts: &[String]) -> bool {
    hosts.iter().any(|host| host == THIS_MACHINE)
}

/// Whether `url` is on one of `hosts` or on a subdomain of one.
pub(crate) fn is_on(hosts: &[String], url: &Url) -> bool {
    hosts.iter().any(|host| host_matches(url, host))
}

fn is_this_machine(url: &Url) -> bool {
    url.host_str() == Some(THIS_MACHINE)
}

/// The same link over `https`, which is all a script can ask. One to the test
/// door stays as it is.
pub(crate) fn over_https(url: &Url) -> Url {
    let mut url = url.clone();
    if url.scheme() == "http" && !is_this_machine(&url) {
        // This fails only between schemes that are less alike.
        let _ = url.set_scheme("https");
    }
    url
}

/// Whether a script that was given `link` may ask `url`: on one of `hosts`
/// and over `https`. The test door is open only if the link itself is on this
/// machine, so that no site can send the app there.
pub(crate) fn may_ask(hosts: &[String], link: &Url, url: &Url) -> bool {
    is_on(hosts, url)
        && match is_this_machine(url) {
            true => is_this_machine(link),
            false => url.scheme() == "https",
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_is_a_domain_as_links_write_it() {
        for host in ["a.example", "cdn-1.a.example", "xn--bcher-kva.example"] {
            assert!(is_host(host), "{host}");
        }
        assert!(is_host("127.0.0.1"));
        for other in [
            "",
            "com",
            "localhost",
            "A.example",
            "bücher.example",
            ".a.example",
            "a.example.",
            "a..example",
            "*.example",
            "a.example/x",
            "a.example:80",
            "me@a.example",
            "https://a.example",
            " a.example",
            "10.0.0.1",
            "127.0.0.2",
            "0x7f.1",
            "[::1]",
        ] {
            assert!(!is_host(other), "{other:?}");
        }
        assert!(!is_host(&format!("{}.example", "a.".repeat(130))));
    }

    #[test]
    fn a_link_is_put_over_https_except_to_this_machine() {
        for (link, expected) in [
            ("http://a.example/v?x=1#t", "https://a.example/v?x=1#t"),
            ("http://a.example:80/v", "https://a.example/v"),
            ("http://a.example:8080/v", "https://a.example:8080/v"),
            ("https://a.example/v", "https://a.example/v"),
            ("http://127.0.0.1:81/v", "http://127.0.0.1:81/v"),
        ] {
            let link = over_https(&Url::parse(link).unwrap());
            assert_eq!(link.as_str(), expected);
        }
    }

    #[test]
    fn only_listed_hosts_over_https_or_this_machine_for_a_link_to_it() {
        let hosts = ["a.example".to_owned(), "127.0.0.1".to_owned()];
        let may = |link: &str, url: &str| {
            may_ask(
                &hosts,
                &Url::parse(link).unwrap(),
                &Url::parse(url).unwrap(),
            )
        };
        let (site, here) = ("https://a.example/v", "http://127.0.0.1:81/v");
        for url in ["https://a.example/", "https://api.a.example:8443/x"] {
            assert!(may(site, url), "{url}");
            assert!(may(here, url), "{url}");
        }
        for url in [
            "http://a.example/",
            "https://b.example/",
            "https://nota.example/",
            "https://a.example.evil.example/",
            "http://localhost/",
            "http://127.0.0.2/",
            "ftp://a.example/",
            "file:///etc/hosts",
        ] {
            assert!(!may(site, url), "{url}");
            assert!(!may(here, url), "{url}");
        }
        assert!(may(here, "http://127.0.0.1:82/"));
        assert!(!may(site, "http://127.0.0.1:82/"));
        assert!(!may(site, "https://127.0.0.1/"));
        assert!(!may_ask(
            &[],
            &Url::parse(here).unwrap(),
            &Url::parse(here).unwrap()
        ));
    }
}
