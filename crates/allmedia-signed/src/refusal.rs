use std::{error::Error, fmt};

use crate::{KeyId, MAX_LEN};

/// Why a file was not accepted. Nothing of its payload was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// There is no key to check it with.
    NoKeys,
    /// It is longer than [`MAX_LEN`].
    TooLarge,
    /// It does not begin like a signed file. Perhaps it is an error page.
    NotSigned,
    /// It has a layout this version of the crate does not know.
    UnknownVersion(u8),
    /// It ends too early.
    CutShort,
    /// It goes on after its end.
    TrailingBytes,
    /// None of the keys given has this id.
    UnknownKey(KeyId),
    /// It is not what the key's owner signed.
    BadSignature,
    /// It is properly signed, for another purpose.
    WrongKind { found: String },
    /// It is properly signed, but older than one that was seen before.
    OldSerial { serial: u64, min: u64 },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoKeys => f.write_str("there is no public key to check the file with"),
            Self::TooLarge => write!(f, "the file is larger than {MAX_LEN} bytes"),
            Self::NotSigned => f.write_str("this is not a signed file"),
            Self::UnknownVersion(version) => {
                write!(f, "the file has the unknown layout {version}")
            }
            Self::CutShort => f.write_str("the file is not complete"),
            Self::TrailingBytes => f.write_str("the file goes on after its end"),
            Self::UnknownKey(id) => write!(f, "the file is signed with the unknown key {id}"),
            Self::BadSignature => f.write_str("the signature of the file is wrong"),
            Self::WrongKind { found } => {
                write!(
                    f,
                    "the file is for something else: {}",
                    found.escape_debug()
                )
            }
            Self::OldSerial { serial, min } => write!(
                f,
                "the file is out of date: it is number {serial}, and number {min} is known"
            ),
        }
    }
}

impl Error for Refusal {}
