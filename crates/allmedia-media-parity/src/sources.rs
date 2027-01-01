//! The files the jobs start from.
//!
//! Those of `allmedia-media-cutlass` are used where they fit. The others are
//! made when the suite starts, by the ffmpeg of this machine, from its own
//! test pattern and test tone or by copying one of the first kind into other
//! pieces. No media comes from anywhere else.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Files that only ffmpeg can make, by what they are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Made {
    /// The picture and the sound of a DASH stream, each in pieces of its own.
    Dash,
    /// The pieces of an HLS stream in MPEG-TS.
    Ts,
    /// `cmaf.mp4`: the picture in fragments the way CMAF has them, with
    /// offsets below zero instead of an edit list.
    Cmaf,
    /// `hev1.mp4`: HEVC under its other name.
    Hev1,
    /// `wide.mp4`: a picture whose pixels are not square.
    Wide,
    /// `wider.mp4`: one with the pixels of 40:33 that broadcasts have.
    Wider,
    /// `mirrored.mp4`: a picture that is shown the other way round.
    Mirrored,
    /// `transposed.mp4`: one that is turned as well.
    Transposed,
    /// `titled.mp4`, `titled.h264.mp4` and `titled.webm`: files with a title and
    /// an artist.
    Titled,
    /// The pieces of an HLS stream in MP4 whose init piece has a title.
    TitledPieces,
    /// `sound.mp3`
    Mp3,
    /// `front.mp4`: a file with its description in front of its media.
    Front,
    /// `vp9.webm`
    Vp9,
    /// `opus.webm`
    Opus,
    /// `vp9.mkv`: `av.webm` as a Matroska file.
    Mkv,
    /// The picture and the sound of a DASH stream in WebM, each in pieces.
    WebmDash,
}

impl Made {
    const ALL: [Self; 16] = [
        Self::Dash,
        Self::Ts,
        Self::Cmaf,
        Self::Hev1,
        Self::Wide,
        Self::Wider,
        Self::Mirrored,
        Self::Transposed,
        Self::Titled,
        Self::Vp9,
        Self::Opus,
        Self::TitledPieces,
        Self::Mp3,
        Self::Front,
        Self::Mkv,
        Self::WebmDash,
    ];

    /// ffmpeg's arguments, split at spaces, in a folder that has the
    /// fixtures in it.
    fn recipe(self) -> &'static str {
        match self {
            // Named pieces and an index without a timeline, as sites have it.
            Self::Dash => {
                "-i av.mp4 -c copy -f dash -seg_duration 0.4 -use_timeline 0 \
                 -init_seg_name dash$RepresentationID$-init.mp4 \
                 -media_seg_name dash$RepresentationID$-$Number$.m4s dash.mpd"
            }
            Self::Ts => {
                "-i av.mp4 -c copy -f segment -segment_time 0.4 -segment_format mpegts piece%d.ts"
            }
            Self::Cmaf => "-i h264.mp4 -c copy -movflags +cmaf cmaf.mp4",
            Self::Hev1 => "-i hevc.mp4 -c copy -tag:v hev1 hev1.mp4",
            Self::Wide => "-i av.mp4 -c copy -aspect 16:9 wide.mp4",
            // 64x48 pixels of 40:33.
            Self::Wider => "-i av.mp4 -c copy -aspect 160:99 wider.mp4",
            Self::Mirrored => "-display_hflip -i av.mp4 -c copy mirrored.mp4",
            Self::Transposed => {
                "-display_rotation 90 -display_hflip -i av.mp4 -c copy transposed.mp4"
            }
            Self::Titled => {
                "-i av.mp4 -i av.webm \
                 -map 0 -c copy -metadata title=Before -metadata artist=Somebody titled.mp4 \
                 -map 0:v -c copy -metadata title=Before titled.h264.mp4 \
                 -map 1 -c copy -metadata title=Before -metadata artist=Somebody titled.webm"
            }
            Self::TitledPieces => {
                "-i av.mp4 -c copy -metadata title=Before -f hls -hls_time 0.4 \
                 -hls_segment_type fmp4 -hls_fmp4_init_filename titled-init.mp4 \
                 -hls_segment_filename titled%d.m4s titled.m3u8"
            }
            Self::Mp3 => "-i aac.m4a -c:a libmp3lame -b:a 64k sound.mp3",
            Self::Front => "-i av.mp4 -c copy -movflags +faststart front.mp4",
            Self::Vp9 => {
                "-f lavfi -i testsrc=size=64x48:rate=25 -t 1 -pix_fmt yuv420p -c:v libvpx-vp9 \
                 -deadline realtime -cpu-used 8 -g 12 vp9.webm"
            }
            Self::Opus => {
                "-f lavfi -i sine=frequency=440:sample_rate=48000 -t 1 -c:a libopus -b:a 32k \
                 opus.webm"
            }
            Self::Mkv => "-i av.webm -c copy vp9.mkv",
            Self::WebmDash => {
                "-i av.webm -c copy -f dash -seg_duration 0.3 -dash_segment_type webm \
                 -init_seg_name webm$RepresentationID$-init.webm \
                 -media_seg_name webm$RepresentationID$-$Number$.webm webm.mpd"
            }
        }
    }
}

/// How many pieces there are of a stream, whichever container it is in.
pub const PIECES: usize = 3;

/// The words of the subtitles, in the two forms sites have them.
const WORDS: [(&str, &str); 2] = [
    ("words.vtt", "WEBVTT\n\n00:00.200 --> 00:00.800\nHello\n"),
    ("words.srt", "1\n00:00:00,200 --> 00:00:00,800\nHello\n"),
];

/// Pieces laid end to end, which any reader takes as one file: what a
/// join is measured against, and files whose clock does not start at zero.
const JOINED: [(&str, Option<Made>, &[&str]); 11] = [
    (
        "stream.mp4",
        None,
        &[INIT, "seg0.m4s", "seg1.m4s", "seg2.m4s"],
    ),
    (
        "titled-pieces.mp4",
        Some(Made::TitledPieces),
        &[
            "titled-init.mp4",
            "titled0.m4s",
            "titled1.m4s",
            "titled2.m4s",
        ],
    ),
    ("middle.mp4", None, &[INIT, "seg1.m4s", "seg2.m4s"]),
    ("hole.mp4", None, &[INIT, "seg0.m4s", "seg2.m4s"]),
    (
        "dash0.mp4",
        Some(Made::Dash),
        &[
            "dash0-init.mp4",
            "dash0-1.m4s",
            "dash0-2.m4s",
            "dash0-3.m4s",
        ],
    ),
    (
        "dash1.m4a",
        Some(Made::Dash),
        &[
            "dash1-init.mp4",
            "dash1-1.m4s",
            "dash1-2.m4s",
            "dash1-3.m4s",
        ],
    ),
    (
        "late0.mp4",
        Some(Made::Dash),
        &["dash0-init.mp4", "dash0-2.m4s", "dash0-3.m4s"],
    ),
    (
        "late1.m4a",
        Some(Made::Dash),
        &["dash1-init.mp4", "dash1-2.m4s", "dash1-3.m4s"],
    ),
    (
        "webm0.webm",
        Some(Made::WebmDash),
        &[
            "webm0-init.webm",
            "webm0-1.webm",
            "webm0-2.webm",
            "webm0-3.webm",
        ],
    ),
    (
        "webm1.webm",
        Some(Made::WebmDash),
        &[
            "webm1-init.webm",
            "webm1-1.webm",
            "webm1-2.webm",
            "webm1-3.webm",
        ],
    ),
    (
        "webm0-hole.webm",
        Some(Made::WebmDash),
        &["webm0-init.webm", "webm0-1.webm", "webm0-3.webm"],
    ),
];

/// The init piece of the HLS stream among the fixtures.
pub const INIT: &str = "init.mp4";

/// A folder with everything in it, and what could not be made.
#[derive(Debug)]
pub struct Sources {
    folder: PathBuf,
    missing: BTreeMap<Made, String>,
}

impl Sources {
    /// Fills `folder`. Without ffmpeg only what needs none is there.
    pub fn prepare(folder: PathBuf, ffmpeg: Option<&Path>) -> io::Result<Self> {
        fs::create_dir_all(&folder)?;
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../allmedia-media-cutlass/tests/fixtures");
        // Two of the second folder make way for those of `Made`.
        let more = ["segments", "webm", "ogg"].map(|name| fixtures.join(name));
        for from in [fixtures.clone()].into_iter().chain(more) {
            for entry in fs::read_dir(&from)? {
                let path = entry?.path();
                if let (true, Some(name)) = (path.is_file(), path.file_name()) {
                    fs::copy(&path, folder.join(name))?;
                }
            }
        }
        for (name, text) in WORDS {
            fs::write(folder.join(name), text)?;
        }
        let mut sources = Self {
            folder,
            missing: BTreeMap::new(),
        };
        for made in Made::ALL {
            let result = match ffmpeg {
                Some(ffmpeg) => sources.make(ffmpeg, made),
                None => Err("ffmpeg makes the files it starts from".into()),
            };
            if let Err(reason) = result {
                sources.missing.insert(made, reason);
            }
        }
        for (name, made, pieces) in JOINED {
            if made.is_some_and(|made| sources.missing.contains_key(&made)) {
                continue;
            }
            let mut whole = Vec::new();
            for piece in pieces {
                whole.extend(fs::read(sources.file(piece))?);
            }
            fs::write(sources.file(name), whole)?;
        }
        Ok(sources)
    }

    fn make(&self, ffmpeg: &Path, made: Made) -> Result<(), String> {
        let output = Command::new(ffmpeg)
            .current_dir(&self.folder)
            .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
            .args(made.recipe().split_whitespace())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("ffmpeg did not start: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        // The first line has the cause; those after it are what followed.
        let words = String::from_utf8_lossy(&output.stderr);
        let first = words.lines().next().unwrap_or("it did not say why");
        Err(format!(
            "this ffmpeg can't make its {made:?} files: {first}"
        ))
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// A copy in a job's own folder, which its backend may read, lose and
    /// spoil.
    pub fn place(&self, name: &str, to: &Path) -> io::Result<PathBuf> {
        let to = to.join(name);
        fs::copy(self.file(name), &to)?;
        Ok(to)
    }

    /// Why one of these is not there, if one is not.
    pub fn missing(&self, needs: &[Made]) -> Option<&str> {
        needs
            .iter()
            .find_map(|made| self.missing.get(made))
            .map(String::as_str)
    }
}
