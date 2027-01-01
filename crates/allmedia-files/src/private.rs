//! Who may read what an app keeps: on Unix its owner and nobody else. Links
//! hold logins and tokens, headers hold cookies, and a log names what somebody
//! downloads.
//!
//! On Windows a file has the rights of its folder, and the folders of a
//! user's profile are closed to other users. Nothing here changes rights
//! there, so a folder that the user has put elsewhere is as open as the one it
//! is in.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    io,
    path::{Path, PathBuf},
};

/// Makes `folder` for its owner only, if there is none. The folders above it
/// are made as the system makes them. One that is there stays as it is: the
/// user may have let somebody in. [`close_folder_to_others`] is for one that
/// nobody else has any business in.
///
/// A link in its place is an error, wherever it leads: the app has made the
/// folder itself, so the link is somebody else's doing. For a folder whose
/// place the user picks there is [`make_chosen_folder`].
pub fn make_folder(folder: &Path) -> io::Result<()> {
    make(folder, |folder| match fs::symlink_metadata(folder) {
        Ok(about) if about.is_dir() => Some(Ok(())),
        Ok(about) if about.is_symlink() => Some(Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "a link stands in the place of this folder",
        ))),
        _ => None,
    })
}

/// The same for a folder whose place is the user's choice, such as the one
/// with all of the app's data. A link there is how people keep it on another
/// disk, so one that leads to a folder is as good as a folder.
pub fn make_chosen_folder(folder: &Path) -> io::Result<()> {
    make(folder, |folder| folder.is_dir().then_some(Ok(())))
}

/// `there` says what to make of something that is in the place already, and
/// `None` if the error is the better answer.
fn make(folder: &Path, there: impl Fn(&Path) -> Option<io::Result<()>>) -> io::Result<()> {
    let folder = &without_slash(folder);
    // That of a bare file name: the one the process is in.
    if folder.as_os_str().is_empty() {
        return Ok(());
    }
    if let Some(above) = folder.parent() {
        fs::create_dir_all(above)?;
    }
    make_one_folder(folder).or_else(|e| there(folder).unwrap_or(Err(e)))
}

/// Makes a folder for its owner only in one that is there. It is an error if
/// there is something in its place.
pub fn make_one_folder(folder: &Path) -> io::Result<()> {
    let builder = &mut DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    builder.create(folder)
}

/// Whatever these options make, only its owner can read and write. A file that
/// is there keeps its rights: see [`close_to_others`].
pub fn for_owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// Takes from others what an older version of the app left them of this file.
/// It is fine if there is none, or something else than a file. Where a link
/// leads to a file, it is about that file: what is written through the link
/// ends up there.
///
/// An error says that others may still be able to read it: it is somebody
/// else's, or its disk knows no rights.
pub fn close_to_others(path: &Path) -> io::Result<()> {
    close(path, |path| fs::metadata(path), fs::Metadata::is_file)
}

/// The same for a folder, but not for what is in it. A link is no folder: what
/// it leads to stays as it is.
pub fn close_folder_to_others(path: &Path) -> io::Result<()> {
    let path = &without_slash(path);
    close(
        path,
        |path| fs::symlink_metadata(path),
        fs::Metadata::is_dir,
    )
}

/// With a slash at its end, the name of a link stands for what it leads to.
fn without_slash(path: &Path) -> PathBuf {
    path.components().collect()
}

#[cfg(not(unix))]
fn close(
    _: &Path,
    _: impl Fn(&Path) -> io::Result<fs::Metadata>,
    _: impl Fn(&fs::Metadata) -> bool,
) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn close(
    path: &Path,
    look: impl Fn(&Path) -> io::Result<fs::Metadata>,
    is_ours: impl Fn(&fs::Metadata) -> bool,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    const OTHERS: u32 = 0o077;

    let about = match look(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        about => about?,
    };
    let mode = about.permissions().mode();
    if mode & OTHERS == 0 || !is_ours(&about) {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o700))?;
    // Some file systems take the new rights and keep none.
    if look(path)?.permissions().mode() & OTHERS != 0 {
        return Err(io::Error::other("this disk keeps no rights of files"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folder;

    #[test]
    fn a_folder_is_made_with_those_above_it_and_only_once() {
        let temp = Folder::new("made");
        for make in [make_folder, make_chosen_folder] {
            let folder = temp.join("above").join("folder");
            make(&folder).unwrap();
            fs::write(folder.join("file"), "kept").unwrap();
            make(&folder).unwrap();
            assert_eq!(fs::read(folder.join("file")).unwrap(), b"kept");
            // A file is no folder.
            assert!(make(&folder.join("file")).is_err());
            assert!(make(&folder.join("file").join("below")).is_err());
            // The folder that the process is in.
            make(Path::new("")).unwrap();
            fs::remove_dir_all(temp.join("above")).unwrap();
        }
        assert!(make_one_folder(&temp.join("above").join("folder")).is_err());
    }

    #[cfg(unix)]
    mod rights {
        use std::os::unix::fs::symlink;

        use super::*;
        use crate::testing::{mode, set_mode};

        /// There is no moment at which others could open them.
        #[test]
        fn what_is_made_is_made_with_its_rights() {
            let temp = Folder::new("rights");
            // As the system makes one.
            let control = temp.join("control");
            fs::create_dir(&control).unwrap();
            for make in [make_folder, make_chosen_folder] {
                let folder = temp.join("above").join("folder");
                make(&folder).unwrap();
                assert_eq!(mode(&folder), 0o700);
                assert_eq!(mode(&temp.join("above")), mode(&control));
                fs::remove_dir_all(temp.join("above")).unwrap();
            }
            let file = temp.join("file");
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            for_owner_only(&mut options).open(&file).unwrap();
            assert_eq!(mode(&file), 0o600);
        }

        #[test]
        fn what_others_could_read_is_closed_when_that_is_asked_for() {
            let temp = Folder::new("closed");
            let (folder, file) = (temp.join("folder"), temp.join("folder/file"));
            fs::create_dir(&folder).unwrap();
            fs::write(&file, "kept").unwrap();
            set_mode(&folder, 0o755);
            set_mode(&file, 0o644);
            // The user may have let somebody in.
            make_folder(&folder).unwrap();
            make_chosen_folder(&folder).unwrap();
            // Each for its own kind.
            close_folder_to_others(&file).unwrap();
            close_to_others(&folder).unwrap();
            assert_eq!((mode(&folder), mode(&file)), (0o755, 0o644));

            close_folder_to_others(&folder).unwrap();
            close_to_others(&file).unwrap();
            assert_eq!((mode(&folder), mode(&file)), (0o700, 0o600));
            assert_eq!(fs::read(&file).unwrap(), b"kept");
            close_folder_to_others(&temp.join("none")).unwrap();
            close_to_others(&temp.join("none")).unwrap();
        }

        #[test]
        fn a_link_in_place_of_a_folder_is_not_followed() {
            let temp = Folder::new("link");
            let (theirs, link) = (temp.join("theirs"), temp.join("link"));
            fs::create_dir(&theirs).unwrap();
            set_mode(&theirs, 0o755);
            symlink(&theirs, &link).unwrap();
            for name in ["link", "link/", "link/."] {
                let link = temp.join(name);
                let error = make_folder(&link).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::NotADirectory, "{name}");
                close_folder_to_others(&link).unwrap();
                assert_eq!(mode(&theirs), 0o755, "{name}");
            }
            // Where the user says what goes where, it is the user's link.
            make_chosen_folder(&link).unwrap();
            assert_eq!(mode(&theirs), 0o755);

            // One that leads nowhere is no folder to anybody, and nothing is
            // made where it points.
            fs::remove_dir(&theirs).unwrap();
            assert!(make_folder(&link).is_err());
            assert!(make_chosen_folder(&link).is_err());
            assert!(!theirs.exists());
        }

        #[test]
        fn a_link_to_a_file_is_about_that_file() {
            let temp = Folder::new("file-link");
            let (file, link) = (temp.join("file"), temp.join("link"));
            fs::write(&file, "x").unwrap();
            set_mode(&file, 0o644);
            symlink(&file, &link).unwrap();
            close_to_others(&link).unwrap();
            assert_eq!(mode(&file), 0o600);
        }
    }
}
