//! Pieces on disk: which part of which file a block belongs to, writing and
//! reading blocks, and checking pieces against their hashes.
//!
//! - [`Layout`] is the arithmetic: where the bytes of a piece are in the
//!   files. No I/O.
//! - [`Storage`] is a place for the pieces of one torrent. [`DiskStorage`]
//!   keeps them in files, [`MemoryStorage`] in memory.
//! - [`Selection`] says which files are wanted.
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//!
//! use allmedia_torrent::Metainfo;
//! use allmedia_torrent::storage::{DiskStorage, Selection, Storage};
//!
//! # fn next_block() -> Option<(allmedia_torrent::peer::Block, Vec<u8>, bool)> { None }
//! let torrent = Metainfo::from_bytes(&std::fs::read("some.torrent")?)?;
//! let storage = DiskStorage::open("Downloads", torrent.info(), Selection::all())?;
//!
//! // What an earlier download left, helped by the state it saved.
//! let saved = std::fs::read("some.state").unwrap_or_default();
//! let cancel = AtomicBool::new(false);
//! let have = storage.resume(&saved, &mut |_progress| {}, &cancel)?;
//! println!("{have:?}");
//!
//! // Blocks as peers send them, in any order.
//! while let Some((block, data, completes_its_piece)) = next_block() {
//!     storage.write_block(block, &data)?;
//!     if completes_its_piece && !storage.verify(block.index)? {
//!         // A peer sent something wrong: ask for the piece again.
//!     }
//! }
//! std::fs::write("some.state", storage.save_state()?)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Blocking
//!
//! Nothing here knows of an async runtime. Every function that touches the
//! disk blocks until the disk has answered, and checking a piece reads and
//! hashes all of it, so in async code call them on a thread that may block
//! (`tokio::task::spawn_blocking`). A storage can be shared by several such
//! threads.
//!
//! # What is trusted
//!
//! Neither the torrent nor its peers. A block is held against the length of
//! its piece before anything is written, a piece counts only after its hash
//! was right, only such pieces are read for others, and no path leads out of
//! the download folder: see [`DiskStorage`].

use std::fmt;
use std::sync::atomic::AtomicBool;

use crate::peer::{Bitfield, Block};

mod disk;
mod error;
mod handles;
mod layout;
mod memory;
mod names;
mod owners;
mod parts;
mod pieces;
mod root;
mod saved;
mod selection;
mod since;

pub use disk::DiskStorage;
pub use error::Error;
pub use layout::{Layout, Span};
pub use memory::MemoryStorage;
pub use owners::{Note, Owner, Owners};
pub use selection::Selection;
pub use since::Since;

/// Keeps the pieces of one torrent.
///
/// Every function blocks until the bytes are written or read; in async code
/// call them on a thread made for that, such as one of
/// `tokio::task::spawn_blocking`. All of them can be called from several
/// threads at once.
pub trait Storage: fmt::Debug + Send + Sync {
    /// Where the pieces are in the files.
    fn layout(&self) -> &Layout;

    /// The pieces that are there and whose hash is right, as far as
    /// [`verify`](Self::verify) and [`check`](Self::check) have found.
    fn have(&self) -> Bitfield;

    /// The pieces that have bytes of a selected file, whether they are there
    /// or not. A piece of nothing but padding is always one of them.
    fn wanted(&self) -> Bitfield;

    /// Changes which files are wanted.
    ///
    /// Pieces that are there stay. When a file is selected whose first or
    /// last bytes came along with a neighbour, they need not be asked for
    /// again. If this fails, the old selection stays, though files of the new
    /// one may have been made already.
    fn set_selection(&self, selection: Selection) -> Result<(), Error>;

    /// Writes one block, at the place it has in the files.
    ///
    /// Nothing is written if the block does not lie in its piece or is not
    /// as long as `data`, if its piece is [there
    /// already](Error::AlreadyVerified), or if [no selected
    /// file](Error::NotWanted) needs it.
    ///
    /// The bytes of padding are not kept: they are zeros, whatever a peer
    /// sends.
    fn write_block(&self, block: Block, data: &[u8]) -> Result<(), Error>;

    /// Reads one block, to give it to a peer. Only from pieces that are
    /// there and were checked.
    fn read_block(&self, block: Block) -> Result<Vec<u8>, Error>;

    /// Compares a piece with its hash, once all its blocks are written. Only
    /// if they match does the piece count as there; if not, it is to be
    /// fetched again.
    ///
    /// A piece of which something is missing is not a match and no error.
    fn verify(&self, piece: u32) -> Result<bool, Error>;

    /// Finds out which pieces are there by reading all of them, and gives
    /// what [`have`](Self::have) then gives. Nothing is created or changed.
    ///
    /// `progress` is told at the start and after each piece. Setting `cancel`
    /// ends it soon with [`Error::Cancelled`].
    fn check(
        &self,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error>;
}

/// How far a check has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckProgress {
    /// The pieces about which it is known whether they are there.
    pub done: u32,
    /// All pieces of the torrent.
    pub total: u32,
    /// The pieces that had to be read for that. A piece is not read if a part
    /// of it is missing, or if a saved state says enough about it.
    pub hashed: u32,
}
