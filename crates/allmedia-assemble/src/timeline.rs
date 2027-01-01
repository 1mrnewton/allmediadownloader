//! The pieces of a DASH track on the clock of the whole stream.
//!
//! Picture and sound of a DASH stream come as tracks of their own, and what
//! says that they belong together is the time in their pieces. Joined each
//! for itself, both would start at zero: sound that begins a little before
//! the picture would move, and where the stream is cut into periods whose
//! clocks start anew, every cut would add a little.
//!
//! So before a merge the pieces of a track are laid end to end in one file,
//! and the times in it are changed from the clock of each period to the clock
//! of the whole stream, which the manifest gives
//! ([`Period`](crate::pieces::Period)). The two files then say by themselves
//! what goes with what, and a media backend keeps to that in a merge.
//!
//! Only fragmented MP4 is laid out like this. The time is one number in each
//! fragment (`tfdt`), changed where it stands; no sample is touched. Other
//! pieces are joined by a media backend, as those of other streams are. That
//! will do for a stream of one period, which starts with picture and sound
//! together, and not for one of several.
//!
//! A manifest can also list more than a period plays. What lies past the cut is
//! no part of the stream, and in one file it would push aside what comes after
//! it. Segments that begin there are left out. That is often the end of a
//! sound, which has a few samples more than the picture needs. When a segment
//! begins before the cut and runs on past it, the stream is refused.
//!
//! After the last period nothing comes, and its end is only what the manifest
//! says it is. Segments that begin after it are left out as well, and one that
//! runs on past it stays whole.
//!
//! A track that is saved alone has nothing to be out of step with. Its pieces
//! are left to a media backend, and it is never refused; but what lies past a
//! cut is left out of it too, or it would play longer than the stream does.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use allmedia_media::Container;

use crate::{pieces::Period, plan::Ready};

/// How far apart two moments may be that are meant to be the same, in
/// seconds: manifests round.
const CLOSE: f64 = 0.1;

/// Parts that are said to start further apart than this, in seconds, don't
/// have the clock the manifest says.
const FAR: f64 = 60.0;

/// How much earlier than a cut a moment may be that is meant to be at it, in
/// seconds: a manifest gives most times in thousandths.
const ROUNDED: f64 = 0.001;

/// How many samples a fragment may last beyond the start of the next one: two,
/// and something for the rounding. A cut seldom falls between two frames of
/// the sound.
const OVER: f64 = 2.5;

/// The most a box may hold that is read as a whole. An index of a long file
/// takes some megabytes.
pub(crate) const MOST_HEAD: u64 = 64 * 1024 * 1024;

/// Why the parts were not laid out.
#[derive(Debug)]
pub(crate) enum Refused {
    /// The times of the part at this place can't be told.
    OutOfStep(usize),
    /// The caller said to stop.
    Stopped,
    /// The part at this place could not be read, or its copy not written.
    Io(usize, io::Error),
}

/// Lays out every part that can be, and makes files of them. The others are
/// left for a media backend to join.
///
/// `progress` is told how much of the work is done, and answers whether to
/// go on. Blocks.
pub(crate) fn lay_out(
    parts: Vec<Ready>,
    mut progress: impl FnMut(f32) -> bool,
) -> Result<Vec<Ready>, Refused> {
    let mut parts: Vec<Ready> = parts.into_iter().map(lone_file).collect();
    if let [only] = parts.as_mut_slice() {
        cut_to_length(only);
        return Ok(parts);
    }
    let all_periods: Vec<&[Period]> = parts
        .iter()
        .filter_map(Ready::pieces)
        .map(|pieces| pieces.periods.as_slice())
        .filter(|periods| !periods.is_empty())
        .collect();
    let several = all_periods.iter().any(|periods| periods.len() > 1);
    let first_of = |wanted: &dyn Fn(&Ready) -> bool| parts.iter().position(wanted).unwrap_or(0);

    // Both have to be cut alike. One may have come from an older manifest,
    // before a restart, and that may have had other adverts in it.
    if several
        && !all_periods
            .windows(2)
            .all(|two| are_cut_alike(two[0], two[1]))
    {
        return Err(Refused::OutOfStep(first_of(&|part| {
            part.pieces().is_some_and(|pieces| pieces.periods.len() > 1)
        })));
    }

    let mut timed = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let times = match Times::of(part) {
            // A media backend may still make something of it.
            Err(error) if error.kind() == io::ErrorKind::InvalidData && !several => {
                return Ok(parts);
            }
            times => times.map_err(|error| Refused::Io(index, error))?,
        };
        let Some(times) = times else {
            // It starts at zero, as every file and joined stream does.
            if several {
                return Err(Refused::OutOfStep(index));
            }
            continue;
        };
        timed.push((index, times));
    }
    // Only for a stream of one period may a media backend do as it does with
    // other streams.
    let not_laid_out = |index: usize, parts: Vec<Ready>| {
        if several {
            Err(Refused::OutOfStep(index))
        } else {
            Ok(parts)
        }
    };
    let known = |times: &Times| times.earliest.is_some();
    if let Some(&(index, _)) = timed.iter().find(|(_, times)| !known(times)) {
        return not_laid_out(index, parts);
    }
    let mut starts: Vec<f64> = (timed.iter())
        .filter_map(|(_, times)| times.earliest)
        .collect();
    if timed.len() < parts.len() {
        starts.push(0.0);
    }
    let earliest = starts.iter().copied().fold(f64::INFINITY, f64::min);
    let latest = starts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let Some(&(first, _)) = timed.first() else {
        return Ok(parts);
    };
    if latest - earliest > FAR {
        return not_laid_out(first, parts);
    }

    // No time in a file is below zero. What starts before the stream does,
    // as the sound of a cut often does, moves everything back by as much.
    let lead = (-earliest).max(0.0);
    if let Some(&(index, _)) = timed.iter().find(|(_, times)| times.room < lead) {
        return not_laid_out(index, parts);
    }
    let bytes: u64 = (timed.iter())
        .filter_map(|(index, _)| parts[*index].pieces())
        .map(|pieces| pieces.bytes)
        .sum();
    let mut done = 0;
    let mut laid = Vec::with_capacity(timed.len());
    for (index, times) in timed {
        let Ready::Stream { joined, input, .. } = &parts[index] else {
            continue;
        };
        let file = Ready::File {
            path: joined.clone(),
            input: input
                .iter()
                .map(|stream| stream.clone().in_container(Container::Mp4))
                .collect(),
        };
        let mut wrote = |more: u64| {
            done += more;
            progress((done as f64 / bytes.max(1) as f64) as f32)
        };
        let copied = times.write(lead, joined, &mut wrote);
        if !copied.map_err(|error| Refused::Io(index, error))? {
            return Err(Refused::Stopped);
        }
        laid.push((index, file));
    }
    for (index, file) in laid {
        parts[index] = file;
    }
    Ok(parts)
}

/// A track that is one complete file is a file like any other: nothing has to
/// be joined. Unless it is in fragments, which carry their time.
fn lone_file(part: Ready) -> Ready {
    let Some(pieces) = part.pieces() else {
        return part;
    };
    let (None, [only], [_]) = (
        &pieces.init,
        pieces.segments.as_slice(),
        pieces.periods.as_slice(),
    ) else {
        return part;
    };
    let is_plain = match pieces.container {
        // One that can't be read is for a backend to refuse.
        Some(Container::Mp4) => {
            fragments(only, &mut HashMap::new()).is_ok_and(|fragments| fragments.is_empty())
        }
        Some(Container::WebM) => true,
        _ => false,
    };
    if !is_plain {
        return part;
    }
    let found = pieces.container;
    Ready::File {
        path: only.clone(),
        input: (part.input().iter().cloned())
            .map(|mut stream| {
                stream.container = found;
                stream
            })
            .collect(),
    }
}

/// Takes the segments that lie past the end of their period out of a track
/// that is saved alone. One whose times can't be read stays as it is.
fn cut_to_length(part: &mut Ready) {
    let past = match Times::of(part) {
        Ok(Some(times)) => times.past,
        _ => return,
    };
    let Ready::Stream { pieces, .. } = part else {
        return;
    };
    for period in &mut pieces.periods {
        period.first -= past.partition_point(|index| *index < period.first);
    }
    let mut index = 0;
    pieces.segments.retain(|segment| {
        let stays = past.binary_search(&index).is_err();
        index += 1;
        if !stays {
            let bytes = std::fs::metadata(segment).map_or(0, |file| file.len());
            pieces.bytes = pieces.bytes.saturating_sub(bytes);
        }
        stays
    });
}

fn are_cut_alike(one: &[Period], other: &[Period]) -> bool {
    let close = |(one, other): (&Period, &Period)| match (one.start, other.start) {
        (Some(one), Some(other)) => (one - other).abs() <= CLOSE,
        _ => false,
    };
    one.len() == other.len() && one.iter().zip(other).all(close)
}

/// The pieces of one part, and when they play.
struct Times<'a> {
    init: Option<&'a Path>,
    /// Each segment that plays, with what is to be added to its times, in
    /// seconds.
    segments: Vec<(&'a Path, f64)>,
    /// The places of those that don't: they begin after their period.
    past: Vec<usize>,
    tracks: HashMap<u32, Track>,
    /// The earliest time in the whole stream, in seconds. `None` when the
    /// pieces don't tell, when they start again where the manifest has no
    /// new period, or when a period goes on while the next one plays.
    earliest: Option<f64>,
    /// How many seconds more can be added to every time before one of them
    /// needs more digits than there is place for.
    room: f64,
}

impl<'a> Times<'a> {
    /// `None` for a part that is no DASH track, or is not in fragments.
    fn of(part: &'a Ready) -> io::Result<Option<Self>> {
        let Some(pieces) = part.pieces() else {
            return Ok(None);
        };
        if pieces.container != Some(Container::Mp4) || pieces.periods.is_empty() {
            return Ok(None);
        }
        let mut tracks = HashMap::new();
        if let Some(init) = &pieces.init {
            fragments(init, &mut tracks)?;
        }
        let mut times = Self {
            init: pieces.init.as_deref(),
            segments: Vec::with_capacity(pieces.segments.len()),
            past: Vec::new(),
            tracks,
            earliest: None,
            room: f64::INFINITY,
        };
        let is_cut = pieces.periods.len() > 1;
        let mut periods = pieces.periods.iter().peekable();
        let mut shift = None;
        let mut is_known = true;
        let mut earliest = f64::INFINITY;
        let mut before = HashMap::new();
        // Whether the period has begun before its end. One that has not is on
        // another clock than the manifest says, and nothing can be told of it.
        let mut has_begun = false;
        // Where the last period ends, in the whole stream.
        let mut end = None;
        for (number, segment) in pieces.segments.iter().enumerate() {
            while let Some(period) = periods.next_if(|period| period.first <= number) {
                shift = period.shift;
                has_begun = false;
                end = None;
                if periods.peek().is_none() {
                    let first = first_moment(segment, &times.tracks)?;
                    end = end_of_last(period, first);
                }
            }
            let found = fragments(segment, &mut times.tracks)?;
            is_known &= shift.is_some() && !found.is_empty();
            let cut = (periods.peek().map_or(end, |next| next.start))
                .zip(shift)
                .map(|(cut, shift)| cut - shift - ROUNDED);
            let is_past = |fragment: &Fragment| {
                (fragment.seconds().zip(cut)).is_some_and(|(time, cut)| time >= cut)
            };
            let shift = shift.unwrap_or_default();
            if found.is_empty() || !found.iter().all(is_past) {
                has_begun = true;
            } else if has_begun {
                times.past.push(number);
                continue;
            }
            for fragment in found {
                let Some((time, room)) = fragment.seconds().zip(fragment.room()) else {
                    is_known = false;
                    continue;
                };
                let time = time + shift;
                earliest = earliest.min(time);
                times.room = times.room.min(room - shift);
                let over = fragment.most_covered().map(|covered| time + covered);
                // One that doesn't start later than the one before is taken
                // for damage by a backend.
                is_known &= match before.insert(fragment.track, (time, over)) {
                    None => true,
                    Some((before, over)) => {
                        before < time && (!is_cut || over.is_some_and(|over| over <= time))
                    }
                };
            }
            times.segments.push((segment, shift));
        }
        times.earliest = (is_known && earliest.is_finite()).then_some(earliest);
        Ok(Some(times))
    }

    /// Writes the pieces into `out`, one after the other, with `lead` seconds
    /// added to every time. `false` when `wrote` said to stop.
    fn write(
        &self,
        lead: f64,
        out: &Path,
        wrote: &mut impl FnMut(u64) -> bool,
    ) -> io::Result<bool> {
        let mut copy = File::create(out)?;
        let mut tracks = self.tracks.clone();
        let mut at = 0;
        let init = self.init.iter().map(|init| (*init, 0.0));
        for (piece, shift) in init.chain(self.segments.iter().copied()) {
            let length = io::copy(&mut File::open(piece)?, &mut copy)?;
            for fragment in fragments(piece, &mut tracks)? {
                let Some((place, bytes)) = fragment.moved(shift + lead)? else {
                    continue;
                };
                copy.seek(SeekFrom::Start(at + place))?;
                copy.write_all(&bytes)?;
            }
            at += length;
            copy.seek(SeekFrom::Start(at))?;
            if !wrote(length) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The earliest time in a segment, in seconds of its own clock.
fn first_moment(segment: &Path, tracks: &HashMap<u32, Track>) -> io::Result<Option<f64>> {
    let found = fragments(segment, &mut tracks.clone())?;
    let times = found.iter().filter_map(Fragment::seconds);
    Ok(times.reduce(f64::min))
}

/// Where the last period of a stream ends, in the whole of it. `first` is when
/// its first segment begins, on the clock of the segments.
///
/// It is easy to forget in a manifest that the clock of the segments doesn't
/// start at zero. They all seem to come late then, and the last ones after the
/// end. The period plays as long as it says all the same.
fn end_of_last(period: &Period, first: Option<f64>) -> Option<f64> {
    let (start, end) = period.start.zip(period.end)?;
    let late = first? + period.shift? - start;
    Some(if late > CLOSE { end + late } else { end })
}

/// What the description of a track says.
#[derive(Debug, Clone, Copy, Default)]
struct Track {
    timescale: Option<u32>,
    /// How many ticks a sample lasts when its fragment doesn't say.
    lasts: Option<u64>,
}

/// One track's part of a fragment.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fragment {
    track: u32,
    timescale: Option<u32>,
    time: Option<Time>,
    samples: u64,
    /// How long all its samples last together, when that is said.
    ticks: Option<u64>,
}

/// When a fragment starts to be decoded, as its `tfdt` says.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Time {
    /// Where the number is in the file.
    place: u64,
    /// It has 64 bits, and otherwise 32.
    is_wide: bool,
    ticks: u64,
}

impl Fragment {
    fn in_seconds(&self, ticks: f64) -> Option<f64> {
        let timescale = self.timescale.filter(|scale| *scale > 0)?;
        Some(ticks / f64::from(timescale))
    }

    fn seconds(&self) -> Option<f64> {
        self.in_seconds(self.time?.ticks as f64)
    }

    /// How many seconds its time can be moved on by, less one tick for the
    /// rounding.
    fn room(&self) -> Option<f64> {
        let time = self.time?;
        let most = if time.is_wide {
            u64::MAX
        } else {
            u32::MAX.into()
        };
        self.in_seconds(most.saturating_sub(time.ticks) as f64 - 1.0)
    }

    /// For how many seconds from its start no other fragment may start: as
    /// long as it lasts, less [`OVER`] of its samples.
    fn most_covered(&self) -> Option<f64> {
        let all = self.in_seconds(self.ticks? as f64)?;
        Some(all * (1.0 - OVER / self.samples.max(1) as f64).max(0.0))
    }

    /// The bytes that say a time later by `seconds`, and their place. `None`
    /// when there is nothing to change.
    fn moved(&self, seconds: f64) -> io::Result<Option<(u64, Vec<u8>)>> {
        let (Some(time), Some(timescale)) = (self.time, self.timescale) else {
            return Ok(None);
        };
        let more = (seconds * f64::from(timescale)).round() as i128;
        if more == 0 {
            return Ok(None);
        }
        // Nothing is moved to before zero, but for the rounding.
        let ticks = (i128::from(time.ticks) + more).max(0);
        // Looked at before, with `room`.
        let no_room = || {
            let why = "a time in the stream has no room for its new value";
            io::Error::new(io::ErrorKind::InvalidData, why)
        };
        let bytes = if time.is_wide {
            u64::try_from(ticks)
                .map_err(|_| no_room())?
                .to_be_bytes()
                .to_vec()
        } else {
            u32::try_from(ticks)
                .map_err(|_| no_room())?
                .to_be_bytes()
                .to_vec()
        };
        Ok(Some((time.place, bytes)))
    }
}

/// The fragments in a file, in their order. The tracks it describes are added
/// to `tracks`.
///
/// # Errors
///
/// Those of reading, and [`io::ErrorKind::InvalidData`] for a file whose
/// boxes make no sense.
fn fragments(path: &Path, tracks: &mut HashMap<u32, Track>) -> io::Result<Vec<Fragment>> {
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let mut found = Vec::new();
    let mut at = 0;
    while at < end {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 16];
        let short = (end - at).min(16) as usize;
        file.read_exact(&mut head[..short])?;
        let (kind, skip, length) = header(&head[..short], end - at).ok_or_else(damaged)?;
        if matches!(&kind, b"moov" | b"moof") {
            if length > MOST_HEAD {
                return Err(damaged());
            }
            let mut content = vec![0; (length - skip) as usize];
            file.seek(SeekFrom::Start(at + skip))?;
            file.read_exact(&mut content)?;
            if kind == *b"moov" {
                read_tracks(&content, tracks)?;
            } else {
                read_fragment(&content, at + skip, tracks, &mut found)?;
            }
        }
        at += length;
    }
    Ok(found)
}

pub(crate) fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "its MP4 boxes make no sense")
}

/// The kind of the box that begins with `data`, the length of its header and
/// of the whole box. `left` is how much there is from its start.
pub(crate) fn header(data: &[u8], left: u64) -> Option<([u8; 4], u64, u64)> {
    let kind = data.get(4..8)?.try_into().ok()?;
    let (skip, length) = match number(data, 0, false)? {
        0 => (8, left),
        1 => (16, number(data, 8, true)?),
        length => (8, length),
    };
    (skip <= length && length <= left).then_some((kind, skip, length))
}

/// The number at a place, of 64 or 32 bits.
pub(crate) fn number(data: &[u8], place: usize, is_wide: bool) -> Option<u64> {
    let data = data.get(place..)?;
    Some(if is_wide {
        u64::from_be_bytes(*data.first_chunk()?)
    } else {
        u32::from_be_bytes(*data.first_chunk()?).into()
    })
}

pub(crate) struct Inner<'a> {
    pub(crate) kind: [u8; 4],
    /// Where the content begins.
    at: usize,
    pub(crate) content: &'a [u8],
}

/// The boxes in `data`.
pub(crate) fn boxes(data: &[u8]) -> io::Result<Vec<Inner<'_>>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let rest = &data[at..];
        let (kind, skip, length) = header(rest, rest.len() as u64).ok_or_else(damaged)?;
        // Both are no more than the length of a slice.
        let (skip, length) = (skip as usize, length as usize);
        found.push(Inner {
            kind,
            at: at + skip,
            content: &rest[skip..length],
        });
        at += length;
    }
    Ok(found)
}

/// Reads the description of each track from a `moov`.
fn read_tracks(moov: &[u8], tracks: &mut HashMap<u32, Track>) -> io::Result<()> {
    for Inner { kind, content, .. } in boxes(moov)? {
        match &kind {
            b"trak" => {
                let (mut track, mut timescale) = (None, None);
                for Inner { kind, content, .. } in boxes(content)? {
                    match &kind {
                        b"tkhd" => track = after_dates(content),
                        b"mdia" => {
                            for Inner { kind, content, .. } in boxes(content)? {
                                if kind == *b"mdhd" {
                                    timescale = after_dates(content);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(track) = track.filter(|_| timescale.is_some()) {
                    tracks.entry(track).or_default().timescale = timescale;
                }
            }
            b"mvex" => {
                for Inner { kind, content, .. } in boxes(content)? {
                    let track = number(content, 4, false).and_then(|id| u32::try_from(id).ok());
                    if let Some(track) = track.filter(|_| kind == *b"trex") {
                        tracks.entry(track).or_default().lasts = number(content, 12, false);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The number that follows the version, the flags and two dates.
pub(crate) fn after_dates(content: &[u8]) -> Option<u32> {
    let place = if *content.first()? == 1 { 20 } else { 12 };
    u32::try_from(number(content, place, false)?).ok()
}

/// Reads what a `moof` says about each track. `place` is where its content is
/// in the file.
fn read_fragment(
    moof: &[u8],
    place: u64,
    tracks: &HashMap<u32, Track>,
    found: &mut Vec<Fragment>,
) -> io::Result<()> {
    for traf in boxes(moof)?.iter().filter(|inner| inner.kind == *b"traf") {
        let (mut track, mut time, mut lasts) = (None, None, None);
        let mut runs = Vec::new();
        for Inner { kind, at, content } in boxes(traf.content)? {
            match &kind {
                b"tfhd" => {
                    track = number(content, 4, false);
                    lasts = own_duration(content);
                }
                b"trun" => runs.push(content),
                b"tfdt" => {
                    let is_wide = content.first() == Some(&1);
                    time = number(content, 4, is_wide).map(|ticks| Time {
                        place: place + (traf.at + at + 4) as u64,
                        is_wide,
                        ticks,
                    });
                }
                _ => {}
            }
        }
        let track = track
            .and_then(|track| u32::try_from(track).ok())
            .ok_or_else(damaged)?;
        let known = tracks.get(&track).copied().unwrap_or_default();
        // Nothing lasts no time at all: a zero is there for want of a number.
        let lasts = lasts.or(known.lasts).filter(|ticks| *ticks > 0);
        let (mut samples, mut ticks) = (0, Some(0));
        for run in runs {
            let (count, length) = read_run(run, lasts)?;
            samples += count;
            ticks = ticks
                .zip(length)
                .map(|(sum, more): (u64, _)| sum.saturating_add(more));
        }
        found.push(Fragment {
            track,
            timescale: known.timescale,
            time,
            samples,
            ticks,
        });
    }
    Ok(())
}

/// How many ticks a sample of the fragment lasts, when its `tfhd` says.
pub(crate) fn own_duration(tfhd: &[u8]) -> Option<u64> {
    let flags = number(tfhd, 0, false)?;
    // After the track there may be the place of the data and the number of
    // the description.
    let place = 8 + if flags & 1 == 0 { 0 } else { 8 } + if flags & 2 == 0 { 0 } else { 4 };
    (flags & 8 != 0).then(|| number(tfhd, place, false))?
}

/// How many samples a `trun` has, and how many ticks they last together.
/// `lasts` is for one whose own length it doesn't give.
fn read_run(trun: &[u8], lasts: Option<u64>) -> io::Result<(u64, Option<u64>)> {
    let flags = number(trun, 0, false).ok_or_else(damaged)?;
    let count = number(trun, 4, false).ok_or_else(damaged)?;
    if flags & 0x100 == 0 {
        return Ok((count, lasts.map(|lasts| lasts.saturating_mul(count))));
    }
    // Before the samples there may be the place of the data and the flags of
    // the first of them. Each has up to four numbers, its length first.
    let head = 8 + 4 * ((flags & 1) + (flags >> 2 & 1)) as usize;
    let each = 4 * (flags & 0xf00).count_ones() as usize;
    let mut all = trun.get(head..).ok_or_else(damaged)?.chunks_exact(each);
    let mut ticks = 0;
    for _ in 0..count {
        let sample = all.next().ok_or_else(damaged)?;
        ticks += number(sample, 0, false).ok_or_else(damaged)?;
    }
    Ok((count, Some(ticks)))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use allmedia_media::{AudioCodec, StreamDesc, VideoCodec};

    use super::*;
    use crate::pieces::Pieces;

    fn boxed(kind: &[u8; 4], content: &[&[u8]]) -> Vec<u8> {
        let content = content.concat();
        let length = content.len() as u32 + 8;
        [&length.to_be_bytes()[..], kind, &content].concat()
    }

    /// An initialization section with one track.
    fn init(track: u32, timescale: u32) -> Vec<u8> {
        let numbered = |number: u32| [&[0; 12][..], &number.to_be_bytes(), &[0; 8]].concat();
        let mdhd = boxed(b"mdhd", &[&numbered(timescale)]);
        let trak = boxed(
            b"trak",
            &[
                &boxed(b"tkhd", &[&numbered(track)]),
                &boxed(b"mdia", &[&mdhd]),
            ],
        );
        [boxed(b"ftyp", &[b"iso6"]), boxed(b"moov", &[&trak])].concat()
    }

    /// A segment with one fragment of the track, which has no samples.
    fn segment(track: u32, ticks: u64, is_wide: bool) -> Vec<u8> {
        filled(track, ticks, is_wide, (0, &[]), &[])
    }

    /// The same with these flags and numbers after the track in its `tfhd`,
    /// and with this `trun`.
    fn filled(
        track: u32,
        ticks: u64,
        is_wide: bool,
        (flags, more): (u32, &[u8]),
        trun: &[u8],
    ) -> Vec<u8> {
        let tfhd = boxed(b"tfhd", &[&flags.to_be_bytes(), &track.to_be_bytes(), more]);
        let tfdt = if is_wide {
            boxed(b"tfdt", &[&[1, 0, 0, 0], &ticks.to_be_bytes()])
        } else {
            boxed(b"tfdt", &[&[0; 4], &(ticks as u32).to_be_bytes()])
        };
        let mfhd = boxed(b"mfhd", &[&[0; 8]]);
        let moof = boxed(b"moof", &[&mfhd, &boxed(b"traf", &[&tfhd, &tfdt, trun])]);
        // An index in front, as many packagers write one.
        [
            boxed(b"sidx", &[&[0; 24]]),
            moof,
            boxed(b"mdat", &[b"data"]),
        ]
        .concat()
    }

    fn numbers(all: &[u32]) -> Vec<u8> {
        all.iter().flat_map(|number| number.to_be_bytes()).collect()
    }

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let home = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/allmedia-assemble-tests")
                .join(format!("unit-timeline-{name}-{}", std::process::id()));
            fs::create_dir_all(&home).expect("a folder");
            Self(home)
        }

        fn write(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, content).expect("written");
            path
        }

        /// A track with these segments, and its periods as (first segment,
        /// start, shift).
        fn track(
            &self,
            name: &str,
            input: StreamDesc,
            (init, segments): (Option<Vec<u8>>, &[Vec<u8>]),
            periods: &[(usize, f64, f64)],
        ) -> Ready {
            let init = init.map(|init| self.write(&format!("{name}-init"), &init));
            let segments: Vec<PathBuf> = (segments.iter().enumerate())
                .map(|(index, segment)| self.write(&format!("{name}-{index}"), segment))
                .collect();
            let bytes = (init.iter().chain(&segments))
                .map(|path| fs::metadata(path).expect("there").len())
                .sum();
            Ready::Stream {
                pieces: Pieces {
                    init,
                    segments,
                    container: Some(Container::Mp4),
                    periods: (periods.iter())
                        .map(|(first, start, shift)| Period {
                            first: *first,
                            start: Some(*start),
                            shift: Some(*shift),
                            end: None,
                        })
                        .collect(),
                    bytes,
                },
                joined: self.0.join(format!("{name}-joined")),
                input: vec![input],
            }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn picture() -> StreamDesc {
        StreamDesc::video(VideoCodec::H264)
    }

    fn sound() -> StreamDesc {
        StreamDesc::audio(AudioCodec::Aac)
    }

    fn times(part: &Ready) -> Vec<u64> {
        let Ready::File { path, input } = part else {
            panic!("not laid out: {part:?}");
        };
        assert_eq!(input[0].container, Some(Container::Mp4));
        let found = fragments(path, &mut HashMap::new()).expect("whole boxes");
        (found.iter())
            .map(|fragment| fragment.time.expect("a time").ticks)
            .collect()
    }

    #[test]
    fn both_tracks_get_the_times_of_the_whole_stream() {
        let home = Home::new("whole");
        // Two periods of four seconds. The clock of the first starts at a
        // hundred seconds, that of the second anew, and the sound begins a
        // tenth of a second before the picture each time.
        let video = home.track(
            "v",
            picture(),
            (
                Some(init(1, 1000)),
                &[
                    segment(1, 100_000, true),
                    segment(1, 102_000, true),
                    segment(1, 0, true),
                ],
            ),
            &[(0, 0.0, -100.0), (2, 4.0, 4.0)],
        );
        let audio = home.track(
            "a",
            sound(),
            (
                Some(init(7, 48_000)),
                &[segment(7, 4_795_200, false), segment(7, 0, false)],
            ),
            &[(0, 0.0, -100.0), (1, 4.0, 3.9)],
        );
        let untouched = fs::read(home.0.join("a-0")).expect("there");
        let mut shares = Vec::new();
        let laid = lay_out(vec![video, audio], |share| {
            shares.push(share);
            true
        })
        .expect("in step");
        assert_eq!(times(&laid[0]), [100, 2100, 4100]);
        assert_eq!(times(&laid[1]), [0, 192_000]);
        assert!(shares.is_sorted() && shares.last() == Some(&1.0));
        // The pieces are what they were, so it can be done again.
        assert_eq!(fs::read(home.0.join("a-0")).expect("there"), untouched);
        let joined = fs::read(home.0.join("a-joined")).expect("there");
        assert_eq!(joined.len(), init(7, 1).len() + 2 * untouched.len());
    }

    #[test]
    fn a_stream_of_one_period_is_joined_as_others_are_when_its_times_make_no_sense() {
        let home = Home::new("one");
        let one = |name, input, segments: &[Vec<u8>]| {
            home.track(
                name,
                input,
                (Some(init(1, 1000)), segments),
                &[(0, 0.0, 0.0)],
            )
        };
        let good = || {
            one(
                "v",
                picture(),
                &[segment(1, 0, true), segment(1, 2000, true)],
            )
        };
        let mut no_time = segment(1, 0, true);
        let place = no_time.windows(4).position(|four| four == b"tfdt");
        no_time[place.expect("there")] = b'x';
        for segments in [
            // Every segment starts at zero.
            vec![
                segment(1, 0, true),
                segment(1, 0, true),
                segment(1, 0, true),
            ],
            vec![segment(1, 5000, true), segment(1, 1000, true)],
            vec![no_time],
            // No boxes at all: a backend may know what it is.
            vec![b"not an MP4 file".to_vec()],
            // On another clock altogether.
            vec![segment(1, 1_700_000_000, true)],
        ] {
            let parts = vec![good(), one("a", sound(), &segments)];
            let laid = lay_out(parts.clone(), |_| true).expect("nothing to refuse");
            assert_eq!(laid, parts);
        }
    }

    #[test]
    fn several_periods_are_refused_unless_every_time_is_known() {
        let home = Home::new("several");
        let two = [(0, 0.0, 0.0), (1, 4.0, 4.0)];
        let track = |name, input, periods: &[_]| {
            let segments = [segment(1, 0, true), segment(1, 0, true)];
            home.track(name, input, (Some(init(1, 1000)), &segments), periods)
        };
        let good = || track("v", picture(), &two);
        assert!(lay_out(vec![good(), track("a", sound(), &two)], |_| true).is_ok());

        // Cut elsewhere: from a manifest with other adverts.
        let elsewhere = track("a", sound(), &[(0, 0.0, 0.0), (1, 6.0, 6.0)]);
        let once = track("a", sound(), &two[..1]);
        // The second period would play before the first is over.
        let back = track("a", sound(), &[(0, 0.0, 0.0), (1, 4.0, -1.0)]);
        // Pieces that are not looked into.
        let mut webm = track("a", sound(), &two);
        if let Ready::Stream { pieces, .. } = &mut webm {
            pieces.container = Some(Container::WebM);
        }
        let file = Ready::File {
            path: home.0.join("sound.m4a"),
            input: vec![sound()],
        };
        for bad in [elsewhere, once, back, webm, file] {
            let refused = lay_out(vec![good(), bad.clone()], |_| true);
            assert!(matches!(refused, Err(Refused::OutOfStep(_))), "{bad:?}");
            // A single track has nothing to be out of step with.
            assert!(lay_out(vec![bad], |_| true).is_ok());
        }
    }

    #[test]
    fn a_period_that_goes_on_into_the_next_is_refused() {
        let home = Home::new("over");
        // The first period lasts four seconds, or a hundred samples of 40 ms.
        let two = [(0, 0.0, 0.0), (1, 4.0, 4.0)];
        let good = || {
            let segments = [segment(1, 0, true), segment(1, 0, true)];
            home.track("v", picture(), (Some(init(1, 1000)), &segments), &two)
        };
        // What says how long a sample lasts.
        let by_itself = |count: u32| {
            // With the place of the data and the flags of the first, and a
            // size after every length.
            let head = numbers(&[0x305, count, 9, 9]);
            let trun = [head, numbers(&[40, 7]).repeat(count as usize)].concat();
            (init(1, 1000), (0, vec![]), boxed(b"trun", &[&trun]))
        };
        let plain = |count| boxed(b"trun", &[&numbers(&[0, count])]);
        let by_fragment = |count| {
            // After the place of the data and a description's number.
            let more = numbers(&[0, 9, 1, 40]);
            (init(1, 1000), (0xb, more), plain(count))
        };
        let by_track = |lasts| {
            move |count| {
                let trex = boxed(b"trex", &[&numbers(&[0, 1, 1, lasts, 0, 0])]);
                let moov = boxed(b"moov", &[&boxed(b"mvex", &[&trex])]);
                let init = [init(1, 1000), moov].concat();
                (init, (0, vec![]), plain(count))
            }
        };
        type Said = (Vec<u8>, (u32, Vec<u8>), Vec<u8>);
        let over = |(init, (flags, more), trun): Said, periods: &[_]| {
            let first = filled(1, 0, true, (flags, &more), &trun);
            // In a stream of one period the times just go on.
            let second = if periods.len() > 1 { 0 } else { 4000 };
            let segments = [first, segment(1, second, true)];
            home.track("a", sound(), (Some(init), &segments), periods)
        };
        let ways: [&dyn Fn(u32) -> Said; 3] = [&by_itself, &by_fragment, &by_track(40)];
        for way in ways {
            // It may end early, and a cut may fall into a frame.
            for (count, is_good) in [
                (90, true),
                (100, true),
                (102, true),
                (103, false),
                (123, false),
            ] {
                let laid = lay_out(vec![good(), over(way(count), &two)], |_| true);
                match laid {
                    Ok(laid) => {
                        assert!(is_good, "{count}");
                        assert_eq!(times(&laid[1]), [0, 4000]);
                    }
                    Err(refused) => {
                        assert!(!is_good, "{count}: {refused:?}");
                        assert!(matches!(refused, Refused::OutOfStep(1)), "{refused:?}");
                    }
                }
            }
        }
        // Nothing says it.
        let laid = lay_out(vec![good(), over(by_track(0)(100), &two)], |_| true);
        assert!(matches!(laid, Err(Refused::OutOfStep(1))), "{laid:?}");

        // Without a cut it is for the site to say what plays when.
        let parts = vec![
            home.track(
                "v",
                picture(),
                (Some(init(1, 1000)), &[segment(1, 0, true)]),
                &two[..1],
            ),
            over(by_itself(123), &two[..1]),
        ];
        let laid = lay_out(parts, |_| true).expect("laid out");
        assert_eq!(times(&laid[1]), [0, 4000]);
    }

    #[test]
    fn segments_past_the_end_of_their_period_are_left_out() {
        let home = Home::new("past");
        let periods = [(0, 0.0, 0.0), (3, 4.0, 4.0)];
        let track = |name, input, starts: &[u64]| {
            let segments: Vec<_> = (starts.iter())
                .map(|start| segment(1, *start, true))
                .collect();
            home.track(name, input, (Some(init(1, 1000)), &segments), &periods)
        };
        // The cut is at four seconds. The last segment of a stream plays,
        // however long that is.
        let video = track("v", picture(), &[0, 2000, 4000, 0, 9000]);
        let audio = track("a", sound(), &[0, 3000, 4011, 0]);
        let laid = lay_out(vec![video, audio], |_| true).expect("in step");
        assert_eq!(times(&laid[0]), [0, 2000, 4000, 13_000]);
        assert_eq!(times(&laid[1]), [0, 3000, 4000]);

        // Not the whole of a period: then its clock is another one.
        let video = track("v", picture(), &[0, 2000, 3000, 0]);
        let audio = track("a", sound(), &[5000, 6000, 7000, 0]);
        let refused = lay_out(vec![video, audio], |_| true);
        assert!(matches!(refused, Err(Refused::OutOfStep(1))), "{refused:?}");
    }

    #[test]
    fn a_track_that_is_saved_alone_is_cut_to_its_periods_too() {
        let home = Home::new("alone");
        let track = |starts: &[u64], periods: &[_]| {
            let segments: Vec<_> = (starts.iter())
                .map(|start| segment(1, *start, true))
                .collect();
            home.track("v", picture(), (Some(init(1, 1000)), &segments), periods)
        };
        // Two periods of five seconds. The first lists three seconds more.
        let starts = [0, 1000, 2000, 3000, 4000, 5000, 6000, 7000, 0, 1000, 2000];
        let whole = track(&starts, &[(0, 0.0, 0.0), (8, 5.0, 5.0)]);
        let laid = lay_out(vec![whole.clone()], |_| true).expect("nothing to refuse");
        let (Some(before), Some(after)) = (whole.pieces(), laid[0].pieces()) else {
            panic!("not left to a backend: {laid:?}");
        };
        let stay = [&before.segments[..5], &before.segments[8..]].concat();
        assert_eq!(after.segments, stay);
        assert_eq!(after.periods[1].first, 5);
        let segment = segment(1, 0, true).len() as u64;
        assert_eq!(after.bytes, before.bytes - 3 * segment);

        // Nothing is left out where nothing can be told: on another clock than
        // the manifest says, without a clock, and in a stream of one period.
        let mut unsaid = whole.clone();
        if let Ready::Stream { pieces, .. } = &mut unsaid {
            pieces.periods[0].shift = None;
        }
        for (as_it_is, name) in [
            (track(&starts, &[(0, 0.0, 50.0), (8, 5.0, 5.0)]), "far off"),
            (unsaid, "unsaid"),
            (track(&starts, &[(0, 0.0, 0.0)]), "one period"),
        ] {
            let laid = lay_out(vec![as_it_is.clone()], |_| true).expect("nothing to refuse");
            assert_eq!(laid, [as_it_is], "{name}");
        }
    }

    #[test]
    fn segments_past_the_end_of_the_last_period_are_left_out_too() {
        let home = Home::new("past-the-last");
        // It lasts for so many seconds, on a clock that is moved by `shift`.
        let track = |name: &str, starts: &[u64], shift, end| {
            let segments: Vec<_> = (starts.iter())
                .map(|start| segment(1, *start, true))
                .collect();
            let input = if name == "v" { picture() } else { sound() };
            let init = Some(init(1, 1000));
            let mut part = home.track(name, input, (init, &segments), &[(0, 0.0, shift)]);
            if let Ready::Stream { pieces, .. } = &mut part {
                pieces.periods[0].end = end;
            }
            part
        };
        let every_second = |from: u64, count: u64| -> Vec<u64> {
            (from..from + count).map(|second| second * 1000).collect()
        };
        for (starts, shift, end, stay, name) in [
            (every_second(0, 11), 0.0, Some(10.0), 10, "one more"),
            (every_second(0, 13), 0.0, Some(10.0), 10, "three more"),
            (every_second(7, 11), -7.0, Some(10.0), 10, "another clock"),
            (every_second(0, 10), 0.0, Some(10.0), 10, "none more"),
            (every_second(0, 10), 0.0, Some(9.5), 10, "the last runs on"),
            (every_second(0, 11), 0.0, None, 11, "an end nobody told"),
            // The manifest forgot to say what the clock starts with.
            (every_second(5, 10), 0.0, Some(10.0), 10, "a clock untold"),
            (
                every_second(5, 11),
                0.0,
                Some(10.0),
                10,
                "that, and one more",
            ),
            (every_second(50, 11), 0.0, Some(10.0), 10, "after the end"),
            (every_second(0, 3), 0.0, Some(0.0), 3, "no length at all"),
        ] {
            let whole = track("v", &starts, shift, end);
            let laid = lay_out(vec![whole], |_| true).expect("nothing to refuse");
            let pieces = laid[0].pieces().expect("left to a backend");
            assert_eq!(pieces.segments.len(), stay, "{name}");
        }
        // And with a sound beside it.
        let video = track("v", &every_second(0, 11), 0.0, Some(10.0));
        let audio = track("a", &[0, 3000, 6000, 9000, 10_005], 0.0, Some(10.0));
        let laid = lay_out(vec![video, audio], |_| true).expect("in step");
        assert_eq!(times(&laid[0]), every_second(0, 10));
        assert_eq!(times(&laid[1]), [0, 3000, 6000, 9000]);
    }

    #[test]
    fn a_time_that_would_not_fit_is_found_before_anything_is_written() {
        let home = Home::new("room");
        // 32 bits last for 429 seconds of this clock.
        const FINE: u32 = 10_000_000;
        let track = |name, input, starts: &[u64], is_wide, periods: &[_]| {
            let segments: Vec<_> = (starts.iter())
                .map(|start| segment(1, *start, is_wide))
                .collect();
            home.track(name, input, (Some(init(1, FINE)), &segments), periods)
        };
        let written = || home.0.join("v-joined").exists() || home.0.join("a-joined").exists();
        let late = [(0, 0.0, 0.0), (1, 500.0, 500.0)];
        let both = |is_wide| {
            vec![
                track("v", picture(), &[0, 0], true, &late),
                track("a", sound(), &[0, 0], is_wide, &late),
            ]
        };
        let mut calls = 0;
        let refused = lay_out(both(false), |_| {
            calls += 1;
            true
        });
        assert!(matches!(refused, Err(Refused::OutOfStep(1))), "{refused:?}");
        assert!(calls == 0 && !written());
        let laid = lay_out(both(true), |_| true).expect("room for it");
        assert_eq!(times(&laid[1]), [0, 5_000_000_000]);
        fs::remove_file(home.0.join("v-joined")).expect("there");
        fs::remove_file(home.0.join("a-joined")).expect("there");

        // With one period a backend joins it as it is. The sound begins a
        // second early, which moves everything.
        let last = u64::from(u32::MAX) - 5;
        let parts = vec![
            track("v", picture(), &[0, last], false, &[(0, 0.0, 0.0)]),
            track("a", sound(), &[0, 9], false, &[(0, 0.0, -1.0)]),
        ];
        assert_eq!(lay_out(parts.clone(), |_| true).expect("left"), parts);
        assert!(!written());
    }

    #[test]
    fn a_clock_with_very_large_numbers_starts_at_zero() {
        // More digits than a time in seconds keeps: it rounds.
        let home = Home::new("large");
        let since_1970 = 17_000_000_000_000_003;
        let track = |name, input| {
            let segments = [segment(1, since_1970, true)];
            let start = since_1970 as f64 / 1e7;
            let periods = [(0, 0.0, -start - 1e-6)];
            home.track(
                name,
                input,
                (Some(init(1, 10_000_000)), &segments),
                &periods,
            )
        };
        let laid = lay_out(vec![track("v", picture()), track("a", sound())], |_| true);
        let laid = laid.expect("in step");
        assert!(times(&laid[0])[0] < 20 && times(&laid[0]) == times(&laid[1]));
    }

    #[test]
    fn a_complete_file_stays_where_it_is() {
        let home = Home::new("lone");
        let plain = [init(1, 1000), boxed(b"mdat", &[b"data"])].concat();
        let video = home.track("v", picture(), (None, &[plain]), &[(0, 0.0, 0.0)]);
        let fragmented = [init(1, 1000), segment(1, 1500, true)].concat();
        let audio = home.track("a", sound(), (None, &[fragmented]), &[(0, 0.0, -1.0)]);
        let laid = lay_out(vec![video, audio], |_| true).expect("in step");
        let Ready::File { path, .. } = &laid[0] else {
            panic!("{laid:?}");
        };
        assert_eq!(*path, home.0.join("v-0"));
        assert_eq!(times(&laid[1]), [500]);
    }

    #[test]
    fn a_stop_is_heard_between_two_pieces() {
        let home = Home::new("stop");
        let track = |name, input| {
            let segments = [segment(1, 0, true), segment(1, 9, true)];
            home.track(name, input, (None, &segments), &[(0, 0.0, 0.0)])
        };
        let mut with_init = track("v", picture());
        if let Ready::Stream { pieces, .. } = &mut with_init {
            pieces.init = Some(home.write("init", &init(1, 1000)));
        }
        let mut calls = 0;
        let stopped = lay_out(vec![with_init, track("a", sound())], |_| {
            calls += 1;
            calls < 2
        });
        // The sound has no initialization section, and so no timescale.
        assert!(stopped.is_ok() && calls == 0);

        let mut parts = vec![track("v", picture()), track("a", sound())];
        for part in &mut parts {
            if let Ready::Stream { pieces, .. } = part {
                pieces.init = Some(home.write("init", &init(1, 1000)));
            }
        }
        let stopped = lay_out(parts, |_| {
            calls += 1;
            calls < 2
        });
        assert!(matches!(stopped, Err(Refused::Stopped)));
        assert_eq!(calls, 2);
    }

    #[test]
    fn a_time_without_room_and_boxes_without_sense_are_errors() {
        let home = Home::new("odd");
        let narrow = Fragment {
            track: 1,
            timescale: Some(1000),
            time: Some(Time {
                place: 0,
                is_wide: false,
                ticks: u64::from(u32::MAX) - 5,
            }),
            samples: 0,
            ticks: Some(0),
        };
        assert_eq!(narrow.room(), Some(0.004));
        assert!(narrow.moved(0.005).expect("fits").is_some());
        assert!(narrow.moved(0.006).is_err());
        assert!(narrow.moved(0.0).expect("nothing to do").is_none());

        for bad in [
            &b"\0\0\0\x07moov"[..],
            b"\0\0\0\x20moof",
            b"\0\0",
            b"\0\0\0\x10moof\0\0\0\x20traf",
            // Two samples are to be there, and one is.
            &filled(
                1,
                0,
                true,
                (0, &[]),
                &boxed(b"trun", &[&numbers(&[0x100, 2, 40])]),
            ),
        ] {
            let path = home.write("bad", bad);
            let error = fragments(&path, &mut HashMap::new()).expect_err("no sense");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{bad:?}");
        }
    }
}
