//! Where the files of a torrent go, and their removal. All of this waits for
//! the disk: call it on a thread made for that.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, Metadata},
    hash::Hash,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

use allmedia_torrent::{
    Info, InfoHash,
    peer::{BLOCK_SIZE, Bitfield, Block},
    storage::{DiskStorage, Error, Layout, Note, Owner, Owners, Selection, Since, Storage},
};
use tracing::warn;

use super::{
    failures,
    record::{Marks, OnDisk, Origin, Origins, Proof, Proofs, Told},
};
use crate::{Failure, saved::FileMark};

/// Where the files of a torrent go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    /// The folder in which the torrent has its file, or its folder.
    pub(crate) root: PathBuf,
    /// That file or folder.
    pub(crate) dest: PathBuf,
    /// All wanted files are there already, and they are right.
    pub(crate) is_adopted: bool,
    /// `root` is a folder for this torrent alone.
    pub(crate) is_apart: bool,
    /// What is known about the files, if they were checked.
    pub(crate) resume: Vec<u8>,
    /// Those of the folders of the torrent that are there already, in `root`.
    pub(crate) folders: Vec<PathBuf>,
}

impl Place {
    /// Nothing is there, or all that is wanted.
    pub(crate) fn origins(&self, marks: &Marks) -> Origins {
        let found = marks.wanted().filter(|_| self.is_adopted);
        found.map(|file| (file, Origin::Found)).collect()
    }
}

/// The name the torrent has in its folder: that of its file, or of the folder
/// with its files.
pub(crate) fn name_on_disk(info: &Info) -> Option<PathBuf> {
    let path = (0..info.files().len()).find_map(|file| info.safe_path(file))?;
    path.components().next().map(|name| Path::new(&name).into())
}

/// Finds a place in `folder`, in which nothing is made yet.
///
/// Something that has the name already is left alone, unless it is just what
/// is to be downloaded: then the torrent has its files, and is there to be
/// sent. If not, the torrent gets a folder of its own, for its files must keep
/// their names. `others` are the places of the other jobs.
pub(crate) fn find(
    folder: &Path,
    info: &Info,
    marks: &Marks,
    others: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<Place, Failure> {
    let nameless = || failures::of_storage(&Error::NotAFile(folder.to_owned()));
    let name = name_on_disk(info).ok_or_else(nameless)?;
    let place = |root: &Path, is_adopted, resume| Place {
        root: root.to_owned(),
        dest: root.join(&name),
        is_adopted,
        is_apart: root != folder,
        resume,
        folders: match is_adopted {
            true => folders_there(root, info),
            false => Vec::new(),
        },
    };
    let dest = folder.join(&name);
    let is_others = others.iter().any(|other| is_same(other, &dest));
    if !is_others && !exists(&dest) {
        return Ok(place(folder, false, Vec::new()));
    }
    if !is_others && let Some(state) = complete(folder, info, marks, cancel)? {
        return Ok(place(folder, true, state));
    }
    let stem = match info.is_single_file() {
        true => name.file_stem(),
        false => name.file_name(),
    };
    let stem = stem.unwrap_or_default().to_string_lossy();
    let apart = (1_u32..).map(|n| folder.join(format!("{stem} ({n})")));
    let mut free = apart.filter(|root| {
        let is_in = |other: &PathBuf| other.ancestors().any(|other| is_same(other, root));
        !exists(root) && !others.iter().any(is_in)
    });
    let root = free.next().ok_or_else(nameless)?;
    Ok(place(&root, false, Vec::new()))
}

/// The folders of the torrent that are in `root`, as they are named there.
fn folders_there(root: &Path, info: &Info) -> Vec<PathBuf> {
    let is_there = |folder: &PathBuf| exists(&root.join(folder));
    folders(info).into_iter().filter(is_there).collect()
}

/// The folders that the files of a torrent are in, but for the one that the
/// torrent is in.
fn folders(info: &Info) -> BTreeSet<PathBuf> {
    let files = (0..info.files().len()).filter_map(|file| info.safe_path(file));
    let mut folders = BTreeSet::new();
    for path in files {
        for folder in path.ancestors().skip(1).filter(|folder| depth(folder) > 0) {
            // Then those that it is in are there too.
            if !folders.insert(folder.to_owned()) {
                break;
            }
        }
    }
    folders
}

/// Also where only upper and lower case differ: that is one name for most
/// disks.
fn is_same(one: &Path, other: &Path) -> bool {
    one == other || one.to_string_lossy().to_lowercase() == other.to_string_lossy().to_lowercase()
}

/// Whether anything has this name.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// If all wanted files are in `root` and right: what is known about them.
/// Nothing is written.
fn complete(
    root: &Path,
    info: &Info,
    marks: &Marks,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, Failure> {
    let has_length = |file: usize| {
        let length = info.files().get(file).map(|file| file.length());
        let found = info.safe_path(file).and_then(|path| {
            let found = fs::symlink_metadata(root.join(path)).ok()?;
            found.is_file().then_some(found.len())
        });
        found.is_some() && found == length
    };
    if !marks.wanted().all(has_length) {
        return Ok(None);
    }
    // Nothing of an earlier download gets into them.
    let owners = Owners::new(info.files().iter().map(|_| Owner::User), |_, _| ());
    let Ok(storage) = DiskStorage::open_among(root, info, marks.selection(), owners) else {
        return Ok(None);
    };
    match storage.check(&mut |_| (), cancel) {
        Ok(_) if is_complete(&storage) => Ok(storage.save_state().ok()),
        Err(e @ Error::Cancelled) => Err(failures::of_storage(&e)),
        Ok(_) | Err(_) => Ok(None),
    }
}

/// Whether every piece of the wanted files is there.
pub(crate) fn is_complete(storage: &DiskStorage) -> bool {
    let have = storage.have();
    storage.wanted().iter().all(|piece| have.get(piece))
}

/// What is known of the pieces of a torrent that does not run, without
/// reading its files: what was saved, as far as they have not changed since.
/// `None` where nothing can be said.
pub(crate) fn pieces(root: &Path, info: &Info, saved: &[u8]) -> Option<Bitfield> {
    if saved.is_empty() {
        return None;
    }
    // With no file selected nothing is written: of those that are, it would
    // take the bytes out of the side file.
    let storage = DiskStorage::open(root, info, Selection::only([])).ok()?;
    // Called off before its first piece: what is believed holds.
    match storage.resume(saved, &mut |_| (), &AtomicBool::new(true)) {
        Ok(_) | Err(Error::Cancelled) => Some(storage.have()),
        Err(_) => None,
    }
}

/// The bytes of the pieces that the wanted files need and that are not there.
pub(crate) fn missing(info: &Info, marks: &Marks, have: &Bitfield) -> u64 {
    let layout = Layout::new(info);
    let (mut bytes, mut next) = (0, 0);
    for file in marks.wanted() {
        // The files are in order, and the first piece can be that of the one
        // before.
        let pieces = layout.pieces_of(file);
        for piece in pieces.start.max(next)..pieces.end {
            let size = layout.piece_size(piece).unwrap_or(0);
            bytes += if have.get(piece) { 0 } else { size };
        }
        next = next.max(pieces.end);
    }
    bytes
}

/// The longest piece that is read to see whether a file is right. Hardly any
/// torrent has pieces of more than 32 MiB.
const LONGEST_PIECE: u64 = 64 << 20;

/// What is known about the files of a torrent before anybody looks at them.
#[derive(Debug, Clone)]
pub(crate) struct Past {
    pub(crate) origins: Origins,
    pub(crate) proofs: Proofs,
    /// The state of the storage when it was last saved.
    pub(crate) saved: Vec<u8>,
    /// Nothing was written since then. Not so if the app was cut off.
    pub(crate) is_last: bool,
}

/// Compares what is at the places of the files with what is known about them.
///
/// Files can share a piece, by the thousand, and to see whether it is right
/// all of them are read. So whatever is found out about a piece or a file is
/// found out once and kept: the work grows with the bytes, and not with the
/// files times the files.
///
/// That makes it a sight of one moment. It is for one look at the files, and
/// must be gone before anything is written to them or deleted. Somebody else
/// can change one meanwhile, and nothing here would notice. So how a file is
/// ([`at`](Self::at)) is asked before anything of it is read: whoever goes on
/// with that has only to see that the file is still like that.
struct Sight<'a> {
    root: &'a Path,
    storage: &'a DiskStorage,
    info: &'a Info,
    past: &'a Past,
    /// What is at the place of each file. `None` for one that has none.
    found: Vec<Option<io::Result<Metadata>>>,
    /// `None` if there is no saved state.
    since: Option<Since<'a>>,
    /// Bytes of some files are not in the file itself.
    has_side_file: bool,
    /// Ends the reading of files.
    cancel: &'a AtomicBool,
    /// The pieces, and whether they are right.
    right: Known<u32, Result<bool, Rc<Error>>>,
    /// Those that are not, and whether they lack a block.
    lacking: Known<u32, Result<bool, Rc<Error>>>,
    /// See [`Causes`].
    causes: RefCell<HashMap<u32, Causes>>,
    /// See [`is_written_to`](Self::is_written_to).
    written_to: Known<usize, Result<bool, Rc<Error>>>,
    /// See [`is_right`](Self::is_right).
    whole: Known<usize, Result<bool, Failure>>,
    /// Each piece as often as the storage was asked about it.
    #[cfg(test)]
    verified: RefCell<Vec<u32>>,
}

#[cfg(test)]
impl Drop for Sight<'_> {
    fn drop(&mut self) {
        tests::note_sight(self);
    }
}

/// What was found out, for the next one who asks. An error is one of the
/// answers: a file that can't be read is not tried again for each of those
/// that share a piece with it.
type Known<K, V> = RefCell<HashMap<K, V>>;

fn once<K: Copy + Eq + Hash, V: Clone>(known: &Known<K, V>, of: K, look: impl FnOnce() -> V) -> V {
    if let Some(known) = known.borrow().get(&of) {
        return known.clone();
    }
    let found = look();
    known.borrow_mut().insert(of, found.clone());
    found
}

/// The files that can be the reason why a piece is not right.
#[derive(Default)]
struct Causes {
    files: Vec<usize>,
    /// So many of the files of the piece were looked at.
    looked_at: usize,
    /// That is all of them.
    is_all: bool,
}

impl<'a> Sight<'a> {
    fn new(
        root: &'a Path,
        storage: &'a DiskStorage,
        info: &'a Info,
        past: &'a Past,
        cancel: &'a AtomicBool,
    ) -> Result<Self, Error> {
        let at = |file: usize| {
            let path = info.safe_path(file)?;
            Some(fs::symlink_metadata(root.join(path)))
        };
        // Before anything else, also before they are held against the state.
        let found = (0..info.files().len()).map(at).collect();
        Ok(Self {
            root,
            storage,
            info,
            past,
            found,
            since: storage.since(&past.saved)?,
            has_side_file: storage.side_file().is_some(),
            cancel,
            right: Known::default(),
            lacking: Known::default(),
            causes: RefCell::default(),
            written_to: Known::default(),
            whole: Known::default(),
            #[cfg(test)]
            verified: RefCell::default(),
        })
    }

    /// What was at the place of a file before anything was read. `None` if it
    /// has no place.
    fn at(&self, file: usize) -> Option<&io::Result<Metadata>> {
        self.found.get(file)?.as_ref()
    }

    /// The same, if anything was there.
    fn found(&self, file: usize) -> Option<&Metadata> {
        self.at(file)?.as_ref().ok()
    }

    /// Whether a piece is right.
    fn is_piece_right(&self, piece: u32) -> Result<bool, Rc<Error>> {
        once(&self.right, piece, || {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled.into());
            }
            #[cfg(test)]
            self.verified.borrow_mut().push(piece);
            Ok(self.storage.verify(piece)?)
        })
    }

    /// Whether a piece that is not right lacks a block.
    fn lacks_a_block(&self, piece: u32) -> Result<bool, Rc<Error>> {
        once(&self.lacking, piece, || {
            Ok(self.storage.lacks_a_block(piece)?)
        })
    }

    /// Whether a piece was there when the state was saved.
    fn was_there(&self, piece: u32) -> bool {
        let since = self.since.as_ref();
        since.is_some_and(|since| since.had().get(piece))
    }

    /// Whether a file is as it was in the saved state.
    fn is_as_saved(&self, file: usize) -> bool {
        let since = self.since.as_ref();
        since.is_some_and(|since| !since.is_changed(file))
    }

    /// Whether `found` is known to be another file than the one that the
    /// torrent has made.
    fn is_other(&self, file: usize, found: &Metadata) -> bool {
        let proof = self.past.proofs.get(&file);
        proof.is_some_and(|proof| !proof.is_of(found))
    }

    /// Whether the app was cut off right after it had made this file, or right
    /// before. Asked about one that is [no other](Self::is_other), so there is
    /// nothing in it.
    fn is_just_made(&self, file: usize) -> bool {
        self.past.proofs.get(&file) == Some(&Proof::Making)
    }

    /// The piece in which a file of this length ends in the middle of a block,
    /// and before its own end.
    fn cut_piece(&self, file: usize, length: u64) -> Option<u32> {
        let offset = self.info.files().get(file)?.offset();
        let end = offset + length;
        let is_in = 0 < length && length < self.storage.layout().file_length(file);
        let in_piece = end % self.info.piece_length();
        let is_cut = is_in && !in_piece.is_multiple_of(BLOCK_SIZE.into());
        (is_cut.then(|| end / self.info.piece_length())).and_then(|piece| piece.try_into().ok())
    }

    /// Whether `found` is a file that the torrent has made and not finished,
    /// with nothing in it from anybody else, as far as that can be told: see
    /// [`Rest`].
    fn is_unfinished(&self, file: usize, found: &Metadata) -> Result<bool, Rc<Error>> {
        if !self.past.proofs.contains_key(&file) {
            return Ok(self.past.is_last && self.is_as_saved(file));
        }
        if self.is_other(file, found) {
            return Ok(false);
        }
        if self.is_just_made(file) || self.is_as_saved(file) {
            return Ok(true);
        }
        if self.past.is_last && self.since.is_some() {
            return self.still_has(file);
        }
        // The torrent has written to it since.
        Ok(self.rest(file, found)? != Rest::Theirs)
    }

    /// Looks at all of a file that the torrent has made, by its proof, and
    /// that was not finished when the app was cut off.
    fn rest(&self, file: usize, found: &Metadata) -> Result<Rest, Rc<Error>> {
        let layout = self.storage.layout();
        // Its length can say enough, and then nothing is read.
        if found.len() > layout.file_length(file) {
            return Ok(Rest::Theirs);
        }
        if let Some(piece) = self.cut_piece(file, found.len())
            // The app can have been cut off while bytes were on their way from
            // the side file. There they still are.
            && !(self.has_side_file && self.is_piece_right(piece)?)
        {
            return Ok(Rest::Theirs);
        }
        let (mut rest, mut has_any, mut has_spoilt) = (Rest::Whole, false, false);
        for piece in layout.pieces_of(file) {
            if self.is_piece_right(piece)? {
                has_any = true;
            } else if !self.was_there(piece) && self.lacks_a_block(piece)? {
                rest = Rest::Part;
            } else if self.is_spoilt_by_another(piece, file)? {
                has_spoilt = true;
            } else {
                return Ok(Rest::Theirs);
            }
        }
        Ok(match has_spoilt && !has_any {
            true => Rest::Theirs,
            false => rest,
        })
    }

    /// Whether this piece, which is not right, can be so because of another
    /// file that has a part of it.
    fn is_spoilt_by_another(&self, piece: u32, file: usize) -> Result<bool, Rc<Error>> {
        let mut known = self.causes.borrow_mut().remove(&piece).unwrap_or_default();
        let is_spoilt = self.has_another_cause(&mut known, piece, file);
        self.causes.borrow_mut().insert(piece, known);
        is_spoilt
    }

    /// Goes over the files of the piece only as far as nobody has yet. At most
    /// one of the causes is `file` itself, so the second is enough for all.
    fn has_another_cause(
        &self,
        known: &mut Causes,
        piece: u32,
        file: usize,
    ) -> Result<bool, Rc<Error>> {
        let is_another = |cause: &usize| *cause != file;
        if known.files.iter().any(is_another) || known.is_all {
            return Ok(known.files.iter().any(is_another));
        }
        let spans = self.storage.layout().spans(piece, 0..u64::MAX);
        for span in spans.skip(known.looked_at) {
            let is_cause = !span.is_empty() && self.is_cause(piece, span.file)?;
            known.looked_at += 1;
            if is_cause {
                known.files.push(span.file);
                if is_another(&span.file) {
                    return Ok(true);
                }
            }
        }
        known.is_all = true;
        Ok(false)
    }

    /// Whether a piece that is not right can be so because of this file:
    /// somebody has deleted it, changed it after it was complete, or written
    /// into it before.
    fn is_cause(&self, piece: u32, file: usize) -> Result<bool, Rc<Error>> {
        let Some(found) = self.found(file) else {
            // Unless its bytes are in the side file.
            return self.lacks_a_block(piece);
        };
        let proof = self.past.proofs.get(&file);
        Ok(match self.past.origins.of(file) {
            _ if self.is_as_saved(file) => false,
            Origin::Whole => proof.is_none_or(|proof| !proof.is_whole(found)),
            Origin::Found => true,
            Origin::Made => self.is_other(file, found) || self.is_written_to(file, found)?,
            Origin::Unknown => false,
        })
    }

    /// Whether an unfinished file shows that somebody has written to it: by
    /// its length, or in a piece that is all its own. What is in a piece that
    /// it shares can be the work of another file.
    fn is_written_to(&self, file: usize, found: &Metadata) -> Result<bool, Rc<Error>> {
        let layout = self.storage.layout();
        let length = found.len();
        if length > layout.file_length(file) || self.cut_piece(file, length).is_some() {
            return Ok(true);
        }
        once(&self.written_to, file, || {
            for piece in layout.pieces_of(file) {
                let mut spans = layout.spans(piece, 0..u64::MAX);
                let is_its_own = spans.all(|span| span.file == file || span.is_empty());
                if is_its_own
                    && !self.is_piece_right(piece)?
                    && (self.was_there(piece) || !self.lacks_a_block(piece)?)
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    /// Whether `found` is a file that the torrent has made and that was never
    /// complete, as the torrent has left it. `in_part` are those of which the
    /// saved state says so.
    fn is_useless(
        &self,
        file: usize,
        found: &Metadata,
        in_part: &HashSet<usize>,
    ) -> Result<bool, Rc<Error>> {
        if self.is_other(file, found) {
            return Ok(false);
        }
        if self.is_just_made(file) {
            // One that is to be empty is complete.
            return Ok(self.storage.layout().file_length(file) > 0);
        }
        if self.past.is_last {
            return Ok(in_part.contains(&file));
        }
        if !self.past.proofs.contains_key(&file) {
            return Ok(false);
        }
        Ok(in_part.contains(&file) || self.rest(file, found)? == Rest::Part)
    }

    /// Whether `found` is a file that the torrent has finished, and as it was
    /// then. Its time may be another.
    fn is_whole(&self, file: usize, found: &Metadata) -> Result<bool, Failure> {
        if self.is_other(file, found) {
            return Ok(false);
        }
        let proof = self.past.proofs.get(&file);
        if self.is_as_saved(file) || proof.is_some_and(|proof| proof.is_whole(found)) {
            return Ok(true);
        }
        let still_has = || self.still_has(file).map_err(|e| failures::of_storage(&e));
        Ok(proof.is_some() && (self.is_right(file, found)? || still_has()?))
    }

    /// Whether a file still has what it had when the state was saved, and
    /// nothing else.
    fn still_has(&self, file: usize) -> Result<bool, Rc<Error>> {
        match &self.since {
            Some(since) => since.still_has(file, |piece| self.is_piece_right(piece)),
            None => Ok(false),
        }
    }

    /// Whether `found` is this file of the torrent, byte for byte. `false`
    /// also if that can't be told, because a piece that it shares with other
    /// files is not there.
    fn is_right(&self, file: usize, found: &Metadata) -> Result<bool, Failure> {
        if !found.is_file() || found.len() != self.storage.layout().file_length(file) {
            return Ok(false);
        }
        once(&self.whole, file, || self.has_right_bytes(file))
    }

    fn has_right_bytes(&self, file: usize) -> Result<bool, Failure> {
        let layout = self.storage.layout();
        let Some(path) = self.info.safe_path(file) else {
            return Ok(false);
        };
        let path = self.root.join(path);
        let unreadable = |e: io::Error| {
            let words = format!("couldn't read {}: {e}", path.display());
            Failure::disk((&e).into(), words)
        };
        let mut content = fs::File::open(&path).map_err(unreadable)?;
        if content.metadata().map_err(unreadable)?.len() != layout.file_length(file) {
            return Ok(false);
        }
        for piece in layout.pieces_of(file) {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(failures::of_storage(&Error::Cancelled));
            }
            let size = layout.piece_size(piece).unwrap_or(0);
            let (Some(span), true) = (layout.span_of(piece, file), size <= LONGEST_PIECE) else {
                return Ok(false);
            };
            let is_shared = span.at.end - span.at.start != size;
            if is_shared && !self.is_piece_right(piece).unwrap_or(false) {
                return Ok(false);
            }
            // Both are at most the size of the piece.
            let length = (span.at.end - span.at.start) as usize;
            let mut bytes = vec![0; length];
            content.read_exact(&mut bytes).map_err(unreadable)?;
            let is_good = if is_shared {
                // The bytes of its neighbours are where the storage has them,
                // and those of this file may be in the side file.
                let block = Block {
                    index: piece,
                    begin: span.at.start as u32,
                    length: length as u32,
                };
                (self.storage.read_block(block)).is_ok_and(|right| right == bytes)
            } else {
                let hash = self.info.pieces().get(piece as usize);
                hash == Some(InfoHash::of(&bytes).as_bytes())
            };
            if !is_good {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// What an unfinished file of the torrent is after a crash. Nobody knows what
/// was written to it last, so its bytes have to say.
///
/// The torrent has only right pieces there, and those that are on their way:
/// they still lack a block. A block is written at once, so the file never ends
/// in the middle of one. If a piece is anything else, somebody has written to
/// the file. So it is if a piece is not right that was there when the state
/// was saved. A piece that another file has spoilt says nothing, and then one
/// of the others has to be right.
///
/// Nobody asks this about a file that is empty and of which there is only the
/// note that it was about to be made: the app was cut off between the two, and
/// it is the torrent's. If there is anything in such a file, it is not.
///
/// That can be wrong in both directions. What somebody has written into such a
/// piece, or into one that lacks a block or has one of nothing but zeros,
/// passes for the torrent's. And these pass for theirs, so that the file stays
/// and the download does not go on with it:
///
/// - A piece that a peer has sent damaged, if the app was cut off before
///   another peer had sent it again.
/// - A piece that has come since the state was saved, if the power failed
///   before the disk had all of it, and what is lost is not whole blocks. The
///   file can then end in the middle of one, too. The state itself is saved
///   only when the disk has its pieces.
/// - A piece that is shared with another unfinished file, if somebody has
///   changed that one, but not its length, nor anything in a piece of its own.
///   Nothing says then which of the two it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rest {
    /// Somebody has written to it.
    Theirs,
    /// A piece of it is missing.
    Part,
    /// Every piece is there. Only the note of that is not.
    Whole,
}

/// What becomes of a file that the torrent has downloaded, and that somebody
/// has changed since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mending {
    /// The user is to hear of it first. Of these they have, and then tried
    /// again: if such a file is still as it was then, its damaged parts are
    /// downloaded anew.
    Asks(Told),
    /// The user has chosen other files, and that does not go together.
    Refused,
}

impl Mending {
    /// Whether the user knows that this file has changed, and how.
    fn is_agreed(&self, file: usize, now: FileMark) -> bool {
        let Self::Asks(told) = self else {
            return false;
        };
        told.iter().any(|(at, then)| *at == file && then.is(now))
    }
}

/// Why a torrent does not write to its files.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) failure: Box<Failure>,
    /// The files that are to be mended if the user tries again.
    pub(crate) told: Told,
}

impl From<Failure> for Refusal {
    fn from(failure: Failure) -> Self {
        Self {
            failure: Box::new(failure),
            told: Told::new(),
        }
    }
}

/// What there is at the places of some files.
#[derive(Debug, Default)]
pub(crate) struct Settled {
    pub(crate) origins: Vec<(usize, Origin)>,
    /// Of those that are the torrent's.
    pub(crate) proofs: Proofs,
}

/// Looks at the places of some files before the torrent writes there, and
/// says for each what is there now. Fails if something is at the place of one
/// that is wanted that is not the torrent's, nor certainly the file. So it
/// does if a wanted one that was complete has changed, but for one of the
/// torrent's if the user [agrees](Mending::Asks).
///
/// Nothing is written, so all of it is one [`Sight`]. What the torrent does to
/// its files comes later, and the storage that does it looks again at each one
/// when it opens it.
pub(crate) fn settle(
    root: &Path,
    info: &Info,
    marks: &Marks,
    files: &[usize],
    past: &Past,
    mending: &Mending,
    cancel: &AtomicBool,
) -> Result<Settled, Refusal> {
    let storage = DiskStorage::open(root, info, Selection::only([]));
    let storage = storage.map_err(|e| failures::of_storage(&e))?;
    let sight = Sight::new(root, &storage, info, past, cancel);
    let sight = sight.map_err(|e| failures::of_storage(&e))?;
    let mut settled = Settled::default();
    let of_storage = |seen: Result<bool, Rc<Error>>| seen.map_err(|e| failures::of_storage(&e));
    let (mut damaged, mut told) = (Vec::new(), Told::new());
    for &file in files {
        let (Some(path), Some(found)) = (info.safe_path(file), sight.at(file)) else {
            settled.origins.push((file, Origin::Unknown));
            continue;
        };
        let path = root.join(path);
        let is_wanted = marks.is_wanted(file);
        let was = past.origins.of(file);
        let found = match found {
            Ok(found) => Some(found),
            Err(e) if e.kind() == io::ErrorKind::NotFound || !is_wanted => None,
            Err(e) => {
                let words = format!("couldn't look at {}: {e}", path.display());
                return Err(Failure::disk(e.into(), words).into());
            }
        };
        // Whatever comes there now is not what was there.
        let Some(found) = found.filter(|_| was != Origin::Unknown || is_wanted) else {
            settled.origins.push((file, Origin::Unknown));
            continue;
        };
        let is_other = sight.is_other(file, found);
        let mut proof = past.proofs.get(&file).copied();
        let now = match was {
            Origin::Whole if sight.is_whole(file, found)? => {
                proof = Some(Proof::of(Note::Whole(found)));
                was
            }
            Origin::Made if of_storage(sight.is_unfinished(file, found))? => {
                // It is about to get its first bytes. From then on only this
                // tells it from any other.
                proof = proof.filter(|proof| *proof != Proof::Making);
                proof = proof.or(Some(Proof::of(Note::Made(found))));
                was
            }
            Origin::Found if sight.is_as_saved(file) => was,
            // Somebody has it from elsewhere.
            _ if sight.is_right(file, found)? => Origin::Found,
            Origin::Found if of_storage(sight.still_has(file))? => was,
            _ if !is_wanted => Origin::Unknown,
            Origin::Found => return Err(failures::theirs_changed(&path).into()),
            Origin::Whole if is_other => return Err(failures::replaced(&path).into()),
            Origin::Whole => {
                let mark = FileMark::of(found);
                // What was agreed to once still is when another is told of.
                told.push((file, mark));
                if !mending.is_agreed(file, mark) {
                    damaged.push(path);
                }
                was
            }
            Origin::Made | Origin::Unknown => return Err(failures::in_the_way(&path).into()),
        };
        settled.origins.push((file, now));
        if let Some(proof) = proof.filter(|_| matches!(now, Origin::Made | Origin::Whole)) {
            settled.proofs.insert(file, proof);
        }
    }
    match (damaged.first(), mending) {
        (None, _) => Ok(settled),
        (Some(path), Mending::Refused) => Err(failures::would_be_written_over(path).into()),
        (Some(_), Mending::Asks(_)) => Err(Refusal {
            failure: Box::new(failures::changed(&damaged)),
            told,
        }),
    }
}

/// Which files are there, and which of them have all of their `have` pieces.
pub(crate) fn on_disk(root: &Path, info: &Info, have: Option<&Bitfield>) -> OnDisk {
    if !root.is_dir() {
        return OnDisk::default();
    }
    let layout = Layout::new(info);
    let mut found = OnDisk {
        have: have.cloned(),
        ..OnDisk::default()
    };
    for file in 0..layout.file_count() {
        let Some(path) = info.safe_path(file) else {
            continue;
        };
        if !exists(&root.join(path)) {
            found.missing.push(file);
        } else if let Some(have) = have
            && layout.pieces_of(file).all(|piece| have.get(piece))
        {
            found.whole.push(file);
        }
    }
    found
}

/// The files of a torrent that is removed.
#[derive(Debug)]
pub(crate) struct Removal {
    pub(crate) root: PathBuf,
    pub(crate) info: Info,
    pub(crate) past: Past,
    pub(crate) is_apart: bool,
    /// The folders of the torrent that were there before it, in `root`.
    pub(crate) folders: Vec<PathBuf>,
    /// The user wants the files deleted.
    pub(crate) all: bool,
}

impl Removal {
    /// Deletes the files that the torrent has made, or else only what is of
    /// no use to anybody without it: files that were never complete, and the
    /// bytes of their neighbours. Then those of its folders that are empty, but
    /// for the ones that were there before the torrent. It does not matter what
    /// is known about the files in them: the removal can have been cut off and
    /// run another time, and nobody notes that a folder was made for a file
    /// that never came, or that somebody has deleted.
    ///
    /// No folder goes that is behind a link: the torrent has made none.
    ///
    /// What somebody else has put there stays, and so do the folders it is
    /// in, also if it has taken the place of a file of the torrent's or was
    /// written into one. And unless all is to go, so does every file that was
    /// complete once, and every other that is not just as the torrent has left
    /// it. If all was to go, the first that stays is the result.
    ///
    /// A file whose size and time are as they were counts as unchanged. For
    /// any other its bytes decide, and there is one case in which they can't:
    /// the app was cut off, the torrent has not run since, and somebody has
    /// written into the unfinished file itself, but only into pieces that
    /// were not there when the state was last saved and that lack a block, or
    /// into such as are shared with another file that has changed too. That is
    /// taken for what the torrent has left, and goes.
    ///
    /// A piece lacks a block if one of its blocks of 16 KiB is nothing but
    /// zeros, or if the file ends where a block begins. So an edited copy
    /// stays, unless every piece that was edited has a block of zeros, as disk
    /// images and files with padding do. Other content stays, unless each of
    /// its pieces lacks one: a file of 64 KiB, for one, goes if the pieces are
    /// longer than that.
    ///
    /// The app can have been cut off right after it had made a file, before it
    /// was noted which one that is. If the file is still empty, it goes too.
    /// Somebody else can have put an empty one there instead, but then nothing
    /// is lost with it. With a single byte in it, it stays.
    ///
    /// The other way round, a file that nobody has touched can stay too: see
    /// [`Rest`].
    ///
    /// `cancel` ends the reading of files. Those that nothing can be told
    /// about then stay.
    pub(crate) fn run(self, cancel: &AtomicBool) -> Option<PathBuf> {
        let Self { root, info, .. } = &self;
        // With no file selected it takes nothing out of the side file.
        let storage = DiskStorage::open(root, info, Selection::only([])).ok();
        let side_file = storage.as_ref().and_then(DiskStorage::side_file);
        let own = storage.as_ref().map(|storage| self.own(storage, cancel));
        let own = own.unwrap_or_else(|| Ok(HashMap::new()));
        let own = own.unwrap_or_else(|e| {
            warn!("couldn't find out which files are those of the torrent: {e}");
            HashMap::new()
        });
        // Nothing is asked about a piece any more: from here on files go.
        drop(storage);
        self.delete(&own, side_file)
    }

    /// Deletes these files, each only if it is still as it was seen: all of
    /// them were looked at before the first one goes, and that can take long.
    /// Then the folders that are empty.
    fn delete(
        &self,
        own: &HashMap<usize, FileMark>,
        side_file: Option<PathBuf>,
    ) -> Option<PathBuf> {
        let Self { root, info, .. } = self;
        if let Some(side_file) = side_file {
            remove_file(&side_file);
        }
        let mut left = None;
        for file in 0..info.files().len() {
            let Some(name) = info.safe_path(file) else {
                continue;
            };
            let path = root.join(name);
            let is_as_seen = |seen: &FileMark| FileMark::at(&path).is_some_and(|at| at.is(*seen));
            if own.get(&file).is_some_and(is_as_seen) {
                remove_file(&path);
            } else if self.all
                && left.is_none()
                && self.past.origins.of(file) != Origin::Unknown
                && exists(&path)
            {
                left = Some(path);
            }
        }
        let is_own = |folder: &PathBuf| !self.folders.contains(folder);
        let mut folders: Vec<PathBuf> = folders(info).into_iter().filter(is_own).collect();
        // The deepest first.
        folders.sort_by_key(|folder| std::cmp::Reverse(depth(folder)));
        for folder in folders {
            if !is_behind_link(root, &folder) {
                // One that is not empty stays.
                let _ = fs::remove_dir(root.join(folder));
            }
        }
        if self.is_apart {
            let _ = fs::remove_dir(root);
        }
        left
    }

    /// The files to delete, but for the side file, and how each of them was
    /// when it was looked at.
    fn own(
        &self,
        storage: &DiskStorage,
        cancel: &AtomicBool,
    ) -> Result<HashMap<usize, FileMark>, Rc<Error>> {
        let sight = Sight::new(&self.root, storage, &self.info, &self.past, cancel)?;
        let in_part = match &sight.since {
            Some(since) if !self.all => since.left_in_part(|piece| sight.is_piece_right(piece))?,
            _ => Vec::new(),
        };
        let in_part = in_part.into_iter().collect();
        let own = |file: usize| {
            let found = sight.found(file)?;
            let is_own = match self.past.origins.of(file) {
                Origin::Made if self.all => sight.is_unfinished(file, found).unwrap_or(false),
                Origin::Made => sight.is_useless(file, found, &in_part).unwrap_or(false),
                Origin::Whole if self.all => sight.is_whole(file, found).unwrap_or(false),
                Origin::Whole | Origin::Found | Origin::Unknown => false,
            };
            is_own.then(|| (file, FileMark::of(found)))
        };
        Ok((0..self.info.files().len()).filter_map(own).collect())
    }
}

fn depth(path: &Path) -> usize {
    let is_name = |part: &Component<'_>| matches!(part, Component::Normal(_));
    path.components().filter(is_name).count()
}

/// Whether this folder in `root`, or one of those it is in there, is a link
/// that somebody has put in its place. What is behind it is not the torrent's.
fn is_behind_link(root: &Path, folder: &Path) -> bool {
    let is_link = |part: &Path| {
        let found = fs::symlink_metadata(root.join(part));
        found.is_ok_and(|found| found.is_symlink())
    };
    let mut parts = folder.ancestors().filter(|part| depth(part) > 0);
    parts.any(is_link)
}

fn remove_file(path: &Path) {
    // Never through a link that somebody has put there.
    if !fs::symlink_metadata(path).is_ok_and(|found| found.is_file()) {
        return;
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            warn!("couldn't delete {}: {e}", path.display());
        }
        _ => {}
    }
}

/// Whether all wanted files have gone: not one is there.
pub(crate) fn are_gone(root: &Path, info: &Info, marks: &Marks) -> bool {
    let mut paths = marks.wanted().filter_map(|file| info.safe_path(file));
    !paths.any(|path| exists(&root.join(path)))
}

#[cfg(test)]
#[path = "place_tests.rs"]
mod tests;
