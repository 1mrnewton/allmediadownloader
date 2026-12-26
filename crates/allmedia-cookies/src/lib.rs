//! A small jar for cookies the user hands over: a `cookies.txt` file or the
//! cookies a browser extension sends go in, the `Cookie` header for a link
//! comes out.
//!
//! Written from RFC 6265. There is no code here that looks for a browser's
//! cookie store or a keychain, no network, no async code and no global state.
//!
//! ```
//! use std::time::SystemTime;
//!
//! use allmedia_cookies::{CookieJar, CookieList, Url};
//!
//! let file = b".example.com\tTRUE\t/\tTRUE\t0\tsid\tmade-up\n\
//!     .example.org\tTRUE\t/\tTRUE\t0\tsid\tof-another-site\n";
//! let now = SystemTime::now();
//!
//! let mut jar = CookieJar::new();
//! for cookie in CookieList::from_cookies_txt(file)?.import_for("example.com")? {
//!     jar.add(cookie, now)?;
//! }
//!
//! let page = Url::parse("https://www.example.com/watch?v=1")?;
//! assert_eq!(jar.header_for(&page, now).as_deref(), Some("sid=made-up"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # In
//!
//! [`CookieList`] reads a `cookies.txt` or the extension's JSON.
//! [`CookieList::import_for`] keeps the cookies of the site the user named. A
//! cookie that can't be used is left out and reported by its place, as a
//! [`Refused`]; the others are read all the same. Refused are, among others,
//! line breaks and separators, which would split the header, and domains that
//! belong to nobody alone, such as `co.uk`. The README has the rule for these
//! and what it misses.
//!
//! # Out
//!
//! [`CookieJar::header_for`] picks the cookies for a link by RFC 6265 5.4 and
//! puts them in order. [`CookieJar::sites`] lists what is there for a table in
//! the settings, and [`CookieJar::remove_site`] takes a site out.
//!
//! # On the disk
//!
//! [`CookieJar::save`] writes a file only the user can read, whole or not at
//! all. The values are not encrypted in it.
//!
//! # Secrets
//!
//! The value of a cookie is as good as a password. It is in what
//! [`Cookie::value`], [`CookieJar::header_for`] and [`CookieJar::to_bytes`]
//! return, and in the saved file. It is in no `Debug`, no `Display` and no
//! [`Error`], and neither is any other text of the input that was refused.
//! `Debug` does show the names, domains and paths of cookies that were let in.
//!
//! # Input nobody can trust
//!
//! Nothing here panics, whatever the input. The size of what is read, the
//! number of cookies and their length are bounded: see the constants of
//! [`CookieList`], [`CookieJar`] and [`Cookie`].

#![warn(missing_docs)]

mod browser;
mod cookie;
mod cookies_txt;
mod domain;
mod error;
mod file;
mod jar;
mod json;
mod list;
mod saved;
mod time;

/// The URL type of this crate's API, from the `url` crate.
pub use url::Url;

pub use cookie::Cookie;
pub use error::{Error, Place, Reason, Refused};
pub use jar::{CookieJar, Site};
pub use list::CookieList;

/// The examples in the README are compiled and run with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
