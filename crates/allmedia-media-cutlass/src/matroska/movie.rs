//! Reading MP4 for a Matroska file.
//!
//! The samples come from [`crate::input`], as for the copy into an MP4. What
//! differs is the clock. An MP4 keeps two: the times of its samples, and a
//! list that says which of them is shown when. A Matroska file has the second
//! only, so each sample is given the time it is shown at.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

use allmedia_media::{Container, MediaError, StreamDesc};
use cutlass_codec::{CodecId, FrameSize, StreamCodec, StreamParams};
use cutlass_container::bare_aac_config;
use cutlass_isobmff::MediaKind;
use cutlass_matroska::{ebml::uint_width, ids};

use super::{
    Block, Blocks, LATEST, NS, Opened, TICK, Track, damaged_times,
    look::{self, Light},
    names, starts_again,
};
use crate::{
    clock::Clock,
    files::{Pieces, Watch},
    heads,
    input::{self, Input, Known, Samples, Step, Stop},
    job::Control,
    timing::{Cut, NORMAL_RATE},
};

/// The most that is read to see when each track starts. A file that keeps its
/// picture and its sound further apart can't be written in one go.
const LOOK_AHEAD: usize = 32 << 20;

/// The most of a sound track that is there to be decoded and not heard.
const LONGEST_DELAY: i64 = NS;

pub(super) struct Movie<'a> {
    samples: Box<dyn Samples + 'a>,
    clock: Clock,
    tracks: Vec<Shown>,
    ahead: VecDeque<Block>,
}

/// When the samples of a track are shown.
struct Shown {
    is_sound: bool,
    timescale: u32,
    /// How long nothing of the track is shown at first, in nanoseconds.
    dwell: i64,
    /// The time, in the track's own ticks, of what is shown first.
    start: i64,
    /// How long it is shown, in nanoseconds, if that is said, and by how much
    /// that may be off.
    length: Option<(i64, i64)>,
    rate: u32,
    /// What is decoded before the first of it is heard, in nanoseconds. Known
    /// with the first sample.
    delay: Option<i64>,
    /// The last block of a sound track, kept back to see if it is the last.
    held: Option<Block>,
}

impl Shown {
    /// `None` for a list that shows the media in several parts or at another
    /// speed.
    fn read(is_sound: bool, timescale: u32, edits: &[Cut], movie: u32) -> Option<Self> {
        let time = |ticks: u64| {
            let time = i128::from(ticks) * i128::from(NS) / i128::from(movie.max(1));
            i64::try_from(time).ok().filter(|time| *time <= LATEST)
        };
        let mut shown = Self {
            is_sound,
            timescale: timescale.max(1),
            dwell: 0,
            start: 0,
            length: None,
            rate: 0,
            delay: None,
            held: None,
        };
        let mut edits = edits.iter().peekable();
        while let Some(empty) = edits.next_if(|cut| cut.media_time.is_none()) {
            shown.dwell = shown.dwell.checked_add(time(empty.duration)?)?;
        }
        if let Some(cut) = edits.next() {
            shown.start = cut.media_time?;
            if cut.rate != NORMAL_RATE {
                return None;
            }
            // Fragmented files leave the length open.
            if cut.duration > 0 {
                shown.length = Some((time(cut.duration)?, time(1)?));
            }
        }
        edits.next().is_none().then_some(shown)
    }

    /// A number of the track's ticks in nanoseconds.
    fn time(&self, ticks: i64) -> Option<i64> {
        let time = i128::from(ticks) * i128::from(NS) / i128::from(self.timescale);
        let time = i64::try_from(time).ok();
        time.filter(|time| (-LATEST..=LATEST).contains(time))
    }

    /// What of a last block of sound is not to be heard, in samples: what
    /// lasts longer than the track is shown. The length may be rounded, so
    /// that much is left on.
    fn padding(&self, block: &Block) -> Option<u64> {
        let (length, rounding) = self.length?;
        let begins = block.at - self.dwell - self.delay.unwrap_or(0);
        let lasts = block.lasts?;
        let excess = begins.checked_add(lasts)?.checked_sub(length)? - rounding;
        let samples = i128::from(excess.min(lasts)) * i128::from(self.rate) / i128::from(NS);
        u64::try_from(samples).ok().filter(|samples| *samples > 0)
    }
}

/// Opens an MP4 to copy it into a file of the kind `out`.
pub(super) fn open<'a>(
    input: &Input,
    out: Container,
    known: Known,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    let opened = input::open(input, out, known, watch)?;
    let path = input.paths.first().cloned().unwrap_or_default();
    let unfit = |reason: String| MediaError::unfit(&path, reason, opened.holds.clone());
    let movie = heads::movie(&mut Pieces::open(&input.paths, watch)?, watch.control)?;

    let mut shown = Vec::new();
    let mut tracks = Vec::new();
    for found in &opened.tracks {
        let params = &found.params;
        let kind = found.wrote.kind();
        let codec = found.wrote.codec;
        if !names::may_hold(out, codec) {
            let what = names::codec(codec);
            return Err(unfit(format!(
                "its {} is {what}, which {out} can't hold",
                names::kind(kind)
            ))
            .into());
        }
        let incomplete = || {
            unfit(format!(
                "the description of its {} is not complete",
                names::kind(kind)
            ))
        };
        let codec = match params.codec {
            CodecId_::H264 => CodecId::H264,
            CodecId_::Hevc => CodecId::Hevc,
            CodecId_::Av1 => CodecId::Av1,
            CodecId_::Aac => CodecId::Aac,
            _ => return Err(incomplete().into()),
        };
        let mut elements = names::language(found.wrote.language.as_deref(), out);
        let settings = params.extradata.clone();
        let (is_sound, rate, described) = match params.kind {
            MediaKind::Video(video) => {
                let stored = (video.width, video.height);
                let light = Light::read(&movie, params.track_id);
                let video = look::video(stored, found.look.as_ref(), params.color, &light, out)
                    .map_err(|reason| unfit(reason.into()))?;
                elements.push((ids::VIDEO, video));
                elements.push((ids::CODEC_PRIVATE, settings.clone()));
                let size = FrameSize::try_new(stored.0, stored.1).map_err(|_| incomplete())?;
                let params = StreamParams::video(StreamCodec::Known(codec), size, settings);
                (false, 0, params)
            }
            MediaKind::Audio(audio) => {
                // An MP4 may have them wrapped up.
                let settings = bare_aac_config(&settings).map_err(|_| incomplete())?;
                elements.push((ids::CODEC_PRIVATE, settings.clone()));
                let codec = StreamCodec::Known(codec);
                let params =
                    StreamParams::try_audio(codec, audio.sample_rate, audio.channels, settings);
                (true, audio.sample_rate, params.map_err(|_| incomplete())?)
            }
            MediaKind::Data => return Err(incomplete().into()),
        };
        let mut times = Shown::read(
            is_sound,
            params.timescale.get(),
            &found.edits,
            opened.movie_timescale,
        )
        .ok_or_else(|| {
            unfit("it plays its media in several cuts or at a changed speed, which can't be carried over yet".into())
        })?;
        times.rate = rate;
        shown.push(times);
        tracks.push(Track {
            params: described,
            padding: None,
            elements,
            is_reordered: !is_sound,
            wrote: found.wrote.clone(),
        });
    }
    let mut movie = Movie {
        clock: Clock::new(shown.iter().map(|track| track.timescale)),
        samples: opened.samples,
        tracks: shown,
        ahead: VecDeque::new(),
    };
    movie.look_ahead(&path, &opened.holds, watch.control)?;
    for (shown, track) in movie.tracks.iter().zip(&mut tracks) {
        if let Some(delay) = shown.delay.filter(|delay| *delay > 0) {
            let delay = delay.unsigned_abs();
            let bytes = delay.to_be_bytes()[8 - uint_width(delay)..].to_vec();
            track.elements.push((ids::CODEC_DELAY, bytes));
        }
    }
    Ok(Opened {
        blocks: Box::new(movie),
        tracks,
    })
}

use cutlass_isobmff::CodecId as CodecId_;

impl Blocks for Movie<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Block>, Stop> {
        match self.ahead.pop_front() {
            Some(block) => Ok(Some(block)),
            None => self.read(control),
        }
    }

    fn len(&self) -> u64 {
        self.samples.len()
    }

    fn path(&self) -> &Path {
        self.samples.path()
    }

    fn settings(&self) -> Vec<Option<Vec<u8>>> {
        self.samples.settings()
    }
}

impl Movie<'_> {
    /// Reads on until every track has begun, so that it is known how long
    /// each is decoded before it is heard.
    fn look_ahead(
        &mut self,
        path: &PathBuf,
        holds: &[StreamDesc],
        control: &Control,
    ) -> Result<(), Stop> {
        let mut bytes = 0;
        while self.tracks.iter().any(|track| track.delay.is_none()) {
            let Some(block) = self.read(control)? else {
                break;
            };
            bytes += block.bytes.len() + 256;
            self.ahead.push_back(block);
            if bytes > LOOK_AHEAD {
                let reason = "its picture and its sound lie too far apart in the file";
                return Err(MediaError::unfit(path, reason, holds.to_vec()).into());
            }
        }
        Ok(())
    }

    fn read(&mut self, control: &Control) -> Result<Option<Block>, Stop> {
        loop {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            let (track, packet) = match self.samples.next(control)? {
                Some(Step::Sample { track, packet }) => (track, packet),
                Some(Step::File(heads)) => {
                    self.clock.enter(&heads);
                    continue;
                }
                None => return Ok(self.last()),
            };
            let taken = self
                .clock
                .sample(track, packet.dts, packet.pts, packet.duration)
                .map_err(|_| starts_again(self.samples.path()))?;
            let shown = &mut self.tracks[track];
            let decode = packet.dts.saturating_add(taken.later);
            let show = match taken.later {
                0 => packet.pts,
                _ => packet.pts.max(decode),
            };
            let place = |ticks: i64| {
                let ticks = ticks.checked_sub(taken.off)?.checked_sub(shown.start)?;
                shown.time(ticks)?.checked_add(shown.dwell)
            };
            let times = place(decode).zip(place(show));
            let lasts = shown.time(i64::from(packet.duration));
            let ((order, at), Some(lasts)) = (
                times.ok_or_else(|| damaged_times(self.samples.path()))?,
                lasts,
            ) else {
                return Err(damaged_times(self.samples.path()).into());
            };
            // What of a track is there before it is shown is only decoded.
            // For sound the file says so with the track's delay. A picture
            // can't be left out like that.
            let before = shown.dwell - at;
            let delay = *shown.delay.get_or_insert(match shown.is_sound {
                true => before.max(0),
                false => 0,
            });
            if delay > LONGEST_DELAY || before - delay >= TICK {
                return Err(MediaError::unfit(
                    self.samples.path(),
                    "it starts part-way through what it holds, which can't be carried over yet",
                    Vec::new(),
                )
                .into());
            }
            let block = Block {
                track,
                at: at.saturating_add(delay).max(0),
                order: order.saturating_add(delay),
                lasts: Some(lasts),
                key: packet.keyframe || shown.is_sound,
                additions: Vec::new(),
                bytes: packet.payload,
                padding: None,
            };
            if shown.length.is_none() || !shown.is_sound {
                return Ok(Some(block));
            }
            if let Some(ready) = shown.held.replace(block) {
                return Ok(Some(ready));
            }
        }
    }

    /// The blocks kept back, once there are no more samples.
    fn last(&mut self) -> Option<Block> {
        let shown = self.tracks.iter_mut().find(|track| track.held.is_some())?;
        let mut block = shown.held.take()?;
        block.padding = shown.padding(&block);
        Some(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(duration: u64, media_time: Option<i64>) -> Cut {
        Cut {
            duration,
            media_time,
            rate: NORMAL_RATE,
        }
    }

    fn block(at: i64, lasts: i64) -> Block {
        Block {
            track: 0,
            at,
            order: at,
            lasts: Some(lasts),
            key: true,
            additions: Vec::new(),
            bytes: Vec::new(),
            padding: None,
        }
    }

    #[test]
    fn a_list_says_when_a_track_starts_and_how_long_it_is() {
        let edits = [cut(500, None), cut(2000, Some(1024))];
        let shown = Shown::read(true, 48_000, &edits, 1000).expect("the usual shape");
        assert_eq!((shown.dwell, shown.start), (NS / 2, 1024));
        assert_eq!(shown.length, Some((2 * NS, NS / 1000)));
        assert_eq!(shown.time(48_000), Some(NS));
        let open = Shown::read(true, 48_000, &[cut(0, Some(0))], 1000).expect("open");
        assert_eq!(open.length, None);
        for edits in [
            vec![cut(1, Some(0)), cut(1, Some(9))],
            vec![cut(1, Some(0)), cut(1, None)],
            vec![Cut {
                rate: 0,
                ..cut(1, Some(0))
            }],
            vec![cut(u64::MAX, None)],
        ] {
            assert!(
                Shown::read(true, 48_000, &edits, 1000).is_none(),
                "{edits:?}"
            );
        }
    }

    #[test]
    fn what_lasts_longer_than_it_is_shown_is_padding() {
        let edits = [cut(48_000, Some(1024))];
        let mut shown = Shown::read(true, 48_000, &edits, 48_000).expect("the usual shape");
        shown.rate = 48_000;
        shown.delay = Some(1024 * NS / 48_000);
        // The last packet starts 512 samples before the end and has 1024, of
        // which one is left on for the rounding.
        let at = (48_000 - 512 + 1024) * NS / 48_000;
        let padding = shown.padding(&block(at, 1024 * NS / 48_000));
        assert!(matches!(padding, Some(510..=512)), "{padding:?}");
        assert_eq!(shown.padding(&block(at - NS, 1024 * NS / 48_000)), None);
        assert_eq!(shown.padding(&block(at + NS, 1000)), None);
    }
}
