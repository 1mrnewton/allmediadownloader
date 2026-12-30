//! What a file, or the browser extension, has to offer: the sites the user
//! is asked about, or why there is none.

use allmedia_core::{CookiesFile, CookiesFrom};
use gpui::SharedString;

use super::{wanted::Wanted, words};

/// What the dialog asks about. Of what was read there are only the names of
/// sites here, and numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Offer {
    /// The core reads it once more for the site that is chosen.
    pub(super) from: CookiesFrom,
    /// By name, and at least one. Those that have expired are left out.
    pub(super) sites: Vec<String>,
    pub(super) chosen: usize,
    /// Why the site it was opened for is not among them.
    pub(super) missing: Option<SharedString>,
    /// How much of the file is of no use.
    pub(super) left_out: Option<SharedString>,
}

/// What was read, without the numbers nobody asks for.
struct Found {
    live: Vec<String>,
    expired: Vec<String>,
    refused: usize,
}

impl From<CookiesFile> for Found {
    fn from(read: CookiesFile) -> Self {
        let (expired, live) = (read.sites.into_iter()).partition::<Vec<_>, _>(|it| it.all_expired);
        let names = |sites: Vec<_>| {
            let names = sites
                .into_iter()
                .map(|it: allmedia_core::SiteInFile| it.site);
            names.collect()
        };
        Self {
            live: names(live),
            expired: names(expired),
            refused: read.refused,
        }
    }
}

impl Offer {
    /// Of a file the user picked. `wanted` is the site it is for, when it was
    /// picked for one.
    pub(super) fn of_file(
        from: CookiesFrom,
        read: CookiesFile,
        wanted: Option<&Wanted>,
    ) -> Result<Self, SharedString> {
        Self::of_found(from, read.into(), wanted)
    }

    fn of_found(
        from: CookiesFrom,
        found: Found,
        wanted: Option<&Wanted>,
    ) -> Result<Self, SharedString> {
        let (expired, refused) = (found.expired.len(), found.refused);
        if found.live.is_empty() {
            return Err(words::nothing_in_file(expired, refused).into());
        }
        let find = |sites: &[String]| {
            let site = wanted?.find(sites.iter().map(String::as_str))?;
            sites.iter().position(|one| one == site)
        };
        let chosen = find(&found.live);
        let missing = match (chosen, find(&found.expired)) {
            (Some(_), _) => None,
            (None, Some(at)) => Some(words::expired_in_file(&found.expired[at])),
            (None, None) => wanted.and_then(Wanted::name).map(words::not_in_file),
        };
        Ok(Self {
            from,
            sites: found.live,
            chosen: chosen.unwrap_or(0),
            missing: missing.map(Into::into),
            left_out: words::left_out(expired, refused).map(Into::into),
        })
    }

    /// Of what the extension sent for the site of `host`. Nothing else that
    /// may be in it is offered: the user was on a page of that one.
    pub(super) fn handed_over(
        from: CookiesFrom,
        read: CookiesFile,
        host: &str,
    ) -> Result<Self, SharedString> {
        let found = Found::from(read);
        let wanted = Wanted::new([host.to_owned()], None::<String>);
        let Some(site) = wanted.find(found.live.iter().map(String::as_str)) else {
            return Err(words::nothing_handed_over(host).into());
        };
        Ok(Self {
            from,
            sites: vec![site.to_owned()],
            chosen: 0,
            missing: None,
            left_out: None,
        })
    }

    pub(super) fn has_choice(&self) -> bool {
        self.sites.len() > 1
    }

    /// The site that is chosen.
    pub(super) fn site(&self) -> &str {
        self.sites.get(self.chosen).map_or("", String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(live: &[&str], expired: &[&str], refused: usize) -> Found {
        let names = |sites: &[&str]| sites.iter().map(|&site| site.to_owned()).collect();
        Found {
            live: names(live),
            expired: names(expired),
            refused,
        }
    }

    fn offer(found: Found, wanted: Option<&str>) -> Result<Offer, SharedString> {
        let wanted = wanted.map(|host| Wanted::new([host.to_owned()], None::<String>));
        Offer::of_found(
            CookiesFrom::File("cookies.txt".into()),
            found,
            wanted.as_ref(),
        )
    }

    #[test]
    fn the_site_it_was_picked_for_is_chosen() {
        let sites = ["a.example", "b.example", "c.example"];
        let picked = offer(found(&sites, &[], 0), Some("cdn.b.example")).unwrap();
        assert_eq!(picked.site(), "b.example");
        assert!(picked.has_choice() && picked.missing.is_none() && picked.left_out.is_none());
        // For no site in particular.
        let any = offer(found(&sites, &[], 0), None).unwrap();
        assert_eq!((any.site(), any.missing.is_none()), ("a.example", true));
        let one = offer(found(&["b.example"], &[], 0), Some("b.example")).unwrap();
        assert!(!one.has_choice());
    }

    #[test]
    fn it_says_when_that_site_is_not_to_be_had() {
        let missing = |found| {
            let offer = offer(found, Some("b.example")).unwrap();
            assert_eq!(offer.site(), "a.example");
            offer.missing.unwrap()
        };
        assert_eq!(
            missing(found(&["a.example"], &[], 0)),
            "There are no cookies for b.example in this file."
        );
        assert_eq!(
            missing(found(&["a.example"], &["b.example"], 0)),
            "The cookies for b.example in this file have expired."
        );
    }

    #[test]
    fn what_has_expired_is_not_offered() {
        let some = offer(found(&["a.example"], &["b.example", "c.example"], 1), None).unwrap();
        assert_eq!(some.sites, ["a.example"]);
        assert_eq!(
            some.left_out.unwrap(),
            "Left out: 2 expired sites and 1 unreadable line."
        );
        let none = offer(found(&[], &["b.example"], 0), None).unwrap_err();
        assert_eq!(none, words::ALL_EXPIRED);
    }
}
