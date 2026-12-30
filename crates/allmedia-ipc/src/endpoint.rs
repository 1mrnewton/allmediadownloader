//! Where the processes of one data folder meet.

use std::{
    fs::{self, DirBuilder},
    io,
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
    /// Makes the data folder for its owner only, if there is none: what is in
    /// it says what somebody downloads, and with which logins. The folders
    /// above it are made as the system makes them. One that is there stays as
    /// it is, because it can be a folder of the user's.
    ///
    /// [`Endpoint::new`] does this too. It is for an app that has to know
    /// whether there can be a data folder before it asks for anything in it.
    pub fn make_data_folder(data: &Path) -> io::Result<()> {
        if let Some(above) = data.parent() {
            fs::create_dir_all(above)?;
        }
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(data) {
            Err(_) if data.is_dir() => Ok(()),
            made => made,
        }
    }

    /// The endpoint of the app whose files are in `data`. Makes that folder if
    /// it is missing, so that it has one name however it is written.
    pub fn new(data: &Path) -> Result<Self, Error> {
        let real = Self::make_data_folder(data).and_then(|()| data.canonicalize());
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
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_data_folder_that_is_made_here_is_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let place = std::env::temp_dir().join(format!("amd-ipc-made-{}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        // Made as the system makes a folder.
        fs::create_dir_all(place.join("control")).unwrap();

        let data = place.join("above").join("data");
        Endpoint::new(&data).unwrap();
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&place.join("above")), mode(&place.join("control")));

        // The user has let others in, or it was theirs before.
        fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
        Endpoint::new(&data).unwrap();
        assert_eq!(mode(&data), 0o755);

        // A file has its name.
        let file = place.join("file");
        fs::write(&file, "x").unwrap();
        assert!(Endpoint::make_data_folder(&file).is_err());
        fs::remove_dir_all(&place).unwrap();
    }

    #[test]
    fn a_hash_is_the_same_in_every_build() {
        // The published test vectors.
        assert_eq!(hash(&[b""]), "6c62272e07bb014262b821756295c58d");
        assert_eq!(hash(&[b"a"]), "d228cb696f1a8caf78912b704e4a8964");
        assert_eq!(hash(&[b"foobar"]), "343e1662793c64bf6f0d3597ba446f18");
        assert_ne!(hash(&[b"a", b"b"]), hash(&[b"ab"]));
    }
}
