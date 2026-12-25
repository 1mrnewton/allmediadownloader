//! What can be wrong with bencoded bytes.

use std::fmt;

/// Bytes that are not valid bencode: what is wrong and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    offset: usize,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// What is wrong.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// Where it is wrong: a byte offset into the input.
    ///
    /// For an integer or a length it is the start of the number, for
    /// [`ErrorKind::DuplicateKey`] the start of the dictionary.
    pub fn offset(&self) -> usize {
        self.offset
    }
}

/// The ways bencoded bytes can be wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The input stops in the middle of a value, or is empty.
    UnexpectedEnd,
    /// A byte that cannot stand where it stands.
    UnexpectedByte(u8),
    /// An integer with no digits: `ie` or `i-e`.
    EmptyInteger,
    /// A number with a leading zero: `i03e`, or a length such as `03:`.
    LeadingZero,
    /// `i-0e`.
    NegativeZero,
    /// An integer that does not fit in 64 bits, signed.
    IntegerOverflow,
    /// A byte string that claims more bytes than the input has left.
    StringPastEnd,
    /// A dictionary key that is not a byte string.
    KeyNotString,
    /// The same key twice in one dictionary.
    DuplicateKey,
    /// Lists and dictionaries nested deeper than
    /// [`MAX_DEPTH`](super::MAX_DEPTH).
    TooDeep,
    /// More bytes after the end of the value.
    TrailingBytes,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            ErrorKind::UnexpectedEnd => f.write_str("the data ends in the middle of a value")?,
            ErrorKind::UnexpectedByte(byte) => {
                write!(f, "unexpected byte {:?}", char::from(byte))?;
            }
            ErrorKind::EmptyInteger => f.write_str("an integer has no digits")?,
            ErrorKind::LeadingZero => f.write_str("a number has a leading zero")?,
            ErrorKind::NegativeZero => f.write_str("an integer is written as -0")?,
            ErrorKind::IntegerOverflow => f.write_str("an integer does not fit in 64 bits")?,
            ErrorKind::StringPastEnd => f.write_str("a string is longer than the data left")?,
            ErrorKind::KeyNotString => f.write_str("a dictionary key is not a string")?,
            ErrorKind::DuplicateKey => f.write_str("a dictionary has the same key twice")?,
            ErrorKind::TooDeep => write!(
                f,
                "lists and dictionaries are nested deeper than {}",
                super::MAX_DEPTH
            )?,
            ErrorKind::TrailingBytes => f.write_str("there are bytes after the value")?,
        }
        write!(f, " (bencode, at byte {})", self.offset)
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_says_what_and_where() {
        let error = Error::new(ErrorKind::UnexpectedByte(b'x'), 7);
        assert_eq!(
            error.to_string(),
            "unexpected byte 'x' (bencode, at byte 7)"
        );
        assert_eq!(error.kind(), ErrorKind::UnexpectedByte(b'x'));
        assert_eq!(error.offset(), 7);
        let error = Error::new(ErrorKind::TooDeep, 100);
        assert!(error.to_string().contains("deeper than 100"));
    }
}
