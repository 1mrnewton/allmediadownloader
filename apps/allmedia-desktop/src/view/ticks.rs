//! What a message says of a tick among the files of a torrent (§5.11).
//!
//! A message has two lines (§5.14), and a file can be named at any length. So
//! what has to be read comes first, in one line, and the name has the other.
//! `tests/font_registration.rs` measures them in the bundled font.

use allmedia_core::{CoreError, DiskProblem, TorrentProblem};

use crate::format;

pub(super) const LAST_FILE: &str =
    "One file has to stay ticked. To download none of them, pause or remove the torrent.";

/// The characters of a name that there is room for.
const NAME_MAX: usize = 32;

/// A file without its folders, which the list beside the message shows.
fn named(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    format::cut_to(name, NAME_MAX)
}

/// What is on disk of a file that is left out from now on.
pub(super) fn stays(path: &str) -> String {
    let name = named(path);
    format!("What there is stays on disk. To go on, tick “{name}”.")
}

/// Why a tick was taken back, if there is more to say than of any error.
pub(super) fn not_ticked(error: &CoreError, path: &str, on: bool) -> Option<String> {
    let name = named(path);
    Some(match error {
        CoreError::InvalidItems(_) => LAST_FILE.to_owned(),
        CoreError::NotAllowed(_) => {
            "The files of this torrent can’t be changed at the moment.".to_owned()
        }
        CoreError::Failed(why) if why.facts.torrent == Some(TorrentProblem::DataDamaged) => {
            let still = if on { "left out" } else { "ticked" };
            format!("Files have changed on disk. Still {still}: “{name}”.")
        }
        // Only a file that is wanted needs its place.
        CoreError::Failed(why) if on && why.facts.disk == Some(DiskProblem::Other) => {
            format!("Something is in its place. Move it, then tick “{name}”.")
        }
        _ => return None,
    })
}
