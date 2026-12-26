//! Fetches small pictures of media safely and keeps them in a folder.
//!
//! [`Thumbs::get`] turns the link of a thumbnail into a [`Thumb`]: a file on
//! this machine, its format and its size. [`Thumbs::cached`] does so without
//! asking anybody. The README says what is refused and why.
//!
//! - `address`: where a page from the internet may not send us.
//! - `picture`: format and size from the first bytes, without decoding.
//! - `key`: by which name a picture is known.
//! - `folder`: the files, the cap, and what happens in a crash.
//! - `fetch`: one picture from one server, with limits on everything.
//! - `slots`, `refusals`: not too many at once, and not again and again.
//! - `thumbs`: all of it together.

mod address;
mod error;
mod fetch;
mod folder;
mod key;
mod limits;
mod picture;
mod refusals;
mod request;
mod slots;
#[cfg(test)]
mod testing;
mod thumbs;

pub use address::{is_local, is_private};
pub use error::Error;
pub use folder::Thumb;
pub use limits::Limits;
pub use picture::Format;
pub use request::ThumbRequest;
pub use thumbs::Thumbs;

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
