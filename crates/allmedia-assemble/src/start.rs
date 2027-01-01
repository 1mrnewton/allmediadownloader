//! When the picture of an HLS stream starts, and when the sound beside it does.
//!
//! Both are on one clock, the one of a transport stream: 90 000 ticks a second,
//! and 33 bits of them, so that it starts anew after 26.5 hours. Pieces of MPEG-TS
//! and of MP4 have it inside. Sound without a container has it in a tag in front
//! of each piece.
//!
//! Made a file, picture and sound start at zero, each for itself. What was
//! between them would be lost, so the one that starts later is held back by as
//! much: see [`hold`](crate::hold). Nothing is cut off.
//!
//! Only the start of a stream is read, and no more than [`MOST_READ`] of it.

use std::{
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

use allmedia_media::Container;
use tracing::{debug, warn};

use crate::{
    pieces::Pieces,
    plan::Ready,
    timeline::{Inner, MOST_HEAD, after_dates, boxes, damaged, header, number, own_duration},
};

/// So many ticks are a second.
const SECOND: i64 = 90_000;

/// Where the clock starts anew.
const ROUND: i64 = 1 << 33;

/// Picture and sound that are further apart than this are not on one clock,
/// whatever they say: a minute.
const FAR: i64 = 60 * SECOND;

/// How much of a transport stream is looked through for its first picture.
const MOST_READ: u64 = 16 * 1024 * 1024;

const PACKET: usize = 188;
const SYNC: u8 = 0x47;

/// After so many pictures none is shown before them any more: the codecs hold
/// back sixteen at most.
const REORDERED: usize = 32;

/// A time on the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Moment(i64);

impl Moment {
    /// The clock has 33 bits, and more are left out.
    pub(crate) fn of(ticks: u64) -> Self {
        Self((ticks % ROUND as u64) as i64)
    }

    pub(crate) fn earlier_by(self, ticks: i64) -> Self {
        Self((self.0 - ticks % ROUND).rem_euclid(ROUND))
    }

    /// How many ticks this is after `other`, the shorter way round.
    pub(crate) fn since(self, other: Self) -> i64 {
        let after = (self.0 - other.0).rem_euclid(ROUND);
        if after > ROUND / 2 {
            after - ROUND
        } else {
            after
        }
    }

    fn earlier(self, other: Self) -> Self {
        if other.since(self) < 0 { other } else { self }
    }
}

/// Ticks in seconds, for words.
pub(crate) fn seconds(ticks: i64) -> f64 {
    ticks as f64 / SECOND as f64
}

/// A file that has to start later than it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Delay {
    pub(crate) path: PathBuf,
    /// By so many ticks.
    pub(crate) ticks: i64,
}

/// Which of the files that are made of `parts` on their way into a merge have
/// to be held back, for what is in them to be together as it was in the
/// stream. The picture is the first part, and `starts` says when sound without
/// a container begins. Blocks.
pub(crate) fn delays(parts: &[Ready], starts: &[Option<Moment>]) -> Vec<Delay> {
    let [Ready::Stream { pieces, .. }, sounds @ ..] = parts else {
        return Vec::new();
    };
    let is_raw = |part: &Ready| matches!(part, Ready::Raw { .. });
    // The pieces of a DASH stream are on another clock.
    if !pieces.periods.is_empty() || !sounds.iter().any(is_raw) {
        return Vec::new();
    }
    let Some(picture) = of_picture(pieces) else {
        debug!("the picture does not say when it starts");
        return Vec::new();
    };
    // What says nothing starts with the picture.
    let mut after = vec![0];
    after.extend(sounds.iter().zip(&starts[1..]).map(|(part, start)| {
        let start = start.filter(|_| is_raw(part));
        let after = start.map_or(0, |start| start.since(picture));
        if after.abs() > FAR {
            let seconds = seconds(after);
            warn!("the sound says that it starts {seconds:+.3} s from the picture; not believed");
            return 0;
        }
        after
    }));
    let first = after.iter().copied().min().unwrap_or(0);
    let held = parts.iter().zip(after).map(|(part, after)| {
        let (Ready::Stream { joined: path, .. }
        | Ready::Raw { joined: path, .. }
        | Ready::File { path, .. }) = part;
        Delay {
            path: path.clone(),
            ticks: after - first,
        }
    });
    held.filter(|delay| delay.ticks > 0).collect()
}

/// The moment that is the zero of a file which a media backend makes of these
/// pieces: when the first picture is shown, or the first sound in them is heard
/// if that is earlier. `None` when it can't be told.
fn of_picture(pieces: &Pieces) -> Option<Moment> {
    let found = match pieces.container? {
        Container::Ts => in_ts(&pieces.segments),
        Container::Mp4 => in_mp4(pieces),
        _ => return None,
    };
    // A media backend reads the pieces too, and has the words for what is
    // wrong with them.
    found.unwrap_or_else(|error| {
        debug!("the start of the picture can't be read: {error}");
        None
    })
}

/// What was seen of a transport stream.
#[derive(Debug, Default)]
struct Seen {
    /// The first picture of all.
    any: Option<Moment>,
    /// The first that is shown, once there was one that a player can start
    /// with, and how many came since.
    shown: Option<Moment>,
    count: usize,
    sound: Option<Moment>,
}

impl Seen {
    fn is_enough(&self) -> bool {
        self.count >= REORDERED
    }

    /// Takes a look at one packet.
    fn take(&mut self, packet: &[u8]) {
        let (has_start, control) = (packet[1] & 0x40 != 0, packet[3]);
        // Damaged, in the middle of something, or scrambled.
        if packet[1] & 0x80 != 0 || !has_start || control & 0xC0 != 0 || control & 0x10 == 0 {
            return;
        }
        let has_more = control & 0x20 != 0;
        let more = if has_more {
            1 + usize::from(packet[4])
        } else {
            0
        };
        // That a player can start here.
        let is_marked = has_more && packet[4] > 0 && packet[5] & 0x40 != 0;
        let Some(pes) = packet.get(4 + more..) else {
            return;
        };
        let Some((kind, time)) = pes_time(pes) else {
            return;
        };
        match kind {
            0xC0..=0xDF => {
                self.sound.get_or_insert(time);
            }
            0xE0..=0xEF => {
                self.any.get_or_insert(time);
                if self.shown.is_none() && !is_marked && !starts_with_key(pes) {
                    return;
                }
                let shown = self.shown.map_or(time, |shown| shown.earlier(time));
                self.shown = Some(shown);
                self.count += 1;
            }
            _ => {}
        }
    }
}

/// What a PES packet carries, and when that is shown.
fn pes_time(pes: &[u8]) -> Option<(u8, Moment)> {
    let [0, 0, 1, kind, _, _, _, flags, _, time @ ..] = pes else {
        return None;
    };
    let time = time.first_chunk::<5>()?.map(u64::from);
    let ticks = (time[0] >> 1 & 7) << 30
        | time[1] << 22
        | (time[2] >> 1) << 15
        | time[3] << 7
        | time[4] >> 1;
    (flags & 0x80 != 0).then(|| (*kind, Moment::of(ticks)))
}

/// Whether the picture in this packet is H.264 and brings its settings or is a
/// key picture. Not every writer marks those, as it should.
fn starts_with_key(pes: &[u8]) -> bool {
    let units = pes.windows(4).skip(9);
    let mut kinds = units.filter_map(|at| match at {
        [0, 0, 1, head] => Some(head & 0x1F),
        _ => None,
    });
    kinds.any(|kind| matches!(kind, 5 | 7))
}

fn in_ts(segments: &[PathBuf]) -> io::Result<Option<Moment>> {
    let mut seen = Seen::default();
    let mut left = MOST_READ;
    for path in segments {
        look_through(path, &mut left, &mut seen)?;
        // The first pictures are in one piece with the key picture.
        if left == 0 || seen.shown.is_some() {
            break;
        }
    }
    let Some(picture) = seen.shown.or(seen.any) else {
        return Ok(None);
    };
    let sound = seen.sound.filter(|sound| sound.since(picture).abs() <= FAR);
    Ok(Some(sound.map_or(picture, |sound| picture.earlier(sound))))
}

/// Reads the packets in a file, as far as `left` goes.
fn look_through(path: &Path, left: &mut u64, seen: &mut Seen) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut window = Vec::new();
    while *left > 0 && !seen.is_enough() {
        let block = (PACKET as u64 * 256).min(*left);
        let read = (&mut file).take(block).read_to_end(&mut window)?;
        *left -= read as u64;
        let mut at = 0;
        while let Some(packet) = window.get(at..at + PACKET) {
            // The next one shows that this is the start of one.
            let next = window.get(at + PACKET);
            if packet[0] == SYNC && next.is_none_or(|next| *next == SYNC) {
                seen.take(packet);
                at += PACKET;
            } else {
                at += 1;
            }
        }
        window.drain(..at);
        if read == 0 {
            break;
        }
    }
    Ok(())
}

/// What the description of an MP4 says of one of its tracks.
#[derive(Debug, Clone, Copy)]
struct Track {
    id: u64,
    timescale: i128,
    /// How much later it is shown than its times say, in the ticks of the
    /// stream.
    moved: i128,
    /// How long a sample lasts that doesn't say so.
    lasts: i128,
}

fn in_mp4(pieces: &Pieces) -> io::Result<Option<Moment>> {
    let mut tracks = Vec::new();
    for path in pieces.init.iter().chain(&pieces.segments) {
        let mut first = None;
        each_head(path, |kind, content| {
            match kind {
                b"moov" => tracks = read_tracks(content)?,
                _ => first = first_shown(content, &tracks)?,
            }
            Ok(first.is_none())
        })?;
        if let Some(first) = first {
            // What is before zero is not shown, and zero stays where it is.
            let ticks = u64::try_from(first.max(0) % i128::from(ROUND)).unwrap_or(0);
            return Ok(Some(Moment::of(ticks)));
        }
    }
    Ok(None)
}

/// Hands every `moov` and `moof` of a file to `take`, until that has enough.
fn each_head(
    path: &Path,
    mut take: impl FnMut(&[u8; 4], &[u8]) -> io::Result<bool>,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let mut at = 0;
    while at < end {
        let mut head = Vec::new();
        file.seek(SeekFrom::Start(at))?;
        (&mut file).take(16).read_to_end(&mut head)?;
        let (kind, skip, length) = header(&head, end - at).ok_or_else(damaged)?;
        if matches!(&kind, b"moov" | b"moof") {
            if length > MOST_HEAD {
                return Err(damaged());
            }
            let mut content = Vec::new();
            file.seek(SeekFrom::Start(at + skip))?;
            (&mut file).take(length - skip).read_to_end(&mut content)?;
            if !take(&kind, &content)? {
                break;
            }
        }
        at += length;
    }
    Ok(())
}

/// The content of the first box of this kind.
fn inside<'a>(data: &'a [u8], kind: &[u8; 4]) -> io::Result<Option<&'a [u8]>> {
    let all = boxes(data)?;
    Ok(all
        .iter()
        .find(|inner| inner.kind == *kind)
        .map(|inner| inner.content))
}

/// The pictures and the sound that are described in a `moov`.
fn read_tracks(moov: &[u8]) -> io::Result<Vec<Track>> {
    let movie = inside(moov, b"mvhd")?.and_then(after_dates).unwrap_or(0);
    let mut tracks = Vec::new();
    for Inner { kind, content, .. } in boxes(moov)? {
        if kind != *b"trak" {
            continue;
        }
        let Some(media) = inside(content, b"mdia")? else {
            continue;
        };
        let handler = inside(media, b"hdlr")?.and_then(|hdlr| hdlr.get(8..12));
        let id = inside(content, b"tkhd")?.and_then(after_dates);
        let timescale = inside(media, b"mdhd")?.and_then(after_dates);
        let (Some(b"vide" | b"soun"), Some(id), Some(timescale @ 1..)) = (handler, id, timescale)
        else {
            continue;
        };
        let list = match inside(content, b"edts")? {
            Some(edts) => inside(edts, b"elst")?,
            None => None,
        };
        let edits = list.map_or_else(Vec::new, edits);
        let waits = edits.iter().take_while(|edit| edit.from < 0);
        let waits: i128 = waits.map(|edit| i128::from(edit.lasts)).sum();
        let from = edits.iter().find(|edit| edit.from >= 0);
        let from = from.map_or(0, |edit| i128::from(edit.from));
        let in_ticks = |number: i128, scale: u32| {
            let scale = i128::from(scale.max(1));
            number * i128::from(SECOND) / scale
        };
        tracks.push(Track {
            id: id.into(),
            timescale: timescale.into(),
            moved: in_ticks(waits, movie) - in_ticks(from, timescale),
            lasts: 0,
        });
    }
    for usual in boxes(inside(moov, b"mvex")?.unwrap_or_default())? {
        let (id, lasts) = (
            number(usual.content, 4, false),
            number(usual.content, 12, false),
        );
        let track = tracks.iter_mut().find(|track| Some(track.id) == id);
        if let (b"trex", Some(track), Some(lasts)) = (&usual.kind, track, lasts) {
            track.lasts = lasts.into();
        }
    }
    Ok(tracks)
}

/// One entry of an edit list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Edit {
    pub(crate) lasts: u64,
    /// Which time of the track it begins with. Below zero nothing is shown.
    pub(crate) from: i64,
    pub(crate) rate: u32,
}

/// The entries of an `elst`, as far as they are there.
pub(crate) fn edits(elst: &[u8]) -> Vec<Edit> {
    let is_wide = elst.first() == Some(&1);
    let count = number(elst, 4, false).unwrap_or(0);
    let wide = if is_wide { 8 } else { 4 };
    let entries = elst.get(8..).unwrap_or_default();
    let entries = entries.chunks_exact(2 * wide + 4);
    let entry = |entry: &[u8]| {
        let from = number(entry, wide, is_wide)?;
        Some(Edit {
            lasts: number(entry, 0, is_wide)?,
            from: if is_wide {
                from as i64
            } else {
                i64::from(from as u32 as i32)
            },
            rate: number(entry, 2 * wide, false)? as u32,
        })
    };
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    entries.take(count).map_while(entry).collect()
}

/// When the first sample of a `moof` is shown, in ticks. `None` when nothing in
/// it says so.
fn first_shown(moof: &[u8], tracks: &[Track]) -> io::Result<Option<i128>> {
    let mut first: Option<i128> = None;
    for Inner { kind, content, .. } in boxes(moof)? {
        if kind != *b"traf" {
            continue;
        }
        let Some(head) = inside(content, b"tfhd")? else {
            continue;
        };
        let id = number(head, 4, false);
        let Some(track) = tracks.iter().find(|track| Some(track.id) == id) else {
            continue;
        };
        let time =
            inside(content, b"tfdt")?.and_then(|tfdt| number(tfdt, 4, tfdt.first() == Some(&1)));
        let lasts = own_duration(head).map_or(track.lasts, i128::from);
        let waits = inside(content, b"trun")?.and_then(|trun| wait(trun, lasts));
        let (Some(time), Some(waits)) = (time, waits) else {
            continue;
        };
        let ticks = (i128::from(time) + waits) * i128::from(SECOND) / track.timescale;
        let shown = ticks + track.moved;
        first = Some(first.map_or(shown, |first| first.min(shown)));
    }
    Ok(first)
}

/// How long after the time of its fragment the first sample of a `trun` is
/// shown, in ticks of the track. `lasts` is for a sample that doesn't say how
/// long it is.
fn wait(trun: &[u8], lasts: i128) -> Option<i128> {
    let flags = number(trun, 0, false)?;
    let count = usize::try_from(number(trun, 4, false)?).ok()?;
    if count == 0 {
        return None;
    }
    if flags & 0x800 == 0 {
        // Shown in the order they are decoded in.
        return Some(0);
    }
    let is_signed = trun.first() == Some(&1);
    let head = 8 + 4 * ((flags & 1) + (flags >> 2 & 1)) as usize;
    let numbers = (flags & 0xF00).count_ones() as usize;
    let all = trun.get(head..)?.chunks_exact(4 * numbers);
    let mut decoded = 0;
    let mut first: Option<i128> = None;
    for sample in all.take(count.min(REORDERED)) {
        // It is the last of them.
        let wait = number(sample, 4 * (numbers - 1), false)? as u32;
        let wait = if is_signed {
            i128::from(wait as i32)
        } else {
            i128::from(wait)
        };
        let shown = decoded + wait;
        first = Some(first.map_or(shown, |first| first.min(shown)));
        decoded += match flags & 0x100 {
            0 => lasts,
            _ => i128::from(number(sample, 0, false)?),
        };
    }
    first
}

#[cfg(test)]
mod tests {
    use allmedia_media::{AudioCodec, StreamDesc, VideoCodec};

    use super::*;
    use crate::pieces::Period;

    /// Files of `beside/` among the fixtures of the core, which are pieces of a
    /// picture.
    fn pieces(init: Option<&str>, segments: &[&str]) -> Pieces {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../allmedia-core/tests/fixtures/sound/beside");
        Pieces {
            init: init.map(|name| folder.join(name)),
            segments: segments.iter().map(|name| folder.join(name)).collect(),
            container: Some(match init {
                Some(_) => Container::Mp4,
                None => Container::Ts,
            }),
            ..Pieces::default()
        }
    }

    fn picture(pieces: Pieces) -> Ready {
        Ready::Stream {
            pieces,
            joined: "picture".into(),
            input: vec![StreamDesc::video(VideoCodec::H264)],
        }
    }

    fn raw(name: &str) -> Ready {
        Ready::Raw {
            path: "raw".into(),
            joined: name.into(),
            input: vec![StreamDesc::audio(AudioCodec::Aac)],
        }
    }

    #[test]
    fn the_clock_goes_round() {
        let last = (1 << 33) - 1;
        for (one, other, after) in [
            (10, 4, 6),
            (4, 10, -6),
            (3, last, 4),
            (last, 3, -4),
            // What is above the clock is left out.
            ((1 << 33) + 7, 5, 2),
            (u64::MAX, last, 0),
        ] {
            assert_eq!(Moment::of(one).since(Moment::of(other)), after);
        }
        assert_eq!(Moment::of(3).earlier_by(5), Moment::of(last - 1));
        assert_eq!(Moment::of(3).earlier_by(i64::MAX).0.signum(), 1);
    }

    #[test]
    fn a_picture_says_when_it_starts() {
        for (pieces, ticks) in [
            (pieces(None, &["h264-0.ts", "h264-1.ts"]), 1_026_000),
            (pieces(None, &["wraps-0.ts"]), (1 << 33) - 28_592),
            // A second and eight hundredths later in the middle.
            (pieces(None, &["h264-1.ts"]), 1_116_000),
            (pieces(Some("init.mp4"), &["h264-0.m4s"]), 900_000),
            (pieces(Some("init.mp4"), &["h264-2.m4s"]), 1_080_000),
        ] {
            assert_eq!(of_picture(&pieces), Some(Moment::of(ticks)), "{pieces:?}");
        }
        // Sound, a file that is not there, and no description of the track.
        for none in [
            pieces(None, &["1.aac"]),
            pieces(None, &["none.ts"]),
            pieces(None, &[]),
            Pieces {
                container: Some(Container::Mp4),
                ..pieces(None, &["h264-0.m4s", "h264-1.m4s"])
            },
            Pieces {
                container: None,
                ..pieces(None, &["h264-0.ts"])
            },
        ] {
            assert_eq!(of_picture(&none), None, "{none:?}");
        }
    }

    /// One packet of a transport stream.
    fn packet(start: bool, adaptation: &[u8], pes: &[u8]) -> Vec<u8> {
        let mut packet = vec![SYNC, u8::from(start) << 6, 1, 0x10];
        let space = PACKET - 4 - pes.len();
        if !adaptation.is_empty() {
            packet[3] |= 0x20;
            packet.push((space - 1) as u8);
            packet.extend(adaptation);
            packet.resize(PACKET - pes.len(), 0xFF);
        }
        packet.extend(pes);
        packet.resize(PACKET, 0);
        packet
    }

    /// The start of a PES packet that is shown at a time.
    fn pes(kind: u8, ticks: u64, payload: &[u8]) -> Vec<u8> {
        let time = [
            0x21 | (ticks >> 29) as u8 & 0x0E,
            (ticks >> 22) as u8,
            (ticks >> 14) as u8 | 1,
            (ticks >> 7) as u8,
            (ticks << 1) as u8 | 1,
        ];
        let head = [0, 0, 1, kind, 0, 0, 0x80, 0x80, 5];
        [&head[..], &time, payload].concat()
    }

    fn seen(packets: &[Vec<u8>]) -> Seen {
        let mut seen = Seen::default();
        packets.iter().for_each(|packet| seen.take(packet));
        seen
    }

    #[test]
    fn a_stream_begins_with_its_first_key_picture() {
        let after = |ticks| packet(true, &[], &pes(0xE0, ticks, &[0, 0, 1, 0x41]));
        let before = after(3000);
        let marked = packet(true, &[0x40], &pes(0xE0, 9000, &[0, 0, 1, 0x28]));
        let settings = packet(
            true,
            &[],
            &pes(0xE0, 9000, &[0, 0, 1, 9, 16, 0, 0, 1, 0x67]),
        );
        for key in [marked, settings] {
            let sound = packet(true, &[], &pes(0xC0, 5000, &[]));
            let seen = seen(&[before.clone(), key, sound, after(15_000), after(8500)]);
            assert_eq!(seen.any, Some(Moment::of(3000)));
            // One that is decoded after it is shown before.
            assert_eq!(seen.shown, Some(Moment::of(8500)));
            assert_eq!((seen.count, seen.sound), (3, Some(Moment::of(5000))));
        }
    }

    #[test]
    fn odd_packets_are_passed_over() {
        let good = packet(true, &[], &pes(0xE0, 9000, &[0, 0, 1, 0x65]));
        let changed = |at: usize, to: u8| {
            let mut packet = good.clone();
            packet[at] = to;
            packet
        };
        // An error, no start, scrambled, no payload, an adaptation longer than
        // the packet, no PES packet, and one without a time.
        let long = {
            let mut packet = changed(3, 0x30);
            packet[4] = 255;
            packet
        };
        for odd in [
            changed(1, 0xC0),
            changed(1, 0),
            changed(3, 0x90),
            changed(3, 0x20),
            long,
            changed(6, 2),
            changed(11, 0),
            vec![SYNC; PACKET],
            vec![0xFF; PACKET],
        ] {
            let seen = seen(&[odd]);
            assert_eq!((seen.any, seen.sound), (None, None));
        }
        assert!(seen(&[good]).shown.is_some());
    }

    #[test]
    fn who_starts_later_is_held_back() {
        let ticks = 1_026_000;
        let parts = [
            picture(pieces(None, &["h264-0.ts"])),
            raw("one"),
            raw("two"),
        ];
        let delays = |one: Option<i64>, two: Option<i64>| {
            let start = |after: i64| Moment::of((ticks + after) as u64);
            let starts = [None, one.map(start), two.map(start)];
            let delays = delays(&parts, &starts).into_iter();
            let named =
                delays.map(|delay| (delay.path.to_string_lossy().into_owned(), delay.ticks));
            named.collect::<Vec<_>>()
        };
        let delay = |name: &str, ticks| (name.to_owned(), ticks);
        assert_eq!(delays(Some(0), None), []);
        assert_eq!(delays(Some(45_000), Some(0)), [delay("one", 45_000)]);
        // The sound is first, and what says nothing keeps to the picture.
        assert_eq!(
            delays(Some(-1920), None),
            [delay("picture", 1920), delay("two", 1920)]
        );
        // Another clock.
        assert_eq!(delays(Some(FAR + 1), Some(90)), [delay("two", 90)]);
        assert_eq!(delays(Some(-FAR - 1), None), []);

        // Nothing is known of a picture of DASH, or of one that is a file.
        let mut of_dash = pieces(None, &["h264-0.ts"]);
        of_dash.periods = vec![Period {
            first: 0,
            start: None,
            shift: None,
            end: None,
        }];
        let file = Ready::File {
            path: "file".into(),
            input: Vec::new(),
        };
        for first in [picture(of_dash), file, picture(pieces(None, &["1.aac"]))] {
            let starts = [None, Some(Moment::of(5))];
            assert_eq!(super::delays(&[first, raw("one")], &starts), []);
        }
    }

    #[test]
    fn numbers_that_no_file_has_do_no_harm() {
        let whole = |kind: &[u8; 4], content: &[u8]| {
            let size = content.len() as u32 + 8;
            [&size.to_be_bytes()[..], kind, content].concat()
        };
        let track = Track {
            id: 1,
            timescale: 1,
            moved: i128::from(i64::MIN),
            lasts: i128::from(u32::MAX),
        };
        // The latest time there is, and a run that claims more than it has.
        let head = whole(b"tfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        let time = whole(b"tfdt", &[&[1, 0, 0, 0][..], &[0xFF; 8]].concat());
        let run = |bytes: &[u8]| whole(b"trun", bytes);
        let runs = [
            run(&[0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]),
            run(&[0, 0, 8, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
            run(&[1, 0, 8, 0, 0, 0, 0, 2, 0x80, 0, 0, 0]),
            run(&[0, 0, 8, 0, 0, 0, 0, 2]),
            run(&[0, 0, 0, 0, 0, 0, 0, 0]),
            run(&[0xFF]),
        ];
        for run in runs {
            let moof = whole(b"traf", &[&head[..], &time, &run].concat());
            let first = first_shown(&moof, &[track]).expect("boxes");
            assert!(first.is_none_or(|first| first > 0));
        }
        assert!(first_shown(&[0xFF; 9], &[track]).is_err());
        assert!(read_tracks(&[0, 0, 0, 2, 0, 0, 0, 0]).is_err());
        for short in [
            &b""[..],
            &[1, 0, 0],
            &[1, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 9],
        ] {
            assert_eq!(edits(short), []);
        }
    }
}
