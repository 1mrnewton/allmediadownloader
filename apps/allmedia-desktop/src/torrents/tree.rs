//! The files of a torrent as a tree of folders with a tick for each file.
//!
//! The tree is one list in which every folder stands right before all that is
//! in it. So a folder with everything below it is a range of that list, and
//! ticking it is one pass over the range, however deep it goes. Nothing here
//! calls itself: a torrent can nest its folders as deep as it likes.

use std::collections::HashMap;

use gpui::SharedString;

use super::{names, offer::Torrent};
use crate::{theme::FileKind, ui::Check};

/// With more files than this, only the torrent's own folder is open at first.
const OPEN_UP_TO: usize = 50;

pub(super) struct Tree {
    nodes: Vec<Node>,
    /// The nodes that no closed folder hides, in order.
    in_view: Vec<usize>,
    ticked_size: u64,
}

/// A file or a folder.
pub(super) struct Node {
    pub(super) name: SharedString,
    /// How many folders it is in.
    pub(super) depth: usize,
    /// Of a folder: of everything in it.
    pub(super) size: u64,
    pub(super) kind: Kind,
    folder: Option<usize>,
    /// The next node that is not in this one.
    end: usize,
    /// In this folder and the folders in it, or 1 for a file.
    files: usize,
    ticked: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Folder {
        open: bool,
    },
    /// `place` is that in the torrent.
    File {
        place: usize,
        kind: FileKind,
    },
}

impl Node {
    pub(super) fn check(&self) -> Check {
        match self.ticked {
            0 => Check::Off,
            all if all == self.files => Check::On,
            _ => Check::Mixed,
        }
    }
}

/// A node while its place in the list is not known yet.
#[derive(Default)]
struct Found<'a> {
    name: &'a str,
    /// Its place in the torrent, for a file.
    file: Option<usize>,
    /// In order of first appearance.
    children: Vec<usize>,
}

impl Tree {
    /// All files are ticked. Several stand in one folder with the name of the
    /// torrent, one stands alone.
    pub(super) fn new(torrent: &Torrent) -> Self {
        let found = find(torrent);
        let all_open = torrent.files.len() <= OPEN_UP_TO;
        let mut nodes: Vec<Node> = Vec::with_capacity(found.len());
        // A lone file is shown without the folders it is in.
        let first = match torrent.files.len() {
            0 => None,
            1 => found.iter().position(|found| found.file.is_some()),
            _ => Some(0),
        };
        let mut to_do: Vec<(usize, Option<usize>)> =
            first.into_iter().map(|first| (first, None)).collect();
        while let Some((at, folder)) = to_do.pop() {
            let Found {
                name,
                file,
                children,
            } = &found[at];
            let (kind, size) = match file {
                None => {
                    let open = all_open || folder.is_none();
                    (Kind::Folder { open }, 0)
                }
                Some(place) => {
                    let kind = FileKind::from_name(name);
                    let place = *place;
                    (Kind::File { place, kind }, torrent.files[place].size)
                }
            };
            let here = nodes.len();
            to_do.extend(children.iter().rev().map(|child| (*child, Some(here))));
            nodes.push(Node {
                name: names::shown(name),
                depth: folder.map_or(0, |folder| nodes[folder].depth + 1),
                size,
                kind,
                folder,
                end: here + 1,
                files: usize::from(file.is_some()),
                ticked: 0,
            });
        }
        // From the last to the first, what is in a folder is complete before
        // the folder counts it.
        for ix in (0..nodes.len()).rev() {
            let Node {
                folder,
                end,
                size,
                files,
                ..
            } = nodes[ix];
            if let Some(folder) = folder {
                let folder = &mut nodes[folder];
                folder.end = folder.end.max(end);
                // The sizes are a stranger's too.
                folder.size = folder.size.saturating_add(size);
                folder.files += files;
            }
        }
        let mut tree = Self {
            nodes,
            in_view: Vec::new(),
            ticked_size: 0,
        };
        tree.look();
        tree.tick(0);
        tree
    }

    /// Every name, as it is shown.
    #[cfg(test)]
    pub(super) fn names(&self) -> Vec<String> {
        self.nodes
            .iter()
            .map(|node| node.name.to_string())
            .collect()
    }

    // ---- what there is ------------------------------------------------------------

    /// How many files there are.
    pub(super) fn files(&self) -> usize {
        self.nodes.first().map_or(0, |first| first.files)
    }

    /// Of all files together.
    pub(super) fn size(&self) -> u64 {
        self.nodes.first().map_or(0, |first| first.size)
    }

    /// Whether the files stand in a folder of their own.
    pub(super) fn has_folder(&self) -> bool {
        self.files() > 1
    }

    pub(super) fn node(&self, ix: usize) -> &Node {
        &self.nodes[ix]
    }

    /// The nodes that no closed folder hides, in order.
    pub(super) fn in_view(&self) -> &[usize] {
        &self.in_view
    }

    // ---- ticks --------------------------------------------------------------------

    /// What a box for everything shows.
    pub(super) fn all(&self) -> Check {
        self.nodes.first().map_or(Check::Off, Node::check)
    }

    pub(super) fn ticked(&self) -> usize {
        self.nodes.first().map_or(0, |first| first.ticked)
    }

    pub(super) fn ticked_size(&self) -> u64 {
        self.ticked_size
    }

    /// The places of the ticked files in the torrent, in order.
    pub(super) fn selected(&self) -> Vec<usize> {
        let mut places: Vec<usize> = self
            .nodes
            .iter()
            .filter(|node| node.ticked > 0)
            .filter_map(|node| match node.kind {
                Kind::File { place, .. } => Some(place),
                Kind::Folder { .. } => None,
            })
            .collect();
        // A folder may come back later in the torrent.
        places.sort_unstable();
        places
    }

    /// Presses the box of a file or a folder, and with a folder that of
    /// everything in it. One that is partly ticked is ticked. The first node
    /// is everything.
    pub(super) fn tick(&mut self, ix: usize) {
        let Some(node) = self.nodes.get(ix) else {
            return;
        };
        let (on, before, end) = (node.check() != Check::On, node.ticked, node.end);
        for node in &mut self.nodes[ix..end] {
            step();
            node.ticked = if on { node.files } else { 0 };
        }
        let after = self.nodes[ix].ticked;
        let mut folder = self.nodes[ix].folder;
        while let Some(ix) = folder {
            step();
            let node = &mut self.nodes[ix];
            node.ticked = node.ticked - before + after;
            folder = node.folder;
        }
        self.ticked_size = self
            .nodes
            .iter()
            .inspect(|_| step())
            .filter(|node| node.ticked > 0 && matches!(node.kind, Kind::File { .. }))
            .fold(0, |sum, node| sum.saturating_add(node.size));
    }

    // ---- folders ------------------------------------------------------------------

    /// The folder a node is in.
    pub(super) fn folder_of(&self, ix: usize) -> Option<usize> {
        self.nodes[ix].folder
    }

    /// Whether a folder is open; `None` for a file.
    pub(super) fn is_open(&self, ix: usize) -> Option<bool> {
        match self.nodes[ix].kind {
            Kind::Folder { open } => Some(open),
            Kind::File { .. } => None,
        }
    }

    /// Opens or closes a folder. The folders in it stay as they are.
    pub(super) fn set_open(&mut self, ix: usize, now: bool) {
        if let Kind::Folder { open } = &mut self.nodes[ix].kind {
            *open = now;
            self.look();
        }
    }

    fn look(&mut self) {
        self.in_view.clear();
        let mut ix = 0;
        while let Some(node) = self.nodes.get(ix) {
            self.in_view.push(ix);
            ix = match node.kind {
                Kind::Folder { open: false } => node.end,
                _ => ix + 1,
            };
        }
    }
}

/// Counts a node that [`Tree::tick`] comes to, for a test.
fn step() {
    #[cfg(test)]
    tests::STEPS.set(tests::STEPS.get() + 1);
}

/// The files and folders of a torrent. The first is the torrent's own folder.
fn find(torrent: &Torrent) -> Vec<Found<'_>> {
    let mut found = vec![Found {
        name: &torrent.name,
        ..Found::default()
    }];
    let mut folders: HashMap<(usize, &str), usize> = HashMap::new();
    let mut add = |folder: usize, name, file| {
        let new = found.len();
        found.push(Found {
            name,
            file,
            children: Vec::new(),
        });
        found[folder].children.push(new);
        new
    };
    for (place, file) in torrent.files.iter().enumerate() {
        let (name, path) = match file.path.split_last() {
            Some((name, path)) => (name.as_str(), path),
            None => ("", &[][..]),
        };
        let mut folder = 0;
        for part in path {
            folder = *folders
                .entry((folder, part))
                .or_insert_with(|| add(folder, part, None));
        }
        add(folder, name, Some(place));
    }
    found
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::torrents::TorrentFile;

    thread_local! {
        pub(super) static STEPS: Cell<usize> = const { Cell::new(0) };
    }

    /// A torrent of files such as `extras/notes.txt`.
    fn torrent(files: &[(&str, u64)]) -> Torrent {
        Torrent {
            name: "Torrent".into(),
            trackers: 0,
            files: files
                .iter()
                .map(|(path, size)| TorrentFile {
                    path: path.split('/').map(str::to_owned).collect(),
                    size: *size,
                })
                .collect(),
        }
    }

    fn tree(files: &[(&str, u64)]) -> Tree {
        Tree::new(&torrent(files))
    }

    /// The rows in view: two spaces for each level, the sign of the box, the
    /// name and the size.
    fn rows(tree: &Tree) -> Vec<String> {
        tree.in_view()
            .iter()
            .map(|ix| {
                let node = tree.node(*ix);
                let sign = match node.check() {
                    Check::Off => ' ',
                    Check::On => 'x',
                    Check::Mixed => '-',
                };
                let indent = "  ".repeat(node.depth);
                format!("{indent}[{sign}] {} {}", node.name, node.size)
            })
            .collect()
    }

    fn at(tree: &Tree, name: &str) -> usize {
        let named = tree.nodes.iter().position(|node| node.name == name);
        named.unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn rows_come_in_the_order_of_their_first_appearance() {
        let tree = tree(&[
            ("z.txt", 1),
            ("disc 2/b.flac", 20),
            ("disc 1/a.flac", 300),
            // Back to a folder that was there before.
            ("disc 2/a.flac", 4000),
            ("a.txt", 50_000),
            ("disc 2/art/front.jpg", 600_000),
        ]);
        assert_eq!(
            rows(&tree),
            [
                "[x] Torrent 654321",
                "  [x] z.txt 1",
                "  [x] disc 2 604020",
                "    [x] b.flac 20",
                "    [x] a.flac 4000",
                "    [x] art 600000",
                "      [x] front.jpg 600000",
                "  [x] disc 1 300",
                "    [x] a.flac 300",
                "  [x] a.txt 50000",
            ]
        );
        assert_eq!((tree.files(), tree.size()), (6, 654_321));
        assert_eq!(tree.selected(), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_tick_goes_down_and_up() {
        let mut tree = tree(&[
            ("a/b/one", 1),
            ("a/b/two", 20),
            ("a/three", 300),
            ("four", 4000),
        ]);
        tree.tick(at(&tree, "two"));
        assert_eq!(
            rows(&tree),
            [
                "[-] Torrent 4321",
                "  [-] a 321",
                "    [-] b 21",
                "      [x] one 1",
                "      [ ] two 20",
                "    [x] three 300",
                "  [x] four 4000",
            ]
        );
        assert_eq!((tree.selected(), tree.ticked_size()), (vec![0, 2, 3], 4301));
        assert_eq!((tree.ticked(), tree.all()), (3, Check::Mixed));

        // The last ticked file of a folder takes its tick along.
        tree.tick(at(&tree, "one"));
        assert_eq!(tree.node(at(&tree, "b")).check(), Check::Off);
        assert_eq!(tree.node(at(&tree, "a")).check(), Check::Mixed);
        // One that is partly ticked is ticked, with all below it.
        tree.tick(at(&tree, "a"));
        assert_eq!(tree.selected(), [0, 1, 2, 3]);
        assert_eq!(tree.all(), Check::On);
        // And one that is ticked is not any more, with all below it.
        tree.tick(at(&tree, "a"));
        assert_eq!((tree.selected(), tree.ticked_size()), (vec![3], 4000));
        assert_eq!(tree.node(at(&tree, "b")).check(), Check::Off);
        // Its files bring the folders back, one after the other.
        for (file, a) in [
            ("one", Check::Mixed),
            ("two", Check::Mixed),
            ("three", Check::On),
        ] {
            tree.tick(at(&tree, file));
            assert_eq!(tree.node(at(&tree, "a")).check(), a, "after {file}");
        }
        assert_eq!(tree.all(), Check::On);
        tree.tick(0);
        assert_eq!(
            (tree.all(), tree.ticked(), tree.ticked_size()),
            (Check::Off, 0, 0)
        );
        assert!(tree.selected().is_empty());
    }

    #[test]
    fn equal_names_in_different_folders_are_different_files() {
        let mut tree = tree(&[
            ("disc 1/01.flac", 1),
            ("disc 2/01.flac", 20),
            ("disc 1/art/01.flac", 300),
            ("art/01.flac", 4000),
        ]);
        let second = tree.nodes.iter().position(|node| node.size == 20);
        tree.tick(second.unwrap() + 1);
        assert_eq!(tree.selected(), [0, 2, 3]);
        assert_eq!(tree.node(at(&tree, "disc 2")).check(), Check::Off);
        assert_eq!(tree.node(at(&tree, "disc 1")).check(), Check::On);
        assert_eq!(
            tree.nodes.iter().filter(|node| node.name == "art").count(),
            2
        );
    }

    #[test]
    fn empty_files_are_files_like_others() {
        let mut tree = tree(&[("a/empty", 0), ("a/also", 0), ("full", 7)]);
        tree.tick(at(&tree, "full"));
        assert_eq!((tree.selected(), tree.ticked_size()), (vec![0, 1], 0));
        assert_eq!(tree.node(at(&tree, "a")).check(), Check::On);
        tree.tick(at(&tree, "empty"));
        assert_eq!(tree.node(at(&tree, "a")).check(), Check::Mixed);
        assert_eq!(tree.selected(), [1]);
    }

    #[test]
    fn one_file_stands_alone() {
        for path in ["movie.mkv", "deep/down/movie.mkv"] {
            let mut tree = tree(&[(path, 5)]);
            assert_eq!(rows(&tree), ["[x] movie.mkv 5"]);
            assert!(!tree.has_folder());
            tree.tick(0);
            assert_eq!((tree.selected(), tree.ticked()), (Vec::new(), 0));
        }
        let two = tree(&[("a", 1), ("b", 1)]);
        assert!(two.has_folder());
    }

    #[test]
    fn folders_open_and_close() {
        let mut tree = tree(&[("a/b/one", 1), ("a/two", 2), ("three", 3)]);
        let (a, b) = (at(&tree, "a"), at(&tree, "b"));
        tree.set_open(b, false);
        assert_eq!(tree.in_view().len(), 5);
        tree.set_open(a, false);
        assert_eq!(rows(&tree), ["[x] Torrent 6", "  [x] a 3", "  [x] three 3"]);
        // What is out of view is ticked all the same.
        tree.tick(a);
        assert_eq!(tree.selected(), [2]);
        // It comes back as it was.
        tree.set_open(a, true);
        assert_eq!(
            (tree.is_open(a), tree.is_open(b)),
            (Some(true), Some(false))
        );
        assert_eq!(tree.in_view().len(), 5);
        // A file is neither.
        let two = at(&tree, "two");
        tree.set_open(two, true);
        assert_eq!((tree.is_open(two), tree.folder_of(two)), (None, Some(a)));
    }

    #[test]
    fn a_big_torrent_starts_with_only_its_own_folder_open() {
        let files = |count: usize| -> Vec<(String, u64)> {
            (0..count).map(|ix| (format!("folder/{ix}"), 1)).collect()
        };
        let in_view = |count: usize| {
            let files = files(count);
            let files: Vec<_> = files
                .iter()
                .map(|(path, size)| (path.as_str(), *size))
                .collect();
            tree(&files).in_view().len()
        };
        assert_eq!(in_view(50), 52);
        assert_eq!(in_view(51), 2);
    }

    #[test]
    fn odd_paths_and_sizes_do_no_harm() {
        assert_eq!(rows(&tree(&[])), [""; 0]);
        assert_eq!(
            (tree(&[]).all(), tree(&[]).selected()),
            (Check::Off, Vec::new())
        );

        // No path, empty parts, a way out, and a file named like a folder.
        let mut odd = torrent(&[("a", 1), ("a/b", 2), ("//b", 3), ("../../etc/passwd", 4)]);
        odd.files.push(TorrentFile {
            path: Vec::new(),
            size: u64::MAX,
        });
        let tree = Tree::new(&odd);
        assert_eq!(tree.selected(), [0, 1, 2, 3, 4]);
        assert_eq!((tree.size(), tree.ticked_size()), (u64::MAX, u64::MAX));
        assert_eq!(tree.node(at(&tree, "passwd")).depth, 4);

        // Deeper than any call could go.
        let deep = vec!["d"; 200_000].join("/");
        let mut tree = self::tree(&[(&deep, 1), ("other", 1)]);
        tree.tick(tree.nodes.len() - 2);
        assert_eq!(tree.selected(), [1]);
        assert_eq!(tree.node(1).check(), Check::Off);
    }

    #[test]
    fn a_tick_counts_among_twenty_thousand_files() {
        let many: Vec<(String, u64)> = (0..20_000)
            .map(|ix| (format!("folder {}/file {ix}.txt", ix % 100), 1))
            .collect();
        let many: Vec<_> = many
            .iter()
            .map(|(path, size)| (path.as_str(), *size))
            .collect();
        let mut tree = tree(&many);
        // The torrent's own folder, a hundred in it, and the files.
        let nodes = 20_101;
        let tick = |tree: &mut Tree, ix| {
            STEPS.set(0);
            tree.tick(ix);
            STEPS.get()
        };
        let folder = at(&tree, "folder 7");
        // Itself and what is in it, what it is in, and all for the size.
        assert_eq!(tick(&mut tree, folder), 201 + 1 + nodes);
        assert_eq!((tree.ticked(), tree.ticked_size()), (19_800, 19_800));
        let file = at(&tree, "file 107.txt");
        assert_eq!(tick(&mut tree, file), 1 + 2 + nodes);
        assert_eq!((tree.ticked(), tree.all()), (19_801, Check::Mixed));
        assert_eq!(tree.selected()[..9], [0, 1, 2, 3, 4, 5, 6, 8, 9]);
        assert!(tree.selected().contains(&107));
        assert_eq!(tick(&mut tree, 0), 2 * nodes);
        assert_eq!((tree.ticked(), tree.all()), (20_000, Check::On));
        assert_eq!(tick(&mut tree, 0), 2 * nodes);
        assert_eq!((tree.ticked(), tree.ticked_size()), (0, 0));
    }
}
