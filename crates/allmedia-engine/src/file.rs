//! The partial file every connection writes into, at explicit offsets.

use std::{
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// A file opened once and shared by all connections. Writes go to explicit
/// offsets (`pwrite` on Unix, `seek_write` on Windows), so connections never
/// race on a shared cursor.
#[derive(Debug, Clone)]
pub(crate) struct PartFile {
    file: Arc<File>,
    path: PathBuf,
}

impl PartFile {
    /// Opens (or creates) the partial file. With `truncate`, any old content is
    /// dropped (fresh start); otherwise it's kept (resume).
    pub(crate) fn open(path: &Path, truncate: bool) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(truncate)
            .open(path)?;
        Ok(Self {
            file: Arc::new(file),
            path: path.to_owned(),
        })
    }

    /// Gives the file its full size up front, so every connection can write
    /// at its own offset. On most filesystems this makes a sparse file: it
    /// reserves no space, and a full disk still shows up later, as a write
    /// error.
    pub(crate) fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    pub(crate) async fn write_at(&self, offset: u64, buf: Vec<u8>) -> io::Result<()> {
        let file = self.file.clone();
        tokio::task::spawn_blocking(move || write_all_at(&file, &buf, offset))
            .await
            .map_err(io::Error::other)?
    }

    /// Flushes data to disk and moves the file to its final name.
    pub(crate) async fn finish(self, dest: PathBuf) -> io::Result<()> {
        tokio::task::spawn_blocking(move || {
            self.file.sync_all()?;
            drop(self.file);
            std::fs::rename(&self.path, &dest)
        })
        .await
        .map_err(io::Error::other)?
    }
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
