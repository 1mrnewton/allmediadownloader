//! The files as Cutlass's Matroska reader and writer want them.
//!
//! Both own what they read from and write to, may be moved to another thread,
//! and pass on no more than the words of an error. So this has a reader and a
//! writer of its own, and each keeps the file system's own account of what
//! went wrong for the error the run returns.

use std::{
    fs::File,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use allmedia_media::MediaError;

use crate::job::Control;

/// The last failure of the file system, shared with who asks for it.
#[derive(Clone, Default)]
pub(crate) struct Fault(Arc<Mutex<Option<io::Error>>>);

impl Fault {
    pub(crate) fn take(&self) -> Option<io::Error> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    fn keep<T>(&self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| {
            let kind = error.kind();
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
            io::Error::from(kind)
        })
    }
}

/// A file with something in front of it that is not in the file: the
/// description of a stream before one of its pieces. The two read as one.
pub(crate) struct Stitched<'a> {
    front: Vec<u8>,
    file: File,
    /// The size of both.
    len: u64,
    at: u64,
    /// Where the file itself stands.
    stands: Option<u64>,
    control: &'a Control,
    fault: Fault,
}

impl<'a> Stitched<'a> {
    pub(crate) fn open(
        front: Vec<u8>,
        path: &Path,
        control: &'a Control,
    ) -> Result<Self, MediaError> {
        let opened = File::open(path).and_then(|file| Ok((file.metadata()?.len(), file)));
        let (len, file) = opened.map_err(|error| MediaError::input(path, &error))?;
        Ok(Self {
            len: len.saturating_add(size(&front)),
            front,
            file,
            at: 0,
            stands: None,
            control,
            fault: Fault::default(),
        })
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn fault(&self) -> Fault {
        self.fault.clone()
    }
}

impl Read for Stitched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.control.stopped() {
            // Whoever gets this asks the control first.
            return Err(io::Error::other("stopped"));
        }
        let front = size(&self.front);
        let got = if self.at < front {
            let rest = usize::try_from(self.at).map_or(&[][..], |at| &self.front[at..]);
            let some = rest.len().min(buf.len());
            buf[..some].copy_from_slice(&rest[..some]);
            some
        } else {
            let at = self.at - front;
            let read = loop {
                let read = if self.stands == Some(at) {
                    self.file.read(buf)
                } else {
                    self.file
                        .seek(SeekFrom::Start(at))
                        .and_then(|_| self.file.read(buf))
                };
                match read {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => self.stands = None,
                    other => break other,
                }
            };
            self.stands = None;
            let got = self.fault.keep(read)?;
            self.stands = Some(at + u64::try_from(got).unwrap_or(0));
            got
        };
        self.at += u64::try_from(got).unwrap_or(0);
        Ok(got)
    }
}

impl Seek for Stitched<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
        };
        self.at = to.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}

/// The output as the writer writes it.
pub(crate) struct Sink {
    file: BufWriter<File>,
    fault: Fault,
}

impl Sink {
    pub(crate) fn new(file: File, fault: Fault) -> Self {
        Self {
            // A block is written in two or three goes; most are small.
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
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.fault.keep(self.file.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.fault.keep(self.file.flush())
    }
}

impl Seek for Sink {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.fault.keep(self.file.seek(to))
    }
}

pub(crate) fn size(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn what_is_in_front_and_the_file_read_as_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit");
        fs::create_dir_all(&dir).expect("make the folder");
        let path = dir.join("stitched");
        fs::write(&path, b"456789").expect("write");
        let control = Control::idle();
        let mut both = Stitched::open(b"0123".to_vec(), &path, &control).expect("open");
        assert_eq!(both.len(), 10);
        let mut all = String::new();
        both.read_to_string(&mut all).expect("read");
        assert_eq!(all, "0123456789");
        for (to, rest) in [
            (SeekFrom::Start(2), "23456789"),
            (SeekFrom::End(-3), "789"),
            (SeekFrom::Current(-6), "456789"),
            (SeekFrom::Start(12), ""),
        ] {
            both.seek(to).expect("seek");
            all.clear();
            both.read_to_string(&mut all).expect("read");
            assert_eq!(all, rest, "{to:?}");
        }
        assert!(both.seek(SeekFrom::End(-11)).is_err());
    }
}
