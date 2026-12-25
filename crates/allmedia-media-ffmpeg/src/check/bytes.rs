//! A file read here and there: how the walks through a container get at its
//! bytes.
//!
//! A walk reads a few bytes, works out where the next ones are, and goes
//! there. Asking the system for each would be slow in a file with a million
//! of them, so a stretch is kept. Every new stretch is also the moment to
//! ask whether anyone still waits for the answer: a long file takes seconds.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

use super::Fault;

/// How much is read when a walk goes on from where it was.
const AHEAD: usize = 256 * 1024;
/// How much is read after a jump, which is mostly followed by another.
const NEAR: usize = 4 * 1024;

pub(super) struct Bytes<'a, F> {
    file: F,
    len: u64,
    /// Where in the file `kept` is from.
    start: u64,
    kept: Vec<u8>,
    stopped: &'a dyn Fn() -> bool,
}

impl<'a, F: Read + Seek> Bytes<'a, F> {
    pub(super) fn new(file: F, len: u64, stopped: &'a dyn Fn() -> bool) -> Self {
        Self {
            file,
            len,
            start: 0,
            kept: Vec::new(),
            stopped,
        }
    }

    pub(super) fn len(&self) -> u64 {
        self.len
    }

    /// `len` bytes from `at` on, or what there is of them before the end.
    /// Fewer than that, because the file is not as long as it was, is a
    /// fault: no walk has to reckon with it.
    pub(super) fn at(&mut self, at: u64, len: usize) -> Result<&[u8], Fault> {
        let end = at.saturating_add(len as u64).min(self.len);
        if at >= end {
            return Ok(&[]);
        }
        if at < self.start || end > self.start + self.kept.len() as u64 {
            self.fetch(at, len)?;
            let read = self.kept.len() as u64;
            if read < end - at {
                return Err(Fault::Io(at + read, shorter()));
            }
        }
        let from = usize::try_from(at - self.start).unwrap_or(usize::MAX);
        let kept = self.kept.get(from..).unwrap_or(&[]);
        Ok(&kept[..kept.len().min(len)])
    }

    fn fetch(&mut self, at: u64, len: usize) -> Result<(), Fault> {
        if (self.stopped)() {
            return Err(Fault::Stopped);
        }
        let goes_on = (self.start..=self.start + self.kept.len() as u64).contains(&at);
        let want = len.max(if goes_on { AHEAD } else { NEAR });
        self.kept.clear();
        self.start = at;
        self.file
            .seek(SeekFrom::Start(at))
            .and_then(|_| {
                let mut some = self.file.by_ref().take(want as u64);
                some.read_to_end(&mut self.kept)
            })
            // What was read before it failed is there, and may be from other
            // files than the one that is to blame.
            .map_err(|error| Fault::Io(at + self.kept.len() as u64, error))?;
        Ok(())
    }

    /// Whether there is nothing but zeros from `at` to the end.
    pub(super) fn is_blank_from(&mut self, mut at: u64) -> Result<bool, Fault> {
        while at < self.len {
            let some = self.at(at, NEAR)?;
            if some.iter().any(|byte| *byte != 0) {
                return Ok(false);
            }
            if some.is_empty() {
                break;
            }
            at += some.len() as u64;
        }
        Ok(true)
    }
}

/// The error for a file that was longer a moment ago.
fn shorter() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "it got shorter while it was read",
    )
}

/// Files laid end to end, read as one. Only one of them is open at a time,
/// since a stream can have more pieces than a process may have open files.
pub(super) struct Laid<'a> {
    /// Each with the place where it starts.
    files: Vec<(u64, &'a Path)>,
    len: u64,
    at: u64,
    open: Option<(usize, File)>,
}

impl<'a> Laid<'a> {
    /// `files` come with their lengths.
    pub(super) fn new(files: &[(&'a Path, u64)]) -> Self {
        let mut len = 0;
        let files = files
            .iter()
            .map(|(path, size)| {
                let start = len;
                len += size;
                (start, *path)
            })
            .collect();
        Self {
            files,
            len,
            at: 0,
            open: None,
        }
    }

    pub(super) fn len(&self) -> u64 {
        self.len
    }
}

impl Read for Laid<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.len || buffer.is_empty() {
            return Ok(0);
        }
        let n = self.files.partition_point(|(start, _)| *start <= self.at) - 1;
        let (start, path) = self.files[n];
        if self.open.as_ref().is_none_or(|(open, _)| *open != n) {
            self.open = Some((n, File::open(path)?));
        }
        let Some((_, file)) = &mut self.open else {
            return Ok(0);
        };
        file.seek(SeekFrom::Start(self.at - start))?;
        let end = self.files.get(n + 1).map_or(self.len, |(next, _)| *next);
        let most = usize::try_from(end - self.at).unwrap_or(usize::MAX);
        let most = most.min(buffer.len());
        let read = file.read(&mut buffer[..most])?;
        if read == 0 {
            return Err(shorter());
        }
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Laid<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::Current(by) => self.at.saturating_add_signed(by),
            SeekFrom::End(by) => self.len.saturating_add_signed(by),
        };
        Ok(self.at)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::{cell::Cell, fs, io::Cursor};

    use super::*;
    use crate::scratch::tests::folder;

    /// For the tests of the walks: bytes in memory, and nobody who stops.
    pub(crate) fn bytes(of: &[u8]) -> Bytes<'static, Cursor<Vec<u8>>> {
        Bytes::new(Cursor::new(of.to_vec()), of.len() as u64, &|| false)
    }

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|n| (n * 7 % 251) as u8).collect()
    }

    #[test]
    fn any_place_in_any_order() {
        let all = sample(700_000);
        let mut bytes = bytes(&all);
        for (at, len) in [
            (0, 8),
            (8, 300_000),
            (299_000, 10),
            (5, 3),
            (699_990, 100),
            (650_000, 4000),
        ] {
            let end = (at + len).min(all.len());
            let found = bytes.at(at as u64, len).expect("in memory");
            assert!(found == &all[at..end], "{len} at {at}");
        }
        assert_eq!(bytes.at(700_000, 4).expect("the end"), []);
        assert_eq!(bytes.at(u64::MAX, 4).expect("far past it"), []);
    }

    #[test]
    fn a_stop_is_noticed_on_the_way() {
        let asked = Cell::new(0);
        let stopped = || asked.replace(asked.get() + 1) == 2;
        let all = sample(2_000_000);
        let mut bytes = Bytes::new(Cursor::new(all), 2_000_000, &stopped);
        let mut at = 0;
        let fault = loop {
            match bytes.at(at, 1000) {
                Ok(_) => at += 1000,
                Err(fault) => break fault,
            }
        };
        assert!(matches!(fault, Fault::Stopped));
        assert!(at < 1_000_000, "{at}");
    }

    #[test]
    fn blank_to_the_end() {
        let mut all = vec![0; 20_000];
        assert!(bytes(&all).is_blank_from(0).expect("in memory"));
        all[15_000] = 1;
        assert!(!bytes(&all).is_blank_from(0).expect("in memory"));
        assert!(bytes(&all).is_blank_from(15_001).expect("in memory"));
    }

    #[test]
    fn files_laid_end_to_end() {
        let folder = folder("check-laid");
        let all = sample(10_000);
        let paths = ["a", "b", "c", "d"].map(|name| folder.join(name));
        let cuts = [0, 1, 4000, 4003, 10_000];
        for (path, cut) in paths.iter().zip(cuts.windows(2)) {
            fs::write(path, &all[cut[0]..cut[1]]).expect("write");
        }
        let files: Vec<(&Path, u64)> = paths
            .iter()
            .zip(cuts.windows(2))
            .map(|(path, cut)| (path.as_path(), (cut[1] - cut[0]) as u64))
            .collect();
        let laid = Laid::new(&files);
        assert_eq!(laid.len(), 10_000);
        let mut bytes = Bytes::new(laid, 10_000, &|| false);
        for (at, len) in [(0, 10_000), (3999, 6), (0, 2), (4002, 5000), (9999, 9)] {
            let end = (at + len).min(all.len());
            assert!(bytes.at(at as u64, len).expect("read") == &all[at..end]);
        }

        // One of them is shorter than it was.
        fs::write(&paths[3], "short").expect("write");
        let mut bytes = Bytes::new(Laid::new(&files), 10_000, &|| false);
        assert!(matches!(bytes.at(0, 10_000), Err(Fault::Io(4008, _))));
    }

    #[test]
    fn a_file_that_gets_shorter() {
        let mut bytes = Bytes::new(Cursor::new(sample(1000)), 5000, &|| false);
        assert_eq!(bytes.at(0, 1000).expect("still there").len(), 1000);
        for at in [900, 1000, 3000] {
            let place = at.max(1000);
            let found = bytes.at(at, 200);
            assert!(matches!(found, Err(Fault::Io(found, _)) if found == place));
        }
    }
}
