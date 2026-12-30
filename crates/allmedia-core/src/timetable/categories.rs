//! Which category a download is in.

use allmedia_net::Url;
use allmedia_settings::Category;

/// The category of a file of this name from the site of this link. `None` is
/// "Other".
///
/// A link has its host in the form that is asked for on the net
/// (`xn--bcher-kva.example`), and a category has its sites as they were typed
/// (`bücher.example`). Both forms count, so it doesn't matter which one was.
pub(crate) fn category<'a>(
    categories: &'a [Category],
    name: &str,
    link: &str,
) -> Option<&'a Category> {
    let link = Url::parse(link).ok();
    // A dot at the end is the same host.
    let host = link.as_ref().and_then(Url::host_str);
    let host = host.map(|host| host.trim_end_matches('.'));
    let typed = host.and_then(|host| {
        let (typed, is_one) = idna::domain_to_unicode(host);
        is_one.ok().map(|()| typed)
    });
    (categories.iter()).find(|one| one.matches(name, host) || one.matches(name, typed.as_deref()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_settings::{read_sites, read_types};

    use super::*;

    #[test]
    fn a_site_matches_however_it_was_typed() {
        let of = |name: &str, types, sites| Category {
            name: name.into(),
            types: read_types(types).unwrap(),
            sites: read_sites(sites).unwrap(),
            ..Category::default()
        };
        let list = [
            of("Typed", "", "bücher.example Straße.example"),
            of("Coded", "", "xn--mnchen-3ya.example"),
            of("Films", "mp4", "films.example"),
        ];
        for (name, link, found) in [
            ("a", "https://bücher.example/a", Some("Typed")),
            ("a.mp4", "https://xn--bcher-kva.example/a", Some("Typed")),
            ("a", "https://neu.BÜCHER.example./a", Some("Typed")),
            ("a", "https://straße.example/a", Some("Typed")),
            ("a", "https://münchen.example/a", Some("Coded")),
            ("a", "https://films.example:8080/a", Some("Films")),
            ("a.mp4", "https://bucher.example/a", Some("Films")),
            ("a.mp4", "http://127.0.0.1/a", Some("Films")),
            ("a.mp4", "no link", Some("Films")),
            ("a", "https://bucher.example/a", None),
        ] {
            let is = category(&list, name, link).map(|c| c.name.as_str());
            assert_eq!(is, found, "{name} from {link}");
        }
    }
}
