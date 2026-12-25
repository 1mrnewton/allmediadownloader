//! The words of the torrent sheet (sections 5.20 and 8 of the design system).

use super::{offer::Torrent, tree::Tree};
use crate::format;

pub(super) const FILES: &str = "Files";
pub(super) const ALL: &str = "All";
pub(super) const IN_ORDER: &str = "Download in order";
pub(super) const IN_ORDER_HELP: &str =
    "Gets the file from start to end, so a video can be watched while it downloads.";
pub(super) const LISTED: &str = "This torrent is already in the list.";

/// The line under the name: "3 files · 5.82 GB · 2 trackers".
pub(super) fn facts(torrent: &Torrent, tree: &Tree) -> String {
    let trackers = match torrent.trackers {
        0 => "no trackers".to_owned(),
        some => counted(some, "tracker"),
    };
    let (files, size) = (tree.files(), format::size(tree.size()));
    format!("{} · {size} · {trackers}", counted(files, "file"))
}

/// What is ticked: "2 of 3 selected · 5.82 GB".
pub(super) fn selected(tree: &Tree) -> String {
    let (ticked, files) = (format::count(tree.ticked()), format::count(tree.files()));
    let size = format::size(tree.ticked_size());
    format!("{ticked} of {files} selected · {size}")
}

/// `missing` is left out when nobody can say how much it is.
pub(super) fn no_space(disk: &str, missing: Option<u64>) -> String {
    let missing = missing.map_or_else(|| "some space".to_owned(), format::size);
    format!("Not enough space on {disk} for the ticked files. Free up {missing} or untick some.")
}

fn counted(n: usize, noun: &str) -> String {
    let ending = if n == 1 { "" } else { "s" };
    format!("{} {noun}{ending}", format::count(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrents::TorrentFile;

    fn torrent(files: usize, size: u64, trackers: usize) -> Torrent {
        Torrent {
            name: "name".into(),
            trackers,
            files: (0..files)
                .map(|ix| TorrentFile {
                    path: vec![ix.to_string()],
                    size,
                })
                .collect(),
        }
    }

    #[test]
    fn the_facts_count_files_and_trackers() {
        let facts = |torrent: Torrent| facts(&torrent, &Tree::new(&torrent));
        assert_eq!(facts(torrent(3, 1024, 2)), "3 files · 3.00 KB · 2 trackers");
        assert_eq!(facts(torrent(1, 212, 1)), "1 file · 212 B · 1 tracker");
        assert_eq!(
            facts(torrent(1204, 0, 0)),
            "1,204 files · 0 B · no trackers"
        );
    }

    #[test]
    fn the_selection_follows_the_ticks() {
        let mut tree = Tree::new(&torrent(1204, 1024, 0));
        assert_eq!(selected(&tree), "1,204 of 1,204 selected · 1.18 MB");
        tree.tick(1);
        assert_eq!(selected(&tree), "1,203 of 1,204 selected · 1.17 MB");
        tree.tick(0);
        tree.tick(0);
        assert_eq!(selected(&tree), "0 of 1,204 selected · 0 B");
    }

    #[test]
    fn missing_space_is_named_when_it_is_known() {
        assert_eq!(
            no_space("Macintosh HD", Some(1_288_490_189)),
            "Not enough space on Macintosh HD for the ticked files. Free up 1.20 GB or untick some."
        );
        assert!(no_space("Data", None).ends_with("Free up some space or untick some."));
    }
}
