//! The file under the log: appends whole lines and starts over at the cap.

use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct CappedFile {
    path: PathBuf,
    max_size: u64,
    /// `None` after something went wrong with it; the next line opens it
    /// again.
    file: Option<File>,
}

impl CappedFile {
    pub(crate) fn open(path: &Path, max_size: u64) -> io::Result<Self> {
        if let Some(folder) = path.parent() {
            make_folder(folder)?;
        }
        let mut file = open_or_make(path)?;
        // Moved aside by a version of the app that let others read the log.
        #[cfg(unix)]
        close_to_others(&older(path));
        // A full disk is what cuts a line short, and it may be full still.
        // That is no reason to go without a log: the next line tries again.
        let ready = end_last_line(&mut file).is_ok();
        Ok(Self {
            path: path.to_owned(),
            max_size,
            file: ready.then_some(file),
        })
    }

    /// Appends one line, its line break included. A line that cannot be
    /// written is dropped.
    pub(crate) fn write(&mut self, line: &str) {
        let Ok((mut file, size)) = self.current() else {
            return;
        };
        if size > 0 && size + line.len() as u64 > self.max_size {
            // Closed first: not every system renames an open file.
            drop(file);
            self.start_over();
            let Ok((next, _)) = append_to(&self.path) else {
                return;
            };
            file = next;
        }
        // One write per line: lines of a second process that shares the file
        // never land in the middle of one of ours.
        if file.write_all(line.as_bytes()).is_ok() {
            self.file = Some(file);
        }
        // After a failed write, on a full disk mostly, part of the line may
        // be in the file. Opening it again sees to that.
    }

    /// The file at the path, and its size. The one we have open may have been
    /// deleted since, or moved aside by a second copy of the app: writing to
    /// it still works then, but nobody would find the lines.
    fn current(&mut self) -> io::Result<(File, u64)> {
        if let Some(file) = self.file.take() {
            let ours = file.metadata().map(|m| m.len());
            let there = fs::metadata(&self.path).map(|m| m.len());
            if let (Ok(ours), Ok(there)) = (ours, there)
                && ours == there
            {
                return Ok((file, ours));
            }
        }
        if let Some(folder) = self.path.parent() {
            // Only the log's own folder. If more is missing, the data folder
            // is gone, and making an empty one would hide that.
            let _ = make_one_folder(folder);
        }
        append_to(&self.path)
    }

    /// Makes room at the path: the file moves aside, or loses its older half
    /// where it cannot.
    fn start_over(&self) {
        if fs::rename(&self.path, older(&self.path)).is_err() {
            let text = fs::read(&self.path).unwrap_or_default();
            let half = usize::try_from(self.max_size / 2).unwrap_or(usize::MAX);
            let tail = &text[text.len().saturating_sub(half)..];
            // The first line of that tail is most likely cut.
            let whole = tail.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
            let _ = fs::write(&self.path, &tail[whole..]);
        }
    }
}

/// Opens the file for appending, at the start of a line, and gives its size.
fn append_to(path: &Path) -> io::Result<(File, u64)> {
    let mut file = open_or_make(path)?;
    let size = end_last_line(&mut file)?;
    Ok((file, size))
}

fn open_or_make(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true).read(true);
    let file = for_owner_only(&mut options).open(path)?;
    #[cfg(unix)]
    close_to_others(path);
    Ok(file)
}

/// Ends the last line if it was cut short, so that the next one starts on its
/// own. Gives the file's size.
fn end_last_line(file: &mut File) -> io::Result<u64> {
    let size = file.metadata()?.len();
    if size == 0 {
        return Ok(0);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(size);
    }
    file.write_all(b"\n")?;
    Ok(size + 1)
}

/// Read and write for the file's owner. A log names what somebody downloads.
#[cfg(unix)]
const OWNER_ONLY: u32 = 0o600;

/// Whatever these options make, nobody but its owner can read. On Windows it
/// has the rights of its folder.
pub(crate) fn for_owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, OWNER_ONLY);
    options
}

/// Makes a folder in one that is there. Nobody but its owner can open it. On
/// Windows it has the rights of the one it is in.
pub(crate) fn make_one_folder(folder: &Path) -> io::Result<()> {
    let builder = &mut DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    builder.create(folder)
}

/// Makes `folder` for its owner only, if there is none. The folders above it
/// are made as the system makes them. One that is there stays as it is: the
/// user may have let somebody in.
pub(crate) fn make_folder(folder: &Path) -> io::Result<()> {
    // That of a bare file name: the one the process is in.
    if folder.as_os_str().is_empty() {
        return Ok(());
    }
    if let Some(above) = folder.parent() {
        fs::create_dir_all(above)?;
    }
    match make_one_folder(folder) {
        Err(_) if folder.is_dir() => Ok(()),
        made => made,
    }
}

/// For a file that was there before with other rights. If it cannot be done
/// (the file is somebody else's), a log is still better than none.
#[cfg(unix)]
fn close_to_others(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    // Not a folder that is in the way of the file.
    let open = fs::metadata(path)
        .is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o077 != 0);
    if open {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(OWNER_ONLY));
    }
}

/// The lines in the last `max` bytes of the log at `path`. If that is all of
/// it, those in the last `max` bytes of the older file beside it come first.
/// Reads the files as they are and waits for no lock: a panic may come from a
/// thread that is writing a line.
pub(crate) fn newest_lines(path: &Path, max: u64) -> String {
    // The lines, and whether they are all of the file.
    let tail = |path: &Path| -> io::Result<(Vec<u8>, bool)> {
        let mut file = File::open(path)?;
        let from = file.metadata()?.len().saturating_sub(max);
        file.seek(SeekFrom::Start(from))?;
        let mut text = Vec::new();
        // Bounded: another thread may write as fast as this one reads.
        file.take(max).read_to_end(&mut text)?;
        if from > 0 {
            // The first line is most likely cut, and what it lost may be the
            // word that says that the rest is a secret.
            let cut = text.iter().position(|&b| b == b'\n');
            text.drain(..cut.map_or(text.len(), |end| end + 1));
        }
        Ok((text, from == 0))
    };
    let (newest, all) = tail(path).unwrap_or((Vec::new(), true));
    // A log that has just started over is nearly empty. The older lines are
    // only of use if none is missing between them and the others.
    let mut text = Vec::new();
    if all && let Ok((before, _)) = tail(&older(path)) {
        text = before;
    }
    text.extend(newest);
    String::from_utf8_lossy(&text).into_owned()
}

/// `<name>.1`, beside the file.
pub(crate) fn older(path: &Path) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(".1");
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folder;

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_line_cut_short_does_not_take_the_next_one_with_it() {
        let folder = Folder::new("torn");
        let path = folder.path().join("test.log");
        // What a full disk or a crash leaves behind.
        fs::write(&path, "whole\nhalf a li").unwrap();
        let mut log = CappedFile::open(&path, 1000).unwrap();
        log.write("next\n");
        assert_eq!(read(&path), "whole\nhalf a li\nnext\n");
        // An end that is whole gets no empty line.
        CappedFile::open(&path, 1000).unwrap().write("last\n");
        assert_eq!(read(&path), "whole\nhalf a li\nnext\nlast\n");
    }

    #[test]
    fn a_failed_write_costs_its_own_line_only() {
        let folder = Folder::new("failed-write");
        let path = folder.path().join("test.log");
        let mut log = CappedFile::open(&path, 1000).unwrap();
        log.write("one\n");
        // Nothing can be written through a handle for reading.
        log.file = Some(File::open(&path).unwrap());
        log.write("two\n");
        log.write("three\n");
        assert_eq!(read(&path), "one\nthree\n");
    }

    #[test]
    fn a_deleted_file_is_made_again() {
        let folder = Folder::new("deleted");
        let path = folder.log();
        let mut log = CappedFile::open(&path, 1000).unwrap();
        log.write("one\n");
        fs::remove_file(&path).unwrap();
        log.write("two\n");
        assert_eq!(read(&path), "two\n");
        // The log's own folder as well.
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        log.write("three\n");
        assert_eq!(read(&path), "three\n");
        // The folder it is in is not ours to make: it may be on a disk that
        // was taken out.
        fs::remove_dir_all(folder.path()).unwrap();
        log.write("four\n");
        assert!(!folder.path().exists());
    }

    #[test]
    fn a_file_moved_aside_by_another_process_is_followed() {
        let folder = Folder::new("two-processes");
        let path = folder.path().join("test.log");
        let mut ours = CappedFile::open(&path, 20).unwrap();
        ours.write("our first line\n");
        // A second copy of the app starts, reaches the cap and ends.
        let mut theirs = CappedFile::open(&path, 20).unwrap();
        theirs.write("theirs\n");
        assert_eq!(read(&older(&path)), "our first line\n");
        // Ours sees the new file, and does not move it over the older one.
        ours.write("our second\n");
        assert_eq!(read(&path), "theirs\nour second\n");
        assert_eq!(read(&older(&path)), "our first line\n");
    }

    #[test]
    fn the_newest_lines_stay_when_the_file_cannot_be_moved_aside() {
        let folder = Folder::new("blocked");
        let path = folder.path().join("test.log");
        // A folder stands where the older file would go.
        let in_the_way = older(&path).join("in the way");
        fs::create_dir_all(&in_the_way).unwrap();
        let mut log = CappedFile::open(&path, 100).unwrap();
        assert!(in_the_way.is_dir(), "it can still be opened");
        let line = |n: usize| format!("line {n:04}\n");
        // The last line is one that makes room first.
        for n in 0..51 {
            log.write(&line(n));
            assert!(fs::metadata(&path).unwrap().len() <= 100);
        }
        let text = read(&path);
        let kept = text.lines().count();
        assert!(kept >= 5, "{text}");
        assert_eq!(text, (51 - kept..51).map(line).collect::<String>());
    }

    #[test]
    fn the_newest_lines_go_back_into_the_older_file() {
        let folder = Folder::new("newest");
        let path = folder.path().join("test.log");
        assert_eq!(newest_lines(&path, 100), "");
        let mut log = CappedFile::open(&path, 20).unwrap();
        for n in 1..=5 {
            log.write(&format!("line {n}\n"));
        }
        assert_eq!(newest_lines(&path, 100), "line 3\nline 4\nline 5\n");
        // A line that is not all there is left out.
        assert_eq!(newest_lines(&path, 10), "line 4\nline 5\n");
        assert_eq!(newest_lines(&path, 4), "");
        fs::write(&path, [0xff, b'a', b'\n']).unwrap();
        fs::remove_file(older(&path)).unwrap();
        assert_eq!(newest_lines(&path, 100), "\u{fffd}a\n");
    }

    #[test]
    fn no_lines_are_missing_between_the_newest_ones() {
        let folder = Folder::new("no-gap");
        let path = folder.path().join("test.log");
        let lines = |range: std::ops::Range<usize>| -> String {
            range.map(|n| format!("line {n:04}\n")).collect()
        };
        fs::write(older(&path), lines(0..100)).unwrap();
        fs::write(&path, lines(100..200)).unwrap();
        // Of ten bytes each, and the first one is always cut.
        for (max, first) in [(50, 196), (990, 102), (999, 101), (1000, 0)] {
            assert_eq!(newest_lines(&path, max), lines(first..200), "{max}");
        }
        // It was moved aside a moment ago.
        fs::remove_file(&path).unwrap();
        assert_eq!(newest_lines(&path, 50), lines(96..100));
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;

        let folder = Folder::new("owner");
        let path = folder.log();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let mut log = CappedFile::open(&path, 10).unwrap();
        log.write("line one\n");
        log.write("line two\n");
        assert_eq!((mode(&path), mode(&older(&path))), (0o600, 0o600));

        // Files that others could read until now are closed to them.
        for path in [&path, &older(&path)] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        CappedFile::open(&path, 10).unwrap();
        assert_eq!((mode(&path), mode(&older(&path))), (0o600, 0o600));
        assert_eq!(read(&older(&path)), "line one\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_made_for_the_file_is_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let folder = Folder::new("owner-folder");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        // Made as the system makes a folder.
        let control = folder.path().join("control");
        fs::create_dir(&control).unwrap();

        let above = folder.path().join("above");
        let logs = above.join("logs");
        let path = logs.join("test.log");
        let mut log = CappedFile::open(&path, 1000).unwrap();
        assert_eq!((mode(&logs), mode(&above)), (0o700, mode(&control)));

        // One that is there stays as it is.
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();
        CappedFile::open(&path, 1000).unwrap();
        assert_eq!(mode(&logs), 0o755);

        // Deleted while the app runs.
        fs::remove_dir_all(&logs).unwrap();
        log.write("line\n");
        assert_eq!((mode(&logs), mode(&path)), (0o700, 0o600));
    }
}
