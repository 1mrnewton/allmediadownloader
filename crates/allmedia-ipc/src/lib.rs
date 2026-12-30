//! One running instance of the app, and links handed to it.
//!
//! [`claim`] decides which process is the app: the first one gets a
//! [`Listener`], every later one a [`Client`] that hands its request to the
//! first and gets an answer. The browser's native host uses a [`Client`]
//! without claiming anything.
//!
//! ```no_run
//! use std::{path::Path, time::Duration};
//! use allmedia_ipc::{Claim, Endpoint, Event, Reply, Request, claim};
//!
//! # async fn run(data: &Path, args: Vec<String>) -> Result<(), allmedia_ipc::Error> {
//! match claim(&Endpoint::new(data)?).await? {
//!     Claim::Primary(mut listener) => {
//!         while let Some(event) = listener.next().await {
//!             if let Event::Request { request, answer } = event {
//!                 println!("{request:?}");
//!                 answer.accept();
//!             }
//!         }
//!     }
//!     Claim::Secondary(app) => {
//!         let reply = app.send(&Request::add(args), Duration::from_secs(10)).await?;
//!         assert_eq!(reply, Reply::Accepted);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The crate knows nothing about downloads or windows. See the README for the
//! protocol, the limits and what is promised.

mod claim;
mod client;
mod cookie;
mod endpoint;
mod error;
mod extension;
mod frame;
mod link;
mod listener;
mod lock;
mod message;
mod note;
mod request;
mod sys;

pub use claim::{Claim, claim};
pub use client::Client;
pub use cookie::{Cookie, MAX_COOKIE, MAX_COOKIE_PATH, MAX_COOKIES, MAX_HOST, PartitionKey};
pub use endpoint::Endpoint;
pub use error::{ClientError, Error, FolderProblem};
pub use extension::{Browser, Extension, MAX_VERSION};
pub use frame::MAX_FRAME;
pub use listener::{Answer, Event, Listener, MAX_CLIENTS};
pub use message::{LeftOut, Reason, Refusal, Reply, VERSION};
pub use request::{
    Header, Link, LinkKind, MAX_FILE_NAME, MAX_HEADER_NAME, MAX_HEADER_VALUE, MAX_HEADERS,
    MAX_LINKS, MAX_TITLE, MAX_URL, Problem, Request,
};
