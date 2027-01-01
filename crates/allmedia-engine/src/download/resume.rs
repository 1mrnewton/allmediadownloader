//! What is kept of a download that was stopped.

use std::{
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::DownloadRequest;
use crate::{
    ProbeInfo, Segment,
    marks::{Found, KnownBy, Marks},
};

/// Everything needed to continue a paused download later, even after the app
/// restarts. Store it however you like (it's `Serialize`); pass it back in
/// [`DownloadRequest::resume`].
///
/// It describes bytes in the partial file, so it is only used if that file
/// is still there with those bytes in it ([`is_in`](Self::is_in)) and the
/// server still has the same file. Otherwise the download starts over.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeState {
    pub total: u64,
    /// Validators from the original probe. If the server reports different
    /// ones on resume, the file changed and the download starts over.
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// The server sends another ETag with every reply, so `etag` is `None`
    /// and says nothing. The file is then known by its size and date alone,
    /// and without a date the download starts over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub etag_varies: bool,
    pub segments: Vec<Segment>,
    /// The bytes are as the server sent them. A state from a version that
    /// asked for a file a server packs unasked in another way doesn't say
    /// so, and then such a file starts over: some of its bytes may be
    /// unpacked and others not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_sent: bool,
    /// What the partial file is known by. Not in a state from a version that
    /// went by its length alone.
    #[serde(default, skip_serializing_if = "Marks::is_empty")]
    pub marks: Marks,
    /// The name of the partial file, if it isn't the one that was asked for
    /// because another file is there. It is in the same folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<String>,
}

impl ResumeState {
    pub fn downloaded(&self) -> u64 {
        self.segments.iter().map(|s| s.downloaded).sum()
    }

    /// Whether the file at `part` is the partial file that this state is
    /// about: it has the full length, and what it holds is what was written
    /// there. A copy that was put back is as good as the file itself. Another
    /// file of the same length is not, and neither is this one if somebody
    /// has written to it. That is checked in some places all over the file
    /// and not everywhere. If the state has no bytes, the file has none
    /// either, only the room for them. So a file that was written to, on a disk
    /// that went before the first sync, is not known again. Whoever is sure
    /// that nobody else uses the path starts over in it without a state, and
    /// saves the room for a second file.
    ///
    /// A state from an older version knows only the length. Reads a few
    /// megabytes at most, and blocks for that long.
    pub fn is_in(&self, part: &Path) -> io::Result<bool> {
        Ok(self.known_by().look(part, self.total)? == Found::Own)
    }

    pub(super) fn known_by(&self) -> KnownBy<'_> {
        if !self.marks.is_empty() {
            KnownBy::Marks(&self.marks)
        } else if self.as_sent && self.downloaded() == 0 {
            KnownBy::NoData
        } else {
            KnownBy::Length
        }
    }

    /// The path of the partial file, if `asked` is where it should be:
    /// [`DownloadRequest::part_path`].
    pub fn part_path(&self, asked: &Path) -> PathBuf {
        let name = self.partial.as_deref().map(Path::new);
        // Never out of the folder, whatever somebody has put there.
        match name.filter(|name| name.file_name() == Some(name.as_os_str())) {
            Some(name) => asked.with_file_name(name),
            None => asked.to_owned(),
        }
    }

    /// Same file on the server as when this state was saved, and the same
    /// bytes of it?
    pub(crate) fn matches(&self, info: &ProbeInfo) -> bool {
        self.is_same_file(info) && (self.as_sent || info.encoding.is_none())
    }

    fn is_same_file(&self, info: &ProbeInfo) -> bool {
        if self.etag_varies {
            let dated = self.last_modified.is_some();
            return info.total == Some(self.total)
                && dated
                && self.last_modified == info.last_modified;
        }
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true, // a server that never sent one can't contradict us
        };
        info.total == Some(self.total)
            && same(&self.etag, &info.etag)
            && same(&self.last_modified, &info.last_modified)
    }
}
