//! Finding the app and starting it.

use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use crate::paths;

const APP: &str = if cfg!(windows) {
    "allmedia.exe"
} else {
    "allmedia"
};

/// The app's program: the one that `ALLMEDIA_APP` names, for tests, or else
/// the one that this program was installed with.
pub(crate) fn find() -> Option<PathBuf> {
    paths::var("ALLMEDIA_APP").or_else(|| {
        // The real place, if the manifest names a link to it.
        let own = env::current_exe().and_then(|own| own.canonicalize()).ok()?;
        #[cfg(windows)]
        let own = plain(own);
        beside(own.parent()?)
    })
}

/// Not every program understands `\\?\`, and what the app is started by is
/// what it takes its own place for.
#[cfg(any(windows, test))]
fn plain(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(text) => crate::windows::plain(text).into(),
        None => path,
    }
}

fn beside(folder: &Path) -> Option<PathBuf> {
    let mut places = vec![folder.join(APP)];
    // A macOS bundle may keep its helpers in another folder than its main
    // program.
    if let Some(contents) = folder.parent().filter(|up| up.ends_with("Contents")) {
        places.push(contents.join("MacOS").join(APP));
    }
    places.into_iter().find(|place| place.is_file())
}

/// Starts `app` so that it outlives this program and the browser's care for
/// it, and has nothing of the browser's pipes.
pub(crate) fn start(app: &Path) -> io::Result<()> {
    let mut command = Command::new(app);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = spawn(&mut command)?;
    // An app that ends while this program still runs must not stay behind as
    // a dead process. The thread ends with either of them.
    thread::spawn(move || child.wait());
    Ok(())
}

/// In a process group of its own: Firefox ends the whole group of this
/// program when the extension disconnects.
#[cfg(unix)]
fn spawn(command: &mut Command) -> io::Result<std::process::Child> {
    std::os::unix::process::CommandExt::process_group(command, 0).spawn()
}

/// Outside of the job: Firefox puts this program in one and ends all of it
/// when the extension disconnects.
#[cfg(windows)]
fn spawn(command: &mut Command) -> io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const DETACHED: u32 = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;

    command
        .creation_flags(DETACHED | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        // The system says no if the job does not allow it.
        .or_else(|_| command.creation_flags(DETACHED).spawn())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn the_app_is_started_by_a_path_that_every_program_understands() {
        for (path, expected) in [
            (r"\\?\C:\AMD\allmedia.exe", r"C:\AMD\allmedia.exe"),
            (r"C:\AMD\allmedia.exe", r"C:\AMD\allmedia.exe"),
        ] {
            assert_eq!(plain(path.into()), PathBuf::from(expected));
        }
    }

    #[test]
    fn the_app_is_beside_this_program_or_in_its_bundle() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/native-host-tests")
            .join(format!("find-{}", std::process::id()));
        let contents = root.join("AMD.app").join("Contents");
        let (programs, helpers) = (contents.join("MacOS"), contents.join("Helpers"));
        fs::create_dir_all(&programs).unwrap();
        fs::create_dir_all(&helpers).unwrap();
        assert_eq!(beside(&programs), None);
        assert_eq!(beside(&helpers), None);

        let app = programs.join(APP);
        fs::write(&app, "").unwrap();
        assert_eq!(beside(&programs), Some(app.clone()));
        assert_eq!(beside(&helpers), Some(app));
        // Only in a bundle.
        assert_eq!(beside(&root), None);
        fs::remove_dir_all(&root).unwrap();
    }
}
