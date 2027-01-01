//! One input of a run, whatever it is stored as.
//!
//! The copy does not know what kind of file its samples come from. It is
//! given the tracks of an input and then its samples in the order they are
//! stored, with word of every file they go on to. [`crate::mp4`] gives them
//! from MP4 files and the pieces of a fragmented one, [`crate::ts`] from MPEG
//! transport streams, and [`crate::opus`] those of Opus from WebM and Ogg files.

use std::path::{Path, PathBuf};

use allmedia_media::{Container, MediaError, StreamDesc, StreamKind};
use cutlass_isobmff::{Gapless, Packet, StreamParams};

use crate::{
    audio::raw,
    entry::Look,
    files::{Pieces, Watch},
    gapless,
    heads::Head,
    job::Control,
    mp4, opus,
    tags::Said,
    timing::Cut,
    ts::{self, Place},
};

/// Which tracks of an input go into the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Take {
    /// Every video and audio track.
    All,
    /// The first audio track and nothing else.
    FirstAudio,
}

/// One input: a file, or the pieces of a stream in playing order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Input {
    pub(crate) paths: Vec<PathBuf>,
    /// What the operation says the input holds.
    pub(crate) streams: Vec<StreamDesc>,
    pub(crate) take: Take,
    /// Whether the pieces of a stream came without the piece that describes
    /// them, which changes what is said when they cannot be read.
    pub(crate) bare_pieces: bool,
}

/// A track of an input that goes into the output.
pub(crate) struct Found {
    /// Everything the input says about it. The number is the input's own.
    pub(crate) params: StreamParams,
    pub(crate) edits: Vec<Cut>,
    /// What an encoder put before and after the sound, where a note of
    /// Apple's says so in place of an edit.
    pub(crate) gapless: Option<Gapless>,
    /// How its picture is shown, if that is not as it is stored.
    pub(crate) look: Option<Look>,
    /// What the output is told about the track.
    pub(crate) wrote: StreamDesc,
}

impl Found {
    /// Which part of the track is played, and the ticks per second that is
    /// counted in: `movie`, those of its edit list, or for a note its own.
    pub(crate) fn played(&self, movie: u32) -> (Vec<Cut>, u32) {
        match self.gapless.and_then(gapless::cut) {
            Some(cut) => (vec![cut], self.params.timescale.get()),
            None => (self.edits.clone(), movie),
        }
    }
}

/// What an input gives next.
pub(crate) enum Step {
    /// The samples from here on are those of a later file. For each track,
    /// when it starts there.
    File(Vec<Option<Head>>),
    Sample {
        /// The place of its track in [`Opened::tracks`].
        track: usize,
        packet: Packet,
    },
}

/// What a run has learnt about its inputs that a copy has to know from the
/// start. Nearly always that is nothing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Known {
    /// Where the parameter sets of pictures go. Those of H.264 stay where an
    /// MP4 has them.
    pub(crate) place: Place,
    /// Whether the picture or the sound of an input may turn up late, so
    /// that all of it has to be looked through for them.
    pub(crate) late: bool,
}

/// Why the copy can't go on.
#[derive(Debug)]
pub(crate) enum Stop {
    /// The parameter sets of a picture track change, which its description
    /// can't hold. It can be done when they are put among the pictures from
    /// the start.
    SetsChange,
    /// Picture or sound turns up that the start of the input had no word
    /// of. An MP4 needs to know its tracks from the start.
    LateTrack,
    Failed(MediaError),
}

impl From<MediaError> for Stop {
    fn from(error: MediaError) -> Self {
        Self::Failed(error)
    }
}

/// The samples of an input, one after the other.
pub(crate) trait Samples {
    /// The next step, or `None` at the end of the input.
    fn next(&mut self, control: &Control) -> Result<Option<Step>, Stop>;

    /// The size of all files of the input together.
    fn len(&self) -> u64;

    /// The file the last sample came from.
    fn path(&self) -> &Path;

    /// The settings of the tracks as they turned out to be once all samples
    /// were read, for those where they may be others than at the start.
    fn settings(&self) -> Vec<Option<Vec<u8>>> {
        Vec::new()
    }
}

/// An input that has been opened and understood.
pub(crate) struct Opened<'a> {
    pub(crate) samples: Box<dyn Samples + 'a>,
    /// Ticks per second of the durations in the tracks' edits.
    pub(crate) movie_timescale: u32,
    pub(crate) tracks: Vec<Found>,
    /// All video and audio that is in the input, whether it is copied or not.
    pub(crate) holds: Vec<StreamDesc>,
    /// What the input says about itself.
    pub(crate) said: Said,
}

/// Opens an input and picks the tracks to copy from it into a file of the
/// kind `out`.
pub(crate) fn open<'a>(
    input: &Input,
    out: Container,
    known: Known,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    if opus::is_one(input) {
        return opus::open(input, out, watch);
    }
    let mut pieces = Pieces::open(&input.paths, watch)?;
    let path = pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let opened = if ts::is_one(&mut pieces, input, watch.control)? {
        // The program of a transport stream may well have a picture that
        // nobody mentioned.
        let take = match out {
            Container::M4a => Take::FirstAudio,
            _ => input.take,
        };
        ts::open(pieces, input, take, known, watch.control)?
    } else if raw::is_one(input) {
        raw::open(pieces, input, watch.control)?
    } else {
        mp4::open(pieces, input, known, watch.control)?
    };
    if let Err(reason) = check(input, opened.tracks.iter().map(|track| track.wrote.kind())) {
        return Err(MediaError::unfit(path, reason, opened.holds).into());
    }
    Ok(opened)
}

/// What the operation says the input holds has to be there. `found` is what
/// kind of track each of those that are copied is.
pub(crate) fn check(
    input: &Input,
    found: impl Iterator<Item = StreamKind>,
) -> Result<(), &'static str> {
    let found: Vec<StreamKind> = found.collect();
    let has = |kind| found.contains(&kind);
    let promised = |kind| input.streams.iter().any(|desc| desc.kind() == kind);
    let sound_only = input.take == Take::FirstAudio;
    if !sound_only && promised(StreamKind::Video) && !has(StreamKind::Video) {
        return Err("it has no video track");
    }
    if (sound_only || promised(StreamKind::Audio)) && !has(StreamKind::Audio) {
        return Err("it has no audio track");
    }
    if found.is_empty() {
        return Err("it has no video or audio track");
    }
    Ok(())
}

/// The language of the track that is number `ordinal` of its kind: the
/// operation's own word on it, if it has one.
pub(crate) fn said_language(input: &Input, kind: StreamKind, ordinal: usize) -> Option<String> {
    input
        .streams
        .iter()
        .filter(|desc| desc.kind() == kind)
        .nth(ordinal)
        .and_then(|desc| desc.language.clone())
}
