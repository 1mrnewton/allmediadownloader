//! Starting the new version once the old one has ended.
//!
//! The old process starts the new program at once, with a word that tells it
//! to wait, and gives it one end of a pipe to read from. It never writes to
//! the other end, and never closes it. The system does that when the process
//! ends, however it ends.

use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    process,
};

use super::{InstallError, tools, tools::Tools};

/// The word, followed by the id of the process to wait for. The program that
/// writes it and the one that reads it are two versions of the app, so this
/// must never change.
const WAIT: &str = "--after-update=";

/// Starts `program`, which waits for the end of this process and then begins
/// with `args`.
pub(super) fn start(
    tools: &dyn Tools,
    program: &Path,
    args: &[OsString],
) -> Result<(), InstallError> {
    let wait = OsString::from(format!("{WAIT}{}", process::id()));
    let mut all = vec![wait.as_os_str()];
    all.extend(args.iter().map(OsString::as_os_str));
    let started = io::pipe().and_then(|(gate, held)| {
        tools.start(program, &all, gate.into())?;
        // From here on only the end of this process closes it. Programs that
        // are started later do not get a copy.
        std::mem::forget(held);
        Ok(())
    });
    started.map_err(|e| tools::failed(program, e.to_string()))
}

/// Has to be the first thing in the `main` of the app, before it looks at its
/// arguments or for another process of its own.
///
/// If [`Installed::start_again`](super::Installed::start_again) of the version
/// before started this process, it waits here until that one has ended, and
/// then begins anew with the arguments that were meant for it. In every other
/// case this returns at once.
///
/// **Never take this out of an app that has it:** the version before counts on
/// it. On Windows it does nothing, as the installer is on its own there.
pub fn wait_for_old_version() {
    #[cfg(unix)]
    {
        let mut args = std::env::args_os();
        let name = args.next();
        if let Some(old) = args.next().as_deref().and_then(old_process) {
            unix::wait_for(old);
            let error = unix::begin(name, args);
            // It has waited, so it can go on as it is. The app gets to see the
            // word as well, and has to pass over it.
            tracing::warn!(%error, "the new version could not begin anew");
        }
    }
}

/// The id in the word, if this is the word.
#[cfg_attr(not(unix), allow(dead_code))]
fn old_process(arg: &OsStr) -> Option<u32> {
    arg.to_str()?.strip_prefix(WAIT)?.parse().ok()
}

#[cfg(unix)]
mod unix {
    use std::{
        env,
        ffi::OsString,
        io,
        os::unix::process::{CommandExt, parent_id},
        process::{Command, Stdio},
        thread,
        time::Duration,
    };

    pub(super) fn wait_for(old: u32) {
        // Ends when the pipe is closed. Nobody writes to it.
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        // A process that ends closes its files one by one, and the lock on the
        // app's data may be among the last. Only after that does it stop being
        // the parent of this one. If it is not the parent to begin with, there
        // is something between the two that has to end as well.
        while parent_id() == old {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Replaces this process with a new run of its program. Returns only if
    /// that fails.
    pub(super) fn begin(name: Option<OsString>, args: env::ArgsOs) -> io::Error {
        let program = match env::current_exe() {
            Ok(program) => program,
            Err(e) => return e,
        };
        let mut command = Command::new(program);
        if let Some(name) = name {
            command.arg0(name);
        }
        command.args(args).stdin(Stdio::null()).exec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whole_word_is_the_word() {
        let id = |arg: &str| old_process(OsStr::new(arg));
        assert_eq!(id("--after-update=17"), Some(17));
        for other in ["--after-update", "--after-update=", "--after-update=x", ""] {
            assert_eq!(id(other), None, "{other}");
        }
    }
}
