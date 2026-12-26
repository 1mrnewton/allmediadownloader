//! Host names: one way to write them, and which of them a cookie reaches.

use std::net::{Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

use crate::Reason;

/// The longest name the DNS can hold.
const MAX_DOMAIN: usize = 253;

/// The domain of a cookie the way [`Url::host_str`] writes a host, without
/// the dot in front that marks cookies for a whole domain.
///
/// Refused are names nobody owns alone: see [`is_public_suffix`].
pub(crate) fn canonical(domain: &str) -> Result<String, Reason> {
    let domain = domain.strip_prefix('.').unwrap_or(domain);
    // Looked at before the conversion to ASCII, whose cost grows with the
    // name.
    if domain.len() > MAX_DOMAIN {
        return Err(Reason::Domain);
    }
    // A link writes an IPv6 address in brackets, a file may not.
    let host = match domain.parse::<Ipv6Addr>() {
        Ok(address) => Host::Ipv6(address),
        Err(_) => Host::parse(domain).map_err(|_| Reason::Domain)?,
    };
    let is_name = matches!(host, Host::Domain(_));
    let host = host.to_string();
    if is_name {
        // Also true of a name with a dot at the end.
        if host.len() > MAX_DOMAIN || host.split('.').any(str::is_empty) {
            return Err(Reason::Domain);
        }
        if is_public_suffix(&host) {
            return Err(Reason::PublicSuffix);
        }
    }
    Ok(host)
}

/// Whether the host is an IP address. `host` is in canonical form.
pub(crate) fn is_ip(host: &str) -> bool {
    host.starts_with('[') || host.parse::<Ipv4Addr>().is_ok()
}

/// Whether the host is this computer, so that nobody on the way can read
/// what is sent to it: `localhost`, names under it, loopback addresses.
pub(crate) fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
        || host == "[::1]"
}

/// RFC 6265 5.1.3: whether `host` is `domain` or a name under it. Both are in
/// canonical form.
pub(crate) fn matches(host: &str, domain: &str) -> bool {
    match host.strip_suffix(domain) {
        Some("") => true,
        Some(rest) => rest.ends_with('.') && !is_ip(host),
        None => false,
    }
}

/// Whether strangers have names under this one: a top-level domain (any
/// single label but `localhost`), or a general second-level domain of a
/// country, such as `co.uk` and `com.gh`.
///
/// This is a rule of thumb, not the Public Suffix List; the README says what
/// it misses.
fn is_public_suffix(host: &str) -> bool {
    let Some((label, rest)) = host.split_once('.') else {
        return host != "localhost";
    };
    if rest.len() != 2 || !rest.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return false;
    }
    match label {
        "ac" | "co" | "com" | "edu" | "gob" | "gouv" | "gov" | "mil" | "net" | "nom" | "org"
        | "sch" => true,
        // Short enough to be somebody's own name elsewhere.
        "go" => matches!(
            rest,
            "ci" | "cr" | "id" | "jp" | "ke" | "kr" | "th" | "tj" | "tz" | "ug"
        ),
        "ne" => matches!(rest, "jp" | "ke" | "kr" | "tz" | "ug"),
        "or" => matches!(
            rest,
            "at" | "bi" | "ci" | "cr" | "id" | "jp" | "ke" | "kr" | "mu" | "th" | "tz" | "ug"
        ),
        _ => false,
    }
}

/// The site a cookie's domain is part of: the name under the public suffix.
/// `www.example.co.uk` is part of `example.co.uk`.
pub(crate) fn site_of(domain: &str) -> &str {
    if is_ip(domain) {
        return domain;
    }
    // Where the last, the last two and the last three labels start.
    let mut starts = domain
        .rmatch_indices('.')
        .map(|(dot, _)| dot + 1)
        .chain([0]);
    let (_, two, three) = (starts.next(), starts.next(), starts.next());
    let two = &domain[two.unwrap_or(0)..];
    if is_public_suffix(two) {
        &domain[three.unwrap_or(0)..]
    } else {
        two
    }
}

/// The host in what a user types for a site: `example.com`, or a link to one
/// of its pages. `www.` is left out, because nobody means it, but not where
/// what is left would be another site: `www.localhost` is one of its own.
pub(crate) fn named(site: &str) -> Option<String> {
    let site = site.trim();
    // Further back, `://` is part of the page's address: a link in its query.
    let (start, rest) = site.split_at(site.find(['/', '?', '#']).unwrap_or(site.len()));
    let url = if start.ends_with(':') && rest.starts_with("//") {
        Url::parse(site)
    } else {
        Url::parse(&format!("http://{}", site.trim_start_matches('.')))
    };
    let host = canonical(url.ok()?.host_str()?).ok()?;
    Some(match host.strip_prefix("www.") {
        Some(rest) if rest != "localhost" && !is_public_suffix(rest) => rest.to_owned(),
        _ => host,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_have_one_form() {
        for (written, canonical_form) in [
            ("example.com", "example.com"),
            (".example.com", "example.com"),
            ("WWW.Example.COM", "www.example.com"),
            ("bücher.example", "xn--bcher-kva.example"),
            ("192.0.2.7", "192.0.2.7"),
            ("::1", "[::1]"),
            ("[2001:DB8::7]", "[2001:db8::7]"),
            ("localhost", "localhost"),
        ] {
            assert_eq!(canonical(written).as_deref(), Ok(canonical_form));
        }
    }

    #[test]
    fn what_is_no_domain_is_refused() {
        let long = format!("{}.example.com", "a".repeat(MAX_DOMAIN));
        for written in [
            "",
            ".",
            "..example.com",
            "example..com",
            "example.com.",
            "example.com:80",
            "example.com/a",
            "exam ple.com",
            "1.2.3.4.5",
            &long,
        ] {
            assert_eq!(canonical(written), Err(Reason::Domain), "{written}");
        }
    }

    #[test]
    fn names_shared_by_strangers_are_refused() {
        for written in [
            "com", ".com", "uk", "nas", "co.uk", ".co.uk", "com.gh", "Edu.GH", "com.au", "or.jp",
            "go.ke", "ne.jp", ".or.at", "or.bi", "or.mu", "go.tj",
        ] {
            assert_eq!(canonical(written), Err(Reason::PublicSuffix), "{written}");
        }
        // Names that look a little like it and belong to somebody.
        for written in [
            "co.com",
            "com.example",
            "example.uk",
            "go.com",
            "a.co.uk",
            "or.example",
            "a.or.at",
            "go.at",
            "ne.id",
            "or.tj",
        ] {
            assert!(canonical(written).is_ok(), "{written}");
        }
    }

    /// RFC 6265 5.1.3, condition by condition.
    #[test]
    fn domain_match() {
        // Identical.
        assert!(matches("example.com", "example.com"));
        assert!(matches("192.0.2.7", "192.0.2.7"));
        assert!(matches("[::1]", "[::1]"));
        // A suffix, with a dot before it.
        assert!(matches("www.example.com", "example.com"));
        assert!(matches("a.b.example.com", "example.com"));
        // A suffix, with something else before it.
        assert!(!matches("notexample.com", "example.com"));
        assert!(!matches("not-example.com", "example.com"));
        // No suffix.
        assert!(!matches("example.com", "www.example.com"));
        assert!(!matches("example.com.evil.test", "example.com"));
        assert!(!matches("example.org", "example.com"));
        // A suffix with a dot before it, but of an address.
        assert!(!matches("192.0.2.7", "0.2.7"));
        assert!(!matches("192.0.2.7", "2.7"));
    }

    #[test]
    fn this_computer() {
        for host in [
            "localhost",
            "app.localhost",
            "127.0.0.1",
            "127.8.9.1",
            "[::1]",
        ] {
            assert!(is_loopback(host), "{host}");
        }
        for host in [
            "notlocalhost",
            "localhost.example.com",
            "128.0.0.1",
            "[::2]",
            "0.0.0.0",
        ] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    #[test]
    fn the_site_of_a_domain() {
        for (domain, site) in [
            ("example.com", "example.com"),
            ("www.example.com", "example.com"),
            ("a.b.c.example.com", "example.com"),
            ("example.co.uk", "example.co.uk"),
            ("www.example.co.uk", "example.co.uk"),
            ("www.example.or.at", "example.or.at"),
            ("www.go.at", "go.at"),
            ("127.0.0.1", "127.0.0.1"),
            ("[::1]", "[::1]"),
            ("localhost", "localhost"),
            ("app.localhost", "app.localhost"),
        ] {
            assert_eq!(site_of(domain), site);
        }
    }

    #[test]
    fn what_a_user_types_for_a_site() {
        for (typed, host) in [
            ("example.com", "example.com"),
            ("  Example.com ", "example.com"),
            (".example.com", "example.com"),
            ("www.example.com", "example.com"),
            ("example.com/", "example.com"),
            ("example.com:8443/a?b#c", "example.com"),
            ("https://www.example.com/watch?v=1", "example.com"),
            ("https://photos.example.com/", "photos.example.com"),
            ("http://127.0.0.1:8080/", "127.0.0.1"),
            ("http://[::1]:8080/", "[::1]"),
            ("localhost:8080", "localhost"),
            ("www.localhost:8080", "www.localhost"),
            ("http://a.www.localhost/", "a.www.localhost"),
            ("www.www.localhost", "www.localhost"),
            // The one it leads to is not meant.
            ("example.com/?next=https://evil.test/", "example.com"),
            ("example.com?next=https://evil.test/", "example.com"),
            ("example.com#https://evil.test/", "example.com"),
            ("localhost:8080//a://b", "localhost"),
            ("https://example.com/?next=http://evil.test/", "example.com"),
            // A site that is called that.
            ("www.com", "www.com"),
        ] {
            assert_eq!(named(typed).as_deref(), Some(host), "{typed}");
        }
        for typed in [
            "",
            " ",
            "example",
            "com",
            "co.uk",
            "https://",
            "two words",
            "data:,a",
            "://example.com",
        ] {
            assert_eq!(named(typed), None, "{typed}");
        }
    }
}
