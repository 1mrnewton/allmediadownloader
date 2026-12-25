//! The messages of `ut_pex`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ops::BitOr;

use super::network::canonical;
use crate::bencode::Item;
use crate::peer::{self, ExtensionError};

/// What the sender of a [`PexMessage`] knows about a peer.
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct PexFlags(u8);

impl PexFlags {
    /// Nothing is known.
    pub const NONE: Self = Self(0);
    /// It prefers encrypted connections.
    pub const ENCRYPTION: Self = Self(0x01);
    /// It has everything, or only uploads.
    pub const SEED: Self = Self(0x02);
    /// It speaks uTP.
    pub const UTP: Self = Self(0x04);
    /// It speaks `ut_holepunch`.
    pub const HOLEPUNCH: Self = Self(0x08);
    /// The sender connected to it, so it can be reached at this address.
    pub const REACHABLE: Self = Self(0x10);

    /// The flags as they stand in a message, unknown ones included.
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// The byte for a message.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// True if all of `flags` are set.
    pub const fn contains(self, flags: Self) -> bool {
        self.0 & flags.0 == flags.0
    }
}

impl BitOr for PexFlags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl fmt::Debug for PexFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PexFlags({:#04x})", self.0)
    }
}

/// A peer in a [`PexMessage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PexPeer {
    /// Where it accepts connections.
    pub address: SocketAddr,
    /// What the sender knows about it.
    pub flags: PexFlags,
}

/// One message of the `ut_pex` extension: the payload of an
/// [`Extended`](crate::peer::Message::Extended) message with the number that
/// [`Extensions`](crate::peer::Extensions) gives for [`NAME`](Self::NAME).
///
/// ```
/// use allmedia_torrent::pex::PexMessage;
///
/// let payload = b"d5:added6:\x01\x02\x03\x04\x1a\xe17:added.f1:\x107:dropped0:e";
/// let message = PexMessage::from_bytes(payload)?;
/// assert_eq!(message.added[0].address, "1.2.3.4:6881".parse().unwrap());
/// assert!(message.dropped.is_empty());
/// # Ok::<(), allmedia_torrent::peer::ExtensionError>(())
/// ```
///
/// The addresses are as the sender wrote them; [`Inbox`](super::Inbox) sorts
/// out what is of no use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PexMessage {
    /// Peers that the sender is connected to, since its last message.
    pub added: Vec<PexPeer>,
    /// Peers that it has lost since.
    pub dropped: Vec<SocketAddr>,
}

/// The keys of a message.
const KEYS: [&str; 6] = [
    "added", "added.f", "dropped", "added6", "added6.f", "dropped6",
];

impl PexMessage {
    /// The extension's name in the extended handshake.
    pub const NAME: &'static str = "ut_pex";

    /// The most peers in [`added`](Self::added), and the most in
    /// [`dropped`](Self::dropped), IPv4 and IPv6 together.
    pub const MAX_PEERS: usize = 50;

    /// The longest payload that is read. A message at the limits with nothing
    /// but IPv6 has less than 2 KiB. The first message to a peer may have more
    /// than 50 addresses by BEP 11, so there is room for some hundred.
    pub const MAX_LEN: usize = 16 * 1024;

    /// Reads the payload of a `ut_pex` message.
    ///
    /// Of longer lists the first [`MAX_PEERS`](Self::MAX_PEERS) are kept, IPv4
    /// before IPv6. A list that is no whole number of addresses is an error,
    /// and so are flags that are not one byte for each. Absent lists are empty
    /// and absent flags are none. Other keys are ignored, whatever they hold.
    pub fn from_bytes(payload: &[u8]) -> Result<Self, ExtensionError> {
        if payload.len() > Self::MAX_LEN {
            return Err(ExtensionError::TooLong {
                length: payload.len(),
                limit: Self::MAX_LEN,
            });
        }
        let lists = Lists::read(payload)?;
        let mut added = Vec::new();
        for (list, key) in [
            (lists.v4("added")?, "added.f"),
            (lists.v6("added6")?, "added6.f"),
        ] {
            let flags = lists.bytes(key)?;
            if flags.is_some_and(|flags| flags.len() != list.len()) {
                return Err(ExtensionError::Key(key));
            }
            let flags = flags.unwrap_or_default().iter().copied();
            let flags = flags.chain(std::iter::repeat(0));
            added.extend(list.into_iter().zip(flags).map(|(address, flags)| PexPeer {
                address,
                flags: PexFlags(flags),
            }));
        }
        let mut dropped = lists.v4("dropped")?;
        dropped.extend(lists.v6("dropped6")?);
        added.truncate(Self::MAX_PEERS);
        dropped.truncate(Self::MAX_PEERS);
        Ok(Self { added, dropped })
    }

    /// The payload to send.
    ///
    /// Only the first [`MAX_PEERS`](Self::MAX_PEERS) of each list are written.
    /// IPv4 and IPv6 go into lists of their own, so when read again the IPv4
    /// addresses come first. An IPv4 address in IPv6 form is written as IPv4.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut lists = [const { Vec::new() }; 6];
        let [added, flags, dropped, added6, flags6, dropped6] = &mut lists;
        for peer in self.added.iter().take(Self::MAX_PEERS) {
            let is_v4 = write(peer.address, added, added6);
            let flags = if is_v4 { &mut *flags } else { &mut *flags6 };
            flags.push(peer.flags.0);
        }
        for address in self.dropped.iter().take(Self::MAX_PEERS) {
            write(*address, dropped, dropped6);
        }
        let entries = KEYS.into_iter().zip(lists);
        // One of the lists has to be there, even if there is nothing to say.
        let entries = entries.filter(|(key, list)| *key == "added" || !list.is_empty());
        Item::dict(entries.map(|(key, list)| (key, Item::from(list)))).encode()
    }

    /// True if it says nothing.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.dropped.is_empty()
    }
}

/// Appends an address in compact form to the list of its family. True if that
/// is IPv4.
fn write(address: SocketAddr, v4: &mut Vec<u8>, v6: &mut Vec<u8>) -> bool {
    let address = canonical(address);
    let list = match address.ip() {
        IpAddr::V4(ip) => {
            v4.extend(ip.octets());
            v4
        }
        IpAddr::V6(ip) => {
            v6.extend(ip.octets());
            v6
        }
    };
    list.extend(address.port().to_be_bytes());
    address.is_ipv4()
}

/// The bencoded values under [`KEYS`]. The rest of a message is passed over
/// and never decoded, so that an integer too large for us in a key we do not
/// know does not cost the whole.
struct Lists<'a>([Option<&'a [u8]>; KEYS.len()]);

impl<'a> Lists<'a> {
    fn read(payload: &'a [u8]) -> Result<Self, ExtensionError> {
        let mut lists = Self([None; KEYS.len()]);
        peer::for_each_entry(payload, |key, value| {
            let known = KEYS.iter().zip(&mut lists.0);
            for (_, list) in known.filter(|(known, _)| known.as_bytes() == key) {
                *list = Some(value);
            }
        })
        .ok_or(ExtensionError::NotADictionary)?;
        Ok(lists)
    }

    /// The byte string under `key`, if there is anything.
    fn bytes(&self, key: &'static str) -> Result<Option<&'a [u8]>, ExtensionError> {
        let known = KEYS.iter().zip(self.0);
        let value = known.filter(|(known, _)| **known == key);
        let Some(value) = value.filter_map(|(_, value)| value).next() else {
            return Ok(None);
        };
        let (bytes, _) = peer::byte_string(value).ok_or(ExtensionError::Key(key))?;
        Ok(Some(bytes))
    }

    fn v4(&self, key: &'static str) -> Result<Vec<SocketAddr>, ExtensionError> {
        self.compact::<4, 6>(key, |ip| Ipv4Addr::from(ip).into())
    }

    fn v6(&self, key: &'static str) -> Result<Vec<SocketAddr>, ExtensionError> {
        self.compact::<16, 18>(key, |ip| Ipv6Addr::from(ip).into())
    }

    /// A list of addresses, each followed by two bytes of port.
    fn compact<const IP: usize, const ENTRY: usize>(
        &self,
        key: &'static str,
        address: fn([u8; IP]) -> IpAddr,
    ) -> Result<Vec<SocketAddr>, ExtensionError> {
        let list = self.bytes(key)?.unwrap_or_default();
        let (entries, rest) = list.as_chunks::<ENTRY>();
        if !rest.is_empty() {
            return Err(ExtensionError::Key(key));
        }
        let entries = entries.iter().filter_map(|entry| {
            let (ip, port) = entry.split_first_chunk::<IP>()?;
            let port = u16::from_be_bytes(port.try_into().ok()?);
            Some(canonical(SocketAddr::new(address(*ip), port)))
        });
        Ok(entries.collect())
    }
}
