//! Media operations as data, the backend trait that performs them, and a
//! router that picks a backend.
//!
//! This crate holds no backend: it never muxes, decodes or starts a process.
//! A backend lives in its own crate and implements the trait defined here.
//!
//! - A [`MediaOp`] says what should come out: these files into that
//!   container. It never says how.
//! - [`MediaOp::spec`] gives the operation without its paths, an
//!   [`OpSpec`]: the kind, the streams going in, the container coming out.
//! - A [`MediaBackend`] answers [`supports`](MediaBackend::supports) from
//!   the spec alone, with no file I/O, and carries an operation out in
//!   [`run`](MediaBackend::run).
//! - A [`MediaRouter`] holds backends in order of preference.
//!   [`plan`](MediaRouter::plan) returns the first that says yes, or an
//!   [`Unsupported`] with every backend's reason;
//!   [`run`](MediaRouter::run) plans and runs. When the chosen backend
//!   fails, the operation fails: no other backend is tried.
//!
//! Codecs and containers have this crate's own names ([`VideoCodec`],
//! [`AudioCodec`], [`Container`]), read from what sites and manifests write.
//! A string that is not recognised stays unknown; nothing is guessed.
//!
//! The crate needs no async runtime. [`MediaBackend::run`] returns a plain
//! boxed future and [`CancelToken`] is written with the standard library.
//!
//! [`conformance`] is a harness for a backend's own tests.

mod backend;
mod cancel;
mod codec;
pub mod conformance;
mod container;
mod error;
mod op;
mod operand;
mod progress;
mod router;
mod stream;

pub use backend::{BoxFuture, MediaBackend, MediaOutput, Support};
pub use cancel::{CancelToken, Cancelled};
pub use codec::{AudioCodec, VideoCodec};
pub use container::{Container, SubtitleFormat};
pub use error::{MediaError, Refusal, Unsupported};
pub use op::{MediaOp, OpKind, OpSpec};
pub use operand::{AudioTarget, Input, Output, SubtitleInput, Tags};
pub use progress::{NoProgress, Progress, ProgressSink};
pub use router::MediaRouter;
pub use stream::{Codec, StreamDesc, StreamKind};

/// The README's example is compiled with the documentation tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
