//! The partial file every connection writes into, at explicit offsets, and
//! how it becomes the finished file.

use std::{
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{MAX_FILENAME_BYTES, error::PartFileGone};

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
            .map_err(|e| gone_or(e, &self.path))
    }

    /// Flushes data to disk and moves the file to its final name, which it
    /// returns: `dest`, or with `replace` off and something there already,
    /// the next free name after it ([`numbered`]).
    ///
    /// Fails with [`PartFileGone`] if the file is no longer where it was
    /// opened.
    pub(crate) async fn finish(self, dest: PathBuf, replace: bool) -> io::Result<PathBuf> {
        tokio::task::spawn_blocking(move || {
            let Self { file, path } = self;
            file.sync_all().map_err(|e| gone_or(e, &path))?;
            if is_another_file(&file, &path) {
                return Err(PartFileGone::error(&path));
            }
            drop(file);
            place(&path, dest, replace).map_err(|e| gone_or(e, &path))
        })
        .await
        .map_err(io::Error::other)?
    }
}

/// `e`, or the reason behind it: the partial file is not at `path` any more.
fn gone_or(e: io::Error, path: &Path) -> io::Error {
    match std::fs::metadata(path) {
        Err(m)
            if matches!(
                m.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            PartFileGone::error(path)
        }
        _ => e,
    }
}

/// Whether the file at `path` is not the open one: ours was deleted, and
/// something else (another download's partial file) has its name now. That
/// must not become the finished file.
#[cfg(unix)]
fn is_another_file(open: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (open.metadata(), std::fs::metadata(path)) {
        (Ok(ours), Ok(there)) => (ours.dev(), ours.ino()) != (there.dev(), there.ino()),
        // Nothing is there, or the disk fails: the rename will say.
        _ => false,
    }
}

/// The standard library can't tell two files apart here yet. The length can,
/// most of the time.
#[cfg(not(unix))]
fn is_another_file(open: &File, path: &Path) -> bool {
    match (open.metadata(), std::fs::metadata(path)) {
        (Ok(ours), Ok(there)) => ours.len() != there.len(),
        _ => false,
    }
}

/// Moves the complete partial file to its final name and returns that name.
///
/// A plain rename replaces whatever has the name, and looking first leaves
/// a gap in which something can appear. So the name is taken first, with an
/// empty file that the system creates only where nothing is, and the rename
/// then replaces that file of ours.
///
/// If the process dies between the two steps, the empty file stays, next to
/// the complete partial file. No data is lost: the download, resumed, finds
/// nothing missing and is saved under the next free name. The empty file is
/// not cleaned up then, because nothing tells it from one the user made.
fn place(part: &Path, dest: PathBuf, replace: bool) -> io::Result<PathBuf> {
    if replace {
        std::fs::rename(part, &dest)?;
        return Ok(dest);
    }
    let name = take_name(&dest)?;
    if let Err(e) = std::fs::rename(part, &name) {
        remove_if_empty(&name);
        return Err(e);
    }
    Ok(name)
}

/// Creates an empty file at `dest`, or at the first numbered name after it
/// where nothing is, and returns its path.
fn take_name(dest: &Path) -> io::Result<PathBuf> {
    let mut path = dest.to_owned();
    let mut n = 0u32;
    loop {
        match create_new(&path) {
            Ok(_) => return Ok(path),
            Err(e) if is_taken(&e, &path) => {
                let Some(name) = dest.file_name() else {
                    return Err(e); // a root folder, or a path ending in `..`
                };
                n += 1;
                path = dest.with_file_name(numbered(&name.to_string_lossy(), n));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Creates a file where nothing is, also no folder and no broken link. The
/// system does the check and the creation as one step, so of any number of
/// callers, in this process or others, exactly one succeeds.
fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Whether [`create_new`] failed because something is at `path`.
fn is_taken(e: &io::Error, path: &Path) -> bool {
    match e.kind() {
        io::ErrorKind::AlreadyExists => true,
        // Windows can also refuse access to a name in use, for example
        // while the file that had it is being deleted.
        io::ErrorKind::PermissionDenied => std::fs::symlink_metadata(path).is_ok(),
        _ => false,
    }
}

/// Takes back a file made with [`create_new`]. One that has content by now
/// is somebody's data, however it got there, and stays.
fn remove_if_empty(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
}

/// `name` with a counter before its extension: `stem (n).ext`, at most
/// [`MAX_FILENAME_BYTES`] long. Where that takes shortening, the stem loses
/// its end; the counter and the extension stay.
fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = split_extension(name);
    let tail = format!(" ({n}){ext}");
    let mut end = MAX_FILENAME_BYTES
        .saturating_sub(tail.len())
        .min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{tail}", stem[..end].trim_end())
}

/// Stem and extension (with its dot), by the rule `sanitize_filename`
/// shortens names with: only something short made of letters and digits is
/// an extension, not the end of a sentence with a dot in it.
fn split_extension(name: &str) -> (&str, &str) {
    let ext = |dot: usize| &name[dot + 1..];
    match name.rfind('.') {
        Some(dot)
            if dot > 0
                && (1..=16).contains(&ext(dot).len())
                && ext(dot)
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-') =>
        {
            name.split_at(dot)
        }
        _ => (name, ""),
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_failed_move_gives_the_name_back() {
        let dir =
            std::env::temp_dir().join(format!("allmedia-engine-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (part, dest) = (dir.join("a.part"), dir.join("a.bin"));
        let result = place(&part, dest.clone(), false);
        let left = std::fs::symlink_metadata(&dest).is_ok();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!left, "the empty file is gone again");
    }

    #[test]
    fn the_counter_goes_before_the_extension() {
        assert_eq!(numbered("a.zip", 1), "a (1).zip");
        assert_eq!(numbered("a.zip", 12), "a (12).zip");
        assert_eq!(numbered("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(numbered("README", 1), "README (1)");
        assert_eq!(numbered(".profile", 1), ".profile (1)");
        assert_eq!(
            numbered("Mr. Smith goes to town", 1),
            "Mr. Smith goes to town (1)"
        );
        // Not taken for a counter to go on from: it may be part of the name.
        assert_eq!(numbered("Film (1999).mp4", 1), "Film (1999) (1).mp4");
    }

    #[test]
    fn a_numbered_name_stays_within_the_limit() {
        for stem in ["a", "ü", "€", "🎬"] {
            for n in [1, 99, 12345] {
                let long = format!("{}.mp4", stem.repeat(300));
                let name = numbered(&long, n);
                assert!(name.len() <= MAX_FILENAME_BYTES, "{} bytes", name.len());
                assert!(name.len() > MAX_FILENAME_BYTES - 4, "cut more than needed");
                assert!(name.ends_with(&format!("{stem} ({n}).mp4")), "{name}");
            }
        }
    }
}
