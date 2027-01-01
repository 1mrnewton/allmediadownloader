//! Streams of sound without a container: frames of AAC or MP3, and nothing
//! else. Their pieces are put end to end here, as a media backend reads such
//! sound from one file only, and that file is made an M4A or stays an MP3.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write as _},
    path::{Path, PathBuf},
};

use allmedia_media::{AudioCodec, Container, StreamDesc, StreamKind};

use crate::plan::Ready;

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
pub(crate) fn join(part: &mut Ready) -> io::Result<()> {
    let Ready::Stream {
        pieces,
        joined,
        input,
    } = part
    else {
        return Ok(());
    };
    if home(input).is_none() || pieces.init.is_some() {
        return Ok(());
    }
    let path = match pieces.segments.as_slice() {
        // With all that it says of itself.
        [only] => only.clone(),
        segments => {
            lay_end_to_end(segments, joined)?;
            joined.clone()
        }
    };
    *part = Ready::File {
        path,
        input: input.clone(),
    };
    Ok(())
}

fn lay_end_to_end(segments: &[PathBuf], into: &Path) -> io::Result<()> {
    let mut out = File::create(into)?;
    for segment in segments {
        let mut segment = File::open(segment)?;
        let sound = allmedia_stream::sound_in(&mut segment)?;
        segment.seek(SeekFrom::Start(sound.start))?;
        io::copy(&mut segment.take(sound.end - sound.start), &mut out)?;
    }
    out.flush()
}
