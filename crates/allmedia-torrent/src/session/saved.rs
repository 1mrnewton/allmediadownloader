//! What a torrent remembers from one run to the next.
//!
//! ```text
//! "AMDTORNT"            8 bytes
//! version, here 1       4 bytes, big-endian as every number here
//! info-hash            20 bytes
//! bytes sent            8 bytes
//! bytes received        8 bytes
//! seconds of seeding    8 bytes
//! what the storage saved
//! SHA-1 of all that    20 bytes
//! ```

use std::time::Duration;

use crate::InfoHash;

const MAGIC: &[u8; 8] = b"AMDTORNT";
const VERSION: u32 = 1;

/// The state of a torrent between two runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Saved {
    /// Bytes of blocks sent to peers, ever.
    pub(super) uploaded: u64,
    /// Bytes of blocks received from peers, ever.
    pub(super) downloaded: u64,
    /// How long it was complete and served others.
    pub(super) seeding: Duration,
    /// What the storage gave; see
    /// [`DiskStorage::save_state`](crate::storage::DiskStorage::save_state).
    pub(super) storage: Vec<u8>,
}

impl Saved {
    pub(super) fn to_bytes(&self, info_hash: InfoHash) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(76 + self.storage.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_be_bytes());
        bytes.extend_from_slice(info_hash.as_bytes());
        for number in [self.uploaded, self.downloaded, self.seeding.as_secs()] {
            bytes.extend_from_slice(&number.to_be_bytes());
        }
        bytes.extend_from_slice(&self.storage);
        let hash = InfoHash::of(&bytes);
        bytes.extend_from_slice(hash.as_bytes());
        bytes
    }

    /// Reads what [`to_bytes`](Self::to_bytes) wrote. `None` for anything
    /// else, and for the state of another torrent.
    pub(super) fn from_bytes(bytes: &[u8], info_hash: InfoHash) -> Option<Self> {
        let (mut rest, hash) = bytes.split_last_chunk::<{ InfoHash::LEN }>()?;
        if InfoHash::of(rest).as_bytes() != hash
            || take(&mut rest)? != *MAGIC
            || u32::from_be_bytes(take(&mut rest)?) != VERSION
            || take(&mut rest)? != *info_hash.as_bytes()
        {
            return None;
        }
        Some(Self {
            uploaded: u64::from_be_bytes(take(&mut rest)?),
            downloaded: u64::from_be_bytes(take(&mut rest)?),
            seeding: Duration::from_secs(u64::from_be_bytes(take(&mut rest)?)),
            storage: rest.to_vec(),
        })
    }
}

/// What the storage saved in a state that
/// [`resume_state`](super::TorrentHandle::resume_state) or
/// [`stop`](super::TorrentHandle::stop) gave, for a look at the files without
/// a session: [`DiskStorage::resume`](crate::storage::DiskStorage::resume)
/// takes it. `None` if it is not a state of this torrent.
pub fn storage_state(resume: &[u8], info_hash: InfoHash) -> Option<Vec<u8>> {
    Some(Saved::from_bytes(resume, info_hash)?.storage)
}

/// Takes `N` bytes off the front.
fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (taken, rest) = bytes.split_first_chunk::<N>()?;
    *bytes = rest;
    Some(*taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: InfoHash = InfoHash::new([7; 20]);

    #[test]
    fn it_reads_what_it_wrote_and_nothing_else() {
        let saved = Saved {
            uploaded: 1,
            downloaded: u64::MAX,
            seeding: Duration::from_secs(3),
            storage: b"whatever".to_vec(),
        };
        let bytes = saved.to_bytes(HASH);
        assert_eq!(Saved::from_bytes(&bytes, HASH), Some(saved.clone()));
        assert_eq!(storage_state(&bytes, HASH).unwrap(), b"whatever");
        assert_eq!(storage_state(b"whatever", HASH), None);
        assert_eq!(Saved::from_bytes(&bytes, InfoHash::new([8; 20])), None);
        for length in 0..bytes.len() {
            assert_eq!(Saved::from_bytes(&bytes[..length], HASH), None);
        }
        for at in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] ^= 0x10;
            assert_eq!(Saved::from_bytes(&damaged, HASH), None, "byte {at}");
        }

        let nothing = Saved::default();
        let bytes = nothing.to_bytes(HASH);
        assert_eq!(Saved::from_bytes(&bytes, HASH), Some(nothing));
    }
}
