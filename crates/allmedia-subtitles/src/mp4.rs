//! Subtitles in fragmented MP4: samples of WebVTT (`wvtt`) and of TTML
//! (`stpp`), as ISO/IEC 14496-30 puts them there. Only the boxes that lead to
//! the samples are read.

use crate::error::{At, Error, ErrorKind};
use crate::sink::{Found, LATEST, Sink};
use crate::webvtt;

/// What the initialization section says about the track: all that is needed to
/// read its pieces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mp4Track {
    format: Format,
    id: u32,
    /// How many units of time a second has. Never 0.
    timescale: u32,
    default_duration: u32,
    default_size: u32,
}

/// A box that is longer than what it is in: the file ends too early, or a size
/// is wrong. How much is missing cannot be told, so it is no single cue.
const CUT_OFF: ErrorKind = ErrorKind::InvalidMp4("a box is cut off");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    WebVtt,
    Ttml,
}

impl Mp4Track {
    /// Reads the initialization section: the file that `EXT-X-MAP` or
    /// `Initialization` leads to.
    ///
    /// # Errors
    ///
    /// When it is no MP4 file, or has no track of subtitles, or an encrypted
    /// one.
    pub fn read(section: &[u8]) -> Result<Self, Error> {
        let sink = Sink::new(&crate::Limits::default());
        let refuse = |at: usize, kind| sink.error(At::Byte(at), kind);
        let whole = Part {
            bytes: section,
            start: 0,
        };
        let movie = whole
            .find(b"moov")
            .ok_or_else(|| refuse(0, ErrorKind::InvalidMp4("it has no moov box")))?;
        // What the samples have in common may be in the part that is missing.
        if let Some(at) = movie.cut_off() {
            return Err(refuse(at, CUT_OFF));
        }
        let mut other = None;
        for (kind, track) in movie.boxes() {
            if &kind != b"trak" {
                continue;
            }
            let Some((format, id, timescale)) = track_header(track) else {
                continue;
            };
            let format = match &format {
                b"wvtt" => Format::WebVtt,
                b"stpp" => Format::Ttml,
                _ => {
                    other.get_or_insert((track.start, format));
                    continue;
                }
            };
            if timescale == 0 {
                let kind = ErrorKind::InvalidMp4("a second has no units of time");
                return Err(refuse(track.start, kind));
            }
            let (default_duration, default_size) = defaults(movie, id).unwrap_or_default();
            return Ok(Self {
                format,
                id,
                timescale,
                default_duration,
                default_size,
            });
        }
        Err(match other {
            Some((at, format)) if &format[..3] == b"enc" => refuse(at, ErrorKind::Encrypted),
            Some((at, format)) => refuse(at, ErrorKind::OtherTrack(format)),
            None => refuse(movie.start, ErrorKind::InvalidMp4("it has no track")),
        })
    }

    /// A track of WebVTT with the id 1.
    #[cfg(test)]
    pub(crate) fn made_up(timescale: u32, default_size: u32) -> Self {
        Self {
            format: Format::WebVtt,
            id: 1,
            timescale,
            default_duration: 1,
            default_size,
        }
    }

    pub(crate) fn format(&self) -> Format {
        self.format
    }

    /// The samples of a piece, with their times on the clock of the track.
    ///
    /// A sample that lies outside the piece, or later than any time, is left
    /// out. A piece with a box that is cut off is refused.
    pub(crate) fn samples<'a>(
        &self,
        piece: &'a [u8],
        sink: &mut Sink,
    ) -> Result<Vec<Sample<'a>>, Error> {
        let whole = Part {
            bytes: piece,
            start: 0,
        };
        let mut samples = Samples {
            track: self,
            piece,
            list: Vec::new(),
            bytes: 0,
            count: 0,
        };
        let mut seen = false;
        let mut time = 0;
        let mut boxes = whole.boxes();
        loop {
            let moof = boxes.start;
            let Some((kind, fragment)) = boxes.next() else {
                break;
            };
            sink.step(8);
            if &kind != b"moof" {
                continue;
            }
            seen = true;
            // Where the data is when the fragment does not say.
            let data = match boxes.clone().next() {
                Some((kind, data)) if &kind == b"mdat" => data.start,
                _ => piece.len(),
            };
            for (kind, run) in fragment.boxes() {
                if &kind == b"traf" {
                    samples.fragment(run, moof, data, &mut time, sink)?;
                }
            }
            if let Some(at) = fragment.cut_off() {
                return Err(sink.error(At::Byte(at), CUT_OFF));
            }
        }
        if !seen {
            let kind = ErrorKind::InvalidMp4("it has no moof box");
            return Err(sink.error(At::Byte(0), kind));
        }
        if let Some(at) = whole.cut_off() {
            return Err(sink.error(At::Byte(at), CUT_OFF));
        }
        Ok(samples.list)
    }
}

/// The kind of the first sample entry, the id and the units of time.
fn track_header(track: Part<'_>) -> Option<([u8; 4], u32, u32)> {
    let mut header = track.find(b"tkhd")?;
    let is_long = header.version()? == 1;
    header.skip(if is_long { 16 } else { 8 })?;
    let id = header.number()?;

    let media = track.find(b"mdia")?;
    let mut header = media.find(b"mdhd")?;
    let is_long = header.version()? == 1;
    header.skip(if is_long { 16 } else { 8 })?;
    let timescale = header.number()?;

    let mut entries = media.find(b"minf")?.find(b"stbl")?.find(b"stsd")?;
    entries.skip(12)?;
    let format = entries.bytes.get(..4)?.try_into().ok()?;
    Some((format, id, timescale))
}

/// The duration and the size that samples have when nothing else is said.
fn defaults(movie: Part<'_>, id: u32) -> Option<(u32, u32)> {
    let all = movie.find(b"mvex")?;
    all.boxes()
        .filter(|(kind, _)| kind == b"trex")
        .find_map(|(_, mut defaults)| {
            defaults.skip(4)?;
            if defaults.number()? != id {
                return None;
            }
            defaults.skip(4)?;
            Some((defaults.number()?, defaults.number()?))
        })
}

/// A sample, with its times in milliseconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample<'a> {
    pub(crate) start: i64,
    pub(crate) end: i64,
    pub(crate) data: &'a [u8],
    /// Where in the piece it is.
    pub(crate) at: usize,
}

struct Samples<'a, 't> {
    track: &'t Mp4Track,
    piece: &'a [u8],
    list: Vec<Sample<'a>>,
    /// How many bytes the samples have together. More than the piece has can
    /// only be when they overlap.
    bytes: usize,
    count: usize,
}

impl Samples<'_, '_> {
    /// Reads a `traf`. `time` is where the fragment before it ended.
    fn fragment(
        &mut self,
        fragment: Part<'_>,
        moof: usize,
        data: usize,
        time: &mut u64,
        sink: &mut Sink,
    ) -> Result<(), Error> {
        let damaged = |at: usize, sink: &Sink, reason| {
            Err(sink.error(At::Byte(at), ErrorKind::InvalidMp4(reason)))
        };
        let Some(header) = fragment.find(b"tfhd").and_then(FragmentHeader::read) else {
            return damaged(fragment.start, sink, "a fragment has no readable tfhd box");
        };
        if header.id != self.track.id {
            return Ok(());
        }
        if let Some(mut start) = fragment.find(b"tfdt") {
            let read = match start.version() {
                Some(1) => start.long_number(),
                Some(_) => start.number().map(u64::from),
                None => None,
            };
            let Some(read) = read else {
                return damaged(start.start, sink, "a tfdt box is cut off");
            };
            *time = read;
        }

        let base = header.base.unwrap_or(moof as u64);
        let mut next = data as u64;
        for (kind, run) in fragment.boxes() {
            if &kind != b"trun" {
                continue;
            }
            if self
                .run(run, &header, base, &mut next, time, sink)?
                .is_none()
            {
                return damaged(run.start, sink, "a trun box is cut off");
            }
        }
        if let Some(at) = fragment.cut_off() {
            return Err(sink.error(At::Byte(at), CUT_OFF));
        }
        Ok(())
    }

    /// Reads a `trun`. None when it is shorter than it says.
    fn run(
        &mut self,
        mut run: Part<'_>,
        header: &FragmentHeader,
        base: u64,
        next: &mut u64,
        time: &mut u64,
        sink: &mut Sink,
    ) -> Result<Option<()>, Error> {
        let at = run.start;
        let Some(flags) = run.number() else {
            return Ok(None);
        };
        let Some(count) = run.number() else {
            return Ok(None);
        };
        if flags & 0x1 != 0 {
            let Some(offset) = run.number() else {
                return Ok(None);
            };
            *next = base.saturating_add_signed(i64::from(offset.cast_signed()));
        }
        if flags & 0x4 != 0 && run.number().is_none() {
            return Ok(None);
        }
        for _ in 0..count {
            let mut field = |flag, default| {
                if flags & flag == 0 {
                    Some(default)
                } else {
                    run.number()
                }
            };
            let duration = field(
                0x100,
                header.duration.unwrap_or(self.track.default_duration),
            );
            let size = field(0x200, header.size.unwrap_or(self.track.default_size));
            let _ = field(0x400, 0);
            let shift = field(0x800, 0);
            let (Some(duration), Some(size), Some(shift)) = (duration, size, shift) else {
                return Ok(None);
            };
            sink.step(16);
            // Neither can be true of samples that are really there, and both
            // could turn a few bytes into endless work.
            self.count += 1;
            self.bytes = self.bytes.saturating_add(size as usize);
            if self.count > self.piece.len() || self.bytes > self.piece.len() {
                let kind = ErrorKind::InvalidMp4("its samples are larger than itself");
                return Err(sink.error(At::Byte(at), kind));
            }

            let start = time.saturating_add_signed(i64::from(shift.cast_signed()));
            let end = start.saturating_add(u64::from(duration));
            *time = time.saturating_add(u64::from(duration));
            let from = *next;
            *next = next.saturating_add(u64::from(size));
            if size == 0 {
                continue;
            }
            let place = usize::try_from(from).unwrap_or(usize::MAX);
            let data = place
                .checked_add(size as usize)
                .and_then(|to| self.piece.get(place..to));
            match (data, self.millis(start), self.millis(end)) {
                (Some(data), Some(start), Some(end)) => self.list.push(Sample {
                    start,
                    end,
                    data,
                    at: place,
                }),
                _ => sink.leave_out(At::Byte(at)),
            }
        }
        Ok(Some(()))
    }

    fn millis(&self, time: u64) -> Option<i64> {
        let scale = u128::from(self.track.timescale);
        let millis = (u128::from(time) * 1000 + scale / 2) / scale;
        i64::try_from(millis).ok().filter(|time| *time <= LATEST)
    }
}

/// What a `tfhd` says about all samples of a fragment.
struct FragmentHeader {
    id: u32,
    base: Option<u64>,
    duration: Option<u32>,
    size: Option<u32>,
}

impl FragmentHeader {
    fn read(mut header: Part<'_>) -> Option<Self> {
        let flags = header.number()?;
        let id = header.number()?;
        let base = if flags & 0x1 != 0 {
            Some(header.long_number()?)
        } else {
            None
        };
        if flags & 0x2 != 0 {
            header.number()?;
        }
        let mut field = |flag| {
            if flags & flag != 0 {
                header.number().map(Some)
            } else {
                Some(None)
            }
        };
        Some(Self {
            id,
            base,
            duration: field(0x8)?,
            size: field(0x10)?,
        })
    }
}

/// Reads the cues in a sample of `wvtt`. The sample says when they are shown.
pub(crate) fn read_webvtt(sample: &Sample<'_>, sink: &mut Sink) -> Result<(), Error> {
    let whole = Part {
        bytes: sample.data,
        start: sample.at,
    };
    for (kind, cue) in whole.boxes() {
        sink.step(8);
        // `vtte` says that there is nothing, `vtta` holds comments.
        if &kind != b"vttc" {
            continue;
        }
        let Some(words) = cue.find(b"payl") else {
            // Without words there is nothing to show, unless they are what is
            // cut off.
            if let Some(at) = cue.cut_off() {
                sink.leave_out(At::Byte(at));
            }
            continue;
        };
        let at = At::Byte(words.start);
        sink.check_length(words.bytes.len(), at)?;
        let words = String::from_utf8_lossy(words.bytes);
        let text = webvtt::cue_text(&words, at, sink)?;
        let cue = Found {
            start: None,
            end: None,
            text,
        };
        sink.add(cue, at)?;
    }
    if let Some(at) = whole.cut_off() {
        sink.leave_out(At::Byte(at));
    }
    Ok(())
}

/// A part of a file, and where it is there.
#[derive(Debug, Clone, Copy)]
struct Part<'a> {
    bytes: &'a [u8],
    start: usize,
}

impl<'a> Part<'a> {
    fn boxes(self) -> Boxes<'a> {
        Boxes {
            rest: self.bytes,
            start: self.start,
        }
    }

    fn find(self, wanted: &[u8; 4]) -> Option<Part<'a>> {
        self.boxes()
            .find(|(kind, _)| kind == wanted)
            .map(|(_, content)| content)
    }

    /// Where the first box begins that does not fit, if there is one.
    fn cut_off(self) -> Option<usize> {
        let mut boxes = self.boxes();
        boxes.by_ref().for_each(drop);
        (!boxes.rest.is_empty()).then_some(boxes.start)
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        self.bytes = self.bytes.get(count..)?;
        self.start += count;
        Some(())
    }

    fn number(&mut self) -> Option<u32> {
        let bytes = self.bytes.first_chunk()?;
        let number = u32::from_be_bytes(*bytes);
        self.skip(4)?;
        Some(number)
    }

    fn long_number(&mut self) -> Option<u64> {
        let bytes = self.bytes.first_chunk()?;
        let number = u64::from_be_bytes(*bytes);
        self.skip(8)?;
        Some(number)
    }

    /// Takes the version and the flags, and gives the version.
    fn version(&mut self) -> Option<u32> {
        self.number().map(|number| number >> 24)
    }
}

/// The boxes in a part: their kinds and what is in them. Ends at the first
/// that does not fit, and `rest` is then not empty.
#[derive(Debug, Clone)]
struct Boxes<'a> {
    rest: &'a [u8],
    start: usize,
}

impl<'a> Iterator for Boxes<'a> {
    type Item = ([u8; 4], Part<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let size = u32::from_be_bytes(*self.rest.first_chunk()?);
        let kind = self.rest.get(4..8)?.try_into().ok()?;
        let (header, size) = match size {
            // To the end of the file.
            0 => (8, self.rest.len()),
            1 => {
                let size = u64::from_be_bytes(*self.rest.get(8..)?.first_chunk()?);
                (16, usize::try_from(size).ok()?)
            }
            size => (8, size as usize),
        };
        let content = Part {
            bytes: self.rest.get(header..size)?,
            start: self.start + header,
        };
        self.rest = &self.rest[size..];
        self.start += size;
        Some((kind, content))
    }
}
