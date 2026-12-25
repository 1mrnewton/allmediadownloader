//! A small jar for cookies the user hands over.

#![warn(missing_docs)]

mod domain;
mod error;

/// The URL type of this crate's API, from the `url` crate.
pub use url::Url;

pub use error::{Error, Place, Reason, Refused};
