//! A media backend written on Cutlass's container crates: the MP4, WebM and
//! Matroska work of a download done in pure Rust, with no external program.
//!
//! [`CutlassBackend`] implements [`allmedia_media::MediaBackend`] under the
//! name `cutlass`. It copies streams from one file into another without
//! decoding them. Into a plain MP4 or M4A, from MP4 files and MPEG transport
//! streams:
//!
//! - **Merge**: one video file (H.264, HEVC or AV1) and one AAC audio file,
//!   plain or fragmented, into one MP4.
//! - **Join segments**: the init piece and the fragmented MP4 pieces of an
//!   HLS or DASH stream into one MP4, or the MPEG-TS pieces of an HLS stream
//!   (H.264 or HEVC with AAC).
//! - **Remux**: a fragmented MP4 into a plain one, or an MPEG-TS file into
//!   an MP4.
//! - **Extract audio**: the AAC track of an MP4 into an M4A, unconverted.
//! - **Tag**: a title, an artist, an album, a date, a comment and a cover into a
//!   finished MP4 or M4A, and into an MP3.
//!
//! Into WebM, from WebM and Matroska files: VP8, VP9 and AV1 with Opus and
//! Vorbis. Into Matroska (MKV) the same, and H.264, HEVC and AAC beside them,
//! also from MP4 files. A merge, a remux, the pieces of a WebM stream, and the
//! sound of a file alone.
//!
//! Opus goes from WebM, Matroska and Ogg files into all three of them and into an
//! MP4, packet for packet. What an input says about itself, its title above all,
//! goes along with every copy.
//!
//! And sound on its own, out of an MP4, an MPEG-TS file or a raw AAC file:
//!
//! - **Raw AAC**: the frames of AAC-LC as they are.
//! - **MP3**: AAC-LC decoded and encoded again, or an MP3 file as it is.
//!
//! Everything else gets a reason in plain words from
//! [`supports`](allmedia_media::MediaBackend::supports): VP9 into an MP4,
//! subtitles, any other conversion. The answer comes from the operation's shape
//! alone; no file is opened to give it. Sound that turns out to be of a kind that
//! can't be taken, HE-AAC for instance, is [`MediaError::InputUnfit`] before
//! anything is written.
//!
//! ```
//! use allmedia_media::{
//!     AudioCodec, Container, MediaBackend, OpKind, OpSpec, StreamDesc, Support, VideoCodec,
//! };
//! use allmedia_media_cutlass::CutlassBackend;
//!
//! let backend = CutlassBackend::new();
//! let merge = OpSpec::new(
//!     OpKind::Merge,
//!     vec![
//!         StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4),
//!         StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a),
//!     ],
//!     Container::Mp4,
//! );
//! assert_eq!(backend.supports(&merge), Support::Yes);
//!
//! let mut webm = OpSpec::new(
//!     OpKind::Merge,
//!     vec![
//!         StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM),
//!         StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM),
//!     ],
//!     Container::WebM,
//! );
//! assert_eq!(backend.supports(&webm), Support::Yes);
//! webm.out = Container::Mp4;
//! assert_eq!(
//!     backend.supports(&webm),
//!     Support::no("Can't put WebM into an MP4 yet")
//! );
//! ```
//!
//! # How a run goes
//!
//! The copy runs on a thread of its own, so the future `run` returns never
//! blocks the thread that polls it, and needs no async runtime. The output
//! is written to a temporary file beside its final place and renamed when
//! it is whole. A cancel is seen between two samples and inside every read;
//! the run then removes the temporary file and returns
//! [`MediaError::Cancelled`]. Dropping the future does the same.
//!
//! What an MP4 keeps of an input: every sample byte for byte, each
//! track's codec configuration, timescale, language and colour tags, which way
//! up its picture is and the shape of its pixels, the decode order and the
//! time every sample is shown. HEVC is written as `hvc1`, the name Apple's
//! players open, with its parameter sets in the track's description; where they
//! change part-way that would not be true, and it is `hev1`. Where the times of a
//! stream's pieces do not join up they are mended for all tracks together,
//! so that picture and sound stay in step; the README has the rule. What
//! changes is the layout: one index at the end of the file and the media in
//! one piece before it. The start of `src/matroska.rs` has the same for WebM and
//! Matroska.
//!
//! Protected media is recognised and refused by name. Nothing here
//! decrypts.

mod audio;
mod boxes;
mod clock;
mod copy;
mod entry;
mod fault;
mod files;
mod gapless;
mod heads;
mod hevc;
mod input;
mod job;
mod language;
mod matroska;
mod mp4;
mod opus;
mod support;
mod tags;
mod timing;
mod ts;

use allmedia_media::{
    BoxFuture, CancelToken, Container, MediaBackend, MediaError, MediaOp, MediaOutput, OpSpec,
    ProgressSink, Support, Unsupported,
};

use crate::{
    copy::Job,
    input::{Input, Take},
};

/// The backend's name, as a router and the settings know it.
const NAME: &str = "cutlass";

/// The copies of a download on Cutlass's readers and writers.
///
/// It holds nothing: make one and hand it to a
/// [`MediaRouter`](allmedia_media::MediaRouter).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CutlassBackend;

impl CutlassBackend {
    pub fn new() -> Self {
        Self
    }
}

impl MediaBackend for CutlassBackend {
    fn name(&self) -> &'static str {
        NAME
    }

    fn supports(&self, op: &OpSpec) -> Support {
        support::supports(op)
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            // Asked directly for something it says no to, it says no again.
            let spec = op.spec();
            if let Support::No { reason } = support::supports(&spec) {
                return Err(Unsupported::by(NAME, spec, reason).into());
            }
            let unknown =
                || MediaError::backend(NAME, "an operation was taken that is not written");
            if audio::is_one(&spec) {
                let job = audio::job(op).ok_or_else(unknown)?;
                return job::start(move |control| audio::run(&job, control), progress, cancel)?
                    .await;
            }
            if let MediaOp::Tag {
                input,
                out,
                tags: text,
                cover,
            } = op
            {
                let job = tags::Job {
                    input: input.path,
                    streams: input.streams,
                    out,
                    text,
                    cover,
                };
                return job::start(move |control| tags::run(&job, control), progress, cancel)?
                    .await;
            }
            let job = job(op).ok_or_else(unknown)?;
            let run = match job.out.container {
                Container::WebM | Container::Mkv => matroska::run,
                Container::Ogg => opus::run,
                _ => copy::run,
            };
            job::start(move |control| run(&job, control), progress, cancel)?.await
        })
    }
}

/// The copy an operation asks for, or `None` for one this backend does not
/// do; [`support::supports`] has refused those before this is asked.
fn job(op: MediaOp) -> Option<Job> {
    let whole = |input: allmedia_media::Input, take| Input {
        paths: vec![input.path],
        streams: input.streams,
        take,
        bare_pieces: false,
    };
    match op {
        MediaOp::Merge {
            video, audio, out, ..
        } => {
            let mut inputs = vec![whole(video, Take::All)];
            inputs.extend(audio.into_iter().map(|input| whole(input, Take::All)));
            Some(Job { inputs, out })
        }
        MediaOp::Remux { input, out } => Some(Job {
            inputs: vec![whole(input, Take::All)],
            out,
        }),
        MediaOp::JoinSegments {
            init,
            segments,
            streams,
            out,
        } => {
            let bare_pieces = init.is_none();
            let mut paths: Vec<_> = init.into_iter().collect();
            paths.extend(segments);
            Some(Job {
                inputs: vec![Input {
                    paths,
                    streams,
                    take: Take::All,
                    bare_pieces,
                }],
                out,
            })
        }
        MediaOp::ExtractAudio { input, out, .. } => Some(Job {
            inputs: vec![whole(input, Take::FirstAudio)],
            out,
        }),
        MediaOp::Tag { .. } => None,
    }
}
