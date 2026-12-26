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

/// The most a box may hold that is read as a whole. An index of a long file
/// takes some megabytes.
const MOST_HEAD: u64 = 64 * 1024 * 1024;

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
    if parts.len() < 2 {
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
    let known = |times: &Times| times.earliest.is_some();
    if let Some((index, _)) = timed.iter().find(|(_, times)| !known(times)) {
        return if several {
            Err(Refused::OutOfStep(*index))
        } else {
            Ok(parts)
        };
    }
    let mut starts: Vec<f64> = (timed.iter())
        .filter_map(|(_, times)| times.earliest)
        .collect();
    if timed.len() < parts.len() {
        starts.push(0.0);
    }
    let earliest = starts.iter().copied().fold(f64::INFINITY, f64::min);
    let latest = starts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if timed.is_empty() || latest - earliest > FAR {
        return match timed.first() {
            Some((index, _)) if several => Err(Refused::OutOfStep(*index)),
            _ => Ok(parts),
        };
    }

    // No time in a file is below zero. What starts before the stream does,
    // as the sound of a cut often does, moves everything back by as much.
    let lead = (-earliest).max(0.0);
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
    /// Each segment, with what is to be added to its times, in seconds.
    segments: Vec<(&'a Path, f64)>,
    timescales: HashMap<u32, u32>,
    /// The earliest time in the whole stream, in seconds. `None` when the
    /// pieces don't tell, or when they start again where the manifest has no
    /// new period.
    earliest: Option<f64>,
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
        let mut timescales = HashMap::new();
        if let Some(init) = &pieces.init {
            fragments(init, &mut timescales)?;
        }
        let mut times = Self {
            init: pieces.init.as_deref(),
            segments: Vec::with_capacity(pieces.segments.len()),
            timescales,
            earliest: None,
        };
        let mut periods = pieces.periods.iter().peekable();
        let mut shift = None;
        let mut is_known = true;
        let mut earliest = f64::INFINITY;
        let mut before = HashMap::new();
        for (number, segment) in pieces.segments.iter().enumerate() {
            while let Some(period) = periods.next_if(|period| period.first <= number) {
                shift = period.shift;
            }
            let found = fragments(segment, &mut times.timescales)?;
            is_known &= shift.is_some() && !found.is_empty();
            let shift = shift.unwrap_or_default();
            for fragment in found {
                let Some(time) = fragment.seconds() else {
                    is_known = false;
                    continue;
                };
                let time = time + shift;
                earliest = earliest.min(time);
                // In one file a backend takes that for damage.
                let before = before.insert(fragment.track, time);
                is_known &= before.is_none_or(|before| before < time);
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
        let mut timescales = self.timescales.clone();
        let mut at = 0;
        let init = self.init.iter().map(|init| (*init, 0.0));
        for (piece, shift) in init.chain(self.segments.iter().copied()) {
            let length = io::copy(&mut File::open(piece)?, &mut copy)?;
            for fragment in fragments(piece, &mut timescales)? {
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

/// One track's part of a fragment.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fragment {
    track: u32,
    timescale: Option<u32>,
    time: Option<Time>,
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
    fn seconds(&self) -> Option<f64> {
        let timescale = self.timescale.filter(|scale| *scale > 0)?;
        Some(self.time?.ticks as f64 / f64::from(timescale))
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
        let ticks = i128::from(time.ticks) + more;
        let no_room = || io::Error::other("a time in the stream has no room for its new value");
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

/// The fragments in a file, in their order. The timescales of the tracks it
/// describes are added to `timescales`.
///
/// # Errors
///
/// Those of reading, and [`io::ErrorKind::InvalidData`] for a file whose
/// boxes make no sense.
fn fragments(path: &Path, timescales: &mut HashMap<u32, u32>) -> io::Result<Vec<Fragment>> {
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
                read_tracks(&content, timescales)?;
            } else {
                read_fragment(&content, at + skip, timescales, &mut found)?;
            }
        }
        at += length;
    }
    Ok(found)
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "its MP4 boxes make no sense")
}

/// The kind of the box that begins with `data`, the length of its header and
/// of the whole box. `left` is how much there is from its start.
fn header(data: &[u8], left: u64) -> Option<([u8; 4], u64, u64)> {
    let kind = data.get(4..8)?.try_into().ok()?;
    let (skip, length) = match number(data, 0, false)? {
        0 => (8, left),
        1 => (16, number(data, 8, true)?),
        length => (8, length),
    };
    (skip <= length && length <= left).then_some((kind, skip, length))
}

/// The number at a place, of 64 or 32 bits.
fn number(data: &[u8], place: usize, is_wide: bool) -> Option<u64> {
    let data = data.get(place..)?;
    Some(if is_wide {
        u64::from_be_bytes(*data.first_chunk()?)
    } else {
        u32::from_be_bytes(*data.first_chunk()?).into()
    })
}

struct Inner<'a> {
    kind: [u8; 4],
    /// Where the content begins.
    at: usize,
    content: &'a [u8],
}

/// The boxes in `data`.
fn boxes(data: &[u8]) -> io::Result<Vec<Inner<'_>>> {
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

/// Reads the number of each track and its timescale from a `moov`.
fn read_tracks(moov: &[u8], timescales: &mut HashMap<u32, u32>) -> io::Result<()> {
    for trak in boxes(moov)?.iter().filter(|inner| inner.kind == *b"trak") {
        let (mut track, mut timescale) = (None, None);
        for Inner { kind, content, .. } in boxes(trak.content)? {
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
        if let (Some(track), Some(timescale)) = (track, timescale) {
            timescales.insert(track, timescale);
        }
    }
    Ok(())
}

/// The number that follows the version, the flags and two dates.
fn after_dates(content: &[u8]) -> Option<u32> {
    let place = if *content.first()? == 1 { 20 } else { 12 };
    u32::try_from(number(content, place, false)?).ok()
}

/// Reads what a `moof` says about each track. `place` is where its content is
/// in the file.
fn read_fragment(
    moof: &[u8],
    place: u64,
    timescales: &HashMap<u32, u32>,
    found: &mut Vec<Fragment>,
) -> io::Result<()> {
    for traf in boxes(moof)?.iter().filter(|inner| inner.kind == *b"traf") {
        let (mut track, mut time) = (None, None);
        for Inner { kind, at, content } in boxes(traf.content)? {
            match &kind {
                b"tfhd" => track = number(content, 4, false),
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
        found.push(Fragment {
            track,
            timescale: timescales.get(&track).copied(),
            time,
        });
    }
    Ok(())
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

    /// A segment with one fragment of the track.
    fn segment(track: u32, ticks: u64, is_wide: bool) -> Vec<u8> {
        let tfhd = boxed(b"tfhd", &[&[0; 4], &track.to_be_bytes()]);
        let tfdt = if is_wide {
            boxed(b"tfdt", &[&[1, 0, 0, 0], &ticks.to_be_bytes()])
        } else {
            boxed(b"tfdt", &[&[0; 4], &(ticks as u32).to_be_bytes()])
        };
        let mfhd = boxed(b"mfhd", &[&[0; 8]]);
        let moof = boxed(b"moof", &[&mfhd, &boxed(b"traf", &[&tfhd, &tfdt])]);
        // An index in front, as many packagers write one.
        [
            boxed(b"sidx", &[&[0; 24]]),
            moof,
            boxed(b"mdat", &[b"data"]),
        ]
        .concat()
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
        };
        assert!(narrow.moved(0.005).expect("fits").is_some());
        assert!(narrow.moved(0.006).is_err());
        assert!(narrow.moved(0.0).expect("nothing to do").is_none());

        for bad in [
            &b"\0\0\0\x07moov"[..],
            b"\0\0\0\x20moof",
            b"\0\0",
            b"\0\0\0\x10moof\0\0\0\x20traf",
        ] {
            let path = home.write("bad", bad);
            let error = fragments(&path, &mut HashMap::new()).expect_err("no sense");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{bad:?}");
        }
    }
}
