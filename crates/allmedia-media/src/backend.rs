//! The contract between the pipeline and whatever does the media work.

use std::{future::Future, path::PathBuf, pin::Pin};

use crate::{
    CancelToken, Container, MediaError, MediaOp, OpSpec, Output, ProgressSink, StreamDesc,
};

/// A boxed, sendable future. Written out instead of pulling in `futures` or
/// `async-trait` just for this alias.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A backend's answer to "can you do this?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    Yes,
    /// The reason is shown to the user as it is, next to the choice it
    /// rules out. Keep it short and without a full stop: `Needs ffmpeg`.
    No {
        reason: String,
    },
}

impl Support {
    /// Shorthand for [`Support::No`].
    pub fn no(reason: impl Into<String>) -> Self {
        Self::No {
            reason: reason.into(),
        }
    }

    pub fn is_yes(&self) -> bool {
        matches!(self, Self::Yes)
    }
}

/// A finished output: where it is and what it holds.
///
/// Build it with [`MediaOutput::new`] or [`MediaOutput::of`], so a field
/// added later does not break a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MediaOutput {
    /// The path the operation asked for. The file is there, complete.
    pub path: PathBuf,
    pub container: Container,
    /// The streams the backend wrote, in the file's order.
    pub streams: Vec<StreamDesc>,
}

impl MediaOutput {
    pub fn new(path: impl Into<PathBuf>, container: Container, streams: Vec<StreamDesc>) -> Self {
        Self {
            path: path.into(),
            container,
            streams,
        }
    }

    /// The output an operation asked for, with the streams that went in it.
    pub fn of(out: &Output, streams: Vec<StreamDesc>) -> Self {
        Self::new(out.path.clone(), out.container, streams)
    }
}

/// Something that can carry out media operations: a muxing library, an
/// external program, anything.
///
/// A backend lives in its own crate. Whatever it is built on (library
/// types, command lines, log output) stays inside that crate; callers see
/// only the types of this one.
///
/// # What every backend must keep to
///
/// **`supports` never touches a file.** It answers from the
/// [`OpSpec`] alone: codecs, containers, the kind of operation. It starts no
/// process and waits for nothing, because it is asked many times while the
/// user is still choosing a quality, before anything is downloaded. What
/// the answer depends on outside the spec (is the program installed?) is
/// found out before, when the backend is built, and remembered.
///
/// **A `Yes` is a promise.** A backend that says `Yes` to a spec carries out
/// every sound operation of that shape. It never returns
/// [`MediaError::Unsupported`] from `run` for a spec it said `Yes` to.
///
/// The spec holds everything the answer may turn on: the kind of
/// operation, every input stream, the output's container, an audio
/// conversion ([`OpSpec::convert`]) and whether a cover image is embedded
/// ([`OpSpec::cover`]). So a backend that writes text tags but cannot embed
/// a picture says `No` to a tag with a cover and `Yes` to the same tag
/// without one. What is not in the spec is no ground for refusing: when a
/// file turns out to hold something else than the operation said, or
/// something this backend can't copy, `run` returns
/// [`MediaError::InputUnfit`] for that file, with what it does hold.
///
/// **`run` writes to a temporary path and renames.** The output is written
/// under another name in the output's own folder, and renamed onto
/// [`Output::path`] only once it is complete. A file that was at that path
/// before, one of the inputs included, is untouched until that rename.
///
/// **`run` stops promptly on cancel.** It watches the [`CancelToken`] for
/// the whole run, not only at the start, stops within a moment of the
/// cancel (it ends a process it started; it does not wait for it) and
/// returns [`MediaError::Cancelled`]. A future that is dropped before it
/// finishes is to be treated as cancelled, as far as the backend can.
///
/// **`run` leaves no partial output.** After an error or a cancel, the
/// temporary file is gone and the output path holds what it held before:
/// nothing, or the earlier file. Success is the only way a new file
/// appears there. Whatever else the backend made on the way, a folder to
/// work in included, is gone when `run` returns, on success as well.
///
/// **`run` only reads its inputs.** It never changes or deletes them, and
/// it does not create the output's folder. The caller owns both.
///
/// **`run` does not block the thread that polls it.** Heavy work goes to a
/// thread or a process of the backend's choosing.
///
/// Errors are told apart: a missing input is
/// [`MediaError::InputMissing`], one that this backend finds damaged
/// [`MediaError::InputUnreadable`], one that is sound as far as the backend
/// can tell and still can't be used [`MediaError::InputUnfit`], one that is
/// under DRM [`MediaError::Protected`], a file system failure
/// [`MediaError::Io`], and the backend's own failure
/// [`MediaError::Backend`] with its [`name`](Self::name) and its full
/// message. Progress follows the rules on [`ProgressSink`].
pub trait MediaBackend: Send + Sync {
    /// Short stable name in lower case, such as `"cutlass"` or `"ffmpeg"`.
    /// It is what an override names and what errors carry, and it is unique
    /// among the backends of one router.
    fn name(&self) -> &'static str;

    /// Whether this backend can carry out operations of this shape. No file
    /// I/O; see the contract above.
    fn supports(&self, spec: &OpSpec) -> Support;

    /// Carries out the operation; see the contract above. Implement it as
    /// `Box::pin(async move { .. })`.
    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioCodec;

    #[test]
    fn support_answers() {
        assert!(Support::Yes.is_yes());
        let no = Support::no("Needs ffmpeg");
        assert!(!no.is_yes());
        assert_eq!(
            no,
            Support::No {
                reason: "Needs ffmpeg".into()
            }
        );
    }

    #[test]
    fn an_output_is_what_the_operation_asked_for() {
        let out = Output::new("/dl/clip.m4a", Container::M4a);
        let streams = vec![StreamDesc::audio(AudioCodec::Aac)];
        let done = MediaOutput::of(&out, streams.clone());
        assert_eq!(
            done,
            MediaOutput::new("/dl/clip.m4a", Container::M4a, streams)
        );
        assert_eq!(done.path, out.path);
        assert_eq!(done.container, Container::M4a);
    }
}
