//! What can go wrong between pieces and files.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::peer::Block;

/// Why the storage did not do what it was asked.
///
/// The first group is about the question: a block that does not fit, a piece
/// that is not there to be read. Nothing was written or read. The second is
/// about the names in a torrent and what already stands in the folder. The
/// third is about the disk; each of those names the path.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The torrent has no piece of this number.
    NoSuchPiece(u32),
    /// The block has no bytes, or bytes past the end of its piece.
    OutsidePiece {
        /// The block.
        block: Block,
        /// How long its piece is.
        piece_size: u64,
    },
    /// The data given for a block is not as long as the block.
    WrongLength {
        /// The block.
        block: Block,
        /// How many bytes were given.
        actual: usize,
    },
    /// No selected file has a byte in this piece, so it is not kept.
    NotWanted(u32),
    /// The piece is complete and checked, and is not written again. That is
    /// ordinary when the last blocks were asked of several peers at once.
    AlreadyVerified(u32),
    /// The piece has not been checked, so it is not given to anyone.
    NotVerified(u32),
    /// Pieces of this many bytes cannot be exchanged: a peer names a place
    /// in a piece with 32 bits.
    PieceTooLong(u64),

    /// The file would be the same as another file of the torrent, or as a
    /// folder of it, on a disk that takes upper and lower case, or two
    /// Unicode spellings of one text, for the same name.
    SamePlace {
        /// The number of the file.
        file: usize,
        /// Its path in the download folder.
        path: PathBuf,
    },
    /// A symbolic link stands in the path. It could lead anywhere, so it is
    /// not followed.
    Symlink(PathBuf),
    /// Something other than a folder stands where a folder must be.
    NotAFolder(PathBuf),
    /// Something other than a file stands where a file must be.
    NotAFile(PathBuf),
    /// A file that the torrent has not made is where it has to make one. It is
    /// left as it is. Only from [`DiskStorage::open_among`].
    ///
    /// [`DiskStorage::open_among`]: super::DiskStorage::open_among
    InTheWay(PathBuf),
    /// Every name the side file can have is taken by something else, which is
    /// left alone.
    NotOurs(PathBuf),

    /// The disk is full, or the user's share of it is.
    DiskFull(PathBuf),
    /// Reading or writing here is not allowed.
    NoPermission(PathBuf),
    /// The file is gone, or shorter than what was written to it.
    Missing(PathBuf),
    /// Any other failure of the disk.
    Io {
        /// Where.
        path: PathBuf,
        /// What the system said.
        source: io::Error,
    },

    /// The check was called off. What it had found until then holds.
    Cancelled,
}

impl Error {
    /// Sorts what the system said about `path`.
    pub(super) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        let path = path.into();
        match source.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::DiskFull(path),
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                Self::NoPermission(path)
            }
            io::ErrorKind::NotFound => Self::Missing(path),
            _ => Self::Io { path, source },
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchPiece(piece) => write!(f, "the torrent has no piece {piece}"),
            Self::OutsidePiece { block, piece_size } => write!(
                f,
                "{} bytes at {} do not lie in piece {}, which has {piece_size}",
                block.length, block.begin, block.index
            ),
            Self::WrongLength { block, actual } => write!(
                f,
                "{actual} bytes were given for a block of {} in piece {}",
                block.length, block.index
            ),
            Self::NotWanted(piece) => write!(f, "no selected file needs piece {piece}"),
            Self::AlreadyVerified(piece) => write!(f, "piece {piece} is already complete"),
            Self::NotVerified(piece) => write!(f, "piece {piece} is not complete"),
            Self::PieceTooLong(length) => {
                write!(f, "pieces of {length} bytes cannot be exchanged")
            }
            Self::SamePlace { path, .. } => write!(
                f,
                "\"{}\" would be the same file or folder as another one of the torrent",
                path.display()
            ),
            Self::Symlink(path) => write!(
                f,
                "\"{}\" is a symbolic link, which is not followed",
                path.display()
            ),
            Self::NotAFolder(path) => write!(f, "\"{}\" is not a folder", path.display()),
            Self::NotAFile(path) => write!(f, "\"{}\" is not a file", path.display()),
            Self::InTheWay(path) => write!(
                f,
                "\"{}\" is there already, and is not from this torrent",
                path.display()
            ),
            Self::NotOurs(path) => write!(
                f,
                "\"{}\" belongs to something else and is in the way",
                path.display()
            ),
            Self::DiskFull(path) => {
                write!(f, "no space left on the disk for \"{}\"", path.display())
            }
            Self::NoPermission(path) => {
                write!(f, "no permission to use \"{}\"", path.display())
            }
            Self::Missing(path) => write!(f, "\"{}\" is missing or cut short", path.display()),
            Self::Io { path, source } => write!(f, "\"{}\": {source}", path.display()),
            Self::Cancelled => f.write_str("the check was cancelled"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ways_a_disk_fails_are_told_apart() {
        let sorted = |kind: io::ErrorKind| Error::io("folder/file", kind.into());
        assert!(matches!(
            sorted(io::ErrorKind::StorageFull),
            Error::DiskFull(_)
        ));
        assert!(matches!(
            sorted(io::ErrorKind::QuotaExceeded),
            Error::DiskFull(_)
        ));
        assert!(matches!(
            sorted(io::ErrorKind::PermissionDenied),
            Error::NoPermission(_)
        ));
        assert!(matches!(
            sorted(io::ErrorKind::ReadOnlyFilesystem),
            Error::NoPermission(_)
        ));
        assert!(matches!(sorted(io::ErrorKind::NotFound), Error::Missing(_)));
        let other = sorted(io::ErrorKind::FileTooLarge);
        assert!(std::error::Error::source(&other).is_some());
        for kind in [
            io::ErrorKind::StorageFull,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::NotFound,
            io::ErrorKind::FileTooLarge,
        ] {
            assert!(sorted(kind).to_string().contains("\"folder/file\""));
        }
    }
}
