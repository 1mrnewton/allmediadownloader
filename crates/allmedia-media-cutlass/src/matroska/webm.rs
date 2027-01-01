//! Reading WebM and Matroska: a file, or the pieces of a stream.
//!
//! The pieces of a stream are one description and then clusters. Each of them
//! is read as a file of its own, with the description in front. So it is
//! always known which piece a block came from, the clock is looked at where a
//! piece starts, and what one piece lacks does not spoil the next.

use std::{
    collections::VecDeque,
    fs::{self, File},
    path::{Path, PathBuf},
};

use allmedia_media::{
    AudioCodec, Codec, Container, MediaError, StreamDesc, StreamKind, VideoCodec,
};
use cutlass_codec::{Packet, StreamParams};
use cutlass_container::{Demux as _, OpenError, ReadError, bare_aac_config};
use cutlass_matroska::{
    MatroskaDemux,
    codec::opus_packet_samples,
    ebml::{self, Children},
    ids,
    meta::{Encoding, TrackEntry, TrackKind},
};

use super::{
    Block, Blocks, LATEST, NS, Opened, Track, damaged_times,
    disk::{Fault, Stitched, size},
    marks::{Mark, Marks, silence},
    names,
    outline::{Clusters, MAGIC, Outline, Trouble, walk},
    room::Elements,
    starts_again,
};
use crate::{
    clock::Clock,
    files::Watch,
    heads::Head,
    input::{self, Input, Stop, Take},
    job::Control,
    language,
};

/// Ticks per second of the times the clock is given. It takes lengths of up to
/// an hour in them.
const CLOCK: u32 = 1_000_000;

/// Nanoseconds in one of them.
const TICK: i64 = NS / CLOCK as i64;

/// How far back a picture may be shown that is stored after another. Encoders
/// put a few pictures between others; a step back that is longer than this is
/// a clock that starts again.
const LONGEST_REORDER: i64 = 5 * NS;

/// How far the picture goes on before a block of sound is no longer kept back
/// for the next. Cutlass's writer waits for it with 64 MB of the picture at
/// most, and puts it behind them if it comes later.
const LONGEST_WAIT: i64 = 3 * NS;

/// Samples of Opus per second, whatever it was made from.
const OPUS_RATE: u32 = 48_000;

/// How much of a piece is read to see when each of its tracks starts.
const LOOK_AHEAD: usize = 4 << 20;

/// What is said of a file that has another in the way it packs its media.
const MARK: &str = "ContentEncryption";

/// A track that is copied, and where it is.
struct Copied {
    /// The number it has in the input.
    number: u32,
    codec: Copyable,
    /// Samples per second of sound.
    rate: u32,
    /// What of its last block of sound in this piece is not to be heard, in
    /// samples, if that was found.
    padding: Option<u64>,
    /// How many of its packets were read of this piece.
    read: u64,
    /// The last of its blocks that several packets of Opus share, if their
    /// lengths had to be looked into.
    shared: Option<Mark>,
    /// How long a block lasts that does not say so itself, if that is stated.
    usual: Option<i64>,
    /// When the block that is shown last starts, on the input's clock.
    latest: Option<i64>,
    /// When the last block starts and how long it lasts.
    last: Option<(i64, i64)>,
    /// The last block of sound, kept back to see if there is another.
    held: Option<Held>,
    beside: Beside,
}

struct Held {
    block: Block,
    /// Which packet of its track in this piece it is. `None` when it is from a
    /// piece before, and has been cut.
    packet: Option<u64>,
}

impl Held {
    /// The block, when it is not the last of all. Opus says by its length what
    /// of it is not to be heard, and other sound can't.
    fn ready(self) -> Block {
        Block {
            padding: None,
            ..self.block
        }
    }
}

/// What a track's blocks have beside their media, each under a number: how
/// see-through a picture is, or its light in HDR10+.
///
/// WebM has no place to say in front that there is any, and Matroska takes it
/// that there is none unless it is said there. So it is seen in the blocks.
struct Beside {
    /// The highest number, as the input states it or as the blocks have it.
    most: u64,
    /// Whether 4 is the light of HDR10+ here, though the input does not say so.
    is_light_unsaid: bool,
    has_light: bool,
}

impl Beside {
    fn of(raw: &[u8], is_webm: bool, codec: Codec) -> Self {
        let parts = || Children::new(raw).flatten();
        let most = parts().find(|part| part.id == names::MAX_BLOCK_ADDITION_ID);
        let most = most.and_then(|most| ebml::uint(most.id, most.data).ok());
        let mut mappings = parts().filter(|part| part.id == names::BLOCK_ADDITION_MAPPING);
        Self {
            most: most.unwrap_or(0),
            is_light_unsaid: is_webm
                && codec == VideoCodec::Vp9.into()
                && !mappings.any(|part| names::maps(part.data, names::T35)),
            has_light: false,
        }
    }

    fn see(&mut self, packet: &Packet) {
        for addition in packet.additions() {
            self.most = self.most.max(addition.id);
            self.has_light |= addition.id == names::T35;
        }
    }

    /// What an MKV has to say of it.
    fn said(&self) -> Elements {
        let mut elements = Elements::new();
        if self.most > 0 {
            let most = self.most.to_be_bytes()[8 - ebml::uint_width(self.most)..].to_vec();
            elements.push((names::MAX_BLOCK_ADDITION_ID, most));
        }
        if self.has_light && self.is_light_unsaid {
            elements.push((names::BLOCK_ADDITION_MAPPING, names::t35()));
        }
        elements
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copyable {
    /// Pictures that may be stored in another order than they are shown in.
    Reordered,
    /// Pictures that are stored in the order they are shown in.
    InOrder,
    Opus,
    Sound,
}

impl Copyable {
    fn is_sound(self) -> bool {
        matches!(self, Copyable::Opus | Copyable::Sound)
    }
}

struct Piece<'a> {
    demux: MatroskaDemux<Stitched<'a>>,
    fault: Fault,
    /// The last clusters of the file.
    clusters: Clusters,
}

pub(super) struct Webm<'a> {
    paths: Vec<PathBuf>,
    len: u64,
    /// What goes before a piece that has no description of its own.
    start: Vec<u8>,
    /// The entries of the first piece, which those of the others have to be.
    entries: Vec<u8>,
    /// Whether a piece has to be the start of a file or of a cluster.
    in_pieces: bool,
    /// Where the first piece says that the stream ends, when that is not where
    /// the piece does.
    end: Option<u64>,
    /// The number of the piece that is read, and it.
    file: usize,
    piece: Option<Piece<'a>>,
    /// What its blocks say that the reader does not.
    marks: Option<Marks<'a>>,
    /// What was read of it to see when its tracks start.
    ahead: VecDeque<Timed>,
    /// A picture whose turn is after the sound that is still kept back.
    waiting: Option<Block>,
    tracks: Vec<Copied>,
    clock: Clock,
    out: Container,
    watch: &'a Watch<'a>,
}

/// A block with the time its input gives it.
struct Timed {
    track: usize,
    /// Which packet of its track in this piece it is.
    number: u64,
    packet: Packet,
    at: i64,
    lasts: Option<i64>,
}

/// What a file is, by how it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Start {
    /// A Matroska or WebM file.
    Whole,
    /// The clusters of one, without the description.
    Piece,
    /// An MP4 file, or a piece of one.
    Movie,
    Other,
}

/// Looks at how the file at `path` starts.
pub(super) fn kind(path: &Path) -> Result<Start, MediaError> {
    let head = first_bytes(path)?;
    Ok(if head.starts_with(&MAGIC) {
        Start::Whole
    } else if starts_an_element(&head) {
        Start::Piece
    } else if matches!(
        head.get(4..8),
        Some(
            b"ftyp" | b"styp" | b"moov" | b"moof" | b"sidx" | b"mdat" | b"free" | b"skip" | b"wide"
        )
    ) {
        Start::Movie
    } else {
        Start::Other
    })
}

/// Opens an input to copy it into a file of the kind `out`.
pub(super) fn open<'a>(
    input: &Input,
    out: Container,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    let mut paths = Vec::with_capacity(input.paths.len());
    let mut len = 0u64;
    for path in &input.paths {
        let size = File::open(path)
            .and_then(|file| file.metadata())
            .map_err(|error| MediaError::input(path, &error))?
            .len();
        // A piece may be empty. The first says what the stream is.
        if size > 0 || paths.is_empty() {
            paths.push(path.clone());
        }
        len = len.saturating_add(size);
    }
    let path = paths.first().cloned().unwrap_or_default();

    let in_pieces = input.paths.len() > 1;
    let (outline, first, clusters, said) = {
        let mut file = Stitched::open(Vec::new(), &path, watch.control)?;
        let len = file.len();
        let outline = Outline::read(&mut file, len);
        let outline = outline.map_err(|trouble| stopped(watch.control, trouble.of(&path)))?;
        let clusters = if in_pieces {
            Clusters::new()
        } else {
            let checked = outline.check(&mut file, len, None, watch.control);
            checked.map_err(|trouble| stopped(watch.control, trouble.of(&path)))?
        };
        let said = outline.said(&mut file, len, &clusters);
        let said = said.map_err(|trouble| stopped(watch.control, trouble.of(&path)))?;
        (outline, len, clusters, said)
    };
    let Some(described) = &outline.tracks else {
        return Err(if outline.has_media() {
            MediaError::unfit(
                &path,
                "the description of its media comes after the media, which can't be read yet",
                Vec::new(),
            )
        } else {
            MediaError::unreadable(&path, "it has no description of its media")
        }
        .into());
    };

    let mut webm = Webm {
        paths,
        len,
        start: outline.start(),
        entries: described.entries.clone(),
        in_pieces,
        end: outline.beyond(first).filter(|_| in_pieces),
        file: 0,
        piece: None,
        marks: None,
        ahead: VecDeque::new(),
        waiting: None,
        tracks: Vec::new(),
        clock: Clock::new([]),
        out,
        watch,
    };
    let piece = webm.open_piece(0, clusters)?;
    let container = match piece.demux.ebml_header().doc_type {
        cutlass_matroska::meta::DocType::Webm => Container::WebM,
        cutlass_matroska::meta::DocType::Matroska => Container::Mkv,
    };
    let descs = piece.demux.track_entries().iter();
    let holds: Vec<StreamDesc> = descs
        .filter_map(|entry| described_as(entry, container))
        .collect();
    let unfit = |reason: String| MediaError::unfit(&path, reason, holds.clone());

    let encrypted = Children::new(&webm.entries)
        .flatten()
        .any(|entry| entry.id == ids::TRACK_ENTRY && is_encrypted(entry.data));
    if encrypted {
        return Err(MediaError::protected(&path, MARK).into());
    }

    let mut tracks = Vec::new();
    let mut seen = [0usize; 2];
    for (entry, stream) in piece
        .demux
        .track_entries()
        .iter()
        .zip(piece.demux.streams())
    {
        let kind = match entry.kind {
            TrackKind::Video => StreamKind::Video,
            TrackKind::Audio => StreamKind::Audio,
            // Subtitles and the like are left behind.
            TrackKind::Other(_) => continue,
        };
        let nth = &mut seen[usize::from(kind == StreamKind::Audio)];
        let ordinal = *nth;
        *nth += 1;
        match input.take {
            Take::All => {}
            Take::FirstAudio if kind == StreamKind::Audio && ordinal == 0 => {}
            Take::FirstAudio => continue,
        }
        let (codec, copied) = copyable(entry, stream.params()).map_err(unfit)?;
        if !names::may_hold(out, codec) {
            let what = names::codec(codec);
            return Err(unfit(format!(
                "its {} is {what}, which {out} can't hold",
                names::kind(kind)
            ))
            .into());
        }
        let raw = Children::new(&webm.entries)
            .flatten()
            .find(|raw| raw.id == ids::TRACK_ENTRY && number(raw.data) == Some(entry.number));
        let raw = raw.map(|raw| raw.data).unwrap_or_default();
        let said = input::said_language(input, kind, ordinal);
        let (language, mut elements) = match said {
            Some(said) => {
                let elements = names::language(Some(&said), out);
                (Some(said), elements)
            }
            None => own_language(raw, out),
        };
        elements.extend(own_elements(raw, out));
        webm.tracks.push(Copied {
            number: stream.id().get(),
            codec: copied,
            rate: match copied {
                Copyable::Opus => OPUS_RATE,
                _ => stream.params().sample_rate().unwrap_or(0),
            },
            padding: None,
            read: 0,
            shared: None,
            usual: entry.default_duration.and_then(|ns| i64::try_from(ns).ok()),
            latest: None,
            last: None,
            held: None,
            beside: Beside::of(raw, container == Container::WebM, codec),
        });
        let mut wrote = StreamDesc::new(codec);
        wrote.language = language;
        tracks.push(Track {
            params: stream.params().clone(),
            elements,
            is_reordered: copied == Copyable::Reordered,
            wrote,
        });
    }
    input::check(input, tracks.iter().map(|track| track.wrote.kind()))
        .map_err(|reason| unfit(reason.into()))?;
    webm.clock = Clock::new(tracks.iter().map(|_| CLOCK));
    webm.enter(piece)?;
    Ok(Opened {
        blocks: Box::new(webm),
        tracks,
        said,
    })
}

fn stopped(control: &Control, error: MediaError) -> MediaError {
    if control.stopped() {
        MediaError::Cancelled
    } else {
        error
    }
}

impl Blocks for Webm<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Block>, Stop> {
        loop {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            if let Some(picture) = self.waiting.take() {
                let Some(sound) = self.left_behind(picture.order)? else {
                    return Ok(Some(picture));
                };
                self.waiting = Some(picture);
                return Ok(Some(sound));
            }
            let next = match self.ahead.pop_front() {
                Some(next) => Some(next),
                None => self.read()?,
            };
            if let Some(next) = next {
                self.watch.count(size(next.packet.bytes()));
                let packet = Some(next.number);
                let block = self.placed(next)?;
                let copied = &mut self.tracks[block.track];
                if !copied.codec.is_sound() {
                    self.waiting = Some(block);
                    continue;
                }
                match copied.followed_by(Held { block, packet }) {
                    Some(ready) => return Ok(Some(ready)),
                    None => continue,
                }
            }
            if self.piece.take().is_some() {
                self.cut()?;
            }
            if self.file + 1 >= self.paths.len() {
                return Ok(self.tracks.iter_mut().find_map(Copied::last_of_all));
            }
            self.file += 1;
            let piece = self.open_piece(self.file, Clusters::new())?;
            self.enter(piece)?;
        }
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn path(&self) -> &Path {
        let last = self.paths.last().map_or(Path::new(""), PathBuf::as_path);
        self.paths.get(self.file).map_or(last, PathBuf::as_path)
    }

    fn found(&self) -> Vec<Elements> {
        let tracks = self.tracks.iter().filter(|_| self.out == Container::Mkv);
        tracks.map(|track| track.beside.said()).collect()
    }
}

impl<'a> Webm<'a> {
    /// Opens a file of the input. The last clusters of one that is not a piece
    /// are known.
    fn open_piece(&self, file: usize, mut clusters: Clusters) -> Result<Piece<'a>, MediaError> {
        let control = self.watch.control;
        let path = &self.paths[file];
        let mut front = Vec::new();
        if self.in_pieces {
            let trouble = |trouble: Trouble| stopped(control, trouble.of(path));
            let head = first_bytes(path)?;
            let mut piece = Stitched::open(Vec::new(), path, control)?;
            let len = piece.len();
            if head.starts_with(&MAGIC) {
                let outline = Outline::read(&mut piece, len).map_err(trouble)?;
                let entries = outline.tracks.as_ref().map(|tracks| &tracks.entries);
                if entries != Some(&self.entries) {
                    return Err(MediaError::unfit(
                        path,
                        "it describes its media otherwise than the pieces before it, which can't be joined yet",
                        Vec::new(),
                    ));
                }
                let checked = outline.check(&mut piece, len, self.end, control);
                clusters = checked.map_err(trouble)?;
            } else if starts_an_element(&head) {
                clusters = walk(&mut piece, 0, None, len, control).map_err(trouble)?;
                front = self.start.clone();
            } else {
                return Err(MediaError::unreadable(
                    path,
                    "it is damaged: it does not start where a piece of a stream does",
                ));
            }
        }
        let reader = Stitched::open(front, path, control)?;
        let (len, fault) = (reader.len(), reader.fault());
        match MatroskaDemux::open(reader, len) {
            Ok(demux) => Ok(Piece {
                demux,
                fault,
                clusters,
            }),
            Err(error) => Err(misread(
                path,
                control,
                &fault,
                len,
                &Failure::of_open(&error),
            )),
        }
    }

    /// Goes on with the piece that was opened.
    fn enter(&mut self, piece: Piece<'a>) -> Result<(), Stop> {
        let control = self.watch.control;
        let path = &self.paths[self.file];
        let mut file = Stitched::open(Vec::new(), path, control)?;
        for track in &mut self.tracks {
            track.read = 0;
            track.padding = None;
            track.shared = None;
            if track.codec.is_sound() {
                let silent = silence(&mut file, &piece.clusters, track.number.into());
                let silent = silent.map_err(|trouble| stopped(control, trouble.of(path)))?;
                track.padding = silent.map(|silent| samples(silent, track.rate));
            }
        }
        let numbers = self.tracks.iter().map(|track| track.number.into());
        self.marks = Some(Marks::new(file, numbers));
        self.piece = Some(piece);
        self.look_ahead()
    }

    /// The block that a packet of this piece is from.
    fn mark(&mut self, track: usize, packet: u64) -> Result<Option<Mark>, MediaError> {
        let Some(marks) = &mut self.marks else {
            return Ok(None);
        };
        let path = &self.paths[self.file];
        let found = marks.find(track, packet);
        found.map_err(|trouble| stopped(self.watch.control, trouble.of(path)))
    }

    /// Takes off the last block of each sound what of it is not to be heard, at
    /// the end of a piece.
    fn cut(&mut self) -> Result<(), MediaError> {
        for track in 0..self.tracks.len() {
            let copied = &self.tracks[track];
            let packet = copied.held.as_ref().and_then(|held| held.packet);
            let padding = match (copied.padding, packet) {
                (Some(padding), _) => padding,
                (None, Some(packet)) => self.padding(track, packet)?,
                (None, None) => 0,
            };
            self.tracks[track].cut(padding);
        }
        Ok(())
    }

    /// A block of sound that is kept back though the picture is far beyond it,
    /// at `now`: the sound is over, or away for long.
    ///
    /// What of it is not to be heard is taken off as at the end, which Opus
    /// allows anywhere. Other sound has to stay for that until it is known to be
    /// the last of all.
    fn left_behind(&mut self, now: i64) -> Result<Option<Block>, MediaError> {
        for track in 0..self.tracks.len() {
            let Some(held) = &self.tracks[track].held else {
                continue;
            };
            if now.saturating_sub(held.block.order) <= LONGEST_WAIT {
                continue;
            }
            let padding = match held.packet {
                Some(packet) => self.padding(track, packet)?,
                None => held.block.padding.unwrap_or(0),
            };
            let copied = &mut self.tracks[track];
            if copied.codec == Copyable::Opus {
                copied.cut(padding);
            } else if padding > 0 {
                continue;
            }
            if let Some(held) = copied.held.take() {
                return Ok(Some(held.ready()));
            }
        }
        Ok(None)
    }

    /// What of the block with this packet is not to be heard, in samples.
    fn padding(&mut self, track: usize, packet: u64) -> Result<u64, MediaError> {
        let silent = self.mark(track, packet)?.map_or(0, |mark| mark.silent);
        Ok(samples(silent, self.tracks[track].rate))
    }

    /// Reads on until it is known when each track starts in this piece, and
    /// tells the clock.
    fn look_ahead(&mut self) -> Result<(), Stop> {
        let mut heads: Vec<Option<Head>> = self.tracks.iter().map(|_| None).collect();
        let mut bytes = 0;
        while heads.contains(&None) && bytes < LOOK_AHEAD {
            let Some(next) = self.read()? else { break };
            // A block of no size takes room as well.
            bytes += next.packet.bytes().len() + 256;
            heads[next.track].get_or_insert(Head::At(next.at.div_euclid(TICK)));
            self.ahead.push_back(next);
        }
        self.clock.enter(&heads);
        Ok(())
    }

    /// The next block of a track that is copied, or `None` at the end of the
    /// piece.
    fn read(&mut self) -> Result<Option<Timed>, Stop> {
        let Some(piece) = &mut self.piece else {
            return Ok(None);
        };
        let control = self.watch.control;
        loop {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            let packet = match piece.demux.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                Err(error) => {
                    let failure = Failure::of_read(&error);
                    let path = &self.paths[self.file];
                    return Err(misread(path, control, &piece.fault, self.len, &failure).into());
                }
            };
            let number = packet.stream();
            let Some(track) = self.tracks.iter().position(|track| track.number == number) else {
                continue;
            };
            let copied = &mut self.tracks[track];
            copied.beside.see(&packet);
            let number = copied.read;
            copied.read += 1;
            let is_known = copied.shared.is_some_and(|mark| mark.has(number));
            if !is_known && copied.codec == Copyable::Opus && is_odd(&packet) {
                let mark = self.mark(track, number)?;
                self.tracks[track].shared = mark.filter(|mark| mark.packets > 1);
            }
            let copied = &mut self.tracks[track];
            let path = &self.paths[self.file];
            return Ok(Some(copied.timed(track, number, packet, path)?));
        }
    }

    /// Puts a block on the output's clock.
    fn placed(&mut self, next: Timed) -> Result<Block, Stop> {
        let Timed {
            track,
            packet,
            at,
            lasts,
            ..
        } = next;
        let copied = &mut self.tracks[track];
        let latest = copied.latest.unwrap_or(at);
        // What is stored before another is decoded before it.
        let order = match copied.codec {
            Copyable::Reordered => at.max(latest),
            _ => at,
        };
        copied.latest = Some(latest.max(at));
        let guess = lasts
            .or(copied.last.map(|(_, lasts)| lasts))
            .unwrap_or(TICK);
        if lasts.is_none() {
            let since = copied
                .last
                .map_or(TICK, |(last, _)| at.saturating_sub(last));
            copied.last = Some((at, since.max(TICK)));
        }
        let duration = u32::try_from(guess.div_euclid(TICK)).unwrap_or(u32::MAX);
        let taken = self
            .clock
            .sample(track, order.div_euclid(TICK), at.div_euclid(TICK), duration)
            .ok()
            .filter(|_| at > latest - LONGEST_REORDER);
        let Some(taken) = taken else {
            return Err(starts_again(&self.paths[self.file]).into());
        };
        let off = taken.off.saturating_mul(TICK);
        let key = packet.keyframe();
        let additions = packet.additions().to_vec();
        Ok(Block {
            track,
            at: at.saturating_sub(off),
            order: order.saturating_sub(off),
            lasts,
            key,
            additions,
            bytes: packet.into_bytes(),
            padding: None,
        })
    }
}

impl Copied {
    /// When a block is shown and how long it lasts, in nanoseconds.
    ///
    /// A packet of Opus says how long it is, so a length that the container
    /// rounded is not used, unless it is one that leaves out some of the sound.
    /// Where packets share a block, the reader cuts its length into equal parts.
    /// But all of them are whole except the last, which has what is left.
    fn timed(
        &mut self,
        track: usize,
        number: u64,
        packet: Packet,
        path: &Path,
    ) -> Result<Timed, MediaError> {
        let scale = i128::from(packet.timescale().ticks_per_second().max(1));
        let exact = |ticks: i64| {
            let time = i128::from(ticks) * i128::from(NS) / scale;
            let time = i64::try_from(time).ok();
            time.filter(|time| (-LATEST..=LATEST).contains(time))
                .ok_or_else(|| damaged_times(path))
        };
        let time = packet.timestamp();
        let given = time.presentation().map(exact).transpose()?;
        let mut lasts = time.duration().map(exact).transpose()?;
        let whole = match self.codec {
            Copyable::Opus => opus_length(packet.bytes()),
            _ => None,
        };
        let shared = self.shared.filter(|mark| mark.has(number));
        let is_first = shared.is_none_or(|mark| mark.first == number);
        let at = match (given, self.last) {
            (Some(at), _) if is_first || whole.is_none() => at,
            // The later packets of a lace.
            (_, Some((last, lasted))) if self.codec == Copyable::Opus => last
                .checked_add(lasted)
                .filter(|at| *at <= LATEST)
                .ok_or_else(|| damaged_times(path))?,
            (Some(at), _) => at,
            (None, _) => {
                return Err(MediaError::unfit(
                    path,
                    "it does not say when some of its media is shown",
                    Vec::new(),
                ));
            }
        };
        let tick = tick(&packet);
        // The reader gives the usual length rounded to its ticks.
        if let (Some(stated), Some(usual)) = (lasts, self.usual)
            && (stated - usual).abs() < tick
        {
            lasts = Some(usual);
        }
        if let (Some(mark), Some(given), Some(part)) = (shared, given, lasts)
            && whole.is_some()
        {
            let is_last = number + 1 == mark.first + mark.packets;
            let left = given.saturating_add(part).saturating_sub(at);
            lasts = Some(left).filter(|left| is_last && *left > 0).or(whole);
        }
        if let Some(whole) = whole
            && lasts.is_none_or(|stated| (stated - whole).abs() < tick)
        {
            lasts = Some(whole);
        }
        if let Some(lasts) = lasts {
            self.last = Some((at, lasts));
        }
        Ok(Timed {
            track,
            number,
            packet,
            at,
            lasts,
        })
    }

    /// Takes off the block that is held what of it is not to be heard, so many
    /// samples, now that it is known to be the last of its piece.
    ///
    /// More than a block can have is damage, and players take no notice of it.
    fn cut(&mut self, padding: u64) {
        let Some(held) = self.held.as_mut() else {
            return;
        };
        // One from a piece before has been cut.
        let can_be = 1..=2 * u64::from(self.rate);
        if held.packet.take().is_none() || !can_be.contains(&padding) {
            return;
        }
        let block = &mut held.block;
        if self.codec == Copyable::Opus {
            let whole = opus_packet_samples(&block.bytes).map(u64::from);
            let Some(whole) = whole.filter(|whole| *whole >= padding) else {
                return;
            };
            block.lasts = Some(time(whole, self.rate) - time(padding, self.rate));
        }
        block.padding = Some(padding);
    }

    /// The block that is held, when another follows it.
    fn followed_by(&mut self, held: Held) -> Option<Block> {
        self.held.replace(held).map(Held::ready)
    }

    /// The block that is held, when it is the last of all.
    ///
    /// Of other sound than Opus Cutlass is told the whole length. Where nobody
    /// knows it, that is how far the block lies behind the one before it, and it
    /// is never less than what is taken off.
    fn last_of_all(&mut self) -> Option<Block> {
        let mut block = self.held.take()?.block;
        if let Some(padding) = block.padding
            && self.codec != Copyable::Opus
        {
            let lasts = block.lasts.or(self.last.map(|(_, lasts)| lasts));
            let least = time(padding, self.rate).saturating_add(1);
            block.lasts = Some(lasts.unwrap_or(0).max(least));
        }
        Some(block)
    }
}

/// How long a packet of Opus lasts by its own account, in nanoseconds.
fn opus_length(packet: &[u8]) -> Option<i64> {
    let samples = opus_packet_samples(packet)?;
    Some(time(samples.into(), OPUS_RATE))
}

/// What may be lost where a length is rounded: the unit of a packet's times,
/// and a millisecond at least.
fn tick(packet: &Packet) -> i64 {
    let scale = i64::from(packet.timescale().ticks_per_second().max(1));
    (NS / scale).max(NS / 1000)
}

/// Whether the length that is stated for a packet of Opus is not its own.
fn is_odd(packet: &Packet) -> bool {
    let scale = i128::from(packet.timescale().ticks_per_second().max(1));
    let stated = packet.timestamp().duration();
    let stated = stated.map(|ticks| i128::from(ticks) * i128::from(NS) / scale);
    let whole = opus_length(packet.bytes());
    stated.zip(whole).is_some_and(|(stated, whole)| {
        (stated - i128::from(whole)).abs() >= i128::from(tick(packet))
    })
}

/// How long so many samples last, in nanoseconds.
fn time(samples: u64, rate: u32) -> i64 {
    let time = u128::from(samples) * u128::from(NS.unsigned_abs());
    i64::try_from(time / u128::from(rate.max(1))).unwrap_or(i64::MAX)
}

/// How many samples last so many nanoseconds.
fn samples(time: u64, rate: u32) -> u64 {
    let second = u128::from(NS.unsigned_abs());
    let samples = (u128::from(time) * u128::from(rate) + second / 2) / second;
    u64::try_from(samples).unwrap_or(u64::MAX)
}

fn first_bytes(path: &Path) -> Result<Vec<u8>, MediaError> {
    use std::io::Read as _;
    let mut head = Vec::new();
    File::open(path)
        .and_then(|file| file.take(8).read_to_end(&mut head))
        .map_err(|error| MediaError::input(path, &error))?;
    Ok(head)
}

/// Whether one of the parts a segment is made of starts like this. The free
/// space of one looks like the size of a box, so it does not count here.
fn starts_an_element(head: &[u8]) -> bool {
    let part = ebml::read_id(head).map(|(id, _)| id);
    part.is_ok_and(|id| {
        matches!(
            id,
            ids::CLUSTER
                | ids::CUES
                | ids::CRC32
                | ids::SEEK_HEAD
                | ids::TAGS
                | ids::INFO
                | ids::TRACKS
                | ids::CHAPTERS
                | ids::ATTACHMENTS
        )
    })
}

/// The number of the track an entry describes.
fn number(entry: &[u8]) -> Option<u64> {
    let mut parts = Children::new(entry).flatten();
    let part = parts.find(|part| part.id == ids::TRACK_NUMBER)?;
    ebml::uint(part.id, part.data).ok()
}

/// Whether an entry says that the media of its track is encrypted, in
/// whatever else it may be packed.
fn is_encrypted(entry: &[u8]) -> bool {
    let inside = |data, id| {
        Children::new(data)
            .flatten()
            .filter(move |part| part.id == id)
    };
    inside(entry, ids::CONTENT_ENCODINGS)
        .flat_map(|all| inside(all.data, ids::CONTENT_ENCODING))
        .flat_map(|one| Children::new(one.data).flatten())
        .any(|part| match part.id {
            ids::CONTENT_ENCRYPTION => true,
            ids::CONTENT_ENCODING_TYPE => ebml::uint(part.id, part.data) == Ok(1),
            _ => false,
        })
}

fn codec_of(entry: &TrackEntry) -> Option<(Codec, Copyable)> {
    Some(match entry.codec_id.as_slice() {
        b"V_MPEG4/ISO/AVC" => (VideoCodec::H264.into(), Copyable::Reordered),
        b"V_MPEGH/ISO/HEVC" => (VideoCodec::Hevc.into(), Copyable::Reordered),
        // It has no name in the pipeline.
        b"V_VP8" => (Codec::Video(None), Copyable::InOrder),
        b"V_VP9" => (VideoCodec::Vp9.into(), Copyable::InOrder),
        b"V_AV1" => (VideoCodec::Av1.into(), Copyable::InOrder),
        b"A_AAC" => (AudioCodec::Aac.into(), Copyable::Sound),
        b"A_OPUS" => (AudioCodec::Opus.into(), Copyable::Opus),
        b"A_VORBIS" => (AudioCodec::Vorbis.into(), Copyable::Sound),
        _ => return None,
    })
}

/// The codec of a track that can be copied, or why it can't.
fn copyable(entry: &TrackEntry, params: &StreamParams) -> Result<(Codec, Copyable), String> {
    let what = match entry.kind {
        TrackKind::Video => "video",
        _ => "audio",
    };
    if let Encoding::Opaque(how) = entry.encoding {
        return Err(format!(
            "its {what} is packed ({how}), which can't be undone yet"
        ));
    }
    let id = String::from_utf8_lossy(&entry.codec_id).into_owned();
    let (codec, copied) = codec_of(entry)
        .ok_or_else(|| format!("its {what} is \"{id}\", which can't be copied yet"))?;
    let private = params.extradata();
    let needs_settings = !matches!(entry.codec_id.as_slice(), b"V_VP8" | b"V_VP9");
    if needs_settings && private.is_empty()
        || entry.codec_id == b"A_AAC" && bare_aac_config(private).is_err()
        || entry.codec_id == b"A_OPUS" && (private.len() < 19 || !private.starts_with(b"OpusHead"))
        || entry.private_encoded
    {
        return Err(format!(
            "its {what} (\"{id}\") comes without the settings a player needs to decode it"
        ));
    }
    let is_described = match entry.kind {
        TrackKind::Video => params.size().is_some(),
        _ => params.sample_rate().is_some() && params.channels().is_some(),
    };
    if !is_described {
        return Err(format!("the description of its {what} is not complete"));
    }
    Ok((codec, copied))
}

/// A track as the pipeline describes it, whether or not it can be copied.
/// `None` for one that is neither video nor audio.
fn described_as(entry: &TrackEntry, container: Container) -> Option<StreamDesc> {
    let known = codec_of(entry).map(|(codec, _)| codec);
    let desc = match (entry.kind, known) {
        (TrackKind::Other(_), _) => return None,
        (_, Some(codec)) => StreamDesc::new(codec),
        (TrackKind::Video, None) => StreamDesc::video(None),
        (TrackKind::Audio, None) => StreamDesc::audio(match entry.codec_id.as_slice() {
            b"A_MPEG/L3" => Some(AudioCodec::Mp3),
            b"A_FLAC" => Some(AudioCodec::Flac),
            _ => None,
        }),
    };
    Some(desc.in_container(container))
}

/// The language a track of the input states, and how the output states it.
///
/// A track that states none is said to be English by the format. It is left as
/// it is, and nothing is claimed for it.
fn own_language(raw: &[u8], out: Container) -> (Option<String>, Elements) {
    let find = |id| {
        let mut parts = Children::new(raw).flatten();
        let part = parts.find(|part| part.id == id)?;
        let text = std::str::from_utf8(ebml::text(part.data)).ok()?;
        Some(text.to_owned())
    };
    // The newer element counts where there are both.
    if let Some(tag) = find(ids::LANGUAGE_BCP47) {
        return (Some(tag.clone()), names::language(Some(&tag), out));
    }
    let Some(code) = find(ids::LANGUAGE) else {
        return (None, Vec::new());
    };
    let letters: Option<[u8; 3]> = code.as_bytes().try_into().ok();
    let tag = letters.and_then(language::tag);
    (tag, vec![(ids::LANGUAGE, code.into_bytes())])
}

/// What the output says of a track in the very words of the input.
fn own_elements(raw: &[u8], out: Container) -> Elements {
    let taken = |id| match id {
        ids::CODEC_PRIVATE | ids::CODEC_DELAY | ids::SEEK_PRE_ROLL | ids::VIDEO | ids::AUDIO => {
            true
        }
        names::BLOCK_ADDITION_MAPPING => out == Container::Mkv,
        _ => false,
    };
    let mut elements = Vec::new();
    for part in Children::new(raw).flatten().filter(|part| taken(part.id)) {
        let contents = match part.id {
            // Free space in it would only take up room.
            ids::VIDEO | ids::AUDIO => {
                let mut contents = Vec::new();
                for inner in Children::new(part.data).flatten() {
                    if !matches!(inner.id, ids::VOID | ids::CRC32) {
                        ebml::put_bytes(&mut contents, inner.id, inner.data);
                    }
                }
                contents
            }
            _ => part.data.to_vec(),
        };
        elements.push((part.id, contents));
    }
    elements
}

/// What Cutlass says of a failed read, whether it came at the start or later.
enum Failure {
    /// It is no Matroska file at all.
    Unknown,
    /// It has a version that is not read.
    Version,
    Short,
    /// Something is larger than it can be, or than the reader takes.
    Large {
        declared: u64,
        limit: u64,
    },
    Words(String),
}

impl Failure {
    fn of_open(error: &OpenError) -> Self {
        match error {
            OpenError::Unrecognized { .. } => Self::Unknown,
            OpenError::UnsupportedBrand { .. } => Self::Version,
            OpenError::Truncated { .. } => Self::Short,
            OpenError::HostileSize { declared, limit } => Self::Large {
                declared: *declared,
                limit: *limit,
            },
            other => Self::Words(other.to_string()),
        }
    }

    fn of_read(error: &ReadError) -> Self {
        match error {
            ReadError::Truncated { .. } | ReadError::ShortRead { .. } => Self::Short,
            ReadError::HostileSize { declared, limit } => Self::Large {
                declared: *declared,
                limit: *limit,
            },
            ReadError::Source { message } => Self::Words(message.clone()),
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
    let most = cutlass_container::Limits::standard().max_packet_bytes;
    let unfit = |reason: &str| MediaError::unfit(path, reason, Vec::new());
    match failure {
        Failure::Unknown => unfit("it is neither a Matroska nor a WebM file"),
        Failure::Version => unfit("it needs a newer reader of Matroska files"),
        Failure::Short => {
            let len = fs::metadata(path).map_or(len, |file| file.len());
            MediaError::unreadable(
                path,
                format!("it is cut short: it ends after {len} bytes, inside a part of it"),
            )
        }
        Failure::Large { declared, limit } if *limit >= most => unfit(&format!(
            "a part of it is larger than this reader takes ({declared} bytes)"
        )),
        Failure::Large { declared, .. } => MediaError::unreadable(
            path,
            format!("it is damaged: a size of {declared} bytes does not fit"),
        ),
        Failure::Words(words) => match words.split_once("unsupported matroska: ") {
            Some((_, what)) => unfit(&format!("it uses something that is not read: {what}")),
            None => {
                let what = words.rsplit("matroska: ").next().unwrap_or(words);
                MediaError::unreadable(path, format!("it is damaged: {what}"))
            }
        },
    }
}
