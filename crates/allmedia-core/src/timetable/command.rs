//! Running the command that follows a download.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use allmedia_settings::read_command;
use tokio::sync::oneshot;
use tracing::warn;

/// How long the other jobs wait for the command to begin. It begins in no
/// time, unless its program is on a disk that sleeps.
const BEGIN: Duration = Duration::from_secs(1);

/// Runs the typed command with the path of `file` as the last argument.
/// Returns when it has begun; nobody waits for its end, and it goes on when
/// the app is closed.
///
/// It gets nothing to read, and what it writes is not kept. It is told
/// nothing but the path: its environment is the app's own. What goes wrong is
/// one line in the log with the name of the program. Its arguments can be
/// private and are not in it.
pub(crate) async fn run(typed: &str, file: &Path) {
    let mut words = match read_command(typed) {
        Ok(words) => words.into_iter(),
        // It was refused when it was set.
        Err(why) => return warn!("the command after a download can't be read: {why}"),
    };
    let Some(program) = words.next() else {
        return;
    };
    // For a program that is somewhere else than the app.
    let file = std::path::absolute(file).unwrap_or_else(|_| file.to_owned());
    let mut command = Command::new(&program);
    command
        .args(words.map(OsString::from).chain([file.into()]))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    without_window(&mut command);

    let name = PathBuf::from(&program);
    let name = name.file_name().unwrap_or(name.as_os_str());
    let name = name.to_string_lossy().into_owned();
    let (begun, has_begun) = oneshot::channel();
    // A thread of its own, for a runtime waits for its tasks when it ends.
    let thread = std::thread::Builder::new().name("allmedia-then-run".into());
    let watch = {
        let name = name.clone();
        move || {
            let child = command.spawn();
            let _ = begun.send(());
            // Somebody has to ask how it ended, or the system keeps it.
            match child.and_then(|mut child| child.wait()) {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    warn!(program = %name, "the command after a download failed: {status}");
                }
                Err(e) => {
                    warn!(program = %name, "couldn't run the command after a download: {e}");
                }
            }
        }
    };
    if let Err(e) = thread.spawn(watch) {
        warn!(program = %name, "couldn't run the command after a download: {e}");
        return;
    }
    let _ = tokio::time::timeout(BEGIN, has_begun).await;
}

/// Without this a black window opens for each program without one of its own.
#[cfg(windows)]
fn without_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn without_window(_: &mut Command) {}
