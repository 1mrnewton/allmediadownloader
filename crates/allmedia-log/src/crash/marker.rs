//! How a run of the app tells the next one that it ended as it should: it
//! makes a file when it starts and removes it on its way out. A file that is
//! left behind belongs to a run that never got there.
//!
//! The system's lock on the file tells such a run from one that is still
//! going, a second copy of the app or one that is just saving. It ends with
//! the process however the process ends.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use allmedia_files::private::for_owner_only;

use super::report::is_run;

const NAME: &str = "running-";

/// A file without content was made a moment ago by a process that has not
/// locked it yet. If it is older than this, the process ended right there.
const STARTING: Duration = Duration::from_secs(10);

/// The file of this run.
#[derive(Debug)]
pub(super) struct Marker {
    path: PathBuf,
    /// Open for as long as the process runs: the lock goes with it.
    _locked: File,
}

impl Marker {
    /// `None` if the folder cannot be written to, or the file system has no
    /// locks. The next start then takes this run for one that ended well.
    pub(super) fn make(folder: &Path, run: &str) -> Option<Self> {
        let path = folder.join(format!("{NAME}{run}"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = for_owner_only(&mut options).open(&path).ok()?;
        if file.try_lock().is_err() || file.write_all(b"locked\n").is_err() {
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(Self {
            path,
            _locked: file,
        })
    }

    pub(super) fn remove(&self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The runs that did not end as they should, by their names. Each is told
/// once: its file is removed.
pub(super) fn left_behind(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| {
            let name = entry.file_name();
            let run = name.to_str()?.strip_prefix(NAME).filter(|r| is_run(r))?;
            let path = entry.path();
            // Of two that start at once and find it, one can remove it.
            (is_left(&path) && fs::remove_file(&path).is_ok()).then(|| run.to_owned())
        })
        .collect()
}

fn is_left(path: &Path) -> bool {
    // Only a real file: opening a pipe would wait for its other end.
    let Ok(about) = fs::symlink_metadata(path) else {
        return false;
    };
    if !about.is_file() {
        return false;
    }
    if about.len() == 0 {
        let age = about.modified().ok().and_then(|made| made.elapsed().ok());
        if age.is_none_or(|age| age < STARTING) {
            return false;
        }
    }
    let file = OpenOptions::new().read(true).write(true).open(path);
    file.is_ok_and(|file| file.try_lock().is_ok())
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::testing::Folder;

    const RUN: &str = "20261225T095519123Z-4711";

    #[test]
    fn a_marker_is_left_behind_once_its_run_is_over() {
        let folder = Folder::new("marker");
        assert!(left_behind(folder.path()).is_empty());
        let marker = Marker::make(folder.path(), RUN).unwrap();
        // The run goes on.
        assert!(left_behind(folder.path()).is_empty());
        drop(marker);
        assert_eq!(left_behind(folder.path()), [RUN]);
        assert!(left_behind(folder.path()).is_empty());

        let marker = Marker::make(folder.path(), RUN).unwrap();
        marker.remove();
        drop(marker);
        assert!(left_behind(folder.path()).is_empty());
        assert!(Marker::make(&folder.path().join("not there"), RUN).is_none());
    }

    #[test]
    fn a_marker_that_is_just_being_made_is_left_alone() {
        let folder = Folder::new("new-marker");
        let path = folder.path().join(format!("{NAME}{RUN}"));
        let file = File::create(&path).unwrap();
        assert!(left_behind(folder.path()).is_empty());
        file.set_modified(SystemTime::now() - 2 * STARTING).unwrap();
        assert_eq!(left_behind(folder.path()), [RUN]);
        assert!(!path.exists());
    }

    #[test]
    fn foreign_files_are_not_touched() {
        let folder = Folder::new("not-a-marker");
        for name in ["running-", "running-man.txt", "running", RUN] {
            fs::write(folder.path().join(name), "x").unwrap();
        }
        fs::create_dir(folder.path().join(format!("{NAME}{RUN}"))).unwrap();
        assert!(left_behind(folder.path()).is_empty());
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 5);
    }
}
