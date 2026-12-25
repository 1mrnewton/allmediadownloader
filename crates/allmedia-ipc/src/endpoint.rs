//! Where the processes of one data folder meet.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{Error, sys};

/// The folder inside the data folder that holds the lock and, where its path
/// is short enough, the socket.
const FOLDER: &str = "ipc";

/// The meeting point that belongs to a data folder. Two data folders are two
/// apps.
#[derive(Debug, Clone)]
pub struct Endpoint {
    folder: PathBuf,
    address: sys::Address,
}

impl Endpoint {
    /// The endpoint of the app whose files are in `data`. Makes that folder if
    /// it is missing, so that it has one name however it is written.
    pub fn new(data: &Path) -> Result<Self, Error> {
        let real = fs::create_dir_all(data).and_then(|()| data.canonicalize());
        let real = real.map_err(io_error("open the data folder"))?;
        let folder = real.join(FOLDER);
        let address = sys::Address::new(&real, &folder, &std::env::temp_dir());
        Ok(Self { folder, address })
    }

    /// Always in the data folder, also when the socket is not: a temporary
    /// folder is cleaned now and then, and two processes may be told different
    /// ones. Either would let a second process take a lock that is held.
    pub(crate) fn lock_path(&self) -> PathBuf {
        self.folder.join("lock")
    }

    /// What the app that holds the lock says about itself.
    pub(crate) fn note_path(&self) -> PathBuf {
        self.folder.join("app")
    }

    /// Holds the lock and the note.
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(crate) fn address(&self) -> &sys::Address {
        &self.address
    }
}

pub(crate) fn io_error(doing: &'static str) -> impl Fn(io::Error) -> Error {
    move |source| Error::Io { doing, source }
}

/// FNV-1a with 128 bits. A name must be the same in every build of the app,
/// which the hasher of the standard library does not promise. It only has to
/// tell folders apart: safety comes from who owns what the name stands for.
pub(crate) fn hash(parts: &[&[u8]]) -> String {
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let mut add = |byte: u8| hash = (hash ^ u128::from(byte)).wrapping_mul(PRIME);
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            // In no path and no user name.
            add(0);
        }
        part.iter().copied().for_each(&mut add);
    }
    format!("{hash:032x}")
}

#[cfg(test)]
mod tests {
    use super::hash;

    #[test]
    fn a_hash_is_the_same_in_every_build() {
        // The published test vectors.
        assert_eq!(hash(&[b""]), "6c62272e07bb014262b821756295c58d");
        assert_eq!(hash(&[b"a"]), "d228cb696f1a8caf78912b704e4a8964");
        assert_eq!(hash(&[b"foobar"]), "343e1662793c64bf6f0d3597ba446f18");
        assert_ne!(hash(&[b"a", b"b"]), hash(&[b"ab"]));
    }
}
