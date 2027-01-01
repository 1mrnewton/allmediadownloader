//! A small async HTTP layer for download tools, built on `reqwest`.
//!
//! Used by All Media Downloader, but has no AMD-specific code: use it in any
//! tokio project that fetches lots of files from lots of hosts.
//!
//! - [`Net`] builds one shared `reqwest` client from a [`NetConfig`].
//! - [`HostLimiter`] caps open connections per host, so one site never gets
//!   hammered (and the user never gets banned) no matter how many jobs run.
//! - [`RetryPolicy`] retries transient failures (timeouts, 429, 5xx) with
//!   exponential backoff and honours `Retry-After`.
//! - [`SendOptions`] is what one request asks for: which of its headers no other
//!   site may get, `https` only, a file's bytes as they are sent, a connection
//!   of its own.
//! - [`HopHeaders`] is asked for headers at each link a request goes to, also
//!   after a redirect: for what depends on the site, such as cookies.
//! - [`HopCookies`] holds the cookies that servers set on a redirect, for as
//!   long as one piece of work takes.
//! - [`NetError`] says what went wrong in words for the user, tells a proxy's
//!   failure from the site's, and never prints the secret parts of a link.
//! - [`Net::send_once`] is for links from a source that must not decide where
//!   this machine connects to: it asks before a connection is opened.
//! - [`is_private`] and [`is_local_host`] tell what is on this machine or in a
//!   private network: where such links must not lead.
//! - [`decode_text`] reads a page as text in the encoding it is in, and
//!   [`names_encoding`] says whether the `Content-Type` alone tells which.
//! - [`disposition_names`] and [`is_attachment`] read a `Content-Disposition`
//!   header: what the server calls a file, and whether it is one to save.
//!
//! A [`NetResponse`] keeps its host permit until it is dropped, so a slot stays
//! taken for the whole time a body is being downloaded, not only while headers
//! arrive.

mod address;
mod charset;
mod client;
mod config;
mod cookies;
mod date;
mod disposition;
mod error;
mod hop;
mod limiter;
mod limits;
mod link;
mod options;
mod proxy;
mod redirect;
mod retry;
mod unpack;
mod versions;

pub use address::{is_local_host, is_private};
pub use charset::{decode_text, names_encoding};
pub use client::{Net, NetResponse};
pub use config::{DEFAULT_USER_AGENT, NetConfig};
pub use cookies::HopCookies;
pub use disposition::{disposition_names, is_attachment, text_of_name};
pub use error::NetError;
pub use hop::HopHeaders;
pub use limiter::{HostLimiter, HostPermit};
pub use limits::Limiting;
pub use link::shown;
pub use options::{SendOptions, is_credential};
pub use proxy::ProxyFailure;
pub use retry::RetryPolicy;

// Re-exported so downstream crates don't need their own reqwest dependency.
pub use reqwest::{Method, Request, RequestBuilder, StatusCode, header};
pub use url::Url;
