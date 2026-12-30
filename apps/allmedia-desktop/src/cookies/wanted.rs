//! Whose cookies a download wants, and which downloads have some that they
//! were not tried with yet.

use std::collections::{HashMap, HashSet};

use allmedia_core::{CookieSite, JobId};

/// The site that a download needs a login for, by all that is known of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Wanted {
    /// The server of its link, then that of the page the link was on.
    hosts: Vec<String>,
    /// What the core calls the site, such as `x`. The link may have been one
    /// to another name of it: `twitter.com`, and the cookies are for `x.com`.
    called: Option<String>,
}

impl Wanted {
    pub(crate) fn new(
        hosts: impl IntoIterator<Item = String>,
        called: Option<impl Into<String>>,
    ) -> Self {
        // This one is what reads all the sites that have no other.
        const ANY_SITE: &str = "generic";
        let called = called.map(Into::into).filter(|name| name != ANY_SITE);
        Self {
            hosts: hosts.into_iter().collect(),
            called,
        }
    }

    /// What to call it as long as no site is found for it.
    pub(crate) fn name(&self) -> Option<&str> {
        self.hosts.first().map(String::as_str)
    }

    /// Which of these sites it is, if one of them is: the server of the link
    /// says it best.
    pub(crate) fn find<'a>(&self, sites: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
        let of_host = |host: &String| sites.clone().find(|site| is_part_of(host, site));
        self.hosts.iter().find_map(of_host).or_else(|| {
            let called = self.called.as_deref()?;
            let mut sites = sites.clone();
            sites.find(|site| {
                site.split('.')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(called))
            })
        })
    }
}

/// Whether the cookies of `site` go to `host`: it is that one, or under it.
fn is_part_of(host: &str, site: &str) -> bool {
    let (host, site) = (host.as_bytes(), site.as_bytes());
    let Some(start) = host.len().checked_sub(site.len()) else {
        return false;
    };
    host[start..].eq_ignore_ascii_case(site) && (start == 0 || host[start - 1] == b'.')
}

/// What has been imported, seen from the downloads that failed for want of a
/// login. For one that has cookies now, there is nothing left to do but to
/// try it again, and the user does that.
#[derive(Debug, Default)]
pub(crate) struct SignIns {
    /// The sites there are cookies of that have not all expired.
    saved: HashSet<String>,
    /// How many times something was imported since the app started, and which
    /// of those was the last for a site.
    imports: usize,
    last: HashMap<String, usize>,
    /// How many times it had been when a download failed. One that failed
    /// before the app started is not here.
    failed: HashMap<JobId, usize>,
}

impl SignIns {
    /// These are saved now.
    pub(crate) fn follow(&mut self, sites: &[CookieSite]) {
        let live = sites.iter().filter(|site| !site.all_expired);
        self.saved = live.map(|site| site.site.clone()).collect();
    }

    pub(crate) fn imported(&mut self, site: &str) {
        self.imports += 1;
        self.last.insert(site.to_owned(), self.imports);
    }

    pub(crate) fn has_failed(&mut self, id: JobId) {
        self.failed.insert(id, self.imports);
    }

    pub(crate) fn forget(&mut self, id: JobId) {
        self.failed.remove(&id);
    }

    /// Whether there are cookies for this failed download that it was not
    /// tried with. `got_some` says that it was tried with those of that time.
    pub(crate) fn has_new(&self, id: JobId, wanted: &Wanted, got_some: bool) -> bool {
        let Some(site) = wanted.find(self.saved.iter().map(String::as_str)) else {
            return false;
        };
        match (self.last.get(site), self.failed.get(&id)) {
            (Some(import), Some(failure)) => import > failure,
            (Some(_), None) => true,
            // It has failed with them there, whether it got them or not.
            (None, Some(_)) => false,
            // Nobody knows which was first. Without cookies it was sent none.
            (None, None) => !got_some,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(hosts: &[&str], called: Option<&str>) -> Wanted {
        Wanted::new(hosts.iter().map(|&host| host.to_owned()), called)
    }

    #[test]
    fn a_host_belongs_to_its_site_and_to_no_other() {
        for (host, site, is_it) in [
            ("instagram.com", "instagram.com", true),
            ("cdn.Instagram.com", "instagram.com", true),
            ("notinstagram.com", "instagram.com", false),
            ("instagram.com.example.org", "instagram.com", false),
            ("com", "instagram.com", false),
            ("127.0.0.1", "127.0.0.1", true),
            ("müller.example", "ller.example", false),
        ] {
            assert_eq!(is_part_of(host, site), is_it, "{host} of {site}");
        }
    }

    #[test]
    fn the_server_of_the_link_says_best_which_site_it_is() {
        let sites = ["example.org", "files.example", "x.com"];
        let find = |wanted: Wanted| wanted.find(sites.into_iter());
        let both = wanted(&["cdn.files.example", "example.org"], None);
        assert_eq!(find(both), Some("files.example"));
        // Its file is on a server that nobody signs in to.
        let page = wanted(&["cdn.example.net", "example.org"], Some("generic"));
        assert_eq!(find(page), Some("example.org"));
        // The link is one to an old name of the site.
        assert_eq!(find(wanted(&["twitter.example"], Some("x"))), Some("x.com"));
        assert_eq!(find(wanted(&["nowhere.example"], Some("vimeo"))), None);
        assert_eq!(find(Wanted::default()), None);
        let generic = wanted(&["a.example"], Some("generic"));
        assert_eq!(generic.find(["generic.example"].into_iter()), None);
    }

    fn save(sign_ins: &mut SignIns, site: &str) {
        sign_ins.saved.insert(site.to_owned());
        sign_ins.imported(site);
    }

    #[test]
    fn only_what_came_after_the_failure_is_new() {
        let (id, other) = (JobId::new(), JobId::new());
        let site = wanted(&["one.example"], None);
        let mut sign_ins = SignIns::default();
        sign_ins.has_failed(id);
        assert!(!sign_ins.has_new(id, &site, false));
        save(&mut sign_ins, "two.example");
        assert!(!sign_ins.has_new(id, &site, false), "of another site");
        save(&mut sign_ins, "one.example");
        assert!(sign_ins.has_new(id, &site, false) && sign_ins.has_new(id, &site, true));
        // It was tried with them.
        sign_ins.has_failed(id);
        assert!(!sign_ins.has_new(id, &site, true));
        assert!(!sign_ins.has_new(id, &site, false), "they don’t go there");
        // Once more, and another download that has failed long ago.
        save(&mut sign_ins, "one.example");
        assert!(sign_ins.has_new(id, &site, true) && sign_ins.has_new(other, &site, true));
        // They were removed, or have expired.
        sign_ins.follow(&[]);
        assert!(!sign_ins.has_new(id, &site, true));
    }

    #[test]
    fn those_of_an_earlier_start_are_new_to_a_download_that_got_none() {
        let id = JobId::new();
        let site = wanted(&["one.example"], None);
        let mut sign_ins = SignIns::default();
        sign_ins.saved.insert("one.example".to_owned());
        assert!(sign_ins.has_new(id, &site, false));
        assert!(!sign_ins.has_new(id, &site, true));
        sign_ins.has_failed(id);
        assert!(!sign_ins.has_new(id, &site, false));
        sign_ins.forget(id);
        assert!(sign_ins.has_new(id, &site, false));
    }
}
