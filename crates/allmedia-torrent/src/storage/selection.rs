//! Which files of a torrent are to be downloaded.

use std::collections::BTreeSet;

/// The files of a torrent that are wanted, by their number in
/// [`Info::files`](crate::Info::files).
///
/// It does not know how many files there are: a number past the last one
/// changes nothing.
///
/// ```
/// use allmedia_torrent::storage::Selection;
///
/// let mut files = Selection::only([0, 2]);
/// assert!(files.is_selected(2) && !files.is_selected(1));
/// files.set(1, true);
/// assert!(files.is_selected(1));
///
/// assert!(Selection::all().is_selected(7));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Whether a file that is not in `others` is selected.
    rest: bool,
    /// The files that are the other way around.
    others: BTreeSet<usize>,
}

impl Selection {
    /// Every file.
    pub fn all() -> Self {
        Self {
            rest: true,
            others: BTreeSet::new(),
        }
    }

    /// These files and no other.
    pub fn only(files: impl IntoIterator<Item = usize>) -> Self {
        Self {
            rest: false,
            others: files.into_iter().collect(),
        }
    }

    /// Selects a file, or takes it out.
    pub fn set(&mut self, file: usize, selected: bool) {
        if selected == self.rest {
            self.others.remove(&file);
        } else {
            self.others.insert(file);
        }
    }

    /// True if the file is wanted.
    pub fn is_selected(&self, file: usize) -> bool {
        self.rest != self.others.contains(&file)
    }
}

impl Default for Selection {
    /// Every file.
    fn default() -> Self {
        Self::all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_can_be_taken_out_and_put_back() {
        let mut files = Selection::all();
        files.set(3, false);
        assert!(!files.is_selected(3));
        assert!(files.is_selected(2) && files.is_selected(4));
        files.set(3, true);
        assert_eq!(files, Selection::default());
    }

    #[test]
    fn a_few_files_and_no_other() {
        let mut files = Selection::only([1]);
        files.set(4, true);
        files.set(1, false);
        assert_eq!(files, Selection::only([4]));
        assert!(!files.is_selected(1) && files.is_selected(4));
    }
}
