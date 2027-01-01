//! Reading MPEG transport streams: the pieces of many HLS streams, and single
//! `.ts` files.
//!
//! The parts, from the bytes up:
//!
//! - [`packets`] finds the packets in every file.
//! - [`tables`] says which of them carry the picture and the sound.
//! - [`lane`] puts the packets of one of the two together, and notices when
//!   one is missing or scrambled.
//! - [`times`] says when each of its PES packets is, and which times are
//!   wrong.
//! - [`picture`], [`sets`] and [`sound`] make of that what an MP4 takes.
//! - [`stream`] has all of it work together and gives the copy the same
//!   samples it gets from an MP4 file.
//!
//! # What is Cutlass and what is not
//!
//! Cutlass reads the packets' headers, the tables with their checksums, the
//! PES packets and the start of every picture. Its own way to read a whole
//! transport stream (`TsDemux`) is not used, because it is made for one file
//! and not for pieces: it takes a counter that starts again in the next piece
//! for a loss and drops the picture before it, it keeps to the first table of
//! the program, and it reads the settings of the sound once and says nothing
//! when they change.
//!
//! # Damage
//!
//! A transport stream is made to be read on after a loss, and so it is here.
//! What is not whole is left out, and what comes after it keeps its time. Only
//! a file without a single packet is refused, because it is something else.

mod lane;
mod packets;
mod picture;
mod sets;
mod sound;
mod stream;
mod tables;
mod times;

use std::collections::BTreeSet;

use allmedia_media::{
    AudioCodec, Codec as Named, Container, MediaError, StreamDesc, StreamKind, VideoCodec,
};
use cutlass_isobmff::{CodecId, Packet, StreamParams, Timescale};
use cutlass_mpegts::{
    SYNC_BYTE, SYNC_RUN, TIMESCALE,
    packet::{self, find_grid},
    pes::pes_body,
    psi::{Elementary, Kind, Pmt},
};

pub(crate) use self::sets::{Codec, Place, without_filling};
use self::{
    lane::{Lane, Media},
    packets::{Event, Packets},
    picture::Picture,
    sound::Sound,
    stream::Stream,
    tables::Tables,
};
use crate::{
    files::Pieces,
    input::{self, Found, Input, Known, Opened, Stop, Take},
    job::Control,
    language,
    tags::Said,
};

/// The largest picture that is taken for one.
const LARGEST: usize = 32 * 1024 * 1024;

/// How many packets are read to find a program with something in it before
/// one that is listed first and stays empty is passed over: 16 MB.
const SEARCHED: usize = 16 * 1024 * 1024 / 188;

/// What the protection of samples is known by.
const ENCRYPTED: &str = "SAMPLE-AES";

/// A picture, or a frame of sound, as the output takes it.
#[derive(Debug)]
struct Frame {
    /// The number of the file it starts in.
    file: usize,
    packet: Packet,
}

/// Whether an input is a transport stream: what the operation says about it
/// counts, unless its first bytes say otherwise.
pub(crate) fn is_one(
    pieces: &mut Pieces<'_>,
    input: &Input,
    control: &Control,
) -> Result<bool, MediaError> {
    let first = (0..pieces.files())
        .map(|file| (file, pieces.range(file)))
        .find(|(_, range)| !range.is_empty());
    let said = input
        .streams
        .iter()
        .any(|stream| stream.container == Some(Container::Ts));
    let Some((file, range)) = first else {
        return Ok(said);
    };
    let len = usize::try_from(range.end - range.start).unwrap_or(usize::MAX);
    let mut head = vec![0; len.min(cutlass_mpegts::PROBE_BYTES)];
    pieces
        .peek(range.start, &mut head)
        .map_err(|error| crate::fault::read_failed(pieces, control, file, &error))?;
    let is_mp4 = matches!(
        head.get(4..8),
        Some(
            b"ftyp"
                | b"styp"
                | b"moov"
                | b"moof"
                | b"sidx"
                | b"mdat"
                | b"free"
                | b"skip"
                | b"emsg"
                | b"prft"
        )
    );
    let has_packets = head.first() == Some(&SYNC_BYTE)
        && find_grid(&head, 1, SYNC_RUN).is_some_and(|grid| grid.run >= SYNC_RUN);
    Ok(has_packets || (said && !is_mp4))
}

/// Opens an input that is a transport stream, or the pieces of one.
pub(crate) fn open<'a>(
    mut pieces: Pieces<'a>,
    input: &Input,
    take: Take,
    known: Known,
    control: &Control,
) -> Result<Opened<'a>, Stop> {
    let path = pieces.first_path().map(ToOwned::to_owned);
    let path = path.unwrap_or_default();
    let program = find_program(&mut pieces, control)?.ok_or_else(|| {
        MediaError::unreadable(
            &path,
            "it has no table that says which picture and sound it holds",
        )
    })?;
    let mut holds = Vec::new();
    for from in &program.streams {
        let Some(mut desc) = described(from) else {
            continue;
        };
        if from.kind == Kind::MpegAudio && is_mp3(&mut pieces, from.pid, control)? {
            desc.codec = AudioCodec::Mp3.into();
        }
        holds.push(desc);
    }
    let unfit = |reason: String| MediaError::unfit(&path, reason, holds.clone());
    let wanted: &[StreamKind] = match take {
        Take::All => &[StreamKind::Video, StreamKind::Audio],
        Take::FirstAudio => &[StreamKind::Audio],
    };
    if program.streams.iter().any(tables::is_encrypted) {
        return Err(MediaError::protected(&path, ENCRYPTED).into());
    }

    // The settings of the tracks come with the pictures and the sound, so
    // the start of the stream is read twice. A track that has to be there is
    // looked for in later tables too, when the first does not have it.
    let mut stream = Stream::new(pieces, false, program.program, Vec::new());
    stream.missing = wanted.to_vec();
    stream.late = wanted
        .iter()
        .filter_map(|kind| tables::first(&program, *kind).cloned())
        .collect();
    let mut chosen: Vec<Elementary> = Vec::new();
    let is_needed = |kind: &StreamKind| {
        known.late
            || (take == Take::FirstAudio)
            || input.streams.iter().any(|desc| desc.kind() == *kind)
    };
    loop {
        for from in std::mem::take(&mut stream.late) {
            stream.missing.retain(|kind| *kind != kind_of(&from));
            stream.lanes.push(first_lane(&from).map_err(&unfit)?);
            chosen.push(from);
        }
        let is_done = stream.lanes.iter().all(is_known) && !stream.missing.iter().any(is_needed);
        if is_done || !stream.read(control)? {
            break;
        }
        stream.lanes.iter_mut().for_each(Lane::clear);
    }
    // Of what is still missing nobody has said that it is there. Should it
    // turn up after all, the copy starts over.
    let missing = match known.late {
        true => Vec::new(),
        false => stream.missing,
    };

    let mut tracks = Vec::new();
    let mut lanes = Vec::new();
    let mut found: Vec<_> = stream.lanes.iter().zip(&chosen).collect();
    // The picture goes first.
    found.sort_by_key(|(lane, _)| !tables::is_picture(lane.kind));
    for (lane, from) in found {
        // A track that is listed and has nothing in it is left out.
        if !lane.heard {
            if let Some(mark) = lane.protection() {
                return Err(MediaError::protected(&path, mark).into());
            }
            continue;
        }
        let (mut params, wrote, media) = match &lane.media {
            Media::Picture(picture) => {
                let codec = codec(lane.kind).unwrap_or(Codec::H264);
                let description = picture.description().ok_or_else(|| {
                    unfit("its video comes without the settings a player needs to decode it".into())
                })?;
                if !picture.has_started() {
                    return Err(unfit(
                        "its video has no key picture, so there is none a player could start with"
                            .into(),
                    )
                    .into());
                }
                let (id, named) = match codec {
                    Codec::H264 => (CodecId::H264, VideoCodec::H264),
                    Codec::Hevc => (CodecId::Hevc, VideoCodec::Hevc),
                };
                let (width, height) = (description.width, description.height);
                let mut params = StreamParams::video(id, Timescale(TIMESCALE), width, height);
                params.sample_entry = codec.entry(known.place);
                params.extradata = description.record;
                let media = Media::Picture(Box::new(Picture::new(codec, known.place)));
                (params, Named::from(named), media)
            }
            Media::Sound(sound) => {
                let settings = sound.settings().ok_or_else(|| {
                    unfit("its audio is said to be AAC and has no frame of it".into())
                })?;
                let media = Media::Sound(Sound::new(Some(settings)));
                (settings.params(), Named::from(AudioCodec::Aac), media)
            }
        };
        params.language = from.language.unwrap_or(params.language);
        let mut wrote = StreamDesc::new(wrote);
        wrote.language =
            input::said_language(input, wrote.kind(), 0).or_else(|| language::tag(params.language));
        // The first table may not have it, and another stream in its packets.
        let same = |stream: &&Elementary| (stream.kind, stream.pid) == (from.kind, from.pid);
        let pid = program.streams.iter().find(same).map(|stream| stream.pid);
        lanes.push(Lane::new(media, lane.kind, pid));
        tracks.push(Found {
            params,
            edits: Vec::new(),
            gapless: None,
            look: None,
            wrote,
        });
    }
    let mut samples = Stream::new(stream.pieces, true, program.program, lanes);
    samples.missing = missing;
    Ok(Opened {
        samples: Box::new(samples),
        movie_timescale: TIMESCALE,
        tracks,
        holds,
        said: Said::default(),
    })
}

/// Whether the MPEG audio in the packets with this number is MP3. The tables
/// have one word for it and MP2, and a frame says of which layer it is.
fn is_mp3(pieces: &mut Pieces<'_>, pid: u16, control: &Control) -> Result<bool, MediaError> {
    let mut packets = Packets::new(false);
    let mut read = 0usize;
    while read < SEARCHED
        && let Some(event) = packets.next(pieces, control)?
    {
        if control.stopped() {
            return Err(MediaError::Cancelled);
        }
        let Event::Packet(bytes) = event else {
            continue;
        };
        read += 1;
        let Ok(parsed) = packet::parse(bytes) else {
            continue;
        };
        let header = parsed.header;
        if header.pid != pid || header.error || !header.start || header.scrambling != 0 {
            continue;
        }
        let payload = bytes.get(parsed.payload_at..).unwrap_or_default();
        // A frame starts with eleven ones, two bits for the version and two
        // for the layer, of which 01 is the third.
        if let Some([0xFF, second, ..]) = pes_body(payload)
            && second & 0xE0 == 0xE0
        {
            return Ok(second & 0b110 == 0b010);
        }
    }
    Ok(false)
}

/// A stream of a program as the pipeline describes it, whether or not it can
/// be copied. `None` for one that is neither picture nor sound.
fn described(stream: &Elementary) -> Option<StreamDesc> {
    let desc = if tables::is_picture(stream.kind) {
        StreamDesc::video(match stream.kind {
            Kind::H264 => Some(VideoCodec::H264),
            Kind::Hevc => Some(VideoCodec::Hevc),
            _ => None,
        })
    } else if tables::is_sound(stream.kind) {
        // MP2 and MP3 are listed as one: see `is_mp3`.
        StreamDesc::audio(match stream.kind {
            Kind::Adts | Kind::Latm => Some(AudioCodec::Aac),
            Kind::Opus => Some(AudioCodec::Opus),
            _ => None,
        })
    } else {
        return None;
    };
    Some(desc.in_container(Container::Ts))
}

/// Whether the settings of a track are known for certain.
fn is_known(lane: &Lane) -> bool {
    match &lane.media {
        Media::Picture(picture) => picture.has_started(),
        Media::Sound(sound) => sound.is_sure(),
    }
}

fn codec(kind: Kind) -> Option<Codec> {
    match kind {
        Kind::H264 => Some(Codec::H264),
        Kind::Hevc => Some(Codec::Hevc),
        _ => None,
    }
}

/// Reads until the first program is found that has a picture or sound.
fn find_program(pieces: &mut Pieces<'_>, control: &Control) -> Result<Option<Pmt>, MediaError> {
    let mut packets = Packets::new(false);
    let mut tables = Tables::default();
    let mut alive = BTreeSet::new();
    let mut read = 0usize;
    while let Some(event) = packets.next(pieces, control)? {
        if control.stopped() {
            return Err(MediaError::Cancelled);
        }
        let Event::Packet(bytes) = event else {
            continue;
        };
        read += 1;
        let Ok(parsed) = packet::parse(bytes) else {
            continue;
        };
        let header = parsed.header;
        if header.error || !header.payload {
            continue;
        }
        let payload = bytes.get(parsed.payload_at..).unwrap_or_default();
        let news = if tables.has(header.pid) {
            tables.take(header.pid, payload, header.start)
        } else {
            alive.insert(header.pid)
        };
        let late = read > SEARCHED;
        if (news || late)
            && let Some(table) = tables.first_alive(|pid| alive.contains(&pid), late)
        {
            return Ok(Some(table.clone()));
        }
    }
    let table = tables
        .first_alive(|pid| alive.contains(&pid), true)
        .or_else(|| tables.program(None));
    Ok(table.cloned())
}

/// A stream as it is read to learn its settings. Or why it can't be copied.
fn first_lane(stream: &Elementary) -> Result<Lane, String> {
    let media = match codec(stream.kind) {
        // The first settings are what is wanted here, whatever comes later.
        Some(codec) => Media::Picture(Box::new(Picture::new(codec, Place::Pictures))),
        None if tables::is_copied(stream.kind) => Media::Sound(Sound::new(None)),
        None => {
            let what = match kind_of(stream) {
                StreamKind::Video => "video",
                _ => "audio",
            };
            return Err(format!(
                "its {what} is {}, which can't be copied yet",
                tables::name(stream.kind)
            ));
        }
    };
    Ok(Lane::new(media, stream.kind, Some(stream.pid)))
}

fn kind_of(stream: &Elementary) -> StreamKind {
    match tables::is_picture(stream.kind) {
        true => StreamKind::Video,
        false => StreamKind::Audio,
    }
}
