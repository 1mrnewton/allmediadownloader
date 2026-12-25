//! Media operations as data, the backend trait that performs them, and a
//! router that picks a backend.
//!
//! This crate holds no backend: it never muxes, decodes or starts a process.
//! A backend lives in its own crate and implements the trait defined here.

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
