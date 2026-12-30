//! Which category a download is in, and which folder that has.

use std::path::{Path, PathBuf};

use allmedia_net::Url;
use allmedia_settings::Category;

use crate::naming::first_good;

/// The category of a file of this name from the site of these links: its own,
/// and that of the page it was found on. `None` is "Other".
///
/// A link has its host in the form that is asked for on the net
/// (`xn--bcher-kva.example`), and a category has its sites as they were typed
/// (`bücher.example`). Both forms count, so it doesn't matter which one was.
pub(crate) fn category<'a>(
    categories: &'a [Category],
    name: &str,
    links: &[&str],
) -> Option<&'a Category> {
    let hosts: Vec<String> = links.iter().flat_map(|link| forms_of_host(link)).collect();
    let is_from = |one: &Category| hosts.iter().any(|host| one.matches(name, Some(host)));
    (categories.iter()).find(|one| one.matches(name, None) || is_from(one))
}

/// Where the downloads of a category go that are sorted in this download
/// folder.
///
/// `given` is the folder that the app was given for this run
/// ([`crate::CoreConfig::save_to`]). It is there to keep a run away from the
/// user's own folders. So a category whose folder is a whole path, which can
/// be anywhere, has one with its name in the given folder meanwhile.
pub fn category_folder(category: &Category, downloads: &Path, given: Option<&Path>) -> PathBuf {
    let is_whole = |folder: &PathBuf| !folder.is_relative();
    match given {
        Some(given) if category.folder.as_ref().is_some_and(is_whole) => {
            given.join(first_good([category.name.clone()]))
        }
        _ => category.folder(downloads),
    }
}

/// The host of a link, in both forms if it has two.
fn forms_of_host(link: &str) -> Vec<String> {
    let link = Url::parse(link).ok();
    let Some(host) = link.as_ref().and_then(Url::host_str) else {
        return Vec::new();
    };
    // A dot at the end is the same host.
    let host = host.trim_end_matches('.');
    let (typed, is_one) = idna::domain_to_unicode(host);
    let typed = is_one.ok().map(|()| typed).filter(|typed| typed != host);
    [host.to_owned()].into_iter().chain(typed).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_settings::{read_sites, read_types};

    use super::*;

    #[test]
    fn a_whole_path_is_left_for_the_given_folder() {
        let whole = std::env::temp_dir().join("books");
        let of = |name: &str, folder: Option<&Path>, given: Option<&str>| {
            let category = Category {
                name: name.into(),
                folder: folder.map(Path::to_owned),
                ..Category::default()
            };
            category_folder(&category, Path::new("downloads"), given.map(Path::new))
        };
        let inside = Path::new("My books");
        for (name, folder, given, expected) in [
            ("Books", None, None, PathBuf::from("downloads")),
            ("Books", None, Some("given"), "downloads".into()),
            ("Books", Some(inside), None, "downloads/My books".into()),
            (
                "Books",
                Some(inside),
                Some("given"),
                "downloads/My books".into(),
            ),
            ("Books", Some(&*whole), None, whole.clone()),
            ("Books", Some(&*whole), Some("given"), "given/Books".into()),
            // The name of a category is no path.
            ("../up", Some(&*whole), Some("given"), "given/_up".into()),
            ("..", Some(&*whole), Some("given"), "given/download".into()),
        ] {
            assert_eq!(
                of(name, folder, given),
                expected,
                "{name} {folder:?} {given:?}"
            );
        }
    }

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
            let is = category(&list, name, &[link]).map(|c| c.name.as_str());
            assert_eq!(is, found, "{name} from {link}");
        }

        // The first one in the user's order that has either of the hosts.
        let is = |links: &[&str]| category(&list, "a", links).map(|c| c.name.as_str());
        let [films, cdn] = ["https://films.example/a", "https://cdn.example/a"];
        assert_eq!(is(&[films, cdn]), Some("Films"));
        assert_eq!(is(&[cdn, films]), Some("Films"));
        assert_eq!(is(&[films, "https://bücher.example/"]), Some("Typed"));
        assert_eq!(is(&[cdn, cdn]), None);
        assert_eq!(is(&[]), None);
    }
}
