//! The extended handshake (BEP 10): which extensions a peer speaks, under
//! which numbers, and a few facts about itself.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

use crate::bencode::{self, Item};

/// The extensions a client speaks and the number it wants the messages of
/// each to carry.
///
/// The numbers are chosen by the side that *receives* the messages: a
/// message to a peer carries the number from the table that peer sent, and
/// what arrives carries a number from ours. 0 means "not, or no longer,
/// spoken", so a later handshake can turn an extension off.
///
/// A table holds at most [`MAX_LEN`](Self::MAX_LEN) names of at most
/// [`MAX_NAME`](Self::MAX_NAME) bytes; what goes beyond that is left out.
/// Clients speak about ten extensions, and a stranger decides what is in
/// here.
///
/// ```
/// use allmedia_torrent::peer::Extensions;
///
/// let mut theirs = Extensions::from_iter([("ut_metadata", 3), ("ut_pex", 1)]);
/// assert_eq!(theirs.id("ut_metadata"), Some(3));
///
/// // A second handshake carries only what changed.
/// theirs.apply(&Extensions::from_iter([("ut_metadata", 0), ("ut_pex", 7)]));
/// assert_eq!(theirs.id("ut_metadata"), None);
/// assert_eq!(theirs.id("ut_pex"), Some(7));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Extensions(BTreeMap<String, u8>);

impl Extensions {
    /// The most names a table holds.
    pub const MAX_LEN: usize = 128;

    /// The longest name it holds, in bytes.
    pub const MAX_NAME: usize = 64;

    /// The number to put on messages of the extension `name`, or `None` if
    /// it is not spoken.
    pub fn id(&self, name: &str) -> Option<u8> {
        self.0.get(name).copied().filter(|id| *id != 0)
    }

    /// Gives the extension `name` the number `id`; 0 marks it as turned
    /// off. False, with nothing changed, if the name is too long or the
    /// table full.
    pub fn insert(&mut self, name: &str, id: u8) -> bool {
        if let Some(known) = self.0.get_mut(name) {
            *known = id;
            return true;
        }
        let fits = self.0.len() < Self::MAX_LEN && name.len() <= Self::MAX_NAME;
        if fits {
            self.0.insert(name.to_owned(), id);
        }
        fits
    }

    /// Takes over what a later handshake says: new numbers replace the old
    /// ones, a 0 removes the extension, and names that are not mentioned
    /// stay.
    pub fn apply(&mut self, changes: &Self) {
        for (name, id) in changes.iter() {
            if id == 0 {
                self.0.remove(name);
            } else {
                self.insert(name, id);
            }
        }
    }

    /// Names and numbers as they stand, including the 0 of an extension
    /// that is turned off.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, u8)> {
        self.0.iter().map(|(name, id)| (name.as_str(), *id))
    }

    /// How many names there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True if there are no names.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'a> FromIterator<(&'a str, u8)> for Extensions {
    fn from_iter<T: IntoIterator<Item = (&'a str, u8)>>(entries: T) -> Self {
        let mut extensions = Self::default();
        for (name, id) in entries {
            extensions.insert(name, id);
        }
        extensions
    }
}

/// The extended handshake: the payload of the extension message with the
/// number 0 (BEP 10).
///
/// Both sides send one right after the handshake if both offered the
/// extension protocol. Everything in it is optional, and it may be sent
/// again later to change something.
///
/// ```
/// use allmedia_torrent::peer::{ExtendedHandshake, Extensions};
///
/// let ours = ExtendedHandshake {
///     extensions: Extensions::from_iter([("ut_metadata", 1)]),
///     request_queue: Some(250),
///     ..ExtendedHandshake::default()
/// };
/// let payload = ours.to_bytes();
/// assert_eq!(payload, b"d1:md11:ut_metadatai1ee4:reqqi250ee");
/// assert_eq!(ExtendedHandshake::from_bytes(&payload)?, ours);
/// # Ok::<(), allmedia_torrent::peer::ExtensionError>(())
/// ```
///
/// # Reading
///
/// Only something that is no dictionary at all is an error. A value that
/// makes no sense (a port of 70 000, a negative size, a number of forty
/// digits, text where a number should be) reads as if it were not there, and
/// so do keys this type does not know; the rest is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtendedHandshake {
    /// `m`: the extensions the sender speaks and the numbers it wants them
    /// to have.
    pub extensions: Extensions,
    /// `p`: the TCP port the sender listens on. Of use to the side that
    /// accepted the connection, which sees only the port it came from.
    pub port: Option<u16>,
    /// `v`: name and version of the client. Text from a stranger, cut to
    /// [`MAX_CLIENT`](Self::MAX_CLIENT) bytes when read; it may contain any
    /// character.
    pub client: Option<String>,
    /// `yourip`: the receiver's address as the sender sees it, which is how
    /// a client behind a router learns its public address.
    pub your_ip: Option<IpAddr>,
    /// `reqq`: how many requests the sender keeps in its queue. More may be
    /// dropped. Never 0 when read.
    pub request_queue: Option<u32>,
    /// `metadata_size`: how long the torrent's info dictionary is, in bytes,
    /// for `ut_metadata` (BEP 9). A claim that nobody has checked: compare
    /// it with a limit before reserving memory for it. Never 0 when read.
    pub metadata_size: Option<u32>,
}

impl ExtendedHandshake {
    /// The most that is kept of the client's name, in bytes.
    pub const MAX_CLIENT: usize = 128;

    /// Reads the payload of an extension message with the number 0.
    ///
    /// Bytes after the dictionary are ignored.
    pub fn from_bytes(payload: &[u8]) -> Result<Self, ExtensionError> {
        let mut handshake = Self::default();
        for_each_entry(payload, |key, value| match key {
            b"m" => {
                // If it is no dictionary, there are no extensions.
                let _ = for_each_entry(value, |name, id| {
                    if let (Ok(name), Some(id)) = (str::from_utf8(name), number(id)) {
                        handshake.extensions.insert(name, id);
                    }
                });
            }
            b"p" => handshake.port = number(value).filter(|port| *port != 0),
            b"v" => handshake.client = byte_string(value).map(|(text, _)| client_name(text)),
            b"yourip" => handshake.your_ip = byte_string(value).and_then(|(ip, _)| address(ip)),
            b"reqq" => handshake.request_queue = number(value).filter(|count| *count != 0),
            b"metadata_size" => handshake.metadata_size = number(value).filter(|size| *size != 0),
            _ => {}
        })
        .ok_or(ExtensionError::NotADictionary)?;
        Ok(handshake)
    }

    /// The payload to send as an extension message with the number 0.
    pub fn to_bytes(&self) -> Vec<u8> {
        let extensions = self.extensions.iter();
        let mut entries = vec![(
            "m",
            Item::dict(extensions.map(|(name, id)| (name, Item::Int(id.into())))),
        )];
        if let Some(port) = self.port {
            entries.push(("p", Item::Int(port.into())));
        }
        if let Some(client) = &self.client {
            entries.push(("v", Item::from(client.as_str())));
        }
        if let Some(ip) = self.your_ip {
            entries.push((
                "yourip",
                match ip {
                    IpAddr::V4(ip) => Item::from(&ip.octets()),
                    IpAddr::V6(ip) => Item::from(&ip.octets()),
                },
            ));
        }
        if let Some(count) = self.request_queue {
            entries.push(("reqq", Item::from(count)));
        }
        if let Some(size) = self.metadata_size {
            entries.push(("metadata_size", Item::from(size)));
        }
        Item::dict(entries).encode()
    }
}

/// The client's name as text, cut to a length worth showing.
fn client_name(bytes: &[u8]) -> String {
    const MAX: usize = ExtendedHandshake::MAX_CLIENT;
    // Cut first, so that a megabyte of text is not converted for nothing,
    // but with room for the rest of a character that crosses the limit.
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX + 3)]).into_owned();
    let end = text
        .char_indices()
        .map(|(at, character)| at + character.len_utf8())
        .take_while(|end| *end <= MAX)
        .last();
    text.truncate(end.unwrap_or(0));
    text
}

/// An address in its compact form: 4 or 16 bytes.
fn address(bytes: &[u8]) -> Option<IpAddr> {
    if let Ok(v4) = <[u8; 4]>::try_from(bytes) {
        return Some(IpAddr::from(v4));
    }
    <[u8; 16]>::try_from(bytes)
        .ok()
        // An IPv4 address in IPv6 clothing is shown as what it is.
        .map(|v6| IpAddr::from(v6).to_canonical())
}

/// The bencoded integer `value`, if it is one and `T` can hold it.
fn number<T: TryFrom<i64>>(value: &[u8]) -> Option<T> {
    if value.first() != Some(&b'i') {
        return None;
    }
    let number = bencode::decode(value).ok()?.as_int()?;
    T::try_from(number).ok()
}

// `bencode::decode` turns down the whole of a dictionary for one integer
// that does not fit in 64 bits, and builds a tree of everything in it. Here
// one bad value must not cost the others, and the input may be a megabyte
// from a stranger who is after our memory. So the entries are walked in
// place, and only the values that matter are decoded.

/// Calls `entry` with each key of the dictionary `input` starts with and the
/// bytes of its value. `None` if it is not a dictionary to its end; the
/// entries before the fault have been passed on by then.
pub(crate) fn for_each_entry<'a>(
    input: &'a [u8],
    mut entry: impl FnMut(&'a [u8], &'a [u8]),
) -> Option<()> {
    let mut rest = input.strip_prefix(b"d")?;
    while !rest.starts_with(b"e") {
        let (key, after) = byte_string(rest)?;
        let (value, after) = after.split_at_checked(value_len(after)?)?;
        entry(key, value);
        rest = after;
    }
    Some(())
}

/// The byte string `input` starts with, and what follows it.
pub(crate) fn byte_string(input: &[u8]) -> Option<(&[u8], &[u8])> {
    let digits = input.iter().position(|byte| !byte.is_ascii_digit())?;
    let length: usize = str::from_utf8(&input[..digits]).ok()?.parse().ok()?;
    input[digits..].strip_prefix(b":")?.split_at_checked(length)
}

/// How many bytes the value `input` starts with takes. Looks only at how it
/// is put together: an integer may have any number of digits. Keeps count of
/// open lists and dictionaries instead of calling itself, so no nesting is
/// too deep for it.
fn value_len(input: &[u8]) -> Option<usize> {
    let mut rest = input;
    let mut open = 0usize;
    loop {
        rest = match rest.first()? {
            b'i' => {
                let digits = &rest[1..];
                let end = digits
                    .iter()
                    .position(|byte| !byte.is_ascii_digit() && *byte != b'-')?;
                digits[end..].strip_prefix(b"e")?
            }
            b'l' | b'd' => {
                open += 1;
                rest = &rest[1..];
                continue;
            }
            b'e' => {
                open = open.checked_sub(1)?;
                &rest[1..]
            }
            _ => byte_string(rest)?.1,
        };
        if open == 0 {
            return Some(input.len() - rest.len());
        }
    }
}

/// Why the payload of an extension message cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExtensionError {
    /// It does not start with a complete bencoded dictionary.
    NotADictionary,
    /// It is longer than any message of its extension.
    TooLong {
        /// Its length in bytes.
        length: usize,
        /// The most it may have.
        limit: usize,
    },
    /// This key is missing, or its value cannot be used.
    Key(&'static str),
    /// A piece of metadata with this many bytes, which is not the length of
    /// the piece it claims to be.
    DataLength(usize),
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADictionary => f.write_str("an extension message holds no dictionary"),
            Self::TooLong { length, limit } => write!(
                f,
                "an extension message has {length} bytes, and it may have {limit}"
            ),
            Self::Key(key) => write!(f, "an extension message has no usable {key:?}"),
            Self::DataLength(length) => write!(
                f,
                "a piece of metadata has {length} bytes, which does not fit its place"
            ),
        }
    }
}

impl std::error::Error for ExtensionError {}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    fn read(payload: &[u8]) -> ExtendedHandshake {
        ExtendedHandshake::from_bytes(payload).unwrap()
    }

    #[test]
    fn a_full_handshake_goes_both_ways() {
        let handshake = ExtendedHandshake {
            extensions: Extensions::from_iter([("ut_pex", 2), ("LT_metadata", 1), ("off", 0)]),
            port: Some(6881),
            client: Some("\u{b5}Torrent 1.2".to_owned()),
            your_ip: Some(IpAddr::V4(Ipv4Addr::new(80, 4, 4, 200))),
            request_queue: Some(u32::MAX),
            metadata_size: Some(31235),
        };
        let bytes = handshake.to_bytes();
        assert_eq!(
            bytes,
            b"d1:md11:LT_metadatai1e3:offi0e6:ut_pexi2ee13:metadata_sizei31235e1:pi6881e\
              4:reqqi4294967295e1:v13:\xc2\xb5Torrent 1.26:yourip4:\x50\x04\x04\xc8e"
        );
        assert_eq!(read(&bytes), handshake);

        let v6 = ExtendedHandshake {
            your_ip: Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            ..ExtendedHandshake::default()
        };
        assert_eq!(read(&v6.to_bytes()), v6);
        // A handshake that says nothing still has its (empty) table.
        let empty = ExtendedHandshake::default();
        assert_eq!(empty.to_bytes(), b"d1:mdee");
        assert_eq!(read(b"de"), empty);
    }

    #[test]
    fn what_makes_no_sense_is_left_out_and_the_rest_kept() {
        let huge = "9".repeat(40);
        let good = "1:md1:ai1ee1:pi6881e";
        for bad in [
            // Unknown keys, with values of every kind.
            "4:ipv64:abcd4:listli1elee1:zd1:yi0ee".to_owned(),
            // Numbers of all wrong sizes.
            format!("13:metadata_sizei{huge}e4:reqqi{huge}e"),
            format!("13:metadata_sizei-{huge}e4:reqqi-1e"),
            "13:metadata_sizei4294967296e4:reqqi0e".to_owned(),
            "13:metadata_sizei0e4:reqqi03e".to_owned(),
            "13:metadata_sizeie4:reqqi1-1e".to_owned(),
            // Values of the wrong kind.
            "13:metadata_size3:1234:reqqli1ee1:vi1e6:yourip3:abc".to_owned(),
            "6:youripi1e1:vle".to_owned(),
            // A huge number somewhere we do not look.
            format!("1:xld1:yi{huge}eee"),
        ] {
            for payload in [format!("d{good}{bad}e"), format!("d{bad}{good}e")] {
                let read = read(payload.as_bytes());
                assert_eq!(
                    read,
                    ExtendedHandshake {
                        extensions: Extensions::from_iter([("a", 1)]),
                        port: Some(6881),
                        ..ExtendedHandshake::default()
                    },
                    "{payload}"
                );
            }
        }
        for port in ["i0e", "i-1e", "i65536e", "3:123", "le"] {
            assert_eq!(read(format!("d1:p{port}e").as_bytes()).port, None);
        }
        assert_eq!(read(b"d1:pi65535ee").port, Some(65535));
    }

    #[test]
    fn a_table_with_bad_entries_keeps_the_good_ones() {
        let payload = format!(
            "d1:md3:bigi256e4:hugei{}e3:negi-1e4:text1:15:ut_ok5:wrong2:\u{e9}i3e6:ut_pexi1eee",
            "9".repeat(40)
        );
        // `ut_ok` is followed by a string, not a number.
        let extensions = read(payload.as_bytes()).extensions;
        assert_eq!(
            extensions.iter().collect::<Vec<_>>(),
            [("ut_pex", 1), ("\u{e9}", 3)]
        );
        // Names that are not text, and a table that is no dictionary.
        assert!(read(b"d1:md1:\xffi1eee").extensions.is_empty());
        for table in ["i1e", "le", "2:de", "li1ee"] {
            let read = read(format!("d1:m{table}1:pi1ee").as_bytes());
            assert!(read.extensions.is_empty());
            assert_eq!(read.port, Some(1));
        }
    }

    #[test]
    fn what_is_no_dictionary_is_an_error() {
        for payload in [
            &b""[..],
            b"d",
            b"i1e",
            b"le",
            b"4:spam",
            b"d1:p",
            b"d1:pi1e",
            b"d1:pi1",
            b"di1ei1ee",
            b"d1:v9:shorte",
            b"d1:v99999999999999999999999:xe",
            b"d1:xlllle",
            b"d1:xe",
            b"d1:xi1xee",
        ] {
            assert_eq!(
                ExtendedHandshake::from_bytes(payload),
                Err(ExtensionError::NotADictionary),
                "{}",
                payload.escape_ascii()
            );
        }
        // Bytes after the dictionary do no harm.
        assert_eq!(read(b"d1:pi1ee\0\0").port, Some(1));
    }

    #[test]
    fn nesting_costs_no_stack() {
        let payload = [
            &b"d1:x"[..],
            &b"l".repeat(500_000),
            &b"e".repeat(500_000),
            b"1:pi1ee",
        ];
        assert_eq!(read(&payload.concat()).port, Some(1));
    }

    #[test]
    fn a_table_cannot_grow_without_end() {
        let mut payload = b"d1:md".to_vec();
        for number in 0..50_000 {
            payload.extend_from_slice(format!("5:{number:05}i1e").as_bytes());
        }
        payload.extend_from_slice(b"e1:v100000:");
        payload.resize(payload.len() + 100_000, 0xff);
        payload.push(b'e');
        let handshake = read(&payload);
        assert_eq!(handshake.extensions.len(), Extensions::MAX_LEN);
        assert!(handshake.client.unwrap().len() <= ExtendedHandshake::MAX_CLIENT);

        let mut extensions = handshake.extensions;
        assert!(!extensions.insert("one more", 1));
        assert!(extensions.insert("00000", 9), "a known name may change");
        extensions.apply(&Extensions::from_iter([("00000", 0), ("one more", 2)]));
        assert_eq!(extensions.id("one more"), Some(2));
        assert_eq!(extensions.len(), Extensions::MAX_LEN);
        assert!(!Extensions::default().insert(&"x".repeat(65), 1));
    }

    #[test]
    fn a_long_name_is_cut_between_characters() {
        // 126 bytes and then characters of three: the first would end at 129.
        let name = "x".repeat(126) + &"\u{20ac}".repeat(10);
        let payload = format!("d1:v{}:{name}e", name.len());
        assert_eq!(read(payload.as_bytes()).client, Some("x".repeat(126)));
        let name = "x".repeat(125) + "\u{20ac}";
        let payload = format!("d1:v{}:{name}e", name.len());
        assert_eq!(read(payload.as_bytes()).client, Some(name));
        assert_eq!(read(b"d1:v0:e").client, Some(String::new()));
    }

    #[test]
    fn a_mapped_address_is_the_address_it_maps() {
        let payload = b"d6:yourip16:\0\0\0\0\0\0\0\0\0\0\xff\xff\x50\x04\x04\xc8e";
        assert_eq!(
            read(payload).your_ip,
            Some(IpAddr::V4(Ipv4Addr::new(80, 4, 4, 200)))
        );
    }
}
