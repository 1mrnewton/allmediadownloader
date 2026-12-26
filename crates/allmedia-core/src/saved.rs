//! What a stopped download leaves in the database to go on from.

use std::{io::ErrorKind, path::Path};

use allmedia_assemble::ResumeRecord;
use allmedia_engine::{RangeProgress, ResumeState, Segment};
use allmedia_store::JobId;
use serde::{Deserialize, Serialize};

use crate::{
    naming::{is_empty_file, part_path, work_path},
    ranges::{JobRange, job_ranges},
};

/// How far a download is. The store keeps it as text in its `resume`
/// column.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Saved {
    /// One file, in the engine's own form. That is what every version of
    /// the app has written, so it has no name around it.
    File(ResumeState),
    /// Parts in a work folder: `{"assembly": …}`.
    Parts(ResumeRecord),
}

/// Whether the data that a [`Saved`] describes is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnDisk {
    /// As far as can be told: see [`Saved::on_disk`].
    There,
    /// The partial file was deleted or is another one, or the work folder of
    /// the job is gone.
    Gone,
    /// The folder of the download is not there. It was deleted, or it is on
    /// a disk that is, with everything in it, only not connected.
    Away,
}

/// The stored form of [`Saved::Parts`].
#[derive(Serialize, Deserialize)]
struct Assembly<T> {
    assembly: T,
}

impl Saved {
    pub(crate) fn read(text: &str) -> serde_json::Result<Self> {
        if let Ok(parts) = serde_json::from_str::<Assembly<ResumeRecord>>(text) {
            return Ok(Self::Parts(parts.assembly));
        }
        serde_json::from_str(text).map(Self::File)
    }

    /// `None` if it can't be written, which is as good as nothing saved.
    pub(crate) fn to_json(&self) -> Option<String> {
        match self {
            Self::File(state) => serde_json::to_string(state),
            Self::Parts(record) => serde_json::to_string(&Assembly { assembly: record }),
        }
        .ok()
    }

    /// Bytes on disk.
    pub(crate) fn downloaded(&self) -> u64 {
        match self {
            Self::File(state) => state.downloaded(),
            Self::Parts(record) => record.downloaded(),
        }
    }

    /// Which bytes those are. `None` where a part is a stream, or not begun.
    pub(crate) fn ranges(&self) -> Option<Vec<JobRange>> {
        match self {
            Self::File(state) => {
                let at_rest = |segment: &Segment| RangeProgress {
                    segment: *segment,
                    is_receiving: false,
                };
                Some(job_ranges(state.segments.iter().map(at_rest)))
            }
            Self::Parts(record) => record.ranges().map(job_ranges),
        }
    }

    /// Looks for the data of job `id`, whose file is to be `dest`.
    pub(crate) fn on_disk(&self, dest: &Path, id: JobId) -> OnDisk {
        if !dest.parent().is_some_and(Path::is_dir) {
            return OnDisk::Away;
        }
        let is_gone = match self {
            Self::File(_) => self.is_not_at(&part_path(dest)),
            Self::Parts(_) => match std::fs::metadata(work_path(dest, id)) {
                Ok(work) => !work.is_dir(),
                Err(e) => e.kind() == ErrorKind::NotFound,
            },
        };
        if is_gone { OnDisk::Gone } else { OnDisk::There }
    }

    /// Whether the partial file of this download is not the one at `part`, or
    /// there is none.
    ///
    /// Parts have a folder of their own, and their partial file only keeps
    /// the name: one with something in it is another download's.
    ///
    /// The engine gives a single file its full length at once, and that is
    /// what tells. So another download's file of the very same length passes
    /// for this one: somebody would have to delete the partial file of a
    /// stopped download, and have another process fetch a file of that size
    /// under the same name.
    pub(crate) fn is_not_at(&self, part: &Path) -> bool {
        let Self::File(state) = self else {
            return !is_empty_file(part);
        };
        match std::fs::metadata(part) {
            // No bytes are claimed, so there is nothing it could lack.
            Ok(_) if state.downloaded() == 0 => false,
            Ok(found) => !found.is_file() || found.len() != state.total,
            Err(e) => e.kind() == ErrorKind::NotFound,
        }
    }

    /// The size of the whole download, if this says so for certain.
    pub(crate) fn total(&self) -> Option<u64> {
        match self {
            Self::File(state) => Some(state.total),
            Self::Parts(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_file_and_parts_are_told_apart_and_read_back() {
        // As the app wrote it before it could join parts.
        let file = r#"{"total":100,"etag":"\"a\"","last_modified":null,
            "segments":[{"start":0,"end":99,"downloaded":40}]}"#;
        let saved = Saved::read(file).unwrap();
        assert!(matches!(saved, Saved::File(_)), "{saved:?}");
        assert_eq!((saved.downloaded(), saved.total()), (40, Some(100)));
        assert_eq!(Saved::read(&saved.to_json().unwrap()).unwrap(), saved);

        let parts = r#"{"assembly":{"version":1,"parts":[
            {"shape":"file","saved":{"complete":{"bytes":7}}},
            {"shape":"file","saved":"nothing"}]}}"#;
        let saved = Saved::read(parts).unwrap();
        assert!(matches!(saved, Saved::Parts(_)), "{saved:?}");
        assert_eq!((saved.downloaded(), saved.total()), (7, None));
        assert_eq!(Saved::read(&saved.to_json().unwrap()).unwrap(), saved);

        assert!(Saved::read("{}").is_err());
    }

    /// Every job's record is read when the app starts.
    #[test]
    fn a_record_with_numbers_that_cannot_be_is_no_reason_to_crash() {
        let max = u64::MAX;
        let file = format!(
            r#"{{"total":{max},"etag":null,"last_modified":null,"segments":[
                {{"start":{max},"end":0,"downloaded":{max}}},
                {{"start":3,"end":{max},"downloaded":{max}}}]}}"#
        );
        assert!(Saved::read(&file).unwrap().ranges().is_some());
        let parts = format!(
            r#"{{"assembly":{{"version":1,"parts":[
                {{"saved":{{"file":{file}}},"shape":"file H.264 (MP4)"}},
                {{"saved":{{"file":{file}}},"shape":"file AAC (M4A)"}}]}}}}"#
        );
        assert!(Saved::read(&parts).unwrap().ranges().is_some());
    }
}
