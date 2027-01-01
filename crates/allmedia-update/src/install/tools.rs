//! The programs of the system that are called, and the one way to call them.

use std::{
    ffi::OsStr,
    fmt, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use super::{InstallError, place};
use crate::{Error, OsVersion, folder};

/// With their full paths, so that `$PATH` has no say. No shell sees any of
/// this: what is handed over is a list of arguments, whatever is in them.
pub(crate) const HDIUTIL: &str = "/usr/bin/hdiutil";
pub(crate) const CODESIGN: &str = "/usr/bin/codesign";
pub(crate) const DITTO: &str = "/usr/bin/ditto";

/// What a program said, and how it ended.
#[derive(Debug, Clone, Default)]
pub(crate) struct Said {
    /// `None` if a signal ended it.
    pub(crate) code: Option<i32>,
    pub(crate) errors: String,
}

impl Said {
    pub(crate) fn is_ok(&self) -> bool {
        self.code == Some(0)
    }

    /// The last line, which is the one that says what was wrong.
    pub(crate) fn last_line(&self) -> String {
        let line = self.errors.lines().rev().find(|line| !line.is_empty());
        match (line, self.code) {
            (Some(line), _) => line.trim().to_owned(),
            (None, Some(code)) => format!("it ended with {code}"),
            (None, None) => "a signal ended it".to_owned(),
        }
    }
}

/// Everything that reaches out of this process, so that tests can put
/// something else in its place.
pub(crate) trait Tools: fmt::Debug + Send + Sync {
    /// Runs a program to its end.
    fn run(&self, program: &Path, args: &[&OsStr]) -> io::Result<Said>;

    /// Starts a program that goes on by itself.
    fn start(&self, program: &Path, args: &[&OsStr], input: Stdio) -> io::Result<()>;

    /// Gives each of two files or folders the name of the other, in one step.
    fn exchange(&self, one: &Path, other: &Path) -> io::Result<()> {
        place::exchange(one, other)
    }

    /// Deletes a file or a folder that an install left over, if it is there.
    fn remove(&self, path: &Path) -> Result<(), Error> {
        place::remove(path)
    }

    /// The version of the system, if it can be told.
    fn os_version(&self) -> Option<OsVersion> {
        OsVersion::current()
    }

    /// A step is done. A test can end the process here.
    fn reached(&self, _step: Step) {}
}

/// After what an install can be cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The disk image is attached.
    Attached,
    /// What is in it was found right.
    Checked,
    /// The new app is beside the old one.
    Copied,
    /// The disk image is gone.
    Detached,
    /// The copy was found right.
    CopyChecked,
    /// The old app was moved aside and the new one is not at its place yet.
    /// Only on a disk that can't exchange two names.
    Between,
    /// The new app is at its place.
    Swapped,
    /// The old one has the name under which it is deleted later.
    PutAside,
}

/// Runs `program` and fails if it does.
pub(crate) fn run(tools: &dyn Tools, program: &str, args: &[&OsStr]) -> Result<Said, InstallError> {
    let said = ask(tools, program, args)?;
    match said.is_ok() {
        true => Ok(said),
        false => Err(failed(program, said.last_line())),
    }
}

/// Copies an app with all that belongs to it.
pub(crate) fn copy(tools: &dyn Tools, from: &Path, to: &Path) -> Result<(), InstallError> {
    let said = ask(tools, DITTO, &[from.as_os_str(), to.as_os_str()])?;
    if said.is_ok() {
        return Ok(());
    }
    // It gives every failure the same number. The text is that of the system
    // for this error, and was the same with a German locale.
    let mut lines = said.errors.lines();
    Err(
        match lines.any(|line| line.trim_end().ends_with(": No space left on device")) {
            true => folder::failed(to)(io::ErrorKind::StorageFull.into()).into(),
            false => failed(DITTO, said.last_line()),
        },
    )
}

/// Runs `program`, whatever it answers.
pub(crate) fn ask(tools: &dyn Tools, program: &str, args: &[&OsStr]) -> Result<Said, InstallError> {
    let said = tools.run(Path::new(program), args);
    said.map_err(|e| failed(program, e.to_string()))
}

pub(crate) fn failed(program: impl Into<PathBuf>, said: String) -> InstallError {
    InstallError::Tool {
        program: program.into(),
        said,
    }
}

/// The programs that are really there.
#[derive(Debug)]
pub(crate) struct Real;

impl Tools for Real {
    fn run(&self, program: &Path, args: &[&OsStr]) -> io::Result<Said> {
        // An image can ask for a password or show a licence. There is nobody
        // to answer.
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        Ok(Said {
            code: output.status.code(),
            errors: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn start(&self, program: &Path, args: &[&OsStr], input: Stdio) -> io::Result<()> {
        let mut command = Command::new(program);
        // What an AppImage told this program about itself is not true for the
        // next one.
        for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
            command.env_remove(name);
        }
        command.args(args).stdin(input).spawn().map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_that_matters_is_told() {
        let said = |code, errors: &str| {
            let errors = errors.to_owned();
            Said { code, errors }.last_line()
        };
        let text = "WARNING: old\nhdiutil: attach failed - no\n\n";
        assert_eq!(said(Some(1), text), "hdiutil: attach failed - no");
        assert_eq!(said(Some(2), ""), "it ended with 2");
        assert_eq!(said(None, ""), "a signal ended it");
    }
}
