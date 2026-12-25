//! The file under the log: appends whole lines and starts over at the cap.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct CappedFile {
    path: PathBuf,
    max_size: u64,
    /// `None` after the file could not be opened again; the next line tries.
    file: Option<File>,
    size: u64,
}

impl CappedFile {
    pub(crate) fn open(path: &Path, max_size: u64) -> io::Result<Self> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let (file, size) = append_to(path)?;
        Ok(Self {
            path: path.to_owned(),
            max_size,
            file: Some(file),
            size,
        })
    }

    /// Appends one line, its line break included. A line that cannot be
    /// written is dropped.
    pub(crate) fn write(&mut self, line: &str) {
        let len = line.len() as u64;
        if self.size > 0 && self.size + len > self.max_size {
            self.start_over();
        }
        if self.file.is_none() {
            self.reopen();
        }
        if let Some(file) = &mut self.file {
            // One write per line: lines of a second process that shares the
            // file never land in the middle of one of ours.
            if file.write_all(line.as_bytes()).is_ok() {
                self.size += len;
            }
        }
    }

    fn start_over(&mut self) {
        // Closed first: Windows does not rename an open file.
        self.file = None;
        if fs::rename(&self.path, older(&self.path)).is_err() {
            // The cap holds even where the old lines cannot be kept.
            let _ = File::create(&self.path);
        }
        self.reopen();
    }

    fn reopen(&mut self) {
        if let Ok((file, size)) = append_to(&self.path) {
            self.file = Some(file);
            self.size = size;
        }
    }
}

fn append_to(path: &Path) -> io::Result<(File, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata()?.len();
    Ok((file, size))
}

/// `<name>.1`, beside the file.
pub(crate) fn older(path: &Path) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(".1");
    name.into()
}
