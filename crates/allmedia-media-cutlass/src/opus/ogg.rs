//! Reading Opus out of an Ogg file.
//!
//! Ogg is made to be read on after a loss: every page has a number and a sum of
//! its own. Cutlass goes on behind what is spoiled and counts it. A copy that
//! says nothing of a hole would pass for a whole one, so a file with one is
//! refused here, and one that stops inside a page or a packet as well.
//!
//! A stream says on its last page that it is the last. Where none does, all that
//! is there is in order, and still some may be missing: it is left to another
//! backend to make of it what it can. So are files with several streams, one
//! beside the other or one after the other.

use std::{
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use allmedia_media::{AudioCodec, MediaError, StreamDesc, StreamKind};
use cutlass_codec::{CodecId, StreamCodec, StreamParams};
use cutlass_container::{Demux as _, OpenError, ReadError};
use cutlass_matroska::{
    ebml::{put_float, put_uint, uint_width},
    ids,
};
use cutlass_ogg::{
    MAX_PAGE_BYTES, OPUS_PREROLL, OPUS_RATE, OggDemux, OpusHead, packet_samples, page,
};

use super::titled;
use crate::{
    files::Watch,
    input::{self, Input, Stop},
    job::Control,
    matroska::{
        Block, Blocks, NS, Opened, Track, damaged_times,
        disk::{Fault, Stitched, size},
        names,
    },
};

struct Ogg<'a> {
    demux: OggDemux<Stitched<'a>>,
    fault: Fault,
    path: PathBuf,
    len: u64,
    watch: &'a Watch<'a>,
}

/// Opens an input that is an Ogg file, to copy its sound.
pub(crate) fn open<'a>(
    input: &Input,
    out: allmedia_media::Container,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    let control = watch.control;
    let path = input.paths.first().cloned().unwrap_or_default();
    let unfit = |reason: &str| MediaError::unfit(&path, reason, Vec::new());
    if input.paths.len() > 1 {
        return Err(unfit("its pieces are Ogg, which can't be joined yet").into());
    }
    let mut reader = Stitched::open(Vec::new(), &path, control)?;
    let (len, fault) = (reader.len(), reader.fault());
    let end = end(&mut reader, len);
    let demux = OggDemux::open(reader, len)
        .map_err(|error| misread(&path, control, &fault, len, &Failure::of_open(&error)))?;
    let end = end.map_err(|error| {
        let words = Failure::Words(error.to_string());
        misread(&path, control, &fault, len, &words)
    })?;
    if demux.chained() {
        return Err(unfit("it has several streams one after the other").into());
    }
    let [stream] = demux.streams() else {
        return Err(unfit("it has several streams beside each other").into());
    };
    let Some(info) = demux.opus(0) else {
        let reason = match stream.params().codec() {
            StreamCodec::Known(CodecId::Vorbis) => "its audio is Vorbis, not Opus",
            _ => "what it holds is not Opus",
        };
        return Err(unfit(reason).into());
    };
    match end {
        End::Said => {}
        End::Open => return Err(unfit("it does not say that it is over").into()),
        End::Cut => return Err(cut_short(&path, len).into()),
    }
    // Cutlass counts from the first page of sound that it finds.
    let mut front = Stitched::open(Vec::new(), &path, control)?;
    let fault = front.fault();
    let is_whole = follows_on(&mut front, demux.audio_start()).map_err(|error| {
        let words = Failure::Words(error.to_string());
        misread(&path, control, &fault, len, &words)
    })?;
    if !is_whole {
        return Err(spoiled(&path).into());
    }

    let language = input::said_language(input, StreamKind::Audio, 0);
    let mut elements = described(&info.head, stream.params());
    elements.extend(names::language(language.as_deref(), out));
    let mut wrote = StreamDesc::audio(AudioCodec::Opus);
    wrote.language = language;
    let said = titled::read(&info.tags.comments);
    let params = stream.params().clone();
    Ok(Opened {
        blocks: Box::new(Ogg {
            demux,
            fault,
            path,
            len,
            watch,
        }),
        tracks: vec![Track {
            params,
            elements,
            is_reordered: false,
            wrote,
        }],
        said,
    })
}

/// What a WebM says of such a track.
fn described(head: &OpusHead, params: &StreamParams) -> Vec<(u32, Vec<u8>)> {
    let number = |value: u64| value.to_be_bytes()[8 - uint_width(value)..].to_vec();
    let mut audio = Vec::new();
    put_float(&mut audio, ids::SAMPLING_FREQUENCY, f64::from(OPUS_RATE));
    put_uint(&mut audio, ids::CHANNELS, head.channels.into());
    vec![
        (ids::CODEC_PRIVATE, params.extradata().to_vec()),
        (
            ids::CODEC_DELAY,
            number(time(head.pre_skip.into()).unsigned_abs()),
        ),
        (
            ids::SEEK_PRE_ROLL,
            number(time(OPUS_PREROLL).unsigned_abs()),
        ),
        (ids::AUDIO, audio),
    ]
}

/// How long so many samples last, in nanoseconds.
fn time(samples: i64) -> i64 {
    let time = i128::from(samples) * i128::from(NS) / i128::from(OPUS_RATE);
    i64::try_from(time).unwrap_or(i64::MAX)
}

impl Blocks for Ogg<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Block>, Stop> {
        if control.stopped() {
            return Err(MediaError::Cancelled.into());
        }
        let read = self.demux.read_packet();
        let demux = &self.demux;
        let lost = demux.crc_failures()
            + demux.lost_pages()
            + demux.dropped_pieces()
            + demux.ignored_pages()
            + demux.skipped_bytes();
        let packet = match read {
            Err(error) => {
                let failure = Failure::of_read(&error);
                return Err(misread(&self.path, control, &self.fault, self.len, &failure).into());
            }
            Ok(_) if control.stopped() => return Err(MediaError::Cancelled.into()),
            Ok(_) if lost > 0 => {
                return Err(spoiled(&self.path).into());
            }
            Ok(None) => return Ok(None),
            Ok(Some(packet)) => packet,
        };
        self.watch.count(size(packet.bytes()));
        let times = packet.timestamp();
        let (at, lasts) = (times.presentation(), times.duration());
        let whole = packet_samples(packet.bytes()).map(i64::from);
        let (Some(at), Some(lasts), Some(whole)) = (at, lasts, whole) else {
            return Err(damaged_times(&self.path).into());
        };
        // Some hundred years.
        if !(-(1 << 47)..=1 << 47).contains(&at) {
            return Err(damaged_times(&self.path).into());
        }
        let at = time(at);
        let padding = whole.saturating_sub(lasts).max(0);
        Ok(Some(Block {
            track: 0,
            at,
            order: at,
            lasts: Some(time(whole) - time(padding)),
            key: true,
            additions: Vec::new(),
            bytes: packet.into_bytes(),
            padding: u64::try_from(padding).ok().filter(|padding| *padding > 0),
        }))
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

/// How a file stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Its last page says that it is the last.
    Said,
    /// Its last page is whole, and does not say so.
    Open,
    /// It stops inside a page or a packet.
    Cut,
}

/// Looks at the end of a file of `len` bytes, and goes back to its start.
fn end(file: &mut (impl Read + Seek), len: u64) -> io::Result<End> {
    // The last whole page is in here, whatever follows it.
    let most = 2 * size(&[0; MAX_PAGE_BYTES]);
    let from = len.saturating_sub(most);
    let mut last = Vec::new();
    file.seek(SeekFrom::Start(from))?;
    file.take(most).read_to_end(&mut last)?;
    file.rewind()?;
    Ok(end_of(&last))
}

fn end_of(last: &[u8]) -> End {
    let starts = (0..last.len())
        .rev()
        .filter(|at| last[*at..].starts_with(b"OggS"));
    let mut is_torn = false;
    for at in starts {
        let rest = &last[at..];
        let whole = page::parse_header(rest).and_then(|header| {
            let body = 27 + usize::from(header.segments);
            let lacing = rest.get(27..body)?;
            let size = body + lacing.iter().map(|size| usize::from(*size)).sum::<usize>();
            let page = rest.get(..size)?;
            page::verify(page, &header).then(|| (header, lacing.last() == Some(&255), size))
        });
        let Some((header, goes_on, size)) = whole else {
            is_torn = true;
            continue;
        };
        // A few bytes may be the start of a page that was to follow.
        let behind = &rest[size..];
        is_torn |= !behind.is_empty() && b"OggS".starts_with(&behind[..behind.len().min(4)]);
        return match header.flags & page::FLAG_EOS != 0 {
            true => End::Said,
            false if is_torn || goes_on => End::Cut,
            false => End::Open,
        };
    }
    End::Cut
}

/// Whether the pages of a file are numbered one after the other from its start
/// to the first page of sound, which is at `sound`.
fn follows_on(file: &mut (impl Read + Seek), sound: u64) -> io::Result<bool> {
    let (mut at, mut number) = (0, 0);
    while at <= sound {
        let mut head = [0; 27 + 255];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head[..27])?;
        let Some(header) = page::parse_header(&head).filter(|page| page.sequence == number) else {
            return Ok(false);
        };
        let lacing = &mut head[27..][..header.segments.into()];
        file.read_exact(lacing)?;
        let body: u64 = lacing.iter().map(|size| u64::from(*size)).sum();
        at += 27 + u64::from(header.segments) + body;
        number += 1;
    }
    Ok(true)
}

fn spoiled(path: &Path) -> MediaError {
    let reason = "it is damaged: a part of its sound is spoiled or missing";
    MediaError::unreadable(path, reason)
}

fn cut_short(path: &Path, len: u64) -> MediaError {
    MediaError::unreadable(
        path,
        format!("it is cut short: it ends after {len} bytes, inside a part of it"),
    )
}

/// What Cutlass says of a failed read.
enum Failure {
    Short,
    Large(u64),
    Words(String),
}

impl Failure {
    fn of_open(error: &OpenError) -> Self {
        match error {
            OpenError::Truncated { .. } => Self::Short,
            OpenError::HostileSize { declared, .. } => Self::Large(*declared),
            other => Self::Words(other.to_string()),
        }
    }

    fn of_read(error: &ReadError) -> Self {
        match error {
            ReadError::Truncated { .. } | ReadError::ShortRead { .. } => Self::Short,
            ReadError::HostileSize { declared, .. } => Self::Large(*declared),
            other => Self::Words(other.to_string()),
        }
    }
}

/// The error for a failure to read an input.
fn misread(
    path: &Path,
    control: &Control,
    fault: &Fault,
    len: u64,
    failure: &Failure,
) -> MediaError {
    if control.stopped() {
        return MediaError::Cancelled;
    }
    if let Some(error) = fault.take() {
        return MediaError::input(path, &error);
    }
    match failure {
        Failure::Short => cut_short(path, len),
        Failure::Large(declared) => {
            let reason =
                format!("a part of it is larger than this reader takes ({declared} bytes)");
            MediaError::unfit(path, reason, Vec::new())
        }
        Failure::Words(words) => MediaError::unreadable(path, format!("it is damaged: {words}")),
    }
}

#[cfg(test)]
mod tests {
    use cutlass_ogg::page::{FLAG_BOS, FLAG_EOS, encode, lacing_for};

    use super::*;

    fn whole(flags: u8, body: &[u8]) -> Vec<u8> {
        encode(flags, 960, 7, 3, &lacing_for(body.len()), body)
    }

    #[test]
    fn the_end_of_a_file_says_whether_it_is_one() {
        let first = whole(FLAG_BOS, b"head");
        let last = whole(FLAG_EOS, b"sound with OggS in it");
        let file = [&first[..], &last].concat();
        assert_eq!(end_of(&file), End::Said);
        // What some programs put behind it.
        assert_eq!(end_of(&[&file[..], b"TAG of 1999"].concat()), End::Said);
        assert_eq!(end_of(&first), End::Open);
        for cut in first.len() + 1..file.len() {
            assert_eq!(end_of(&file[..cut]), End::Cut, "{cut}");
        }
        // A page that is full, and its last packet goes on in the next.
        let goes_on = encode(0, -1, 7, 4, &[255; 255], &[1; 255 * 255]);
        assert_eq!(end_of(&goes_on), End::Cut);
        assert_eq!(end_of(b""), End::Cut);
    }
}
