//! Which file a name stands for. Two runs that share a folder need to know:
//! while one waits for the lock on a file, the other may remove the file and
//! make a new one of that name.

use std::{fs::File, io, path::Path};

/// Whether both paths lead to one file or folder. Links are followed. `false`
/// if there is nothing at one of them.
pub fn is_same(one: &Path, other: &Path) -> io::Result<bool> {
    Ok(match (Id::at(one)?, Id::at(other)?) {
        (Some(one), Some(other)) => one == other,
        _ => false,
    })
}

/// Whether the open file is the one that has this name now.
pub fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    match Id::at(path)? {
        Some(there) => Ok(there == Id::of(file)?),
        None => Ok(false),
    }
}

/// Whether the error is what one gets for a file in a folder that another run
/// is removing at this moment: the thing is gone, or will be at once.
pub fn is_removal(error: &io::Error) -> bool {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists => true,
        // macOS, for a new file in a folder that goes in the same instant.
        io::ErrorKind::InvalidInput => true,
        // Windows, for a file that is removed but still open somewhere.
        io::ErrorKind::PermissionDenied => cfg!(windows),
        _ => false,
    }
}

/// The disk a file is on, and its number there.
#[cfg(unix)]
#[derive(PartialEq)]
struct Id(u64, u64);

#[cfg(unix)]
impl Id {
    fn of(file: &File) -> io::Result<Self> {
        file.metadata().map(|about| Self::from(&about))
    }

    fn at(path: &Path) -> io::Result<Option<Self>> {
        there(std::fs::metadata(path).map(|about| Self::from(&about)))
    }

    fn from(about: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(about.dev(), about.ino())
    }
}

/// The same on Windows, where a number is good only while the file is open.
/// So this keeps it open.
#[cfg(windows)]
#[derive(PartialEq)]
struct Id(same_file::Handle);

#[cfg(windows)]
impl Id {
    fn of(file: &File) -> io::Result<Self> {
        same_file::Handle::from_file(file.try_clone()?).map(Self)
    }

    fn at(path: &Path) -> io::Result<Option<Self>> {
        there(same_file::Handle::from_path(path).map(Self))
    }
}

fn there<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        found => found.map(Some),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testing::Folder;

    #[test]
    fn a_file_that_was_replaced_is_another_one() {
        let temp = Folder::new("same-open");
        let (path, moved) = (temp.join("lock"), temp.join("moved"));
        let file = File::create(&path).unwrap();
        assert!(is_at(&file, &path).unwrap());
        fs::rename(&path, &moved).unwrap();
        assert!(!is_at(&file, &path).unwrap());
        // As like the other as can be.
        let time = file.metadata().unwrap().modified().unwrap();
        File::create(&path).unwrap().set_modified(time).unwrap();
        assert!(!is_at(&file, &path).unwrap());
        assert!(is_at(&file, &moved).unwrap());
    }

    #[test]
    fn two_ways_to_write_a_path_are_one_file() {
        let temp = Folder::new("same-path");
        let (one, other) = (temp.join("one"), temp.join("other"));
        fs::write(&one, "x").unwrap();
        fs::write(&other, "x").unwrap();
        fs::hard_link(&one, temp.join("again")).unwrap();
        fs::create_dir(temp.join("folder")).unwrap();
        let by_detour = temp.join("folder").join("..").join("one");
        for (path, same) in [
            (&one, true),
            (&by_detour, true),
            (&temp.join("again"), true),
            (&other, false),
            (&temp.join("folder"), false),
            (&temp.join("none"), false),
        ] {
            assert_eq!(is_same(&one, path).unwrap(), same, "{}", path.display());
            assert_eq!(is_same(path, &one).unwrap(), same, "{}", path.display());
        }
        let folder = temp.join("folder");
        assert!(is_same(&folder, &folder.join("..").join("folder")).unwrap());
        // Nothing is no file.
        assert!(!is_same(&temp.join("none"), &temp.join("none")).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_the_file_it_leads_to() {
        let temp = Folder::new("same-link");
        let (file, link) = (temp.join("file"), temp.join("link"));
        fs::write(&file, "x").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(is_same(&file, &link).unwrap());
    }

    #[test]
    fn a_full_disk_is_no_removal() {
        use io::ErrorKind::*;
        for kind in [NotFound, AlreadyExists, InvalidInput] {
            assert!(is_removal(&kind.into()), "{kind}");
        }
        assert_eq!(is_removal(&PermissionDenied.into()), cfg!(windows));
        for kind in [StorageFull, TimedOut, ReadOnlyFilesystem] {
            assert!(!is_removal(&kind.into()), "{kind}");
        }
    }
}
