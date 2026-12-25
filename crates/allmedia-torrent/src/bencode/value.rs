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
    /// A list: `l4:spam4:eggse`.
    List(Vec<Value<'a>>),
    /// A dictionary: `d3:cow3:mooe`.
    Dict(Dict<'a>),
}

/// A decoded dictionary: byte-string keys and their values, in the order the
/// input had them.
///
/// BEP 3 wants keys sorted, but files with unsorted keys exist and other
/// clients read them, so the decoder accepts any order (and the raw bytes
/// keep it, which is what the info-hash needs). [`is_sorted`](Self::is_sorted)
/// tells the two apart. A key that appears twice is never accepted: two
/// readers could pick different values for it.
#[derive(Clone)]
pub struct Dict<'a> {
    pub(super) entries: Vec<(&'a [u8], Value<'a>)>,
    pub(super) sorted: bool,
}

impl<'a> Dict<'a> {
    /// The value stored under `key`.
    pub fn get(&self, key: impl AsRef<[u8]>) -> Option<&Value<'a>> {
        let key = key.as_ref();
        let index = if self.sorted {
            self.entries
                .binary_search_by(|(candidate, _)| (*candidate).cmp(key))
                .ok()?
        } else {
            self.entries
                .iter()
                .position(|(candidate, _)| *candidate == key)?
        };
        self.entries.get(index).map(|(_, value)| value)
    }

    /// Keys and values in the order the input had them.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&'a [u8], &Value<'a>)> {
        self.entries.iter().map(|(key, value)| (*key, value))
    }

    /// How many keys there are.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when there are no keys.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True when the keys were in ascending byte order, as BEP 3 asks.
    pub fn is_sorted(&self) -> bool {
        self.sorted
    }
}

impl fmt::Debug for Dict<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(
                self.entries
                    .iter()
                    .map(|(key, value)| (DebugBytes(key), value)),
            )
            .finish()
    }
}

/// Bytes shown as a quoted string with escapes.
struct DebugBytes<'a>(&'a [u8]);

impl fmt::Debug for DebugBytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}\"", self.0.escape_ascii())
    }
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

    /// The items, if this is a list.
    pub fn as_list(&self) -> Option<&[Value<'a>]> {
        match &self.kind {
            Kind::List(items) => Some(items),
            _ => None,
        }
    }

    /// The dictionary, if this is one.
    pub fn as_dict(&self) -> Option<&Dict<'a>> {
        match &self.kind {
            Kind::Dict(dict) => Some(dict),
            _ => None,
        }
    }

    /// The value under `key`, if this is a dictionary that has the key.
    pub fn get(&self, key: impl AsRef<[u8]>) -> Option<&Value<'a>> {
        self.as_dict()?.get(key)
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
            Kind::Bytes(bytes) => DebugBytes(bytes).fmt(f),
            Kind::List(items) => f.debug_list().entries(items).finish(),
            Kind::Dict(dict) => dict.fmt(f),
        }
    }
}
