//! Why an assembly ended without a result.

use std::{
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
};

use allmedia_engine::EngineError;
use allmedia_media::{MediaError, Unsupported};
use allmedia_net::NetError;
use allmedia_stream::StreamError;
use tokio::task::JoinError;

use crate::PartId;

/// Why an assembly ended without a result. Pausing is not an error; see
/// [`Outcome::Paused`](crate::Outcome::Paused).
///
/// What was downloaded stays in the work folder, and
/// [`AssemblyControl::resume_record`](crate::AssemblyControl::resume_record)
/// says how far it is, so the next start carries on from there.
///
/// Messages and `Debug` output never show the query or the headers of a
/// link.
#[derive(Debug)]
#[non_exhaustive]
pub enum AssembleError {
    /// The assembly makes no sense as given. The text says why.
    Invalid(&'static str),
    /// No media backend takes an operation the assembly needs. Nothing was
    /// downloaded.
    Unsupported(Unsupported),
    /// There is a file at the destination, and
    /// [`AssemblyOptions::overwrite`](crate::AssemblyOptions::overwrite) is
    /// not set. The file is as it was. When it appeared while the parts were
    /// downloading, they are kept: start again with another destination.
    DestinationExists {
        /// The file.
        path: PathBuf,
    },
    /// Another assembly has the work folder, in this process or in another
    /// one, and did not leave it within a few seconds.
    Busy {
        /// The work folder.
        work: PathBuf,
    },
    /// The work folder holds files that no assembly put there. Nothing was
    /// changed.
    NotAWorkFolder {
        /// The folder.
        path: PathBuf,
    },
    /// A part could not be downloaded. The others were stopped.
    Part {
        /// Which part.
        part: PartId,
        /// Why, as the part's own downloader says it.
        cause: Box<PartError>,
    },
    /// The parts are complete, and the media operation failed. They are
    /// kept. When every backend that could be asked calls a part damaged
    /// ([`MediaError::InputUnreadable`]), starting again ends the same
    /// way: only [`discard`](crate::discard) brings the part anew.
    ///
    /// The message names the part. The cause names its file in the work
    /// folder, which is for a log and tells a user nothing.
    Finish {
        /// Which part it is about, when it is about one.
        part: Option<PartId>,
        /// The media backend's error.
        cause: Box<MediaError>,
    },
    /// The parts are complete, and the sound of one is an MP3 that is not the
    /// same from its start to its end. None of the backends that were asked
    /// takes one like that, though there are tools that do. Starting again with
    /// such a backend makes the file of the parts that are there.
    Changes {
        /// Which part it is.
        part: PartId,
        /// What is not the same.
        change: SoundChange,
    },
    /// The parts are complete, and nothing says for certain which sound goes
    /// with which picture: the stream has several periods, and the times in
    /// it don't go on from one to the next. Better no file than one that is
    /// out of step. Starting again ends the same way.
    OutOfStep {
        /// The part whose times can't be told.
        part: PartId,
    },
    /// The work folder or the destination could not be read or written.
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What the system said.
        source: io::Error,
    },
    /// The task that ran the assembly panicked, or its runtime is gone. A
    /// part whose task panicked is [`PartError::Crashed`].
    Crashed(JoinError),
}

/// What an MP3 changes before its end, as the pieces of a stream can where an
/// advert or another show begins. Displays as what the sound does, such as
/// "changes from stereo to mono part-way".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SoundChange {
    /// How many samples there are in a second.
    Rate {
        /// At the start.
        from: u32,
        /// At the first change.
        to: u32,
    },
    /// How many channels there are.
    Layout {
        /// It goes from stereo to mono, and not the other way.
        to_mono: bool,
    },
}

impl fmt::Display for SoundChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let khz = |rate: u32| f64::from(rate) / 1000.0;
        match *self {
            Self::Rate { from, to } => write!(
                f,
                "changes its sampling rate from {} to {} kHz part-way",
                khz(from),
                khz(to)
            ),
            Self::Layout { to_mono: true } => f.write_str("changes from stereo to mono part-way"),
            Self::Layout { to_mono: false } => f.write_str("changes from mono to stereo part-way"),
        }
    }
}

/// Why a part could not be downloaded.
#[derive(Debug)]
#[non_exhaustive]
pub enum PartError {
    /// The accelerator's error, for a part that is a file.
    File(EngineError),
    /// The fetcher's error, for a part that is a stream.
    Stream(StreamError),
    /// The task that downloaded the part panicked.
    Crashed(JoinError),
}

impl PartError {
    /// The part's link has run out and there was no fresh one. Look the
    /// media up again and start with the new links and the same record.
    pub fn is_expired(&self) -> bool {
        match self {
            Self::File(EngineError::LinkExpired) => true,
            Self::File(EngineError::Net(error)) | Self::Stream(StreamError::Net(error)) => {
                NetError::is_link_expired(error)
            }
            Self::File(_) | Self::Crashed(_) => false,
            Self::Stream(error) => error.is_expired(),
        }
    }
}

impl AssembleError {
    /// The part the error is about, when it is about one.
    pub fn part(&self) -> Option<PartId> {
        match self {
            Self::Part { part, .. } | Self::OutOfStep { part } | Self::Changes { part, .. } => {
                Some(*part)
            }
            Self::Finish { part, .. } => *part,
            _ => None,
        }
    }

    /// See [`PartError::is_expired`].
    pub fn is_expired(&self) -> bool {
        matches!(self, Self::Part { cause, .. } if cause.is_expired())
    }

    pub(crate) fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}

impl fmt::Display for AssembleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "this can't be put together: {why}"),
            Self::Unsupported(unsupported) => unsupported.fmt(f),
            Self::DestinationExists { path } => {
                write!(f, "{}: there is a file already", path.display())
            }
            Self::Busy { work } => {
                write!(f, "{}: another download is using it", work.display())
            }
            Self::NotAWorkFolder { path } => {
                write!(f, "{}: the folder holds other files", path.display())
            }
            Self::Part { part, cause } => {
                write!(f, "the {} could not be downloaded: {cause}", part.role)
            }
            Self::Finish { part, cause } => {
                let why = match &**cause {
                    MediaError::InputUnreadable { reason, .. }
                    | MediaError::InputUnfit { reason, .. } => reason.clone(),
                    MediaError::Protected { .. } => "it is protected (DRM)".into(),
                    MediaError::InputMissing { .. } => "its file is gone".into(),
                    MediaError::Io { source, .. } => source.to_string(),
                    other => other.to_string(),
                };
                match part {
                    Some(part) => write!(f, "the {} can't be used: {why}", part.role),
                    None => write!(f, "the parts could not be put together: {why}"),
                }
            }
            Self::Changes { part, change } => write!(
                f,
                "the {} {change}, and nothing that is installed can copy that",
                part.role
            ),
            Self::OutOfStep { .. } => f.write_str(
                "this stream is made of several parts, and its picture and sound \
                 can't be kept together across them",
            ),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Crashed(_) => f.write_str("the download stopped unexpectedly"),
        }
    }
}

impl Error for AssembleError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unsupported(unsupported) => Some(unsupported),
            Self::Part { cause, .. } => Some(cause.as_ref()),
            Self::Finish { cause, .. } => Some(cause.as_ref()),
            Self::Io { source, .. } => Some(source),
            Self::Crashed(error) => Some(error),
            _ => None,
        }
    }
}

impl fmt::Display for PartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => error.fmt(f),
            Self::Stream(error) => error.fmt(f),
            // What a panic says is for a developer, and can hold anything.
            Self::Crashed(_) => f.write_str("the download stopped unexpectedly"),
        }
    }
}

impl Error for PartError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Stream(error) => Some(error),
            Self::Crashed(error) => Some(error),
        }
    }
}

impl From<Unsupported> for AssembleError {
    fn from(unsupported: Unsupported) -> Self {
        Self::Unsupported(unsupported)
    }
}

impl From<EngineError> for PartError {
    fn from(error: EngineError) -> Self {
        Self::File(error)
    }
}

impl From<StreamError> for PartError {
    fn from(error: StreamError) -> Self {
        Self::Stream(error)
    }
}

#[cfg(test)]
mod tests {
    use allmedia_net::{StatusCode, Url};

    use super::*;
    use crate::PartRole;

    fn status(code: u16) -> NetError {
        NetError::Status {
            status: StatusCode::from_u16(code).expect("a status"),
            url: Box::new(Url::parse("https://cdn.example/v.mp4?sig=s3cr3t").expect("a url")),
            retry_after: None,
        }
    }

    fn sound(cause: impl Into<PartError>) -> AssembleError {
        AssembleError::Part {
            part: PartId {
                index: 1,
                role: PartRole::Sound,
            },
            cause: Box::new(cause.into()),
        }
    }

    #[test]
    fn an_expired_link_can_be_told_from_other_failures() {
        for expired in [
            sound(EngineError::LinkExpired),
            sound(EngineError::Net(status(403))),
            sound(StreamError::Net(status(410))),
            sound(StreamError::Expired {
                piece: None,
                status: 403,
                answer: None,
            }),
        ] {
            assert!(expired.is_expired(), "{expired}");
        }
        for other in [
            sound(EngineError::Net(status(404))),
            sound(StreamError::Live),
            sound(StreamError::Drm {
                system: "FairPlay".into(),
            }),
            AssembleError::Invalid("no part"),
        ] {
            assert!(!other.is_expired(), "{other}");
        }
    }

    #[test]
    fn a_failed_finish_names_the_part_and_not_its_file() {
        let path = "/dl/.amd-7/part-1.media";
        let failed = |cause| AssembleError::Finish {
            part: Some(PartId {
                index: 1,
                role: PartRole::Sound,
            }),
            cause: Box::new(cause),
        };
        assert_eq!(
            failed(MediaError::unreadable(path, "it is cut short")).to_string(),
            "the sound can't be used: it is cut short"
        );
        let locked = io::Error::from(io::ErrorKind::PermissionDenied);
        for error in [
            failed(MediaError::unfit(path, "it is empty", Vec::new())),
            failed(MediaError::protected(path, "enca")),
            failed(MediaError::input(path, &locked)),
            AssembleError::Finish {
                part: None,
                cause: Box::new(MediaError::io("/dl/.amd-0.part", locked)),
            },
        ] {
            assert!(!error.to_string().contains(".amd"), "{error}");
            // A log can have it.
            let cause = error.source().expect("a cause").to_string();
            assert!(cause.contains("/dl/.amd"), "{cause}");
        }
    }

    #[test]
    fn a_failed_part_is_named_and_its_link_is_not_shown() {
        let error = sound(EngineError::Net(status(404)));
        assert_eq!(
            error.to_string(),
            "the sound could not be downloaded: \
             server returned 404 Not Found for https://cdn.example/v.mp4"
        );
        assert_eq!(error.part().map(|part| part.index), Some(1));
        assert!(!format!("{error:?}").contains("s3cr3t"));
        // The cause is kept, all the way down.
        let cause = error.source().and_then(Error::source).expect("a cause");
        assert!(cause.is::<EngineError>());
    }
}
