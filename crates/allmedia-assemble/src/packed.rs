//! Streams of sound without a container: frames of AAC or MP3, and nothing
//! else. Their pieces are put end to end here, as a media backend reads such
//! sound from one file only, and that file is made an M4A or stays an MP3.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write as _},
    path::{Path, PathBuf},
};

use allmedia_media::{AudioCodec, Container, MediaError, StreamDesc, StreamKind};
use allmedia_stream::{Container as Found, Holds, PackedSegment};

use crate::{AssembleError, PartId, PartRole, plan::Ready, record::STREAM};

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
pub(crate) fn is_shape_of_it(shape: &str) -> bool {
    let sound = [
        (AudioCodec::Aac, Container::Aac),
        (AudioCodec::Mp3, Container::Mp3),
    ];
    let shapes = sound.map(|(codec, of)| StreamDesc::audio(codec).in_container(of));
    let sound = shape.strip_prefix(STREAM).map(str::trim_start);
    sound.is_some_and(|sound| shapes.iter().any(|one| one.to_string() == sound))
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
            input[0].container = Some(found);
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

/// Makes one file of a part that is such sound. Other parts stay as they are.
/// Blocks.
///
/// Every piece is looked at before, and one that is something else is the end:
/// a backend gets to see the joined file only, where it is a stretch of damage
/// at best, and it may well go unnoticed there.
pub(crate) fn join(part: &mut Ready, id: PartId) -> Result<(), AssembleError> {
    let Ready::Stream {
        pieces,
        joined,
        input,
    } = part
    else {
        return Ok(());
    };
    let (Some(said), None) = (pieces_of(input), &pieces.init) else {
        return Ok(());
    };
    // Whatever it was taken for, its pieces are sound.
    let id = PartId {
        role: PartRole::Sound,
        ..id
    };
    let unusable = |cause| AssembleError::Finish {
        part: Some(id),
        cause: Box::new(cause),
    };
    let sound = look(&pieces.segments, said).map_err(unusable)?;
    let path = match pieces.segments.as_slice() {
        // With all that it says of itself.
        [only] => only.clone(),
        segments => {
            lay_end_to_end(segments, &sound, joined).map_err(|error| {
                let _ = std::fs::remove_file(&*joined);
                AssembleError::io(joined, error)
            })?;
            joined.clone()
        }
    };
    *part = Ready::File {
        path,
        input: input.clone(),
    };
    Ok(())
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

fn lay_end_to_end(segments: &[PathBuf], sound: &[PackedSegment], into: &Path) -> io::Result<()> {
    let mut out = File::create(into)?;
    for (segment, PackedSegment { sound, .. }) in segments.iter().zip(sound) {
        let mut segment = File::open(segment)?;
        segment.seek(SeekFrom::Start(sound.start))?;
        io::copy(&mut segment.take(sound.end - sound.start), &mut out)?;
    }
    out.flush()
}
