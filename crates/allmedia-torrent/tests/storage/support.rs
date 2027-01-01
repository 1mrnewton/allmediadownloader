//! Torrents made on the spot, and folders to save them in.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::{BLOCK_SIZE, Bitfield, Block};
use allmedia_torrent::storage::{CheckProgress, DiskStorage, Error, Storage};
use allmedia_torrent::{Info, InfoHash};

use crate::common::Random;

/// A torrent and what is in it.
pub(crate) struct Torrent {
    pub(crate) info: Info,
    /// All files laid end to end.
    pub(crate) data: Vec<u8>,
    /// By number. Padding is in it, as zeros.
    pub(crate) files: Vec<Vec<u8>>,
}

/// The end of a path that marks padding here.
pub(crate) const PADDING: &str = ".pad";

impl Torrent {
    /// A folder named `name` with files of random bytes: `/` in a path parts
    /// the folders, and a path that ends in [`PADDING`] is padding.
    pub(crate) fn new(name: &str, piece_length: usize, files: &[(&str, usize)]) -> Self {
        let mut random = Random::new(files.len() as u64);
        let files: Vec<(&str, Vec<u8>)> = files
            .iter()
            .map(|(path, length)| {
                let byte = |_| match path.ends_with(PADDING) {
                    true => 0,
                    false => random.byte(),
                };
                (*path, (0..*length).map(byte).collect())
            })
            .collect();
        let entries = files.iter().map(|(path, data)| {
            let mut entry = vec![
                ("length", Item::from(data.len() as i64)),
                ("path", Item::list(path.split('/').map(Item::from))),
            ];
            if path.ends_with(PADDING) {
                entry.push(("attr", Item::from("p")));
            }
            Item::dict(entry)
        });
        let entries = Item::list(entries);
        let files: Vec<Vec<u8>> = files.into_iter().map(|(_, data)| data).collect();
        let data = files.concat();
        let info = info(name, piece_length, &data, ("files", entries));
        Self { info, data, files }
    }

    /// One file of random bytes.
    pub(crate) fn single(name: &str, piece_length: usize, length: usize) -> Self {
        let mut random = Random::new(length as u64);
        let data: Vec<u8> = (0..length).map(|_| random.byte()).collect();
        let info = info(
            name,
            piece_length,
            &data,
            ("length", Item::from(length as i64)),
        );
        Self {
            info,
            files: vec![data.clone()],
            data,
        }
    }

    /// The blocks of a piece, in order.
    pub(crate) fn blocks(&self, piece: u32) -> Vec<Block> {
        let size = self.info.piece_size(piece as usize).unwrap() as u32;
        (0..size)
            .step_by(BLOCK_SIZE as usize)
            .map(|begin| Block {
                index: piece,
                begin,
                length: BLOCK_SIZE.min(size - begin),
            })
            .collect()
    }

    pub(crate) fn pieces(&self) -> std::ops::Range<u32> {
        0..self.info.piece_count() as u32
    }

    pub(crate) fn data_of(&self, block: Block) -> &[u8] {
        let start = u64::from(block.index) * self.info.piece_length() + u64::from(block.begin);
        &self.data[start as usize..][..block.length as usize]
    }

    /// Writes one piece and checks it.
    pub(crate) fn fetch(&self, storage: &dyn Storage, piece: u32) {
        for block in self.blocks(piece) {
            storage.write_block(block, self.data_of(block)).unwrap();
        }
        assert!(storage.verify(piece).unwrap(), "piece {piece}");
    }

    /// Writes every piece that is wanted and not there, and gives their
    /// numbers.
    pub(crate) fn fetch_wanted(&self, storage: &dyn Storage) -> Vec<u32> {
        let have = storage.have();
        let missing: Vec<u32> = storage
            .wanted()
            .iter()
            .filter(|piece| !have.get(*piece))
            .collect();
        for piece in &missing {
            self.fetch(storage, *piece);
        }
        missing
    }

    /// Saves the files as they should be below `root`, without a storage.
    pub(crate) fn save(&self, root: &Path) {
        for (file, data) in self.files.iter().enumerate() {
            if let Some(path) = self.info.safe_path(file) {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, data).unwrap();
            }
        }
    }
}

fn info(name: &str, piece_length: usize, data: &[u8], content: (&str, Item)) -> Info {
    let hashes: Vec<u8> = data
        .chunks(piece_length)
        .flat_map(|piece| *InfoHash::of(piece).as_bytes())
        .collect();
    let info = Item::dict([
        ("name", Item::from(name)),
        ("piece length", Item::from(piece_length as i64)),
        ("pieces", Item::from(hashes)),
        content,
    ]);
    Info::from_bytes(&info.encode()).unwrap()
}

/// Checks everything, and gives how many pieces had to be read as well.
pub(crate) fn check(storage: &dyn Storage) -> (Bitfield, u32) {
    counting(|progress| storage.check(progress, &AtomicBool::new(false)))
}

/// Runs a check and gives how many pieces it read.
pub(crate) fn counting(
    check: impl FnOnce(&mut dyn FnMut(CheckProgress)) -> Result<Bitfield, Error>,
) -> (Bitfield, u32) {
    let mut last = None;
    let pieces = check(&mut |progress| last = Some(progress)).unwrap();
    let last = last.unwrap();
    assert_eq!(last.done, last.total);
    (pieces, last.hashed)
}

pub(crate) fn missing(pieces: &Bitfield) -> Vec<u32> {
    pieces.iter_missing().collect()
}

/// A folder of a test, deleted at its end. The torrents go into a folder in
/// it, so that anything written beside that one is noticed.
pub(crate) struct Folder {
    outer: PathBuf,
}

impl Folder {
    pub(crate) fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("storage-{}-{number}", std::process::id());
        let outer = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&outer);
        fs::create_dir_all(outer.join("root")).unwrap();
        Self { outer }
    }

    pub(crate) fn outer(&self) -> &Path {
        &self.outer
    }

    /// The download folder.
    pub(crate) fn root(&self) -> PathBuf {
        self.outer.join("root")
    }

    /// Everything in the outer folder: paths with `/`, and the content of
    /// files. Folders and links have none.
    pub(crate) fn everything(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.outer.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let kind = fs::symlink_metadata(&path).unwrap();
                let relative = path.strip_prefix(&self.outer).unwrap();
                let name = relative.to_str().unwrap().replace('\\', "/");
                found.insert(name, kind.is_file().then(|| fs::read(&path).unwrap()));
                if kind.is_dir() {
                    folders.push(path);
                }
            }
        }
        found
    }

    /// The names of the files below the download folder.
    pub(crate) fn files(&self) -> Vec<String> {
        self.everything()
            .into_iter()
            .filter(|(_, content)| content.is_some())
            .filter_map(|(path, _)| path.strip_prefix("root/").map(str::to_owned))
            .collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.outer);
    }
}

/// The files that were left unfinished in a saved state.
pub(crate) fn left_in_part(storage: &DiskStorage, saved: &[u8]) -> Vec<usize> {
    let since = storage.since(saved).unwrap();
    let left = since.map(|since| since.left_in_part(|piece| storage.verify(piece)).unwrap());
    left.unwrap_or_default()
}
