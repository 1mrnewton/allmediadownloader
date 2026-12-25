//! What is in the inputs, as ffmpeg sees them.
//!
//! Before it writes anything the backend runs ffmpeg with the inputs and no
//! output. ffmpeg opens them, prints what it found and ends, which takes a
//! few hundredths of a second. So a file that is not what the operation said
//! is known before the work starts, every stream is picked by its number,
//! and the times at which the files start are there to line them up.
//!
//! ffprobe would print the same as JSON, but not every ffmpeg comes with it.

use allmedia_media::{AudioCodec, Codec, StreamKind, SubtitleFormat, VideoCodec};

use crate::language;

/// One input: when it starts, how long it is, what it holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Seen {
    /// In seconds; `None` when ffmpeg cannot tell.
    pub(crate) start: Option<f64>,
    pub(crate) duration: Option<f64>,
    /// In the file's order.
    pub(crate) streams: Vec<SeenStream>,
}

/// One stream of an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SeenStream {
    /// ffmpeg's number for it within its file.
    pub(crate) index: usize,
    pub(crate) kind: SeenKind,
    /// ffmpeg's name for the codec: `h264`, `mov_text`.
    pub(crate) codec: String,
    /// As a BCP 47 tag.
    pub(crate) language: Option<String>,
    /// Whether anything is known of it beyond its codec. A broadcast can
    /// announce an audio track that never comes, and such a track cannot be
    /// written.
    pub(crate) empty: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeenKind {
    Video,
    Audio,
    Subtitle,
    /// A cover, which ffmpeg shows as a video stream of one frame.
    Picture,
    /// A font, say, in a Matroska file.
    Attachment,
    /// Timed data that is not for watching.
    Data,
}

impl SeenKind {
    pub(crate) fn is(self, kind: StreamKind) -> bool {
        matches!(
            (self, kind),
            (Self::Video, StreamKind::Video)
                | (Self::Audio, StreamKind::Audio)
                | (Self::Subtitle, StreamKind::Subtitle)
        )
    }
}

impl SeenStream {
    /// The codec in the pipeline's terms: `None` inside it for one the
    /// pipeline has no name for. `None` for what is not a stream to it.
    pub(crate) fn codec(&self) -> Option<Codec> {
        Some(match self.kind {
            SeenKind::Video => Codec::Video(match self.codec.as_str() {
                "h264" => Some(VideoCodec::H264),
                "hevc" => Some(VideoCodec::Hevc),
                "vp9" => Some(VideoCodec::Vp9),
                "av1" => Some(VideoCodec::Av1),
                _ => None,
            }),
            SeenKind::Audio => Codec::Audio(match self.codec.as_str() {
                "aac" => Some(AudioCodec::Aac),
                "opus" => Some(AudioCodec::Opus),
                "mp3" => Some(AudioCodec::Mp3),
                "vorbis" => Some(AudioCodec::Vorbis),
                "flac" => Some(AudioCodec::Flac),
                _ => None,
            }),
            SeenKind::Subtitle => Codec::Subtitle(match self.codec.as_str() {
                "webvtt" => Some(SubtitleFormat::WebVtt),
                "subrip" | "srt" => Some(SubtitleFormat::Srt),
                "ass" | "ssa" => Some(SubtitleFormat::Ass),
                "ttml" => Some(SubtitleFormat::Ttml),
                _ => None,
            }),
            _ => return None,
        })
    }
}

/// Collects what ffmpeg prints about its inputs, a line at a time.
///
/// Among that are the tags of the files, and while a line break in what a
/// tag says is printed as such, one in a tag's name starts a line that can
/// pass for ffmpeg's own. So a line counts only where ffmpeg would print it.
/// There is no output in such a run, and no line is read as the start of one.
#[derive(Debug, Default)]
pub(crate) struct Look {
    inputs: Vec<Seen>,
    /// Whether the newest input's own tags are over. They come between its
    /// name and its length, and can be called anything.
    past_tags: bool,
}

impl Look {
    pub(crate) fn push(&mut self, line: &str) {
        let Some(text) = line.trim_end().strip_prefix("[info] ") else {
            return;
        };
        if let Some(name) = text.strip_prefix("Input #") {
            let number = name.split_once(',').and_then(|(n, _)| n.parse().ok());
            if number == Some(self.inputs.len()) && (self.past_tags || self.inputs.is_empty()) {
                self.inputs.push(Seen::default());
                self.past_tags = false;
            }
            return;
        }
        let Some(input) = self.inputs.last_mut() else {
            return;
        };
        if let Some(times) = text.strip_prefix("  Duration: ") {
            self.past_tags = true;
            // The last one is ffmpeg's. What came before it was a tag.
            input.streams.clear();
            let mut parts = times.split(", ");
            input.duration = parts.next().and_then(clock);
            input.start = parts
                .find_map(|part| part.strip_prefix("start: "))
                .and_then(|start| start.trim().parse().ok());
            return;
        }
        // Streams stand further out than their tags do.
        let line = text.trim_start();
        if self.past_tags
            && text.len() - line.len() <= 4
            && let Some(stream) = line.strip_prefix("Stream #").and_then(stream)
            // One that is part of two programs is listed under both.
            && input.streams.iter().all(|seen| seen.index != stream.index)
        {
            input.streams.push(stream);
        }
    }

    /// The inputs that were opened, in order. ffmpeg opens them one after
    /// another and stops at the first it cannot, so with fewer than were
    /// given, the next one is the one that failed.
    pub(crate) fn finish(mut self) -> Vec<Seen> {
        for input in &mut self.inputs {
            input.streams.sort_by_key(|stream| stream.index);
        }
        self.inputs
    }
}

/// `0:1[0x2](eng): Audio: aac (LC) (mp4a / 0x6134706D), 44100 Hz, mono (default)`
fn stream(text: &str) -> Option<SeenStream> {
    let (_, text) = text.split_once(':')?;
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let index = text[..digits].parse().ok()?;
    let (label, text) = text[digits..].split_once(": ")?;
    let language = label
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .and_then(|(code, _)| language::tag(code));
    let (kind, text) = text.split_once(": ")?;
    let kind = match kind {
        "Video" if text.contains("(attached pic)") => SeenKind::Picture,
        "Video" => SeenKind::Video,
        "Audio" => SeenKind::Audio,
        "Subtitle" => SeenKind::Subtitle,
        "Attachment" => SeenKind::Attachment,
        _ => SeenKind::Data,
    };
    let codec = text.split([' ', ',']).next()?.to_owned();
    // Commas inside brackets are part of a value, but none of these two is
    // ever in brackets.
    let mut parts = text.split(", ").skip(1);
    let empty = match kind {
        SeenKind::Video => !parts.any(is_picture_size),
        SeenKind::Audio => parts.any(|part| part == "0 channels"),
        _ => false,
    };
    Some(SeenStream {
        index,
        kind,
        codec,
        language,
        empty,
    })
}

/// `160x120`, or `160x120 [SAR 1:1 DAR 4:3]`.
fn is_picture_size(part: &str) -> bool {
    let size = part.split(' ').next().unwrap_or(part);
    size.split_once('x').is_some_and(|(width, height)| {
        let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        number(width) && number(height)
    })
}

/// `00:01:02.50` in seconds. `N/A` is `None`.
fn clock(text: &str) -> Option<f64> {
    let mut seconds = 0.0;
    for part in text.trim().splitn(3, ':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(output: &str) -> Vec<Seen> {
        let mut look = Look::default();
        output.lines().for_each(|line| look.push(line));
        look.finish()
    }

    #[test]
    fn two_inputs() {
        let seen = look("\
[info] Input #0, matroska,webm, from 'file:v.mkv':
[info]   Metadata:
[info]     ENCODER         : Lavf62.12.101
[info]   Duration: 00:01:03.50, start: 1.000000, bitrate: 167 kb/s
[info]   Stream #0:0: Video: h264 (Main), yuv420p(progressive), 160x120 [SAR 1:1 DAR 4:3], 25 fps, 25 tbr, 1k tbn (default)
[info]     Metadata:
[info]       DURATION        : 00:00:03.000000000
[info] Input #1, mov,mp4,m4a,3gp,3g2,mj2, from 'file:a.m4a':
[info]   Duration: 01:00:02.00, start: -0.021333, bitrate: 75 kb/s
[info]   Stream #1:0[0x1](fre): Audio: aac (LC) (mp4a / 0x6134706D), 44100 Hz, mono, fltp, 69 kb/s (default)
[fatal] At least one output file must be specified
");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].start, Some(1.0));
        assert_eq!(seen[0].duration, Some(63.5));
        assert_eq!(seen[0].streams.len(), 1);
        assert_eq!(
            seen[0].streams[0].codec(),
            Some(Codec::Video(Some(VideoCodec::H264)))
        );
        assert_eq!(seen[0].streams[0].language, None);
        assert!(!seen[0].streams[0].empty);
        assert_eq!(seen[1].start, Some(-0.021333));
        assert_eq!(seen[1].duration, Some(3602.0));
        assert_eq!(
            seen[1].streams[0],
            SeenStream {
                index: 0,
                kind: SeenKind::Audio,
                codec: "aac".into(),
                language: Some("fr".into()),
                empty: false,
            }
        );
    }

    #[test]
    fn everything_a_file_may_hold() {
        let seen = look("\
[info] Input #0, matroska,webm, from 'file:v.mkv':
[info]   Duration: N/A, start: 0.000000, bitrate: N/A
[info]   Stream #0:0: Video: vp9 (Profile 0), yuv420p(tv), 160x120, 25 fps (default)
[info]   Stream #0:1(eng): Audio: opus, 48000 Hz, mono, fltp (default)
[info]   Stream #0:2(por): Subtitle: subrip (srt)
[info]   Stream #0:3: Video: mjpeg (Baseline), yuvj444p(pc), 32x32 [SAR 1:1 DAR 1:1], 90k tbr (attached pic)
[info]   Stream #0:4: Attachment: ttf
[info]   Stream #0:5(eng): Data: bin_data (text / 0x74786574), 0 kb/s
[info]   Stream #0:6: Audio: ac3, 48000 Hz, 5.1(side), fltp, 448 kb/s
");
        assert_eq!(seen[0].duration, None);
        let kinds: Vec<SeenKind> = seen[0].streams.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [
                SeenKind::Video,
                SeenKind::Audio,
                SeenKind::Subtitle,
                SeenKind::Picture,
                SeenKind::Attachment,
                SeenKind::Data,
                SeenKind::Audio,
            ]
        );
        let codecs: Vec<Option<Codec>> = seen[0].streams.iter().map(SeenStream::codec).collect();
        assert_eq!(codecs[0], Some(VideoCodec::Vp9.into()));
        assert_eq!(codecs[1], Some(AudioCodec::Opus.into()));
        assert_eq!(codecs[2], Some(SubtitleFormat::Srt.into()));
        assert_eq!(codecs[3], None);
        assert_eq!(codecs[6], Some(Codec::Audio(None)));
        assert_eq!(seen[0].streams[2].language.as_deref(), Some("pt"));
    }

    #[test]
    fn a_broadcast_lists_streams_by_programme() {
        let seen = look("\
[info] Input #0, mpegts, from 'pipe:0':
[info]   Duration: N/A, start: 1.456778, bitrate: N/A
[info]   Program 1
[info]     Metadata:
[info]       service_name    : Service01
[info]   Stream #0:1[0x101](und): Audio: aac (LC) ([15][0][0][0] / 0x000F), 44100 Hz, mono, fltp, 71 kb/s, start 1.456778
[info]   Stream #0:0[0x100]: Video: h264 (Main) ([27][0][0][0] / 0x001B), yuv420p(progressive), 160x120, 25 fps, 25 tbr, 90k tbn, start 1.480000
[info]   Program 2
[info]   Stream #0:0[0x100]: Video: h264 (Main) ([27][0][0][0] / 0x001B), yuv420p(progressive), 160x120, 25 fps, 25 tbr, 90k tbn, start 1.480000
");
        let order: Vec<usize> = seen[0].streams.iter().map(|s| s.index).collect();
        assert_eq!(order, [0, 1]);
        assert_eq!(seen[0].start, Some(1.456778));
    }

    #[test]
    fn a_track_that_never_came_is_empty() {
        let seen = look(
            "\
[info] Input #0, mpegts, from 'pipe:0':
[info]   Duration: N/A, start: 1.400000, bitrate: N/A
[info]   Stream #0:0[0x100]: Video: h264 ([27][0][0][0] / 0x001B), none, 90k tbr, 90k tbn
[info]   Stream #0:1[0x101]: Audio: aac ([15][0][0][0] / 0x000F), 0 channels
[info]   Stream #0:2[0x102]: Audio: aac ([15][0][0][0] / 0x000F), 48000 Hz, 10 channels
",
        );
        let empty: Vec<bool> = seen[0].streams.iter().map(|s| s.empty).collect();
        assert_eq!(empty, [true, true, false]);
    }

    #[test]
    fn other_lines_are_not_inputs() {
        let seen = look(
            "\
[info] Input #0, mp3, from 'file:a.mp3':
[info]   Metadata:
[info]     title           : Stream #0:7 is not one
[info]     Duration: 00:00:07.00, start: 7.000000
[info]     Stream #0:6: Audio: aac, 48000 Hz, mono, fltp: its name says so
[info]   Duration: 00:00:03.00, start: 0.000000, bitrate: 128 kb/s
[error] Stream #0:8: Video: h264, 1x1
[info]   Stream #0:0: Audio: mp3 (mp3float), 44100 Hz, stereo, fltp, 128 kb/s
[info]     Metadata:
[info]       Stream #0:5: Audio: aac, 48000 Hz, mono, fltp: its name says so
",
        );
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].streams.len(), 1);
        assert_eq!(seen[0].streams[0].index, 0);
        assert_eq!(seen[0].duration, Some(3.0));
        assert_eq!(look(""), []);
        assert_eq!(look("[info]   Stream #0:0: Audio: mp3, 1 Hz"), []);
    }

    #[test]
    fn names_of_tags_that_read_like_messages() {
        for name in [
            "Output #0, mp3, to 'file:b.mp3':",
            "Input #1, mp3, from 'file:b.mp3':",
            "Input #0, mp3, from 'file:b.mp3':",
            "Input #what",
            "  Duration: 00:00:09.00, start: 9.000000, bitrate: 1 kb/s",
            "  Duration: 00:00:09.00, start: 9.000000\n[info]   Stream #0:0: Audio: mp3, 1 Hz",
            "  Stream #0:0: Audio: mp3, 1 Hz",
        ] {
            let seen = look(&format!(
                "\
[info] Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'file:a.mp4':
[info]   Metadata:
[info]     KEY
[info] {name}: v
[info]     encoder         : Lavf62.12.101
[info]   Duration: 00:00:02.00, start: 0.000000, bitrate: 351 kb/s
[info]   Stream #0:0[0x1](und): Video: h264 (Main) (avc1 / 0x31637661), yuv420p, 128x96, 25 fps
[info] Input #1, mp3, from 'file:a.mp3':
[info]   Duration: 00:00:03.00, start: 0.000000, bitrate: 128 kb/s
[info]   Stream #1:0: Audio: mp3 (mp3float), 44100 Hz, stereo, fltp, 128 kb/s
"
            ));
            assert_eq!(seen.len(), 2, "{name}");
            for (seen, seconds, codec) in [(&seen[0], 2.0, "h264"), (&seen[1], 3.0, "mp3")] {
                assert_eq!(seen.duration, Some(seconds), "{name}");
                assert_eq!(seen.start, Some(0.0), "{name}");
                assert_eq!(seen.streams.len(), 1, "{name}");
                assert_eq!(seen.streams[0].codec, codec, "{name}");
            }
        }
    }
}
