//! Cookies as they were read, before any of them goes into a jar.

use std::path::Path;

use crate::{Cookie, Error, Place, Reason, Refused, browser, cookies_txt, domain, file};

/// What cookies were read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Source {
    /// A `cookies.txt` that the user picked.
    CookiesTxt,
    /// What the browser extension sent.
    Extension,
}

impl Source {
    const ALL: [Self; 2] = [Self::CookiesTxt, Self::Extension];

    /// Its name in a saved jar.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::CookiesTxt => "cookies.txt",
            Self::Extension => "extension",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.name() == name)
    }
}

/// The cookies read from a `cookies.txt` or from what the browser extension
/// sent.
///
/// A cookie that can't be used is left out and reported in
/// [`refused`](Self::refused); the others are read all the same.
#[derive(Debug, Clone, Default)]
pub struct CookieList {
    cookies: Vec<Cookie>,
    refused: Vec<Refused>,
    refused_count: usize,
    source: Option<Source>,
}

impl CookieList {
    /// The most bytes that are read, 16 MB. 3000 cookies of the greatest
    /// length stay below it.
    pub const MAX_BYTES: usize = 16 * 1024 * 1024;

    /// The most cookies in one list. RFC 6265 asks browsers to keep at least
    /// 3000.
    pub const MAX_COOKIES: usize = 10_000;

    /// How many of the refused cookies are listed one by one.
    pub const MAX_REFUSED: usize = 100;

    /// Reads the text of a `cookies.txt`, the format Netscape's browser kept
    /// its cookies in. The README says how it is read.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] and [`Error::TooManyCookies`]. A line that is not
    /// a cookie is no error: see [`refused`](Self::refused). A file that is
    /// something else altogether gives a list with nothing but those.
    pub fn from_cookies_txt(bytes: &[u8]) -> Result<Self, Error> {
        Self::check_size(bytes)?;
        Ok(cookies_txt::read(bytes)?.from(Source::CookiesTxt))
    }

    /// Reads a `cookies.txt` the user picked. No more than
    /// [`MAX_BYTES`](Self::MAX_BYTES) is read, however large it is.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], [`Error::NotAFile`], and those of
    /// [`from_cookies_txt`](Self::from_cookies_txt).
    pub fn open_cookies_txt(path: &Path) -> Result<Self, Error> {
        Self::from_cookies_txt(&file::read(path, Self::MAX_BYTES)?)
    }

    /// Reads a JSON list of cookies with the fields the browsers' `cookies`
    /// interface gives an extension.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`], [`Error::TooManyCookies`], and
    /// [`Error::NotAList`] if it is no JSON or no list. Something in the list
    /// that is no cookie, or has a field of another kind than the browsers
    /// give it, is no error: see [`refused`](Self::refused).
    pub fn from_browser_json(bytes: &[u8]) -> Result<Self, Error> {
        Self::check_size(bytes)?;
        Ok(browser::read(bytes)?.from(Source::Extension))
    }

    fn from(self, source: Source) -> Self {
        let source = Some(source);
        Self { source, ..self }
    }

    fn check_size(bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > Self::MAX_BYTES {
            let limit = Self::MAX_BYTES;
            return Err(Error::TooLarge { limit });
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, place: Place, read: Result<Cookie, Reason>) {
        match read {
            Ok(cookie) => self.cookies.push(cookie),
            Err(reason) => {
                self.refused_count += 1;
                if self.refused.len() < Self::MAX_REFUSED {
                    self.refused.push(Refused { place, reason });
                }
            }
        }
    }

    /// What the list was read from. `None` for the empty one of
    /// [`Default`].
    pub fn source(&self) -> Option<Source> {
        self.source
    }

    /// The cookies of every site, in the order they were in.
    pub fn cookies(&self) -> &[Cookie] {
        &self.cookies
    }

    /// The first [`MAX_REFUSED`](Self::MAX_REFUSED) cookies that were left
    /// out.
    pub fn refused(&self) -> &[Refused] {
        &self.refused
    }

    /// How many cookies were left out altogether.
    pub fn refused_count(&self) -> usize {
        self.refused_count
    }

    /// The cookies of one site. Those of all others are dropped.
    ///
    /// `site` is what the user typed: `example.com`, or a link to one of its
    /// pages. A `www.` in front is ignored. The site's cookies are those of
    /// this host, of the hosts under it, and of the domains it is under
    /// itself: `photos.example.com` is also sent what `example.com` set for
    /// all its hosts, but nothing of `mail.example.com`.
    ///
    /// # Errors
    ///
    /// [`Error::NotASite`] if this is no host name, or one that many sites
    /// share.
    pub fn import_for(self, site: &str) -> Result<Vec<Cookie>, Error> {
        let host = domain::named(site).ok_or(Error::NotASite)?;
        let mut cookies = self.cookies;
        cookies.retain(|cookie| {
            domain::matches(cookie.domain(), &host)
                || (!cookie.host_only() && domain::matches(&host, cookie.domain()))
        });
        Ok(cookies)
    }
}
