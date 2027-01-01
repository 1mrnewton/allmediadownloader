//! Writing WebM and Matroska (MKV): the copy of [`crate::copy`] into the other
//! family of containers.
//!
//! One job again with different inputs: a merge, a remux, the pieces of a
//! stream, or the sound of a file. An input is a WebM or Matroska file
//! ([`webm`]), an MP4 ([`movie`]) or Opus in Ogg ([`crate::opus`]); which of them it is, its first bytes say.
//! Each gives its blocks with the time they are shown at, and they are written
//! in the order they have to be decoded in.
//!
//! # Times
//!
//! Matroska stores one time with a block: when it is shown. Here that is a
//! number of nanoseconds from the start of the file, and it is rounded to the
//! millisecond of the file when it is written, each on its own. So no time is
//! more than half a millisecond off, and picture and sound can't drift: no
//! rounded time goes into another.
//!
//! The file starts at zero. What all tracks wait for at the start is taken off
//! all of them alike, so they keep their distance.
//!
//! How long a block lasts is said where the input says it. Where it does not,
//! the output does not either.
//!
//! # Sound that is decoded and not heard
//!
//! An encoder puts something in front of the sound and behind it. In Matroska
//! the time of a block of sound is when it would be heard, plus the track's
//! `CodecDelay`, so the first is at zero with the delay in it. What is not to be
//! heard at the end is in the last block (`DiscardPadding`). Both come from the
//! input: from the same elements, or from an MP4's edit list.

pub(crate) mod disk;
mod look;
mod marks;
mod movie;
pub(crate) mod names;
mod outline;
mod room;
mod support;
mod webm;

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

use allmedia_media::{Container, MediaError, MediaOutput, Progress, StreamDesc};
use cutlass_codec::{BlockAddition, Packet, StreamParams, Timescale, Timestamp};
use cutlass_container::{Mux as _, MuxError, NewStream, TrackDuration, TrackId, Trim};
use cutlass_matroska::{MatroskaMux, ids};

pub(crate) use self::support::refusal;
use self::{
    disk::{Fault, Sink},
    room::{Elements, Entry},
};
use crate::{
    NAME,
    copy::Job,
    fault,
    files::{Pieces, Scratch, Watch},
    input::{Input, Known, Stop},
    job::Control,
    opus,
    tags::{Said, elements},
    ts::Place,
};

/// Nanoseconds in a second: the unit of all times here.
pub(crate) const NS: i64 = 1_000_000_000;
const CLOCK: Timescale = Timescale::new(1_000_000_000);

/// The step the times of the output are rounded to.
const TICK: i64 = NS / 1000;

/// The furthest from zero a time may be: some 146 years. Streams that run all
/// day often count from 1970.
const LATEST: i64 = 1 << 62;

/// How many blocks of a picture track are looked at for the one that is shown
/// first. No codec here puts more than sixteen pictures in front of one that
/// is stored before them.
const REORDERED: usize = 17;

/// The most that is read to see when the output starts.
const LOOK_AHEAD: usize = 32 << 20;

/// A piece of a track, as the output gets it.
pub(crate) struct Block {
    /// The place of its track in [`Opened::tracks`].
    pub(crate) track: usize,
    /// When it is shown.
    pub(crate) at: i64,
    /// When its turn is among those of all tracks: when it is decoded.
    pub(crate) order: i64,
    /// `None` when nobody says.
    pub(crate) lasts: Option<i64>,
    pub(crate) key: bool,
    pub(crate) additions: Vec<BlockAddition>,
    pub(crate) bytes: Vec<u8>,
    /// For the last block of a track: how many samples of it are not to be
    /// heard. It lasts as long as they do at least, or Cutlass takes the rest of
    /// them off the blocks before it.
    pub(crate) padding: Option<u64>,
}

/// The blocks of an input, one after the other.
pub(crate) trait Blocks {
    fn next(&mut self, control: &Control) -> Result<Option<Block>, Stop>;

    /// The size of all files of the input together.
    fn len(&self) -> u64;

    /// The file the last block came from.
    fn path(&self) -> &Path;

    /// The settings of the tracks that turned out to be others than at the
    /// start.
    fn settings(&self) -> Vec<Option<Vec<u8>>> {
        Vec::new()
    }

    /// What more is to be said of the tracks, as their blocks have shown. It is
    /// a few bytes, for which there is always room.
    fn found(&self) -> Vec<Elements> {
        Vec::new()
    }
}

/// A track of an input that goes into the output.
pub(crate) struct Track {
    pub(crate) params: StreamParams,
    /// What the output says about it in the end.
    pub(crate) elements: Elements,
    /// Whether its blocks may be stored in another order than they are shown.
    pub(crate) is_reordered: bool,
    pub(crate) wrote: StreamDesc,
}

pub(crate) struct Opened<'a> {
    pub(crate) blocks: Box<dyn Blocks + 'a>,
    pub(crate) tracks: Vec<Track>,
    /// What the input says about itself.
    pub(crate) said: Said,
}

fn starts_again(path: &Path) -> MediaError {
    MediaError::unfit(
        path,
        "the times inside it start again part-way, so its picture and sound can't be kept together",
        Vec::new(),
    )
}

pub(crate) fn damaged_times(path: &Path) -> MediaError {
    MediaError::unreadable(path, "it is damaged: a time in it is out of all bounds")
}

/// Runs a job whose output is WebM or MKV on the calling thread.
pub(crate) fn run(job: &Job, control: &Control) -> Result<MediaOutput, MediaError> {
    let watch = Watch::new(control);
    // As for an MP4: where the settings of its pictures change part-way, or
    // more of them turn up than there is room for, all is done again with the
    // settings among the pictures.
    let mut known = Known {
        place: Place::Description,
        late: false,
    };
    loop {
        match attempt(job, known, &watch) {
            Ok(output) => return Ok(output),
            Err(Stop::Failed(error)) => return Err(error),
            Err(Stop::SetsChange) if known.place == Place::Description => {
                known.place = Place::Pictures;
            }
            Err(Stop::SetsChange | Stop::LateTrack) => {
                return Err(MediaError::backend(NAME, "it stopped twice for one reason"));
            }
        }
    }
}

/// Opens an input whose sound goes into another kind of file than these.
pub(crate) fn open_sound<'a>(
    input: &Input,
    out: Container,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    let known = Known {
        place: Place::Description,
        late: true,
    };
    open(input, out, known, watch)
}

/// Opens an input by what is in it, whatever the operation says it is.
fn open<'a>(
    input: &Input,
    out: Container,
    known: Known,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    let path = input.paths.first().cloned().unwrap_or_default();
    match webm::kind(&path)? {
        webm::Start::Whole => webm::open(input, out, watch),
        webm::Start::Movie if input.paths.len() == 1 => movie::open(input, out, known, watch),
        webm::Start::Movie => {
            let reason = "its pieces are MP4, which can't be joined into this yet";
            Err(MediaError::unfit(path, reason, Vec::new()).into())
        }
        webm::Start::Ogg => opus::open_ogg(input, out, watch),
        webm::Start::Piece => Err(MediaError::unreadable(
            path,
            "it is a piece of a stream, and the piece that describes the stream is missing",
        )
        .into()),
        webm::Start::Other => {
            let reason = "it is neither a WebM or Matroska file nor an MP4";
            let mut pieces = Pieces::open(&input.paths[..1.min(input.paths.len())], watch)?;
            Err(if fault::is_other_media(&mut pieces, 0) {
                MediaError::unfit(path, reason, Vec::new())
            } else {
                MediaError::unreadable(path, reason)
            }
            .into())
        }
    }
}

/// An input while it is read.
struct Feed<'a> {
    blocks: Box<dyn Blocks + 'a>,
    /// Where its tracks start among those of the output.
    first: usize,
    /// The block read ahead, to tell whose turn it is.
    next: Option<Block>,
}

impl Feed<'_> {
    /// Takes the block that is next and reads the one after it.
    fn take(&mut self, control: &Control) -> Result<Option<Block>, Stop> {
        let mut next = self.blocks.next(control)?;
        if let Some(next) = &mut next {
            next.track += self.first;
        }
        Ok(std::mem::replace(&mut self.next, next))
    }
}

/// The next block of all inputs, and the input it is from. Whichever is
/// furthest behind has its turn; among equals, the one named first.
fn next(feeds: &mut [Feed<'_>], control: &Control) -> Result<Option<(usize, Block)>, Stop> {
    let turns = feeds.iter().enumerate();
    let turns = turns.filter_map(|(at, feed)| Some((feed.next.as_ref()?.order, at)));
    let Some((_, at)) = turns.min() else {
        return Ok(None);
    };
    Ok(feeds[at].take(control)?.map(|block| (at, block)))
}

/// A track of the output.
struct Lane {
    id: TrackId,
    wrote: StreamDesc,
    entry: Entry,
    /// How long all its blocks last together.
    ticks: i64,
    blocks: u64,
    /// The first block, kept back while it is not known how long it lasts.
    held: Option<Block>,
    /// How long the blocks last of which nobody says it. Cutlass has to be
    /// told something, and with one length for all of them it leaves it out.
    guess: Option<i64>,
}

fn attempt(job: &Job, known: Known, watch: &Watch<'_>) -> Result<MediaOutput, Stop> {
    let control = watch.control;
    let out = job.out.container;
    let mut feeds: Vec<Feed> = Vec::new();
    let mut tracks: Vec<Track> = Vec::new();
    let (mut long, mut said) = (0, Vec::new());
    for input in &job.inputs {
        let mut opened = open(input, out, known, watch)?;
        said.push(std::mem::take(&mut opened.said));
        for track in &mut opened.tracks {
            track.params = room::told(&track.params, &mut track.elements);
            long += track.params.extradata().len();
        }
        if long > room::MOST {
            let reason = "there is more to say about its tracks than a file should begin with";
            return Err(MediaError::unfit(opened.blocks.path(), reason, Vec::new()).into());
        }
        feeds.push(Feed {
            blocks: opened.blocks,
            first: tracks.len(),
            next: None,
        });
        tracks.extend(opened.tracks);
    }
    let words = elements::element(&Said::pick(said));
    if let Some(first) = tracks.first_mut() {
        first.params = room::longer(&first.params, words.len());
    }
    watch.expect(feeds.iter().map(|feed| feed.blocks.len()).sum());

    // Nothing is written before it is known that there is media.
    for feed in &mut feeds {
        feed.take(control)?;
    }
    let (start, mut early) = beginning(&mut feeds, &tracks, control)?;
    if early.is_empty() {
        let path = job.inputs.first().and_then(|input| input.paths.first());
        let path = path.cloned().unwrap_or_default();
        return Err(MediaError::unfit(path, "it holds no media", Vec::new()).into());
    }

    let (scratch, file) = Scratch::beside(&job.out.path)?;
    let mut writer = Writer::new(file, &job.out.path, out, control);
    for track in tracks {
        writer.add(track)?;
    }
    loop {
        let (from, mut block) = match early.pop_front() {
            Some(next) => next,
            None => match next(&mut feeds, control)? {
                Some(next) => next,
                None => break,
            },
        };
        block.at = block.at.saturating_sub(start);
        block.order = block.order.saturating_sub(start);
        writer.take(block, feeds[from].blocks.path())?;
    }
    let settings: Vec<_> = feeds
        .iter()
        .flat_map(|feed| {
            let settings = feed.blocks.settings().into_iter().enumerate();
            settings.filter_map(|(at, settings)| Some((feed.first + at, settings?)))
        })
        .collect();
    for feed in &feeds {
        for (at, found) in feed.blocks.found().into_iter().enumerate() {
            let lane = &mut writer.lanes[feed.first + at];
            lane.entry.elements.extend(found);
        }
    }
    let first = job.inputs.first().and_then(|input| input.paths.first());
    let streams = writer.finish(
        settings,
        &words,
        first.map_or(Path::new(""), PathBuf::as_path),
    )?;
    // The inputs are closed before the output takes its name: it may be one
    // of them.
    drop(feeds);
    if control.stopped() {
        return Err(MediaError::Cancelled.into());
    }
    scratch.rename_onto(&job.out.path)?;
    control.report(Progress::Fraction(1.0));
    Ok(MediaOutput::of(&job.out, streams))
}

/// Blocks that have been read and not written, with the input each is from.
type Early = VecDeque<(usize, Block)>;

/// When the first block of all is shown, and what had to be read to see it.
fn beginning(
    feeds: &mut [Feed<'_>],
    tracks: &[Track],
    control: &Control,
) -> Result<(i64, Early), Stop> {
    let mut missing: Vec<usize> = tracks
        .iter()
        .map(|track| if track.is_reordered { REORDERED } else { 1 })
        .collect();
    let mut early = Early::new();
    let mut bytes = 0;
    while missing.iter().any(|blocks| *blocks > 0) && bytes < LOOK_AHEAD {
        let Some((from, block)) = next(feeds, control)? else {
            break;
        };
        bytes += block.bytes.len() + 256;
        missing[block.track] = missing[block.track].saturating_sub(1);
        early.push_back((from, block));
    }
    let start = early.iter().map(|(_, block)| block.at).min();
    Ok((start.unwrap_or(0), early))
}

struct Writer<'a> {
    mux: MatroskaMux<Sink>,
    fault: Fault,
    lanes: Vec<Lane>,
    out: &'a Path,
    container: Container,
    control: &'a Control,
}

impl<'a> Writer<'a> {
    fn new(file: std::fs::File, out: &'a Path, container: Container, control: &'a Control) -> Self {
        let fault = Fault::default();
        let sink = Sink::new(file, fault.clone());
        Self {
            mux: match container {
                Container::WebM => MatroskaMux::webm(sink),
                _ => MatroskaMux::new(sink),
            },
            fault,
            lanes: Vec::new(),
            out,
            container,
            control,
        }
    }

    fn add(&mut self, track: Track) -> Result<(), MediaError> {
        let stream = NewStream {
            params: track.params,
            timescale: CLOCK,
            language: None,
        };
        let id = self
            .mux
            .add_stream(stream)
            .map_err(|error| self.failed(&error, self.out))?;
        self.lanes.push(Lane {
            id,
            wrote: track.wrote,
            entry: Entry {
                elements: track.elements,
                is_length_made_up: false,
            },
            ticks: 0,
            blocks: 0,
            held: None,
            guess: None,
        });
        Ok(())
    }

    /// Takes the next block, which is from the file at `path`.
    fn take(&mut self, block: Block, path: &Path) -> Result<(), MediaError> {
        let lane = &mut self.lanes[block.track];
        if block.at < 0 {
            let reason =
                "some of its media is shown before its start, which can't be carried over yet";
            return Err(MediaError::unfit(path, reason, Vec::new()));
        }
        if let Some(lasts) = block.lasts {
            if let Some(held) = lane.held.take() {
                self.write(held, lasts, path)?;
            }
            return self.write(block, lasts, path);
        }
        if let Some(guess) = lane.guess {
            return self.write(block, guess, path);
        }
        let Some(held) = lane.held.take() else {
            lane.entry.is_length_made_up = lane.blocks == 0;
            lane.held = Some(block);
            return Ok(());
        };
        // One more, so that no length that somebody states is the same.
        let guess = block.at.abs_diff(held.at).clamp(1_000_000, 1 << 32) + 1;
        let guess = i64::try_from(guess).unwrap_or(TICK);
        lane.guess = Some(guess);
        self.write(held, guess, path)?;
        self.write(block, guess, path)
    }

    fn write(&mut self, block: Block, lasts: i64, path: &Path) -> Result<(), MediaError> {
        let lane = &mut self.lanes[block.track];
        let lasts = lasts.max(0);
        lane.ticks = lane.ticks.saturating_add(lasts);
        lane.blocks += 1;
        let id = lane.id;
        if block.padding.is_some() {
            let trim = Trim::new(None, block.padding);
            let set = self.mux.set_trim(id, trim);
            set.map_err(|error| self.failed(&error, path))?;
        }
        let packet = Timestamp::try_new(Some(block.order), Some(block.at), Some(lasts))
            .and_then(|time| Packet::try_new(id.get(), block.bytes, time, CLOCK, block.key))
            .map_err(|error| MediaError::backend(NAME, error.to_string()))?
            .with_additions(block.additions);
        let written = self.mux.write_packet(&packet);
        written.map_err(|error| self.failed(&error, path))
    }

    /// Writes what is still held, the index, and the true description.
    /// `settings` are those of tracks that turned out to be others, `words` is
    /// the element that says what the file is, if anything does, and `input`
    /// is the file to name when something of all inputs together is wrong.
    fn finish(
        mut self,
        settings: Vec<(usize, Vec<u8>)>,
        words: &[u8],
        input: &Path,
    ) -> Result<Vec<StreamDesc>, Stop> {
        let has_grown = !settings.is_empty();
        for lane in 0..self.lanes.len() {
            if let Some(held) = self.lanes[lane].held.take() {
                self.write(held, TICK, input)?;
            }
        }
        let durations: Vec<TrackDuration> = self
            .lanes
            .iter()
            .map(|lane| TrackDuration {
                track: lane.id,
                timescale: CLOCK,
                ticks: lane.ticks,
            })
            .collect();
        let finished = self.mux.finish(&durations);
        finished.map_err(|failed| self.failed(failed.reason(), input))?;
        for (lane, settings) in settings {
            let elements = &mut self.lanes[lane].entry.elements;
            elements.retain(|(id, _)| *id != ids::CODEC_PRIVATE);
            elements.push((ids::CODEC_PRIVATE, settings));
        }
        let Self {
            mux,
            lanes,
            out,
            container,
            control,
            ..
        } = self;
        let sink = mux.into_writer();
        let sink = sink.map_err(|error| MediaError::backend(NAME, error.to_string()))?;
        let failed = |error| match control.stopped() {
            true => MediaError::Cancelled,
            false => MediaError::io(out, error),
        };
        let mut file = sink.into_file().map_err(failed)?;
        let (entries, streams): (Vec<Entry>, Vec<StreamDesc>) = lanes
            .into_iter()
            .map(|lane| (lane.entry, lane.wrote))
            .unzip();
        room::rewrite(&mut file, &entries, words).map_err(|trouble| match trouble {
            room::Trouble::Io(error) => Stop::Failed(failed(error)),
            room::Trouble::Full if has_grown => Stop::SetsChange,
            room::Trouble::Full => MediaError::backend(
                NAME,
                "there is more to say about its tracks than there is room for",
            )
            .into(),
            room::Trouble::Unexpected => {
                MediaError::backend(NAME, "the description that was written can't be found").into()
            }
        })?;
        let streams = streams.into_iter();
        Ok(streams.map(|desc| desc.in_container(container)).collect())
    }

    /// The error for a failure to write a block that came from `path`.
    fn failed(&self, error: &MuxError, path: &Path) -> MediaError {
        if self.control.stopped() {
            return MediaError::Cancelled;
        }
        if let Some(system) = self.fault.take() {
            return MediaError::io(self.out, system);
        }
        match error {
            MuxError::HostileSize { declared, .. } => MediaError::unfit(
                path,
                format!("a part of it is larger than this writer takes ({declared} bytes)"),
                Vec::new(),
            ),
            // The one codec whose pictures the writer looks into.
            MuxError::Rejected { message } if message.contains("not whole OBUs") => {
                MediaError::unreadable(
                    path,
                    "it is damaged: a picture of its AV1 video is not whole",
                )
            }
            other => MediaError::backend(NAME, other.to_string()),
        }
    }
}
