//! Opus, out of WebM, Matroska and Ogg, into Ogg and MP4.
//!
//! Nothing is decoded: every packet goes along byte for byte. What differs
//! between the containers is how they say when it is heard and how much of it is
//! not, and that is what this is about ([`packets`]). Ogg is read by [`ogg`],
//! which also gives its packets to [`crate::matroska`] for a WebM or an MKV.
//! Into an MP4 they go as the samples of [`crate::copy`], so a merge with the
//! picture of another file is the same job as always.
//!
//! # What is decoded and not heard
//!
//! An encoder puts some samples in front of the sound, mostly 312 of them, the
//! pre-skip. Its number is in the settings of the track (`OpusHead`, or `dOps`
//! in an MP4) and goes along in them. An Ogg file says nothing more of it, and an
//! MP4 has an edit list besides, which starts behind them.
//!
//! What is too much at the end is in no packet's own account. An Ogg file says it
//! with the position of its last page, a WebM with the padding of its last block,
//! and an MP4 with the length of its last sample. So the last packet is the only
//! one here that may last less than it says.
//!
//! # Several channels
//!
//! Mono and stereo need no word on which channel is which. Other sound has a
//! table in its settings (the mapping family). The one of Vorbis, for up to
//! eight channels, is copied as it is. Others are left to another backend, as no
//! file with one was at hand to test it.

mod ogg;
mod packets;
mod titled;

use std::rc::Rc;

use allmedia_media::{
    AudioCodec, Container, MediaError, MediaOutput, OpKind, OpSpec, Output, Progress, StreamDesc,
    StreamKind,
};
use cutlass_codec::{Packet, Timescale, Timestamp};
use cutlass_container::{Mux as _, MuxError, NewStream, TrackDuration};
use cutlass_ogg::{OPUS_PREROLL, OPUS_RATE, OggMux, OpusHead};

pub(crate) use self::ogg::open as open_ogg;
use self::{packets::Packets, titled::Titled};
use crate::{
    NAME,
    copy::Job,
    files::{Scratch, Sink, Watch, WriteFault},
    input::{Input, Opened, Stop},
    job::Control,
};

const CLOCK: Timescale = Timescale::new(OPUS_RATE);

/// Why an operation into an Ogg file is not taken, or `None` when it is.
/// Conversions have been refused before this is asked.
pub(crate) fn refusal(spec: &OpSpec) -> Option<String> {
    let of = |kind| spec.inputs.iter().filter(move |s| s.kind() == kind);
    if spec.inputs.is_empty() {
        return Some("The streams of the input are not known".into());
    }
    // The audio is taken out from beside anything, which is read past.
    let is_extract = spec.kind == OpKind::ExtractAudio;
    if spec.kind == OpKind::Merge
        || !is_extract && spec.inputs.len() > of(StreamKind::Audio).count()
    {
        return Some("Ogg holds audio only".into());
    }
    let Some(audio) = of(StreamKind::Audio).next() else {
        return Some("The input has no audio".into());
    };
    match audio.container {
        None => return Some("The container of the input is not known".into()),
        Some(Container::Ogg) if spec.kind == OpKind::JoinSegments => {
            return Some("Can't join pieces of Ogg yet".into());
        }
        Some(Container::WebM | Container::Mkv | Container::Ogg) => {}
        Some(from) => return Some(format!("Can't put {from} into Ogg yet")),
    }
    match audio.audio_codec() {
        Some(AudioCodec::Opus) => {}
        Some(other) => return Some(format!("Can't copy {other} audio into Ogg yet")),
        None => return Some("The audio codec is not known".into()),
    }
    let several = !is_extract && of(StreamKind::Audio).count() > 1;
    several.then(|| "Can't put more than one audio track in a file yet".into())
}

/// Whether an input of a copy into an MP4 is said to be one that is read here.
pub(crate) fn is_one(input: &Input) -> bool {
    let mut sound = input
        .streams
        .iter()
        .filter_map(|stream| (stream.kind() == StreamKind::Audio).then_some(stream.container));
    matches!(
        sound.next(),
        Some(Some(Container::WebM | Container::Mkv | Container::Ogg))
    )
}

/// Opens such an input.
pub(crate) fn open<'a>(
    input: &Input,
    out: Container,
    watch: &'a Watch<'a>,
) -> Result<Opened<'a>, Stop> {
    Ok(Packets::open(input, out, watch)?.opened())
}

/// The samples a player decodes before the first that is heard, by the settings
/// of a track.
pub(crate) fn pre_skip(settings: &[u8]) -> Option<u16> {
    Some(OpusHead::parse(settings, 0).ok()?.pre_skip)
}

/// How many packets before the one it goes to a player has to decode so that the
/// sound is right, when the shortest of them has so many samples.
pub(crate) fn roll(shortest: u32) -> u16 {
    let samples = u32::try_from(OPUS_PREROLL).unwrap_or(0);
    u16::try_from(samples.div_ceil(shortest.max(1))).unwrap_or(u16::MAX)
}

/// Runs a job whose output is Ogg on the calling thread.
pub(crate) fn run(job: &Job, control: &Control) -> Result<MediaOutput, MediaError> {
    let watch = Watch::new(control);
    let wrote = write(job, &watch).map_err(|stop| match stop {
        Stop::Failed(error) => error,
        Stop::SetsChange | Stop::LateTrack => {
            MediaError::backend(NAME, "it stopped for a reason that sound does not have")
        }
    })?;
    control.report(Progress::Fraction(1.0));
    Ok(MediaOutput::of(&job.out, vec![wrote]))
}

fn write(job: &Job, watch: &Watch<'_>) -> Result<StreamDesc, Stop> {
    let control = watch.control;
    let out = &job.out;
    let Some(input) = job.inputs.first() else {
        return Err(MediaError::backend(NAME, "there is no input").into());
    };
    // All that can speak against it at the start is looked at before there is
    // a file.
    let mut packets = Packets::open(input, out.container, watch)?;
    watch.expect(packets.len());
    let Some(mut next) = packets.next(control)? else {
        return Err(packets.unfit("it holds no media").into());
    };
    let start = next.at;

    let (scratch, file) = Scratch::beside(&out.path)?;
    let fault = WriteFault::default();
    let sink = Titled::new(Sink::new(file, Rc::clone(&fault)), packets.said());
    let mut mux = OggMux::new(sink);
    let failed = |error: &MuxError| unwritten(&fault, out, control, error);
    let stream = NewStream {
        params: packets.params().clone(),
        timescale: CLOCK,
        language: None,
    };
    let track = mux.add_stream(stream).map_err(|error| failed(&error))?;
    let mut end = 0;
    let mut is_cut = false;
    loop {
        let at = next.at.saturating_sub(start);
        if at != end || is_cut {
            // The positions of an Ogg file count samples, and nothing else can
            // stand for those that are missing.
            let reason = "its sound has a hole in it, which Ogg has no word for";
            return Err(packets.unfit(reason).into());
        }
        end += next.lasts;
        is_cut = next.lasts < next.whole;
        let packet = Timestamp::try_new(Some(at), Some(at), Some(next.lasts))
            .and_then(|time| Packet::try_new(track.get(), next.bytes, time, CLOCK, true))
            .map_err(|error| MediaError::backend(NAME, error.to_string()))?;
        mux.write_packet(&packet).map_err(|error| failed(&error))?;
        next = match packets.next(control)? {
            Some(next) => next,
            None => break,
        };
    }
    let whole = TrackDuration {
        track,
        timescale: CLOCK,
        ticks: end,
    };
    let finished = mux.finish(&[whole]);
    finished.map_err(|error| failed(error.reason()))?;
    let file = mux.into_inner().into_inner().into_file();
    let file = file.map_err(|error| match control.stopped() {
        true => MediaError::Cancelled,
        false => MediaError::io(&out.path, error),
    })?;
    drop(file);
    let wrote = packets.wrote().clone().in_container(out.container);
    // The input is closed before the output takes its name: it may be that.
    drop(packets);
    if control.stopped() {
        return Err(MediaError::Cancelled.into());
    }
    scratch.rename_onto(&out.path)?;
    Ok(wrote)
}

/// The error for a failure to write the output.
fn unwritten(fault: &WriteFault, out: &Output, control: &Control, error: &MuxError) -> MediaError {
    if control.stopped() {
        return MediaError::Cancelled;
    }
    match fault.borrow_mut().take() {
        Some(system) => MediaError::io(&out.path, system),
        None => MediaError::backend(NAME, error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use allmedia_media::VideoCodec;

    use super::*;

    fn opus(container: Container) -> StreamDesc {
        StreamDesc::audio(AudioCodec::Opus).in_container(container)
    }

    fn answer(kind: OpKind, inputs: Vec<StreamDesc>) -> Option<String> {
        refusal(&OpSpec::new(kind, inputs, Container::Ogg))
    }

    #[test]
    fn opus_goes_into_ogg_from_where_it_can_be_read() {
        use OpKind::{ExtractAudio, JoinSegments, Merge, Remux};
        let vp9 = || StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM);
        for from in [Container::WebM, Container::Mkv, Container::Ogg] {
            assert_eq!(answer(Remux, vec![opus(from)]), None);
            assert_eq!(answer(ExtractAudio, vec![vp9(), opus(from)]), None);
        }
        assert_eq!(answer(JoinSegments, vec![opus(Container::WebM)]), None);

        let no = |kind, inputs| answer(kind, inputs).expect("refused");
        assert_eq!(
            no(JoinSegments, vec![opus(Container::Ogg)]),
            "Can't join pieces of Ogg yet"
        );
        assert_eq!(
            no(Remux, vec![opus(Container::Mp4)]),
            "Can't put MP4 into Ogg yet"
        );
        let both = || vec![vp9(), opus(Container::WebM)];
        assert_eq!(no(Remux, both()), "Ogg holds audio only");
        assert_eq!(no(Merge, both()), "Ogg holds audio only");
        let vorbis = StreamDesc::audio(AudioCodec::Vorbis).in_container(Container::WebM);
        assert_eq!(
            no(Remux, vec![vorbis]),
            "Can't copy Vorbis audio into Ogg yet"
        );
        assert_eq!(
            no(Remux, vec![opus(Container::WebM), opus(Container::WebM)]),
            "Can't put more than one audio track in a file yet"
        );
        assert_eq!(no(ExtractAudio, vec![vp9()]), "The input has no audio");
        assert_eq!(no(Remux, vec![]), "The streams of the input are not known");
    }

    #[test]
    fn eighty_milliseconds_are_decoded_before_a_place_that_is_gone_to() {
        // Packets of 20, 60 and 2.5 ms.
        assert_eq!([960, 2880, 120].map(roll), [4, 2, 32]);
    }
}
