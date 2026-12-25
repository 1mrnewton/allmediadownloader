//! Cutlass's errors in this pipeline's terms.
//!
//! Nothing of Cutlass leaves the crate, its error type included. An input
//! that is damaged becomes [`MediaError::InputUnreadable`] with the reason in
//! plain words, a failure of the file system, also to read an input, becomes
//! [`MediaError::Io`] with the system's own error, and what is left is the
//! backend's failure with Cutlass's message kept whole for a bug report.

use std::path::Path;

use allmedia_media::MediaError;
use cutlass_isobmff::Error;

use crate::{
    NAME,
    files::{Pieces, WriteFault},
    job::Control,
};

/// The error for a failure to open or read an input. `reading` is the number
/// of the file that was read when it came up.
pub(crate) fn read_failed(
    pieces: &mut Pieces<'_>,
    control: &Control,
    reading: usize,
    error: &Error,
) -> MediaError {
    if control.stopped() {
        return MediaError::Cancelled;
    }
    if let Some((path, system)) = pieces.take_fault() {
        return MediaError::input(path, &system);
    }
    // Inside a box the reader counts from the start of that box, so a place
    // before the file it was in is no place in the input.
    let start = pieces.range(reading).start;
    let path = position(error)
        .filter(|at| *at >= start)
        .and_then(|at| pieces.path_at(at))
        .or_else(|| pieces.path(reading))
        .unwrap_or(Path::new(""));
    MediaError::unreadable(path, why_unreadable(error, pieces.len()))
}

/// The error for a failure to write the output.
pub(crate) fn write_failed(
    fault: &WriteFault,
    out: &Path,
    control: &Control,
    error: &Error,
) -> MediaError {
    if control.stopped() {
        return MediaError::Cancelled;
    }
    match fault.borrow_mut().take() {
        Some(system) => MediaError::io(out, system),
        None => MediaError::backend(NAME, error.to_string()),
    }
}

/// Where in the input the error is, when it says.
fn position(error: &Error) -> Option<u64> {
    match error {
        Error::Truncated { at, .. } | Error::HostileSize { at, .. } | Error::Io { at, .. } => {
            Some(*at)
        }
        Error::SampleExtendsPastMedia { offset, .. } => Some(*offset),
        _ => None,
    }
}

/// Why an input could not be read, for the user. `len` is the input's
/// length, which tells a file that is cut short from one that is damaged.
fn why_unreadable(error: &Error, len: u64) -> String {
    match error {
        Error::NotThisFamily => "it is not an MP4 file".into(),
        Error::Truncated { needed, .. } if *needed > len => {
            format!("it is cut short: it ends after {len} bytes and should have at least {needed}")
        }
        Error::Truncated { at, .. } => format!("it is damaged near byte {at}"),
        // A part that would end after the file does: the usual sign of a
        // download that stopped early.
        Error::HostileSize { at, claimed } if at.saturating_add(*claimed) > len => format!(
            "it is cut short: it ends after {len} bytes, inside a part of {claimed} bytes that starts at byte {at}"
        ),
        Error::HostileSize { at, claimed } => {
            format!("it is damaged: a size of {claimed} bytes at byte {at} does not fit")
        }
        Error::SampleExtendsPastMedia { offset, size } => format!(
            "it is cut short or damaged: {size} bytes of media are expected at byte {offset}"
        ),
        Error::Nesting { depth } => format!("it is damaged: boxes are nested {depth} deep"),
        Error::Limit { what, value } => {
            format!("it is larger than this reader takes ({what}: {value})")
        }
        Error::UnsupportedBrand { major } => format!(
            "it is a kind of MP4 file that is not read (brand \"{}\")",
            String::from_utf8_lossy(major).trim_end()
        ),
        Error::Unsupported { what } => format!("it uses something that is not read: {what}"),
        Error::Missing { what: "moov" } => {
            "it has no index (no \"moov\" box), so it is not a whole MP4 file".into()
        }
        Error::Missing { what } => format!("it is incomplete: no {what}"),
        Error::ExternalReference => "its media is kept in another file".into(),
        Error::Incomplete => "its index was never finished".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_are_in_plain_words() {
        let why = |error: Error| why_unreadable(&error, 1000);
        assert_eq!(why(Error::NotThisFamily), "it is not an MP4 file");
        assert_eq!(
            why(Error::Truncated {
                at: 900,
                needed: 1500
            }),
            "it is cut short: it ends after 1000 bytes and should have at least 1500"
        );
        assert_eq!(
            why(Error::Truncated {
                at: 400,
                needed: 408
            }),
            "it is damaged near byte 400"
        );
        assert_eq!(
            why(Error::HostileSize {
                at: 8,
                claimed: 4_000_000
            }),
            "it is cut short: it ends after 1000 bytes, inside a part of 4000000 bytes that starts at byte 8"
        );
        assert_eq!(
            why(Error::HostileSize { at: 8, claimed: 4 }),
            "it is damaged: a size of 4 bytes at byte 8 does not fit"
        );
        assert_eq!(
            why(Error::SampleExtendsPastMedia {
                offset: 990,
                size: 64
            }),
            "it is cut short or damaged: 64 bytes of media are expected at byte 990"
        );
        assert_eq!(
            why(Error::UnsupportedBrand { major: *b"qt  " }),
            "it is a kind of MP4 file that is not read (brand \"qt\")"
        );
        assert_eq!(
            why(Error::Missing { what: "moov" }),
            "it has no index (no \"moov\" box), so it is not a whole MP4 file"
        );
        assert_eq!(
            why(Error::Missing { what: "stsd" }),
            "it is incomplete: no stsd"
        );
        assert_eq!(
            why(Error::ExternalReference),
            "its media is kept in another file"
        );
        assert_eq!(
            why(Error::Unsupported {
                what: "sidx reference to another index"
            }),
            "it uses something that is not read: sidx reference to another index"
        );
    }

    #[test]
    fn an_error_says_where_it_is_when_it_knows() {
        assert_eq!(position(&Error::Truncated { at: 7, needed: 9 }), Some(7));
        assert_eq!(
            position(&Error::SampleExtendsPastMedia {
                offset: 12,
                size: 1
            }),
            Some(12)
        );
        assert_eq!(position(&Error::NotThisFamily), None);
    }
}
