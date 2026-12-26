//! Why a manifest or a segment index was refused.

use std::fmt;

use crate::{Limits, Protection};

/// Why a manifest was refused, or its segments cannot be listed.
///
/// Line numbers start at 1 and count every line of the text. An element is
/// named by the line its start tag begins on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DashError {
    /// The text has no `MPD` element at its root. A web page or an error
    /// body served in a manifest's place ends here.
    NotAManifest,
    /// The text is not well-formed XML.
    InvalidXml {
        /// Line of the mistake.
        line: usize,
        /// What is wrong there.
        reason: &'static str,
    },
    /// The text has a `DOCTYPE`. A manifest needs none, and one can define
    /// entities that grow without end.
    Doctype {
        /// Line of the declaration.
        line: usize,
    },
    /// The manifest has no `Period`.
    Empty,
    /// An element the download depends on cannot be read.
    InvalidElement {
        /// Line of the element.
        line: usize,
        /// Name of the element.
        element: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A link cannot be resolved against the address above it.
    InvalidUrl {
        /// Line of the element that carries the link.
        line: usize,
    },
    /// A link is longer than [`Limits::MAX_LINK_BYTES`].
    ///
    /// [`Limits::MAX_LINK_BYTES`]: crate::Limits::MAX_LINK_BYTES
    LinkTooLong {
        /// Line of the element that carries the link.
        line: usize,
    },
    /// The manifest's text, its links written out in full and whatever else
    /// is kept of it take more memory than [`Limits::max_resolved_bytes`].
    ///
    /// [`Limits::max_resolved_bytes`]: crate::Limits::max_resolved_bytes
    LinksTooLarge {
        /// The limit that was passed, in bytes.
        limit: u64,
    },
    /// An element is kept in another document (`xlink:href`), which this
    /// crate does not support. What it stands for would be missing.
    XlinkNotSupported {
        /// Line of the element.
        line: usize,
        /// Name of the element.
        element: &'static str,
    },
    /// How many segments there are cannot be told: they go on to the end of
    /// a period, and the manifest does not say when it ends. Usual for a
    /// live stream. Only [`Representation::segments`] says this; the
    /// manifest itself is read.
    ///
    /// [`Representation::segments`]: crate::Representation::segments
    UnknownEnd {
        /// Line of the element that describes the segments.
        line: usize,
    },
    /// A representation has more segments than [`Limits::max_segments`].
    ///
    /// [`Limits::max_segments`]: crate::Limits::max_segments
    TooManySegments {
        /// The limit that was passed.
        limit: usize,
    },
    /// The manifest has more periods, adaptation sets and representations
    /// than [`Limits::max_entries`].
    ///
    /// [`Limits::max_entries`]: crate::Limits::max_entries
    TooManyEntries {
        /// The limit that was passed.
        limit: usize,
    },
    /// The text has more elements than [`Limits::max_elements`].
    ///
    /// [`Limits::max_elements`]: crate::Limits::max_elements
    TooManyElements {
        /// The limit that was passed.
        limit: usize,
    },
    /// The elements of the text have more attributes, all together, than
    /// [`Limits::max_attributes`].
    ///
    /// [`Limits::max_attributes`]: crate::Limits::max_attributes
    TooManyAttributes {
        /// The limit that was passed.
        limit: usize,
    },
    /// Elements are nested deeper than [`Limits::max_depth`].
    ///
    /// [`Limits::max_depth`]: crate::Limits::max_depth
    TooDeep {
        /// The limit that was passed.
        limit: usize,
    },
    /// An element has an attribute longer than
    /// [`Limits::max_attribute_bytes`], or more attributes than
    /// [`Limits::MAX_ATTRIBUTES`].
    ///
    /// [`Limits::max_attribute_bytes`]: crate::Limits::max_attribute_bytes
    /// [`Limits::MAX_ATTRIBUTES`]: crate::Limits::MAX_ATTRIBUTES
    AttributesTooLarge {
        /// Line of the element.
        line: usize,
    },
    /// The name of an attribute, or the space around its `=`, is longer than
    /// [`Limits::MAX_NAME_BYTES`].
    ///
    /// [`Limits::MAX_NAME_BYTES`]: crate::Limits::MAX_NAME_BYTES
    NameTooLong {
        /// Line of the attribute.
        line: usize,
        /// Which of the two is too long.
        what: &'static str,
    },
}

impl fmt::Display for DashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAManifest => f.write_str("not a DASH manifest: it has no MPD element"),
            Self::InvalidXml { line, reason } => write!(f, "line {line}: {reason}"),
            Self::Doctype { line } => write!(f, "line {line}: a DOCTYPE is not accepted"),
            Self::Empty => f.write_str("the manifest has no period"),
            Self::InvalidElement {
                line,
                element,
                reason,
            } => write!(f, "line {line}: {element}: {reason}"),
            Self::InvalidUrl { line } => write!(f, "line {line}: the link cannot be resolved"),
            Self::LinkTooLong { line } => write!(f, "line {line}: the link is too long"),
            Self::LinksTooLarge { limit } => write!(
                f,
                "the manifest's text and links, written out in full, take more than {limit} bytes"
            ),
            Self::XlinkNotSupported { line, element } => write!(
                f,
                "line {line}: {element} is kept in another document (xlink), which is not supported"
            ),
            Self::UnknownEnd { line } => write!(
                f,
                "line {line}: the number of segments is not known, the period has no end"
            ),
            Self::TooManySegments { limit } => {
                write!(f, "a representation has more than {limit} segments")
            }
            Self::TooManyEntries { limit } => write!(
                f,
                "the manifest has more than {limit} periods, adaptation sets and representations"
            ),
            Self::TooManyElements { limit } => {
                write!(f, "the manifest has more than {limit} elements")
            }
            Self::TooManyAttributes { limit } => {
                write!(f, "the manifest has more than {limit} attributes")
            }
            Self::TooDeep { limit } => {
                write!(f, "the manifest nests elements more than {limit} deep")
            }
            Self::AttributesTooLarge { line } => {
                write!(
                    f,
                    "line {line}: an attribute is too long, or there are too many"
                )
            }
            Self::NameTooLong { line, what } => write!(
                f,
                "line {line}: {what} is longer than {} bytes",
                Limits::MAX_NAME_BYTES
            ),
        }
    }
}

impl std::error::Error for DashError {}

/// A manifest that was refused: why, and whether it is protected. See
/// [`parse_or_refusal`].
///
/// [`parse_or_refusal`]: crate::parse_or_refusal
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Refusal {
    /// Why it was refused.
    pub error: DashError,
    /// What the `ContentProtection` elements in it say, wherever they stand.
    /// Always clear when the XML was not read to its end: when it is broken,
    /// or past a limit.
    pub protection: Protection,
}

/// For a text that was not read to its end.
impl From<DashError> for Refusal {
    fn from(error: DashError) -> Self {
        Self {
            error,
            protection: Protection::Clear,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for Refusal {}

/// Why a segment index could not be used.
///
/// The media file itself is not at fault: it can still be fetched whole, as
/// [`Representation::segments`] lists it.
///
/// [`Representation::segments`]: crate::Representation::segments
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IndexError {
    /// There is no `sidx` box in the bytes.
    NotFound,
    /// The bytes are the index of a WebM file (`Cues`), not a `sidx` box.
    Webm,
    /// The bytes end before the box does.
    Truncated,
    /// The box contradicts itself.
    Invalid {
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The index points to further indexes instead of media.
    Nested,
    /// Neither the manifest nor the index says where the initialization
    /// section is.
    NoInitialization,
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("there is no segment index (sidx) in these bytes"),
            Self::Webm => f.write_str("this is a WebM index, not a segment index (sidx)"),
            Self::Truncated => f.write_str("the segment index is cut off"),
            Self::Invalid { reason } => write!(f, "the segment index is damaged: {reason}"),
            Self::Nested => f.write_str("the segment index points to further indexes"),
            Self::NoInitialization => {
                f.write_str("the place of the initialization section is not known")
            }
        }
    }
}

impl std::error::Error for IndexError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_line_and_the_element() {
        let error = DashError::InvalidElement {
            line: 7,
            element: "SegmentTemplate",
            reason: "timescale is 0",
        };
        assert_eq!(error.to_string(), "line 7: SegmentTemplate: timescale is 0");
        let error = DashError::XlinkNotSupported {
            line: 3,
            element: "Period",
        };
        assert!(error.to_string().starts_with("line 3: Period is kept"));
    }

    #[test]
    fn both_are_std_errors() {
        let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(DashError::NotAManifest);
        assert!(boxed.to_string().contains("MPD"));
        let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(IndexError::Truncated);
        assert!(boxed.to_string().contains("cut off"));
    }
}
