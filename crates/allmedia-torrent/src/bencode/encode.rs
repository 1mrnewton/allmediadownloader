//! The encoder, and the owned value it encodes.

use std::collections::BTreeMap;

use super::value::{Kind, Value};

/// A value to encode. It owns its data.
///
/// Dictionaries are maps ordered by key, so the encoding is always canonical:
/// keys sorted as raw bytes, each key once.
///
/// ```
/// use allmedia_torrent::bencode::Item;
///
/// let item = Item::dict([
///     ("spam", Item::list([Item::from("a"), Item::from("b")])),
///     ("cow", Item::from(3)),
/// ]);
/// assert_eq!(item.encode(), b"d3:cowi3e4:spaml1:a1:bee");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// An integer.
    Int(i64),
    /// A byte string.
    Bytes(Vec<u8>),
    /// A list.
    List(Vec<Item>),
    /// A dictionary.
    Dict(BTreeMap<Vec<u8>, Item>),
}

impl Item {
    /// A dictionary from keys and values. If a key comes twice, the later
    /// value replaces the earlier one.
    pub fn dict<K: Into<Vec<u8>>>(entries: impl IntoIterator<Item = (K, Item)>) -> Self {
        Self::Dict(
            entries
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        )
    }

    /// A list from items.
    pub fn list(items: impl IntoIterator<Item = Item>) -> Self {
        Self::List(items.into_iter().collect())
    }

    /// The bencoded bytes of this value.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    /// Appends the bencoded bytes of this value to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Self::Int(number) => {
                out.push(b'i');
                out.extend_from_slice(number.to_string().as_bytes());
                out.push(b'e');
            }
            Self::Bytes(bytes) => encode_bytes(bytes, out),
            Self::List(items) => {
                out.push(b'l');
                for item in items {
                    item.encode_into(out);
                }
                out.push(b'e');
            }
            Self::Dict(entries) => {
                out.push(b'd');
                for (key, value) in entries {
                    encode_bytes(key, out);
                    value.encode_into(out);
                }
                out.push(b'e');
            }
        }
    }
}

fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

/// The bencoded bytes of `item`. The same as [`Item::encode`].
pub fn encode(item: &Item) -> Vec<u8> {
    item.encode()
}

impl Value<'_> {
    /// A copy of this value that owns its data, to change and encode again.
    ///
    /// Encoding the copy gives back [`raw`](Self::raw) only if the input was
    /// canonical: an [`Item`] always writes its keys sorted.
    pub fn to_item(&self) -> Item {
        match self.kind() {
            Kind::Int(number) => Item::Int(*number),
            Kind::Bytes(bytes) => Item::Bytes(bytes.to_vec()),
            Kind::List(items) => Item::List(items.iter().map(Value::to_item).collect()),
            Kind::Dict(dict) => Item::Dict(
                dict.iter()
                    .map(|(key, value)| (key.to_vec(), value.to_item()))
                    .collect(),
            ),
        }
    }
}

impl From<i64> for Item {
    fn from(number: i64) -> Self {
        Self::Int(number)
    }
}

impl From<i32> for Item {
    fn from(number: i32) -> Self {
        Self::Int(number.into())
    }
}

impl From<u32> for Item {
    fn from(number: u32) -> Self {
        Self::Int(number.into())
    }
}

impl From<&str> for Item {
    fn from(text: &str) -> Self {
        Self::Bytes(text.as_bytes().to_vec())
    }
}

impl From<String> for Item {
    fn from(text: String) -> Self {
        Self::Bytes(text.into_bytes())
    }
}

impl From<&[u8]> for Item {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec())
    }
}

impl<const N: usize> From<&[u8; N]> for Item {
    fn from(bytes: &[u8; N]) -> Self {
        Self::Bytes(bytes.to_vec())
    }
}

impl From<Vec<u8>> for Item {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<Vec<Item>> for Item {
    fn from(items: Vec<Item>) -> Self {
        Self::List(items)
    }
}

impl From<BTreeMap<Vec<u8>, Item>> for Item {
    fn from(entries: BTreeMap<Vec<u8>, Item>) -> Self {
        Self::Dict(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::super::decode;
    use super::*;

    #[test]
    fn integers() {
        assert_eq!(Item::from(0).encode(), b"i0e");
        assert_eq!(Item::from(3).encode(), b"i3e");
        assert_eq!(Item::from(-3).encode(), b"i-3e");
        assert_eq!(Item::from(i64::MAX).encode(), b"i9223372036854775807e");
        assert_eq!(Item::from(i64::MIN).encode(), b"i-9223372036854775808e");
        assert_eq!(Item::from(7u32).encode(), b"i7e");
    }

    #[test]
    fn byte_strings() {
        assert_eq!(Item::from("spam").encode(), b"4:spam");
        assert_eq!(Item::from("").encode(), b"0:");
        assert_eq!(Item::from(&b"\x00\xff"[..]).encode(), b"2:\x00\xff");
        assert_eq!(Item::from(b"\x00\xff").encode(), b"2:\x00\xff");
        assert_eq!(
            Item::from(String::from("ten bytes!")).encode(),
            b"10:ten bytes!"
        );
        assert_eq!(Item::from(vec![b'x'; 3]).encode(), b"3:xxx");
    }

    #[test]
    fn lists() {
        assert_eq!(Item::list([]).encode(), b"le");
        let list = Item::list([Item::from("spam"), Item::from("eggs")]);
        assert_eq!(list.encode(), b"l4:spam4:eggse");
        assert_eq!(Item::from(vec![Item::from(1)]).encode(), b"li1ee");
    }

    #[test]
    fn dictionaries_are_written_with_sorted_keys() {
        let dict = Item::dict([("spam", Item::from("eggs")), ("cow", Item::from("moo"))]);
        assert_eq!(dict.encode(), b"d3:cow3:moo4:spam4:eggse");
        // Byte order, not alphabetical order.
        let dict = Item::dict([
            (&b"a"[..], Item::from(1)),
            (&b"B"[..], Item::from(2)),
            (&b"\xff"[..], Item::from(3)),
            (&b""[..], Item::from(4)),
        ]);
        assert_eq!(dict.encode(), b"d0:i4e1:Bi2e1:ai1e1:\xffi3ee");
        assert_eq!(Item::dict::<&str>([]).encode(), b"de");
    }

    #[test]
    fn a_repeated_key_keeps_the_later_value() {
        let dict = Item::dict([("a", Item::from(1)), ("a", Item::from(2))]);
        assert_eq!(dict.encode(), b"d1:ai2ee");
    }

    #[test]
    fn encode_into_appends() {
        let mut out = b"x".to_vec();
        Item::from(1).encode_into(&mut out);
        Item::from("a").encode_into(&mut out);
        assert_eq!(out, b"xi1e1:a");
        assert_eq!(encode(&Item::from(1)), b"i1e");
    }

    #[test]
    fn what_is_encoded_decodes_to_the_same_item() {
        let item = Item::dict([
            ("int", Item::from(-12)),
            ("bytes", Item::from(&b"\x00\x01\xfe"[..])),
            (
                "list",
                Item::list([Item::from(1), Item::list([]), Item::dict::<&str>([])]),
            ),
            ("dict", Item::dict([("inner", Item::from("x"))])),
        ]);
        let bytes = item.encode();
        let value = decode(&bytes).unwrap();
        assert_eq!(value.to_item(), item);
        assert!(value.as_dict().unwrap().is_sorted());
    }

    #[test]
    fn canonical_input_encodes_back_to_the_same_bytes() {
        let input = b"d1:ad1:bi1e1:cl1:x1:yee1:zi-5ee";
        assert_eq!(decode(input).unwrap().to_item().encode(), input);
    }

    #[test]
    fn unsorted_input_is_encoded_sorted() {
        let value = decode(b"d1:bi1e1:ai2ee").unwrap();
        assert_eq!(value.to_item().encode(), b"d1:ai2e1:bi1ee");
    }
}
