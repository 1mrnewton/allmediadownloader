//! The 20 bytes a client goes by in a swarm.

use std::fmt;

/// The name a client gives itself, to trackers and to other peers.
///
/// Any 20 bytes will do. Most clients use a dash, two letters for the
/// client, four digits for its version, a dash, and twelve random bytes,
/// which is the form [`PeerId::with_suffix`] makes.
///
/// ```
/// use allmedia_torrent::PeerId;
///
/// let id = PeerId::with_suffix(*b"abcdefghijkl");
/// assert_eq!(id.as_bytes(), b"-AM0100-abcdefghijkl");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerId([u8; PeerId::LEN]);

impl PeerId {
    /// Length in bytes.
    pub const LEN: usize = 20;

    /// What every id made by [`PeerId::with_suffix`] starts with: the client
    /// (`AM`) and the version of its peer protocol code (`0100`).
    pub const PREFIX: &[u8; 8] = b"-AM0100-";

    /// Wraps 20 bytes that are already a peer id.
    pub const fn new(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// This client's id: [`PeerId::PREFIX`] and twelve bytes of the caller's
    /// choosing, which should be random.
    pub fn with_suffix(suffix: [u8; 12]) -> Self {
        let mut bytes = [0; Self::LEN];
        let (prefix, rest) = bytes.split_at_mut(Self::PREFIX.len());
        prefix.copy_from_slice(Self::PREFIX);
        rest.copy_from_slice(&suffix);
        Self(bytes)
    }

    /// Wraps a slice that is already a peer id. `None` unless it is 20
    /// bytes long.
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        <[u8; Self::LEN]>::try_from(bytes).ok().map(Self)
    }

    /// The raw bytes, as trackers and peers want them.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }
}

impl fmt::Debug for PeerId {
    /// Printable bytes as they are, the rest as `\xNN`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.0.escape_ascii())
    }
}

impl From<[u8; PeerId::LEN]> for PeerId {
    fn from(bytes: [u8; PeerId::LEN]) -> Self {
        Self(bytes)
    }
}

impl AsRef<[u8]> for PeerId {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_twenty_bytes_and_prints_readably() {
        let id = PeerId::new(*b"-AM0100-\x00\xffabcdefghij");
        assert_eq!(format!("{id:?}"), r"PeerId(-AM0100-\x00\xffabcdefghij)");
        assert_eq!(PeerId::from_slice(id.as_ref()), Some(id));
        assert_eq!(PeerId::from_slice(&[0; 19]), None);
        assert_eq!(PeerId::from_slice(&[0; 21]), None);
        assert_eq!(PeerId::from([7; 20]).as_bytes(), &[7; 20]);
    }
}
