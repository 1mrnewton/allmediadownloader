//! Tracker links: taking them apart, and naming a tracker without the parts
//! of its link that can hold a passkey.

use std::fmt;

/// A tracker link in its parts, borrowed from the link.
///
/// Only as much is parsed as this module needs. HTTP links are read once
/// more, by the full rules, when a request is sent.
#[derive(Clone, Copy)]
pub(super) struct Link<'a> {
    /// `http`, `udp` ... as written, so in any case.
    scheme: &'a str,
    /// Host and port, without a user name and password.
    authority: &'a str,
    /// Everything up to the path: scheme, login, host and port.
    base: &'a str,
    /// From the slash on; can be empty.
    pub(super) path: &'a str,
    /// Without its question mark.
    pub(super) query: Option<&'a str>,
}

impl<'a> Link<'a> {
    /// `None` if this is not `scheme://host` with whatever may follow.
    pub(super) fn parse(link: &'a str) -> Option<Self> {
        let link = link.trim();
        let link = link.split_once('#').map_or(link, |(link, _)| link);
        let (scheme, rest) = link.split_once("://")?;
        let named = |byte: u8| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte);
        if scheme.is_empty() || !scheme.bytes().all(named) {
            return None;
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (host, tail) = rest.split_at(end);
        let base = &link[..link.len() - tail.len()];
        let authority = host.rsplit_once('@').map_or(host, |(_, host)| host);
        // Anything else is not a host, and could be a part of the link that
        // must not be shown.
        let host_byte = |byte: u8| {
            byte.is_ascii_alphanumeric() || !byte.is_ascii() || b"-._:[]".contains(&byte)
        };
        if authority.is_empty() || !authority.bytes().all(host_byte) {
            return None;
        }
        // What stands after the last colon is a port or the end of an IPv6
        // address, unless the link is broken.
        if let Some((_, port)) = authority.rsplit_once(':')
            && !authority.ends_with(']')
            && !port.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let (path, query) = match tail.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (tail, None),
        };
        Some(Self {
            scheme,
            authority,
            base,
            path,
            query,
        })
    }

    pub(super) fn is_http(&self) -> bool {
        self.scheme.eq_ignore_ascii_case("http") || self.scheme.eq_ignore_ascii_case("https")
    }

    #[cfg(feature = "net")]
    pub(super) fn is_udp(&self) -> bool {
        self.scheme.eq_ignore_ascii_case("udp")
    }

    /// The user name and password before the host; empty if there are none.
    #[cfg(feature = "net")]
    pub(super) fn login(&self) -> &'a str {
        let base = &self.base[..self.base.len() - self.authority.len()];
        base.split_once("://")
            .map_or("", |(_, login)| login.trim_end_matches('@'))
    }

    /// The host without the brackets of an IPv6 address, and the port.
    /// `None` if there is no port, which a UDP link must have, or if it is 0.
    #[cfg(feature = "net")]
    pub(super) fn host_and_port(&self) -> Option<(&'a str, u16)> {
        let (host, port) = self.authority.rsplit_once(':')?;
        let port = port.parse().ok().filter(|port| *port != 0)?;
        let host = match host.strip_prefix('[') {
            Some(inner) => inner.strip_suffix(']')?,
            None if host.contains([':', '[', ']']) => return None,
            None => host,
        };
        (!host.is_empty()).then_some((host, port))
    }

    /// The link again, up to the `?` or `&` after which more of the query
    /// goes, with `path` in place of its own.
    pub(super) fn open_query(&self, path: &str) -> String {
        let path = if path.is_empty() { "/" } else { path };
        let mut link = format!("{}{path}?", self.base);
        if let Some(query) = self.query.map(|query| query.trim_end_matches('&'))
            && !query.is_empty()
        {
            link.push_str(query);
            link.push('&');
        }
        link
    }
}

/// A tracker named by the scheme and host of its link, such as
/// `https://tracker.example:8443`.
///
/// This is what errors and logs show. The rest of a link (login, path,
/// query) can hold the key that identifies a member of a private tracker, so
/// it is not kept here.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TrackerName(String);

impl TrackerName {
    /// The name of the tracker behind `link`. For text that is not a link
    /// the name says just that, without the text.
    pub fn of(link: &str) -> Self {
        Self(match Link::parse(link) {
            Some(link) => format!("{}://{}", link.scheme, link.authority).to_lowercase(),
            None => "(not a link)".to_owned(),
        })
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TrackerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for TrackerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TrackerName({})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_scheme_and_host_and_nothing_else() {
        for (link, name) in [
            (
                "http://t.example/s3cret/announce?key=s3cret",
                "http://t.example",
            ),
            (
                "HTTPS://me:s3cret@T.example:8443?s3cret",
                "https://t.example:8443",
            ),
            (
                "udp://[2001:db8::1]:6969/s3cret",
                "udp://[2001:db8::1]:6969",
            ),
            (" udp://t.example:6969#s3cret ", "udp://t.example:6969"),
            ("wss://t.example/s3cret", "wss://t.example"),
            // Not links as this crate reads them, so nothing is shown.
            ("http:///s3cret/announce", "(not a link)"),
            ("http:\\\\t.example\\s3cret", "(not a link)"),
            ("http://t.example\\s3cret", "(not a link)"),
            ("s3cret", "(not a link)"),
            ("/s3cret://t.example/", "(not a link)"),
            ("http://a@s3cret%2f/", "(not a link)"),
            ("http://me:s3cret/announce", "(not a link)"),
            ("", "(not a link)"),
        ] {
            let found = TrackerName::of(link);
            assert_eq!(found.as_str(), name, "{link}");
            assert!(!format!("{found} {found:?}").contains("s3cret"));
        }
    }

    #[cfg(feature = "net")]
    #[test]
    fn a_udp_link_needs_a_host_and_a_port() {
        let host_and_port = |link| Link::parse(link).and_then(|link| link.host_and_port());
        assert_eq!(
            host_and_port("udp://t.example:6969/announce"),
            Some(("t.example", 6969))
        );
        assert_eq!(host_and_port("udp://[::1]:80"), Some(("::1", 80)));
        for link in [
            "udp://t.example/announce",
            "udp://t.example:0",
            "udp://t.example:65536",
            "udp://:80",
            "udp://::1:80",
            "udp://[::1]",
            "udp://[::1:80",
            "udp://[]:80",
        ] {
            assert_eq!(host_and_port(link), None, "{link}");
        }
    }
}
