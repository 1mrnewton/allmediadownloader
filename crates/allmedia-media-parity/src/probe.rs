//! One reader for every output.
//!
//! ffprobe says what a file holds, down to a hash of every sample. It is no
//! part of either backend's code, so neither is measured with its own ruler.
//! It does come from the same project as ffmpeg: what that writes wrong and
//! reads wrong in the same way does not show here. The tests of
//! `allmedia-media-cutlass` read their outputs with another reader.
//!
//! One thing it is known to misread: a picture in fragments whose
//! composition offsets go below zero, as CMAF has them. It takes the lowest
//! offset for zero and shows every picture late. No output is such a file; an
//! input that is one is judged by the file it was cut from.

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs, mem,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// What is asked for. Everything that is compared is here, and nothing else.
const ENTRIES: &str = "format=format_name,duration:format_tags\
     :stream=index,codec_type,codec_name,codec_tag_string,time_base,extradata_hash,\
     width,height,sample_aspect_ratio,color_range,color_space,color_transfer,color_primaries,\
     sample_rate,channels\
     :stream_side_data=displaymatrix\
     :stream_tags=language,handler_name,title,artist,album,date,comment:stream_disposition=attached_pic\
     :packet=stream_index,pts_time,duration_time,size,pos,flags,data,data_hash";

/// Those of a stream that say what is to be shown, whatever the samples are.
///
/// The matrix that turns or mirrors a picture is one of them as well,
/// [`MATRIX`]. ffprobe prints it on lines of its own.
const LOOKS: [&str; 9] = [
    "width",
    "height",
    "sample_aspect_ratio",
    "color_range",
    "color_space",
    "color_transfer",
    "color_primaries",
    "sample_rate",
    "channels",
];

/// How a picture is turned, mirrored and moved: three rows of three numbers,
/// one after the other. One that is shown as it is stored has none. The angle
/// that ffprobe also gives is the same for some that are mirrored and some
/// that are not.
const MATRIX: &str = "displaymatrix";

/// The ffprobe of this machine.
#[derive(Debug, Clone)]
pub struct Ffprobe {
    program: PathBuf,
}

impl Ffprobe {
    /// The one that was installed with this ffmpeg. Some installs have none.
    pub fn beside(ffmpeg: &Path) -> Option<Self> {
        let program = ffmpeg.with_file_name(format!("ffprobe{}", env::consts::EXE_SUFFIX));
        program.is_file().then_some(Self { program })
    }

    /// Reads a file. Anything ffprobe complains about is an error: a file
    /// that is fine is read without a word.
    pub fn read(&self, file: &Path) -> Result<Reading, String> {
        let fault = |what: String| format!("{}: {what}", file.display());
        // Behind `file:` a name is a name, whatever is in it.
        let mut url = OsString::from("file:");
        url.push(file);
        let output = Command::new(&self.program)
            .args(["-v", "error", "-show_data", "-show_data_hash", "md5"])
            .args(["-show_entries", ENTRIES, "-of", "default"])
            .arg(&url)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| fault(format!("{} did not start: {e}", self.program.display())))?;
        let complaints = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() || !complaints.trim().is_empty() {
            return Err(fault(format!("ffprobe: {}", complaints.trim())));
        }
        let mut reading = Reading::parse(&String::from_utf8_lossy(&output.stdout))
            .map_err(|what| fault(format!("ffprobe's answer: {what}")))?;
        reading.boxes = boxes(&fs::read(file).map_err(|e| fault(e.to_string()))?);
        Ok(reading)
    }
}

/// What a file holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    /// ffprobe's name for the container.
    pub format: String,
    /// How long the file says it plays, in seconds.
    pub length: Option<f64>,
    /// By name, in small letters.
    pub tags: BTreeMap<String, String>,
    pub tracks: Vec<Track>,
    /// The track of every sample, in the order their bytes lie in the file.
    /// Empty when that is not known.
    pub order: Vec<usize>,
    /// The outermost boxes of an MP4, in order. Empty for other files.
    pub boxes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
    /// A picture that belongs to the file and is not played.
    Cover,
    /// Chapters, timecode and the like.
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub kind: Kind,
    pub codec: String,
    /// The four letters an MP4 has for the codec: `avc1`, `hvc1`, `mp4a`.
    /// Other containers have none.
    pub entry: Option<String>,
    /// The unit its times are counted in, as a fraction of a second.
    pub clock: String,
    /// A hash of what a decoder has to be told before the first sample.
    pub settings: Option<String>,
    /// The size of the picture, how it is turned, the shape of its pixels, its
    /// colours, how many channels the sound has. By ffprobe's names, and only what is
    /// known.
    pub looks: BTreeMap<String, String>,
    pub language: Option<String>,
    /// A label for tools, such as `VideoHandler`.
    pub handler: Option<String>,
    /// `None` when they cannot be known: the track an operation should make
    /// by encoding or rewriting. A file that was read has them all.
    pub samples: Option<Vec<Sample>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Its bytes. Of a subtitle in an MP4 the words alone, without the length
    /// that is written before them.
    pub data: Vec<u8>,
    /// Of its bytes.
    pub hash: String,
    pub size: usize,
    /// Where its bytes begin in the file.
    pub place: Option<usize>,
    /// When it is shown, in seconds, with the file's edit list applied.
    pub at: Option<f64>,
    /// For how long.
    pub lasts: Option<f64>,
    /// Whether playing can begin here.
    pub key: bool,
    /// Whether it is decoded and not shown, because the edit list leaves it
    /// out or because its time is over before zero.
    pub hidden: bool,
}

impl Track {
    /// What a track with these samples would be, for one that is made and
    /// whose samples nobody can know beforehand.
    pub fn made(kind: Kind, codec: &str) -> Self {
        Self {
            kind,
            codec: codec.to_owned(),
            entry: None,
            clock: String::new(),
            settings: None,
            looks: BTreeMap::new(),
            language: None,
            handler: None,
            samples: None,
        }
    }

    /// The moments between which it is shown.
    pub fn shown(&self) -> Option<(f64, f64)> {
        self.samples
            .iter()
            .flatten()
            .filter(|sample| !sample.hidden)
            .filter_map(|sample| Some((sample.at?, sample.at? + sample.lasts.unwrap_or(0.0))))
            .reduce(|(from, to), (start, end)| (from.min(start), to.max(end)))
    }

    /// How long one sample lasts: the usual length, since the last one is
    /// often cut and one before a hole can be long.
    pub fn frame(&self) -> Option<f64> {
        let mut all: Vec<f64> = self
            .samples
            .iter()
            .flatten()
            .filter_map(|sample| sample.lasts)
            .collect();
        all.sort_by(f64::total_cmp);
        all.get(all.len() / 2).copied()
    }
}

impl Reading {
    /// Reads what ffprobe prints: sections in square brackets, a `key=value`
    /// on each line between, and the bytes of a sample on lines of their own.
    fn parse(text: &str) -> Result<Self, String> {
        let mut reading = Self::default();
        let mut samples: Vec<(usize, Sample)> = Vec::new();
        let mut open: Vec<&str> = Vec::new();
        let mut section: BTreeMap<&str, &str> = BTreeMap::new();
        let mut data = Vec::new();
        let mut matrix = Vec::new();
        for line in text.lines() {
            if open == ["PACKET"]
                && let Some(bytes) = dumped(line)
            {
                data.extend(bytes);
                continue;
            }
            if open == ["STREAM", "SIDE_DATA"]
                && let Some(numbers) = row(line)
            {
                matrix.extend(numbers);
                continue;
            }
            let mark = line.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
            if let Some(name) = mark.and_then(|mark| mark.strip_prefix('/')) {
                if open.pop() != Some(name) {
                    return Err(format!("a section {name} that was not open"));
                }
                // MPEG-TS has its streams once more inside its programs.
                if open.is_empty() {
                    let matrix = mem::take(&mut matrix).join(" ");
                    reading.take(name, &section, &matrix, mem::take(&mut data), &mut samples)?;
                    section.clear();
                }
            } else if let Some(name) = mark {
                open.push(name);
            } else if let Some((key, value)) = line.split_once('=')
                // What there is beside the samples belongs to the stream.
                && (open.len() == 1 || open == ["STREAM", "SIDE_DATA"])
            {
                section.insert(key, value);
            }
        }
        if !open.is_empty() {
            return Err("it is cut short".into());
        }
        // ffprobe gives them in the order they are decoded in.
        let places: Option<Vec<(usize, usize)>> = samples
            .iter()
            .map(|(track, sample)| Some((sample.place?, *track)))
            .collect();
        let mut places = places.unwrap_or_default();
        places.sort_unstable();
        reading.order = places.into_iter().map(|(_, track)| track).collect();
        for (track, sample) in samples {
            reading
                .tracks
                .get_mut(track)
                .and_then(|track| track.samples.as_mut())
                .ok_or(format!("a sample of a stream {track} that is not there"))?
                .push(sample);
        }
        let texts = reading.tracks.iter_mut().filter(|t| t.codec == "mov_text");
        for sample in texts.flat_map(|track| &mut track.samples).flatten() {
            sample.data = words(&sample.data).ok_or("a subtitle that is cut short")?;
        }
        Ok(reading)
    }

    fn take(
        &mut self,
        name: &str,
        section: &BTreeMap<&str, &str>,
        matrix: &str,
        data: Vec<u8>,
        samples: &mut Vec<(usize, Sample)>,
    ) -> Result<(), String> {
        let text = |key: &str| {
            let value = section.get(key).copied();
            value.filter(|value| !matches!(*value, "" | "N/A" | "unknown"))
        };
        let owned = |key: &str| text(key).unwrap_or_default().to_owned();
        let seconds = |key: &str| text(key).and_then(|value| value.parse::<f64>().ok());
        let whole = |key: &str| text(key).and_then(|value| value.parse::<usize>().ok());
        match name {
            "FORMAT" => {
                self.format = owned("format_name");
                self.length = seconds("duration");
                // Elsewhere those of a stream are about that alone.
                if self.format != "ogg" {
                    self.tags.clear();
                }
                self.tags.extend(tags(section));
            }
            "STREAM" => {
                if whole("index") != Some(self.tracks.len()) {
                    return Err("the streams are not in order".into());
                }
                // An Ogg file says it all with its only stream. The file comes
                // after its streams.
                self.tags.extend(tags(section));
                let kind = match text("codec_type") {
                    _ if text("DISPOSITION:attached_pic") == Some("1") => Kind::Cover,
                    Some("video") => Kind::Video,
                    Some("audio") => Kind::Audio,
                    Some("subtitle") => Kind::Subtitle,
                    _ => Kind::Other,
                };
                self.tracks.push(Track {
                    kind,
                    codec: owned("codec_name"),
                    entry: text("codec_tag_string")
                        .filter(|entry| !entry.starts_with('['))
                        .map(str::to_owned),
                    clock: owned("time_base"),
                    settings: text("extradata_hash").map(str::to_owned),
                    looks: LOOKS
                        .into_iter()
                        .filter_map(|key| Some((key, text(key)?)))
                        .chain((!matrix.is_empty()).then_some((MATRIX, matrix)))
                        .map(|(key, value)| (key.to_owned(), value.to_owned()))
                        .collect(),
                    language: text("TAG:language")
                        .filter(|language| *language != "und")
                        .map(str::to_owned),
                    handler: text("TAG:handler_name").map(str::to_owned),
                    samples: Some(Vec::new()),
                });
            }
            "PACKET" => {
                let track = whole("stream_index").ok_or("a sample of no stream")?;
                let flags = owned("flags");
                let (at, lasts) = (seconds("pts_time"), seconds("duration_time"));
                // ffprobe marks these in a plain MP4, and not in fragments.
                let over = at.is_some_and(|at| at < 0.0 && at + lasts.unwrap_or(0.0) <= 0.0);
                let size = whole("size").ok_or("a sample with no size")?;
                if data.len() != size {
                    return Err(format!("{} bytes of a sample of {size}", data.len()));
                }
                samples.push((
                    track,
                    Sample {
                        data,
                        hash: text("data_hash").ok_or("a sample with no hash")?.to_owned(),
                        size,
                        place: whole("pos"),
                        at,
                        lasts,
                        key: flags.contains('K'),
                        hidden: over || flags.contains('D'),
                    },
                ));
            }
            _ => {}
        }
        Ok(())
    }

    /// The first track of a kind.
    pub fn first(&self, kind: Kind) -> Option<&Track> {
        self.tracks.iter().find(|track| track.kind == kind)
    }

    /// The first moment anything is seen or heard, and the last.
    fn shown(&self) -> Option<(f64, f64)> {
        self.tracks
            .iter()
            .filter(|track| matches!(track.kind, Kind::Video | Kind::Audio))
            .filter_map(Track::shown)
            .reduce(|(from, to), (start, end)| (from.min(start), to.max(end)))
    }

    /// When the first picture or sound comes. A player shows nothing before.
    pub fn begins(&self) -> Option<f64> {
        self.shown().map(|(from, _)| from)
    }

    /// From the first moment anything is shown to the last. What is shown
    /// before zero counts: these are times of inputs, too, and one of them
    /// may start before the other.
    pub fn plays(&self) -> Option<f64> {
        self.shown().map(|(from, to)| to - from)
    }
}

/// What a section says with its tags, by their names in small letters.
fn tags<'a>(section: &'a BTreeMap<&str, &str>) -> impl Iterator<Item = (String, String)> + use<'a> {
    let tags = section
        .iter()
        .filter_map(|(key, value)| Some((key.strip_prefix("TAG:")?, value)));
    tags.map(|(key, value)| (key.to_lowercase(), (*value).to_owned()))
}

/// The words of a subtitle in an MP4. Their length stands before them, and how
/// they are to look may come after.
fn words(sample: &[u8]) -> Option<Vec<u8>> {
    let (length, rest) = sample.split_first_chunk::<2>()?;
    let length = usize::from(u16::from_be_bytes(*length));
    rest.get(..length).map(<[u8]>::to_vec)
}

/// The numbers on a line of a matrix: where the line begins, a colon, and three
/// numbers.
fn row(line: &str) -> Option<impl Iterator<Item = &str>> {
    let (place, numbers) = line.split_once(": ")?;
    let is_place = place.len() == 8 && place.bytes().all(|b| b.is_ascii_digit());
    is_place.then(|| numbers.split_whitespace())
}

/// The bytes on a line of a dump, up to sixteen of them: where the line begins,
/// a colon, two digits for each byte in groups of four, and then the same as
/// text.
fn dumped(line: &str) -> Option<Vec<u8>> {
    let (place, rest) = line.split_once(": ")?;
    if place.len() != 8 || usize::from_str_radix(place, 16).is_err() {
        return None;
    }
    let groups = rest.get(..40)?.split_whitespace();
    groups
        .flat_map(|group| {
            (0..group.len())
                .step_by(2)
                .map(move |n| group.get(n..n + 2))
        })
        .map(|digits| u8::from_str_radix(digits?, 16).ok())
        .collect()
}

/// The names of the outermost boxes, when this is an MP4.
fn boxes(file: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = file;
    while let [a, b, c, d, name @ ..] = rest {
        let Some(name) = name.first_chunk::<4>() else {
            break;
        };
        if names.is_empty() && name != b"ftyp" {
            break;
        }
        names.push(String::from_utf8_lossy(name).into_owned());
        let size = match u32::from_be_bytes([*a, *b, *c, *d]) as usize {
            // To the end of the file.
            0 => rest.len(),
            // A longer size stands behind the name.
            1 => rest
                .get(8..16)
                .and_then(|long| long.try_into().ok())
                .map_or(rest.len(), |long| u64::from_be_bytes(long) as usize),
            size => size.max(8),
        };
        rest = rest.get(size..).unwrap_or_default();
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = "\
[PACKET]
stream_index=0
pts_time=0.040000
duration_time=0.040000
size=18
pos=48
flags=K__
data=
00000000: 0000 000e 3d41 5b2f 5041 434b 4554 5d0a  ....=A[/PACKET].
00000010: 3dff                                     =.

data_hash=MD5:aa
[/PACKET]
[PACKET]
stream_index=1
pts_time=-0.023220
duration_time=0.023220
size=1
pos=1013
flags=KD_
data=
00000000: 07                                       .

data_hash=MD5:bb
[/PACKET]
[PACKET]
stream_index=0
pts_time=N/A
duration_time=N/A
size=0
pos=N/A
flags=___
data=

data_hash=MD5:cc
[/PACKET]
[PROGRAM]
[STREAM]
index=7
codec_type=audio
[/STREAM]
[/PROGRAM]
[STREAM]
index=0
codec_name=h264
codec_type=video
codec_tag_string=avc1
time_base=1/12800
width=64
sample_aspect_ratio=4:3
color_range=unknown
extradata_hash=MD5:dd
[SIDE_DATA]
displaymatrix=
00000000:            0       65536           0
00000001:       -65536           0           0
00000002:      3145728           0  1073741824

[/SIDE_DATA]
DISPOSITION:attached_pic=0
TAG:language=und
TAG:handler_name=VideoHandler
[/STREAM]
[STREAM]
index=1
codec_name=mjpeg
codec_type=video
codec_tag_string=[0][0][0][0]
time_base=1/44100
DISPOSITION:attached_pic=1
TAG:language=fra
[/STREAM]
[FORMAT]
format_name=mov,mp4,m4a,3gp,3g2,mj2
duration=1.080000
TAG:Title=a = b
[/FORMAT]
";

    #[test]
    fn an_answer_is_read() {
        let reading = Reading::parse(ANSWER).expect("read");
        assert_eq!(reading.format, "mov,mp4,m4a,3gp,3g2,mj2");
        assert_eq!(reading.length, Some(1.08));
        assert_eq!(reading.tags["title"], "a = b");
        // One of them does not say where it is.
        assert!(reading.order.is_empty());
        let placed = ANSWER.replace("pos=N/A", "pos=40");
        assert_eq!(Reading::parse(&placed).expect("read").order, [0, 0, 1]);
        let [video, cover] = &reading.tracks[..] else {
            panic!("{reading:?}");
        };
        assert_eq!((video.kind, video.codec.as_str()), (Kind::Video, "h264"));
        assert_eq!(video.entry.as_deref(), Some("avc1"));
        assert_eq!((&cover.entry, &video.language), (&None, &None));
        let looks = [
            ("displaymatrix", "0 65536 0 -65536 0 0 3145728 0 1073741824"),
            ("sample_aspect_ratio", "4:3"),
            ("width", "64"),
        ];
        let looks = looks.map(|(key, value)| (key.to_owned(), value.to_owned()));
        assert_eq!(video.looks, looks.into());
        assert_eq!(video.settings.as_deref(), Some("MD5:dd"));
        assert_eq!(cover.kind, Kind::Cover);
        assert_eq!(cover.language.as_deref(), Some("fra"));
        assert_eq!(cover.settings, None);

        let first = &video.samples.as_ref().expect("samples")[0];
        assert_eq!((first.size, first.place), (18, Some(48)));
        assert_eq!(first.data, b"\0\0\0\x0e=A[/PACKET]\n=\xff");
        assert_eq!((first.at, first.lasts), (Some(0.04), Some(0.04)));
        assert!(first.key && !first.hidden);
        let second = &video.samples.as_ref().expect("samples")[1];
        assert_eq!((second.at, second.lasts, second.place), (None, None, None));
        assert!(!second.key && second.data.is_empty());
        assert_eq!(cover.samples.as_ref().expect("samples")[0].data, [7]);
        assert!(cover.samples.as_ref().expect("samples")[0].hidden);
    }

    #[test]
    fn what_is_over_before_zero_is_hidden() {
        let at = |at: &str| {
            let packet = ANSWER.replace("pts_time=0.040000\n", &format!("pts_time={at}\n"));
            let reading = Reading::parse(&packet).expect("read");
            reading.tracks[0].samples.as_ref().expect("samples")[0].hidden
        };
        assert!(at("-0.040000") && at("-0.100000"));
        assert!(!at("-0.039000") && !at("0.000000") && !at("N/A"));
    }

    #[test]
    fn a_subtitle_in_an_mp4_is_read_without_its_length() {
        assert_eq!(words(b"\0\x05Hello"), Some(b"Hello".to_vec()));
        assert_eq!(words(b"\0\x05Hello\0\0\0\x0cstyl"), Some(b"Hello".to_vec()));
        assert_eq!(words(b"\0\0"), Some(vec![]));
        assert_eq!(words(b"\0\x05Hell"), None);
        assert_eq!(words(b"\0"), None);
    }

    #[test]
    fn half_an_answer_is_refused() {
        let half = &ANSWER[..ANSWER.len() / 2];
        assert!(Reading::parse(half).is_err());
        // One without the streams, and with them left out of order.
        assert!(Reading::parse(&ANSWER.replace("00000010: 3dff", "00000010: 3d  ")).is_err());
        let (packets, _) = ANSWER.split_once("[PROGRAM]").expect("packets first");
        assert!(Reading::parse(packets).is_err());
        assert!(Reading::parse("[STREAM]\nindex=1\n[/STREAM]\n").is_err());
    }

    #[test]
    fn boxes_are_named_in_order() {
        let mut file = Vec::new();
        for (size, name, rest) in [(8, b"ftyp", 0), (12, b"free", 4), (1, b"mdat", 0)] {
            file.extend(u32::to_be_bytes(size));
            file.extend(name);
            file.extend(vec![0; rest]);
        }
        file.extend(20_u64.to_be_bytes());
        file.extend([9; 4]);
        file.extend([0, 0, 0, 0]);
        file.extend(b"moov and what is in it");
        assert_eq!(boxes(&file), ["ftyp", "free", "mdat", "moov"]);
        assert!(boxes(b"\x1a\x45\xdf\xa3 a Matroska file").is_empty());
        assert!(boxes(b"").is_empty());
        // A size that leads nowhere ends the walk.
        assert_eq!(boxes(b"\0\0\0\x02ftyp"), ["ftyp"]);
    }
}
