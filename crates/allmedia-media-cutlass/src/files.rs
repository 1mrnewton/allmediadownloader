//! The files of a run: the inputs as Cutlass reads them, and the temporary
//! file the output is written to.

use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use allmedia_media::{MediaError, Progress};
use cutlass_isobmff::{Error, Source};

use crate::job::Control;

/// What every input of a run reports to: whether to stop, and how many
/// bytes have been read so far.
pub(crate) struct Watch<'a> {
    pub(crate) control: &'a Control,
    read: Cell<u64>,
    /// The size of all inputs together; zero until it is known.
    total: Cell<u64>,
    reported: Cell<Option<Instant>>,
}

/// The shortest time between two progress reports: ten a second.
const REPORT_EVERY: Duration = Duration::from_millis(100);

impl<'a> Watch<'a> {
    pub(crate) fn new(control: &'a Control) -> Self {
        Self {
            control,
            read: Cell::new(0),
            total: Cell::new(0),
            reported: Cell::new(None),
        }
    }

    /// Says how many bytes all inputs hold together. Progress is reported
    /// from here on.
    pub(crate) fn expect(&self, total: u64) {
        self.total.set(total);
    }

    /// Counts bytes read and, now and then, says how far the run is: the
    /// share of the inputs that has been read. Every byte of the inputs is
    /// read once for the copy, so that is the share of the work done. The
    /// index is read as well, and a copy may have to start over, so the
    /// share is kept just short of the whole until the run is over.
    pub(crate) fn count(&self, bytes: u64) {
        let read = self.read.get().saturating_add(bytes);
        self.read.set(read);
        let total = self.total.get();
        if total == 0 {
            return;
        }
        let now = Instant::now();
        if self
            .reported
            .get()
            .is_some_and(|last| now.duration_since(last) < REPORT_EVERY)
        {
            return;
        }
        self.reported.set(Some(now));
        let share = (read as f64 / total as f64).min(0.99);
        self.control.report(Progress::fraction(share as f32));
    }
}

/// One file of an input.
struct Part {
    path: PathBuf,
    /// Where the file starts in the whole.
    start: u64,
    len: u64,
}

/// One input as the demuxer sees it: a single file, or the pieces of a
/// stream laid end to end as if they were one file, which is what they
/// were before the stream was cut up.
pub(crate) struct Pieces<'a> {
    parts: Vec<Part>,
    len: u64,
    /// The one file that is open, by its place in `parts`. A stream can
    /// have thousands of pieces and a process only so many open files, so
    /// a piece is opened when a read reaches it and closed when a read
    /// moves on. Reads go through the pieces in order.
    open: Option<(usize, File)>,
    watch: &'a Watch<'a>,
    /// The file system's own account of the last failed read. The demuxer
    /// passes on only the kind of the failure.
    fault: Option<(PathBuf, io::Error)>,
    /// The place in `parts` of the file whose fragment was come to last, if
    /// that was since this was last asked.
    fragment: Option<usize>,
}

impl<'a> Pieces<'a> {
    /// Looks at every file, in order: each is opened once, to learn that
    /// it can be read and how long it is. A file that is not there is
    /// [`MediaError::InputMissing`].
    pub(crate) fn open(paths: &[PathBuf], watch: &'a Watch<'a>) -> Result<Self, MediaError> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut len = 0u64;
        for path in paths {
            let size = File::open(path)
                .and_then(|file| file.metadata())
                .map_err(|error| MediaError::input(path, &error))?
                .len();
            parts.push(Part {
                path: path.clone(),
                start: len,
                len: size,
            });
            len = len.saturating_add(size);
        }
        Ok(Self {
            parts,
            len,
            open: None,
            watch,
            fault: None,
            fragment: None,
        })
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// The file that holds the byte at `at`; the last file for a position
    /// past the end, where a file that is cut short is missing its bytes.
    pub(crate) fn path_at(&self, at: u64) -> Option<&Path> {
        let index = self.part_at(at).min(self.parts.len().checked_sub(1)?);
        Some(&self.parts[index].path)
    }

    /// Leaves out what the last file has from `end` on, a place in the whole.
    /// The file itself stays as it is.
    pub(crate) fn end_at(&mut self, end: u64) {
        if let Some(last) = self.parts.last_mut()
            && (last.start..=self.len).contains(&end)
        {
            last.len = end - last.start;
            self.len = end;
        }
    }

    /// How many files the input has.
    pub(crate) fn files(&self) -> usize {
        self.parts.len()
    }

    /// Where file number `file` lies in the whole: its first byte, and the
    /// one after its last.
    pub(crate) fn range(&self, file: usize) -> Range<u64> {
        self.parts.get(file).map_or(self.len..self.len, |part| {
            part.start..part.start.saturating_add(part.len)
        })
    }

    pub(crate) fn path(&self, file: usize) -> Option<&Path> {
        self.parts.get(file).map(|part| part.path.as_path())
    }

    pub(crate) fn first_path(&self) -> Option<&Path> {
        self.parts.first().map(|part| part.path.as_path())
    }

    /// The number of the file that was read last.
    pub(crate) fn reading(&self) -> Option<usize> {
        self.open.as_ref().map(|(file, _)| *file)
    }

    /// Whether the file system failed a read, and [`Self::take_fault`] has
    /// its account of it.
    pub(crate) fn failed(&self) -> bool {
        self.fault.is_some()
    }

    /// The last read failure, taken out.
    pub(crate) fn take_fault(&mut self) -> Option<(PathBuf, io::Error)> {
        self.fault.take()
    }

    /// Whether the demuxer came to a new fragment since this was last
    /// called, and if so, the number of the file that fragment starts in. It
    /// does not say so itself, and gives samples of the fragment it is in
    /// and no other. So a sample is the first of its fragment when a `moof`
    /// was read on the way to it.
    pub(crate) fn passed_fragment(&mut self) -> Option<usize> {
        self.fragment.take()
    }

    /// The index of the part that holds position `at`; one past the last
    /// when `at` is at or after the end.
    fn part_at(&self, at: u64) -> usize {
        self.parts
            .partition_point(|part| part.start.saturating_add(part.len) <= at)
    }

    /// Reads bytes the demuxer will read, or has read, as well. They do not
    /// count towards the progress, and a fragment among them is not noticed.
    pub(crate) fn peek(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Error> {
        if self.watch.control.stopped() {
            return Err(Error::Source {
                message: STOPPED.into(),
            });
        }
        let wanted = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        let end = at.saturating_add(wanted);
        if end > self.len {
            return Err(Error::Truncated { at, needed: end });
        }
        let mut filled = 0usize;
        let mut position = at;
        let mut index = self.part_at(at);
        while filled < buf.len() {
            let Some(part) = self.parts.get(index) else {
                return Err(Error::Truncated { at, needed: end });
            };
            let inside = position - part.start;
            let here = usize::try_from(part.len - inside)
                .unwrap_or(usize::MAX)
                .min(buf.len() - filled);
            if here == 0 {
                // An empty piece.
                index += 1;
                continue;
            }
            let read = match self.open.take() {
                Some((open, file)) if open == index => Ok(file),
                _ => File::open(&part.path),
            }
            .and_then(|mut file| {
                file.seek(SeekFrom::Start(inside))?;
                file.read_exact(&mut buf[filled..filled + here])?;
                Ok(file)
            });
            let file = match read {
                Ok(file) => file,
                Err(error) => {
                    // A file that has become shorter since it was looked at.
                    if error.kind() == io::ErrorKind::UnexpectedEof {
                        return Err(Error::Truncated {
                            at: position,
                            needed: end,
                        });
                    }
                    let kind = error.kind();
                    self.fault = Some((part.path.clone(), error));
                    return Err(Error::Io { at: position, kind });
                }
            };
            self.open = Some((index, file));
            filled += here;
            position += u64::try_from(here).unwrap_or(0);
            index += 1;
        }
        Ok(())
    }
}

/// The message of the error a read returns once the run is told to stop.
/// The copy checks [`Control::stopped`] itself before it looks at an error,
/// so nobody reads this.
const STOPPED: &str = "stopped";

impl Source for Pieces<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.peek(at, buf)?;
        // The header of a box is read on its own: its size, then its kind.
        if matches!(buf, [_, _, _, _, b'm', b'o', b'o', b'f']) {
            self.fragment = Some(self.part_at(at));
        }
        self.watch
            .count(u64::try_from(buf.len()).unwrap_or(u64::MAX));
        Ok(())
    }
}

/// The file system's own account of a failed write, kept for the error the
/// run returns: the muxer passes on only the kind of the failure.
pub(crate) type WriteFault = Rc<RefCell<Option<io::Error>>>;

/// The output file as the muxer writes it.
pub(crate) struct Sink {
    file: BufWriter<File>,
    fault: WriteFault,
}

impl Sink {
    pub(crate) fn new(file: File, fault: WriteFault) -> Self {
        Self {
            // The muxer writes one sample at a time; most are small.
            file: BufWriter::with_capacity(256 * 1024, file),
            fault,
        }
    }

    /// Writes out what is buffered and gives the file back.
    pub(crate) fn into_file(self) -> io::Result<File> {
        self.file
            .into_inner()
            .map_err(io::IntoInnerError::into_error)
    }

    /// Reads what was written, from `at` on. Writing goes on from there.
    pub(crate) fn read_back(&mut self, at: u64, bytes: &mut [u8]) -> io::Result<()> {
        self.seek(SeekFrom::Start(at))?;
        let read = self.file.get_mut().read_exact(bytes);
        self.keep(read)
    }

    fn keep<T>(&self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| {
            let kind = error.kind();
            *self.fault.borrow_mut() = Some(error);
            io::Error::from(kind)
        })
    }
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.file.write(bytes);
        self.keep(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let flushed = self.file.flush();
        self.keep(flushed)
    }
}

impl Seek for Sink {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let landed = self.file.seek(to);
        self.keep(landed)
    }
}

/// The temporary file an output is written to, in the output's own folder
/// so that the rename at the end stays on one file system. It is removed
/// when this is dropped, unless it was renamed onto the output first.
pub(crate) struct Scratch {
    path: PathBuf,
    renamed: bool,
}

/// File names are at most 255 bytes on the file systems in use, and the
/// temporary name adds up to about 40 to the output's.
const LONGEST_NAME_KEPT: usize = 200;

/// Counts the temporary files of this process, so two runs writing to the
/// same output at once do not share one.
static NEXT: AtomicU64 = AtomicU64::new(0);

impl Scratch {
    /// Makes a new, empty file beside `out`. It does not make the folder: a
    /// folder that is not there is the caller's to make, and the error
    /// names the output.
    pub(crate) fn beside(out: &Path) -> Result<(Self, File), MediaError> {
        let name = out
            .file_name()
            .ok_or_else(|| MediaError::io(out, io::Error::other("the output path names no file")))?
            .to_string_lossy()
            .into_owned();
        // A name already near the longest a file system takes has no room
        // for more letters, so its temporary file goes without it.
        let name = if name.len() > LONGEST_NAME_KEPT {
            "output"
        } else {
            name.as_str()
        };
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = out.with_file_name(format!(".{name}.{}-{number}.part", std::process::id()));
            let mut options = File::options();
            // It is read again when something has to be put into it.
            options.read(true).write(true).create_new(true);
            match options.open(&path) {
                Ok(file) => {
                    return Ok((
                        Self {
                            path,
                            renamed: false,
                        },
                        file,
                    ));
                }
                // Left by a process that had this id before and was killed.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(MediaError::io(out, error)),
            }
        }
    }

    /// Renames the finished file onto `out`, replacing a file that is
    /// there.
    pub(crate) fn rename_onto(mut self, out: &Path) -> Result<(), MediaError> {
        fs::rename(&self.path, out).map_err(|error| MediaError::io(out, error))?;
        self.renamed = true;
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.renamed {
            // Nothing more can be done about a file that will not go.
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// An empty folder in the workspace's build folder. Unit tests are not
    /// told where the build's temporary folder is, so it is found from
    /// the crate's own place.
    fn folder(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit")
            .join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("clear the folder");
        }
        fs::create_dir_all(&dir).expect("make the folder");
        dir
    }

    /// Three pieces with an empty one between them: 0..10, nothing, 10..25.
    fn three(dir: &Path) -> (Vec<PathBuf>, Vec<u8>) {
        let whole: Vec<u8> = (0u8..25).collect();
        let paths = vec![dir.join("a"), dir.join("b"), dir.join("c")];
        fs::write(&paths[0], &whole[..10]).expect("write");
        fs::write(&paths[1], b"").expect("write");
        fs::write(&paths[2], &whole[10..]).expect("write");
        (paths, whole)
    }

    #[test]
    fn pieces_read_as_one_file() {
        let dir = folder("pieces");
        let (paths, whole) = three(&dir);
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(&paths, &watch).expect("open");
        assert_eq!(Source::len(&pieces), 25);
        assert_eq!(pieces.first_path(), Some(paths[0].as_path()));

        for (at, len) in [(0, 25), (0, 10), (8, 4), (10, 15), (24, 1), (3, 0), (25, 0)] {
            let mut buf = vec![0xEE; len];
            pieces.read_exact_at(at, &mut buf).expect("read");
            let at = usize::try_from(at).expect("small");
            assert_eq!(buf, whole[at..at + len], "{len} bytes at {at}");
        }
        // Going back to an earlier piece works as well.
        let mut buf = [0u8; 2];
        pieces.read_exact_at(1, &mut buf).expect("read");
        assert_eq!(buf, [1, 2]);
        // One file is open at a time, however many pieces there are.
        assert!(matches!(pieces.open, Some((0, _))));
    }

    #[test]
    fn the_start_of_a_fragment_is_noticed_once() {
        let dir = folder("fragment");
        let paths = [dir.join("a"), dir.join("b")];
        for path in &paths {
            fs::write(path, b"\0\0\0\x08moof\0\0\0\x08mdat").expect("write");
        }
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(&paths, &watch).expect("open");
        let mut buf = [0u8; 8];
        pieces.read_exact_at(8, &mut buf).expect("read");
        assert_eq!(pieces.passed_fragment(), None);
        for (at, file) in [(0, 0), (16, 1)] {
            pieces.read_exact_at(at, &mut buf).expect("read");
            assert_eq!(pieces.passed_fragment(), Some(file));
            assert_eq!(pieces.passed_fragment(), None);
        }
    }

    #[test]
    fn a_read_past_the_end_says_how_much_is_missing() {
        let dir = folder("past-the-end");
        let (paths, _) = three(&dir);
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(&paths, &watch).expect("open");
        let mut buf = [0u8; 8];
        let error = pieces.read_exact_at(20, &mut buf).expect_err("too far");
        assert_eq!(error, Error::Truncated { at: 20, needed: 28 });
        assert!(pieces.take_fault().is_none());
    }

    #[test]
    fn a_position_names_the_piece_it_is_in() {
        let dir = folder("which-piece");
        let (paths, _) = three(&dir);
        let control = Control::idle();
        let watch = Watch::new(&control);
        let pieces = Pieces::open(&paths, &watch).expect("open");
        assert_eq!(pieces.path_at(0), Some(paths[0].as_path()));
        assert_eq!(pieces.path_at(9), Some(paths[0].as_path()));
        assert_eq!(pieces.path_at(10), Some(paths[2].as_path()));
        assert_eq!(pieces.path_at(24), Some(paths[2].as_path()));
        // Past the end: the last piece is the one that is short.
        assert_eq!(pieces.path_at(400), Some(paths[2].as_path()));
    }

    #[test]
    fn a_piece_that_is_not_there_is_named_before_anything_is_read() {
        let dir = folder("piece-gone");
        let (mut paths, _) = three(&dir);
        paths.push(dir.join("d"));
        let control = Control::idle();
        let watch = Watch::new(&control);
        let error = Pieces::open(&paths, &watch).err().expect("missing");
        assert!(
            matches!(&error, MediaError::InputMissing { path } if *path == dir.join("d")),
            "{error:?}"
        );
    }

    #[test]
    fn a_piece_that_goes_away_during_the_run_is_named() {
        let dir = folder("piece-vanishes");
        let (paths, _) = three(&dir);
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(&paths, &watch).expect("open");
        fs::remove_file(&paths[2]).expect("remove");
        let mut buf = [0u8; 4];
        let error = pieces.read_exact_at(12, &mut buf).expect_err("gone");
        assert!(matches!(error, Error::Io { at: 12, .. }), "{error:?}");
        let (path, system) = pieces.take_fault().expect("the system's own error");
        assert_eq!(path, paths[2]);
        assert_eq!(system.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_temporary_file_sits_beside_the_output_and_goes_when_dropped() {
        let dir = folder("scratch");
        let out = dir.join("clip.mp4");
        let (scratch, file) = Scratch::beside(&out).expect("made");
        drop(file);
        let name = scratch
            .path
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with(".clip.mp4.") && name.ends_with(".part"),
            "{name}"
        );
        assert_eq!(scratch.path.parent(), Some(dir.as_path()));
        assert!(scratch.path.exists());
        // A second one for the same output is another file.
        let (other, _) = Scratch::beside(&out).expect("made");
        assert_ne!(other.path, scratch.path);
        let (first, second) = (scratch.path.clone(), other.path.clone());
        drop(scratch);
        drop(other);
        assert!(!first.exists() && !second.exists());
        assert!(!out.exists());
    }

    #[test]
    fn the_temporary_file_takes_the_outputs_name_when_asked() {
        let dir = folder("scratch-rename");
        let out = dir.join("clip.mp4");
        fs::write(&out, b"older").expect("write");
        let (scratch, mut file) = Scratch::beside(&out).expect("made");
        file.write_all(b"newer").expect("write");
        drop(file);
        let was = scratch.path.clone();
        scratch.rename_onto(&out).expect("renamed");
        assert!(!was.exists());
        assert_eq!(fs::read(&out).expect("read"), b"newer");
    }

    #[test]
    fn a_very_long_output_name_still_gets_a_temporary_file() {
        let dir = folder("scratch-long");
        // 250 bytes: a valid file name with no room for a longer one.
        let out = dir.join(format!("{}.mp4", "n".repeat(246)));
        let (scratch, _) = Scratch::beside(&out).expect("made");
        let name = scratch
            .path
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with(".output.") && name.ends_with(".part"),
            "{name}"
        );
        scratch.rename_onto(&out).expect("renamed");
        assert!(out.exists());
    }

    #[test]
    fn an_output_path_that_names_no_file_is_an_error() {
        let error = Scratch::beside(Path::new("/")).err().expect("no file name");
        assert!(matches!(error, MediaError::Io { .. }), "{error:?}");
    }
}
