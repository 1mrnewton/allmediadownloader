//! Room in the description of the output for what Cutlass does not write.
//!
//! Cutlass's writer states the codec of a track, its settings, its colours and
//! its size, and nothing else of it. The shape of the pixels, a picture that
//! is turned, where colours are sampled: none of it. A file's description
//! comes before its media, so nothing can be added to it once the media is
//! written, and what it has is written before the first block.
//!
//! So Cutlass is given settings to write that are longer than all there is to
//! say of the track together ([`told`]). When the file is whole, [`rewrite`]
//! puts the true description in the place of that one, and free space behind it.
//! Nothing after it moves, so the index stays right.

use std::io::{self, Read, Seek, SeekFrom, Write};

use cutlass_codec::{CodecId, StreamCodec, StreamParams};
use cutlass_matroska::{
    ebml::{Children, put_bytes, put_id, put_size_width, put_void, size_width},
    ids,
};

use super::{disk::size, outline::Outline};

/// Bytes that are left over, for settings that turn out longer when all
/// pictures have been read. Sets of parameters rarely have more than a hundred.
const SPARE: usize = 512;

/// The most a name and a size of an element take.
const HEADER: usize = 12;

/// The most that is written about the tracks of a file. A reader looks at all
/// of it before the first picture.
pub(super) const MOST: usize = 4 << 20;

/// What is said of a track: whole elements, each with its contents.
pub(super) type Elements = Vec<(u32, Vec<u8>)>;

/// A track as Cutlass is told about it: with settings that are longer than all
/// of `elements`.
///
/// Cutlass writes no settings for VP8 and VP9 and looks into those of AAC, so
/// nothing could be put behind them. It takes those of Vorbis as they are, and
/// asks nothing of a Vorbis packet. So such a track is called Vorbis while the
/// file is written, and its true name goes into `elements`.
pub(super) fn told(params: &StreamParams, elements: &mut Elements) -> StreamParams {
    let name = match params.codec() {
        StreamCodec::Known(CodecId::Vp8) => Some(("V_VP8", 1)),
        StreamCodec::Known(CodecId::Vp9) => Some(("V_VP9", 1)),
        StreamCodec::Known(CodecId::Aac) => Some(("A_AAC", 2)),
        _ => None,
    };
    let codec = match name {
        Some((name, kind)) => {
            elements.push((ids::CODEC_ID, name.into()));
            elements.push((ids::TRACK_TYPE, vec![kind]));
            StreamCodec::Known(CodecId::Vorbis)
        }
        None => params.codec().clone(),
    };
    let sizes = elements.iter().map(|(_, contents)| contents.len() + HEADER);
    let mut settings = params.extradata().to_vec();
    settings.resize(settings.len().max(sizes.sum()) + SPARE, 0);
    with(params, codec, settings)
}

/// A track as [`told`], with settings that are so much longer once more, for
/// what is said of the whole file.
pub(super) fn longer(params: &StreamParams, more: usize) -> StreamParams {
    let mut settings = params.extradata().to_vec();
    settings.resize(settings.len() + more, 0);
    with(params, params.codec().clone(), settings)
}

fn with(params: &StreamParams, codec: StreamCodec, settings: Vec<u8>) -> StreamParams {
    match (params.size(), params.sample_rate(), params.channels()) {
        (Some(size), ..) => StreamParams::video(codec, size, settings),
        (None, Some(rate), Some(channels)) => {
            StreamParams::try_audio(codec, rate, channels, settings)
                .unwrap_or_else(|_| params.clone())
        }
        _ => params.clone(),
    }
}

/// What the output is to say of a track.
#[derive(Debug, Clone, Default)]
pub(super) struct Entry {
    /// They take the place of Cutlass's own.
    pub(super) elements: Elements,
    /// Whether Cutlass was told a length for its blocks that nobody knows.
    pub(super) is_length_made_up: bool,
}

/// Why the description could not be put into the file.
#[derive(Debug)]
pub(super) enum Trouble {
    Io(io::Error),
    /// The file is not as Cutlass writes it.
    Unexpected,
    /// There is more to say than there is room for.
    Full,
}

impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Puts these entries, in the order of the tracks, into a file that Cutlass
/// has finished, and the element `words` behind them.
pub(super) fn rewrite(
    file: &mut (impl Read + Write + Seek),
    entries: &[Entry],
    words: &[u8],
) -> Result<(), Trouble> {
    let len = file.seek(SeekFrom::End(0))?;
    let outline = Outline::read(file, len).map_err(|trouble| match trouble {
        super::outline::Trouble::Io(error) => Trouble::Io(error),
        _ => Trouble::Unexpected,
    })?;
    let tracks = outline.tracks.ok_or(Trouble::Unexpected)?;
    let mut all = Vec::new();
    let mut theirs = Children::new(&tracks.entries);
    for entry in entries {
        let written = theirs.next().and_then(Result::ok);
        let written = written.filter(|written| written.id == ids::TRACK_ENTRY);
        let written = written.ok_or(Trouble::Unexpected)?;
        put_bytes(&mut all, ids::TRACK_ENTRY, &entry.over(written.data));
    }
    let place = usize::try_from(tracks.size).map_err(|_| Trouble::Unexpected)?;
    let out = filled(&all, words, place).ok_or(Trouble::Full)?;
    file.seek(SeekFrom::Start(tracks.at))?;
    file.write_all(&out)?;
    file.flush()?;
    Ok(())
}

/// The element that describes the tracks, `words`, and free space behind them,
/// `place` bytes together. `None` when it takes more.
fn filled(entries: &[u8], words: &[u8], place: usize) -> Option<Vec<u8>> {
    // Free space has at least two bytes. Where one is left over, the size of
    // the element is written a byte longer.
    let shortest = size_width(size(entries));
    (shortest..=8).find_map(|width| {
        let mut out = Vec::with_capacity(place);
        put_id(&mut out, ids::TRACKS);
        put_size_width(&mut out, size(entries), width);
        out.extend(entries);
        out.extend(words);
        let left = place.checked_sub(out.len())?;
        // Between these, free space of one size can't be written.
        if left == 1 {
            return None;
        }
        put_void(&mut out, left);
        (out.len() == place).then_some(out)
    })
}

impl Entry {
    /// The entry that Cutlass wrote, with this in it.
    fn over(&self, theirs: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for part in Children::new(theirs).flatten() {
            let stays = match part.id {
                ids::DEFAULT_DURATION => !self.is_length_made_up,
                // Whatever is true of these is in the elements.
                ids::CODEC_PRIVATE | ids::CODEC_DELAY | ids::SEEK_PRE_ROLL => false,
                id => !self.elements.iter().any(|(ours, _)| *ours == id),
            };
            if stays {
                put_bytes(&mut out, part.id, part.data);
            }
        }
        for (id, contents) in &self.elements {
            put_bytes(&mut out, *id, contents);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use cutlass_matroska::ebml::Children;

    use super::*;

    #[test]
    fn what_is_left_over_is_free_space_whatever_its_size() {
        for entries in [3usize, 126, 127, 300] {
            let entries = vec![0x80; entries];
            let least = 4 + size_width(size(&entries)) + entries.len();
            assert_eq!(filled(&entries, &[], least - 1), None);
            let words = [0x12, 0x54, 0xC3, 0x67, 0x80];
            let out = filled(&entries, &words, least + 5).expect("there is room");
            assert!(out.ends_with(&words));
            assert_eq!(filled(&entries, &words, least + 4), None);
            for place in least..least + 400 {
                let out = filled(&entries, &[], place);
                let out = out.unwrap_or_else(|| panic!("{} in {place}", entries.len()));
                assert_eq!(out.len(), place);
                let parts: Vec<_> = Children::new(&out)
                    .map(|part| part.expect("whole"))
                    .collect();
                assert_eq!(parts[0].id, ids::TRACKS);
                assert_eq!(parts[0].data, entries);
                assert!(parts[1..].iter().all(|part| part.id == ids::VOID));
                assert!(parts.len() <= 2);
            }
        }
    }
}
