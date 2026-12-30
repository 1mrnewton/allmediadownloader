//! What the text of a link tells about it, without asking anybody: for a UI
//! that offers to download a link before the user has asked for it.

use allmedia_torrent::Magnet;

use crate::{actor::parse_link, live::Sites};

/// What a link leads to, as far as its text tells
/// ([`CoreHandle::link_kind`](crate::CoreHandle::link_kind)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKind {
    /// A torrent, which two magnet links with the same `info_hash` share.
    Magnet {
        /// In hexadecimal digits, small letters.
        info_hash: String,
        /// The name that the link gives it, as whoever wrote the link wanted
        /// it: not cleaned.
        name: Option<String>,
    },
    /// Something on a site that has an extractor, which looks for it there.
    OnSite,
    /// A page of such a site from which the app never downloads anything: a
    /// profile, or anything on a service that is protected.
    Refused,
    /// Any other link to a server. Whether it is a file or a page can't be
    /// told from here.
    Other,
}

/// `None`: a text that is no link the core can work with.
pub(crate) fn of(link: &str, sites: &Sites) -> Option<LinkKind> {
    if let Ok(magnet) = Magnet::parse(link) {
        return Some(LinkKind::Magnet {
            info_hash: magnet.info_hash().to_string(),
            name: magnet.name().map(str::to_owned),
        });
    }
    let url = parse_link(link).ok()?;
    Some(match sites.refuses(&url) {
        Some(true) => LinkKind::Refused,
        Some(false) => LinkKind::OnSite,
        None => LinkKind::Other,
    })
}

#[cfg(test)]
mod tests {
    use allmedia_extract::ExtractCx;
    use allmedia_net::{Net, NetConfig};

    use super::*;

    fn kind(link: &str) -> Option<LinkKind> {
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).unwrap());
        of(link, &Sites::fixed(cx, allmedia_extractors::registry()))
    }

    #[test]
    fn the_text_of_a_link_tells_its_kind() {
        for (link, wanted) in [
            ("https://youtu.be/jNQXAC9IVRw", LinkKind::OnSite),
            (" https://vm.tiktok.com/ZMabc123/ ", LinkKind::OnSite),
            ("https://www.netflix.com/title/1", LinkKind::Refused),
            ("https://x.com/sample_user", LinkKind::Refused),
            ("https://example.com/a.zip", LinkKind::Other),
            ("http://example.com", LinkKind::Other),
        ] {
            assert_eq!(kind(link), Some(wanted), "{link}");
        }
        for text in [
            "",
            "word",
            "example.com/a.zip",
            "ftp://example.com/a.zip",
            "file:///etc/hosts",
            "mailto:a@example.com",
            "magnet:?xt=urn:btih:abc",
            "magnet:?dn=Name",
        ] {
            assert_eq!(kind(text), None, "{text}");
        }
    }

    #[test]
    fn a_magnet_link_has_the_same_hash_however_it_is_written() {
        let hash = "c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
        let named = |link: &str| match kind(link) {
            Some(LinkKind::Magnet { info_hash, name }) => {
                assert_eq!(info_hash, hash, "{link}");
                name
            }
            other => panic!("{link}: {other:?}"),
        };
        assert_eq!(named(&format!("magnet:?xt=urn:btih:{hash}")), None);
        let shouted = hash.to_uppercase();
        let link = format!("MAGNET:?dn=A+name&tr=udp%3A%2F%2Ft.test&xt=urn:btih:{shouted}");
        assert_eq!(named(&link).as_deref(), Some("A name"));
        // The same twenty bytes in base 32.
        let link = "magnet:?xt=urn:btih:YEX6DQDLXISUVHOJ6UM3GNNKPQJWPKEK";
        assert_eq!(named(link), None);
    }
}
