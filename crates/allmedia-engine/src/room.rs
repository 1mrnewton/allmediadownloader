//! Whether a file still fits on its disk.

use std::{
    io,
    path::{Path, PathBuf},
};

use tracing::debug;

use crate::EngineError;

/// Left free on top of what a download needs. The file system wants a little
/// for its own records of a large file, and a disk filled to the last byte
/// makes other programs fail.
const RESERVE: u64 = 8 * 1024 * 1024;

/// The bytes a program run by this user can still write to the disk that
/// `path` is on, or would be on: what counts is the nearest folder above it
/// that exists.
///
/// This is what the system says at this moment. Other programs write to the
/// disk too, and some file systems need more or less than a file's length
/// to store it.
///
/// It asks the disk, which can take a while for one on the network: call it
/// from async code with `spawn_blocking`.
///
/// ```
/// let free = allmedia_engine::free_space("not/there/yet/video.mp4").unwrap();
/// println!("{free} bytes free");
/// ```
pub fn free_space(path: impl AsRef<Path>) -> io::Result<u64> {
    let folder = path
        .as_ref()
        .ancestors()
        // The last one of a relative path is empty: the current folder.
        .map(|p| match p.as_os_str().is_empty() {
            true => Path::new("."),
            false => p,
        })
        .find(|p| p.is_dir())
        .ok_or(io::ErrorKind::NotFound)?;
    available(folder)
}

/// Not `fs4` here: it asks with `statvfs`, which on macOS counts blocks in
/// 32 bits. A disk with more than 16 TiB free would look almost full.
#[cfg(target_os = "macos")]
fn available(folder: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statfs(folder)?;
    Ok(stat.f_bavail.saturating_mul(u64::from(stat.f_bsize)))
}

#[cfg(not(target_os = "macos"))]
fn available(folder: &Path) -> io::Result<u64> {
    fs4::available_space(folder)
}

/// Fails with [`EngineError::DiskFull`] if a partial file at `part` can't
/// grow to `total` bytes, of which `missing` are still to be written. If the
/// disk doesn't say how much is free, the download may try.
pub(crate) async fn check(part: PathBuf, total: u64, missing: u64) -> Result<(), EngineError> {
    let look = move || {
        let to_store = to_store(&part, total, missing);
        if to_store == 0 {
            return Ok(());
        }
        match free_space(&part) {
            Ok(free) => fits(to_store, free),
            Err(e) => {
                debug!(path = %part.display(), error = %e, "can't tell how much space is free");
                Ok(())
            }
        }
    };
    tokio::task::spawn_blocking(look).await.unwrap_or(Ok(()))
}

fn fits(to_store: u64, free: u64) -> Result<(), EngineError> {
    let needed = to_store.saturating_add(RESERVE);
    if needed > free {
        return Err(EngineError::DiskFull { needed, free });
    }
    Ok(())
}

/// The bytes the disk still has to find room for.
///
/// Mostly that is what is missing. The partial file has its full length from
/// the start, but on most file systems the parts nobody wrote to take up no
/// space. Where they do (HFS+, exFAT, NTFS), that space is the download's
/// already, and must not be asked for twice.
fn to_store(part: &Path, total: u64, missing: u64) -> u64 {
    missing.min(total.saturating_sub(allocated(part)))
}

/// The space a file takes up on its disk; 0 if there is none or it can't be
/// told. A partial file has its full length from the start, and on some file
/// systems (HFS+, exFAT, NTFS) all of its room too.
///
/// It asks the disk, like [`free_space`].
pub fn allocated(path: impl AsRef<Path>) -> u64 {
    allocated_to(path.as_ref())
}

#[cfg(unix)]
fn allocated_to(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    // In units of 512 bytes, whatever the disk's own blocks are.
    std::fs::metadata(path).map_or(0, |m| m.blocks().saturating_mul(512))
}

/// Windows gives a file its whole length on the disk, unless it was made
/// sparse or is compressed. The engine does neither, but a folder can have
/// compression turned on.
#[cfg(windows)]
fn allocated_to(path: &Path) -> u64 {
    use std::os::windows::fs::MetadataExt;
    const SPARSE_OR_COMPRESSED: u32 = 0x200 | 0x800;
    std::fs::metadata(path).map_or(0, |m| match m.file_attributes() & SPARSE_OR_COMPRESSED {
        0 => m.len(),
        _ => 0,
    })
}

#[cfg(not(any(unix, windows)))]
fn allocated_to(_: &Path) -> u64 {
    0
}

/// The error for a failed write to the partial file: a full disk, with the
/// numbers for the `missing` bytes, or what the system said.
pub(crate) fn write_error(e: io::Error, part: &Path, missing: u64) -> EngineError {
    if e.kind() != io::ErrorKind::StorageFull {
        return e.into();
    }
    EngineError::DiskFull {
        needed: missing.saturating_add(RESERVE),
        free: free_space(part).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "allmedia-engine-room-{name}-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn free_space_is_that_of_the_nearest_folder() {
        let dir = TempDir::new("nearest");
        let file = dir.0.join("file");
        std::fs::write(&file, "x").unwrap();
        // Other programs write to the disk between two looks at it.
        let near = |a: u64, b: u64| a.abs_diff(b) < 1024 * MIB;
        let here = free_space(&dir.0).unwrap();
        assert!(here > 0);
        assert!(near(free_space(dir.0.join("a/b/c.part")).unwrap(), here));
        assert!(near(free_space(&file).unwrap(), here));
        assert!(free_space("not/there/c.part").unwrap() > 0);
        assert!(free_space("c.part").unwrap() > 0);
    }

    #[test]
    fn what_is_needed_includes_a_reserve() {
        assert!(fits(MIB, MIB + RESERVE).is_ok());
        let Err(EngineError::DiskFull { needed, free }) = fits(MIB, MIB + RESERVE - 1) else {
            panic!("it must not fit");
        };
        assert_eq!((needed, free), (MIB + RESERVE, MIB + RESERVE - 1));
        assert!(fits(u64::MAX, u64::MAX - 1).is_err());
    }

    #[test]
    fn holes_in_a_partial_file_still_have_to_be_stored() {
        let dir = TempDir::new("sparse");
        let part = dir.0.join("a.part");
        assert_eq!(to_store(&part, 100 * MIB, 100 * MIB), 100 * MIB);
        let file = std::fs::File::create(&part).unwrap();
        file.set_len(100 * MIB).unwrap();
        if allocated(&part) >= 100 * MIB {
            // This disk has set the space aside.
            assert_eq!(to_store(&part, 100 * MIB, 30 * MIB), 0);
        } else {
            assert_eq!(to_store(&part, 100 * MIB, 30 * MIB), 30 * MIB);
        }
    }

    #[test]
    fn space_a_file_has_already_is_not_needed_again() {
        let dir = TempDir::new("stored");
        let part = dir.0.join("a.part");
        std::fs::write(&part, vec![1; 4 * MIB as usize]).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&part).unwrap();
        file.sync_all().unwrap();
        // Written over from the start: its 4 MiB are free for that.
        assert!(to_store(&part, 5 * MIB, 5 * MIB) <= MIB);
    }

    #[test]
    fn only_a_full_disk_is_reported_as_one() {
        let here = std::env::temp_dir();
        let full = write_error(io::ErrorKind::StorageFull.into(), &here, 5);
        assert!(
            matches!(full, EngineError::DiskFull { needed, .. } if needed == 5 + RESERVE),
            "{full:?}"
        );
        let other = write_error(io::ErrorKind::PermissionDenied.into(), &here, 5);
        assert!(matches!(other, EngineError::Io(_)), "{other:?}");
    }
}
