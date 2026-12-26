//! One copy of the info dictionary, as far as it has arrived.

use std::collections::BTreeMap;
use std::fmt;

use crate::InfoHash;
use crate::peer::MetadataMessage;

/// How many pieces a dictionary of `size` bytes has.
pub(super) fn piece_count(size: u32) -> u32 {
    size.div_ceil(MetadataMessage::PIECE_SIZE)
}

/// The pieces that are here, each with its sender. Takes no memory for those
/// that are not.
pub(super) struct Assembly<K> {
    pieces: BTreeMap<u32, (K, Box<[u8]>)>,
    bytes: usize,
}

// Deriving it would ask for `K: Default`.
impl<K> Default for Assembly<K> {
    fn default() -> Self {
        Self {
            pieces: BTreeMap::new(),
            bytes: 0,
        }
    }
}

impl<K> fmt::Debug for Assembly<K> {
    /// Without the bytes, of which there can be millions.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} pieces, {} bytes", self.pieces.len(), self.bytes)
    }
}

impl<K: Copy + Eq> Assembly<K> {
    pub(super) fn has(&self, piece: u32) -> bool {
        self.pieces.contains_key(&piece)
    }

    /// Keeps a piece unless it is there already.
    pub(super) fn add(&mut self, piece: u32, from: K, data: Box<[u8]>) {
        self.pieces.entry(piece).or_insert_with(|| {
            self.bytes += data.len();
            (from, data)
        });
    }

    /// Takes a piece out.
    pub(super) fn take(&mut self, piece: u32) -> Option<Box<[u8]>> {
        let (_, data) = self.pieces.remove(&piece)?;
        self.bytes -= data.len();
        Some(data)
    }

    /// Forgets what `sender` sent.
    pub(super) fn remove_sender(&mut self, sender: K) {
        self.pieces.retain(|_, (from, _)| *from != sender);
        self.bytes = self.pieces.values().map(|(_, data)| data.len()).sum();
    }

    /// Number, sender and bytes of each piece, in order.
    pub(super) fn iter(&self) -> impl Iterator<Item = (u32, K, &[u8])> {
        let pieces = self.pieces.iter();
        pieces.map(|(number, (from, data))| (*number, *from, &**data))
    }

    pub(super) fn into_pieces(self) -> impl Iterator<Item = (u32, K, Box<[u8]>)> {
        let pieces = self.pieces.into_iter();
        pieces.map(|(number, (from, data))| (number, from, data))
    }

    pub(super) fn len(&self) -> usize {
        self.pieces.len()
    }

    /// How many bytes of the dictionary it holds.
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn is_complete(&self, size: u32) -> bool {
        self.pieces.len() == piece_count(size) as usize
    }

    /// Puts a complete copy together. `None` if it is not what `info_hash`
    /// names.
    pub(super) fn check(&self, info_hash: InfoHash) -> Option<Vec<u8>> {
        // First the hash, piece by piece, so that a wrong copy is not
        // written out a second time.
        let mut digest = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
        for (_, _, data) in self.iter() {
            digest.update(data);
        }
        if digest.finish().as_ref() != info_hash.as_bytes() {
            return None;
        }
        let mut whole = Vec::with_capacity(self.bytes);
        for (_, _, data) in self.iter() {
            whole.extend_from_slice(data);
        }
        Some(whole)
    }
}
