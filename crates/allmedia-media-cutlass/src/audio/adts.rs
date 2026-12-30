//! AAC into a raw AAC file: every frame as it is, behind a header of its own
//! (ADTS).
//!
//! The header has room for four kinds of AAC, thirteen rates and layouts of up
//! to eight channels, and for nothing else, not even for when the sound plays.
//! What does not fit is refused, and of the four kinds AAC-LC is taken.

use std::io::Write as _;

use allmedia_media::MediaError;
use cutlass_aac::{AacDecoder, AudioConfig};
use cutlass_adts::{AdtsMuxer, Muxer as _};
use cutlass_decode::{CodecError, CodecId, CodecParams, Packet};

use super::{
    Failed, Writer,
    sound::{Frame, Sound},
};
use crate::{NAME, files::Sink};

/// The samples in a frame. AAC knows frames of 960 as well, and the header has
/// no word for them.
const SAMPLES: usize = 1024;

/// The highest number the header has for a layout of channels: 7.1.
const MOST_CHANNELS: u8 = 7;

/// The most bytes in a frame: thirteen bits with those of the header.
const MOST_BYTES: usize = (1 << 13) - 1 - 7;

/// Readers know such a file by frames that follow each other, having nothing
/// else to go by. ffmpeg opens most files of one or two of them as something
/// else or not at all, and is sure from the third on.
const FEWEST: usize = 3;

/// So many bytes are put together before they are written.
const BATCH: usize = 32 * 1024;

/// Whether the track can be had as raw AAC, and its settings.
pub(super) fn look(sound: &Sound<'_>, first: &[Frame]) -> Result<AudioConfig, MediaError> {
    let settings = sound.settings()?;
    if settings.rate_index.is_none() || settings.frame_length != SAMPLES {
        return Err(sound.unfit("its sound is in frames that raw AAC has no word for"));
    }
    if !(1..=MOST_CHANNELS).contains(&settings.channel_config) {
        return Err(sound.unfit("raw AAC has no word for how its channels are laid out"));
    }
    // What the frames hold does not matter to a copy, as long as it is sound.
    // One of them is enough to tell, and a decoder that doesn't know something
    // in them has seen that they are.
    let mut decoder = AacDecoder::open(&super::sound::params(&settings.asc))
        .map_err(|error| MediaError::backend(NAME, error.to_string()))?;
    let is_sound = |frame: &Frame| {
        matches!(
            decoder.push_packet(&packet(frame.data.clone(), &settings)),
            Ok(_) | Err(CodecError::Unsupported { .. })
        )
    };
    if first.is_empty() {
        return Err(sound.unfit("it holds no sound"));
    }
    if first.len() < FEWEST {
        return Err(
            sound.unfit("it holds too little sound for a raw AAC file, which takes three frames")
        );
    }
    if !first.iter().any(is_sound) {
        return Err(sound.unreadable("its sound is damaged: none of its first frames is AAC"));
    }
    Ok(settings)
}

pub(super) fn packet(data: Vec<u8>, settings: &AudioConfig) -> Packet {
    let samples = i64::try_from(settings.frame_length).unwrap_or(0);
    Packet::audio(data, 0, samples, settings.sample_rate)
}

/// A raw AAC file while it is written.
pub(super) struct Frames {
    settings: AudioConfig,
    /// The frames that are not written yet. It has no way to let go of them,
    /// so there is a new one for every batch.
    batch: AdtsMuxer,
    sink: Sink,
}

impl Frames {
    pub(super) fn new(settings: AudioConfig, sink: Sink) -> Self {
        Self {
            settings,
            batch: AdtsMuxer::new(),
            sink,
        }
    }

    fn write(&mut self) -> Result<(), Failed> {
        self.sink.write_all(self.batch.bytes())?;
        self.batch = AdtsMuxer::new();
        Ok(())
    }
}

impl Writer for Frames {
    fn take(&mut self, frame: Frame) -> Result<(), Failed> {
        let size = frame.data.len();
        if !(1..=MOST_BYTES).contains(&size) {
            return Err(Failed::Damaged(format!(
                "its sound is damaged: a frame of it has {size} bytes"
            )));
        }
        let add = |batch: &mut AdtsMuxer| {
            if batch.bytes().is_empty() {
                let (rate, layout) = (self.settings.sample_rate, self.settings.layout.clone());
                batch.add_stream(CodecParams::audio(CodecId::Aac, rate, layout))?;
            }
            batch.write_packet(&packet(frame.data, &self.settings))
        };
        add(&mut self.batch).map_err(|error| Failed::Output(error.to_string()))?;
        if self.batch.bytes().len() >= BATCH {
            self.write()?;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Sink, Failed> {
        self.write()?;
        Ok(self.sink)
    }
}
