//! Sound for the tests: made here, encoded with Cutlass's own encoder, put into
//! every kind of file it is read from, and read back from what was made.

use std::{f64::consts::TAU, fs, path::Path};

use allmedia_media::{AudioCodec, Container, StreamDesc};
use cutlass_aac::{AacDecoder, AacEncoder};
use cutlass_decode::{ChannelLayout, CodecError, CodecId, CodecParams, Decoder as _, Output, Pcm};
use cutlass_encode::{AudioInput, Encoder as _, SideData};
use cutlass_isobmff::{
    CodecId as Named, Edit, FileBrand, IsoBmffMux, Mux as _, MuxOptions, Packet, SampleFormat,
    StreamParams, Timescale,
};
use cutlass_mp3::Mp3Decoder;
use cutlass_mp3_container::{Demux as _, Mp3Demux};

use super::ts;

/// The samples in a frame of AAC.
pub(crate) const FRAME: usize = 1024;

const RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Numbers that look random and are the same every time.
pub(crate) struct Dice(pub(crate) u64);

impl Dice {
    pub(crate) fn roll(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(crate) fn below(&mut self, end: usize) -> usize {
        usize::try_from(self.roll() >> 1).unwrap_or(0) % end.max(1)
    }
}

/// Tones that go up and down, another one for each channel, and a little
/// noise.
pub(crate) fn tones(rate: u32, channels: usize, samples: usize) -> Vec<f32> {
    let mut dice = Dice(0x5EED);
    let mut sound = Vec::with_capacity(samples * channels);
    for at in 0..samples {
        let time = at as f64 / f64::from(rate);
        for channel in 0..channels {
            let base = 330.0 * (channel + 1) as f64;
            let slow = 0.3 * (TAU * (base * time + 40.0 * (TAU * 0.7 * time).sin())).sin();
            let high = 0.1 * (TAU * 2_900.0 * time).sin();
            let noise = 0.02 * ((dice.roll() >> 40) as f64 / f64::from(1 << 23) - 1.0);
            sound.push((slow + high + noise) as f32);
        }
    }
    sound
}

/// AAC that was encoded here.
#[derive(Debug, Clone)]
pub(crate) struct Aac {
    pub(crate) rate: u32,
    pub(crate) channels: usize,
    pub(crate) frames: Vec<Vec<u8>>,
    /// The samples the encoder put in front.
    pub(crate) delay: usize,
    /// The samples that went in.
    pub(crate) samples: usize,
}

/// The layout with so many channels.
fn layout(channels: usize) -> ChannelLayout {
    let config = u8::try_from(if channels == 8 { 7 } else { channels }).expect("small");
    ChannelLayout::from_aac_config(config).expect("a layout")
}

impl Aac {
    pub(crate) fn of(rate: u32, channels: usize, sound: &[f32]) -> Self {
        let mut params = CodecParams::audio(CodecId::Aac, rate, layout(channels));
        params.bitrate = 64_000 * u32::try_from(channels).expect("few");
        params.bitrate = params
            .bitrate
            .min(rate * 3 * u32::try_from(channels).expect("few"));
        let mut encoder = AacEncoder::open(&params).expect("an encoder");
        let pcm = Pcm::from_f32(rate, layout(channels), sound.to_vec()).expect("sound");
        let mut packets = encoder.push(&AudioInput { pcm }).expect("encoded");
        packets.extend(encoder.drain().expect("drained"));
        let delay = packets
            .iter()
            .flat_map(|packet| &packet.side)
            .find_map(|side| match side {
                SideData::Gapless { encoder_delay, .. } => Some(*encoder_delay),
                _ => None,
            });
        Self {
            rate,
            channels,
            frames: packets.into_iter().map(|packet| packet.data).collect(),
            delay: delay.expect("a delay") as usize,
            samples: sound.len() / channels,
        }
    }

    /// So many seconds of [`tones`].
    pub(crate) fn tones(rate: u32, channels: usize, seconds: f64) -> Self {
        let samples = (f64::from(rate) * seconds) as usize;
        Self::of(rate, channels, &tones(rate, channels, samples))
    }

    /// What is played of it once it is decoded.
    pub(crate) fn decoded(&self) -> Vec<f32> {
        let mut params = CodecParams::audio(CodecId::Aac, self.rate, layout(self.channels));
        params.extra = self.settings(2);
        let mut decoder = AacDecoder::open(&params).expect("a decoder");
        let mut sound = Vec::new();
        for frame in &self.frames {
            let packet = cutlass_decode::Packet::audio(frame.clone(), 0, FRAME as i64, self.rate);
            sound.extend(decoder.push_packet(&packet).expect("decoded"));
        }
        sound.drain(..self.delay * self.channels);
        sound.truncate(self.samples * self.channels);
        sound
    }

    /// Whether a frame seems to hold something that the decoder does not do.
    pub(crate) fn asks_for_more(&self, frame: usize) -> bool {
        let mut params = CodecParams::audio(CodecId::Aac, self.rate, layout(self.channels));
        params.extra = self.settings(2);
        let mut decoder = AacDecoder::open(&params).expect("a decoder");
        let frame = self.frames[frame].clone();
        let packet = cutlass_decode::Packet::audio(frame, 0, FRAME as i64, self.rate);
        matches!(
            decoder.push_packet(&packet),
            Err(CodecError::Unsupported { .. })
        )
    }

    fn rate_index(&self) -> u8 {
        let index = RATES.iter().position(|rate| *rate == self.rate);
        u8::try_from(index.expect("a rate")).expect("small")
    }

    fn channel_config(&self) -> u8 {
        u8::try_from(if self.channels == 8 { 7 } else { self.channels }).expect("small")
    }

    /// The two bytes an MP4 describes it with, as `kind` of AAC.
    pub(crate) fn settings(&self, kind: u8) -> Vec<u8> {
        let (rate, channels) = (self.rate_index(), self.channel_config());
        vec![kind << 3 | rate >> 1, rate << 7 | channels << 3]
    }

    /// As a raw AAC file, or what a transport stream has of it.
    pub(crate) fn raw(&self) -> Vec<u8> {
        self.frames.iter().flat_map(|f| self.framed(f)).collect()
    }

    /// One frame with its header.
    pub(crate) fn framed(&self, frame: &[u8]) -> Vec<u8> {
        let (rate, channels) = (self.rate_index(), self.channel_config());
        let size = u16::try_from(frame.len() + 7).expect("small");
        let [high, low] = size.to_be_bytes();
        let mut bytes = vec![
            0xFF,
            0xF1,
            1 << 6 | rate << 2 | channels >> 2,
            channels << 6 | high >> 3,
            high << 5 | low >> 3,
            low << 5 | 0x1F,
            0xFC,
        ];
        bytes.extend(frame);
        bytes
    }

    /// As an M4A, described by `settings`. When `trimmed`, it says what of it
    /// is played, as an encoder does.
    pub(crate) fn m4a(&self, settings: Vec<u8>, trimmed: bool, to: &Path) {
        let channels = u16::try_from(self.channels).expect("few");
        let mut params = StreamParams::audio(
            Named::Aac,
            Timescale(self.rate),
            self.rate,
            channels,
            16,
            SampleFormat::Unknown,
        );
        params.track_id = 1;
        params.sample_entry = *b"mp4a";
        params.extradata = settings;
        let options = MuxOptions {
            brand: FileBrand::M4a,
            movie_timescale: Some(self.rate),
            ..MuxOptions::default()
        };
        let mut mux = IsoBmffMux::new(std::io::Cursor::new(Vec::new()), options);
        let track = mux.add_stream(&params).expect("a track");
        for (at, frame) in (0i64..).zip(&self.frames) {
            mux.write_packet(&Packet {
                track_id: track,
                payload: frame.clone(),
                dts: at * FRAME as i64,
                pts: at * FRAME as i64,
                duration: FRAME as u32,
                timescale: Timescale(self.rate),
                keyframe: true,
            })
            .expect("a frame");
        }
        if trimmed {
            let edit = Edit {
                segment_duration: self.samples as u64,
                media_time: Some(self.delay as i64),
                media_rate: 0x0001_0000,
            };
            mux.set_edits(track, vec![edit]).expect("an edit");
        }
        let bytes = mux.finish_into().expect("finished").into_inner();
        fs::write(to, bytes).expect("write");
    }

    /// As an M4A that says what of it is played in a note, and has no edits:
    /// the way of Apple's encoder.
    pub(crate) fn m4a_with_note(&self, to: &Path) {
        self.m4a(self.settings(2), false, to);
        let after = self.frames.len() * FRAME - self.delay - self.samples;
        let note = format!(
            " 00000000 {:08X} {after:08X} {:016X} 00000000 00000000",
            self.delay, self.samples
        );
        let boxed = |kind: &[u8; 4], parts: &[&[u8]]| {
            let inside = parts.concat();
            let size = u32::try_from(inside.len() + 8).expect("small");
            [&size.to_be_bytes()[..], kind, &inside].concat()
        };
        let item = [
            boxed(b"mean", &[&[0; 4], b"com.apple.iTunes"]),
            boxed(b"name", &[&[0; 4], b"iTunSMPB"]),
            boxed(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], note.as_bytes()]),
        ]
        .concat();
        let list = boxed(b"ilst", &[&boxed(b"----", &[&item])]);
        let handler = boxed(b"hdlr", &[&[0; 8], b"mdirappl", &[0; 9]]);
        let user = boxed(b"udta", &[&boxed(b"meta", &[&[0; 4], &handler, &list])]);

        // The description is the last box of the file, so nothing moves when
        // it grows.
        let mut bytes = fs::read(to).expect("read");
        let kind = bytes.windows(4).rposition(|at| at == b"moov");
        let start = kind.expect("a description") - 4;
        let size = u32::try_from(bytes.len() - start).expect("small");
        assert_eq!(bytes[start..start + 4], size.to_be_bytes(), "the last box");
        let size = size + u32::try_from(user.len()).expect("small");
        bytes[start..start + 4].copy_from_slice(&size.to_be_bytes());
        bytes.extend(user);
        fs::write(to, bytes).expect("write");
    }

    /// As a transport stream with nothing else in it.
    pub(crate) fn ts(&self) -> Vec<u8> {
        self.ts_with_hole(0, 0.0)
    }

    /// The same with `seconds` of nothing in front of one of the frames.
    pub(crate) fn ts_with_hole(&self, before: i64, seconds: f64) -> Vec<u8> {
        let hole = (seconds * ts::SECOND as f64) as i64;
        let mut stream = [
            ts::programs(&[(1, ts::PMT)]),
            ts::program(ts::PMT, 1, &[(ts::AAC, ts::SOUND)]),
        ]
        .concat();
        let mut count = 0;
        for (at, frame) in (0i64..).zip(&self.frames) {
            let time = ts::SECOND + at * FRAME as i64 * ts::SECOND / i64::from(self.rate);
            let time = if at < before { time } else { time + hole };
            let packet = ts::pes(0xC0, time, &self.framed(frame));
            stream.extend(ts::packets(ts::SOUND, &packet, &mut count));
        }
        stream
    }
}

/// The frames of a raw AAC file, each with the settings in its header: the
/// kind of AAC, the rate and the channels.
pub(crate) fn unframed(bytes: &[u8]) -> Vec<((u8, u32, u8), Vec<u8>)> {
    let mut frames = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        assert_eq!((rest[0], rest[1]), (0xFF, 0xF1), "frame {}", frames.len());
        let size =
            usize::from(rest[3] & 3) << 11 | usize::from(rest[4]) << 3 | usize::from(rest[5] >> 5);
        assert_eq!(rest[6] & 3, 0, "one block in a frame");
        let settings = (
            (rest[2] >> 6) + 1,
            RATES[usize::from(rest[2] >> 2 & 0xF)],
            (rest[2] & 1) << 2 | rest[3] >> 6,
        );
        frames.push((settings, rest[7..size].to_vec()));
        rest = &rest[size..];
    }
    frames
}

pub(crate) fn mp3() -> StreamDesc {
    StreamDesc::audio(AudioCodec::Mp3).in_container(Container::Mp3)
}

/// What an MP3 file holds.
#[derive(Debug, Clone)]
pub(crate) struct Mp3 {
    pub(crate) rate: u32,
    pub(crate) channels: usize,
    /// The bitrate of each frame, in kbit/s.
    pub(crate) kbps: Vec<u32>,
    /// What is to be heard: the sound, less what its header says to leave out.
    pub(crate) sound: Vec<f32>,
}

impl Mp3 {
    pub(crate) fn samples(&self) -> usize {
        self.sound.len() / self.channels
    }

    /// How many samples there are to be heard, by the header.
    pub(crate) fn length(path: &Path) -> u64 {
        let demux = Mp3Demux::open(fs::File::open(path).expect("open")).expect("an MP3");
        assert!(demux.duration_exact());
        let trim = demux.streams()[0]
            .trim
            .expect("a word on what to leave out");
        let all = demux.duration().expect("a length");
        let left_out = trim.encoder_delay + trim.trailing_padding;
        u64::try_from(all).expect("a length") - u64::from(left_out)
    }

    /// Its frames as they are in the file.
    pub(crate) fn frames(path: &Path) -> Vec<Vec<u8>> {
        let file = fs::File::open(path).expect("open");
        let mut demux = Mp3Demux::open(file).expect("an MP3");
        let next = || demux.next_packet().ok().flatten().map(|packet| packet.data);
        std::iter::from_fn(next).collect()
    }

    pub(crate) fn read(path: &Path) -> Self {
        let file = fs::File::open(path).expect("open");
        let mut demux = Mp3Demux::open(file).expect("an MP3");
        let stream = demux.streams()[0].clone();
        let trim = stream.trim.expect("a word on what to leave out");
        let promised = demux.duration().filter(|_| demux.duration_exact());
        let (rate, channels) = (
            stream.params.sample_rate,
            usize::from(stream.params.channels),
        );
        let params = CodecParams::audio(CodecId::Mp3, rate, layout(channels));
        let mut decoder = Mp3Decoder::open(&params).expect("a decoder");
        let mut mp3 = Self {
            rate,
            channels,
            kbps: Vec::new(),
            sound: Vec::new(),
        };
        let mut lasts = 0;
        while let Some(packet) = demux.next_packet().expect("a frame") {
            lasts = packet.pts + packet.duration;
            let head = [
                packet.data[0],
                packet.data[1],
                packet.data[2],
                packet.data[3],
            ];
            let head = cutlass_mp3::header::FrameHeader::parse(head).expect("a header");
            mp3.kbps.push(head.bitrate_kbps);
            let packet = cutlass_decode::Packet::audio(
                packet.data,
                packet.pts,
                packet.duration,
                packet.timescale,
            );
            for output in decoder.push(&packet).expect("decoded") {
                if let Output::Audio(audio) = output {
                    mp3.sound.extend(audio.pcm.as_f32().expect("floats"));
                }
            }
        }
        assert_eq!(promised, Some(lasts), "as long as its header says");
        let before = (trim.encoder_delay + 529) as usize * mp3.channels;
        let whole = usize::try_from(lasts).expect("small");
        let kept = whole - (trim.encoder_delay + trim.trailing_padding) as usize;
        mp3.sound.drain(..before);
        // The encoder fills up its last frame until a decoder has all.
        assert!(mp3.sound.len() >= kept * mp3.channels);
        mp3.sound.truncate(kept * mp3.channels);
        mp3
    }
}

/// How far below `wanted` the difference to `got` is, in decibels.
pub(crate) fn below(wanted: &[f32], got: &[f32]) -> f64 {
    let square = |sum: f64, value: f64| sum + value * value;
    let all = wanted.iter().map(|w| f64::from(*w)).fold(0.0, square);
    let difference = wanted.iter().zip(got).map(|(w, g)| f64::from(w - g));
    10.0 * (all / difference.fold(0.0, square).max(1e-12)).log10()
}
