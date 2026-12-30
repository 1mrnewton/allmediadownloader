//! Which category a download is in, and which folder that has.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_net::Url;
use allmedia_settings::{Category, Settings};

use crate::naming::first_good;

/// What says which folder a download goes to: the categories as they are now,
/// and the folder that the app was given for this run. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct Sorting {
    /// `None`: no download has a category.
    settings: Option<Arc<Settings>>,
    given: Option<PathBuf>,
}

impl Sorting {
    pub(super) fn new(settings: Option<Arc<Settings>>, given: Option<PathBuf>) -> Self {
        Self { settings, given }
    }

    /// After a change. Where no category counts, that stays so.
    pub(super) fn set_settings(&mut self, settings: &Arc<Settings>) {
        if let Some(before) = &mut self.settings {
            before.clone_from(settings);
        }
    }

    /// The category of a file of this name from these links. `None` is
    /// "Other".
    pub(crate) fn category(&self, name: &str, links: &[&str]) -> Option<&Category> {
        category(self.categories(), name, links)
    }

    /// The download folder that counts for a job that was added to be sorted
    /// in `saved`. A folder that was given for this run counts for the jobs of
    /// earlier runs too: it is there to keep the run away from the others.
    pub(crate) fn downloads<'a>(&'a self, saved: &'a Path) -> &'a Path {
        self.given.as_deref().unwrap_or(saved)
    }

    /// Whether this place is from an earlier run, and outside of the folder
    /// that was given for this one.
    pub(crate) fn is_outside(&self, place: &Path) -> bool {
        let given = self.given.as_deref();
        given.is_some_and(|given| !place.starts_with(given))
    }

    /// The folder for a file of this name from these links that is sorted in
    /// this download folder.
    pub(crate) fn folder(&self, name: &str, links: &[&str], downloads: &Path) -> PathBuf {
        self.folder_of(self.category(name, links), downloads)
    }

    /// The folders that a file from these links can go to, whatever it is.
    /// Without any link, that can be from anywhere.
    pub(crate) fn folders(&self, links: &[&str], downloads: &Path) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        for one in self.categories() {
            // No file from there gets past the category of its site.
            let is_last = category(std::slice::from_ref(one), "", links).is_some();
            if is_last || links.is_empty() || !one.types.is_empty() {
                folders.push(self.folder_of(Some(one), downloads));
            }
            if is_last {
                return folders;
            }
        }
        folders.push(self.folder_of(None, downloads));
        folders
    }

    fn categories(&self) -> &[Category] {
        let settings = self.settings.as_deref();
        settings.map_or(&[], |settings| &settings.categories)
    }

    fn folder_of(&self, category: Option<&Category>, downloads: &Path) -> PathBuf {
        match category {
            Some(category) => category_folder(category, downloads, self.given.as_deref()),
            None => self.downloads(downloads).to_owned(),
        }
    }
}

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
/// user's own folders, so it counts instead of `downloads`. A category whose
/// folder is a whole path, which can be anywhere, has one with its name in the
/// given folder meanwhile.
pub fn category_folder(category: &Category, downloads: &Path, given: Option<&Path>) -> PathBuf {
    let is_whole = |folder: &PathBuf| !folder.is_relative();
    match given {
        Some(given) if category.folder.as_ref().is_some_and(is_whole) => {
            given.join(first_good([category.name.clone()]))
        }
        _ => category.folder(given.unwrap_or(downloads)),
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

    use allmedia_settings::{Change, read_sites, read_types};

    use super::*;

    #[test]
    fn every_category_is_in_the_given_folder() {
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
            ("Books", None, Some("given"), "given".into()),
            ("Books", Some(inside), None, "downloads/My books".into()),
            (
                "Books",
                Some(inside),
                Some("given"),
                "given/My books".into(),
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
    fn a_file_of_an_unknown_kind_can_go_to_several_folders() {
        let of = |name: &str, types, sites| Category {
            name: name.into(),
            types: read_types(types).unwrap(),
            sites: read_sites(sites).unwrap(),
            folder: Some(name.into()),
            ..Category::default()
        };
        let folders = |categories: Vec<Category>, links: &[&str]| {
            let mut settings = Settings::default();
            settings.apply(Change::Categories(categories)).unwrap();
            let sorting = Sorting::new(Some(Arc::new(settings)), None);
            let folders = sorting.folders(links, Path::new("all"));
            let folders = folders.iter().map(|folder| folder.to_str().unwrap());
            folders.map(str::to_owned).collect::<Vec<_>>()
        };
        let list = vec![
            of("Films", "mp4", ""),
            of("Books", "", "books.example"),
            of("Music", "mp3", ""),
        ];
        let [book, other] = ["https://books.example/a", "https://a.example/b"];
        // The site decides for all that comes to its category.
        assert_eq!(folders(list.clone(), &[book]), ["all/Films", "all/Books"]);
        // A site that a file is not from is no way into a category.
        let elsewhere = ["all/Films", "all/Music", "all"];
        assert_eq!(folders(list.clone(), &[other]), elsewhere);
        let anywhere = ["all/Films", "all/Books", "all/Music", "all"];
        assert_eq!(folders(list, &[]), anywhere);
        assert_eq!(folders(Vec::new(), &[other]), ["all"]);
        let off = Sorting::new(None, None);
        assert_eq!(off.folders(&[], Path::new("all")), [Path::new("all")]);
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
