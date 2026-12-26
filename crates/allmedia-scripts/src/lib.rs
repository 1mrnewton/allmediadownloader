//! Site extractors as signed scripts, for a site that changed in more than a
//! constant.
//!
//! A script is one JavaScript function that is called again and again. It
//! answers with a request it wants made, or with the media. It runs in the
//! sandbox of `allmedia-js`, which has no way out: the host makes the request,
//! if the signed file allows it, and calls again with the reply.
//!
//! - [`Scripts::open`] checks a signed file and reads it.
//! - [`ScriptFetcher`] fetches the published one and keeps it for the next start.
//! - [`with_scripts`] puts its [`ScriptedExtractor`]s in front of the built-in
//!   extractors. When a script fails, the built-in one is tried.
//! - [`Limits`] bounds what one script may use for one link.
//!
//! The README describes the contract between the host and a script.

mod answer;
mod extractor;
mod fault;
mod fields;
mod hosts;
mod limits;
mod payload;
mod run;

pub use extractor::{ScriptedExtractor, extractors, with_scripts};
pub use fault::{Failure, Fault};
pub use limits::Limits;
pub use payload::{Error, Payload, ScriptFetcher, Scripts};

// Part of this crate's interface.
pub use allmedia_js::JsError;
pub use allmedia_patches::{BadPayload, Config, Error as FetchError, Published, Refresh, Version};
pub use allmedia_signed::{PublicKey, Refusal};

/// Compiles the Rust in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
