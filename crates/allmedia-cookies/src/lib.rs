//! A small jar for cookies the user hands over.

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
