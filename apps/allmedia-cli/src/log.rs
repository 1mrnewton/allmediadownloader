//! The log of `amd get` and `amd info`: `logs/amd.log` in the data folder,
//! and on standard error too with `-v`.
//!
//! The app writes `allmedia.log` in the same folder. Runs of `amd` at the
//! same time share one file, which `allmedia-log` allows: no line lands
//! inside another. One thing it cannot promise is said in the help: when two
//! runs find the file full at the same moment, both move it aside, and the
//! second move overwrites what the first one kept.
//!
//! Nothing secret goes in: links without login and query
//! ([`allmedia_log::bare_link`]), and never the value of a header.

use std::{fmt::Display, path::PathBuf};

use allmedia_log::{Config, Level};
use allmedia_store::private::make_folder;
use tracing::{error, info};

use crate::{failure::plain, link::Source, paths, ui};

/// The log takes everything from targets that start with `allmedia`, and
/// from others warnings only. This crate is called `amd`.
const TARGET: &str = "allmedia_cli";

pub(crate) fn file() -> PathBuf {
    paths::data().join("logs").join("amd.log")
}

/// Starts the log and writes down which command runs. Without a log the
/// command works all the same, after a warning. A text that is no link is
/// not written down: nobody knows what it is.
pub(crate) fn start(command: &str, source: Option<&Source>, verbose: bool) {
    // Before the log makes its own folder in it, for which it would make this
    // one as any other. If there can be none, the log says so.
    let _ = make_folder(&paths::data());
    let config = Config {
        level: if verbose { Level::DEBUG } else { Level::INFO },
        stderr: verbose,
        ..Config::new(file())
    };
    if let Err(e) = allmedia_log::init(config) {
        let too = if verbose { ", so -v shows nothing" } else { "" };
        let why = plain(&e.to_string());
        ui::message(format_args!("warning: {why}{too}"));
    }
    info!(
        target: TARGET,
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        link = source.map_or("none".into(), Source::in_the_log),
        "amd {command}"
    );
}

/// Writes down what ended the command.
pub(crate) fn failed(why: impl Display) {
    error!(target: TARGET, "{why}");
}

/// A message with every link in it cut down to scheme, host and path. What
/// a terminal shows ends up in bug reports as easily as the log does.
pub(crate) fn bare_links(text: &str) -> String {
    let word = |word: &str| {
        let Some(colon) = word.find("://") else {
            return word.to_owned();
        };
        // Something may stand right before the link, a bracket mostly.
        let in_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
        let before = word[..colon].trim_end_matches(in_scheme).len();
        let link = allmedia_log::bare_link(&word[before..]);
        format!("{}{link}", &word[..before])
    };
    text.split(' ').map(word).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_in_a_message_lose_their_secrets_only() {
        for (text, kept) in [
            (
                "no video or audio found on https://u:p@x.test/v?key=1",
                "no video or audio found on https://x.test/v",
            ),
            (
                "connection refused (https://x.test/@name/v)",
                "connection refused (https://x.test/@name/v)",
            ),
            (
                "from http://x.test/?a#b to http://u@y.test/ (twice)",
                "from http://x.test/ to http://y.test/ (twice)",
            ),
            ("  no link: 100% ", "  no link: 100% "),
        ] {
            assert_eq!(bare_links(text), kept);
        }
    }
}
