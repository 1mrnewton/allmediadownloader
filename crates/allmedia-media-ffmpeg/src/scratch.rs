//! A temporary file beside the output.

use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// A file that is gone when this value is, unless it was moved to its
/// place.
#[derive(Debug)]
pub(crate) struct Scratch {
    path: PathBuf,
    kept: bool,
}

impl Scratch {
    /// Makes an empty file in the folder `beside` is in, under a name of
    /// its own. Making it here, not in ffmpeg, tells a folder that is
    /// missing or closed to writing from every other failure.
    pub(crate) fn beside(beside: &Path) -> io::Result<Self> {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let name = match beside.file_name() {
            // Leaves room for the rest within the 255 bytes a name may have.
            Some(name) if name.len() <= 200 => name.to_owned(),
            Some(_) => OsString::from("output"),
            None => return Err(io::ErrorKind::IsADirectory.into()),
        };
        loop {
            let mut hidden = OsString::from(".");
            hidden.push(&name);
            let number = MADE.fetch_add(1, Ordering::Relaxed);
            hidden.push(format!(".{}-{number}.part", std::process::id()));
            let path = beside.with_file_name(hidden);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Self { path, kept: false }),
                // Left by a process that had this one's number.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Moves the file to its place, over whatever is there.
    pub(crate) fn move_to(mut self, place: &Path) -> io::Result<()> {
        fs::rename(&self.path, place)?;
        self.kept = true;
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.kept {
            // There is no one to tell, and nothing else to try.
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An empty folder for one test, among the build's own files.
    pub(crate) fn folder(name: &str) -> PathBuf {
        let exe = std::env::current_exe().expect("the test's own path");
        let folder = exe.with_file_name(format!("scratch-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("a folder to work in");
        folder
    }

    fn names(folder: &Path) -> Vec<String> {
        fs::read_dir(folder)
            .expect("list")
            .map(|entry| {
                let name = entry.expect("entry").file_name();
                name.to_string_lossy().into_owned()
            })
            .collect()
    }

    #[test]
    fn it_is_gone_when_nobody_keeps_it() {
        let folder = folder("dropped");
        let first = Scratch::beside(&folder.join("clip.mp4")).expect("made");
        let second = Scratch::beside(&folder.join("clip.mp4")).expect("made");
        assert_ne!(first.path(), second.path());
        assert_eq!(names(&folder).len(), 2);
        drop((first, second));
        assert!(names(&folder).is_empty());
    }

    #[test]
    fn it_replaces_what_was_there() {
        let folder = folder("kept");
        let place = folder.join("clip.mp4");
        fs::write(&place, "old").expect("write");
        let scratch = Scratch::beside(&place).expect("made");
        fs::write(scratch.path(), "new").expect("write");
        scratch.move_to(&place).expect("moved");
        assert_eq!(names(&folder), ["clip.mp4"]);
        assert_eq!(fs::read_to_string(&place).expect("read"), "new");
    }

    #[test]
    fn a_long_name_still_fits() {
        let folder = folder("long");
        let place = folder.join("x".repeat(255));
        let scratch = Scratch::beside(&place).expect("made");
        scratch.move_to(&place).expect("moved");
    }

    #[test]
    fn no_folder_no_file() {
        let folder = folder("missing");
        let error = Scratch::beside(&folder.join("none/clip.mp4")).expect_err("no folder");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!folder.join("none").exists());
        assert!(Scratch::beside(Path::new("/")).is_err());
    }
}
