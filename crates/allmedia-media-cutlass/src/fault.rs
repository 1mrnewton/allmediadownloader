//! Cutlass's errors in this pipeline's terms.
//!
//! Nothing of Cutlass leaves the crate, its error type included. An input
//! that is damaged becomes [`MediaError::InputUnreadable`], and one that is
//! only not read here [`MediaError::InputUnfit`], both with the reason in
//! plain words. A failure of the file system, also to read an input, becomes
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
    let path = path.to_owned();
    let reason = why_unreadable(error, pieces.len());
    if is_damage(error) || *error == Error::NotThisFamily && !is_other_media(pieces, start) {
        MediaError::unreadable(path, reason)
    } else {
        MediaError::unfit(path, reason, Vec::new())
    }
}

/// Whether the error shows that a file is not what it was when it was made.
/// The others are about what Cutlass does not read.
fn is_damage(error: &Error) -> bool {
    matches!(
        error,
        Error::Truncated { .. }
            | Error::HostileSize { .. }
            | Error::SampleExtendsPastMedia { .. }
            | Error::Nesting { .. }
            | Error::Missing { .. }
            | Error::Incomplete
            | Error::Io { .. }
    )
}

/// Whether the file that starts at `at` is media of a kind that is not read
/// here and that another tool may take. Anything else is no media at all: a
/// server's error message, a page to sign in on, zeros, noise, or nothing.
pub(crate) fn is_other_media(pieces: &mut Pieces<'_>, at: u64) -> bool {
    let len = pieces.len().saturating_sub(at);
    let mut head = vec![0; usize::try_from(len.min(1024)).unwrap_or(0)];
    pieces.peek(at, &mut head).is_ok() && (is_known(&head) || starts_with_a_box(&head, len))
}

/// Whether media in another container starts like this.
fn is_known(head: &[u8]) -> bool {
    /// A packet of MPEG-TS, and one with the time in front of it.
    const PACKETS: [(usize, usize); 2] = [(0, 188), (4, 192)];
    const STARTS: [&[u8]; 9] = [
        // Matroska and WebM.
        b"\x1a\x45\xdf\xa3",
        b"OggS",
        // Sound with a tag in front of it, most often MP3 or AAC.
        b"ID3",
        b"fLaC",
        b"FLV\x01",
        // AVI and WAV.
        b"RIFF",
        b"#!AMR",
        // Windows Media.
        b"\x30\x26\xb2\x75\x8e\x66\xcf\x11",
        // MPEG program streams.
        b"\0\0\x01\xba",
    ];
    STARTS.iter().any(|start| head.starts_with(start))
        || PACKETS.iter().any(|(first, size)| {
            let mut packets = head.iter().skip(*first).step_by(*size);
            // One of them alone could be a letter.
            head.len() > first + size && packets.all(|sync| *sync == 0x47)
        })
        || is_sound_frame(head)
}

/// Whether a frame of raw AAC or MP3 starts like this.
fn is_sound_frame(head: &[u8]) -> bool {
    let [0xff, second, third, ..] = head else {
        return false;
    };
    let aac = second & 0xf6 == 0xf0 && (third >> 2) & 0xf <= 12;
    let mp3 = second & 0xe0 == 0xe0
        // No such version, layer, bit rate or sample rate.
        && second & 0x18 != 0x08
        && second & 0x06 != 0
        && third & 0xf0 != 0xf0
        && third & 0x0c != 0x0c;
    aac || mp3
}

/// Whether a box that fits in a file of `len` bytes starts like this. Some
/// tools look for MP4 behind one that nobody knows.
fn starts_with_a_box(head: &[u8], len: u64) -> bool {
    let Some([a, b, c, d, name @ ..]) = head.first_chunk::<8>() else {
        return false;
    };
    let size = u64::from(u32::from_be_bytes([*a, *b, *c, *d]));
    (8..=len).contains(&size) && name.iter().all(|byte| (b' '..=b'~').contains(byte))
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
    fn what_is_not_read_here_is_not_called_damaged() {
        for damage in [
            Error::Truncated { at: 9, needed: 99 },
            Error::HostileSize { at: 8, claimed: 4 },
            Error::Missing { what: "moov" },
        ] {
            assert!(is_damage(&damage), "{damage}");
        }
        for other in [
            Error::NotThisFamily,
            Error::UnsupportedBrand { major: *b"qt  " },
            Error::Unsupported { what: "something" },
            Error::ExternalReference,
            Error::Limit {
                what: "tracks",
                value: 5000,
            },
        ] {
            assert!(!is_damage(&other), "{other}");
        }
    }

    #[test]
    fn other_media_is_told_from_what_is_none() {
        let mut packets = vec![0xff; 1024];
        packets
            .iter_mut()
            .step_by(188)
            .for_each(|sync| *sync = 0x47);
        for media in [
            b"\x1a\x45\xdf\xa3\x01\0\0\0",
            b"OggS\0\x02\0\0",
            b"ID3\x04\0\0\0\0",
            // Raw AAC and MP3.
            b"\xff\xf1\x50\x80\x02\x1f\xfc\0",
            b"\xff\xfb\x90\x64\0\0\0\0",
            b"RIFF\0\0\0\0",
            &packets,
        ] as [&[u8]; 7]
        {
            assert!(is_known(media), "{:x?}", &media[..8]);
        }
        for none in [
            &[0; 1024][..],
            &[0xff; 1024],
            b"Not found",
            b"G and more",
            b"",
        ] {
            assert!(!is_known(none), "{none:x?}");
        }
        assert!(starts_with_a_box(b"\0\0\0\x10junk", 16));
        assert!(!starts_with_a_box(b"\0\0\0\x10junk", 15));
        assert!(!starts_with_a_box(&[0; 20], 20));
        assert!(!starts_with_a_box(b"Sorry, gone", 2000));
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
