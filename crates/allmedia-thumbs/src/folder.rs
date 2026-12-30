//! The folder the pictures are kept in.
//!
//! All that is known about a picture is in the name of its file:
//! `<key>-<width>x<height>.<format>`. So a list of the folder is enough to know
//! all of them, and none is opened before it is shown. The time a file was
//! changed is the time it was last used.
//!
//! A picture is written to a file of another name and gets its own when all of
//! it is on the disk. Whatever has the name of a picture is a whole one.
//!
//! Files that are not ours are left alone, wherever the folder is.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use tracing::debug;

use crate::{
    key::Key,
    picture::{Format, Header},
};

/// A picture on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    /// The file. It can go at any time, when room is needed: if it is not
    /// there, ask again.
    pub path: PathBuf,
    /// What the file is, whatever the server said.
    pub format: Format,
    /// In points, as in the file. A turn that a camera noted is not applied.
    pub width: u32,
    pub height: u32,
}

/// What a file name says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Named {
    key: Key,
    format: Format,
    width: u32,
    height: u32,
}

impl Named {
    fn file_name(&self) -> String {
        let Self {
            key,
            format,
            width,
            height,
        } = self;
        format!("{key}-{width}x{height}.{}", format.extension())
    }

    fn parse(name: &str) -> Option<Self> {
        let (key, rest) = name.split_at_checked(64)?;
        let (size, extension) = rest.strip_prefix('-')?.split_once('.')?;
        let (width, height) = size.split_once('x')?;
        let named = Self {
            key: Key::parse(key)?,
            format: Format::ALL
                .into_iter()
                .find(|format| format.extension() == extension)?,
            width: width.parse().ok()?,
            height: height.parse().ok()?,
        };
        // `+5` and `05` are numbers too, but not as we write them.
        (named.file_name() == name).then_some(named)
    }
}

/// The ending of files that are being written.
const UNFINISHED: &str = "part";

/// Whether this is the name of a file that was being written.
fn is_unfinished(name: &str) -> bool {
    name.split_at_checked(64).is_some_and(|(key, rest)| {
        Key::parse(key).is_some() && rest.starts_with('.') && rest.ends_with(UNFINISHED)
    })
}

/// How exactly the last use of a file is written down. Showing the same list
/// again and again should not write to the disk each time.
const NOTED_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
struct Kept {
    named: Named,
    bytes: u64,
    used: SystemTime,
    /// The last use as the file has it.
    noted: SystemTime,
}

#[derive(Debug, Default)]
struct Files {
    kept: HashMap<Key, Kept>,
    bytes: u64,
    /// The latest use, so that two never look the same age.
    latest: Option<SystemTime>,
}

impl Files {
    /// The time of a use that happens `now`, later than all before.
    fn use_at(&mut self, now: SystemTime) -> SystemTime {
        let next = |last: SystemTime| last.checked_add(Duration::from_micros(1));
        let used = match self.latest.and_then(next) {
            Some(next) => next.max(now),
            None => now,
        };
        self.latest = Some(used);
        used
    }

    fn add(&mut self, file: Kept) -> Option<Kept> {
        self.bytes += file.bytes;
        let old = self.kept.insert(file.named.key, file);
        self.bytes -= old.map_or(0, |old| old.bytes);
        old
    }

    fn remove(&mut self, key: &Key) {
        if let Some(old) = self.kept.remove(key) {
            self.bytes -= old.bytes;
        }
    }
}

/// The folder and what is in it. Everything here waits for the disk.
#[derive(Debug)]
pub(crate) struct Folder {
    path: PathBuf,
    most_bytes: u64,
    most_files: usize,
    files: Mutex<Files>,
    written: AtomicU64,
}

impl Folder {
    /// Opens the folder, makes it if there is none, and removes what a crash
    /// left of a picture.
    pub(crate) fn open(
        path: PathBuf,
        most_bytes: u64,
        most_files: usize,
        now: SystemTime,
    ) -> io::Result<Self> {
        make_folder(&path)?;
        let folder = Self {
            path,
            most_bytes,
            most_files,
            files: Mutex::default(),
            written: AtomicU64::new(0),
        };
        for name in folder.names()? {
            if is_unfinished(&name) {
                let _ = folder.remove(&name, "a picture that was not finished");
            }
        }
        folder.read(&mut folder.files(), now)?;
        // A file that can't be removed is no reason to show no picture.
        let _ = folder.make_room(&mut folder.files(), None);
        Ok(folder)
    }

    /// The picture `key`, if its file is there. That counts as a use.
    pub(crate) fn find(&self, key: &Key, now: SystemTime) -> Option<Thumb> {
        let mut files = self.files();
        let named = files.kept.get(key)?.named;
        let path = self.path.join(named.file_name());
        if !is_file(&path) {
            files.remove(key);
            return None;
        }
        let used = files.use_at(now);
        let file = files.kept.get_mut(key)?;
        file.used = used;
        let since = used.duration_since(file.noted).unwrap_or_default();
        if since >= NOTED_EVERY {
            file.noted = used;
            if let Err(e) = note_use(&path, used) {
                debug!(error = %e, "can't note that a picture was used");
            }
        }
        Some(self.thumb(&named))
    }

    /// Keeps a picture, in place of an older one of the same name.
    pub(crate) fn put(
        &self,
        key: Key,
        header: &Header,
        picture: &[u8],
        now: SystemTime,
    ) -> io::Result<Thumb> {
        let named = Named {
            key,
            format: header.format,
            width: header.width,
            height: header.height,
        };
        let number = self.written.fetch_add(1, Ordering::Relaxed);
        let process = std::process::id();
        let unfinished = self
            .path
            .join(format!("{key}.{process}-{number}.{UNFINISHED}"));

        let written = self
            .write(&unfinished, picture)
            .and_then(|()| self.finish(&unfinished, named, picture.len() as u64, now));
        if written.is_err() {
            // Else it stays until the next start.
            let _ = fs::remove_file(&unfinished);
        }
        written?;
        Ok(self.thumb(&named))
    }

    fn write(&self, path: &Path, picture: &[u8]) -> io::Result<()> {
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, OWNER_ONLY);
        let create = || options.open(path);
        let mut file = match create() {
            // The user has emptied the caches of the app while it runs.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                make_folder(&self.path)?;
                create()?
            }
            other => other?,
        };
        file.write_all(picture)?;
        // Else a power cut could leave the name of a picture without one.
        file.sync_all()
    }

    fn finish(
        &self,
        unfinished: &Path,
        named: Named,
        bytes: u64,
        now: SystemTime,
    ) -> io::Result<()> {
        let mut files = self.files();
        let used = files.use_at(now);
        note_use(unfinished, used)?;
        fs::rename(unfinished, self.path.join(named.file_name()))?;
        let old = files.add(Kept {
            named,
            bytes,
            used,
            noted: used,
        });
        // The picture behind a link can change its size.
        if let Some(old) = old.filter(|old| old.named != named) {
            let _ = self.remove(&old.named.file_name(), "a picture that was replaced");
        }
        let _ = self.make_room(&mut files, Some(named.key));
        Ok(())
    }

    /// Reads the folder again and removes the pictures not used for longest
    /// until the rest is within the limits.
    pub(crate) fn trim(&self, now: SystemTime) -> io::Result<()> {
        let mut files = self.files();
        self.read(&mut files, now)?;
        self.make_room(&mut files, None)
    }

    /// Brings `files` up to date with what is in the folder.
    fn read(&self, files: &mut Files, now: SystemTime) -> io::Result<()> {
        let names = self.names()?;
        let known = std::mem::take(&mut files.kept);
        files.bytes = 0;
        for name in names {
            let Some(named) = Named::parse(&name) else {
                continue;
            };
            // Of the file itself, not of what a link in its place leads to.
            let about = match fs::symlink_metadata(self.path.join(&name)) {
                Ok(about) if about.is_file() => about,
                _ => continue,
            };
            #[cfg(unix)]
            close_to_others(&self.path.join(&name), &about);
            // A clock that was wrong once must not keep a file for ever.
            let noted = about.modified().map_or(now, |time| time.min(now));
            let used = match known.get(&named.key) {
                Some(known) if known.named == named => known.used.max(noted),
                _ => noted,
            };
            files.latest = files.latest.max(Some(used));
            let file = Kept {
                named,
                bytes: about.len(),
                used,
                noted,
            };
            // Of two for one link, the later one counts.
            let other = match files.kept.get(&named.key) {
                Some(other) if other.used >= used => Some(file),
                _ => files.add(file),
            };
            if let Some(other) = other {
                let _ = self.remove(&other.named.file_name(), "a picture that was replaced");
            }
        }
        Ok(())
    }

    /// Removes all pictures.
    pub(crate) fn clear(&self) -> io::Result<()> {
        let mut files = self.files();
        let latest = files.latest;
        *files = Files {
            latest,
            ..Files::default()
        };
        let mut removed = Ok(());
        for name in self.names()? {
            if Named::parse(&name).is_some() {
                removed = removed.and(self.remove(&name, "all pictures"));
            }
        }
        removed
    }

    /// Removes files until the rest is within the limits. `new` stays: it is
    /// about to be shown.
    fn make_room(&self, files: &mut Files, new: Option<Key>) -> io::Result<()> {
        let too_much =
            |files: &Files| files.bytes > self.most_bytes || files.kept.len() > self.most_files;
        if !too_much(files) {
            return Ok(());
        }
        let mut oldest: Vec<Kept> = files.kept.values().copied().collect();
        oldest.sort_unstable_by_key(|file| file.used);
        let mut removed = Ok(());
        for file in oldest {
            if !too_much(files) {
                break;
            }
            if Some(file.named.key) == new {
                continue;
            }
            match self.remove(&file.named.file_name(), "an old picture") {
                Ok(()) => files.remove(&file.named.key),
                // It still takes its room. Another one may go.
                Err(e) => removed = removed.and(Err(e)),
            }
        }
        removed
    }

    /// The names in the folder that could be ours.
    fn names(&self) -> io::Result<Vec<String>> {
        let entries = match fs::read_dir(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        entries
            .filter_map(|entry| match entry {
                Ok(entry) => entry.file_name().into_string().ok().map(Ok),
                Err(e) => Some(Err(e)),
            })
            .collect()
    }

    /// Removes a file, which may be gone already. `what` is for the log.
    fn remove(&self, name: &str, what: &str) -> io::Result<()> {
        match fs::remove_file(self.path.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                debug!(error = %e, "can't remove {what}");
                Err(e)
            }
            _ => Ok(()),
        }
    }

    fn thumb(&self, named: &Named) -> Thumb {
        Thumb {
            path: self.path.join(named.file_name()),
            format: named.format,
            width: named.width,
            height: named.height,
        }
    }

    fn files(&self) -> MutexGuard<'_, Files> {
        // Nothing in here is left half done by a panic that matters.
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Read and write for the file's owner. A picture says what somebody
/// downloads.
#[cfg(unix)]
const OWNER_ONLY: u32 = 0o600;

/// For a picture of a version of the app that let others see it. If it cannot
/// be done, it is still a picture.
#[cfg(unix)]
fn close_to_others(path: &Path, about: &fs::Metadata) {
    use std::os::unix::fs::PermissionsExt;

    if about.permissions().mode() & 0o077 != 0
        && let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(OWNER_ONLY))
    {
        debug!(error = %e, "can't close a picture to others");
    }
}

/// Makes the folder of the pictures for its owner only, if there is none. The
/// folders above it are made as the system makes them. One that is there stays
/// as it is: the user may have let somebody in.
fn make_folder(folder: &Path) -> io::Result<()> {
    if let Some(above) = folder.parent() {
        fs::create_dir_all(above)?;
    }
    let builder = &mut DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    match builder.create(folder) {
        Err(_) if folder.is_dir() => Ok(()),
        made => made,
    }
}

fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|about| about.is_file())
}

fn note_use(path: &Path, used: SystemTime) -> io::Result<()> {
    File::options().write(true).open(path)?.set_modified(used)
}

#[cfg(test)]
mod tests {
    use allmedia_net::Url;

    use super::*;
    use crate::testing::{PNG, TempFolder};

    const PLENTY: (u64, usize) = (1_000_000, 1_000);

    fn open(temp: &TempFolder, (bytes, files): (u64, usize), now: SystemTime) -> Folder {
        Folder::open(temp.path().to_owned(), bytes, files, now).unwrap()
    }

    fn key(n: usize) -> Key {
        Key::of(&Url::parse(&format!("https://i.example/{n}.png")).unwrap())
    }

    fn header(width: u32) -> Header {
        Header {
            format: Format::Png,
            width,
            height: 17,
            longest_side: 33,
            points: 561,
        }
    }

    /// A moment `seconds` after some day in the past.
    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
    }

    fn put(folder: &Folder, n: usize, now: SystemTime) -> Thumb {
        folder.put(key(n), &header(33), PNG, now).unwrap()
    }

    /// Which of the first ten pictures are there. Does not count as a use.
    fn there(temp: &TempFolder) -> Vec<usize> {
        let names = temp.names();
        let has = |n: &usize| names.iter().any(|name| name.contains(&key(*n).to_string()));
        (0..10).filter(has).collect()
    }

    #[test]
    fn a_picture_is_found_again_also_after_a_new_start() {
        let temp = TempFolder::new("again");
        let folder = open(&temp, PLENTY, at(0));
        assert_eq!(folder.find(&key(1), at(1)), None);
        let thumb = put(&folder, 1, at(2));
        assert_eq!(fs::read(&thumb.path).unwrap(), PNG);
        assert_eq!((thumb.width, thumb.height), (33, 17));
        assert_eq!(folder.find(&key(1), at(3)), Some(thumb.clone()));

        let folder = open(&temp, PLENTY, at(4));
        assert_eq!(folder.find(&key(1), at(5)), Some(thumb));
        assert_eq!(folder.find(&key(2), at(5)), None);
    }

    #[test]
    fn only_the_hash_is_in_the_name() {
        let temp = TempFolder::new("name");
        put(&open(&temp, PLENTY, at(0)), 1, at(1));
        assert_eq!(temp.names(), [format!("{}-33x17.png", key(1))]);
    }

    #[test]
    fn names_are_read_strictly() {
        let key = key(1);
        let named = |name: &str| Named::parse(name);
        let good = named(&format!("{key}-33x17.webp")).unwrap();
        assert_eq!((good.width, good.height), (33, 17));
        assert_eq!(good.format, Format::WebP);
        for rest in [
            "",
            "-33x17",
            "-33x17.",
            "-33x17.jpeg",
            "-33x17.PNG",
            "-33.png",
            "-x17.png",
            "-033x17.png",
            "-+33x17.png",
            "-33x17.png.part",
            "-99999999999x17.png",
            "33x17.png",
        ] {
            assert_eq!(named(&format!("{key}{rest}")), None, "{rest}");
        }
        assert_eq!(named("holiday-33x17.png"), None);
    }

    #[test]
    fn past_the_most_files_the_oldest_go() {
        let temp = TempFolder::new("files");
        let folder = open(&temp, (1_000_000, 3), at(0));
        for n in 0..3 {
            put(&folder, n, at(n as u64));
        }
        // Used again, so number 1 is the oldest now.
        folder.find(&key(0), at(10)).unwrap();
        put(&folder, 3, at(11));
        assert_eq!(there(&temp), [0, 2, 3]);
        assert_eq!(folder.find(&key(1), at(12)), None);
    }

    #[test]
    fn past_the_most_bytes_the_oldest_go() {
        let temp = TempFolder::new("bytes");
        let folder = open(&temp, (3 * PNG.len() as u64, 1_000), at(0));
        // All at the same moment, and the clock is set back in between.
        for n in 0..5 {
            put(&folder, n, at(5 - n as u64 / 2));
        }
        assert_eq!(there(&temp), [2, 3, 4]);
        assert_eq!(folder.files().bytes, 3 * PNG.len() as u64);
    }

    #[test]
    fn the_newest_picture_stays_in_any_case() {
        let temp = TempFolder::new("newest");
        let folder = open(&temp, (1, 0), at(0));
        put(&folder, 1, at(1));
        assert!(put(&folder, 2, at(2)).path.exists());
        assert_eq!(there(&temp), [2]);
        folder.trim(at(3)).unwrap();
        assert_eq!(there(&temp), [0; 0]);
    }

    #[test]
    fn a_smaller_limit_holds_from_the_next_start() {
        let temp = TempFolder::new("smaller");
        let folder = open(&temp, PLENTY, at(0));
        for n in 0..6 {
            put(&folder, n, at(100 * n as u64));
        }
        folder.find(&key(0), at(1_000)).unwrap();
        // The last use is in the files, not only in memory.
        open(&temp, (1_000_000, 2), at(2_000));
        assert_eq!(there(&temp), [0, 5]);
    }

    #[test]
    fn a_time_in_the_future_does_not_keep_a_file() {
        let temp = TempFolder::new("future");
        let path = put(&open(&temp, PLENTY, at(0)), 1, at(1)).path;
        note_use(&path, at(1_000_000)).unwrap();
        let folder = open(&temp, (1_000_000, 2), at(10));
        put(&folder, 2, at(11));
        put(&folder, 3, at(12));
        assert_eq!(there(&temp), [2, 3]);
    }

    #[test]
    fn what_a_crash_left_is_no_picture_and_goes() {
        let temp = TempFolder::new("crash");
        fs::create_dir_all(temp.path()).unwrap();
        // As `put` leaves it when the process ends in the middle of it.
        let half = temp.path().join(format!("{}.4711-0.part", key(1)));
        fs::write(&half, &PNG[..40]).unwrap();
        // Not ours, though the endings are.
        let others = ["holiday.png", "film.mkv.part", "notes.txt"];
        for name in others {
            fs::write(temp.path().join(name), "x").unwrap();
        }
        let folder = open(&temp, (0, 0), at(0));
        assert!(!half.exists());
        assert_eq!(folder.find(&key(1), at(1)), None);
        folder.trim(at(1)).unwrap();
        folder.clear().unwrap();
        assert_eq!(temp.names().len(), others.len());
    }

    #[test]
    fn a_picture_that_could_not_be_finished_leaves_nothing() {
        let temp = TempFolder::new("unfinished");
        let folder = open(&temp, PLENTY, at(0));
        // A folder stands where the file has to go.
        let path = temp.path().join(format!("{}-33x17.png", key(1)));
        fs::create_dir(&path).unwrap();
        assert!(folder.put(key(1), &header(33), PNG, at(1)).is_err());
        assert_eq!(folder.find(&key(1), at(2)), None);
        assert_eq!(temp.names().len(), 1);
    }

    #[test]
    fn a_picture_with_a_new_size_takes_the_place_of_the_old_one() {
        let temp = TempFolder::new("replaced");
        let folder = open(&temp, PLENTY, at(0));
        let old = put(&folder, 1, at(1));
        let new = folder.put(key(1), &header(66), PNG, at(2)).unwrap();
        assert!(!old.path.exists());
        assert_eq!(folder.find(&key(1), at(3)), Some(new.clone()));
        assert_eq!(folder.files().bytes, PNG.len() as u64);

        // Both are there, because the process ended between the two steps.
        fs::write(&old.path, PNG).unwrap();
        note_use(&old.path, at(1)).unwrap();
        let folder = open(&temp, PLENTY, at(4));
        assert_eq!(folder.find(&key(1), at(5)), Some(new));
        assert_eq!(temp.names().len(), 1);
    }

    #[test]
    fn a_folder_that_was_emptied_is_filled_again() {
        let temp = TempFolder::new("emptied");
        let folder = open(&temp, PLENTY, at(0));
        put(&folder, 1, at(1));
        fs::remove_dir_all(temp.path()).unwrap();
        assert_eq!(folder.find(&key(1), at(2)), None);
        folder.trim(at(3)).unwrap();
        put(&folder, 1, at(4));
        assert_eq!(there(&temp), [1]);
        folder.clear().unwrap();
        assert_eq!(there(&temp), [0; 0]);
        assert_eq!(folder.find(&key(1), at(5)), None);
    }

    #[test]
    fn a_use_is_written_down_once_a_minute() {
        let temp = TempFolder::new("noted");
        let folder = open(&temp, PLENTY, at(0));
        let path = put(&folder, 1, at(0)).path;
        let noted = || fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(noted(), at(0));
        folder.find(&key(1), at(59)).unwrap();
        assert_eq!(noted(), at(0));
        folder.find(&key(1), at(61)).unwrap();
        assert_eq!(noted(), at(61));
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_see_the_pictures() {
        use std::os::unix::fs::PermissionsExt;

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let temp = TempFolder::new("owner");
        let folder = open(&temp, PLENTY, at(0));
        let path = put(&folder, 1, at(1)).path;
        assert_eq!((mode(temp.path()), mode(&path)), (0o700, 0o600));

        // Emptied while the app runs.
        fs::remove_dir_all(temp.path()).unwrap();
        put(&folder, 1, at(2));
        assert_eq!((mode(temp.path()), mode(&path)), (0o700, 0o600));

        // One that is there stays as it is.
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755)).unwrap();
        put(&open(&temp, PLENTY, at(3)), 2, at(4));
        assert_eq!(mode(temp.path()), 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn a_picture_that_others_could_see_is_closed_to_them() {
        use std::os::unix::fs::PermissionsExt;

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let open_to_all = |path: &Path| {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        };
        let temp = TempFolder::new("older");
        let path = put(&open(&temp, PLENTY, at(0)), 1, at(1)).path;
        let other = temp.path().join("holiday.png");
        fs::write(&other, PNG).unwrap();
        open_to_all(&path);
        open_to_all(&other);
        let folder = open(&temp, PLENTY, at(2));
        assert_eq!((mode(&path), mode(&other)), (0o600, 0o644));
        assert_eq!(folder.find(&key(1), at(3)).unwrap().path, path);
        assert_eq!(folder.files().latest, Some(at(3)), "that is no use of it");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_no_picture_of_ours() {
        let temp = TempFolder::new("link");
        fs::create_dir_all(temp.path()).unwrap();
        let target = temp.path().join("holiday.png");
        fs::write(&target, PNG).unwrap();
        let link = temp.path().join(format!("{}-33x17.png", key(1)));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let folder = open(&temp, PLENTY, at(0));
        assert_eq!(folder.find(&key(1), at(1)), None);
        // The picture replaces the link, not what it leads to.
        folder.put(key(1), &header(33), b"new", at(2)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), PNG);
        assert_eq!(fs::read(&link).unwrap(), b"new");
    }
}
