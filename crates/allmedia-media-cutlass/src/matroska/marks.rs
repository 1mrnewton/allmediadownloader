//! What a block says of itself that Cutlass's reader does not pass on: how
//! many packets share it, and how much at its end is not to be heard.
//!
//! The reader gives the packets one by one and says of none which block it is
//! from. So a block is looked up in the file, by how many packets its track has
//! before it. That is done where the answer matters, which is rare: at the end
//! of a sound, and where the length that is stated for a packet can't be right.
//!
//! Only the headers of elements are read, and of a block its first few bytes.

use std::io::{Read, Seek, SeekFrom};

use cutlass_matroska::{
    block::{self, MAX_HEADER, lace_count},
    ebml, ids,
};

use super::{
    disk::Stitched,
    outline::{Clusters, Element, Trouble, contents, cut_short, element},
};

/// The most elements in the last clusters that are looked at.
const MOST_IN_LAST: u32 = 100_000;

/// A block of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Mark {
    /// How many packets its track has before it.
    pub(super) first: u64,
    /// How many are in it.
    pub(super) packets: u64,
    /// How much at its end is not to be heard, in nanoseconds.
    pub(super) silent: u64,
}

impl Mark {
    pub(super) fn has(&self, packet: u64) -> bool {
        (self.first..self.first + self.packets).contains(&packet)
    }
}

/// The blocks of a file from its start on, each looked at once.
pub(super) struct Marks<'a> {
    file: Stitched<'a>,
    at: u64,
    /// The numbers of the tracks that are asked for, and the last block of
    /// each.
    tracks: Vec<(u64, Mark)>,
}

impl<'a> Marks<'a> {
    pub(super) fn new(file: Stitched<'a>, tracks: impl Iterator<Item = u64>) -> Self {
        let none = Mark {
            first: 0,
            packets: 0,
            silent: 0,
        };
        Self {
            file,
            at: 0,
            tracks: tracks.map(|number| (number, none)).collect(),
        }
    }

    /// The block with this packet of a track, counted from zero. Whoever asks
    /// goes forward, so of what lies behind only the last block is known.
    ///
    /// Nothing is found in a file that is damaged: the reader says so.
    pub(super) fn find(&mut self, track: usize, packet: u64) -> Result<Option<Mark>, Trouble> {
        loop {
            let mark = self.tracks[track].1;
            if mark.has(packet) {
                return Ok(Some(mark));
            }
            if packet < mark.first {
                return Ok(None);
            }
            match self.pass() {
                Ok(true) => {}
                Ok(false) | Err(Trouble::Damaged(_) | Trouble::Unfit(_)) => return Ok(None),
                Err(trouble) => return Err(trouble),
            }
        }
    }

    /// Goes on by one element. `false` at the end of the file.
    fn pass(&mut self) -> Result<bool, Trouble> {
        let len = self.file.len();
        let Some(next) = element(&mut self.file, self.at, len)? else {
            return Ok(false);
        };
        if matches!(next.id, ids::SEGMENT | ids::CLUSTER) {
            self.at = next.data;
            return Ok(true);
        }
        let end = next.end().ok_or_else(|| cut_short(len, len))?;
        let mut left = u32::MAX;
        if let Some(said) = said(&mut self.file, &next, end, &mut left)? {
            let mut tracks = self.tracks.iter_mut();
            if let Some((_, mark)) = tracks.find(|(number, _)| *number == said.track) {
                *mark = Mark {
                    first: mark.first + mark.packets,
                    packets: said.packets,
                    silent: said.silent,
                };
            }
        }
        self.at = end;
        Ok(true)
    }
}

/// How much of the last block of a track is not to be heard, in nanoseconds, as
/// far as the last clusters of its file say. `None` when it is not found there.
pub(super) fn silence(
    file: &mut (impl Read + Seek),
    clusters: &Clusters,
    track: u64,
) -> Result<Option<u64>, Trouble> {
    let mut left = MOST_IN_LAST;
    // From the last to the first.
    for (start, end) in clusters {
        match last_block(file, *start, *end, track, &mut left) {
            Ok(None) => {}
            Err(Trouble::Damaged(_) | Trouble::Unfit(_)) => return Ok(None),
            found => return found,
        }
    }
    Ok(None)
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
        count(left)?;
        let part_end = part.end().filter(|part_end| *part_end <= end);
        let part_end = part_end.ok_or_else(|| cut_short(end, end.saturating_add(1)))?;
        let said = said(file, &part, part_end, left)?;
        if let Some(said) = said.filter(|said| said.track == track) {
            found = Some(said.silent);
        }
        at = part_end;
    }
    Ok(found)
}

fn count(left: &mut u32) -> Result<(), Trouble> {
    *left = left.checked_sub(1).ok_or(Trouble::Unfit("too many"))?;
    Ok(())
}

/// What a block says of itself.
struct Said {
    track: u64,
    packets: u64,
    silent: u64,
}

/// Looks at an element of a cluster that ends at `end`. `None` when it is no
/// block.
fn said(
    file: &mut (impl Read + Seek),
    part: &Element,
    end: u64,
    left: &mut u32,
) -> Result<Option<Said>, Trouble> {
    match part.id {
        ids::SIMPLE_BLOCK => return start_of(file, part),
        ids::BLOCK_GROUP => {}
        _ => return Ok(None),
    }
    let (mut block, mut silent) = (None, 0);
    let mut at = part.data;
    while let Some(child) = element(file, at, end)? {
        count(left)?;
        match child.id {
            ids::BLOCK => block = start_of(file, &child)?,
            ids::DISCARD_PADDING if child.size.is_some_and(|size| size <= 8) => {
                let number = contents(file, &child, end)?;
                let number = ebml::int(child.id, &number).unwrap_or(0);
                // Below zero it would be at the start.
                silent = u64::try_from(number).unwrap_or(0);
            }
            _ => {}
        }
        at = child
            .end()
            .ok_or_else(|| cut_short(end, end.saturating_add(1)))?;
    }
    Ok(block.map(|block| Said { silent, ..block }))
}

/// The track a block belongs to, and how many packets are in it.
fn start_of(file: &mut (impl Read + Seek), block: &Element) -> Result<Option<Said>, Trouble> {
    let mut start = Vec::with_capacity(MAX_HEADER + 1);
    file.seek(SeekFrom::Start(block.data))?;
    let most = u64::try_from(MAX_HEADER + 1).unwrap_or(0);
    file.take(block.size.unwrap_or(0).min(most))
        .read_to_end(&mut start)?;
    let Ok(header) = block::parse_header(&start) else {
        return Ok(None);
    };
    let packets = match start.get(header.len) {
        Some(count) if header.lacing() != 0 => lace_count(*count),
        _ => 1,
    };
    Ok(Some(Said {
        track: header.track,
        packets: packets.into(),
        silent: 0,
    }))
}
