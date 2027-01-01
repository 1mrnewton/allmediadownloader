//! AAC into MP3: decoded and encoded again.
//!
//! # How long it is
//!
//! An MP3 file is as long as its frames, and has a note for players about what
//! to leave out at its ends. Three things go into making that right:
//!
//! - An MP4 says which part of its sound is played, in an edit list or, from
//!   Apple's encoder, in a note (`iTunSMPB`). What an encoder put in front to
//!   get going is not, and is left out before the sound is encoded
//!   ([`Window`]).
//! - A stretch with nothing in it, where a piece of the stream went missing,
//!   is filled with silence, up to [`LONGEST_HOLE`]. What comes after it
//!   keeps its time.
//! - The MP3 encoder puts [`ENCODER_DELAY`] samples in front and fills up its
//!   last frame. Both numbers go into the header of the file, under a name
//!   that players know ([`KNOWN`]).
//!
//! # Damage
//!
//! A frame that can't be decoded becomes silence of the same length, into
//! which the frame before it fades. When more than half of them are like that
//! it is refused. That goes for a frame with something in it that the decoder
//! does not do as well, until there are enough of them to say that the sound is
//! of such a kind ([`Foreign`]).

use std::{
    io::{Seek as _, SeekFrom, Write as _},
    ops::Range,
};

use allmedia_media::MediaError;
use cutlass_aac::{AacDecoder, AudioConfig};
use cutlass_decode::{ChannelLayout, CodecError, Pcm};
use cutlass_encode::{AudioInput, Encoder as _, SideData};
use cutlass_isobmff::Gapless;
use cutlass_mp3::{
    ENCODER_DELAY, Mp3Encoder, Mp3EncoderConfig, Mp3Rate,
    header::{FrameHeader, Version, bitrates, classify_rate},
};
use cutlass_mp3_container::{CodecId, CodecParams, Mp3Mux, Mux as _, id3v2_tag_bytes};

use super::{
    Failed, Writer, adts,
    foreign::Foreign,
    sound::{Frame, Sound, params, unsupported},
};
use crate::{
    NAME,
    files::Sink,
    tags::id3,
    timing::{Cut, NORMAL_RATE},
};

/// The bitrate when none is asked for: as much as each frame needs, on the
/// scale from 0, the best, to 9 that LAME made common. With 2 it is hard to
/// tell from the original.
const QUALITY: u8 = 2;

/// The longest stretch without sound that is filled with silence, in seconds.
/// What is longer is closed up. And so is any, once more silence was put in
/// than this and all of the sound before it.
const LONGEST_HOLE: u64 = 10;

/// A step in the times up to this part of a second is rounding.
const ROUNDING: u64 = 20;

/// Where Cutlass puts its own name, in the words behind the frame count.
const NAME_AT: usize = 120;

/// The name that goes there instead. What a player leaves out at the ends is
/// written the way LAME came up with, and ffmpeg, and all that is built on it,
/// read it only under the name of LAME or their own. Without it a file begins
/// with 24 ms of nothing. The rest of the name still says who made it.
const KNOWN: &[u8; 9] = b"LAME-Cutl";

/// Whether the track can be converted, and its settings.
pub(super) fn look(sound: &Sound<'_>, first: &[Frame]) -> Result<AudioConfig, MediaError> {
    let settings = sound.settings()?;
    let channels = settings.layout.len();
    if channels > 2 {
        return Err(sound.unfit(format!(
            "its sound has {channels} channels, and MP3 has room for two"
        )));
    }
    if classify_rate(settings.sample_rate).is_none() {
        return Err(sound.unfit(format!(
            "its sound has {} samples a second, which MP3 does not know",
            settings.sample_rate
        )));
    }
    if Window::of(sound).is_none() {
        return Err(sound.unfit(
            "it plays its sound in several cuts or at a changed speed, which is not converted yet",
        ));
    }
    if first.is_empty() {
        return Err(sound.unfit("it holds no sound"));
    }
    let mut decoder = decoder(&settings).map_err(|words| MediaError::backend(NAME, words))?;
    let mut last = None;
    let mut decoded = false;
    let mut foreign = Foreign::default();
    for frame in first {
        let result = decoder.push_packet(&adts::packet(frame.data.clone(), &settings));
        foreign.saw(asks_for(&result));
        if let Some(what) = foreign.in_a_row() {
            return Err(sound.unfit(unsupported(what)));
        }
        match result {
            Ok(_) => decoded = true,
            Err(error) => last = Some(error),
        }
    }
    if let Some(what) = foreign.mostly() {
        return Err(sound.unfit(unsupported(what)));
    }
    match last {
        Some(error) if !decoded => Err(sound.unreadable(format!(
            "its sound is damaged: none of its first frames can be decoded ({error})"
        ))),
        _ => Ok(settings),
    }
}

/// What a frame has in it that the decoder does not do, or seems to have.
fn asks_for(result: &Result<Vec<f32>, CodecError>) -> Option<&'static str> {
    match result {
        Err(CodecError::Unsupported { what }) => Some(what),
        _ => None,
    }
}

fn decoder(settings: &AudioConfig) -> Result<AacDecoder, String> {
    AacDecoder::open(&params(&settings.asc)).map_err(|error| error.to_string())
}

/// The nearest bitrate that MP3 has at this rate; of two, the higher. Below
/// 32 000 samples a second it goes up to 160 kbit/s.
fn nearest(version: Version, asked: u32) -> u32 {
    let all = bitrates(version).into_iter();
    all.min_by_key(|kbps| (kbps.abs_diff(asked), u32::MAX - kbps))
        .unwrap_or(asked)
}

/// What of a track is played, as the file has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    /// The time in the track that is played first.
    start: Option<i64>,
    /// For how long, and in how many ticks a second that is. `None` is to the
    /// end.
    lasts: Option<(u64, u32)>,
}

impl Window {
    fn of(sound: &Sound<'_>) -> Option<Self> {
        let (cuts, movie) = sound.cuts();
        match sound.gapless() {
            Some(note) => Some(Self::noted(note, sound.timescale())),
            None => Self::cut(cuts, movie),
        }
    }

    /// By a note, which counts in the ticks of the track.
    fn noted(note: Gapless, timescale: u32) -> Self {
        Self {
            start: i64::try_from(note.priming).ok(),
            lasts: Some((note.valid, timescale)),
        }
    }

    /// By an edit list, whose lengths are in the ticks of the movie. `None`
    /// when it is more than one stretch, or not at its own speed. That a track
    /// begins late does not matter when there is nothing else.
    fn cut(cuts: &[Cut], movie: u32) -> Option<Self> {
        let mut played = cuts.iter().skip_while(|cut| cut.media_time.is_none());
        let first = played.next();
        if played.next().is_some() || first.is_some_and(|cut| cut.rate != NORMAL_RATE) {
            return None;
        }
        Some(Self {
            start: first.and_then(|cut| cut.media_time),
            lasts: first
                .filter(|cut| cut.duration > 0)
                .map(|cut| (cut.duration, movie)),
        })
    }
}

/// `ticks` of a clock in samples, to the nearest.
fn samples(ticks: i128, clock: u32, rate: u32) -> i128 {
    let clock = i128::from(clock.max(1));
    (ticks * i128::from(rate) + clock / 2).div_euclid(clock)
}

/// Sound that was decoded and is not encoded yet.
struct Held {
    sound: Vec<f32>,
    at: i64,
    /// How long the input says it lasts, in ticks.
    lasts: u32,
}

/// An MP3 file while it is written.
pub(super) struct Converter {
    settings: AudioConfig,
    timescale: u32,
    decoder: AacDecoder,
    encoder: Mp3Encoder,
    file: Mp3Mux<Sink>,
    /// What was written before anything else, if the input had words.
    tag: Vec<u8>,
    /// The samples that are played, counted from the first there is.
    played: Range<u64>,
    /// How many there were up to here.
    at: u64,
    /// How many of them went into the encoder.
    taken: u64,
    /// The silence that was put into holes, in samples.
    filled: u64,
    /// The last frame, until it is known whether another one follows: the
    /// last one of all may be shorter than it is.
    held: Option<Held>,
    frames: u64,
    damaged: u64,
    foreign: Foreign,
}

impl Converter {
    /// `first` is the first frame, whose time the others are counted from.
    pub(super) fn new(
        sound: &Sound<'_>,
        settings: &AudioConfig,
        first: Option<&Frame>,
        kbps: Option<u32>,
        tag: Vec<u8>,
        mut sink: Sink,
    ) -> Result<Self, Failed> {
        let rate = settings.sample_rate;
        let channels = settings.layout.len();
        let output = |error: String| Failed::Output(error);
        let (version, _) =
            classify_rate(rate).ok_or_else(|| output("a rate MP3 does not have".into()))?;
        let encoder = Mp3Encoder::new(Mp3EncoderConfig {
            sample_rate: rate,
            channels,
            rate: kbps.map_or(Mp3Rate::Variable(QUALITY), |kbps| {
                Mp3Rate::Constant(nearest(version, kbps))
            }),
        })
        .map_err(|error| output(error.to_string()))?;

        // Cutlass puts a tag of its own behind this one.
        sink.write_all(&tag)?;
        let mut file = Mp3Mux::new(sink);
        let count = u16::try_from(channels).unwrap_or(u16::MAX);
        file.add_stream(CodecParams::audio(CodecId::Mp3, rate, count))
            .and_then(|_| file.set_trim(ENCODER_DELAY, 0))
            .map_err(|error| output(error.to_string()))?;

        let window = Window::of(sound).unwrap_or(Window {
            start: None,
            lasts: None,
        });
        let begins = first.map_or(0, |frame| frame.at);
        let before = window.start.map_or(0, |start| {
            samples(
                i128::from(start) - i128::from(begins),
                sound.timescale(),
                rate,
            )
        });
        let start = u64::try_from(before).unwrap_or(0);
        let end = window.lasts.map_or(u64::MAX, |(lasts, clock)| {
            let lasts = samples(i128::from(lasts), clock, rate);
            start.saturating_add(u64::try_from(lasts).unwrap_or(u64::MAX))
        });
        Ok(Self {
            decoder: decoder(settings).map_err(Failed::Output)?,
            settings: settings.clone(),
            timescale: sound.timescale(),
            encoder,
            file,
            tag,
            played: start..end,
            at: 0,
            taken: 0,
            filled: 0,
            held: None,
            frames: 0,
            damaged: 0,
            foreign: Foreign::default(),
        })
    }

    /// The samples in a frame.
    fn frame(&self) -> u64 {
        u64::try_from(self.settings.frame_length).unwrap_or(0)
    }

    fn samples(&self, ticks: i64) -> u64 {
        let samples = samples(i128::from(ticks), self.timescale, self.settings.sample_rate);
        u64::try_from(samples).unwrap_or(0)
    }

    /// A frame of silence, into which what was there before fades.
    fn silence(&mut self) -> Vec<f32> {
        let faded = self.decoder.drain_pcm().ok().flatten();
        faded.unwrap_or_else(|| vec![0.0; self.settings.frame_length * self.settings.layout.len()])
    }

    /// Fills the stretch between a frame that was due at `last` and the one
    /// after it, as far as there is one.
    fn fill(&mut self, last: i64, next: i64) -> Result<(), Failed> {
        let step = self.samples(next.saturating_sub(last));
        let rate = u64::from(self.settings.sample_rate);
        let mut hole = step.saturating_sub(self.frame());
        let longest = LONGEST_HOLE * rate;
        let too_much = self.filled + hole.min(longest) > self.at + longest;
        if hole <= rate / ROUNDING || hole > longest || too_much {
            return Ok(());
        }
        self.filled += hole;
        while hole > 0 {
            let here = hole.min(self.frame());
            let silence = self.silence();
            self.encode(silence, here)?;
            hole -= here;
        }
        Ok(())
    }

    /// Encodes the first `count` samples of this, as far as they are played.
    fn encode(&mut self, mut sound: Vec<f32>, count: u64) -> Result<(), Failed> {
        let (begin, end) = (self.at, self.at + count);
        self.at = end;
        let from = begin.max(self.played.start).min(end);
        let to = end.min(self.played.end).max(from);
        if from == to {
            return Ok(());
        }
        self.taken += to - from;
        let channels = self.settings.layout.len();
        let place = |at: u64| usize::try_from(at - begin).unwrap_or(usize::MAX) * channels;
        sound.truncate(place(to));
        sound.drain(..place(from));
        // A decoder may go past full scale where the sound was loud, and the
        // encoder takes nothing past it.
        for sample in &mut sound {
            *sample = sample.clamp(-1.0, 1.0);
        }
        let layout: ChannelLayout = self.settings.layout.clone();
        let pcm = Pcm::from_f32(self.settings.sample_rate, layout, sound)
            .map_err(|error| Failed::Output(format!("{error:?}")))?;
        let packets = self.encoder.push(&AudioInput { pcm });
        self.write(packets).map(|_| ())
    }

    /// Writes frames of MP3, and says how much was put in after the sound, if
    /// they do.
    fn write(
        &mut self,
        packets: Result<Vec<cutlass_encode::Packet>, CodecError>,
    ) -> Result<u32, Failed> {
        let output = |error: String| Failed::Output(error);
        let mut padding = 0;
        for packet in packets.map_err(|error| output(error.to_string()))? {
            for side in &packet.side {
                if let SideData::Gapless {
                    trailing_padding, ..
                } = side
                {
                    padding = *trailing_padding;
                }
            }
            let packet = cutlass_mp3_container::Packet::audio(
                packet.data,
                packet.pts,
                packet.duration,
                packet.timescale,
            );
            self.file
                .write_packet(&packet)
                .map_err(|error| output(error.to_string()))?;
        }
        Ok(padding)
    }
}

impl Writer for Converter {
    fn take(&mut self, frame: Frame) -> Result<(), Failed> {
        if let Some(held) = self.held.take() {
            self.encode(held.sound, self.frame())?;
            self.fill(held.at, frame.at)?;
        }
        self.frames += 1;
        let packet = adts::packet(frame.data, &self.settings);
        let result = self.decoder.push_packet(&packet);
        self.foreign.saw(asks_for(&result));
        if let Some(what) = self.foreign.in_a_row() {
            return Err(Failed::Unfit(unsupported(what)));
        }
        let sound = match result {
            Ok(sound) if sound.iter().all(|sample| sample.is_finite()) => sound,
            _ => {
                self.damaged += 1;
                self.silence()
            }
        };
        self.held = Some(Held {
            sound,
            at: frame.at,
            lasts: frame.lasts,
        });
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Sink, Failed> {
        if let Some(held) = self.held.take() {
            let whole = self.frame();
            let lasts = self.samples(i64::from(held.lasts));
            let lasts = if lasts == 0 { whole } else { lasts.min(whole) };
            self.encode(held.sound, lasts)?;
        }
        if let Some(what) = self.foreign.often() {
            return Err(Failed::Unfit(unsupported(what)));
        }
        if self.damaged * 2 > self.frames {
            return Err(Failed::Damaged(format!(
                "its sound is damaged: {} of its {} frames can't be decoded",
                self.damaged, self.frames
            )));
        }
        if self.taken == 0 {
            return Err(Failed::Unfit("none of its sound is played".into()));
        }
        let tag = std::mem::take(&mut self.tag);
        let last = self.encoder.drain();
        let padding = self.write(last)?;
        let mut sink = self
            .file
            .set_trim(ENCODER_DELAY, padding)
            .and_then(|()| self.file.finish())
            .and_then(|()| self.file.into_inner())
            .map_err(|error| Failed::Output(error.to_string()))?;
        join_tags(&mut sink, &tag)?;
        rename_header(&mut sink)?;
        Ok(sink)
    }
}

/// Makes one of the tag with the words of the input and the one that Cutlass
/// writes for players that go by `iTunSMPB`.
fn join_tags(sink: &mut Sink, first: &[u8]) -> Result<(), Failed> {
    if first.is_empty() {
        return Ok(());
    }
    let at = u64::try_from(first.len()).unwrap_or(0);
    let mut head = [0; id3::HEAD];
    sink.read_back(at, &mut head)?;
    let len = id3v2_tag_bytes(&head).ok().flatten().unwrap_or(0);
    let mut second = vec![0; usize::try_from(len).unwrap_or(0)];
    sink.read_back(at, &mut second)?;
    if let Some(one) = id3::joined(first, &second) {
        sink.seek(SeekFrom::Start(0))?;
        sink.write_all(&one)?;
    }
    Ok(())
}

/// Puts the name that players know into the header of a finished file. Where
/// there is another one than Cutlass's it stays.
fn rename_header(sink: &mut Sink) -> Result<(), Failed> {
    let mut head = [0; 10];
    sink.read_back(0, &mut head)?;
    let start = id3v2_tag_bytes(&head).ok().flatten().unwrap_or(0);
    let mut raw = [0; 4];
    sink.read_back(start, &mut raw)?;
    let Ok(header) = FrameHeader::parse(raw) else {
        return Ok(());
    };
    let name = start + u64::try_from(raw.len() + header.side_info_bytes() + NAME_AT).unwrap_or(0);
    let mut written = [0; KNOWN.len()];
    sink.read_back(name, &mut written)?;
    if written.starts_with(b"Cutlass") {
        sink.seek(SeekFrom::Start(name))?;
        sink.write_all(KNOWN)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_one_stretch_at_its_own_speed() {
        let cut = |media_time, duration, rate| Cut {
            duration,
            media_time,
            rate,
        };
        let window = |start, lasts| Some(Window { start, lasts });
        assert_eq!(Window::cut(&[], 600), window(None, None));
        let played = cut(Some(1024), 500, NORMAL_RATE);
        assert_eq!(
            Window::cut(&[played], 600),
            window(Some(1024), Some((500, 600)))
        );
        // A length of zero is to the end, and what is empty before it is not
        // sound.
        let open = cut(Some(0), 0, NORMAL_RATE);
        let empty = cut(None, 90, NORMAL_RATE);
        assert_eq!(Window::cut(&[empty, open], 600), window(Some(0), None));
        assert_eq!(Window::cut(&[played, open], 600), None);
        assert_eq!(Window::cut(&[cut(Some(0), 9, NORMAL_RATE * 2)], 600), None);

        let note = Gapless {
            priming: 2112,
            remainder: 704,
            valid: 672_000,
        };
        let noted = window(Some(2112), Some((672_000, 48_000)));
        assert_eq!(Some(Window::noted(note, 48_000)), noted);
    }

    #[test]
    fn a_time_is_rounded_to_the_nearest_sample() {
        assert_eq!(samples(1000, 1000, 44_100), 44_100);
        assert_eq!(samples(1, 90_000, 44_100), 0);
        assert_eq!(samples(2, 90_000, 44_100), 1);
        assert_eq!(samples(-2, 90_000, 44_100), -1);
        assert_eq!(samples(5, 0, 8000), 40_000);
    }

    #[test]
    fn a_bitrate_goes_to_the_nearest_and_the_higher_of_two() {
        let (new, old) = (Version::Mpeg1, Version::Mpeg2);
        for (version, asked, wanted) in [
            (new, 128, 128),
            (new, 144, 160),
            (new, 143, 128),
            (new, 320, 320),
            (old, 320, 160),
            (old, 33, 32),
        ] {
            assert_eq!(nearest(version, asked), wanted, "{version:?}, {asked}");
        }
    }
}
