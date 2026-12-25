//! Short media files, made with ffmpeg's own test sources, and a way to
//! read a result back with ffprobe.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use allmedia_media_ffmpeg::{FfmpegBackend, Status};

/// The backend with the ffmpeg of this machine.
pub(crate) fn backend() -> &'static FfmpegBackend {
    static BACKEND: OnceLock<FfmpegBackend> = OnceLock::new();
    BACKEND.get_or_init(FfmpegBackend::find)
}

fn program() -> &'static Path {
    match backend().status() {
        Status::Ready(tool) => &tool.program,
        other => panic!("these tests need ffmpeg: {other}"),
    }
}

/// Runs ffmpeg in a folder, with arguments split at spaces.
pub(crate) fn ffmpeg(folder: &Path, args: &str) {
    let output = Command::new(program())
        .current_dir(folder)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
        .args(args.split_whitespace())
        .output()
        .expect("ffmpeg starts");
    assert!(
        output.status.success(),
        "ffmpeg {args}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// What ffprobe says about a file.
#[derive(Debug)]
pub(crate) struct Probe {
    values: BTreeMap<String, String>,
}

pub(crate) fn probe(file: &Path) -> Probe {
    let ffprobe = program().with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
    let mut url = std::ffi::OsString::from("file:");
    url.push(file);
    let output = Command::new(ffprobe)
        .args(["-v", "error", "-show_format", "-show_streams"])
        .args(["-show_chapters", "-of", "flat=s=/"])
        .arg(&url)
        .output()
        .expect("ffprobe starts");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}: {errors}", file.display());
    let values = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let value = value.trim_matches('"');
            (key.to_lowercase(), value.replace("\\\"", "\""))
        })
        .collect();
    Probe { values }
}

impl Probe {
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &String> {
        self.values.values()
    }

    pub(crate) fn stream(&self, n: usize, key: &str) -> Option<&str> {
        self.get(&format!("streams/stream/{n}/{key}"))
    }

    /// The codecs, in the file's order. A cover has `cover:` before it.
    pub(crate) fn codecs(&self) -> Vec<String> {
        (0..)
            .map_while(|n| {
                let codec = self.stream(n, "codec_name").or_else(|| {
                    // Data has no codec by name.
                    self.stream(n, "codec_type")
                })?;
                let cover = self.stream(n, "disposition/attached_pic") == Some("1");
                Some(format!("{}{codec}", if cover { "cover:" } else { "" }))
            })
            .collect()
    }

    /// In seconds.
    pub(crate) fn duration(&self) -> f64 {
        self.get("format/duration")
            .and_then(|text| text.parse().ok())
            .unwrap_or_else(|| panic!("no length: {self:?}"))
    }

    pub(crate) fn tag(&self, name: &str) -> Option<&str> {
        self.get(&format!("format/tags/{name}"))
            // Ogg keeps them with the stream.
            .or_else(|| self.stream(0, &format!("tags/{name}")))
    }

    pub(crate) fn chapters(&self) -> usize {
        (0..)
            .take_while(|n| self.get(&format!("chapters/chapter/{n}/id")).is_some())
            .count()
    }
}

/// Decodes a file from beginning to end and panics when a decoder has
/// anything to complain about.
#[track_caller]
pub(crate) fn plays(file: &Path) {
    let mut url = std::ffi::OsString::from("file:");
    url.push(file);
    let output = Command::new(program())
        .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(&url)
        .args(["-map", "0:v?", "-map", "0:a?", "-f", "null", "-"])
        .output()
        .expect("ffmpeg starts");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && errors.is_empty(),
        "{}: {errors}",
        file.display()
    );
}

/// The length of what a decoder gets out of a file's streams, for formats
/// that state none.
pub(crate) const SECONDS: f64 = 2.0;

const PICTURES: &str = "-f lavfi -i testsrc2=s=128x96:r=25:d=2";
const SOUND: &str = "-f lavfi -i sine=440:r=48000:d=2";

/// How each codec is made, by the name the files carry.
const ENCODERS: &[(&str, &str)] = &[
    (
        "h264",
        "-c:v libx264 -preset ultrafast -g 12 -pix_fmt yuv420p",
    ),
    (
        "hevc",
        "-c:v libx265 -preset ultrafast -g 12 -pix_fmt yuv420p -x265-params log-level=error",
    ),
    (
        "vp9",
        "-c:v libvpx-vp9 -deadline realtime -cpu-used 8 -g 12",
    ),
    (
        "av1",
        "-c:v libsvtav1 -preset 12 -g 12 -svtav1-params tune=0",
    ),
    ("aac", "-c:a aac"),
    ("mp3", "-c:a libmp3lame"),
    ("opus", "-c:a libopus"),
    ("vorbis", "-c:a vorbis -strict -2 -ac 2"),
    ("flac", "-c:a flac"),
];

/// The same words in each form of subtitles, by ffmpeg's name for it, with
/// the ending of such a file.
const SUBTITLES: &[(&str, &str, &str)] = &[
    (
        "webvtt",
        "vtt",
        "WEBVTT\n\n00:00.500 --> 00:01.500\nHello\n",
    ),
    ("subrip", "srt", "1\n00:00:00,500 --> 00:00:01,500\nHello\n"),
    (
        "ass",
        "ass",
        "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Text\n\
         Dialogue: 0,0:00:00.50,0:00:01.50,Hello\n",
    ),
];

/// Two seconds of each codec, in Matroska, which holds them all. Made once;
/// other files are copied from these.
pub(crate) fn masters() -> &'static Path {
    static MADE: OnceLock<PathBuf> = OnceLock::new();
    MADE.get_or_init(|| {
        // Each test program has its own, so that two can run at once.
        let program = std::env::current_exe().expect("a program");
        let program = program.file_stem().expect("a name").to_string_lossy();
        let folder = super::scratch(&format!("masters-{program}"));
        for (codec, encoder) in ENCODERS {
            let source = if encoder.starts_with("-c:v") {
                PICTURES
            } else {
                SOUND
            };
            ffmpeg(&folder, &format!("{source} {encoder} {codec}.mkv"));
        }
        for (codec, ending, text) in SUBTITLES {
            std::fs::write(folder.join(format!("words.{ending}")), text).expect("write");
            ffmpeg(&folder, &format!("-i words.{ending} -c copy {codec}.mkv"));
        }
        ffmpeg(
            &folder,
            "-f lavfi -i color=red:s=32x32 -frames:v 1 cover.jpg",
        );
        ffmpeg(
            &folder,
            "-f lavfi -i color=blue:s=32x32 -frames:v 1 cover.png",
        );
        folder
    })
}

/// A copy of some masters in one file: `mux(folder, "h264+aac", "x.mp4", "")`.
pub(crate) fn mux(folder: &Path, codecs: &str, name: &str, options: &str) -> PathBuf {
    let mut args = String::new();
    let codecs: Vec<&str> = codecs.split('+').collect();
    for codec in &codecs {
        args += &format!("-i {}/{codec}.mkv ", masters().display());
    }
    for n in 0..codecs.len() {
        args += &format!("-map {n}:0 ");
    }
    ffmpeg(
        folder,
        &format!("{args} -c copy -strict -2 {options} {name}"),
    );
    folder.join(name)
}

pub(crate) fn is_running(words: &OsStr) -> bool {
    Command::new("pgrep")
        .arg("-f")
        .arg(words)
        .output()
        .expect("pgrep starts")
        .status
        .success()
}
