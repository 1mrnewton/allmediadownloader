//! Why a media operation did not happen.
//!
//! Hand-written instead of using `thiserror`, like the other crates.
//! Messages are written for end users.

use std::{
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
};

use crate::{OpSpec, StreamDesc};

/// One backend's "no" to an operation, and its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The backend's [`name`](crate::MediaBackend::name).
    pub backend: &'static str,
    /// The backend's own words, short and without a full stop: `Needs ffmpeg`.
    pub reason: String,
}

/// `backend: reason`, as in `ffmpeg: Needs ffmpeg`.
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.backend, self.reason)
    }
}

/// No backend takes the operation.
///
/// Carries everything a caller needs to explain it: the operation's shape,
/// what each backend that was asked said, and which backends there are.
/// There are three ways to get here:
///
/// - every backend said no: one [`Refusal`] each, in the router's order;
/// - the question was limited to one backend and it said no: its refusal
///   alone, with `forced` set;
/// - the question was limited to a backend the router does not have: no
///   refusals, `forced` set; see [`Unsupported::unknown_backend`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Unsupported {
    /// The operation that was asked about.
    pub spec: OpSpec,
    /// The answer of every backend that was asked, in the router's order.
    pub refusals: Vec<Refusal>,
    /// The one backend the question was limited to, if it was.
    pub forced: Option<String>,
    /// The names of the router's backends, in preference order.
    pub backends: Vec<&'static str>,
}

impl Unsupported {
    /// One backend's own refusal, for a backend whose
    /// [`run`](crate::MediaBackend::run) is handed an operation it says no
    /// to: someone called it without asking
    /// [`supports`](crate::MediaBackend::supports) first, or without going
    /// through a router. It reads as a question limited to that backend,
    /// which is what a direct call is.
    ///
    /// ```
    /// use allmedia_media::{Container, OpKind, OpSpec, Unsupported};
    ///
    /// let spec = OpSpec::new(OpKind::Remux, vec![], Container::WebM);
    /// let refused = Unsupported::by("cutlass", spec, "Can't write WebM yet");
    /// assert_eq!(
    ///     refused.to_string(),
    ///     "the cutlass backend can't remux into WebM: Can't write WebM yet"
    /// );
    /// ```
    pub fn by(backend: &'static str, spec: OpSpec, reason: impl Into<String>) -> Self {
        Self {
            spec,
            refusals: vec![Refusal {
                backend,
                reason: reason.into(),
            }],
            forced: Some(backend.to_owned()),
            backends: vec![backend],
        }
    }

    /// The name that was forced, when the router has no backend by that
    /// name.
    pub fn unknown_backend(&self) -> Option<&str> {
        let forced = self.forced.as_deref()?;
        let known = |name: &&str| name.eq_ignore_ascii_case(forced);
        (!self.backends.iter().any(known)).then_some(forced)
    }
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let spec = &self.spec;
        if let Some(name) = self.unknown_backend() {
            write!(
                f,
                "can't {spec}: there is no media backend named \"{name}\""
            )?;
            return match self.backends.as_slice() {
                [] => Ok(()),
                backends => write!(f, " (available: {})", backends.join(", ")),
            };
        }
        match (self.forced.as_deref(), self.refusals.as_slice()) {
            (_, []) => write!(f, "can't {spec}: no media backend is set up"),
            (Some(_), [refusal]) => write!(
                f,
                "the {} backend can't {spec}: {}",
                refusal.backend, refusal.reason
            ),
            (_, refusals) => {
                write!(f, "nothing here can {spec} (")?;
                for (i, refusal) in refusals.iter().enumerate() {
                    if i > 0 {
                        f.write_str("; ")?;
                    }
                    refusal.fmt(f)?;
                }
                f.write_str(")")
            }
        }
    }
}

impl Error for Unsupported {}

/// Why a media operation failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum MediaError {
    /// No backend takes the operation. Nothing was run.
    Unsupported(Unsupported),
    /// A file the operation reads is not there.
    InputMissing { path: PathBuf },
    /// A file the operation reads is there, and what is in it is no good: it
    /// is cut short, it is damaged, or it is no media at all. That is what
    /// this backend makes of it. Another one may be less strict, so only when
    /// no backend that takes the operation is left does it mean that a new
    /// copy is needed. When the system could not open or read it, that is
    /// [`MediaError::Io`].
    InputUnreadable { path: PathBuf, reason: String },
    /// A file the operation reads is not one this backend can carry out the
    /// operation with, and nothing says that it is damaged: it holds
    /// something else than the operation said, or something the backend
    /// can't copy. The file is worth keeping, and another backend may take
    /// it.
    InputUnfit {
        path: PathBuf,
        reason: String,
        /// The video and audio streams that are in the file, for an
        /// operation that says better what it reads. Empty when the backend
        /// did not get that far. A codec without a name here is unknown.
        holds: Vec<StreamDesc>,
    },
    /// A file the operation reads is protected by a DRM system. It is never
    /// copied, by any backend.
    Protected {
        path: PathBuf,
        /// What it was known by: a code in the file such as `encv`, or the
        /// name of a scheme.
        mark: String,
    },
    /// The backend tried and failed. `message` is the backend's own account,
    /// kept whole so it can go into a bug report.
    Backend {
        /// The backend's [`name`](crate::MediaBackend::name).
        backend: &'static str,
        message: String,
    },
    /// The caller cancelled. No output was left behind.
    Cancelled,
    /// Reading or writing `path` failed for a reason of the system's: the
    /// disk is full, the folder is gone, permission is denied, too many files
    /// are open. It says nothing about what is in the file.
    Io { path: PathBuf, source: io::Error },
}

impl MediaError {
    /// Shorthand for [`MediaError::Backend`].
    pub fn backend(backend: &'static str, message: impl Into<String>) -> Self {
        Self::Backend {
            backend,
            message: message.into(),
        }
    }

    /// Shorthand for [`MediaError::Io`].
    pub fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// The error for a failure to open or read an input file:
    ///
    /// - [`MediaError::InputMissing`] when the file is not there;
    /// - [`MediaError::InputUnreadable`] when it ends too early or holds what
    ///   it should not, which is about the file itself;
    /// - [`MediaError::Io`] otherwise. Permission denied, too many open
    ///   files, a drive that went to sleep: the file may well be sound, and
    ///   the same operation can work the next time.
    pub fn input(path: impl Into<PathBuf>, error: &io::Error) -> Self {
        let path = path.into();
        match error.kind() {
            io::ErrorKind::NotFound => Self::InputMissing { path },
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData => Self::InputUnreadable {
                path,
                reason: error.to_string(),
            },
            // An `io::Error` can't be cloned. One of the system's is its
            // number, and any other its kind and words.
            kind => Self::Io {
                path,
                source: error.raw_os_error().map_or_else(
                    || io::Error::new(kind, error.to_string()),
                    io::Error::from_raw_os_error,
                ),
            },
        }
    }

    /// Shorthand for [`MediaError::InputUnreadable`].
    pub fn unreadable(path: impl Into<PathBuf>, reason: impl Into<String>) -> Self {
        Self::InputUnreadable {
            path: path.into(),
            reason: reason.into(),
        }
    }

    /// Shorthand for [`MediaError::InputUnfit`].
    pub fn unfit(
        path: impl Into<PathBuf>,
        reason: impl Into<String>,
        holds: Vec<StreamDesc>,
    ) -> Self {
        Self::InputUnfit {
            path: path.into(),
            reason: reason.into(),
            holds,
        }
    }

    /// Shorthand for [`MediaError::Protected`].
    pub fn protected(path: impl Into<PathBuf>, mark: impl Into<String>) -> Self {
        Self::Protected {
            path: path.into(),
            mark: mark.into(),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// The file the error is about, when it is about one.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::InputMissing { path }
            | Self::InputUnreadable { path, .. }
            | Self::InputUnfit { path, .. }
            | Self::Protected { path, .. }
            | Self::Io { path, .. } => Some(path),
            _ => None,
        }
    }
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(unsupported) => unsupported.fmt(f),
            Self::InputMissing { path } => {
                write!(f, "a file to work on is missing: {}", path.display())
            }
            Self::InputUnreadable { path, reason } => {
                write!(f, "can't read {}: {reason}", path.display())
            }
            Self::InputUnfit { path, reason, .. } => {
                write!(f, "can't use {}: {reason}", path.display())
            }
            Self::Protected { path, mark } => write!(
                f,
                "can't use {}: it is protected (DRM, \"{mark}\"), and protected media can't be copied",
                path.display()
            ),
            Self::Backend { backend, message } => write!(f, "{backend} failed: {message}"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl Error for MediaError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unsupported(unsupported) => Some(unsupported),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<Unsupported> for MediaError {
    fn from(unsupported: Unsupported) -> Self {
        Self::Unsupported(unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioCodec, Container, OpKind, StreamDesc, VideoCodec};

    fn spec() -> OpSpec {
        OpSpec::new(
            OpKind::Merge,
            vec![
                StreamDesc::video(VideoCodec::Vp9),
                StreamDesc::audio(AudioCodec::Opus),
            ],
            Container::WebM,
        )
    }

    fn refusal(backend: &'static str, reason: &str) -> Refusal {
        Refusal {
            backend,
            reason: reason.into(),
        }
    }

    fn unsupported(refusals: Vec<Refusal>, forced: Option<&str>) -> Unsupported {
        Unsupported {
            spec: spec(),
            refusals,
            forced: forced.map(str::to_owned),
            backends: vec!["cutlass", "ffmpeg"],
        }
    }

    #[test]
    fn every_refusal_is_in_the_message() {
        let all = unsupported(
            vec![
                refusal("cutlass", "WebM isn't built yet"),
                refusal("ffmpeg", "Needs ffmpeg"),
            ],
            None,
        );
        assert_eq!(all.unknown_backend(), None);
        assert_eq!(
            all.to_string(),
            "nothing here can merge VP9 + Opus into WebM \
             (cutlass: WebM isn't built yet; ffmpeg: Needs ffmpeg)"
        );
    }

    #[test]
    fn a_forced_backend_that_says_no_is_named() {
        let forced = unsupported(vec![refusal("ffmpeg", "Needs ffmpeg")], Some("ffmpeg"));
        assert_eq!(forced.unknown_backend(), None);
        assert_eq!(
            forced.to_string(),
            "the ffmpeg backend can't merge VP9 + Opus into WebM: Needs ffmpeg"
        );
    }

    #[test]
    fn a_forced_backend_that_does_not_exist_is_named() {
        let unknown = unsupported(vec![], Some("gstreamer"));
        assert_eq!(unknown.unknown_backend(), Some("gstreamer"));
        assert_eq!(
            unknown.to_string(),
            "can't merge VP9 + Opus into WebM: there is no media backend named \"gstreamer\" \
             (available: cutlass, ffmpeg)"
        );
        let nothing = Unsupported {
            backends: vec![],
            ..unknown
        };
        assert_eq!(
            nothing.to_string(),
            "can't merge VP9 + Opus into WebM: there is no media backend named \"gstreamer\""
        );
    }

    #[test]
    fn a_backend_can_refuse_for_itself() {
        let refused = Unsupported::by("cutlass", spec(), "Can't write WebM yet");
        assert_eq!(refused.spec, spec());
        assert_eq!(
            refused.refusals,
            [refusal("cutlass", "Can't write WebM yet")]
        );
        assert_eq!(refused.forced.as_deref(), Some("cutlass"));
        assert_eq!(refused.backends, ["cutlass"]);
        assert_eq!(refused.unknown_backend(), None);
        assert_eq!(
            MediaError::from(refused).to_string(),
            "the cutlass backend can't merge VP9 + Opus into WebM: Can't write WebM yet"
        );
    }

    #[test]
    fn a_router_without_backends_says_so() {
        let empty = Unsupported {
            backends: vec![],
            ..unsupported(vec![], None)
        };
        assert_eq!(
            empty.to_string(),
            "can't merge VP9 + Opus into WebM: no media backend is set up"
        );
    }

    #[test]
    fn one_refusal_without_force_reads_like_the_list() {
        let one = unsupported(vec![refusal("cutlass", "no")], None);
        assert_eq!(
            one.to_string(),
            "nothing here can merge VP9 + Opus into WebM (cutlass: no)"
        );
    }

    #[test]
    fn messages() {
        let missing = MediaError::InputMissing {
            path: "/dl/v.mp4".into(),
        };
        assert_eq!(
            missing.to_string(),
            "a file to work on is missing: /dl/v.mp4"
        );
        assert_eq!(
            MediaError::unreadable("/dl/v.mp4", "not an MP4 file").to_string(),
            "can't read /dl/v.mp4: not an MP4 file"
        );
        assert_eq!(
            MediaError::unfit("/dl/v.mp4", "its audio is MP3", vec![]).to_string(),
            "can't use /dl/v.mp4: its audio is MP3"
        );
        assert_eq!(
            MediaError::protected("/dl/v.mp4", "encv").to_string(),
            "can't use /dl/v.mp4: it is protected (DRM, \"encv\"), and protected media \
             can't be copied"
        );
        assert_eq!(
            MediaError::backend("ffmpeg", "exit code 1").to_string(),
            "ffmpeg failed: exit code 1"
        );
        assert_eq!(MediaError::Cancelled.to_string(), "cancelled");
        let full = MediaError::io("/dl/out.mp4", io::Error::other("disk full"));
        assert_eq!(full.to_string(), "/dl/out.mp4: disk full");
        let wrapped = MediaError::from(unsupported(vec![refusal("cutlass", "no")], None));
        assert_eq!(
            wrapped.to_string(),
            "nothing here can merge VP9 + Opus into WebM (cutlass: no)"
        );
    }

    #[test]
    fn a_failure_to_read_an_input_says_whose_fault_it_is() {
        let v = Path::new("/dl/v.mp4");
        let gone = io::Error::from(io::ErrorKind::NotFound);
        assert!(matches!(
            MediaError::input(v, &gone),
            MediaError::InputMissing { path } if path == v
        ));
        let short = io::Error::new(io::ErrorKind::UnexpectedEof, "it ended");
        assert!(matches!(
            MediaError::input(v, &short),
            MediaError::InputUnreadable { path, reason } if path == v && reason == "it ended"
        ));
        // The system's trouble, not the file's. 24: too many open files.
        for system in [
            io::Error::new(io::ErrorKind::PermissionDenied, "permission denied"),
            io::Error::from_raw_os_error(24),
        ] {
            match MediaError::input(v, &system) {
                MediaError::Io { path, source } => {
                    assert_eq!(path, v);
                    assert_eq!(source.kind(), system.kind());
                    assert_eq!(source.raw_os_error(), system.raw_os_error());
                    assert_eq!(source.to_string(), system.to_string());
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn sources_and_paths() {
        let full = MediaError::io("/dl/out.mp4", io::Error::other("disk full"));
        assert_eq!(full.path(), Some(Path::new("/dl/out.mp4")));
        assert_eq!(
            full.source().map(ToString::to_string).as_deref(),
            Some("disk full")
        );
        assert!(MediaError::Cancelled.is_cancelled());
        assert!(!full.is_cancelled());
        assert_eq!(MediaError::Cancelled.path(), None);
        assert!(MediaError::Cancelled.source().is_none());
        assert!(
            MediaError::from(unsupported(vec![], None))
                .source()
                .is_some()
        );
    }
}
