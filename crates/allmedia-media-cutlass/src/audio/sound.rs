//! The one track of sound a job reads, whatever file it is in.

use std::path::Path;

use allmedia_media::{Container, MediaError, StreamDesc};
use cutlass_aac::AudioConfig;
use cutlass_decode::{CodecError, CodecId, CodecParams};
use cutlass_isobmff::Gapless;

use crate::{
    files::Watch,
    input::{self, Found, Input, Known, Samples, Step, Stop},
    job::Control,
    tags::Said,
    timing::Cut,
};

/// One frame of AAC, without the header a raw file has before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Frame {
    pub(super) data: Vec<u8>,
    /// The time the input gives it, in ticks of the track.
    pub(super) at: i64,
    /// How long the input says it lasts, in the same.
    pub(super) lasts: u32,
}

/// The track while it is read.
pub(super) struct Sound<'a> {
    samples: Box<dyn Samples + 'a>,
    found: Found,
    movie_timescale: u32,
    holds: Vec<StreamDesc>,
    /// What the file says about itself.
    pub(super) said: Said,
}

impl<'a> Sound<'a> {
    /// Opens the input and finds its first track of sound. `out` is the kind
    /// of file it goes into.
    pub(super) fn open(
        input: &Input,
        out: Container,
        known: Known,
        watch: &'a Watch<'a>,
    ) -> Result<Self, Stop> {
        let mut opened = input::open(input, out, known, watch)?;
        if opened.tracks.len() != 1 {
            let path = opened.samples.path();
            return Err(MediaError::unfit(path, "it has no audio track", opened.holds).into());
        }
        Ok(Self {
            found: opened.tracks.remove(0),
            samples: opened.samples,
            movie_timescale: opened.movie_timescale,
            holds: opened.holds,
            said: opened.said.tidied(),
        })
    }

    /// The next frame, or `None` at the end.
    pub(super) fn next(&mut self, control: &Control) -> Result<Option<Frame>, Stop> {
        loop {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            match self.samples.next(control)? {
                None => return Ok(None),
                Some(Step::File(_)) => {}
                Some(Step::Sample { packet, .. }) => {
                    return Ok(Some(Frame {
                        data: packet.payload,
                        at: packet.dts,
                        lasts: packet.duration,
                    }));
                }
            }
        }
    }

    /// The size of the input in bytes.
    pub(super) fn len(&self) -> u64 {
        self.samples.len()
    }

    pub(super) fn path(&self) -> &Path {
        self.samples.path()
    }

    /// Ticks per second of the frames' times.
    pub(super) fn timescale(&self) -> u32 {
        self.found.params.timescale.get()
    }

    /// What of the track is played, if the input says so, and the ticks per
    /// second of how long.
    pub(super) fn cuts(&self) -> (&[Cut], u32) {
        (&self.found.edits, self.movie_timescale)
    }

    /// What an encoder put before and after the sound, in ticks of the track,
    /// if a note says so. There is none where there are cuts.
    pub(super) fn gapless(&self) -> Option<Gapless> {
        self.found.gapless
    }

    /// The error for sound that is in order and that nothing here takes.
    pub(super) fn unfit(&self, reason: impl Into<String>) -> MediaError {
        MediaError::unfit(self.path(), reason, self.holds.clone())
    }

    pub(super) fn unreadable(&self, reason: impl Into<String>) -> MediaError {
        MediaError::unreadable(self.path(), reason)
    }

    /// What the file says about how the sound is to be decoded. Only AAC-LC
    /// comes through here, which is what nearly all of it is.
    pub(super) fn settings(&self) -> Result<AudioConfig, MediaError> {
        AudioConfig::from_params(&params(&self.found.params.extradata)).map_err(|error| match error
        {
            CodecError::Unsupported { what } => self.unfit(unsupported(what)),
            error => self.unreadable(format!("the settings of its sound are damaged: {error}")),
        })
    }
}

/// AAC with these settings, as a decoder is told about it.
pub(super) fn params(settings: &[u8]) -> CodecParams {
    CodecParams {
        extra: settings.to_vec(),
        layout: None,
        sample_format: None,
        ..CodecParams::audio(CodecId::Aac, 0, cutlass_decode::ChannelLayout::stereo())
    }
}

/// Why sound that uses this is not taken.
pub(super) fn unsupported(what: &str) -> String {
    match what {
        "sbr" => "its sound is HE-AAC, and only AAC-LC is taken here".into(),
        "channel configuration" | "program config" => {
            "the channels of its sound are laid out in a way that is not read here".into()
        }
        other => format!("its sound is AAC with something that is not read here: {other}"),
    }
}
