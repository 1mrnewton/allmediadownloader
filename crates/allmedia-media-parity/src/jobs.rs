//! The list of jobs, one or more for each row of what a download needs done.

use std::{fmt, io, path::Path, sync::Arc};

use allmedia_media::{
    AudioCodec, AudioTarget, Codec, Container, Input, MediaOp, Output, StreamDesc, SubtitleFormat,
    SubtitleInput, Tags, VideoCodec,
};

use crate::{
    compare::{About, Samples},
    probe::Kind,
    sources::{INIT, Made, PIECES, Sources},
};

type Setup = Arc<dyn Fn(&Sources, &Path) -> io::Result<MediaOp> + Send + Sync>;

/// One job, and what should come of it.
#[derive(Clone)]
pub struct Job {
    pub name: &'static str,
    /// What its inputs need that is not always there.
    pub needs: Vec<Made>,
    pub(crate) setup: Setup,
    /// The tracks of the output, in order.
    pub(crate) tracks: Vec<Wanted>,
    pub(crate) tags: Vec<(&'static str, &'static str)>,
    /// What the samples have in common with those of the inputs, and those
    /// of two outputs with each other.
    pub(crate) samples: Samples,
    /// Whether the output holds all of it two times over.
    pub(crate) twice: bool,
    pub known: Vec<Known>,
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("name", &self.name)
            .field("needs", &self.needs)
            .field("tracks", &self.tracks)
            .field("known", &self.known)
            .finish_non_exhaustive()
    }
}

/// One track of an output, by the track of an input it is made from.
#[derive(Debug, Clone)]
pub(crate) struct Wanted {
    pub(crate) file: &'static str,
    pub(crate) kind: Kind,
    /// The codec it becomes. `None` when it is copied.
    pub(crate) becomes: Option<&'static str>,
    pub(crate) language: Option<&'static str>,
    /// Whether it goes through MPEG-TS or raw AAC on its way. These have no
    /// edit list to say that the first samples are there for the decoder
    /// alone, so they are heard. And the settings of AAC are a shorter form
    /// there, which says the same.
    pub(crate) bare: bool,
}

/// A backend that gets a job wrong, and is known to.
#[derive(Debug, Clone)]
pub struct Known {
    pub backend: &'static str,
    pub wrong: Wrong,
    pub reason: &'static str,
    /// The release this was seen in, when it is a program of others that gets
    /// it wrong. Another release may get it right, and that is no fault of
    /// ours: the suite says so and passes. `None` for our own code, where an
    /// entry that is out of date has to go.
    pub seen_in: Option<&'static str>,
}

/// What a backend gets wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrong {
    /// These things about its output. All of them have to be wrong, or the
    /// entry is out of date.
    Output(&'static [About]),
    /// It says that it does the job, and then the run fails. These words are
    /// in its error, so that no other failure passes for this one.
    Run(&'static str),
}

impl Known {
    /// Whether it says that the output is wrong about this.
    pub(crate) fn covers(&self, about: About) -> bool {
        matches!(self.wrong, Wrong::Output(all) if all.contains(&about))
    }

    /// Whether it says that the run fails like this.
    pub(crate) fn fails(&self, error: &str) -> bool {
        matches!(self.wrong, Wrong::Run(words) if error.contains(words))
    }
}

impl Job {
    pub(crate) fn new(
        name: &'static str,
        setup: impl Fn(&Sources, &Path) -> io::Result<MediaOp> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            needs: Vec::new(),
            setup: Arc::new(setup),
            tracks: Vec::new(),
            tags: Vec::new(),
            samples: Samples::Same,
            twice: false,
            known: Vec::new(),
        }
    }

    pub(crate) fn needs(mut self, needs: &[Made]) -> Self {
        self.needs.extend(needs);
        self
    }

    /// The next track: the first one of this kind in this file.
    fn track(mut self, kind: Kind, file: &'static str) -> Self {
        self.tracks.push(Wanted {
            file,
            kind,
            becomes: None,
            language: None,
            bare: false,
        });
        self
    }

    pub(crate) fn picture(self, file: &'static str) -> Self {
        self.track(Kind::Video, file)
    }

    pub(crate) fn sound(self, file: &'static str) -> Self {
        self.track(Kind::Audio, file)
    }

    /// Something about the track named last.
    fn last(mut self, change: impl Fn(&mut Wanted)) -> Self {
        if let Some(track) = self.tracks.last_mut() {
            change(track);
        }
        self
    }

    fn becomes(self, codec: &'static str) -> Self {
        self.last(|track| track.becomes = Some(codec))
    }

    pub(crate) fn language(self, language: &'static str) -> Self {
        self.last(|track| track.language = Some(language))
    }

    /// The samples go through a container that has less to say of them.
    fn bare(mut self) -> Self {
        for track in &mut self.tracks {
            track.bare = true;
        }
        self.samples = Samples::Wrapped;
        self
    }

    fn encoded(mut self, codec: &'static str) -> Self {
        self.samples = Samples::Encoded;
        self.becomes(codec)
    }

    fn tagged(mut self, tags: &[(&'static str, &'static str)]) -> Self {
        self.tags.extend(tags);
        self
    }

    pub(crate) fn known(
        mut self,
        backend: &'static str,
        about: &'static [About],
        reason: &'static str,
    ) -> Self {
        self.known.push(Known {
            backend,
            wrong: Wrong::Output(about),
            reason,
            seen_in: None,
        });
        self
    }

    /// The same of the installed ffmpeg, which is not ours to mend.
    pub(crate) fn known_of_ffmpeg(self, about: &'static [About], reason: &'static str) -> Self {
        let mut job = self.known("ffmpeg", about, reason);
        if let Some(known) = job.known.last_mut() {
            known.seen_in = Some("8.1.1");
        }
        job
    }
}

pub(crate) fn stream(codec: impl Into<Codec>, container: Container) -> StreamDesc {
    match codec.into() {
        Codec::Video(codec) => StreamDesc::video(codec),
        Codec::Audio(codec) => StreamDesc::audio(codec),
        Codec::Subtitle(format) => StreamDesc::subtitle(format),
    }
    .in_container(container)
}

/// A file with one stream in it.
pub(crate) type One = (&'static str, StreamDesc);

fn out(dir: &Path, container: Container) -> Output {
    Output::new(
        dir.join(format!("out.{}", container.extension())),
        container,
    )
}

pub(crate) fn merge(name: &'static str, video: One, audio: One, to: Container) -> Job {
    let (picture, sound) = (video.0, audio.0);
    Job::new(name, move |sources, dir| {
        Ok(MediaOp::Merge {
            video: Input::new(sources.place(video.0, dir)?, vec![video.1.clone()]),
            audio: vec![Input::new(
                sources.place(audio.0, dir)?,
                vec![audio.1.clone()],
            )],
            subtitles: vec![],
            out: out(dir, to),
        })
    })
    .picture(picture)
    .sound(sound)
}

/// Pieces in this order, with an init piece before them unless `init` is
/// empty.
pub(crate) fn join(
    name: &'static str,
    init: &'static str,
    pieces: Vec<String>,
    streams: Vec<StreamDesc>,
    to: Container,
) -> Job {
    Job::new(name, move |sources, dir| {
        // A piece may come twice, and each time it is a file of its own.
        let segments = pieces
            .iter()
            .enumerate()
            .map(|(n, piece)| {
                let to = dir.join(format!("{n}-{piece}"));
                std::fs::copy(sources.file(piece), &to)?;
                Ok(to)
            })
            .collect::<io::Result<_>>()?;
        let init = (!init.is_empty())
            .then(|| sources.place(init, dir))
            .transpose()?;
        Ok(MediaOp::JoinSegments {
            init,
            segments,
            streams: streams.clone(),
            out: out(dir, to),
        })
    })
}

pub(crate) fn remux(
    name: &'static str,
    file: &'static str,
    streams: Vec<StreamDesc>,
    to: Container,
) -> Job {
    Job::new(name, move |sources, dir| {
        Ok(MediaOp::Remux {
            input: Input::new(sources.place(file, dir)?, streams.clone()),
            out: out(dir, to),
        })
    })
}

pub(crate) fn extract(
    name: &'static str,
    file: &'static str,
    streams: Vec<StreamDesc>,
    to: Container,
    convert: Option<AudioTarget>,
) -> Job {
    Job::new(name, move |sources, dir| {
        Ok(MediaOp::ExtractAudio {
            input: Input::new(sources.place(file, dir)?, streams.clone()),
            out: out(dir, to),
            convert,
        })
    })
    .sound(file)
}

const TITLE: &str = "Éloïse – 試験 🎬";
const ARTIST: &str = "Nobody";
const DATE: &str = "2024-05-17";

/// What some inputs say about themselves.
const BEFORE: &[(&str, &str)] = &[("title", "Before"), ("artist", "Somebody")];
const IN_OGG: &[(&str, &str)] = &[("title", "Zoë 東京"), ("artist", "someone")];

fn tag(
    name: &'static str,
    (file, streams): (&'static str, Vec<StreamDesc>),
    cover: &'static str,
    to: Container,
) -> Job {
    Job::new(name, move |sources, dir| {
        let mut tags = Tags::default();
        tags.title = Some(TITLE.into());
        tags.artist = Some(ARTIST.into());
        tags.date = Some(DATE.into());
        Ok(MediaOp::Tag {
            input: Input::new(sources.place(file, dir)?, streams.clone()),
            out: out(dir, to),
            tags,
            cover: Some(sources.place(cover, dir)?),
        })
    })
    .tagged(&[("title", TITLE), ("artist", ARTIST), ("date", DATE)])
}

fn subtitles(
    name: &'static str,
    video: One,
    audio: One,
    words: (&'static str, SubtitleFormat),
    to: Container,
    becomes: &'static str,
) -> Job {
    let (picture, sound) = (video.0, audio.0);
    Job::new(name, move |sources, dir| {
        Ok(MediaOp::Merge {
            video: Input::new(sources.place(video.0, dir)?, vec![video.1.clone()]),
            audio: vec![Input::new(
                sources.place(audio.0, dir)?,
                vec![audio.1.clone()],
            )],
            subtitles: vec![
                SubtitleInput::new(sources.place(words.0, dir)?, words.1).with_language("en"),
            ],
            out: out(dir, to),
        })
    })
    .picture(picture)
    .sound(sound)
    .track(Kind::Subtitle, words.0)
    .becomes(becomes)
    .language("eng")
}

/// Every job, in the order of the table in the README.
pub fn all() -> Vec<Job> {
    use AudioCodec::{Aac, Mp3, Opus};
    use Container::{M4a, Mkv, Mp4, Ogg, Ts, WebM};
    use VideoCodec::{Av1, H264, Hevc, Vp9};

    let h264 = || stream(H264, Mp4);
    let aac = || stream(Aac, Mp4);
    let sound = || ("aac.m4a", stream(Aac, M4a));
    let opus = || ("opus.webm", stream(Opus, WebM));
    let vp9 = || ("vp9.webm", stream(Vp9, WebM));
    let hls = |numbers: &[usize]| -> Vec<String> {
        numbers.iter().map(|n| format!("seg{n}.m4s")).collect()
    };
    let dash = |track: usize| -> Vec<String> {
        (1..=PIECES)
            .map(|n| format!("dash{track}-{n}.m4s"))
            .collect()
    };
    let ts = || -> Vec<String> { (0..PIECES).map(|n| format!("piece{n}.ts")).collect() };

    let mut all =
        vec![
        merge(
            "merge H.264 + AAC into MP4",
            ("h264.mp4", h264()),
            sound(),
            Mp4,
        ),
        merge(
            "merge fragmented H.264 + AAC, in French, into MP4",
            ("h264.frag.mp4", h264()),
            ("aac.frag.m4a", stream(Aac, M4a).with_language("fr")),
            Mp4,
        )
        .language("fra"),
        // Judged by the file it was cut from: ffprobe misreads this one the
        // way ffmpeg does. The media reader of macOS 27 has its first picture
        // at zero, as the offsets say.
        Job {
            tracks: Vec::new(),
            ..merge(
                "merge CMAF H.264 + AAC into MP4",
                ("cmaf.mp4", h264()),
                sound(),
                Mp4,
            )
        }
        .needs(&[Made::Cmaf])
        .picture("h264.mp4")
        .sound("aac.m4a")
        .known_of_ffmpeg(
            &[About::Sync],
            "it reads offsets below zero as if they began at zero, so the picture comes late by \
             the frames that are held back for reordering",
        ),
        merge(
            "merge HEVC + AAC into MP4",
            ("hevc.mp4", stream(Hevc, Mp4)),
            sound(),
            Mp4,
        ),
        // Judged by the file that has the name Apple's players know. A player
        // of macOS 27 opens it, and not the same media under `hev1`.
        Job {
            tracks: Vec::new(),
            ..merge(
                "merge HEVC named hev1 + AAC into MP4",
                ("hev1.mp4", stream(Hevc, Mp4)),
                sound(),
                Mp4,
            )
        }
        .needs(&[Made::Hev1])
        .picture("hevc.mp4")
        .sound("aac.m4a"),
        merge(
            "merge AV1 + AAC into MP4",
            ("av1.mp4", stream(Av1, Mp4)),
            sound(),
            Mp4,
        ),
        merge(
            "merge H.264 + AAC that start late and apart into MP4",
            ("late0.mp4", h264()),
            ("late1.m4a", stream(Aac, M4a)),
            Mp4,
        )
        .needs(&[Made::Dash])
        .known_of_ffmpeg(
            &[About::Hidden],
            "it takes the first packet of sound for the silence an encoder begins with, though \
             this one is from the middle, and hides it",
        ),
        join(
            "join HLS pieces (fMP4) into MP4",
            INIT,
            hls(&[0, 1, 2]),
            vec![h264(), aac()],
            Mp4,
        )
        .picture("stream.mp4")
        .sound("stream.mp4"),
        join(
            "join HLS pieces (fMP4) from the middle into MP4",
            INIT,
            hls(&[1, 2]),
            vec![h264(), aac()],
            Mp4,
        )
        .picture("middle.mp4")
        .sound("middle.mp4"),
        join(
            "join HLS pieces (fMP4) with one missing into MP4",
            INIT,
            hls(&[0, 2]),
            vec![h264(), aac()],
            Mp4,
        )
        .picture("hole.mp4")
        .sound("hole.mp4"),
        Job {
            twice: true,
            ..join(
                "join HLS pieces (fMP4) whose clock starts again into MP4",
                INIT,
                hls(&[0, 1, 2, 0, 1, 2]),
                vec![h264(), aac()],
                Mp4,
            )
            .picture("stream.mp4")
            .sound("stream.mp4")
            .known_of_ffmpeg(
                &[About::Times, About::Length],
                "it does not mend a clock that starts again in fragmented MP4, and squeezes all \
                 that follows into an instant",
            )
        },
        join(
            "join DASH pieces (picture) into MP4",
            "dash0-init.mp4",
            dash(0),
            vec![h264()],
            Mp4,
        )
        .needs(&[Made::Dash])
        .picture("dash0.mp4"),
        join(
            "join DASH pieces (sound) into M4A",
            "dash1-init.mp4",
            dash(1),
            vec![aac()],
            M4a,
        )
        .needs(&[Made::Dash])
        .sound("dash1.m4a"),
        remux(
            "remux fragmented MP4 into MP4",
            "av.frag.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .picture("av.frag.mp4")
        .sound("av.frag.mp4"),
        remux("remux MP4 into MP4", "av.mp4", vec![h264(), aac()], Mp4)
            .picture("av.mp4")
            .sound("av.mp4"),
        remux(
            "remux MP4 whose pixels are not square into MP4",
            "wide.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .needs(&[Made::Wide])
        .picture("wide.mp4")
        .sound("wide.mp4"),
        remux(
            "remux MP4 whose pixels are a little wide into MP4",
            "wider.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .needs(&[Made::Wider])
        .picture("wider.mp4")
        .sound("wider.mp4"),
        remux(
            "remux MP4 whose picture is turned into MP4",
            "rotated.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .picture("rotated.mp4")
        .sound("rotated.mp4"),
        remux(
            "remux MP4 whose picture is mirrored into MP4",
            "mirrored.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .needs(&[Made::Mirrored])
        .picture("mirrored.mp4")
        .sound("mirrored.mp4"),
        remux(
            "remux MP4 whose picture is mirrored and turned into MP4",
            "transposed.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .needs(&[Made::Transposed])
        .picture("transposed.mp4")
        .sound("transposed.mp4"),
        remux(
            "remux MP4 with a title into MP4",
            "titled.mp4",
            vec![h264(), aac()],
            Mp4,
        )
        .needs(&[Made::Titled])
        .picture("titled.mp4")
        .sound("titled.mp4")
        .tagged(BEFORE),
        merge(
            "merge H.264 with a title + AAC into MP4",
            ("titled.h264.mp4", h264()),
            sound(),
            Mp4,
        )
        .needs(&[Made::Titled])
        .tagged(&BEFORE[..1]),
        join(
            "join HLS pieces (fMP4) with a title into MP4",
            "titled-init.mp4",
            (0..PIECES).map(|n| format!("titled{n}.m4s")).collect(),
            vec![h264(), aac()],
            Mp4,
        )
        .needs(&[Made::TitledPieces])
        .picture("titled-pieces.mp4")
        .sound("titled-pieces.mp4")
        .tagged(&BEFORE[..1]),
        extract(
            "extract AAC from MP4 with a title into M4A",
            "titled.mp4",
            vec![h264(), aac()],
            M4a,
            None,
        )
        .needs(&[Made::Titled])
        .tagged(BEFORE),
        remux(
            "remux fragmented M4A into M4A",
            "aac.frag.m4a",
            vec![stream(Aac, M4a)],
            M4a,
        )
        .sound("aac.frag.m4a"),
        extract(
            "extract AAC from MP4 into M4A",
            "av.mp4",
            vec![h264(), aac()],
            M4a,
            None,
        ),
        extract(
            "extract AAC from fragmented MP4 into M4A",
            "av.frag.mp4",
            vec![h264(), aac()],
            M4a,
            None,
        ),
        extract(
            "extract AAC from MP4 into raw AAC",
            "av.mp4",
            vec![h264(), aac()],
            Container::Aac,
            None,
        )
        .bare(),
        extract(
            "convert AAC from MP4 into MP3",
            "av.mp4",
            vec![h264(), aac()],
            Container::Mp3,
            Some(AudioTarget::new(Mp3).at_kbps(192)),
        )
        .encoded("mp3"),
        extract(
            "convert AAC from MP4 with a title into MP3",
            "titled.mp4",
            vec![h264(), aac()],
            Container::Mp3,
            Some(AudioTarget::new(Mp3).at_kbps(192)),
        )
        .needs(&[Made::Titled])
        .encoded("mp3")
        .tagged(BEFORE),
        extract(
            "extract Opus from WebM into Ogg",
            "opus.webm",
            vec![opus().1],
            Ogg,
            None,
        )
        .needs(&[Made::Opus]),
        extract(
            "extract Opus from WebM with a title into Ogg",
            "titled.webm",
            vec![vp9().1, opus().1],
            Ogg,
            None,
        )
        .needs(&[Made::Titled])
        .tagged(BEFORE),
        extract(
            "extract Opus in 5.1 from WebM into Ogg",
            "surround.webm",
            vec![opus().1],
            Ogg,
            None,
        ),
        merge(
            "merge H.264 + Opus into MP4",
            ("h264.mp4", h264()),
            opus(),
            Mp4,
        )
        .needs(&[Made::Opus]),
        merge(
            "merge H.264 + Opus in 5.1 into MP4",
            ("h264.mp4", h264()),
            ("surround.webm", stream(Opus, WebM)),
            Mp4,
        ),
        merge(
            "merge H.264 + Opus from Ogg, with a title, into MP4",
            ("h264.mp4", h264()),
            ("opus.ogg", stream(Opus, Ogg)),
            Mp4,
        )
        .tagged(IN_OGG)
        .known_of_ffmpeg(
            &[About::Tags],
            "it takes what the first input says about itself, and that one says nothing here; the \
             title of the second is lost",
        ),
        remux("remux Ogg with a title into WebM", "opus.ogg", vec![stream(Opus, Ogg)], WebM)
            .sound("opus.ogg")
            .tagged(IN_OGG),
        remux("remux Ogg with a title into MP4", "opus.ogg", vec![stream(Opus, Ogg)], Mp4)
            .sound("opus.ogg")
            .tagged(IN_OGG),
        merge("merge VP9 + Opus into WebM", vp9(), opus(), WebM).needs(&[Made::Vp9, Made::Opus]),
        merge("merge VP9 + Opus into MKV", vp9(), opus(), Mkv).needs(&[Made::Vp9, Made::Opus]),
        merge(
            "merge AV1 + Opus into WebM",
            ("av1.mp4", stream(Av1, Mp4)),
            opus(),
            WebM,
        )
        .needs(&[Made::Opus]),
        join(
            "join HLS pieces (MPEG-TS) into MP4",
            "",
            ts(),
            vec![stream(H264, Ts), stream(Aac, Ts)],
            Mp4,
        )
        .needs(&[Made::Ts])
        .picture("av.mp4")
        .sound("av.mp4")
        .bare(),
        join(
            "join HLS pieces (MPEG-TS), the sound alone, into M4A",
            "",
            ts(),
            vec![stream(Aac, Ts)],
            M4a,
        )
        .needs(&[Made::Ts])
        .sound("av.mp4")
        .bare(),
        tag(
            "write tags and a cover into MP4",
            ("av.mp4", vec![h264(), aac()]),
            "cover.jpg",
            Mp4,
        )
        .picture("av.mp4")
        .sound("av.mp4")
        .track(Kind::Cover, "cover.jpg"),
        tag(
            "write tags and a PNG into an MP4 that starts with its index",
            ("front.mp4", vec![h264(), aac()]),
            "cover.png",
            Mp4,
        )
        .needs(&[Made::Front])
        .picture("av.mp4")
        .sound("av.mp4")
        .track(Kind::Cover, "cover.png"),
        tag(
            "write tags and a cover into an MP4 with a title",
            ("titled.mp4", vec![h264(), aac()]),
            "cover.jpg",
            Mp4,
        )
        .needs(&[Made::Titled])
        .picture("titled.mp4")
        .sound("titled.mp4")
        .track(Kind::Cover, "cover.jpg"),
        tag(
            "write tags and a cover into M4A",
            ("aac.m4a", vec![stream(Aac, M4a)]),
            "cover.jpg",
            M4a,
        )
        .sound("aac.m4a")
        .track(Kind::Cover, "cover.jpg"),
        tag(
            "write tags and a cover into MP3",
            ("sound.mp3", vec![stream(Mp3, Container::Mp3)]),
            "cover.jpg",
            Container::Mp3,
        )
        .needs(&[Made::Mp3])
        .sound("sound.mp3")
        .track(Kind::Cover, "cover.jpg"),
        subtitles(
            "merge H.264 + AAC + WebVTT into MP4",
            ("h264.mp4", h264()),
            sound(),
            ("words.vtt", SubtitleFormat::WebVtt),
            Mp4,
            "mov_text",
        ),
        subtitles(
            "merge VP9 + Opus + SRT into MKV",
            vp9(),
            opus(),
            ("words.srt", SubtitleFormat::Srt),
            Mkv,
            "subrip",
        )
        .needs(&[Made::Vp9, Made::Opus]),
    ];
    all.extend(crate::webm::all());
    all
}
