//! Room in the description of the output for what Cutlass does not write.
//!
//! Cutlass's writer states the codec of a track, its settings, its colours and
//! its size, and nothing else of it. The shape of the pixels, a picture that
//! is turned, where colours are sampled: none of it. A file's description
//! comes before its media, so nothing can be added to it once the media is
//! written, and what it has is written before the first block.
//!
//! So Cutlass is given more to write than there is to say: settings with
//! nothing behind them ([`settings`]) or colours that take the most room
//! ([`colour`]). When the file is whole, [`rewrite`] puts the true description
//! in the place of that one, and free space behind it. Nothing after it moves,
//! so the index stays right.

use std::io::{self, Read, Seek, SeekFrom, Write};

use cutlass_codec::{
    StreamColor, StreamParams,
    access::{ColorRange, ContentLight, MasteringDisplay},
};
use cutlass_container::Language;
use cutlass_matroska::{
    ebml::{Children, put_bytes, put_id, put_size_width, put_void, size_width},
    ids,
};

use super::{disk::size, outline::Outline};

/// Bytes put behind the settings of a codec. What Cutlass does not write of a
/// track is rarely more than fifty.
const ROOM: usize = 512;

/// A track as Cutlass is told about it: with room behind its settings.
pub(super) fn settings(params: &StreamParams) -> StreamParams {
    let mut longer = params.extradata().to_vec();
    longer.resize(longer.len() + ROOM, 0);
    let codec = params.codec().clone();
    match (params.size(), params.sample_rate(), params.channels()) {
        (Some(size), ..) => StreamParams::video(codec, size, longer).with_color(params.color()),
        (None, Some(rate), Some(channels)) => {
            StreamParams::try_audio(codec, rate, channels, longer)
                .unwrap_or_else(|_| params.clone())
        }
        _ => params.clone(),
    }
}

/// Colours with everything in them that Cutlass writes, for a track that has
/// no settings: some 140 bytes.
pub(super) fn colour() -> StreamColor {
    StreamColor {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        range: ColorRange::Limited,
        content_light: Some(ContentLight {
            max_cll: u16::MAX,
            max_fall: u16::MAX,
        }),
        mastering_display: Some(MasteringDisplay {
            primaries: [[1; 2]; 3],
            white_point: [1; 2],
            max_luminance: u32::MAX,
            min_luminance: 1,
        }),
    }
}

/// A language that takes the most room, for sound whose settings Cutlass
/// checks, so that nothing can be put behind them.
pub(super) fn language() -> Option<Language> {
    Language::new("x".repeat(Language::MAX_LEN)).ok()
}

/// A delay, in samples, that takes the most room.
pub(super) fn delay(rate: u32) -> u64 {
    u64::from(rate) << 32
}

/// What the output is to say of a track.
#[derive(Debug, Clone, Default)]
pub(super) struct Entry {
    /// Whole elements. They take the place of Cutlass's own.
    pub(super) elements: Vec<(u32, Vec<u8>)>,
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
/// has finished.
pub(super) fn rewrite(
    file: &mut (impl Read + Write + Seek),
    entries: &[Entry],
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
    let out = filled(&all, place).ok_or(Trouble::Full)?;
    file.seek(SeekFrom::Start(tracks.at))?;
    file.write_all(&out)?;
    file.flush()?;
    Ok(())
}

/// The element that describes the tracks and free space behind it, `place`
/// bytes together. `None` when it takes more.
fn filled(entries: &[u8], place: usize) -> Option<Vec<u8>> {
    // Free space has at least two bytes. Where one is left over, the size of
    // the element is written a byte longer.
    let shortest = size_width(size(entries));
    (shortest..=8).find_map(|width| {
        let mut out = Vec::with_capacity(place);
        put_id(&mut out, ids::TRACKS);
        put_size_width(&mut out, size(entries), width);
        out.extend(entries);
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
                ids::CODEC_PRIVATE | ids::VIDEO | ids::AUDIO => {
                    !self.elements.iter().any(|(id, _)| *id == part.id)
                }
                // Whatever is true of these is in the elements.
                ids::LANGUAGE | ids::LANGUAGE_BCP47 | ids::CODEC_DELAY | ids::SEEK_PRE_ROLL => {
                    false
                }
                _ => true,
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
            assert_eq!(filled(&entries, least - 1), None);
            for place in least..least + 400 {
                let out = filled(&entries, place);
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
