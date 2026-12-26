//! The jar: every cookie the user handed over, and which of them go with a
//! request.

use std::{cmp::Reverse, collections::BTreeMap, fmt, path::Path, time::SystemTime};

use url::Url;

use crate::{
    Cookie, Error,
    cookie::path_matches,
    domain, file,
    saved::{self, SavedCookie},
    time,
};

/// The cookies the user handed over, for all sites.
///
/// The jar is plain data: it does nothing on its own, and what changes in it
/// is on the disk only after [`save`](Self::save).
#[derive(Clone, Default)]
pub struct CookieJar {
    cookies: BTreeMap<Key, Kept>,
    /// The `age` of the next cookie.
    next: u64,
}

/// What makes two cookies the same one.
///
/// RFC 6265 has name, domain and path. Browsers, and the draft that is to
/// replace it, also keep a cookie for `example.com` alone apart from one of
/// the same name for all its hosts, and send both. So does the jar, or a site
/// that has both would get one of them, and maybe the wrong one.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    domain: String,
    path: String,
    name: String,
    host_only: bool,
}

#[derive(Clone)]
struct Kept {
    cookie: Cookie,
    /// When it was added last, in milliseconds.
    added: u64,
    /// Counts up. A cookie that replaces another takes over its age, as RFC
    /// 6265 5.3 has it.
    age: u64,
}

/// A site the jar has cookies of.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Site {
    /// The name, such as `example.com`. The cookies of all hosts under it are
    /// counted here.
    pub name: String,
    /// How many cookies there are, the expired ones too: see
    /// [`CookieJar::drop_expired`].
    pub cookies: usize,
    /// When the last of them was added.
    pub added: SystemTime,
}

impl CookieJar {
    /// The most cookies the jar holds, for all sites together.
    pub const MAX_COOKIES: usize = 10_000;

    /// An empty jar.
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts a cookie into the jar. One with the same name, domain and path
    /// is replaced, if both are for one host alone or both for all hosts of
    /// the domain: see [`Cookie::host_only`].
    ///
    /// So an old cookie can stay beside the new one, and both are sent. An
    /// import should call [`remove_site`](Self::remove_site) first: what is
    /// there then is what was imported, and nothing else.
    ///
    /// # Errors
    ///
    /// [`Error::TooManyCookies`] if the jar is full and the cookie would not
    /// replace another. The jar is as before then.
    pub fn add(&mut self, cookie: Cookie, now: SystemTime) -> Result<(), Error> {
        self.put(cookie, time::to_millis(now))
    }

    pub(crate) fn put(&mut self, cookie: Cookie, added: u64) -> Result<(), Error> {
        let key = Key {
            domain: cookie.domain().to_owned(),
            path: cookie.path().to_owned(),
            name: cookie.name().to_owned(),
            host_only: cookie.host_only(),
        };
        if let Some(kept) = self.cookies.get_mut(&key) {
            kept.cookie = cookie;
            kept.added = added;
            return Ok(());
        }
        if self.cookies.len() >= Self::MAX_COOKIES {
            let limit = Self::MAX_COOKIES;
            return Err(Error::TooManyCookies { limit });
        }
        let age = self.next;
        self.next += 1;
        self.cookies.insert(key, Kept { cookie, added, age });
        Ok(())
    }

    /// Removes every cookie of a site, those of all hosts under it too, and
    /// says how many there were.
    ///
    /// `site` is a name from [`sites`](Self::sites), or whatever
    /// [`CookieList::import_for`](crate::CookieList::import_for) takes. With
    /// the name of a host, the site it is part of goes: nothing that is sent
    /// to that host is left behind.
    pub fn remove_site(&mut self, site: &str) -> usize {
        let Some(host) = domain::named(site) else {
            return 0;
        };
        let site = domain::site_of(&host);
        self.keep_if(|cookie| domain::site_of(cookie.domain()) != site)
    }

    /// Removes the cookies that have ended by `now`, and says how many there
    /// were. They are never sent, so this only saves room and keeps
    /// [`sites`](Self::sites) honest.
    pub fn drop_expired(&mut self, now: SystemTime) -> usize {
        self.keep_if(|cookie| !cookie.is_expired(now))
    }

    fn keep_if(&mut self, keep: impl Fn(&Cookie) -> bool) -> usize {
        let before = self.cookies.len();
        self.cookies.retain(|_, kept| keep(&kept.cookie));
        before - self.cookies.len()
    }

    /// The sites the jar has cookies of, by name.
    pub fn sites(&self) -> Vec<Site> {
        let mut sites = BTreeMap::<&str, (usize, u64)>::new();
        for kept in self.cookies.values() {
            let (cookies, added) = sites
                .entry(domain::site_of(kept.cookie.domain()))
                .or_default();
            *cookies += 1;
            *added = kept.added.max(*added);
        }
        sites
            .into_iter()
            .map(|(name, (cookies, added))| Site {
                name: name.to_owned(),
                cookies,
                added: time::from_millis(added),
            })
            .collect()
    }

    /// How many cookies there are, the expired ones too.
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Whether there is no cookie at all.
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// The cookies that go with a request for `url`, in the order they are
    /// sent: by RFC 6265 5.4.
    ///
    /// Secure cookies go over `https`, and over `http` to this computer
    /// only. Other schemes get no cookies.
    pub fn cookies_for(&self, url: &Url, now: SystemTime) -> Vec<&Cookie> {
        let Some(host) = url.host_str() else {
            return Vec::new();
        };
        let private = match url.scheme() {
            "https" => true,
            "http" => domain::is_loopback(host),
            _ => return Vec::new(),
        };
        let mut chosen: Vec<&Kept> = self
            .cookies
            .values()
            .filter(|Kept { cookie, .. }| {
                let host_fits = if cookie.host_only() {
                    host == cookie.domain()
                } else {
                    domain::matches(host, cookie.domain())
                };
                host_fits
                    && path_matches(url.path(), cookie.path())
                    && (private || !cookie.secure())
                    && !cookie.is_expired(now)
            })
            .collect();
        chosen.sort_by_key(|kept| (Reverse(kept.cookie.path().len()), kept.age));
        chosen.into_iter().map(|kept| &kept.cookie).collect()
    }

    /// The value of the `Cookie` header for a request for `url`, or `None` if
    /// no cookie goes with it. See [`cookies_for`](Self::cookies_for).
    ///
    /// The text holds the values, so it is as secret as they are. It never
    /// holds a line break, but it can hold letters that are not ASCII, which
    /// go into the header as UTF-8.
    ///
    /// It is for this one request. A redirect goes somewhere else and needs
    /// a header of its own.
    pub fn header_for(&self, url: &Url, now: SystemTime) -> Option<String> {
        let mut header = String::new();
        for cookie in self.cookies_for(url, now) {
            if !header.is_empty() {
                header.push_str("; ");
            }
            header.push_str(cookie.name());
            header.push('=');
            header.push_str(cookie.value());
        }
        (!header.is_empty()).then_some(header)
    }

    /// The jar in a form of its own, for [`from_bytes`](Self::from_bytes).
    /// The values are in it as they are: nothing is encrypted.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut kept: Vec<&Kept> = self.cookies.values().collect();
        kept.sort_by_key(|kept| kept.age);
        saved::to_bytes(
            kept.iter()
                .map(|kept| SavedCookie::new(&kept.cookie, kept.added))
                .collect(),
        )
    }

    /// Reads what [`to_bytes`](Self::to_bytes) gave.
    ///
    /// Every cookie is checked again. One that would not be let in today is
    /// left out.
    ///
    /// # Errors
    ///
    /// [`Error::Damaged`], [`Error::Newer`], [`Error::TooLarge`] and
    /// [`Error::TooManyCookies`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let mut jar = Self::new();
        for saved in saved::from_bytes(bytes)? {
            if let Ok(cookie) = saved.check() {
                jar.put(cookie, saved.added())?;
            }
        }
        Ok(jar)
    }

    /// Writes the jar to a file only the user can read.
    ///
    /// The file is written beside the old one and then takes its place, so
    /// there is always a whole one, whenever the power fails. What a crash
    /// leaves beside it is removed by the first save after ten minutes. On
    /// Unix it has the mode 0600 from the moment it exists. On Windows it has
    /// the rights of its folder, which has to be one in the user's profile.
    ///
    /// Several threads and programs can save to the same file at once. The
    /// last one wins.
    ///
    /// The folder has to exist.
    ///
    /// # Errors
    ///
    /// [`Error::Io`]. The old file is as it was then.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        Ok(file::write(path, &self.to_bytes())?)
    }

    /// Reads a jar from the file [`save`](Self::save) wrote. If there is no
    /// file, nothing was ever saved, and the jar is empty.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], and those of [`from_bytes`](Self::from_bytes).
    pub fn load(path: &Path) -> Result<Self, Error> {
        match file::read(path, saved::MAX_BYTES) {
            Ok(bytes) => Self::from_bytes(&bytes),
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(Self::new())
            }
            Err(error) => Err(error),
        }
    }
}

impl fmt::Debug for CookieJar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieJar")
            .field("sites", &self.sites())
            .finish()
    }
}
