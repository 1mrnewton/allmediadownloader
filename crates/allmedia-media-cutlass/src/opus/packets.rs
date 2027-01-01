//! The packets of one Opus track, counted in samples.
//!
//! An MP4 and an Ogg file count the time of Opus in samples, 48,000 a second. A
//! WebM has milliseconds, each rounded on its own. Taken as they are, they would
//! make packets of 20 ms last 19 or 21. But a packet says itself how long it is,
//! so the next starts where it ends, as long as the input does not put it further
//! off than a packet lasts ([`place`]). Every place is held against the input and
//! not against the one before, so nothing adds up.

use allmedia_media::{AudioCodec, Codec, Container, MediaError, StreamDesc};
use cutlass_codec::StreamParams;
use cutlass_isobmff::{CodecId, SampleFormat, StreamParams as Params, Timescale};
use cutlass_ogg::{OPUS_RATE, OpusHead, packet_samples};

use crate::{
    files::Watch,
    input::{Found, Input, Opened, Samples, Step, Stop},
    job::Control,
    matroska::{self, Blocks, NS},
    tags::Said,
    timing::{Cut, NORMAL_RATE},
};

/// The samples of the shortest packet of Opus: 2.5 ms.
const SHORTEST: i64 = 120;

/// A packet and the samples it is made of.
pub(super) struct Sound {
    pub(super) bytes: Vec<u8>,
    /// Its first sample, on the clock of the input.
    pub(super) at: i64,
    /// How many of its samples count. Only of the last some may not.
    pub(super) lasts: i64,
    /// How many it has.
    pub(super) whole: i64,
}

pub(super) struct Packets<'a> {
    blocks: Box<dyn Blocks + 'a>,
    params: StreamParams,
    head: OpusHead,
    wrote: StreamDesc,
    said: Said,
    /// Where the last packet ends.
    due: Option<i64>,
    /// How many samples there were.
    total: i64,
}

impl<'a> Packets<'a> {
    /// Opens an input, whatever it is, for an output of the kind `out`.
    pub(super) fn open(input: &Input, out: Container, watch: &'a Watch<'a>) -> Result<Self, Stop> {
        let mut opened = matroska::open_sound(input, out, watch)?;
        let path = opened.blocks.path().to_path_buf();
        let holds: Vec<StreamDesc> = opened.tracks.iter().map(|t| t.wrote.clone()).collect();
        let unfit = |reason: &str| Stop::from(MediaError::unfit(&path, reason, holds.clone()));
        if opened.tracks.len() != 1 {
            return Err(unfit("it has other tracks beside its sound"));
        }
        let track = opened.tracks.remove(0);
        if track.wrote.codec != Codec::from(AudioCodec::Opus) {
            return Err(unfit("its audio is not Opus"));
        }
        let Ok(head) = OpusHead::parse(track.params.extradata(), 0) else {
            let reason = "it is damaged: the settings of its sound can't be read";
            return Err(MediaError::unreadable(&path, reason).into());
        };
        if track.params.channels() != Some(head.channels.into()) {
            let reason = "it is damaged: it gives its sound two different numbers of channels";
            return Err(MediaError::unreadable(&path, reason).into());
        }
        if head.mapping_family > 1 {
            return Err(unfit(
                "the channels of its sound are laid out in a way that can't be copied yet",
            ));
        }
        Ok(Self {
            blocks: opened.blocks,
            params: track.params,
            head,
            wrote: track.wrote,
            said: opened.said,
            due: None,
            total: 0,
        })
    }

    pub(super) fn params(&self) -> &StreamParams {
        &self.params
    }

    pub(super) fn wrote(&self) -> &StreamDesc {
        &self.wrote
    }

    pub(super) fn said(&self) -> &Said {
        &self.said
    }

    pub(super) fn unfit(&self, reason: &str) -> MediaError {
        MediaError::unfit(self.blocks.path(), reason, vec![self.wrote.clone()])
    }

    /// The next packet, or `None` at the end.
    pub(super) fn next(&mut self, control: &Control) -> Result<Option<Sound>, Stop> {
        let Some(block) = self.blocks.next(control)? else {
            if self.total > 0 && self.total <= i64::from(self.head.pre_skip) {
                let reason = "its sound is over before any of it is to be heard";
                return Err(self.unfit(reason).into());
            }
            return Ok(None);
        };
        let Some(whole) = packet_samples(&block.bytes).map(i64::from) else {
            let reason = "it is damaged: a packet of its sound can't be read";
            return Err(MediaError::unreadable(self.blocks.path(), reason).into());
        };
        let stated = block.lasts.map_or(whole, samples);
        let lasts = stated.clamp(1, whole);
        let at = place(samples(block.at), self.due, whole);
        self.due = Some(at.saturating_add(lasts));
        self.total = self.total.saturating_add(lasts);
        Ok(Some(Sound {
            bytes: block.bytes,
            at,
            lasts,
            whole,
        }))
    }

    /// The input as a copy into an MP4 takes it.
    pub(super) fn opened(self) -> Opened<'a> {
        let mut params = Params::audio(
            CodecId::Opus,
            Timescale(OPUS_RATE),
            OPUS_RATE,
            u16::from(self.head.channels),
            16,
            SampleFormat::Unknown,
        );
        params.sample_entry = *b"Opus";
        params.extradata = self.params.extradata().to_vec();
        Opened {
            movie_timescale: OPUS_RATE,
            tracks: vec![Found {
                params,
                // What no one is to hear lies before the time the input gives
                // its first packet.
                edits: vec![Cut {
                    duration: 0,
                    media_time: Some(self.head.pre_skip.into()),
                    rate: NORMAL_RATE,
                }],
                gapless: None,
                look: None,
                wrote: self.wrote.clone(),
            }],
            holds: vec![self.wrote.clone()],
            said: self.said.clone(),
            samples: Box::new(self),
        }
    }
}

impl Samples for Packets<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Step>, Stop> {
        let Some(sound) = Packets::next(self, control)? else {
            return Ok(None);
        };
        Ok(Some(Step::Sample {
            track: 0,
            packet: cutlass_isobmff::Packet {
                track_id: 1,
                payload: sound.bytes,
                dts: sound.at,
                pts: sound.at,
                duration: u32::try_from(sound.lasts).unwrap_or(0),
                timescale: Timescale(OPUS_RATE),
                keyframe: true,
            },
        }))
    }

    fn len(&self) -> u64 {
        Packets::len(self)
    }

    fn path(&self) -> &std::path::Path {
        self.blocks.path()
    }
}

impl Packets<'_> {
    pub(super) fn len(&self) -> u64 {
        self.blocks.len()
    }
}

/// Where a packet of so many samples starts that the input puts at `given`, when
/// the one before it ends at `due`.
///
/// What is missing between the two was made of packets as well, so it is a
/// multiple of the shortest there is, and that is longer than what was rounded.
fn place(given: i64, due: Option<i64>, whole: i64) -> i64 {
    let Some(due) = due else { return given };
    let hole = given.saturating_sub(due);
    if hole.saturating_abs() < whole {
        due
    } else if hole > 0 {
        due.saturating_add((hole.saturating_add(SHORTEST / 2) / SHORTEST).saturating_mul(SHORTEST))
    } else {
        given
    }
}

/// How many samples last so many nanoseconds, to the nearest.
fn samples(time: i64) -> i64 {
    let samples = i128::from(time) * i128::from(OPUS_RATE);
    let samples = (samples + i128::from(NS / 2)).div_euclid(i128::from(NS));
    i64::try_from(samples).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where packets of 960 samples end up that are given these milliseconds.
    fn places(given: &[i64]) -> Vec<i64> {
        let mut due = None;
        let places = given.iter().map(|ms| {
            let at = place(samples(ms * (NS / 1000)), due, 960);
            due = Some(at + 960);
            at
        });
        places.collect()
    }

    #[test]
    fn rounded_times_do_not_change_how_long_a_packet_lasts() {
        assert_eq!(places(&[0, 21, 39, 60, 81]), [0, 960, 1920, 2880, 3840]);
        // Of a stream that was cut out of another.
        assert_eq!(places(&[1007, 1027, 1046]), [48_336, 49_296, 50_256]);
    }

    #[test]
    fn a_hole_is_one() {
        assert_eq!(places(&[0, 20, 60, 80]), [0, 960, 2880, 3840]);
        assert_eq!(places(&[0, 21, 61, 80]), [0, 960, 2880, 3840]);
        assert_eq!(places(&[0, 20, 20]), [0, 960, 960]);
    }

    #[test]
    fn a_clock_that_is_a_little_off_is_kept_up_with() {
        // Each packet comes half a millisecond late: after 20 ms one is left
        // out, and not before.
        let given: Vec<i64> = (0..100).map(|n| n * 41 / 2).collect();
        let places = places(&given);
        let steps = places.windows(2).filter(|pair| pair[1] - pair[0] != 960);
        assert_eq!(steps.count(), 2);
        for (place, given) in places.iter().zip(&given) {
            assert!((place - given * 48).abs() <= 960 + 60, "{place} {given}");
        }
    }
}
