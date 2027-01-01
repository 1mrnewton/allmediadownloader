//! Sound on its own: AAC into a raw AAC file as it is, AAC into MP3, and MP3
//! as it is.
//!
//! The rest of the crate copies tracks into MP4 files. The two kinds of file
//! here hold one track of sound and nothing around it, so they have a way of
//! their own:
//!
//! - [`sound`] reads the one track, from MP4, fragmented MP4, MPEG-TS or a raw
//!   AAC file, and says what its settings are.
//! - [`adts`] writes its frames into a raw AAC file. Nothing is decoded.
//! - [`convert`] decodes them and writes MP3.
//! - [`foreign`] tells damaged frames from frames of a kind not taken.
//! - [`mp3`] copies a file that is MP3 already.
//! - [`raw`] reads raw AAC files, for the above and for the copy into M4A.
//!
//! # What is found out when
//!
//! An operation says that a file holds AAC, and not which kind, how many
//! channels, or at what rate. [`refusal`] answers from what the operation says
//! and opens no file. The file is looked at when the work starts, and that
//! means its settings and its first [`LOOK`] frames, because what doubles the
//! rate in HE-AAC may be in the frames alone. What can't be done here is then
//! [`MediaError::InputUnfit`], before there is a file for the output, and the
//! caller can go on to the next backend.

mod adts;
mod convert;
mod foreign;
pub(crate) mod mp3;
pub(crate) mod raw;
mod sound;

use std::{io, path::Path, rc::Rc};

use allmedia_media::{
    AudioCodec, Container, MediaError, MediaOp, MediaOutput, OpKind, OpSpec, Output, Progress,
    StreamDesc, StreamKind,
};

use self::sound::{Frame, Sound};
use crate::{
    NAME,
    files::{Scratch, Sink, Watch, WriteFault},
    input::{Input, Known, Stop, Take},
    job::Control,
    tags::id3,
    ts::Place,
};

/// So many frames are looked at before anything is written.
const LOOK: usize = 16;

/// The bitrates MP3 is made at, in kbit/s.
const KBPS: std::ops::RangeInclusive<u32> = 32..=320;

/// Whether an operation makes one of the files that are written here.
pub(crate) fn is_one(spec: &OpSpec) -> bool {
    spec.kind == OpKind::ExtractAudio
        && (spec.convert.is_some() || matches!(spec.out, Container::Aac | Container::Mp3))
}

/// Why such an operation is not taken, or `None` when it is.
pub(crate) fn refusal(spec: &OpSpec) -> Option<String> {
    let out = spec.out;
    if let Some(target) = spec.convert {
        if target.codec != AudioCodec::Mp3 {
            return Some(format!("Can't convert audio to {} yet", target.codec));
        }
        if out != Container::Mp3 {
            return Some(format!("Can't put MP3 audio into {out} files yet"));
        }
        if let Some(asked) = target.bitrate_kbps.filter(|asked| !KBPS.contains(asked)) {
            let (least, most) = KBPS.into_inner();
            return Some(format!(
                "MP3 is made at {least} to {most} kbit/s, not {asked}"
            ));
        }
    }
    if spec.inputs.is_empty() {
        return Some("The streams of the input are not known".into());
    }
    // Only the first audio stream is taken. The rest is read past, whatever
    // it is.
    let Some(audio) = spec.inputs.iter().find(|s| s.kind() == StreamKind::Audio) else {
        return Some("The input has no audio".into());
    };
    let Some(container) = audio.container else {
        return Some("The container of the input is not known".into());
    };
    let Some(codec) = audio.audio_codec() else {
        return Some("The audio codec is not known".into());
    };
    let is_read = match codec {
        AudioCodec::Aac => matches!(
            container,
            Container::Mp4 | Container::M4a | Container::Ts | Container::Aac
        ),
        AudioCodec::Mp3 => container == Container::Mp3,
        other if spec.convert.is_some() => {
            return Some(format!("Can't convert {other} audio yet"));
        }
        other => return Some(format!("Can't copy {other} audio yet")),
    };
    if !is_read {
        return Some(format!("Can't read {codec} audio from {container} yet"));
    }
    let is_held = match out {
        Container::Aac => codec == AudioCodec::Aac,
        _ => codec == AudioCodec::Mp3 || spec.convert.is_some(),
    };
    (!is_held).then(|| format!("{out} files can't hold {codec} audio"))
}

/// What is made of the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    /// Its frames go into a raw AAC file.
    Frames,
    /// It becomes MP3, at this bitrate if one was asked for.
    Mp3(Option<u32>),
    /// It is an MP3 file, and stays as it is.
    Copy,
}

/// One such operation.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    input: Input,
    out: Output,
    work: Work,
}

/// The job for an operation [`refusal`] has nothing against.
pub(crate) fn job(op: MediaOp) -> Option<Job> {
    let MediaOp::ExtractAudio {
        input,
        out,
        convert,
    } = op
    else {
        return None;
    };
    let mut codecs = input.streams.iter().filter_map(StreamDesc::audio_codec);
    let work = match (out.container, codecs.next()?) {
        (Container::Aac, _) => Work::Frames,
        (_, AudioCodec::Mp3) => Work::Copy,
        _ => Work::Mp3(convert?.bitrate_kbps),
    };
    Some(Job {
        input: Input {
            paths: vec![input.path],
            streams: input.streams,
            take: Take::FirstAudio,
            bare_pieces: false,
        },
        out,
        work,
    })
}

/// Does the job on the calling thread.
pub(crate) fn run(job: &Job, control: &Control) -> Result<MediaOutput, MediaError> {
    let watch = Watch::new(control);
    let wrote = match job.work {
        Work::Copy => mp3::copy(job, &watch)?,
        _ => {
            // The sound of a transport stream may turn up late, and then all
            // of it is looked through for it.
            let attempt = |late| {
                let place = Place::Description;
                attempt(job, Known { place, late }, &watch)
            };
            let done = match attempt(false) {
                Err(Stop::LateTrack) => attempt(true),
                other => other,
            };
            done.map_err(|stop| match stop {
                Stop::Failed(error) => error,
                Stop::SetsChange | Stop::LateTrack => {
                    MediaError::backend(NAME, "it stopped twice for one reason")
                }
            })?
        }
    };
    control.report(Progress::Fraction(1.0));
    Ok(MediaOutput::of(&job.out, vec![wrote]))
}

/// What the frames of a track go into.
trait Writer {
    fn take(&mut self, frame: Frame) -> Result<(), Failed>;

    /// Writes what is left, and gives the file back.
    fn finish(self: Box<Self>) -> Result<Sink, Failed>;
}

/// Why a writer can't go on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failed {
    /// The sound is damaged.
    Damaged(String),
    /// The sound is in order, and not taken here.
    Unfit(String),
    /// The output could not be written. If it was not the file system that
    /// said so, these are the words of the one that did.
    Output(String),
}

impl From<io::Error> for Failed {
    fn from(error: io::Error) -> Self {
        Self::Output(error.to_string())
    }
}

fn attempt(job: &Job, known: Known, watch: &Watch<'_>) -> Result<StreamDesc, Stop> {
    let control = watch.control;
    let mut sound = Sound::open(&job.input, job.out.container, known, watch)?;

    // Everything that can speak against it is looked at before there is a
    // file.
    let mut first = Vec::new();
    while first.len() < LOOK
        && let Some(frame) = sound.next(control)?
    {
        first.push(frame);
    }
    let settings = match job.work {
        Work::Frames => adts::look(&sound, &first)?,
        _ => convert::look(&sound, &first)?,
    };
    watch.expect(sound.len());

    let (scratch, file) = Scratch::beside(&job.out.path)?;
    let fault = WriteFault::default();
    let failed = |sound: &Sound<'_>, failed| match failed {
        Failed::Damaged(reason) => sound.unreadable(reason),
        Failed::Unfit(reason) => sound.unfit(reason),
        Failed::Output(words) => unwritten(&fault, &job.out.path, control, words),
    };
    let sink = Sink::new(file, Rc::clone(&fault));
    // What the input says about itself. Raw AAC has no place for it.
    let tag = id3::new(&sound.said);
    let mut writer: Box<dyn Writer> = match job.work {
        Work::Mp3(kbps) => Box::new(
            convert::Converter::new(&sound, &settings, first.first(), kbps, tag, sink)
                .map_err(|error| failed(&sound, error))?,
        ),
        _ => Box::new(adts::Frames::new(settings, sink)),
    };
    for frame in first {
        writer.take(frame).map_err(|error| failed(&sound, error))?;
    }
    while let Some(frame) = sound.next(control)? {
        writer.take(frame).map_err(|error| failed(&sound, error))?;
    }
    let sink = writer.finish().map_err(|error| failed(&sound, error))?;
    let wrote = StreamDesc::audio(match job.work {
        Work::Frames => AudioCodec::Aac,
        _ => AudioCodec::Mp3,
    });
    // The input is closed before the output takes its name: it may be that.
    drop(sound);
    keep(scratch, sink, &job.out.path, control)?;
    Ok(wrote.in_container(job.out.container))
}

/// Gives a file that is whole the name of the output.
fn keep(scratch: Scratch, sink: Sink, out: &Path, control: &Control) -> Result<(), MediaError> {
    let file = sink.into_file();
    if control.stopped() {
        return Err(MediaError::Cancelled);
    }
    drop(file.map_err(|error| MediaError::io(out, error))?);
    scratch.rename_onto(out)
}

/// The error for a failure to write the output.
fn unwritten(fault: &WriteFault, out: &Path, control: &Control, words: String) -> MediaError {
    if control.stopped() {
        return MediaError::Cancelled;
    }
    match fault.borrow_mut().take() {
        Some(system) => MediaError::io(out, system),
        None => MediaError::backend(NAME, words),
    }
}
