//! What lies where in a Matroska file, as far as Cutlass's reader does not
//! say.
//!
//! That reader keeps of a track's description what a decoder needs. The copy
//! needs more: the shape of the pixels, the way the picture is turned, where
//! its colours are sampled. So the description is taken from the file as it is
//! ([`Outline::tracks`]).
//!
//! The reader also takes the end of the file for the end of the stream, when
//! the file is cut between two elements, and stops without a word where a
//! second file begins that was put behind the first. Both leave their mark in
//! the sizes the elements state, and [`Outline::check`] looks for it, or
//! [`walk`] in a piece that has no description.
//!
//! And the reader finds what is silent at the end of a sound only in a file that
//! has an index. Here it is taken from the last block ([`silence`]).
//!
//! Only the headers of elements are read, and two of the elements themselves,
//! which may have a few megabytes at most.

use std::{
    collections::VecDeque,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

use allmedia_media::MediaError;
use cutlass_matroska::{
    ebml::{self, Size, put_bytes, put_id},
    ids,
};

use crate::job::Control;

/// How a Matroska or WebM file starts.
pub(super) const MAGIC: [u8; 4] = ids::EBML.to_be_bytes();

/// The most a description may have.
const LONGEST: u64 = 8 << 20;

/// The most a header of an element may have: four bytes of name, eight of
/// size.
const HEADER: usize = 12;

/// The most elements that are looked at before the first cluster.
const MOST: u32 = 4096;

/// The last clusters of a file: where the contents of each start and end.
pub(super) type Clusters = VecDeque<(u64, u64)>;

/// How many of them there are. A writer starts one every few seconds.
const LAST: usize = 32;

/// The most elements in them that are looked at.
const MOST_IN_LAST: u32 = 100_000;

/// The parts of a file before its media.
pub(super) struct Outline {
    /// What the file calls itself, the whole element.
    kind: Vec<u8>,
    /// Where the segment's contents start, and where they end if it says so.
    start: u64,
    end: Option<u64>,
    /// What is in the element with the unit of the times.
    info: Option<Vec<u8>>,
    pub(super) tracks: Option<Tracks>,
    first_cluster: Option<u64>,
}

/// The element that describes the tracks.
pub(super) struct Tracks {
    /// Where it lies.
    pub(super) at: u64,
    /// The size of all of it.
    pub(super) size: u64,
    /// What is in it: a `TrackEntry` for each track.
    pub(super) entries: Vec<u8>,
}

/// Why a file can't be used.
#[derive(Debug)]
pub(super) enum Trouble {
    Stopped,
    Io(io::Error),
    Damaged(String),
    Unfit(&'static str),
}

impl Trouble {
    pub(super) fn of(self, path: &Path) -> MediaError {
        match self {
            Self::Stopped => MediaError::Cancelled,
            Self::Io(error) => MediaError::input(path, &error),
            Self::Damaged(reason) => MediaError::unreadable(path, reason),
            Self::Unfit(reason) => MediaError::unfit(path, reason, Vec::new()),
        }
    }
}

impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

struct Element {
    id: u32,
    /// Where its contents start.
    data: u64,
    size: Option<u64>,
}

impl Element {
    fn end(&self) -> Option<u64> {
        self.data.checked_add(self.size?)
    }
}

/// The element at `at` of a file of `len` bytes, or `None` at its end.
fn element(file: &mut (impl Read + Seek), at: u64, len: u64) -> Result<Option<Element>, Trouble> {
    let mut header = [0; HEADER];
    let there = usize::try_from(len.saturating_sub(at)).unwrap_or(HEADER);
    let header = &mut header[..there.min(HEADER)];
    if header.is_empty() {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(header)?;
    let damaged = |error: ebml::EbmlError| match error {
        ebml::EbmlError::Short => cut_short(len, len.saturating_add(1)),
        _ => Trouble::Damaged(format!("it is damaged near byte {at}")),
    };
    let (id, name) = ebml::read_id(header).map_err(damaged)?;
    let (size, width) = ebml::read_size(&header[name..]).map_err(damaged)?;
    Ok(Some(Element {
        id,
        data: at + u64::try_from(name + width).unwrap_or(0),
        size: match size {
            Size::Known(size) => Some(size),
            Size::Unknown => None,
        },
    }))
}

fn cut_short(len: u64, needed: u64) -> Trouble {
    Trouble::Damaged(format!(
        "it is cut short: it ends after {len} bytes and should have at least {needed}"
    ))
}

/// The contents of an element that has to be read whole.
fn contents(
    file: &mut (impl Read + Seek),
    element: &Element,
    len: u64,
) -> Result<Vec<u8>, Trouble> {
    let end = element.end().unwrap_or(u64::MAX);
    if end > len {
        return Err(cut_short(len, end));
    }
    let size = end - element.data;
    if size > LONGEST {
        return Err(Trouble::Unfit(
            "its description is larger than this reader takes",
        ));
    }
    let mut all = vec![0; usize::try_from(size).unwrap_or(0)];
    file.seek(SeekFrom::Start(element.data))?;
    file.read_exact(&mut all)?;
    Ok(all)
}

impl Outline {
    /// Reads a file of `len` bytes up to its first cluster.
    pub(super) fn read(file: &mut (impl Read + Seek), len: u64) -> Result<Self, Trouble> {
        let no_file = || Trouble::Damaged("it is not a Matroska or WebM file".into());
        let first = element(file, 0, len)?.filter(|first| first.id == ids::EBML);
        let first = first.ok_or_else(no_file)?;
        let mut kind = Vec::new();
        put_bytes(&mut kind, ids::EBML, &contents(file, &first, len)?);

        let mut at = first.end().unwrap_or(len);
        let mut segment = None;
        for _ in 0..MOST {
            let Some(next) = element(file, at, len)? else {
                break;
            };
            if next.id == ids::SEGMENT {
                segment = Some(next);
                break;
            }
            at = next.end().ok_or_else(no_file)?;
        }
        let segment = segment.ok_or_else(|| cut_short(len, len.saturating_add(1)))?;
        let mut outline = Self {
            kind,
            start: segment.data,
            end: segment.end(),
            info: None,
            tracks: None,
            first_cluster: None,
        };
        at = segment.data;
        for _ in 0..MOST {
            if outline.end.is_some_and(|end| at >= end) {
                break;
            }
            let Some(next) = element(file, at, len)? else {
                break;
            };
            match next.id {
                ids::CLUSTER => {
                    outline.first_cluster = Some(at);
                    break;
                }
                ids::INFO if outline.info.is_none() => {
                    outline.info = Some(contents(file, &next, len)?);
                }
                ids::TRACKS if outline.tracks.is_none() => {
                    outline.tracks = Some(Tracks {
                        at,
                        size: next.end().unwrap_or(at) - at,
                        entries: contents(file, &next, len)?,
                    });
                }
                _ => {}
            }
            let Some(end) = next.end() else {
                return Err(Trouble::Damaged(format!("it is damaged near byte {at}")));
            };
            at = end;
        }
        Ok(outline)
    }

    /// The start of a file that has these tracks and no end, for media that
    /// comes without one.
    pub(super) fn start(&self) -> Vec<u8> {
        let mut start = self.kind.clone();
        put_id(&mut start, ids::SEGMENT);
        start.extend(ebml::UNKNOWN_SIZE);
        if let Some(info) = &self.info {
            put_bytes(&mut start, ids::INFO, info);
        }
        if let Some(tracks) = &self.tracks {
            put_bytes(&mut start, ids::TRACKS, &tracks.entries);
        }
        start
    }

    pub(super) fn has_media(&self) -> bool {
        self.first_cluster.is_some()
    }

    /// Where the file says that it ends, when that lies behind its end. In the
    /// piece that starts a stream it is the end of the whole stream.
    pub(super) fn beyond(&self, len: u64) -> Option<u64> {
        self.end.filter(|end| *end > len)
    }

    /// Looks for the end of the file: that it is where the file says, and that
    /// no other file follows it. `stream` is where the stream ends of which
    /// the file is a piece, if that is known: no piece has to go that far.
    pub(super) fn check(
        &self,
        file: &mut (impl Read + Seek),
        len: u64,
        stream: Option<u64>,
        control: &Control,
    ) -> Result<Clusters, Trouble> {
        let end = self.end.filter(|end| stream != Some(*end));
        if let Some(end) = end
            && end > len
        {
            return Err(cut_short(len, end));
        }
        walk(
            file,
            self.first_cluster.unwrap_or(self.start),
            end,
            len,
            control,
        )
    }
}

/// Passes over every element of a segment from `at` on by the size it states,
/// up to the segment's `end` or that of the file, and wants all of them whole.
///
/// A cluster that states no size, as in what was recorded live, is walked
/// through block by block.
pub(super) fn walk(
    file: &mut (impl Read + Seek),
    mut at: u64,
    end: Option<u64>,
    len: u64,
    control: &Control,
) -> Result<Clusters, Trouble> {
    let mut clusters = Clusters::new();
    loop {
        if control.stopped() {
            return Err(Trouble::Stopped);
        }
        let is_over = end.is_some_and(|end| at >= end);
        let next = match element(file, at, len) {
            Ok(Some(next)) => next,
            Ok(None) => return Ok(clusters),
            // What follows the end is no part of the file.
            Err(Trouble::Damaged(_)) if is_over => return Ok(clusters),
            Err(trouble) => return Err(trouble),
        };
        if matches!(next.id, ids::EBML | ids::SEGMENT) {
            return Err(Trouble::Unfit(
                "it is several files, one behind the other, which can't be read yet",
            ));
        }
        if is_over && next.id == ids::CLUSTER {
            return Err(Trouble::Unfit(
                "it has more media behind the end that it states, which can't be read yet",
            ));
        }
        if is_over {
            return Ok(clusters);
        }
        let end = match next.end() {
            Some(end) => end,
            None if next.id == ids::CLUSTER => end_of_blocks(file, next.data, len, control)?,
            // The reader says what it makes of that.
            None => return Ok(clusters),
        };
        if end > len {
            return Err(cut_short(len, end));
        }
        if next.id == ids::CLUSTER {
            clusters.truncate(LAST - 1);
            clusters.push_front((next.data, end));
        }
        at = end;
    }
}

/// Where a cluster ends that does not say so: before the first element that is
/// no part of one. `at` is where its contents start.
fn end_of_blocks(
    file: &mut (impl Read + Seek),
    mut at: u64,
    len: u64,
    control: &Control,
) -> Result<u64, Trouble> {
    while let Some(next) = element(file, at, len)? {
        if control.stopped() {
            return Err(Trouble::Stopped);
        }
        if ids::ends_cluster(next.id) {
            break;
        }
        let end = next
            .end()
            .ok_or_else(|| Trouble::Damaged(format!("it is damaged near byte {at}")))?;
        if end > len {
            return Err(cut_short(len, end));
        }
        at = end;
    }
    Ok(at)
}

/// How much of the last block of a track is not to be heard, in nanoseconds.
/// Nothing is said of a file that is damaged there: the reader does that.
pub(super) fn silence(
    file: &mut (impl Read + Seek),
    clusters: &Clusters,
    track: u64,
) -> Result<u64, Trouble> {
    let mut left = MOST_IN_LAST;
    // From the last to the first.
    for (start, end) in clusters {
        match last_block(file, *start, *end, track, &mut left) {
            Ok(None) => {}
            Ok(Some(silent)) => return Ok(silent),
            Err(Trouble::Damaged(_) | Trouble::Unfit(_)) => return Ok(0),
            Err(trouble) => return Err(trouble),
        }
    }
    Ok(0)
}

/// What the last block of the track between these two places says of that, or
/// `None` when there is none.
fn last_block(
    file: &mut (impl Read + Seek),
    mut at: u64,
    end: u64,
    track: u64,
    left: &mut u32,
) -> Result<Option<u64>, Trouble> {
    let mut found = None;
    while let Some(part) = element(file, at, end)? {
        *left = left.checked_sub(1).ok_or(Trouble::Unfit("too many"))?;
        let part_end = part.end().filter(|part_end| *part_end <= end);
        let part_end = part_end.ok_or_else(|| cut_short(end, end.saturating_add(1)))?;
        match part.id {
            ids::SIMPLE_BLOCK if track_of(file, &part)? == Some(track) => found = Some(0),
            ids::BLOCK_GROUP => {
                let (mut is_of_track, mut silent) = (false, 0);
                let mut inside = part.data;
                while let Some(child) = element(file, inside, part_end)? {
                    *left = left.checked_sub(1).ok_or(Trouble::Unfit("too many"))?;
                    match child.id {
                        ids::BLOCK => is_of_track = track_of(file, &child)? == Some(track),
                        ids::DISCARD_PADDING if child.size.is_some_and(|size| size <= 8) => {
                            let number = contents(file, &child, part_end)?;
                            let number = ebml::int(child.id, &number).unwrap_or(0);
                            // Below zero it would be at the start.
                            silent = u64::try_from(number).unwrap_or(0);
                        }
                        _ => {}
                    }
                    let next = child.end();
                    inside = next.ok_or_else(|| cut_short(end, end.saturating_add(1)))?;
                }
                if is_of_track {
                    found = Some(silent);
                }
            }
            _ => {}
        }
        at = part_end;
    }
    Ok(found)
}

/// The number of the track a block belongs to.
fn track_of(file: &mut (impl Read + Seek), block: &Element) -> Result<Option<u64>, Trouble> {
    let mut start = Vec::new();
    file.seek(SeekFrom::Start(block.data))?;
    let most = block.size.unwrap_or(0).min(8);
    file.take(most).read_to_end(&mut start)?;
    Ok(ebml::read_vint(&start).ok().map(|(track, _)| track))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use cutlass_matroska::ebml::put_master;

    use super::*;

    /// A file with a description and clusters of so many bytes.
    fn file(known: bool, clusters: &[usize]) -> Vec<u8> {
        let mut inside = Vec::new();
        put_bytes(&mut inside, ids::VOID, &[0; 9]);
        put_bytes(&mut inside, ids::INFO, b"info");
        put_bytes(&mut inside, ids::TRACKS, b"tracks");
        for size in clusters {
            put_bytes(&mut inside, ids::CLUSTER, &vec![0; *size]);
        }
        let mut out = Vec::new();
        put_master(&mut out, ids::EBML, b"kind");
        if known {
            put_master(&mut out, ids::SEGMENT, &inside);
        } else {
            put_id(&mut out, ids::SEGMENT);
            out.extend(ebml::UNKNOWN_SIZE);
            out.extend(inside);
        }
        out
    }

    fn look(bytes: &[u8]) -> Result<Outline, Trouble> {
        let len = u64::try_from(bytes.len()).expect("small");
        let mut bytes = Cursor::new(bytes);
        let outline = Outline::read(&mut bytes, len)?;
        outline.check(&mut bytes, len, None, &Control::idle())?;
        Ok(outline)
    }

    #[test]
    fn the_description_is_found() {
        for known in [true, false] {
            let outline = look(&file(known, &[20, 200, 3])).expect("read");
            assert_eq!(outline.tracks.as_ref().expect("tracks").entries, b"tracks");
            assert!(outline.has_media());
            let start = look(&outline.start()).expect("read");
            assert_eq!(start.tracks.expect("tracks").entries, b"tracks");
            assert_eq!(start.info.as_deref(), Some(&b"info"[..]));
            assert!(start.first_cluster.is_none());
        }
    }

    #[test]
    fn a_file_that_ends_early_is_noticed_wherever_it_is_cut() {
        let whole = file(true, &[20, 200, 3]);
        for len in 0..whole.len() {
            let trouble = look(&whole[..len]).err().expect("cut");
            assert!(matches!(trouble, Trouble::Damaged(_)), "{len}: {trouble:?}");
        }
        // Without its size, only a cut between two clusters goes unseen.
        let whole = file(false, &[20, 200, 3]);
        let unseen = (0..whole.len()).filter(|len| look(&whole[..*len]).is_ok());
        assert!(unseen.count() <= 6);
    }

    #[test]
    fn a_file_behind_another_is_noticed() {
        for known in [true, false] {
            let twice = file(known, &[20]).repeat(2);
            assert!(matches!(look(&twice), Err(Trouble::Unfit(_))));
        }
        // Zeros behind it are none.
        let mut padded = file(true, &[20]);
        padded.extend([0; 40]);
        assert!(look(&padded).is_ok());
        // More of the same is not passed over.
        let mut longer = file(true, &[20]);
        put_bytes(&mut longer, ids::CLUSTER, &[0; 20]);
        assert!(matches!(look(&longer), Err(Trouble::Unfit(_))));
    }
}
