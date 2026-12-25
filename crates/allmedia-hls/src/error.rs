//! Why a playlist was refused.

use std::fmt;

/// Why a playlist was refused.
///
/// Line numbers start at 1 and count every line of the text, blank ones
/// included.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HlsError {
    /// The first line that is not blank is not `#EXTM3U`, so this is not a
    /// playlist. A web page or an error body served in a playlist's place
    /// ends here.
    MissingHeader,
    /// There is a header but no tag that says what kind of playlist this is.
    Empty,
    /// The playlist holds both master and media tags. `line` is the first tag
    /// of the second kind.
    MixedPlaylist {
        /// Line of the first tag that does not fit the playlist's kind.
        line: usize,
    },
    /// A tag the download depends on cannot be read.
    InvalidTag {
        /// Line of the tag.
        line: usize,
        /// Name of the tag, without the leading `#`.
        tag: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A link stands where none is expected: no `EXTINF` or
    /// `EXT-X-STREAM-INF` comes before it.
    UnexpectedUri {
        /// Line of the link.
        line: usize,
    },
    /// A tag that announces a link is not followed by one.
    MissingUri {
        /// Line of the tag.
        line: usize,
        /// Name of the tag, without the leading `#`.
        tag: &'static str,
    },
    /// A link cannot be resolved against the playlist's URL.
    InvalidUri {
        /// Line of the link, or of the tag that carries it.
        line: usize,
    },
    /// A media playlist has more segments than [`Limits::max_segments`].
    ///
    /// [`Limits::max_segments`]: crate::Limits::max_segments
    TooManySegments {
        /// The limit that was passed.
        limit: usize,
    },
    /// A master playlist has more entries than [`Limits::max_entries`].
    ///
    /// [`Limits::max_entries`]: crate::Limits::max_entries
    TooManyEntries {
        /// The limit that was passed.
        limit: usize,
    },
}

impl fmt::Display for HlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHeader => {
                f.write_str("not an HLS playlist: it does not start with #EXTM3U")
            }
            Self::Empty => f.write_str("the playlist has a header and nothing else"),
            Self::MixedPlaylist { line } => {
                write!(f, "line {line}: master and media tags in one playlist")
            }
            Self::InvalidTag { line, tag, reason } => write!(f, "line {line}: {tag}: {reason}"),
            Self::UnexpectedUri { line } => {
                write!(f, "line {line}: a link with no tag that introduces it")
            }
            Self::MissingUri { line, tag } => {
                write!(f, "line {line}: {tag} is not followed by a link")
            }
            Self::InvalidUri { line } => write!(f, "line {line}: the link cannot be resolved"),
            Self::TooManySegments { limit } => {
                write!(f, "the playlist has more than {limit} segments")
            }
            Self::TooManyEntries { limit } => {
                write!(f, "the master playlist has more than {limit} entries")
            }
        }
    }
}

impl std::error::Error for HlsError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_line_and_the_tag() {
        let error = HlsError::InvalidTag {
            line: 7,
            tag: "EXTINF",
            reason: "the duration is not a number",
        };
        assert_eq!(
            error.to_string(),
            "line 7: EXTINF: the duration is not a number"
        );
        assert_eq!(
            HlsError::MissingUri {
                line: 3,
                tag: "EXT-X-STREAM-INF"
            }
            .to_string(),
            "line 3: EXT-X-STREAM-INF is not followed by a link"
        );
    }

    #[test]
    fn is_a_std_error() {
        let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(HlsError::MissingHeader);
        assert!(boxed.to_string().contains("#EXTM3U"));
    }
}
