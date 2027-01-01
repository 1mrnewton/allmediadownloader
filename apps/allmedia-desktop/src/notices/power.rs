//! Putting the computer to sleep and shutting it down: one fixed program with
//! fixed arguments on each system, and no shell.
//!
//! Nothing here runs without a [`Leave`], so nothing here runs in a test build.

use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use allmedia_core::settings::WhenAllDone;

use super::system::Leave;
use crate::{format::is_hidden, sheet::one_line};

/// What the computer does when everything has finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Sleep,
    ShutDown,
}

impl End {
    /// `None` if the user wants nothing done, or wants what can't be done here.
    pub(super) fn of(wanted: WhenAllDone) -> Option<Self> {
        let end = match wanted {
            WhenAllDone::Nothing => return None,
            WhenAllDone::Sleep => Self::Sleep,
            WhenAllDone::ShutDown => Self::ShutDown,
        };
        call(end, HERE).map(|_| end)
    }
}

/// The systems, by what they are asked with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code, reason = "each system is one of these"))]
enum On {
    Mac,
    Windows,
    Linux,
}

const HERE: On = if cfg!(target_os = "macos") {
    On::Mac
} else if cfg!(target_os = "windows") {
    On::Windows
} else {
    On::Linux
};

/// A program and what it is given.
#[derive(Debug, PartialEq, Eq)]
struct Call {
    program: PathBuf,
    args: &'static [&'static str],
}

/// How a system is asked. `None` where it can't be.
fn call(end: End, on: On) -> Option<Call> {
    let (program, args): (PathBuf, &[&str]) = match (on, end) {
        // `man pmset`: "sleepnow causes an immediate system sleep." It needs no
        // rights.
        (On::Mac, End::Sleep) => ("/usr/bin/pmset".into(), &["sleepnow"]),
        // `shut down` is in the scripting dictionary of System Events ("Shut
        // Down the computer"). As with the item in the Apple menu, an app with
        // something unsaved can stop it. macOS asks the user once whether the
        // app may control System Events, with the words in
        // `packaging/macos/Info.plist`, and lets a signed app ask only with what
        // is in `packaging/macos/app.entitlements`:
        // https://developer.apple.com/documentation/bundleresources/information-property-list/nsappleeventsusagedescription
        (On::Mac, End::ShutDown) => (
            "/usr/bin/osascript".into(),
            &["-e", "tell application \"System Events\" to shut down"],
        ),
        // Both ask systemd-logind and come back before it is done:
        // https://www.freedesktop.org/software/systemd/man/latest/systemctl.html
        (On::Linux, End::Sleep) => ("/usr/bin/systemctl".into(), &["suspend"]),
        (On::Linux, End::ShutDown) => ("/usr/bin/systemctl".into(), &["poweroff"]),
        // `/t 0` is at once. Without `/f`, which only a longer wait implies, an
        // app with something unsaved can stop it:
        // https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown
        (On::Windows, End::ShutDown) => {
            let windows = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            let program = Path::new(&windows).join("System32").join("shutdown.exe");
            (program, &["/s", "/t", "0"])
        }
        // No program of Windows does it. `shutdown.exe` can only hibernate, and
        // `SetSuspendState` can't be called without `unsafe`:
        // https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-setsuspendstate
        // So the setting does not offer it there.
        (On::Windows, End::Sleep) => return None,
    };
    Some(Call { program, args })
}

/// Does it now. The error is what the system says, in one line. Waits for the
/// program, so not for the main thread.
pub(super) fn run(end: End, _leave: Leave) -> Result<(), String> {
    let call = call(end, HERE).ok_or("This system has no program for it.")?;
    let mut command = Command::new(&call.program);
    command
        .args(call.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    answer(command.output())
}

/// What the program has said, if it did not work.
fn answer(ended: io::Result<Output>) -> Result<(), String> {
    let ended = ended.map_err(|e| e.to_string())?;
    if ended.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&ended.stderr);
    let said = said.replace(
        |c: char| is_hidden(c) || (c.is_control() && !c.is_whitespace()),
        "",
    );
    let mut lines = said.lines().filter_map(one_line);
    Err(lines
        .next()
        .map_or_else(|| ended.status.to_string(), |line| line.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_is_asked_with_a_program_of_its_own() {
        let words = |end, on| {
            call(end, on).map(|call| {
                let program = call.program.to_str().unwrap().to_owned();
                (program, call.args.join(" "))
            })
        };
        let is = |program: &str, args: &str| Some((program.to_owned(), args.to_owned()));
        assert_eq!(words(End::Sleep, On::Mac), is("/usr/bin/pmset", "sleepnow"));
        assert_eq!(
            words(End::ShutDown, On::Mac),
            is(
                "/usr/bin/osascript",
                "-e tell application \"System Events\" to shut down"
            )
        );
        assert_eq!(
            words(End::Sleep, On::Linux),
            is("/usr/bin/systemctl", "suspend")
        );
        assert_eq!(
            words(End::ShutDown, On::Linux),
            is("/usr/bin/systemctl", "poweroff")
        );
        assert_eq!(words(End::Sleep, On::Windows), None);
        let (program, args) = words(End::ShutDown, On::Windows).unwrap();
        assert!(program.ends_with("shutdown.exe"), "{program}");
        assert_eq!(args, "/s /t 0");
    }

    /// The setting offers what can be done, and nothing else.
    #[test]
    fn what_is_offered_here_can_be_done() {
        use crate::settings::when_all_done_offers;
        assert_eq!(End::of(WhenAllDone::Nothing), None);
        for wanted in [WhenAllDone::Sleep, WhenAllDone::ShutDown] {
            let is_offered = when_all_done_offers(wanted);
            assert_eq!(End::of(wanted).is_some(), is_offered, "{wanted:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_the_system_says_is_one_clean_line() {
        use std::os::unix::process::ExitStatusExt;
        let ended = |code: i32, stderr: &str| {
            answer(Ok(Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: Vec::new(),
                stderr: stderr.into(),
            }))
        };
        assert_eq!(ended(0, "a warning"), Ok(()));
        let said = "\n  execution error:\tNot \u{202e}authorized.\u{7} (-1743)\nmore\n";
        let line = "execution error: Not authorized. (-1743)".to_owned();
        assert_eq!(ended(1, said), Err(line));
        assert!(ended(1, "").unwrap_err().contains('1'));
        let missing = io::Error::from(io::ErrorKind::NotFound);
        assert!(!answer(Err(missing)).unwrap_err().is_empty());
    }
}
