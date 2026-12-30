//! Cookies that the user hands over, one site at a time: for posts that only
//! a signed-in user can see.
//!
//! They come from a `cookies.txt` the user picked, or from the browser
//! extension when the user asks it to. Nothing here opens a browser's own
//! store. The jar itself, and how the two are read, is `allmedia-cookies`.
//!
//! - `keep`: the jar, and its file beside the database
//! - `send`: which of them go with a request
//!
//! The calls are not commands for the actor. Reading a file and saving one
//! take as long as the disk does, and downloads go on meanwhile.
//!
//! The value of a cookie is as good as a password. It is in no answer, no
//! error, no `Debug` text and no line of the log.

mod keep;
mod send;

use std::{fmt, path::PathBuf, time::SystemTime};

/// What went wrong with cookies. It has no word of what was read.
pub use allmedia_cookies::Error as CookiesError;
/// What the cookies of a site were read from.
pub use allmedia_cookies::Source as CookieSource;
use allmedia_cookies::{CookieJar, CookieList, Site};
/// A cookie that was left out: where it stands, and why.
pub use allmedia_cookies::{
    Place as CookiePlace, Reason as CookieReason, Refused as RefusedCookie,
};
use tokio::sync::oneshot;
use tracing::info;

pub(crate) use keep::Cookies;
pub(crate) use send::Sent;

use crate::{CoreError, CoreHandle, live::unix_ms};

/// Where cookies are to be read from ([`CoreHandle::import_cookies`]).
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CookiesFrom {
    /// A `cookies.txt` that the user picked.
    File(PathBuf),
    /// What the browser extension sent: a JSON list of cookies, as the
    /// browsers' `cookies.getAll()` gives them.
    Extension(Vec<u8>),
}

/// What the extension sent is left out: the values are in it.
impl fmt::Debug for CookiesFrom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Extension(_) => f.write_str("Extension(..)"),
        }
    }
}

impl CookiesFrom {
    fn read(&self) -> Result<CookieList, CookiesError> {
        match self {
            Self::File(path) => CookieList::open_cookies_txt(path),
            Self::Extension(json) => CookieList::from_browser_json(json),
        }
    }
}

/// A site whose cookies the user has handed over
/// ([`CoreHandle::cookie_sites`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CookieSite {
    /// Its name, such as `example.com`. The cookies of all hosts under it are
    /// counted here.
    pub site: String,
    /// Where they are from. `None` if a newer version of the app knew that
    /// and this one doesn't.
    pub source: Option<CookieSource>,
    /// When they were handed over, in Unix milliseconds.
    pub added_at: i64,
    /// How many there are, the expired ones too.
    pub cookies: usize,
    /// All of them have expired, and none is sent any more. The site has to
    /// be imported again.
    pub all_expired: bool,
}

impl CookieSite {
    fn of(site: Site, now: SystemTime) -> Self {
        Self {
            all_expired: site.is_expired(now),
            site: site.name,
            source: site.source,
            added_at: unix_ms(site.added),
            cookies: site.cookies,
        }
    }
}

/// What is in a `cookies.txt` ([`CoreHandle::read_cookies_file`]), or in what
/// the extension sent ([`CoreHandle::read_cookies`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CookiesFile {
    /// The sites it has cookies of, by name.
    pub sites: Vec<SiteInFile>,
    /// How many lines were left out.
    pub refused: usize,
    /// The first 100 of them, each with its number and the reason.
    pub refused_lines: Vec<RefusedCookie>,
}

/// A site in a [`CookiesFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SiteInFile {
    /// Its name, for [`CoreHandle::import_cookies`].
    pub site: String,
    /// How many cookies of it there are.
    pub cookies: usize,
    /// All of them have expired: to import them would be of no use.
    pub all_expired: bool,
}

impl CookiesFile {
    fn of(list: &CookieList, now: SystemTime) -> Result<Self, CookiesError> {
        // The jar knows what a site is, and which cookies are the same one.
        let mut jar = CookieJar::new();
        for cookie in list.cookies() {
            jar.add(cookie.clone(), now)?;
        }
        let sites = jar.sites().into_iter().map(|site| SiteInFile {
            all_expired: site.is_expired(now),
            site: site.name,
            cookies: site.cookies,
        });
        Ok(Self {
            sites: sites.collect(),
            refused: list.refused_count(),
            refused_lines: list.refused().to_vec(),
        })
    }
}

/// # Cookies the user hands over
///
/// For posts that need a login. A site's cookies go to that site alone, with
/// every request for its pages and its files, and with none of the small
/// pictures. A change counts for what begins afterwards: a download that runs
/// goes on as it began, and one that has failed can be
/// [resumed](CoreHandle::resume).
///
/// The core keeps them beside the database, unless [`CoreConfig::cookies`]
/// says otherwise.
///
/// [`CoreConfig::cookies`]: crate::CoreConfig::cookies
impl CoreHandle {
    /// The sites whose cookies the core has, by name.
    pub async fn cookie_sites(&self) -> Result<Vec<CookieSite>, CoreError> {
        self.with_cookies(|cookies| {
            let now = SystemTime::now();
            let sites = cookies.now().sites().into_iter();
            Ok(sites.map(|site| CookieSite::of(site, now)).collect())
        })
        .await
    }

    /// Looks into a `cookies.txt`: which sites it has cookies of, and how
    /// many lines are of no use, and why. Nothing of it is kept.
    ///
    /// Fails with [`CoreError::Cookies`] if the file can't be read, is no
    /// ordinary file or is larger than 16 MB. A file that is something else
    /// altogether has no sites and many refused lines.
    pub async fn read_cookies_file(
        &self,
        path: impl Into<PathBuf>,
    ) -> Result<CookiesFile, CoreError> {
        self.read_cookies(CookiesFrom::File(path.into())).await
    }

    /// The same for either kind of source: what the extension sent is looked
    /// into before the user is asked about it, too.
    pub async fn read_cookies(&self, source: CookiesFrom) -> Result<CookiesFile, CoreError> {
        self.with_cookies(move |_| CookiesFile::of(&source.read()?, SystemTime::now()))
            .await
    }

    /// Takes the cookies of one site from what the user picked, in place of
    /// all that the core had of it. Those of other sites are not kept. When
    /// this returns, they are saved.
    ///
    /// `site` is a name from [`CookiesFile::sites`], or a host or link the
    /// user has typed. The answer has the name the site is listed under.
    ///
    /// Fails with [`CoreError::Cookies`] as
    /// [`read_cookies_file`](Self::read_cookies_file) does, and if there is no
    /// cookie of the site or they can't be saved. Then nothing has changed.
    pub async fn import_cookies(
        &self,
        source: CookiesFrom,
        site: impl Into<String>,
    ) -> Result<CookieSite, CoreError> {
        let site = site.into();
        self.with_cookies(move |cookies| {
            let list = source.read()?;
            let now = SystemTime::now();
            let imported = cookies.change(|jar| jar.import(list, &site, now))?;
            let (site, count) = (&imported.name, imported.cookies);
            info!(site, count, "cookies imported");
            Ok(CookieSite::of(imported, now))
        })
        .await
    }

    /// Forgets all cookies of a site, and says how many there were. When this
    /// returns, they are gone from the disk too.
    ///
    /// `site` is a name from [`cookie_sites`](Self::cookie_sites). If this
    /// fails with [`CoreError::Cookies`], because they can't be saved without
    /// these, nothing has changed.
    pub async fn remove_cookies(&self, site: impl Into<String>) -> Result<usize, CoreError> {
        let site = site.into();
        self.with_cookies(move |cookies| {
            let removed = cookies.change(|jar| Ok(jar.remove_site(&site)))?;
            info!(count = removed, "cookies removed");
            Ok(removed)
        })
        .await
    }

    /// Does `work` on a thread that may wait for the disk.
    async fn with_cookies<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Cookies) -> Result<T, CookiesError> + Send + 'static,
    ) -> Result<T, CoreError> {
        // The file is another process's to change once this one has let go of
        // the database.
        if *self.closing.borrow() || self.tx.is_closed() {
            return Err(CoreError::Shutdown);
        }
        let cookies = self.cookies.clone();
        let (reply, answer) = oneshot::channel();
        self.timer.spawn_blocking(move || {
            let _ = reply.send(work(&cookies));
        });
        let done = self.answer(answer, self.no_answer()).await?;
        done.map_err(CoreError::Cookies)
    }
}
