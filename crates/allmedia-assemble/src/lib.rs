//! One download made of several parts.
//!
//! Many sites serve a video as one file with the picture and another with
//! the sound, or as streams cut into pieces. This crate downloads all of it
//! at the same time, has a media backend put it together, and looks like a
//! single download from outside: one progress, one pause, one record to
//! resume from, one result.
//!
//! - A [`Part`] is a file, downloaded by [`allmedia_engine`], or a stream,
//!   whose pieces [`allmedia_stream`] brings: an [`HlsStream`], or a track
//!   of a [`DashStream`]. Another kind of stream plugs in through
//!   [`StreamFetch`].
//! - An [`Assembly`] says which parts, what to make of them ([`Finish`]),
//!   where the result goes, and a work folder for everything until then.
//! - [`Assembler::check`] asks the media backends whether they can do it,
//!   before anything is downloaded. [`Assembler::start`] does it.
//! - [`Assembler::holds`] tells whether parts with links from somewhere else
//!   are the ones that a work folder has.
//! - An [`AssemblyHandle`] and its [`AssemblyControl`] give the
//!   [`Progress`], pause it, and give the [`ResumeRecord`] to carry on from.
//!
//! The parts share the engine's global speed limit with every other
//! download. The media work itself is done by the backends of an
//! [`allmedia_media::MediaRouter`]; this crate has none.
//!
//! The crate needs a tokio runtime. It keeps no global state. What is odd about
//! the times in a stream, and is left as it is, it tells a log through
//! [`tracing`].

mod assembler;
mod assembly;
mod dash;
mod download;
mod error;
mod folder;
mod hold;
mod packed;
mod pieces;
mod plan;
mod progress;
mod record;
mod room;
mod same;
mod shared;
mod start;
mod stream;
mod throttle;
mod timeline;

pub use assembler::{Assembler, AssemblyControl, AssemblyHandle, Outcome};
pub use assembly::{Assembly, AssemblyOptions, Finish, Part, PartId, PartRole};
pub use dash::{DashStream, DashTrack};
pub use error::{AssembleError, PartError, SoundChange};
pub use folder::{discard, placed};
pub use progress::{Phase, Progress};
pub use record::{ResumeRecord, recover};
pub use same::InWork;
pub use stream::{HlsStream, StreamFetch};

/// The example in the README is compiled with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
