//! Streams of sound without a container: frames of AAC or MP3, and nothing
//! else. Their pieces are put end to end here, as a media backend reads such
//! sound from one file only, and that file is made an M4A or stays an MP3.
//!
//! Beside a picture that goes for AAC, the M4A of which a backend then merges.
//! An MP3 beside one is left to a backend that takes its pieces, as an MP4 is
//! no usual home for it.

mod index;
mod walk;

use std::{
    fs::File,
    io::{self, BufWriter, Read as _, Seek as _, SeekFrom, Write},
    path::{Path, PathBuf},
};

use allmedia_media::{AudioCodec, Container, MediaError, StreamDesc, StreamKind, VideoCodec};
use allmedia_stream::{Container as Found, Holds, PackedSegment};
use tracing::warn;

use self::walk::Walk;
use crate::{
    AssembleError, PartId, PartRole, SoundChange,
    plan::Ready,
    record::STREAM,
    start::{self, Moment},
};

/// A gap or an overlap between two pieces is odd from here on: half a second.
const ODD: i64 = 45_000;

/// So much is copied at a time.
const BLOCK: usize = 64 * 1024;

/// The codec of sound that is in no container, if `container` says that, and
/// what it is at home in.
fn packed(container: Option<Container>) -> Option<(AudioCodec, Container)> {
    Some(match container? {
        Container::Aac => (AudioCodec::Aac, Container::M4a),
        Container::Mp3 => (AudioCodec::Mp3, Container::Mp3),
        _ => return None,
    })
}

/// The container for a file of such sound that is saved by itself.
pub(crate) fn home(input: &[StreamDesc]) -> Option<Container> {
    match input {
        [only] if only.kind() == StreamKind::Audio => packed(only.container).map(|(_, home)| home),
        _ => None,
    }
}

/// The same by the [shape](crate::Part::shape) of a part, which is all that a
/// record has.
pub(crate) fn home_of_shape(shape: &str) -> Option<Container> {
    let sound = shape.strip_prefix(STREAM)?.trim_start();
    let all = [Container::Aac, Container::Mp3].map(|raw| packed(Some(raw)).map(|is| (raw, is)));
    all.into_iter().flatten().find_map(|(raw, (codec, home))| {
        let one = StreamDesc::audio(codec).in_container(raw);
        (one.to_string() == sound).then_some(home)
    })
}

/// Puts the part right once its pieces turned out to be such sound: they tell
/// the codec, and that there is no picture. One that was said to be there
/// stays, unless that was only `guessed`.
pub(crate) fn as_found(part: &mut Ready, guessed: bool) {
    let Ready::Stream { pieces, input, .. } = part else {
        return;
    };
    let Some((codec, _)) = packed(pieces.container) else {
        // Something else after all, whatever its name was.
        if let Some(found) = pieces.container
            && home(input).is_some()
        {
            if guessed {
                // Then it may have a picture too, as nearly all have it. What
                // is really there is what a backend finds.
                let ordinary = StreamDesc::video(VideoCodec::H264);
                input[0].codec = AudioCodec::Aac.into();
                input.insert(0, ordinary);
            }
            for stream in input {
                stream.container = Some(found);
            }
        }
        return;
    };
    let is_sound = |stream: &StreamDesc| stream.kind() == StreamKind::Audio;
    if guessed || input.iter().all(is_sound) {
        let said = input.iter().find(|stream| is_sound(stream));
        let mut sound = StreamDesc::audio(codec);
        sound.container = pieces.container;
        sound.language = said.and_then(|said| said.language.clone());
        *input = vec![sound];
    } else {
        // Nobody knows then what it is, and a backend has to look.
        pieces.container = None;
    }
}

/// What joining the pieces told of the sound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Told {
    /// When it starts.
    pub(crate) start: Option<Moment>,
    /// An MP3 that is not the same to its end.
    pub(crate) change: Option<SoundChange>,
}

/// Makes one file of a part that is such sound. Other parts stay as they are.
/// `raw` is where it goes when it `is_alone` no more, but is made an M4A for a
/// merge. Blocks.
///
/// Every piece is looked at before, and one that is something else is the end:
/// a backend gets to see the joined file only, where it is a stretch of damage
/// at best, and it may well go unnoticed there.
pub(crate) fn join(
    part: &mut Ready,
    id: PartId,
    is_alone: bool,
    raw: PathBuf,
) -> Result<Told, AssembleError> {
    let Ready::Stream {
        pieces,
        joined,
        input,
    } = part
    else {
        return Ok(Told::default());
    };
    let (Some(said), None) = (pieces_of(input), &pieces.init) else {
        return Ok(Told::default());
    };
    if !is_alone && said != Found::Aac {
        return Ok(Told::default());
    }
    // Whatever it was taken for, its pieces are sound.
    let id = PartId {
        role: PartRole::Sound,
        ..id
    };
    let unusable = |cause| AssembleError::Finish {
        part: Some(id),
        cause: Box::new(cause),
    };
    let segments = &pieces.segments;
    let sound = look(segments, said).map_err(unusable)?;
    let into = if is_alone { &*joined } else { &raw };
    let (path, told) = match segments.as_slice() {
        // With all that it says of itself.
        [only] => {
            let told = match said {
                Found::Mp3 => {
                    follow(segments, &sound, said, &mut io::sink())
                        .map_err(|error| unusable(MediaError::input(only, &error)))?
                        .0
                }
                _ => Told {
                    start: sound[0].time.map(Moment::of),
                    change: None,
                },
            };
            (only.clone(), told)
        }
        segments => {
            let told = lay_end_to_end(segments, &sound, said, into).map_err(|error| {
                let _ = std::fs::remove_file(into);
                AssembleError::io(into, error)
            })?;
            (into.clone(), told)
        }
    };
    let input = input.clone();
    *part = if is_alone {
        Ready::File { path, input }
    } else {
        Ready::Raw {
            path,
            joined: joined.clone(),
            input,
        }
    };
    Ok(told)
}

/// Where the sound is in each of these pieces, all of which have to be `said`.
fn look(segments: &[PathBuf], said: Found) -> Result<Vec<PackedSegment>, MediaError> {
    let count = segments.len();
    let refused = |index: usize, why: String| {
        let path = &segments[index];
        MediaError::unreadable(path, format!("piece {} of {count} is {why}", index + 1))
    };
    let mut all = Vec::with_capacity(count);
    let (mut is_known, mut odd) = (false, None);
    for (index, path) in segments.iter().enumerate() {
        let read = File::open(path).and_then(|mut file| PackedSegment::read(&mut file));
        let segment = read.map_err(|error| MediaError::input(path, &error))?;
        match segment.holds {
            Holds::Media(found) if found == said => is_known = true,
            Holds::Media(found) => {
                let (found, said) = (name(found), name(said));
                let why = match is_known {
                    true => format!("{found}, and the ones before it are {said}"),
                    false => format!("{found}, not {said}"),
                };
                return Err(refused(index, why));
            }
            Holds::Foreign(what) => return Err(refused(index, what.to_owned())),
            Holds::CutInTag => return Err(refused(index, "cut off inside its tag".to_owned())),
            Holds::Protected => return Err(MediaError::protected(path, "SAMPLE-AES")),
            Holds::Nothing => {}
            _ => odd = odd.or(Some(index)),
        }
        // When none of them is known, their names may have been wrong about
        // the sound, and a backend may know better.
        if let Some(odd) = odd.filter(|_| is_known) {
            return Err(refused(odd, format!("not {}", name(said))));
        }
        all.push(segment);
    }
    if let (false, None, Some(first)) = (is_known, odd, segments.first()) {
        return Err(MediaError::unreadable(first, "there is no sound in it"));
    }
    Ok(all)
}

/// What the pieces have to be for a part that is such sound.
fn pieces_of(input: &[StreamDesc]) -> Option<Found> {
    match home(input)? {
        Container::Mp3 => Some(Found::Mp3),
        _ => Some(Found::Aac),
    }
}

fn name(found: Found) -> &'static str {
    match found {
        Found::MpegTs => "MPEG-TS",
        Found::FragmentedMp4 => "MP4",
        Found::WebM => "WebM",
        Found::Aac => "raw AAC",
        Found::Mp3 => "MP3",
        _ => "something else",
    }
}

/// Writes the sound of these pieces into one file. An MP3 gets a frame in
/// front that says how long all of it is.
fn lay_end_to_end(
    segments: &[PathBuf],
    sound: &[PackedSegment],
    kind: Found,
    into: &Path,
) -> io::Result<Told> {
    let mut out = BufWriter::new(File::create(into)?);
    let told = if kind == Found::Mp3 {
        // What that frame has to say is only known at the end.
        let (told, walk) = follow(segments, sound, kind, &mut io::sink())?;
        if let Some(index) = index::frame(&walk) {
            out.write_all(&index)?;
        }
        for (path, segment) in segments.iter().zip(sound) {
            read_sound(path, segment, |some| out.write_all(some))?;
        }
        told
    } else {
        follow(segments, sound, kind, &mut out)?.0
    };
    out.flush()?;
    Ok(told)
}

/// Goes through the sound of these pieces, and copies it to `out` on the way.
fn follow(
    segments: &[PathBuf],
    sound: &[PackedSegment],
    kind: Found,
    out: &mut dyn Write,
) -> io::Result<(Told, Walk)> {
    let mut walk = Walk::new(kind);
    let mut start: Option<Moment> = None;
    // How far the last piece was from where the ones before it end, and how
    // many were further from there, or nearer, than the one before.
    let (mut off, mut odd) = (0, 0);
    for (index, (path, segment)) in segments.iter().zip(sound).enumerate() {
        if segment.sound.is_empty() {
            continue;
        }
        if let Some(time) = segment.time.map(Moment::of) {
            let first = time.earlier_by(walk.ticks());
            let now = first.since(*start.get_or_insert(first));
            if (now - off).abs() > ODD {
                odd += 1;
                if odd == 1 {
                    let (piece, count) = (index + 1, segments.len());
                    let seconds = start::seconds(now - off);
                    warn!("the sound is {seconds:+.3} s off at piece {piece} of {count}");
                }
            }
            off = now;
        }
        read_sound(path, segment, |some| {
            walk.push(some);
            out.write_all(some)
        })?;
    }
    // One line will do for a stream that is full of it.
    if odd > 1 {
        warn!("the sound is off at {odd} pieces in all");
    }
    walk.end();
    // What an AAC changes is for a media backend to find.
    let change = walk.change().filter(|_| kind == Found::Mp3);
    Ok((Told { start, change }, walk))
}

/// Hands the sound in a piece to `take`, a block at a time.
fn read_sound(
    path: &Path,
    segment: &PackedSegment,
    mut take: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(segment.sound.start))?;
    let mut rest = file.take(segment.sound.end - segment.sound.start);
    let mut block = vec![0; BLOCK];
    loop {
        match rest.read(&mut block) {
            Ok(0) => return Ok(()),
            Ok(read) => take(&block[..read])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}
