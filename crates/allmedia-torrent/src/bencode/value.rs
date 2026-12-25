//! A decoded value, borrowing from the bytes it was read from.

use std::fmt;

/// One decoded value. It borrows from the input: nothing is copied.
///
/// Besides what the value means ([`kind`](Self::kind)), it remembers the
/// exact bytes it was decoded from ([`raw`](Self::raw)). A torrent's
/// info-hash is the SHA-1 of those bytes for its `info` dictionary, and
/// encoding the dictionary again would not give the same bytes when the file
/// was not written canonically.
///
/// Two values are equal when their bytes are equal.
#[derive(Clone)]
pub struct Value<'a> {
    pub(super) raw: &'a [u8],
    pub(super) kind: Kind<'a>,
}

/// What a [`Value`] holds.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Kind<'a> {
    /// An integer: `i42e`.
    Int(i64),
    /// A byte string: `4:spam`. Often text, but any bytes are allowed.
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    /// The exact bytes this value was decoded from, from its first byte to
    /// its last.
    pub fn raw(&self) -> &'a [u8] {
        self.raw
    }

    /// What the value holds.
    pub fn kind(&self) -> &Kind<'a> {
        &self.kind
    }

    /// The number, if this is an integer.
    pub fn as_int(&self) -> Option<i64> {
        match self.kind {
            Kind::Int(number) => Some(number),
            _ => None,
        }
    }

    /// The bytes, if this is a byte string.
    pub fn as_bytes(&self) -> Option<&'a [u8]> {
        match self.kind {
            Kind::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// The text, if this is a byte string holding valid UTF-8.
    pub fn as_str(&self) -> Option<&'a str> {
        self.as_bytes()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
    }
}

impl PartialEq for Value<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for Value<'_> {}

impl fmt::Debug for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Int(number) => write!(f, "{number}"),
            Kind::Bytes(bytes) => write!(f, "\"{}\"", bytes.escape_ascii()),
        }
    }
}
