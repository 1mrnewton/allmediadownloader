//! One input of a run, whatever it is stored as.
//!
//! The copy does not know what kind of file its samples come from. It is
//! given the tracks of an input and then its samples in the order they are
//! stored, with word of every file they go on to. [`crate::mp4`] gives them
//! from MP4 files and the pieces of a fragmented one.

use std::path::{Path, PathBuf};

use allmedia_media::{MediaError, StreamDesc, StreamKind};
use cutlass_isobmff::{Packet, StreamParams};

use crate::{
    files::{Pieces, Watch},
    heads::Head,
    job::Control,
    mp4,
    timing::Cut,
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
    /// What the output is told about the track.
    pub(crate) wrote: StreamDesc,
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

/// The samples of an input, one after the other.
pub(crate) trait Samples {
    /// The next step, or `None` at the end of the input.
    fn next(&mut self, control: &Control) -> Result<Option<Step>, MediaError>;

    /// The size of all files of the input together.
    fn len(&self) -> u64;

    /// The file the last sample came from.
    fn path(&self) -> &Path;
}

/// An input that has been opened and understood.
pub(crate) struct Opened<'a> {
    pub(crate) samples: Box<dyn Samples + 'a>,
    /// Ticks per second of the durations in the tracks' edits.
    pub(crate) movie_timescale: u32,
    pub(crate) tracks: Vec<Found>,
}

/// Opens an input and picks the tracks to copy from it.
pub(crate) fn open<'a>(input: &Input, watch: &'a Watch<'a>) -> Result<Opened<'a>, MediaError> {
    let pieces = Pieces::open(&input.paths, watch)?;
    let path = pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let opened = mp4::open(pieces, input, watch.control)?;
    check(input, &opened.tracks).map_err(|reason| MediaError::unreadable(path, reason))?;
    Ok(opened)
}

/// What the operation says the input holds has to be there.
fn check(input: &Input, tracks: &[Found]) -> Result<(), &'static str> {
    let has = |kind| tracks.iter().any(|track| track.wrote.kind() == kind);
    let promised = |kind| input.streams.iter().any(|desc| desc.kind() == kind);
    let sound_only = input.take == Take::FirstAudio;
    if !sound_only && promised(StreamKind::Video) && !has(StreamKind::Video) {
        return Err("it has no video track");
    }
    if (sound_only || promised(StreamKind::Audio)) && !has(StreamKind::Audio) {
        return Err("it has no audio track");
    }
    if tracks.is_empty() {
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
