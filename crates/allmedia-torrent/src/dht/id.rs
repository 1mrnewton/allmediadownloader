//! Names and places in the DHT: node ids, the distance between them, and
//! contacts.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};

use crate::InfoHash;

/// The 20-byte name of a node. Ids and info-hashes share one space: the
/// nodes whose ids are closest to an info-hash keep the peers of that
/// torrent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId([u8; NodeId::LEN]);

impl NodeId {
    /// Length in bytes.
    pub const LEN: usize = 20;

    /// Length in bits.
    pub(super) const BITS: usize = Self::LEN * 8;

    /// Wraps 20 bytes that are already an id.
    pub const fn new(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// Wraps a slice that is already an id. `None` unless it is 20 bytes
    /// long.
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        <[u8; Self::LEN]>::try_from(bytes).ok().map(Self)
    }

    /// The raw bytes.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// How far two ids are from each other: their bits combined with
    /// exclusive or, to be compared as one large number.
    pub fn distance(&self, other: &Self) -> Distance {
        let ((high, low), (other_high, other_low)) = (self.halves(), other.halves());
        Distance(high ^ other_high, low ^ other_low)
    }

    /// The id as one number of 160 bits, in two parts.
    fn halves(&self) -> (u128, u32) {
        let high = self.0.first_chunk().copied().map_or(0, u128::from_be_bytes);
        let low = self.0.last_chunk().copied().map_or(0, u32::from_be_bytes);
        (high, low)
    }

    /// How many bits the two ids have in common at the start: 0 to 160.
    pub(super) fn shared_bits(&self, other: &Self) -> usize {
        let Distance(high, low) = self.distance(other);
        let bits = match high {
            0 => u128::BITS + low.leading_zeros(),
            _ => high.leading_zeros(),
        };
        bits as usize
    }

    /// An id that has exactly the first `bits` bits in common with this one
    /// and takes the rest from `random`. `bits` must be less than 160.
    pub(super) fn at_distance(&self, bits: usize, random: [u8; Self::LEN]) -> Self {
        let mut bytes = random;
        for bit in 0..=bits.min(Self::BITS - 1) {
            let mask = 0x80 >> (bit % 8);
            // The last of these bits is the first one that differs.
            let own = self.0[bit / 8] ^ if bit == bits { mask } else { 0 };
            bytes[bit / 8] = bytes[bit / 8] & !mask | own & mask;
        }
        Self(bytes)
    }
}

/// How far two ids are from each other. See [`NodeId::distance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Distance(u128, u32);

impl From<InfoHash> for NodeId {
    /// The place in the id space where the peers of a torrent are kept.
    fn from(info_hash: InfoHash) -> Self {
        Self(*info_hash.as_bytes())
    }
}

impl From<[u8; NodeId::LEN]> for NodeId {
    fn from(bytes: [u8; NodeId::LEN]) -> Self {
        Self(bytes)
    }
}

impl AsRef<[u8]> for NodeId {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({self})")
    }
}

/// A node and where it can be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Contact {
    /// The id it goes by.
    pub id: NodeId,
    /// Its UDP address.
    pub address: SocketAddrV4,
}

impl Contact {
    /// Length of the compact form: the id, the IP address and the port.
    pub const COMPACT_LEN: usize = NodeId::LEN + COMPACT_ADDRESS_LEN;

    /// The compact form of BEP 5.
    pub fn to_compact(&self) -> [u8; Self::COMPACT_LEN] {
        let mut bytes = [0; Self::COMPACT_LEN];
        let (id, address) = bytes.split_at_mut(NodeId::LEN);
        id.copy_from_slice(&self.id.0);
        address.copy_from_slice(&compact_address(self.address));
        bytes
    }

    /// Reads the compact form. `None` unless the slice has its length.
    pub fn from_compact(bytes: &[u8]) -> Option<Self> {
        let (id, address) = bytes.split_at_checked(NodeId::LEN)?;
        Some(Self {
            id: NodeId::from_slice(id)?,
            address: read_compact_address(address)?,
        })
    }
}

/// Length of an IPv4 address and a port in compact form.
const COMPACT_ADDRESS_LEN: usize = 6;

/// Four bytes of address and two of port, both in network byte order.
pub(super) fn compact_address(address: SocketAddrV4) -> [u8; COMPACT_ADDRESS_LEN] {
    let [a, b, c, d] = address.ip().octets();
    let [high, low] = address.port().to_be_bytes();
    [a, b, c, d, high, low]
}

/// The reverse of [`compact_address`]. `None` unless there are six bytes.
pub(super) fn read_compact_address(bytes: &[u8]) -> Option<SocketAddrV4> {
    let [a, b, c, d, high, low] = *<&[u8; COMPACT_ADDRESS_LEN]>::try_from(bytes).ok()?;
    let port = u16::from_be_bytes([high, low]);
    Some(SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_is_exclusive_or_compared_as_a_number() {
        let own = NodeId::new([0b1010_1010; 20]);
        assert_eq!(own.distance(&own), Distance(0, 0));
        let mut near = *own.as_bytes();
        near[19] ^= 0xff;
        let mut far = *own.as_bytes();
        far[0] ^= 1;
        let (near, far) = (NodeId::new(near), NodeId::new(far));
        assert_eq!(own.distance(&near), Distance(0, 0xff));
        assert_eq!(far.distance(&own), Distance(1 << 120, 0));
        assert!(own.distance(&near) < own.distance(&far));
    }

    #[test]
    fn shared_bits_counts_from_the_first_bit() {
        let own = NodeId::new([0; 20]);
        assert_eq!(own.shared_bits(&own), 160);
        assert_eq!(own.shared_bits(&NodeId::new([0xff; 20])), 0);
        for bit in 0..160 {
            let mut other = [0; 20];
            other[bit / 8] = 0x80 >> (bit % 8);
            assert_eq!(own.shared_bits(&NodeId::new(other)), bit);
        }
    }

    #[test]
    fn an_id_at_a_distance_shares_exactly_that_many_bits() {
        for (own, random) in [([0x5a; 20], [0; 20]), ([0x5a; 20], [0xff; 20])] {
            let own = NodeId::new(own);
            for bits in 0..160 {
                let id = own.at_distance(bits, random);
                assert_eq!(own.shared_bits(&id), bits);
                // Every whole byte behind the bit that differs is random.
                assert_eq!(id.0[bits / 8 + 1..], random[bits / 8 + 1..]);
            }
        }
    }

    #[test]
    fn a_contact_is_26_bytes_in_network_order() {
        let contact = Contact {
            id: NodeId::new(*b"abcdefghij0123456789"),
            address: SocketAddrV4::new(Ipv4Addr::new(1, 2, 3, 4), 0x1ae1),
        };
        let compact = contact.to_compact();
        assert_eq!(&compact, b"abcdefghij0123456789\x01\x02\x03\x04\x1a\xe1");
        assert_eq!(Contact::from_compact(&compact), Some(contact));
        assert_eq!(Contact::from_compact(&compact[..25]), None);
        assert_eq!(Contact::from_compact(&[0; 27]), None);
        assert_eq!(Contact::from_compact(b""), None);
    }
}
