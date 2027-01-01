//! What is kept between two starts.

use std::path::Path;

use allmedia_engine::{RangeProgress, ResumeState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    folder, packed, pieces,
    progress::{PartProgress, end_to_end},
    room::{Size, copies, to_write},
};

/// The format of the record, and of the work folder it describes. Raised
/// when either changes in a way older code can't read.
const VERSION: u32 = 1;

/// How the [`Part::shape`](crate::Part) of a stream begins.
pub(crate) const STREAM: &str = "stream";

/// How far an assembly is: what
/// [`Assembler::start`](crate::Assembler::start) needs to carry on, also
/// after the app was closed.
///
/// Store it as it is, with any `serde` format that can describe itself (such
/// as JSON), and hand it back with the same work folder and the same parts.
/// The links of the parts may be new ones. It holds no link and no header.
///
/// Reading a record never fails for what is in it: one of another version,
/// or one that makes no sense, starts the assembly over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "Value", into = "Value")]
pub struct ResumeRecord {
    /// `None` for a record this version can't use.
    parts: Option<Vec<PartRecord>>,
}

/// The stored form.
#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    parts: Vec<PartRecord>,
}

/// One part's progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PartRecord {
    /// What the part was when the record was made; see
    /// [`Part::shape`](crate::Part).
    pub(crate) shape: String,
    pub(crate) saved: Saved,
}

/// How far one part is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Saved {
    /// Nothing that can be used.
    Nothing,
    /// A file that is not complete, as the engine says it.
    File(ResumeState),
    /// A stream that is not complete. The stream's folder knows which
    /// pieces are there; the numbers are for showing.
    Stream(StreamProgress),
    /// Everything is on disk.
    Complete { bytes: u64 },
}

/// How far a stream is, in pieces and bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StreamProgress {
    pub(crate) bytes: u64,
    pub(crate) pieces: usize,
    pub(crate) pieces_total: usize,
    /// The estimated size of the whole. Not in the records of older
    /// versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) total: Option<u64>,
}

impl Saved {
    pub(crate) fn downloaded(&self) -> u64 {
        match self {
            Self::Nothing => 0,
            Self::File(state) => state.downloaded(),
            Self::Stream(progress) => progress.bytes,
            Self::Complete { bytes } => *bytes,
        }
    }

    pub(crate) fn is_complete(&self) -> bool {
        matches!(self, Self::Complete { .. })
    }
}

impl ResumeRecord {
    pub(crate) fn new(parts: Vec<PartRecord>) -> Self {
        Self { parts: Some(parts) }
    }

    /// The parts, if they are the ones of these shapes.
    pub(crate) fn into_parts(self, shapes: &[String]) -> Option<Vec<PartRecord>> {
        let parts = self.parts?;
        let same = parts.iter().map(|part| &part.shape).eq(shapes);
        same.then_some(parts)
    }

    /// Bytes on disk when the record was made: something to show for an
    /// assembly that is not running.
    pub fn downloaded(&self) -> u64 {
        let parts = self.parts.as_deref().unwrap_or_default();
        parts.iter().map(|part| part.saved.downloaded()).sum()
    }

    /// The size of all parts together when the record was made, and whether
    /// that was an estimate: as [`Progress`](crate::Progress) has it.
    pub fn total(&self) -> Option<(u64, bool)> {
        let all = self.resting()?;
        let total = all.iter().map(|part| part.total).sum::<Option<u64>>()?;
        Some((total, all.iter().any(|part| part.estimated)))
    }

    /// Whether the size of the whole is an estimate, also when nobody has made
    /// one yet: that of a stream is until all of it is there.
    pub fn is_estimated(&self) -> bool {
        let parts = self
            .parts
            .iter()
            .flatten()
            .zip(self.resting().into_iter().flatten());
        let is_estimate = |(part, now): (&PartRecord, PartProgress)| {
            let is_new = part.saved == Saved::Nothing && part.shape.starts_with(STREAM);
            now.estimated || is_new
        };
        parts.into_iter().any(is_estimate)
    }

    /// The bytes that are still to be written: what is missing of the parts,
    /// and all that is made of them. The parts are there until the end, so
    /// there has to be room for as much. `None`: the size of one is not known.
    pub fn to_write(&self) -> Option<u64> {
        let all = self.parts.as_ref()?;
        let copies_of = |shape: &str| {
            let home = packed::home_of_shape(shape);
            copies(shape.starts_with(STREAM), home, all.len() == 1)
        };
        let parts = all.iter().zip(self.resting()?);
        let size = |(part, now): (&PartRecord, PartProgress)| {
            Some(Size {
                total: now.total?,
                there: now.downloaded,
                copies: copies_of(&part.shape),
            })
        };
        let sizes: Option<Vec<Size>> = parts.map(size).collect();
        let (work, result) = to_write(&sizes?);
        Some(work.saturating_add(result))
    }

    fn resting(&self) -> Option<Vec<PartProgress>> {
        let progress = |part: &PartRecord| {
            let is_stream = part.shape.starts_with(STREAM);
            PartProgress::resting(&part.saved, is_stream)
        };
        Some(self.parts.as_ref()?.iter().map(progress).collect())
    }

    /// What was there of each range when the record was made, as
    /// [`Progress::ranges`](crate::Progress::ranges) tells it of an assembly
    /// that runs.
    pub fn ranges(&self) -> Option<Vec<RangeProgress>> {
        end_to_end(&self.resting()?)
    }
}

/// The record of an assembly that was cut off, brought up to what its work
/// folder holds.
///
/// An app stores the record now and then, so what it has after it was killed
/// is a little old, or nothing at all, and the stream's pieces are on disk all
/// the same. This looks them up: for showing the right numbers, and for
/// [`Assembler::start`](crate::Assembler::start). `stored` is the record there
/// is. Of a file only that tells how far it is. `None` when there is neither a
/// record nor anything in the folder. Changes nothing.
///
/// Blocks.
pub fn recover(work: &Path, stored: Option<ResumeRecord>) -> Option<ResumeRecord> {
    let noted = folder::shapes(work);
    let parts = match (stored, noted) {
        (Some(record), Some(shapes)) => match record.into_parts(&shapes) {
            Some(parts) => parts,
            None => untouched(shapes),
        },
        // A folder of a version that left no word on its parts.
        (Some(record), None) => record.parts?,
        (None, Some(shapes)) => untouched(shapes),
        (None, None) => return None,
    };
    let look = |(index, part): (usize, PartRecord)| {
        let is_stream = part.shape.starts_with(STREAM);
        PartRecord {
            saved: on_disk(work, index, is_stream, part.saved),
            shape: part.shape,
        }
    };
    Some(ResumeRecord::new(
        parts.into_iter().enumerate().map(look).collect(),
    ))
}

fn untouched(shapes: Vec<String>) -> Vec<PartRecord> {
    let nothing = |shape| PartRecord {
        shape,
        saved: Saved::Nothing,
    };
    shapes.into_iter().map(nothing).collect()
}

/// What the record says about a part, checked against the work folder.
/// Blocks.
pub(crate) fn on_disk(work: &Path, index: usize, is_stream: bool, saved: Saved) -> Saved {
    if is_stream {
        // The folder knows better: the record can be older than the last
        // piece.
        let path = folder::stream(work, index);
        if let Some(pieces) = pieces::load(&path) {
            return Saved::Complete {
                bytes: pieces.bytes,
            };
        }
        let kept = allmedia_stream::kept(&path).unwrap_or_default();
        let known = match saved {
            Saved::Stream(now) => now,
            _ if kept.bytes == 0 => return Saved::Nothing,
            _ => StreamProgress::default(),
        };
        return Saved::Stream(StreamProgress {
            bytes: kept.bytes,
            pieces: kept.pieces,
            ..known
        });
    }
    let there = folder::size_of(&folder::file(work, index));
    match saved {
        Saved::Complete { bytes } if there != Some(bytes) => Saved::Nothing,
        // The engine gives a file this name only when all of it is there.
        // The record is older than that.
        Saved::File(state) if there == Some(state.total) => Saved::Complete { bytes: state.total },
        Saved::Stream(_) => Saved::Nothing,
        saved => saved,
    }
}

impl From<Value> for ResumeRecord {
    fn from(value: Value) -> Self {
        let stored = Stored::deserialize(value).ok();
        Self {
            parts: stored
                .filter(|stored| stored.version == VERSION)
                .map(|stored| stored.parts),
        }
    }
}

impl From<ResumeRecord> for Value {
    fn from(record: ResumeRecord) -> Self {
        // A record that can't be used stays one: version 0 never was.
        let (version, parts) = match record.parts {
            Some(parts) => (VERSION, parts),
            None => (0, Vec::new()),
        };
        // Numbers, texts and lists: there is nothing in it that can fail.
        serde_json::to_value(Stored { version, parts }).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use allmedia_engine::Segment;

    use super::*;

    fn record() -> ResumeRecord {
        let part = |shape: &str, saved| PartRecord {
            shape: shape.into(),
            saved,
        };
        ResumeRecord::new(vec![
            part(
                "file H.264",
                Saved::File(ResumeState {
                    total: 1000,
                    etag: Some("\"v1\"".into()),
                    last_modified: None,
                    etag_varies: false,
                    segments: vec![Segment {
                        start: 0,
                        end: 999,
                        downloaded: 300,
                    }],
                    ..ResumeState::default()
                }),
            ),
            part(
                "stream AAC",
                Saved::Stream(StreamProgress {
                    bytes: 50,
                    pieces: 2,
                    pieces_total: 9,
                    total: None,
                }),
            ),
            part("file AAC", Saved::Complete { bytes: 7 }),
        ])
    }

    #[test]
    fn a_record_survives_being_stored() {
        let text = serde_json::to_string(&record()).expect("json");
        let read: ResumeRecord = serde_json::from_str(&text).expect("a record");
        assert_eq!(read, record());
        assert_eq!(read.downloaded(), 357);
        // Without a word on it, the pieces that are there tell.
        assert_eq!(read.total(), Some((1000 + 225 + 7, true)));
        let shapes = ["file H.264", "stream AAC", "file AAC"].map(String::from);
        assert!(read.clone().into_parts(&shapes).is_some());
        // Other parts: the record is not about them.
        assert_eq!(read.clone().into_parts(&shapes[..2]), None);
        let other = ["file VP9", "stream AAC", "file AAC"].map(String::from);
        assert_eq!(read.into_parts(&other), None);
    }

    #[test]
    fn what_is_still_to_be_written_is_more_than_what_is_missing() {
        // Missing, the stream joined, and the result.
        let all = 1000 + 225 + 7;
        assert_eq!(record().to_write(), Some(all - 357 + 225 + all));
        assert!(record().is_estimated());

        // Files are not joined, and have a size.
        let mut files = record();
        if let Some(parts) = &mut files.parts {
            parts.remove(1);
        }
        assert_eq!(files.to_write(), Some(700 + 1007));
        assert!(!files.is_estimated());

        // Nobody has asked for the last one yet.
        for (shape, is_estimated) in [("file AAC", false), ("stream AAC", true)] {
            if let Some(part) = files.parts.as_mut().and_then(|parts| parts.last_mut()) {
                part.saved = Saved::Nothing;
                part.shape = shape.into();
            }
            assert_eq!(files.to_write(), None);
            assert_eq!(files.is_estimated(), is_estimated);
        }
        let none = ResumeRecord { parts: None };
        assert_eq!((none.to_write(), none.is_estimated()), (None, false));
    }

    #[test]
    fn the_ranges_of_files_are_told_and_a_stream_has_none() {
        assert_eq!(record().ranges(), None);
        let mut files = record();
        if let Some(parts) = &mut files.parts {
            parts.remove(1);
        }
        let range = |start, end, downloaded| RangeProgress {
            segment: Segment {
                start,
                end,
                downloaded,
            },
            is_receiving: false,
        };
        let ranges = vec![range(0, 999, 300), range(1000, 1006, 7)];
        assert_eq!(files.ranges(), Some(ranges));

        // Complete or not, a stream is a stream.
        if let Some(part) = files.parts.as_mut().and_then(|parts| parts.last_mut()) {
            part.shape = "stream AAC".into();
        }
        assert_eq!(files.ranges(), None);
    }

    /// Downloads that were begun before there was DASH go on. This is what the
    /// version before wrote, letter for letter.
    #[test]
    fn a_record_from_before_dash_is_still_read() {
        let text = concat!(
            r#"{"parts":["#,
            r#"{"saved":{"file":{"etag":"\"v1\"","last_modified":null,"#,
            r#""segments":[{"downloaded":300,"end":999,"start":0}],"total":1000}},"#,
            r#""shape":"file H.264"},"#,
            r#"{"saved":{"stream":{"bytes":50,"pieces":2,"pieces_total":9}},"#,
            r#""shape":"stream AAC"},"#,
            r#"{"saved":{"complete":{"bytes":7}},"shape":"file AAC"}],"version":1}"#,
        );
        let read: ResumeRecord = serde_json::from_str(text).expect("a record");
        assert_eq!(read, record());
    }

    #[test]
    fn a_record_that_cannot_be_used_is_no_error() {
        for text in [
            r#"{"version":2,"parts":[]}"#,
            r#"{"version":7,"pieces":{"a":1}}"#,
            r#"{"version":1,"parts":[{"shape":"file","saved":"halfway"}]}"#,
            "{}",
            "null",
            "[1,2]",
        ] {
            let read: ResumeRecord = serde_json::from_str(text).expect("no error");
            assert_eq!(read.clone().into_parts(&[]), None, "{text}");
            assert_eq!(read.downloaded(), 0);
            // And it stays that way when it is stored again.
            let again = serde_json::to_string(&read).expect("json");
            let read: ResumeRecord = serde_json::from_str(&again).expect("no error");
            assert_eq!(read.into_parts(&[]), None, "{text}");
        }
    }
}
