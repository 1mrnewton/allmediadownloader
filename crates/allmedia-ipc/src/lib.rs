//! One running instance of the app, and links handed to it.
//!
//! [`claim`] decides which process is the app: the first one gets a
//! [`Listener`], every later one a [`Client`] that hands its request to the
//! first and gets an answer. The browser's native host uses a [`Client`]
//! without claiming anything.
//!
//! The crate knows nothing about downloads or windows. See the README for the
//! protocol, the limits and what is promised.

mod link;
mod request;

pub use request::{
    Header, Link, MAX_FILE_NAME, MAX_HEADER_NAME, MAX_HEADER_VALUE, MAX_HEADERS, MAX_LINKS,
    MAX_TITLE, MAX_URL, Problem, Request,
};
