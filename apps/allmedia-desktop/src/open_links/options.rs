//! The options of the command line. They are read before anything else is
//! touched: whoever asks for the version is not the app, and leaves no trace.

use std::{
    ffi::OsString,
    fmt::Display,
    io::{self, Write},
    process::ExitCode,
};

use crate::APP_NAME;

/// What `--help` prints. The program for Windows has no console: there it is
/// seen only if it goes on to a file or to another program.
const HELP: &str = "\
Usage:
    allmedia [LINK]...    Open the app and add these links to its list
    allmedia --help       Print this text
    allmedia --version    Print the version

A link begins with http://, https:// or magnet:, and the path of a .torrent
file can be in its place. If the app is already running, it takes the links.

allmedia:add?url=LINK adds nothing yet: it puts one link into the link field
of the app. It is for web pages, and LINK is percent-encoded in it.

To download in the terminal, use `amd`.
";

/// macOS gives this number to an app that is opened for the first time after
/// it was downloaded.
const FROM_MACOS: &str = "-psn_";

/// The version before starts the new one with this and the number of its
/// process. It is normally gone before anything here is read. Where that did
/// not work the app goes on with it, and an update must not end in an error.
const FROM_UPDATER: &str = "--after-update=";

/// What an option is answered with. The app does not start then.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Help,
    Version,
    /// The name of the option, if it can be shown.
    Unknown(Option<String>),
}

/// What is there to open, without the options.
pub(crate) fn read(args: impl IntoIterator<Item = OsString>) -> Result<Vec<OsString>, Answer> {
    let mut args = args.into_iter();
    let mut to_open = Vec::new();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        match &*text {
            "-h" | "--help" => return Err(Answer::Help),
            "-V" | "--version" => return Err(Answer::Version),
            // From here on nothing is an option.
            "--" => to_open.extend(args.by_ref()),
            _ if text.starts_with(FROM_MACOS) || text.starts_with(FROM_UPDATER) => {}
            _ if text.starts_with('-') => return Err(Answer::Unknown(name_of(&text))),
            _ => to_open.push(arg),
        }
    }
    Ok(to_open)
}

/// The option without its value, which can be a secret. `None` if it is
/// nothing like an option: it may be anything.
fn name_of(option: &str) -> Option<String> {
    let name = option.split('=').next().unwrap_or_default();
    let is_plain = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (is_plain && name.len() <= 40).then(|| name.to_owned())
}

impl Answer {
    /// Prints it. The exit code is that of the program.
    pub(crate) fn give(&self) -> ExitCode {
        match self {
            Self::Help => print(
                io::stdout(),
                format_args!("{APP_NAME}, the desktop app\n\n{HELP}"),
            ),
            Self::Version => print(
                io::stdout(),
                format_args!("allmedia {}\n", env!("CARGO_PKG_VERSION")),
            ),
            Self::Unknown(name) => {
                let what = match name {
                    Some(name) => format!("option {name}"),
                    None => "such option".to_owned(),
                };
                print(
                    io::stderr(),
                    format_args!("allmedia has no {what}: see `allmedia --help`.\n"),
                );
                return ExitCode::from(2);
            }
        }
        ExitCode::SUCCESS
    }
}

/// Unlike `print!`, it does not mind that nobody reads it to the end.
fn print(mut to: impl Write, text: impl Display) {
    let _ = write!(to, "{text}").and_then(|()| to.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(args: &[&str]) -> Result<Vec<String>, Answer> {
        let args = args.iter().map(OsString::from);
        let to_open = super::read(args)?.into_iter();
        Ok(to_open.map(|arg| arg.into_string().unwrap()).collect())
    }

    #[test]
    fn options_are_told_from_what_is_to_be_opened() {
        let unknown = |name: &str| Err(Answer::Unknown(Some(name.to_owned())));
        let opened = |args: &[&str]| Ok(args.iter().map(|&arg| arg.to_owned()).collect());
        for (args, wanted) in [
            (&[] as &[&str], opened(&[])),
            (
                &["magnet:?xt=1", "a-b.torrent"],
                opened(&["magnet:?xt=1", "a-b.torrent"]),
            ),
            (&["-h"], Err(Answer::Help)),
            (&["https://a.example/f", "--help"], Err(Answer::Help)),
            (&["-V"], Err(Answer::Version)),
            (&["--version"], Err(Answer::Version)),
            // The first one counts.
            (&["--nonsense", "--help"], unknown("--nonsense")),
            (&["-x"], unknown("-x")),
            (&["-"], unknown("-")),
            (&["--token=s3cr3t"], unknown("--token")),
            (&["-https://a.example/s3cr3t"], Err(Answer::Unknown(None))),
            (&["--\u{1b}[31m"], Err(Answer::Unknown(None))),
            // From the system.
            (&["-psn_0_12345"], opened(&[])),
            (&["-psn_0_12345", "--help"], Err(Answer::Help)),
            // From the version before.
            (&["--after-update=17"], opened(&[])),
            (&["--after-update=17", "a.torrent"], opened(&["a.torrent"])),
            (&["--after-update"], unknown("--after-update")),
            // A file with a strange name.
            (
                &["--", "-x.torrent", "--help", "--"],
                opened(&["-x.torrent", "--help", "--"]),
            ),
        ] {
            assert_eq!(read(args), wanted, "{args:?}");
        }
    }

    #[test]
    fn the_help_fits_a_terminal() {
        for line in HELP.lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
    }
}
