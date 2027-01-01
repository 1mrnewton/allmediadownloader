//! What puts downloaded parts together: the media backends, what they can
//! make of a site's formats, and the words for what they cannot.

use std::{path::PathBuf, sync::Arc};

use allmedia_assemble::{Assembler, Assembly, Finish, Part, SoundChange, StreamFetch};
use allmedia_engine::{Engine, EngineError, Source, SourceRequest};
use allmedia_extract::{
    manifest::is_sound_by_name,
    types::{Format, Protocol},
};
use allmedia_media::{
    AudioCodec, CancelToken, Codec, Container, MediaBackend, MediaError, MediaOp, MediaOutput,
    MediaRouter, OpSpec, ProgressSink, StreamDesc, StreamKind, Support, Unsupported, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_media_ffmpeg::{Discovery, FfmpegBackend, Status};
use allmedia_net::Net;
use allmedia_stream::{BoxFuture, FetchOptions, Fetched, StreamError};
use tokio::sync::OnceCell;
use tracing::{info, warn};

use crate::{Failure, FailureKind, Ffmpeg, FfmpegProgram};

/// The media backends of one core. Cheap to clone.
///
/// Finding ffmpeg starts it, and the first start after an install can take
/// seconds. So the core does not wait for that when it starts: whoever needs
/// the backends first does ([`Tools::kit`]).
#[derive(Clone)]
pub(crate) struct Tools(Arc<Inner>);

struct Inner {
    engine: Engine,
    net: Net,
    given: Option<MediaRouter>,
    /// Where ffmpeg is looked for, after the program that the user named.
    places: Discovery,
    program: Option<PathBuf>,
    /// Those of before, until these have been found.
    before: Option<Kit>,
    kit: OnceCell<Kit>,
}

impl Tools {
    /// `given` are the backends to use instead of the app's own, and `ffmpeg`
    /// the program to try first. Then it is looked for in the `places`.
    pub(crate) fn new(
        engine: Engine,
        net: Net,
        given: Option<MediaRouter>,
        places: Discovery,
        ffmpeg: Option<PathBuf>,
    ) -> Self {
        Self(Arc::new(Inner {
            engine,
            net,
            given,
            places,
            program: ffmpeg,
            before: None,
            kit: OnceCell::new(),
        }))
    }

    /// The same with another `ffmpeg`, which is looked for from now on. Who
    /// has a clone of these goes on with them.
    pub(crate) fn with_ffmpeg(&self, ffmpeg: Option<PathBuf>) -> Self {
        let Inner {
            engine,
            net,
            given,
            places,
            ..
        } = &*self.0;
        let tools = Self(Arc::new(Inner {
            engine: engine.clone(),
            net: net.clone(),
            given: given.clone(),
            places: places.clone(),
            program: ffmpeg,
            before: self.kit_now().cloned(),
            kit: OnceCell::new(),
        }));
        tools.look();
        tools
    }

    /// The same, but ffmpeg is looked for again: what is installed can have
    /// changed since. `None` where that is no question.
    pub(crate) fn anew(&self) -> Option<Self> {
        // The look that is under way right now is a new one.
        let is_done = self.0.kit.get().is_some();
        (is_done && self.0.given.is_none()).then(|| self.with_ffmpeg(self.0.program.clone()))
    }

    /// As [`Tools::anew`], but only if there is none: one can have been
    /// installed since.
    pub(crate) fn if_missing(&self) -> Option<Self> {
        let is_missing = self.0.kit.get().is_some_and(|kit| kit.lacks_ffmpeg);
        is_missing.then(|| self.anew()).flatten()
    }

    /// Begins to look for them, in a task of its own.
    pub(crate) fn look(&self) {
        let tools = self.clone();
        tokio::spawn(async move { tools.kit().await.assembler.clone() });
    }

    /// The backends, once they have been found.
    pub(crate) async fn kit(&self) -> &Kit {
        self.0.kit.get_or_init(|| self.0.find()).await
    }

    /// The same without waiting. There are some once a page has been read:
    /// those of before, while others are being looked for.
    pub(crate) fn kit_now(&self) -> Option<&Kit> {
        self.0.kit.get().or(self.0.before.as_ref())
    }
}

impl Inner {
    async fn find(&self) -> Kit {
        let (router, lacks_ffmpeg, state) = match &self.given {
            Some(router) => {
                let lacks = router.backend("ffmpeg").is_none();
                (router.clone(), lacks, Ffmpeg::default())
            }
            None => {
                let mut places = self.places.clone();
                if let Some(program) = &self.program {
                    places = places.with_program(program);
                }
                let ffmpeg = find_ffmpeg(places).await;
                let state = ffmpeg.as_ref().map(state_of).unwrap_or_default();
                let lacks = state.used.is_none();
                // The first that can do something does it.
                let mut backends: Vec<Arc<dyn MediaBackend>> =
                    vec![Arc::new(CutlassBackend::new())];
                if let Some(ffmpeg) = ffmpeg {
                    backends.push(Arc::new(ffmpeg));
                }
                (MediaRouter::new(backends), lacks, state)
            }
        };
        let assembler =
            |router| Assembler::new(self.engine.clone(), self.net.clone(), Arc::new(router));
        Kit {
            with_ffmpeg: lacks_ffmpeg.then(|| assembler(with_ffmpeg(&router))),
            ffmpeg_alone: lacks_ffmpeg.then(|| assembler(ffmpeg_alone())),
            assembler: assembler(router),
            net: self.net.clone(),
            lacks_ffmpeg,
            ffmpeg: state,
        }
    }
}

fn state_of(backend: &FfmpegBackend) -> Ffmpeg {
    let used = match backend.status() {
        Status::Ready(tool) => Some(FfmpegProgram {
            path: tool.program.clone(),
            version: tool.version.to_string(),
        }),
        Status::TooOld(_) | Status::Missing => None,
    };
    Ffmpeg {
        used,
        passed_over: backend.passed_over().to_vec(),
    }
}

async fn find_ffmpeg(places: Discovery) -> Option<FfmpegBackend> {
    let found = tokio::task::spawn_blocking(move || places.run()).await;
    match found {
        Ok(backend) => {
            for passed in backend.passed_over() {
                warn!(program = %passed.program.display(), "not used as ffmpeg: {}", passed.reason);
            }
            info!("ffmpeg: {}", backend.status());
            Some(backend)
        }
        Err(e) => {
            warn!("looking for ffmpeg crashed: {e}");
            None
        }
    }
}

/// The media backends, ready to be asked.
#[derive(Clone)]
pub(crate) struct Kit {
    pub(crate) assembler: Assembler,
    pub(crate) net: Net,
    /// There is no ffmpeg that can be used. With one, more can be done.
    pub(crate) lacks_ffmpeg: bool,
    /// Knows what more that is, where there is none. Nothing is made with it.
    with_ffmpeg: Option<Assembler>,
    /// The same without the others: they have had their turn when a download
    /// can't be made a file.
    ffmpeg_alone: Option<Assembler>,
    /// What is told of it. An app that gave its own backends knows more.
    pub(crate) ffmpeg: Ffmpeg,
}

/// One downloaded part as the media backends see it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PartShape {
    /// It comes in pieces, as a stream.
    pub(crate) is_stream: bool,
    pub(crate) streams: Vec<StreamDesc>,
    /// Which streams it has is a guess.
    pub(crate) is_guess: bool,
    /// What its sound is called, in a codec that the backends have no name for.
    /// It is for the words of a refusal only.
    pub(crate) odd_sound: Option<&'static str>,
}

impl PartShape {
    /// What `format` brings. `container` is that of a stream's pieces, if
    /// its playlist has been read and tells.
    ///
    /// A stream or an MP4 file whose codecs nobody named is taken to hold
    /// H.264 and AAC, as nearly all of them do: a backend wants to know
    /// before the download, and looks into the file itself when it is there.
    pub(crate) fn of(format: &Format, container: Option<Container>) -> Self {
        let is_stream = format.protocol != Protocol::Http;
        if let Some(shape) = Self::of_packed(format, container.filter(|_| is_stream)) {
            return shape;
        }
        // Names that contradict the site say nothing.
        let is_packed =
            |container: &Container| matches!(container, Container::Aac | Container::Mp3);
        let container = container.filter(|container| !is_packed(container));
        let mut is_guess = false;
        let mut streams = StreamDesc::from_format(format);
        for stream in &mut streams {
            if is_stream {
                stream.container = container;
            }
            let ordinary = match stream.container {
                None => is_stream,
                Some(Container::Mp4 | Container::M4a | Container::Ts) => true,
                Some(_) => false,
            };
            match &mut stream.codec {
                Codec::Video(codec @ None) if ordinary && unsaid(&format.vcodec) => {
                    *codec = Some(VideoCodec::H264);
                    is_guess = true;
                }
                Codec::Audio(codec @ None) if ordinary && unsaid(&format.acodec) => {
                    *codec = Some(AudioCodec::Aac);
                    is_guess = true;
                }
                _ => {}
            }
        }
        let is_odd = |stream: &StreamDesc| stream.codec == Codec::Audio(None);
        let has_odd = streams.iter().any(is_odd);
        Self {
            is_stream,
            streams,
            is_guess,
            odd_sound: format
                .acodec
                .as_deref()
                .filter(|_| has_odd)
                .and_then(called),
        }
    }

    /// The pieces are AAC or MP3 and have no container: that is all they can
    /// hold. `None` where they are not, or the site said something else.
    fn of_packed(format: &Format, container: Option<Container>) -> Option<Self> {
        let codec = match container? {
            Container::Aac => AudioCodec::Aac,
            Container::Mp3 => AudioCodec::Mp3,
            _ => return None,
        };
        let has_picture = format.kind.has_video();
        let is_shown = format.width.or(format.height).is_some() || !unsaid(&format.vcodec);
        let said = format
            .acodec
            .as_deref()
            .filter(|said| !said.trim().is_empty());
        let is_other = said.is_some_and(|said| AudioCodec::parse(said) != Some(codec));
        if !format.kind.has_audio() || has_picture && is_shown || is_other {
            return None;
        }
        let mut sound = StreamDesc::audio(codec).in_container(container);
        sound.language.clone_from(&format.language);
        Some(Self {
            is_stream: true,
            streams: vec![sound],
            // That there is no picture goes by the names of the pieces, unless
            // the playlist says so too.
            is_guess: has_picture || is_sound_by_name(format),
            odd_sound: None,
        })
    }

    /// A part of this shape that brings nothing.
    fn nowhere(&self) -> Part {
        if self.is_stream {
            Part::stream(Arc::new(Nowhere), self.streams.clone())
        } else {
            Part::file(Arc::new(Nowhere), self.streams.clone())
        }
    }
}

fn unsaid(codec: &Option<String>) -> bool {
    codec.as_deref().is_none_or(|codec| codec.trim().is_empty())
}

/// What people call a codec for sound that the media backends have no name
/// for.
fn called(codec: &str) -> Option<&'static str> {
    let codec = codec.trim().to_ascii_lowercase();
    Some(match codec.split('.').next()? {
        "ac-3" | "ac3" => "AC-3",
        "ec-3" | "eac3" => "E-AC-3",
        "ac-4" => "AC-4",
        "alac" => "ALAC",
        "dtsc" | "dtse" | "dtsh" | "dtsl" | "dtsx" => "DTS",
        _ => return None,
    })
}

/// How the parts become one file.
pub(crate) fn finish(parts: usize, container: Container) -> Finish {
    if parts == 1 {
        Finish::Remux { container }
    } else {
        Finish::Merge { container }
    }
}

impl Kit {
    /// The container that these parts become one file in: the best that a
    /// backend can write. Nothing is downloaded for the answer.
    pub(crate) fn container_for(&self, parts: &[PartShape]) -> Result<Container, Unsupported> {
        container_by(&self.assembler, parts)
    }

    /// Why there is no [container for](Self::container_for) these parts. It is
    /// for want of ffmpeg only if they could become one file with it.
    pub(crate) fn why_not(&self, parts: &[PartShape]) -> Failure {
        let merging = parts.len() > 1;
        let would_help = |with: &Assembler| container_by(with, parts).is_ok();
        match self.with_ffmpeg.as_ref().is_some_and(would_help) {
            true => needs_ffmpeg(merging),
            false => match parts {
                [
                    PartShape {
                        odd_sound: Some(codec),
                        ..
                    },
                ] => sound_unsupported(codec),
                _ => unsupported(merging),
            },
        }
    }

    /// The failure of a download that no backend here could make a file of,
    /// because part `part` turned out to be what `holds` says. `None` if
    /// ffmpeg is there, or could do no more with it.
    pub(crate) fn why_unfit(
        &self,
        assembly: &Assembly,
        part: Option<usize>,
        holds: &[StreamDesc],
    ) -> Option<Failure> {
        let ffmpeg = self.ffmpeg_alone.as_ref()?;
        let could = match part {
            Some(part) if !holds.is_empty() => ffmpeg.could_use(assembly, part, holds),
            // Nobody looked that far.
            _ => true,
        };
        could.then(|| needs_ffmpeg(assembly.parts.len() > 1))
    }

    /// The same for a download that is an MP3 which changes part-way.
    pub(crate) fn why_changing(
        &self,
        assembly: &Assembly,
        part: usize,
        change: SoundChange,
    ) -> Option<Failure> {
        let holds = [StreamDesc::audio(AudioCodec::Mp3).in_container(Container::Mp3)];
        self.why_unfit(assembly, Some(part), &holds)?;
        let message = format!(
            "the sound {change}. ffmpeg can save it: install ffmpeg, or pick another format"
        );
        Some(Failure::new(FailureKind::NeedsFfmpeg, message))
    }
}

fn needs_ffmpeg(merging: bool) -> Failure {
    Failure::new(
        FailureKind::NeedsFfmpeg,
        if merging {
            "needs ffmpeg to join the video and sound. Install ffmpeg, \
             or pick a format marked “Video + sound”"
        } else {
            "needs ffmpeg to make one file of this stream. Install ffmpeg, \
             or pick another format"
        },
    )
}

/// For sound alone: what it is, as a stream of the same site with other sound
/// may be fine.
fn sound_unsupported(codec: &str) -> Failure {
    Failure::new(
        FailureKind::Unsupported,
        format!("{codec} sound can't be saved as a file of its own yet"),
    )
}

fn unsupported(merging: bool) -> Failure {
    Failure::new(
        FailureKind::Unsupported,
        if merging {
            "this video and its sound can't be joined into one file yet"
        } else {
            "this kind of stream can't be saved as a file yet"
        },
    )
}

/// The container that `assembler` can make one file of these parts in.
fn container_by(assembler: &Assembler, parts: &[PartShape]) -> Result<Container, Unsupported> {
    let mut refused = None;
    let mut wanted = wanted(parts).iter().copied();
    let found = wanted.find(|container| {
        let assembly = Assembly::new(
            parts.iter().map(PartShape::nowhere).collect(),
            finish(parts.len(), *container),
            "out",
            "work",
        );
        match assembler.check(&assembly) {
            Ok(()) => true,
            Err(no) => {
                // The first "no" is about the container one wants most.
                refused.get_or_insert(no);
                false
            }
        }
    });
    match (found, refused) {
        (Some(container), _) => Ok(container),
        (None, Some(no)) => Err(no),
        // `wanted` is never empty, so this is never reached.
        (None, None) => Ok(Container::Mp4),
    }
}

/// Where Opus and Vorbis without a picture go. WebM comes first as long as the
/// Rust backend writes no Vorbis into Ogg, only Opus: with Ogg in front, the same
/// download would be another kind of file wherever there is an ffmpeg. Once every
/// backend writes both, the first two can change places, and nothing else has to.
const OPUS_ALONE: &[Container] = &[Container::WebM, Container::Ogg, Container::Mkv];

/// The containers to try for these parts, the one to have first.
///
/// What they hold decides, and not which backend is there: what is said of a
/// format before it is chosen ([`ext_of`]), what the offer says and what comes
/// out are all from here. The codecs that were made for WebM stay in it, and
/// everything else is MP4, which plays everywhere.
///
/// The ones behind the first are for what no backend here can write there. So
/// the kind is the same on a computer with ffmpeg and on one without, with one
/// exception: a part that comes in a WebM, where the result has to be MP4, as
/// VP9 with AAC or HEVC with Vorbis. The Rust backend puts nothing of a WebM into
/// an MP4 but Opus. So it is MP4 with ffmpeg, which plays in more places, and MKV
/// without, which is better than nothing.
fn wanted(parts: &[PartShape]) -> &'static [Container] {
    use Container as C;
    let all = || parts.iter().flat_map(|part| &part.streams);
    if all().any(|stream| stream.kind() == StreamKind::Video) {
        // A codec without a name here, such as VP8, is one of WebM's if it
        // comes in a WebM.
        let is_webm = all().all(|stream| match stream.codec {
            Codec::Video(Some(codec)) => matches!(codec, VideoCodec::Vp9 | VideoCodec::Av1),
            Codec::Audio(Some(codec)) => matches!(codec, AudioCodec::Opus | AudioCodec::Vorbis),
            _ => stream.container == Some(C::WebM),
        });
        let mut streams = all();
        return match (streams.next(), streams.next()) {
            // AV1 is at home in both, and here the container of the pieces has
            // a say beside the codec: alone it stays in the one it comes in.
            // WebM first would be MP4 again on a computer without ffmpeg, as
            // nothing else makes a WebM of the pieces of an MP4.
            (Some(only), None)
                if only.video_codec() == Some(VideoCodec::Av1)
                    && !matches!(only.container, Some(C::WebM | C::Mkv)) =>
            {
                &[C::Mp4, C::WebM, C::Mkv]
            }
            _ if is_webm => &[C::WebM, C::Mkv],
            _ => &[C::Mp4, C::Mkv],
        };
    }
    match all().find_map(StreamDesc::audio_codec) {
        Some(AudioCodec::Mp3) => &[C::Mp3, C::M4a, C::Mkv],
        Some(AudioCodec::Opus | AudioCodec::Vorbis) => OPUS_ALONE,
        // No backend puts it into an M4A.
        Some(AudioCodec::Flac) => &[C::Mkv, C::Ogg],
        _ => &[C::M4a, C::Mkv],
    }
}

/// The extension of the file that comes of `format`, a stream, by itself. A
/// site or a manifest names the container of the pieces at best. `pieces` is
/// what they are taken to be in.
pub(crate) fn ext_of(format: &Format, pieces: Container) -> &'static str {
    let shape = PartShape::of(format, Some(pieces));
    let first = wanted(&[shape]).first();
    first.map_or("", |container| container.extension())
}

/// The containers for a result that turns out to hold something else than
/// these parts were to bring, the best first. With a picture they are the
/// ones that were asked about, and then those that were not; sound has more
/// homes.
pub(crate) fn containers_instead(parts: &[PartShape]) -> Vec<Container> {
    use Container as C;
    let mut streams = parts.iter().flat_map(|part| &part.streams);
    let (mut first, others) = if streams.any(|stream| stream.kind() == StreamKind::Video) {
        (wanted(parts).to_vec(), &[C::Mp4, C::Mkv, C::WebM][..])
    } else {
        (vec![C::M4a, C::Mp3], OPUS_ALONE)
    };
    // At the very last, for pieces that turn out to have no picture, or to have
    // one where their names said that there is none.
    let guessed: &[Container] = match parts.iter().any(|part| part.is_guess) {
        true => &[C::M4a, C::Mp3, C::Mp4, C::Mkv, C::WebM],
        false => &[],
    };
    for other in others.iter().chain(guessed) {
        if !first.contains(other) {
            first.push(*other);
        }
    }
    first
}

/// These backends and an ffmpeg, to ask what they could do with one.
fn with_ffmpeg(router: &MediaRouter) -> MediaRouter {
    let there = router.names().into_iter();
    let there = there.filter_map(|name| router.backend(name).cloned());
    MediaRouter::new(there.chain([Arc::new(WouldBe) as _]).collect())
}

/// An ffmpeg and nothing else, to ask the same.
fn ffmpeg_alone() -> MediaRouter {
    MediaRouter::new(vec![Arc::new(WouldBe)])
}

/// Stands in for an ffmpeg that is not there while it is only talked about.
struct WouldBe;

impl MediaBackend for WouldBe {
    fn name(&self) -> &'static str {
        "ffmpeg"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        allmedia_media_ffmpeg::would_support(spec)
    }

    fn run<'a>(
        &'a self,
        _: MediaOp,
        _: &'a dyn ProgressSink,
        _: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async { Err(MediaError::backend("ffmpeg", "it is not there")) })
    }
}

/// Stands in for where a part comes from while it is only talked about.
#[derive(Debug)]
struct Nowhere;

impl StreamFetch for Nowhere {
    fn fetch<'a>(
        &'a self,
        _: &'a std::path::Path,
        _: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>> {
        Box::pin(async { Err(StreamError::Cancelled) })
    }
}

impl Source for Nowhere {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async { Err(EngineError::LinkExpired) })
    }
}

#[cfg(all(test, unix))]
impl Tools {
    /// The app's own backends, with ffmpeg looked for in `folder` alone.
    pub(crate) fn of_test(folder: &std::path::Path) -> Self {
        let net = Net::new(&allmedia_net::NetConfig::default()).expect("a client");
        let places = Discovery::new()
            .with_search_path(None)
            .with_folders(vec![folder.to_owned()]);
        Self::new(Engine::new(net.clone()), net, None, places, None)
    }
}

/// Puts a program into `folder` that answers as an ffmpeg does which knows
/// no encoder.
#[cfg(all(test, unix))]
pub(crate) fn install_ffmpeg(folder: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let program = folder.join("ffmpeg");
    let says = "#!/bin/sh\necho 'ffmpeg version 7.1 Copyright (c) the FFmpeg developers'\n";
    std::fs::write(&program, says).expect("a program");
    let can_run = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&program, can_run).expect("its mode");
}

#[cfg(test)]
impl Kit {
    /// Only Cutlass, or with `ffmpeg` also a stand-in for it that says yes
    /// to everything.
    pub(crate) fn of_test(ffmpeg: bool) -> Self {
        let net = Net::new(&allmedia_net::NetConfig::default()).expect("a client");
        let mut backends: Vec<Arc<dyn MediaBackend>> = vec![Arc::new(CutlassBackend::new())];
        if ffmpeg {
            backends.push(Arc::new(tests::AnyFfmpeg));
        }
        let router = MediaRouter::new(backends);
        let assembler =
            |router| Assembler::new(Engine::new(net.clone()), net.clone(), Arc::new(router));
        Self {
            with_ffmpeg: (!ffmpeg).then(|| assembler(with_ffmpeg(&router))),
            ffmpeg_alone: (!ffmpeg).then(|| assembler(ffmpeg_alone())),
            assembler: assembler(router),
            net: net.clone(),
            lacks_ffmpeg: !ffmpeg,
            ffmpeg: Ffmpeg::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[derive(Debug)]
    pub(super) struct AnyFfmpeg;

    impl MediaBackend for AnyFfmpeg {
        fn name(&self) -> &'static str {
            "ffmpeg"
        }
        fn supports(&self, _: &OpSpec) -> Support {
            Support::Yes
        }
        fn run<'a>(
            &'a self,
            _: MediaOp,
            _: &'a dyn ProgressSink,
            _: CancelToken,
        ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
            Box::pin(async { Err(MediaError::Cancelled) })
        }
    }

    fn part(streams: &[StreamDesc]) -> PartShape {
        PartShape {
            is_stream: false,
            streams: streams.to_vec(),
            is_guess: false,
            odd_sound: None,
        }
    }

    #[test]
    fn the_container_suits_the_codecs() {
        let h264 = StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4);
        let vp9 = StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM);
        let aac = StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a);
        let opus = StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM);
        let mp3 = StreamDesc::audio(AudioCodec::Mp3);
        let with = Kit::of_test(true);
        for (parts, container) in [
            (
                vec![
                    part(std::slice::from_ref(&h264)),
                    part(std::slice::from_ref(&aac)),
                ],
                Container::Mp4,
            ),
            (
                vec![
                    part(std::slice::from_ref(&vp9)),
                    part(std::slice::from_ref(&opus)),
                ],
                Container::WebM,
            ),
            (
                vec![
                    part(std::slice::from_ref(&vp9)),
                    part(std::slice::from_ref(&aac)),
                ],
                Container::Mp4,
            ),
            (vec![part(&[h264.clone(), aac.clone()])], Container::Mp4),
            (vec![part(std::slice::from_ref(&aac))], Container::M4a),
            (vec![part(&[mp3])], Container::Mp3),
            (vec![part(std::slice::from_ref(&opus))], Container::WebM),
        ] {
            assert_eq!(
                with.container_for(&parts).ok(),
                Some(container),
                "{parts:?}"
            );
        }

        let without = Kit::of_test(false);
        let pair = |v: &StreamDesc, a: &StreamDesc| {
            without.container_for(&[part(std::slice::from_ref(v)), part(std::slice::from_ref(a))])
        };
        assert_eq!(pair(&h264, &aac).ok(), Some(Container::Mp4));
        assert_eq!(pair(&vp9, &opus).ok(), Some(Container::WebM));
        // An MP4 with VP9 is for ffmpeg, and there is a second choice.
        assert_eq!(pair(&vp9, &aac).ok(), Some(Container::Mkv));
        let flac = StreamDesc::audio(AudioCodec::Flac);
        assert!(pair(&h264, &flac).is_err());
        let parts = [&h264, &flac].map(|stream| part(std::slice::from_ref(stream)));
        assert_eq!(without.why_not(&parts).kind, FailureKind::NeedsFfmpeg);
        assert_eq!(with.why_not(&parts).kind, FailureKind::Unsupported);
    }

    /// Whoever installs ffmpeg, or has none, gets the same kind of file, and
    /// the one that was said of the format before.
    #[test]
    fn the_codecs_decide_the_container_and_not_the_backend() {
        use Container as C;
        let (av1, vp9) = (VideoCodec::Av1, VideoCodec::Vp9);
        let (h264, hevc) = (VideoCodec::H264, VideoCodec::Hevc);
        let (aac, opus, vorbis) = (AudioCodec::Aac, AudioCodec::Opus, AudioCodec::Vorbis);
        let picture = |codec: VideoCodec, of| StreamDesc::video(codec).in_container(of);
        let sound = |codec: AudioCodec, of| StreamDesc::audio(codec).in_container(of);
        let (with, without) = (Kit::of_test(true), Kit::of_test(false));
        let vp8 = || StreamDesc::video(None).in_container(C::WebM);
        for (parts, container) in [
            (vec![vec![picture(vp9, C::WebM)]], C::WebM),
            (vec![vec![picture(av1, C::WebM)]], C::WebM),
            (vec![vec![vp8()]], C::WebM),
            (
                vec![vec![picture(av1, C::WebM), sound(opus, C::WebM)]],
                C::WebM,
            ),
            (vec![vec![vp8(), sound(vorbis, C::WebM)]], C::WebM),
            (
                vec![vec![picture(vp9, C::WebM)], vec![sound(opus, C::WebM)]],
                C::WebM,
            ),
            (
                vec![vec![picture(av1, C::WebM)], vec![sound(opus, C::WebM)]],
                C::WebM,
            ),
            (
                vec![vec![picture(av1, C::Mp4)], vec![sound(opus, C::WebM)]],
                C::WebM,
            ),
            // Alone it stays where it is.
            (vec![vec![picture(av1, C::Mp4)]], C::Mp4),
            (
                vec![vec![picture(av1, C::Mp4)], vec![sound(aac, C::M4a)]],
                C::Mp4,
            ),
            (vec![vec![picture(h264, C::Mp4)]], C::Mp4),
            (vec![vec![picture(hevc, C::Ts), sound(aac, C::Ts)]], C::Mp4),
            (
                vec![vec![picture(h264, C::Mp4)], vec![sound(aac, C::M4a)]],
                C::Mp4,
            ),
            // Opus is all that every backend takes out of a WebM for an MP4.
            (
                vec![vec![picture(h264, C::Mp4)], vec![sound(opus, C::WebM)]],
                C::Mp4,
            ),
            (vec![vec![sound(opus, C::WebM)]], C::WebM),
            (vec![vec![sound(vorbis, C::WebM)]], C::WebM),
            (vec![vec![sound(aac, C::Mp4)]], C::M4a),
            (vec![vec![sound(aac, C::Ts)]], C::M4a),
            // Without any container.
            (vec![vec![sound(aac, C::Aac)]], C::M4a),
            (vec![vec![sound(AudioCodec::Mp3, C::Mp3)]], C::Mp3),
        ] {
            let parts: Vec<PartShape> = (parts.into_iter())
                .map(|streams| PartShape {
                    is_stream: true,
                    streams,
                    is_guess: false,
                    odd_sound: None,
                })
                .collect();
            for kit in [&with, &without] {
                let got = kit.container_for(&parts).ok();
                assert_eq!(got, Some(container), "{parts:?}");
            }
        }
    }

    /// The exception: see [`wanted`].
    #[test]
    fn what_has_to_leave_its_webm_is_mp4_with_ffmpeg_and_mkv_without() {
        use Container as C;
        let (with, without) = (Kit::of_test(true), Kit::of_test(false));
        let picture = |codec: VideoCodec, of| StreamDesc::video(codec).in_container(of);
        let sound = |codec: AudioCodec, of| StreamDesc::audio(codec).in_container(of);
        for streams in [
            [
                picture(VideoCodec::Vp9, C::WebM),
                sound(AudioCodec::Aac, C::M4a),
            ],
            [
                picture(VideoCodec::Av1, C::WebM),
                sound(AudioCodec::Aac, C::M4a),
            ],
            [
                picture(VideoCodec::Hevc, C::Ts),
                sound(AudioCodec::Vorbis, C::WebM),
            ],
        ] {
            let parts = streams.map(|stream| PartShape {
                is_stream: true,
                ..part(&[stream])
            });
            assert_eq!(with.container_for(&parts).ok(), Some(C::Mp4), "{parts:?}");
            let alone = without.container_for(&parts).ok();
            assert_eq!(alone, Some(C::Mkv), "{parts:?}");
        }
    }

    /// Where the site doesn't say what is in a stream, its pieces do. Then
    /// nobody is sent to get ffmpeg for what it can't use either.
    #[test]
    fn what_shows_in_the_pieces_is_for_ffmpeg_only_if_that_can_use_it() {
        let sound = |codec: Option<AudioCodec>| StreamDesc::audio(codec);
        let picture = |codec: Option<VideoCodec>| StreamDesc::video(codec);
        let (h264, aac) = (Some(VideoCodec::H264), Some(AudioCodec::Aac));
        let shape = PartShape {
            is_stream: true,
            streams: [picture(h264), sound(aac)]
                .map(|stream| stream.in_container(Container::Ts))
                .to_vec(),
            is_guess: true,
            odd_sound: None,
        };
        let mut assembly = Assembly::new(
            vec![shape.nowhere()],
            finish(1, Container::Mp4),
            "out",
            "work",
        );
        assembly.options.guessed = true;
        assembly.options.other_containers = containers_instead(&[shape]);
        let (without, with) = (Kit::of_test(false), Kit::of_test(true));
        for (holds, could) in [
            // It takes sound without a name along with its picture.
            (vec![picture(h264), sound(None)], true),
            (vec![picture(h264), sound(Some(AudioCodec::Mp3))], true),
            (vec![sound(Some(AudioCodec::Mp3))], true),
            (vec![picture(Some(VideoCodec::Hevc)), sound(aac)], true),
            (vec![sound(None)], false),
            (vec![picture(None), sound(aac)], false),
            (vec![picture(h264), sound(Some(AudioCodec::Opus))], false),
            // Nobody looked that far.
            (vec![], true),
        ] {
            let holds = holds.into_iter().map(|s| s.in_container(Container::Ts));
            let holds: Vec<StreamDesc> = holds.collect();
            let why = without.why_unfit(&assembly, Some(0), &holds);
            let kind = could.then_some(FailureKind::NeedsFfmpeg);
            assert_eq!(why.map(|why| why.kind), kind, "{holds:?}");
            assert_eq!(with.why_unfit(&assembly, Some(0), &holds), None);
        }
    }
}
