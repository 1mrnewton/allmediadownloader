//! The files of a run: the inputs as Cutlass reads them, and the temporary
//! file the output is written to.

use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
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
    /// index is read as well, so the share is kept just short of the whole
    /// until the run is over.
    fn count(&self, bytes: u64) {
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
    file: File,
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
    watch: &'a Watch<'a>,
    /// The file system's own account of the last failed read. The demuxer
    /// passes on only the kind of the failure.
    fault: Option<(PathBuf, io::Error)>,
}

impl<'a> Pieces<'a> {
    /// Opens every file, in order. A file that is not there is
    /// [`MediaError::InputMissing`].
    pub(crate) fn open(paths: &[PathBuf], watch: &'a Watch<'a>) -> Result<Self, MediaError> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut len = 0u64;
        for path in paths {
            let file = File::open(path).map_err(|error| MediaError::input(path, &error))?;
            let size = file
                .metadata()
                .map_err(|error| MediaError::input(path, &error))?
                .len();
            parts.push(Part {
                path: path.clone(),
                file,
                start: len,
                len: size,
            });
            len = len.saturating_add(size);
        }
        Ok(Self {
            parts,
            len,
            watch,
            fault: None,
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

    pub(crate) fn first_path(&self) -> Option<&Path> {
        self.parts.first().map(|part| part.path.as_path())
    }

    /// The last read failure, taken out.
    pub(crate) fn take_fault(&mut self) -> Option<(PathBuf, io::Error)> {
        self.fault.take()
    }

    /// The index of the part that holds position `at`; one past the last
    /// when `at` is at or after the end.
    fn part_at(&self, at: u64) -> usize {
        self.parts
            .partition_point(|part| part.start.saturating_add(part.len) <= at)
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
            let Some(part) = self.parts.get_mut(index) else {
                return Err(Error::Truncated { at, needed: end });
            };
            let inside = position - part.start;
            let here = usize::try_from(part.len - inside)
                .unwrap_or(usize::MAX)
                .min(buf.len() - filled);
            let read = part
                .file
                .seek(SeekFrom::Start(inside))
                .and_then(|_| part.file.read_exact(&mut buf[filled..filled + here]));
            if let Err(error) = read {
                // A file that has become shorter since it was opened.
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
            filled += here;
            position += u64::try_from(here).unwrap_or(0);
            index += 1;
        }
        self.watch.count(wanted);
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
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = out.with_file_name(format!(".{name}.{}-{number}.part", std::process::id()));
            match File::options().write(true).create_new(true).open(&path) {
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
