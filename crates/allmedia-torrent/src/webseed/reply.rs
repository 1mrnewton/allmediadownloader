//! What a server answers.

use std::fmt;

use super::Part;

/// What the head of an HTTP reply says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reply<'a> {
    /// The number of the status.
    pub status: u16,
    /// `Content-Range`, if there is one.
    pub content_range: Option<&'a str>,
    /// `Content-Length`, if there is one.
    pub content_length: Option<u64>,
    /// `Content-Encoding`, if there is one.
    pub content_encoding: Option<&'a str>,
}

impl Reply<'_> {
    /// Looks at whether this is the head of a reply that brings exactly the
    /// bytes of `part`.
    pub fn check(&self, part: &Part) -> Result<(), Fault> {
        let whole = part.length;
        let is_coded = self
            .content_encoding
            .is_some_and(|coding| !coding.eq_ignore_ascii_case("identity"));
        match self.status {
            200 | 206 if is_coded => Err(Fault::NoRanges),
            206 => {
                let range = self.content_range.and_then(ContentRange::read);
                let range = range.ok_or(Fault::NoRanges)?;
                if range.total.is_some_and(|total| total != whole) {
                    Err(Fault::OtherSize)
                } else if range.first != part.range.start
                    || range.last.checked_add(1) != Some(part.range.end)
                {
                    Err(Fault::NoRanges)
                } else {
                    Ok(())
                }
            }
            200 if self.content_length.is_some_and(|length| length != whole) => {
                Err(Fault::OtherSize)
            }
            200 if part.range == (0..whole) => Ok(()),
            200 => Err(Fault::NoRanges),
            // The file ends before the range begins.
            416 => Err(Fault::OtherSize),
            408 | 425 | 429 | 500..=599 => Err(Fault::Busy(self.status)),
            _ => Err(Fault::Refused(self.status)),
        }
    }
}

/// `bytes 0-499/1234`.
struct ContentRange {
    first: u64,
    last: u64,
    /// `None` for `*`: the server does not know.
    total: Option<u64>,
}

impl ContentRange {
    fn read(text: &str) -> Option<Self> {
        let (unit, rest) = text.trim().split_once(' ')?;
        let (range, total) = rest.split_once('/')?;
        let (first, last) = range.split_once('-')?;
        let total = match total.trim() {
            "*" => None,
            total => Some(total.parse().ok()?),
        };
        unit.eq_ignore_ascii_case("bytes").then_some(Self {
            first: first.trim().parse().ok()?,
            last: last.trim().parse().ok()?,
            total,
        })
    }
}

/// What is wrong with a web seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Fault {
    /// The file is not there, or not for us: a status such as 404 or 403.
    Refused(u16),
    /// It has a file of another size, so it is another file.
    OtherSize,
    /// It does not send the part of a file that it is asked for.
    NoRanges,
    /// It leads to somewhere that is no use: to another kind of address, or
    /// from one to the next without an end.
    BadRedirect,
    /// It is in a private network or on this machine, and the torrent has no
    /// business there.
    NotAllowed,
    /// It sent a piece that is not the one of the torrent.
    BadPiece,
    /// It has too much to do or is out of order: a status such as 429 or 503.
    Busy(u16),
    /// It has stopped in the middle.
    Cut,
    /// Nothing came for a long time.
    Silent,
    /// It sends next to nothing while somebody else has nothing to do.
    Slow,
    /// There is no connection to it.
    Unreachable,
}

impl Fault {
    /// True if it makes no sense to ask again. Of
    /// [bad pieces](Self::BadPiece) there may be a few.
    pub fn is_final(self) -> bool {
        match self {
            Self::Refused(_)
            | Self::OtherSize
            | Self::NoRanges
            | Self::BadRedirect
            | Self::NotAllowed => true,
            Self::BadPiece
            | Self::Busy(_)
            | Self::Cut
            | Self::Silent
            | Self::Slow
            | Self::Unreachable => false,
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(status) => write!(f, "the server refuses the file (HTTP {status})"),
            Self::OtherSize => f.write_str("the server has a file of another size"),
            Self::NoRanges => f.write_str("the server does not send parts of files"),
            Self::BadRedirect => f.write_str("the server leads to an address that is no use"),
            Self::NotAllowed => f.write_str("the address is in a private network"),
            Self::BadPiece => f.write_str("the server has sent a bad piece"),
            Self::Busy(status) => write!(f, "the server is busy (HTTP {status})"),
            Self::Cut => f.write_str("the server has stopped in the middle of a file"),
            Self::Silent => f.write_str("the server does not answer"),
            Self::Slow => f.write_str("the server is much slower than others"),
            Self::Unreachable => f.write_str("the server cannot be reached"),
        }
    }
}

impl std::error::Error for Fault {}

#[cfg(test)]
mod tests {
    use super::*;

    const PART: Part = Part {
        file: 0,
        range: 100..200,
        length: 1000,
    };

    fn partial(range: &str) -> Result<(), Fault> {
        let reply = Reply {
            status: 206,
            content_range: Some(range),
            content_length: Some(100),
            ..Reply::default()
        };
        reply.check(&PART)
    }

    #[test]
    fn a_part_has_to_be_the_one_that_was_asked_for() {
        assert_eq!(partial("bytes 100-199/1000"), Ok(()));
        assert_eq!(partial("Bytes 100-199/*"), Ok(()));
        for other in ["bytes 100-199/999", "bytes 100-199/1001"] {
            assert_eq!(partial(other), Err(Fault::OtherSize), "{other}");
        }
        for wrong in [
            "bytes 0-99/1000",
            "bytes 100-198/1000",
            "bytes 100-18446744073709551615/1000",
            "bytes */1000",
            "lines 100-199/1000",
            "bytes 100-199",
            "",
        ] {
            assert_eq!(partial(wrong), Err(Fault::NoRanges), "{wrong}");
        }
        let reply = Reply {
            status: 206,
            ..Reply::default()
        };
        assert_eq!(reply.check(&PART), Err(Fault::NoRanges));
    }

    #[test]
    fn a_whole_file_counts_only_if_it_was_asked_for() {
        let reply = |content_length| Reply {
            status: 200,
            content_length,
            ..Reply::default()
        };
        assert_eq!(reply(Some(1000)).check(&PART), Err(Fault::NoRanges));
        // It says nothing about the file if it is a page about an error.
        assert_eq!(reply(Some(10)).check(&PART), Err(Fault::OtherSize));
        let whole = Part {
            range: 0..1000,
            ..PART
        };
        assert_eq!(reply(Some(1000)).check(&whole), Ok(()));
        assert_eq!(reply(None).check(&whole), Ok(()));
        assert_eq!(reply(Some(1001)).check(&whole), Err(Fault::OtherSize));
        let coded = Reply {
            content_encoding: Some("gzip"),
            ..reply(None)
        };
        assert_eq!(coded.check(&whole), Err(Fault::NoRanges));
    }

    #[test]
    fn some_refusals_are_for_good_and_some_for_now() {
        let fault = |status| {
            let reply = Reply {
                status,
                ..Reply::default()
            };
            reply.check(&PART).expect_err("no part")
        };
        for status in [204, 304, 400, 401, 403, 404, 410, 451] {
            assert_eq!(fault(status), Fault::Refused(status));
            assert!(fault(status).is_final());
        }
        for status in [408, 425, 429, 500, 503] {
            assert_eq!(fault(status), Fault::Busy(status));
            assert!(!fault(status).is_final());
        }
        assert_eq!(fault(416), Fault::OtherSize);
    }
}
