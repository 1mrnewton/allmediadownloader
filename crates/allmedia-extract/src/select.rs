//! Picking formats with a small selector language. Pure functions, no I/O.
//!
//! ```text
//! selector  := alt ("/" alt)*            first alternative that matches wins
//! alt       := spec ("+" spec)?          "+" merges a video and an audio format
//! spec      := base filter*
//! base      := b | bv | bv* | ba | ba* | w | wv | wv* | wa | wa* | <format id>
//!              (also the long forms best, bestvideo, bestaudio, worst, ...)
//! filter    := "[" key op "?"? value "]"   "?" also accepts formats missing the key
//! key       := res | height | width | fps | tbr | filesize    (numbers)
//!            | ext | vcodec | acodec | protocol | language | id | note  (text)
//! op        := < <= > >= = !=   (numbers)
//!            | = != ^= $= *=    (text: equals, not, starts, ends, contains)
//! ```
//!
//! `+` merges only when it has to: if the video picked already has sound, it
//! is taken as it is. The order of the two does not matter. Two picks that
//! are not a video and an audio track are no match.
//!
//! `b` is the best format with both video and audio, `bv` the best
//! video-only one, `bv*` the best with any video, `ba`/`ba*` the same for
//! audio. `height` is the frame's height; `res` is its short side, which is
//! what people mean by "1080p" whichever way up the video is. Numbers accept `k`/`M`/`G` suffixes (`filesize<50M`).
//!
//! A video may come with several sound tracks. The original is taken before a
//! dubbed one, and before a variant of it with levelled loudness, also if
//! those have a higher bitrate: sites make them all a little different. The
//! words in a format's note tell them apart ([`DUBBED`] and those after it).
//! Any other track is there by its `language`, its `note` or its id.

use std::{cmp::Ordering, fmt};

use allmedia_types::{Format, FormatKind, Protocol};

use crate::util::{DESCRIBED, DUBBED, LEVELLED, VOICE_BOOST, is_noted};

/// The default: best video and audio merged, else the best single file, else
/// the best silent video (a clip that never had sound).
pub const DEFAULT_SELECTOR: &str = "bv*+ba/b/bv";

/// Choices offered in the UI, each backed by a selector string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Highest quality available.
    Best,
    /// Best at or below this resolution, e.g. 1080 for "1080p". Compares the
    /// frame's short side, so portrait video counts the same as landscape.
    MaxHeight(u32),
    /// Best that is MP4 video with M4A audio (plays everywhere).
    Compatible,
    /// Audio only.
    Audio,
}

impl Preset {
    pub fn selector(self) -> String {
        match self {
            Self::Best => DEFAULT_SELECTOR.to_owned(),
            Self::MaxHeight(h) => {
                format!("bv*[res<=?{h}]+ba/b[res<=?{h}]/wv*+ba/w/bv[res<=?{h}]/wv")
            }
            Self::Compatible => {
                "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/bv*+ba/b/bv[ext=mp4]/bv".to_owned()
            }
            Self::Audio => "ba/b".to_owned(),
        }
    }
}

/// What a selector picked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Selection<'a> {
    /// Download this one format as is.
    Single(&'a Format),
    /// Download both and merge: the video track from `video`, the audio
    /// track from `audio`.
    Merge {
        video: &'a Format,
        audio: &'a Format,
    },
}

/// A parse error, with the byte offset where it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorError {
    pub at: usize,
    pub message: String,
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid format selector at {}: {}",
            self.at, self.message
        )
    }
}

impl std::error::Error for SelectorError {}

/// A parsed selector. Parse once, use for many items (a whole playlist).
#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    alts: Vec<Vec<Spec>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Spec {
    base: Base,
    filters: Vec<Filter>,
}

impl Spec {
    /// Asks for sound (`ba`, `wa*`, ...) rather than a picture or an id.
    fn wants_audio(&self) -> bool {
        matches!(self.base, Base::Rank { want, .. } if want.audio_first())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Base {
    /// `b`/`w` and the video/audio variants.
    Rank {
        best: bool,
        want: Want,
    },
    Id(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Video and audio together.
    Muxed,
    VideoOnly,
    AnyVideo,
    AudioOnly,
    AnyAudio,
}

impl Want {
    fn accepts(self, kind: FormatKind) -> bool {
        match self {
            Self::Muxed => kind == FormatKind::Muxed,
            Self::VideoOnly => kind == FormatKind::VideoOnly,
            Self::AnyVideo => kind.has_video(),
            Self::AudioOnly => kind == FormatKind::AudioOnly,
            Self::AnyAudio => kind.has_audio(),
        }
    }

    fn audio_first(self) -> bool {
        matches!(self, Self::AudioOnly | Self::AnyAudio)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Filter {
    key: Key,
    op: Op,
    value: Value,
    /// `?`: formats without this field pass.
    lenient: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    /// The short side of the frame.
    Res,
    Height,
    Width,
    Fps,
    Tbr,
    Filesize,
    Ext,
    Vcodec,
    Acodec,
    Protocol,
    Language,
    Id,
    Note,
}

impl Key {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "res" => Self::Res,
            "height" => Self::Height,
            "width" => Self::Width,
            "fps" => Self::Fps,
            "tbr" => Self::Tbr,
            "filesize" => Self::Filesize,
            "ext" => Self::Ext,
            "vcodec" => Self::Vcodec,
            "acodec" => Self::Acodec,
            "protocol" => Self::Protocol,
            "language" => Self::Language,
            "id" | "format_id" => Self::Id,
            "note" => Self::Note,
            _ => return None,
        })
    }

    fn numeric(self) -> bool {
        matches!(
            self,
            Self::Res | Self::Height | Self::Width | Self::Fps | Self::Tbr | Self::Filesize
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    Starts,
    Ends,
    Contains,
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Num(f64),
    Text(String),
}

impl Selector {
    pub fn parse(input: &str) -> Result<Self, SelectorError> {
        Parser { input, pos: 0 }.selector()
    }

    /// Picks from `formats`. `duration_ms` lets `filesize` filters use an
    /// estimate when the exact size isn't known. `None` if nothing matches.
    pub fn select<'a>(
        &self,
        formats: &'a [Format],
        duration_ms: Option<u64>,
    ) -> Option<Selection<'a>> {
        self.alts.iter().find_map(|alt| match alt.as_slice() {
            [one] => pick(one, formats, duration_ms).map(Selection::Single),
            [first, second] => {
                // `ba+bv` means the same as `bv+ba`.
                let (video, audio) = if first.wants_audio() && !second.wants_audio() {
                    (second, first)
                } else {
                    (first, second)
                };
                let video = pick(video, formats, duration_ms)?;
                // A file with its own sound needs no other track, and must
                // not lose its sound to one (a post's music, a dub).
                if video.kind == FormatKind::Muxed && audio.wants_audio() {
                    return Some(Selection::Single(video));
                }
                let audio = pick(audio, formats, duration_ms)?;
                combine(video, audio)
            }
            _ => None,
        })
    }
}

impl std::str::FromStr for Selector {
    type Err = SelectorError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Puts two picks together by what they carry: one must be audio only, the
/// other must have video. Anything else can't be merged and is no match.
fn combine<'a>(a: &'a Format, b: &'a Format) -> Option<Selection<'a>> {
    // The same format twice (e.g. `b+b`) is just that format.
    if std::ptr::eq(a, b) {
        return Some(Selection::Single(a));
    }
    let (video, audio) = match (a.kind, b.kind) {
        (FormatKind::AudioOnly, _) => (b, a),
        (_, FormatKind::AudioOnly) => (a, b),
        _ => return None,
    };
    match video.kind {
        FormatKind::Muxed => Some(Selection::Single(video)),
        FormatKind::VideoOnly => Some(Selection::Merge { video, audio }),
        FormatKind::AudioOnly => None,
    }
}

fn pick<'a>(spec: &Spec, formats: &'a [Format], duration_ms: Option<u64>) -> Option<&'a Format> {
    let mut candidates = formats
        .iter()
        .enumerate()
        .filter(|(_, f)| spec.filters.iter().all(|flt| flt.passes(f, duration_ms)));
    match &spec.base {
        Base::Id(id) => candidates.find(|(_, f)| f.id == *id).map(|(_, f)| f),
        Base::Rank { best, want } => {
            let ranked =
                candidates
                    .filter(|(_, f)| want.accepts(f.kind))
                    .max_by(|(ia, a), (ib, b)| {
                        let turned = |o: Ordering| if *best { o } else { o.reverse() };
                        let coding = compare(&coding(a, duration_ms), &coding(b, duration_ms))
                            // Sites tend to list formats worst to best: on a tie,
                            // the later one wins.
                            .then(ia.cmp(ib));
                        turned(compare(&picture(a, *want), &picture(b, *want)))
                            // The lowest quality wanted is still that of the
                            // original.
                            .then(sound(a).cmp(&sound(b)))
                            .then(turned(coding))
                    });
            ranked.map(|(_, f)| f)
        }
    }
}

fn compare<const N: usize>(a: &[f64; N], b: &[f64; N]) -> Ordering {
    a.partial_cmp(b).unwrap_or(Ordering::Equal)
}

/// How good the picture is: its size, then its frame rate. All the same where
/// sound is asked for.
fn picture(f: &Format, want: Want) -> [f64; 2] {
    if want.audio_first() {
        return [0.0; 2];
    }
    let n = |v: Option<u32>| f64::from(v.unwrap_or(0));
    [
        n(f.height).max((n(f.width) * n(f.height)).sqrt()),
        f64::from(f.fps.unwrap_or(0.0)),
    ]
}

/// How near the sound is to the original: whether it is the original's, then
/// whether nothing was done to its loudness.
fn sound(f: &Format) -> (bool, bool) {
    let without = |words: [&str; 2]| !words.iter().any(|w| is_noted(f, w));
    (
        without([DUBBED, DESCRIBED]),
        without([LEVELLED, VOICE_BOOST]),
    )
}

/// What the picture and the sound were made into: the bitrate, the size, how
/// the file comes.
fn coding(f: &Format, duration_ms: Option<u64>) -> [f64; 3] {
    // Prefer plain HTTP files over streams, and MP4/M4A at equal quality.
    let delivery = match f.protocol {
        Protocol::Http => 2.0,
        Protocol::Dash => 1.0,
        Protocol::Hls => 0.0,
    } + if matches!(f.ext.as_str(), "mp4" | "m4a") {
        0.5
    } else {
        0.0
    };
    [
        f64::from(f.tbr_kbps.unwrap_or(0)),
        f.estimated_size(duration_ms).unwrap_or(0) as f64,
        delivery,
    ]
}

/// The short side of the frame, or the height when that is all we know.
fn short_side(f: &Format) -> Option<u32> {
    match (f.width, f.height) {
        (Some(w), Some(h)) => Some(w.min(h)),
        (_, h) => h,
    }
}

impl Filter {
    fn passes(&self, f: &Format, duration_ms: Option<u64>) -> bool {
        match &self.value {
            Value::Num(want) => {
                let have = match self.key {
                    Key::Res => short_side(f).map(f64::from),
                    Key::Height => f.height.map(f64::from),
                    Key::Width => f.width.map(f64::from),
                    Key::Fps => f.fps.map(f64::from),
                    Key::Tbr => f.tbr_kbps.map(f64::from),
                    Key::Filesize => f.estimated_size(duration_ms).map(|s| s as f64),
                    _ => None,
                };
                let Some(have) = have else {
                    return self.lenient;
                };
                match self.op {
                    Op::Lt => have < *want,
                    Op::Le => have <= *want,
                    Op::Gt => have > *want,
                    Op::Ge => have >= *want,
                    Op::Eq => have == *want,
                    Op::Ne => have != *want,
                    _ => false,
                }
            }
            Value::Text(want) => {
                let have = match self.key {
                    Key::Ext => Some(f.ext.as_str()),
                    Key::Vcodec => f.vcodec.as_deref(),
                    Key::Acodec => f.acodec.as_deref(),
                    Key::Protocol => Some(match f.protocol {
                        Protocol::Http => "http",
                        Protocol::Hls => "hls",
                        Protocol::Dash => "dash",
                    }),
                    Key::Language => f.language.as_deref(),
                    Key::Id => Some(f.id.as_str()),
                    Key::Note => f.note.as_deref(),
                    _ => None,
                };
                let Some(have) = have else {
                    return self.lenient;
                };
                let (have, want) = (have.to_ascii_lowercase(), want.to_ascii_lowercase());
                match self.op {
                    Op::Eq => have == want,
                    Op::Ne => have != want,
                    Op::Starts => have.starts_with(&want),
                    Op::Ends => have.ends_with(&want),
                    Op::Contains => have.contains(&want),
                    _ => false,
                }
            }
        }
    }
}

// ---- parser ----------------------------------------------------------------

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl Parser<'_> {
    fn err<T>(&self, message: impl Into<String>) -> Result<T, SelectorError> {
        Err(SelectorError {
            at: self.pos,
            message: message.into(),
        })
    }

    fn rest(&self) -> &str {
        &self.input[self.pos..]
    }

    fn skip_spaces(&mut self) {
        let trimmed = self.rest().trim_start();
        self.pos = self.input.len() - trimmed.len();
    }

    fn eat(&mut self, s: &str) -> bool {
        self.skip_spaces();
        if self.rest().starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn selector(mut self) -> Result<Selector, SelectorError> {
        let mut alts = vec![self.alt()?];
        while self.eat("/") {
            alts.push(self.alt()?);
        }
        self.skip_spaces();
        if !self.rest().is_empty() {
            return self.err(format!("unexpected {:?}", self.rest()));
        }
        Ok(Selector { alts })
    }

    fn alt(&mut self) -> Result<Vec<Spec>, SelectorError> {
        let mut specs = vec![self.spec()?];
        if self.eat("+") {
            specs.push(self.spec()?);
            if self.eat("+") {
                return self.err("only two formats can be merged");
            }
        }
        Ok(specs)
    }

    fn spec(&mut self) -> Result<Spec, SelectorError> {
        self.skip_spaces();
        let word_len = self
            .rest()
            .find(|c: char| matches!(c, '/' | '+' | '[' | ']') || c.is_whitespace())
            .unwrap_or(self.rest().len());
        let word = &self.rest()[..word_len];
        if word.is_empty() {
            return self.err("expected a format");
        }
        let base = match word {
            "b" | "best" => Base::Rank {
                best: true,
                want: Want::Muxed,
            },
            "w" | "worst" => Base::Rank {
                best: false,
                want: Want::Muxed,
            },
            "bv" | "bestvideo" => Base::Rank {
                best: true,
                want: Want::VideoOnly,
            },
            "wv" | "worstvideo" => Base::Rank {
                best: false,
                want: Want::VideoOnly,
            },
            "bv*" | "bestvideo*" | "b*" | "best*" => Base::Rank {
                best: true,
                want: Want::AnyVideo,
            },
            "wv*" | "worstvideo*" | "w*" | "worst*" => Base::Rank {
                best: false,
                want: Want::AnyVideo,
            },
            "ba" | "bestaudio" => Base::Rank {
                best: true,
                want: Want::AudioOnly,
            },
            "wa" | "worstaudio" => Base::Rank {
                best: false,
                want: Want::AudioOnly,
            },
            "ba*" | "bestaudio*" => Base::Rank {
                best: true,
                want: Want::AnyAudio,
            },
            "wa*" | "worstaudio*" => Base::Rank {
                best: false,
                want: Want::AnyAudio,
            },
            id => Base::Id(id.to_owned()),
        };
        self.pos += word_len;
        let mut filters = Vec::new();
        while self.rest().starts_with('[') {
            filters.push(self.filter()?);
        }
        Ok(Spec { base, filters })
    }

    fn filter(&mut self) -> Result<Filter, SelectorError> {
        self.pos += 1; // '['
        let Some(end) = self.rest().find(']') else {
            return self.err("missing ']'");
        };
        let body = &self.rest()[..end];
        let start = self.pos;
        let op_at = body
            .find(['<', '>', '=', '!', '^', '$', '*'])
            .unwrap_or(body.len());
        let key_text = body[..op_at].trim();
        let Some(key) = Key::parse(key_text) else {
            return self.err(format!("unknown field {key_text:?}"));
        };
        let after = &body[op_at..];
        let (op, op_len) = [
            ("<=", Op::Le),
            (">=", Op::Ge),
            ("!=", Op::Ne),
            ("^=", Op::Starts),
            ("$=", Op::Ends),
            ("*=", Op::Contains),
            ("<", Op::Lt),
            (">", Op::Gt),
            ("=", Op::Eq),
        ]
        .iter()
        .find(|(s, _)| after.starts_with(s))
        .map(|(s, op)| (*op, s.len()))
        .ok_or_else(|| SelectorError {
            at: start + op_at,
            message: "expected a comparison".into(),
        })?;
        let mut value_text = &after[op_len..];
        let lenient = value_text.starts_with('?');
        if lenient {
            value_text = &value_text[1..];
        }
        let value_text = value_text.trim();
        if value_text.is_empty() {
            return self.err("missing value");
        }
        let value = if key.numeric() {
            if matches!(op, Op::Starts | Op::Ends | Op::Contains) {
                return self.err("text comparison on a number field");
            }
            match parse_number(value_text) {
                Some(n) => Value::Num(n),
                None => return self.err(format!("not a number: {value_text:?}")),
            }
        } else {
            if matches!(op, Op::Lt | Op::Le | Op::Gt | Op::Ge) {
                return self.err("number comparison on a text field");
            }
            Value::Text(value_text.to_owned())
        };
        self.pos += end + 1;
        Ok(Filter {
            key,
            op,
            value,
            lenient,
        })
    }
}

/// `720`, `1.5`, `50M`, `2G`, `500k` (decimal multipliers, plus `Ki`/`Mi`/`Gi`).
fn parse_number(s: &str) -> Option<f64> {
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let unit = unit.trim_end_matches(['B', 'b']);
    let mult = match unit {
        "" => 1.0,
        "k" | "K" => 1e3,
        "M" | "m" => 1e6,
        "G" | "g" => 1e9,
        "Ki" => 1024.0,
        "Mi" => 1024.0 * 1024.0,
        "Gi" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some(n * mult)
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_types::Headers;
    use url::Url;

    fn f(id: &str, kind: FormatKind, ext: &str, height: Option<u32>, tbr: u32) -> Format {
        Format {
            id: id.into(),
            kind,
            protocol: Protocol::Http,
            url: Url::parse("https://cdn.example/x").expect("url"),
            track: None,
            ext: ext.into(),
            vcodec: kind.has_video().then(|| "avc1".into()),
            acodec: kind.has_audio().then(|| "mp4a".into()),
            width: height.map(|h| h * 16 / 9),
            height,
            fps: kind.has_video().then_some(30.0),
            tbr_kbps: Some(tbr),
            filesize: None,
            language: None,
            note: None,
            http_headers: Headers::new(),
        }
    }

    /// A typical site: two muxed files, three video-only, two audio-only.
    fn formats() -> Vec<Format> {
        use FormatKind::*;
        vec![
            f("360", Muxed, "mp4", Some(360), 600),
            f("720", Muxed, "mp4", Some(720), 2000),
            f("v480", VideoOnly, "mp4", Some(480), 900),
            f("v1080", VideoOnly, "mp4", Some(1080), 4000),
            f("v2160", VideoOnly, "webm", Some(2160), 12000),
            f("a64", AudioOnly, "m4a", None, 64),
            f("a128", AudioOnly, "webm", None, 128),
        ]
    }

    fn pick(sel: &str) -> Option<String> {
        pick_from(sel, &formats())
    }

    /// The id picked, or `video+audio` for a merge.
    fn pick_from(sel: &str, fs: &[Format]) -> Option<String> {
        let s = Selector::parse(sel).expect("parses");
        s.select(fs, Some(60_000)).map(|s| match s {
            Selection::Single(f) => f.id.clone(),
            Selection::Merge { video, audio } => format!("{}+{}", video.id, audio.id),
        })
    }

    #[test]
    fn bases() {
        assert_eq!(pick("b").as_deref(), Some("720"));
        assert_eq!(pick("w").as_deref(), Some("360"));
        assert_eq!(pick("bv").as_deref(), Some("v2160"));
        assert_eq!(pick("wv").as_deref(), Some("v480"));
        assert_eq!(pick("ba").as_deref(), Some("a128"));
        assert_eq!(pick("wa").as_deref(), Some("a64"));
        // "Any audio" includes muxed files; ranked by total bitrate.
        assert_eq!(pick("ba*").as_deref(), Some("720"));
        assert_eq!(pick("bv*+ba").as_deref(), Some("v2160+a128"));
        assert_eq!(pick("v480+a64").as_deref(), Some("v480+a64"));
        assert_eq!(pick("b+b").as_deref(), Some("720"));
    }

    #[test]
    fn filters_and_fallbacks() {
        assert_eq!(pick("bv*[height<=1080]+ba").as_deref(), Some("v1080+a128"));
        assert_eq!(
            pick("bv[ext=mp4]+ba[ext=m4a]").as_deref(),
            Some("v1080+a64")
        );
        assert_eq!(pick("b[height>720]").as_deref(), None);
        assert_eq!(pick("b[height>720]/w").as_deref(), Some("360"));
        assert_eq!(
            pick("bv[vcodec^=AVC][height<1000]").as_deref(),
            Some("v480")
        );
        assert_eq!(pick("ba[ext!=webm]").as_deref(), Some("a64"));
        // 128 kbit/s for 60 s = 960 kB.
        assert_eq!(pick("ba[filesize<900k]").as_deref(), Some("a64"));
        // Audio has no height: excluded unless lenient.
        assert_eq!(pick("ba*[height<=480]").as_deref(), Some("360"));
        assert_eq!(pick("ba[height<=?480]").as_deref(), Some("a128"));
        assert_eq!(pick("nope/720").as_deref(), Some("720"));
    }

    #[test]
    fn res_is_the_short_side() {
        let portrait = |id: &str, w: u32, h: u32| Format {
            width: Some(w),
            ..f(id, FormatKind::Muxed, "mp4", Some(h), h)
        };
        let fs = [
            portrait("576", 576, 1024),
            portrait("720", 720, 1280),
            portrait("1080", 1080, 1920),
        ];
        assert_eq!(pick_from("b[res<=1080]", &fs).as_deref(), Some("1080"));
        assert_eq!(pick_from("b[res<1080]", &fs).as_deref(), Some("720"));
        // `height` keeps meaning the frame's height.
        assert_eq!(pick_from("b[height<=1080]", &fs).as_deref(), Some("576"));

        // Landscape, and a format that only states its height.
        assert_eq!(pick("bv[res<=1080]").as_deref(), Some("v1080"));
        let height_only = [Format {
            width: None,
            ..f("h", FormatKind::Muxed, "mp4", Some(720), 1)
        }];
        assert_eq!(pick_from("b[res=720]", &height_only).as_deref(), Some("h"));
        let unknown = [f("u", FormatKind::Muxed, "mp4", None, 1)];
        assert_eq!(pick_from("b[res<=720]", &unknown), None);
        assert_eq!(pick_from("b[res<=?720]", &unknown).as_deref(), Some("u"));
    }

    #[test]
    fn presets_parse_and_pick() {
        let fs = formats();
        for (preset, want) in [
            (Preset::Best, "v2160+a128"),
            (Preset::MaxHeight(1080), "v1080+a128"),
            (Preset::MaxHeight(240), "360"), // nothing that small: smallest, with its own sound
            (Preset::Compatible, "v1080+a64"),
            (Preset::Audio, "a128"),
        ] {
            let sel = Selector::parse(&preset.selector()).expect("preset parses");
            let got = match sel.select(&fs, None).expect("picks") {
                Selection::Single(f) => f.id.clone(),
                Selection::Merge { video, audio } => format!("{}+{}", video.id, audio.id),
            };
            assert_eq!(got, want, "{preset:?}");
        }
    }

    #[test]
    fn max_height_counts_portrait_by_its_short_side() {
        let fs = [(576, 1024), (1080, 1920), (720, 1280), (1440, 2560)].map(|(w, h)| Format {
            width: Some(w),
            ..f(&w.to_string(), FormatKind::Muxed, "mp4", Some(h), h)
        });
        for (cap, want) in [(1080, "1080"), (720, "720"), (480, "576")] {
            let got = pick_from(&Preset::MaxHeight(cap).selector(), &fs);
            assert_eq!(got.as_deref(), Some(want), "{cap}");
        }
    }

    #[test]
    fn a_video_with_sound_is_not_merged() {
        use FormatKind::*;
        // Like a short-video post: whole files, plus the music track alone.
        let fs = [
            f("540", Muxed, "mp4", Some(960), 900),
            f("1080", Muxed, "mp4", Some(1920), 2700),
            f("sound", AudioOnly, "mp3", None, 128),
        ];
        for sel in ["bv*+ba", "bv*+ba*", DEFAULT_SELECTOR] {
            assert_eq!(pick_from(sel, &fs).as_deref(), Some("1080"), "{sel}");
        }
        // No separate audio needed either.
        assert_eq!(pick_from("bv*+ba", &fs[..2]).as_deref(), Some("1080"));
        // Silent video still gets its audio.
        assert_eq!(pick("bv*+ba").as_deref(), Some("v2160+a128"));
    }

    #[test]
    fn merges_are_a_video_and_an_audio_track() {
        // Either order, by rank or by id.
        assert_eq!(pick("ba+bv").as_deref(), Some("v2160+a128"));
        assert_eq!(pick("a64+v480").as_deref(), Some("v480+a64"));
        assert_eq!(pick("ba+v480").as_deref(), Some("v480+a128"));
        // Two of a kind: the next alternative is tried.
        for sel in ["bv+wv", "ba+wa", "b+w", "bv+b", "v480+v1080", "a64+a128"] {
            assert_eq!(pick(sel), None, "{sel}");
            assert_eq!(pick(&format!("{sel}/w")).as_deref(), Some("360"), "{sel}");
        }
        // "Any audio" may land on a whole file, which is not an audio track.
        assert_eq!(pick("bv+ba*/bv+ba").as_deref(), Some("v2160+a128"));
        // A whole file named by id keeps its sound.
        assert_eq!(pick("720+a128").as_deref(), Some("720"));
        assert_eq!(pick("a128+720").as_deref(), Some("720"));
        // An id that is not there is still no match.
        assert_eq!(pick("720+nope"), None);
    }

    #[test]
    fn silent_video_is_the_last_resort() {
        use FormatKind::*;
        let silent = [
            f("s480", VideoOnly, "mp4", Some(480), 500),
            f("s720", VideoOnly, "mp4", Some(720), 900),
            f("s1080", VideoOnly, "webm", Some(1080), 1500),
        ];
        for (preset, want) in [
            (Preset::Best, Some("s1080")),
            (Preset::MaxHeight(720), Some("s720")),
            (Preset::MaxHeight(240), Some("s480")),
            (Preset::Compatible, Some("s720")),
            (Preset::Audio, None),
        ] {
            let got = pick_from(&preset.selector(), &silent);
            assert_eq!(got.as_deref(), want, "{preset:?}");
        }
        let one = &silent[..1];
        assert_eq!(pick_from(DEFAULT_SELECTOR, one).as_deref(), Some("s480"));
        assert_eq!(
            pick_from(&Preset::Compatible.selector(), &silent[2..]).as_deref(),
            Some("s1080")
        );

        // A file with sound beats a sharper silent one.
        let mut mixed = silent.to_vec();
        mixed.push(f("360", Muxed, "mp4", Some(360), 600));
        assert_eq!(pick_from(DEFAULT_SELECTOR, &mixed).as_deref(), Some("360"));
    }

    #[test]
    fn muxed_only_site_falls_back_to_best_file() {
        let fs: Vec<Format> = formats()
            .into_iter()
            .filter(|f| f.kind == FormatKind::Muxed)
            .collect();
        let sel = Selector::parse(DEFAULT_SELECTOR).expect("parses");
        assert!(matches!(sel.select(&fs, None), Some(Selection::Single(f)) if f.id == "720"));
    }

    #[test]
    fn ties_prefer_later_and_http() {
        let mut a = f("hls", FormatKind::Muxed, "mp4", Some(720), 2000);
        a.protocol = Protocol::Hls;
        let b = f("http", FormatKind::Muxed, "mp4", Some(720), 2000);
        let fs = vec![b, a];
        let sel = Selector::parse("b").expect("parses");
        assert!(matches!(sel.select(&fs, None), Some(Selection::Single(f)) if f.id == "http"));
    }

    /// The sound tracks of one video, in every order a site may list them.
    #[test]
    fn the_original_sound_comes_first() {
        use FormatKind::*;
        let track = |id: &str, note: Option<&str>, language: &str, tbr| Format {
            note: note.map(str::to_owned),
            language: Some(language.to_owned()),
            ..f(id, AudioOnly, "m4a", None, tbr)
        };
        let in_every_order = |formats: [Format; 5]| {
            (0..5).flat_map(move |turn| {
                let mut turned = formats.clone();
                turned.rotate_left(turn);
                let mut back = turned.clone();
                back.reverse();
                [turned, back]
            })
        };
        let tracks = |[original, dubbed, levelled, boosted, described]: [u32; 5]| {
            [
                track("original", Some("English original"), "en", original),
                track("dubbed", Some("Arabic, dubbed"), "ar", dubbed),
                track("levelled", Some("English original, DRC"), "en", levelled),
                track(
                    "boosted",
                    Some("English original, voice boost"),
                    "en",
                    boosted,
                ),
                track(
                    "described",
                    Some("English, audio description"),
                    "en",
                    described,
                ),
            ]
        };
        // Equal bitrates, and the others a little above, as sites have them.
        for bitrates in [
            [128; 5],
            [125, 130, 126, 127, 131],
            [131, 125, 125, 125, 125],
        ] {
            for tracks in in_every_order(tracks(bitrates)) {
                let mut fs = vec![f("v1080", VideoOnly, "mp4", Some(1080), 4000)];
                fs.extend(tracks);
                for (selector, want) in [
                    ("ba", "original"),
                    ("ba*", "original"),
                    ("wa", "original"),
                    ("bv*+ba", "v1080+original"),
                    (DEFAULT_SELECTOR, "v1080+original"),
                    // Asked for, the others are there.
                    ("ba[language=ar]", "dubbed"),
                    ("ba[note*=drc]", "levelled"),
                    ("ba[note$=voice boost]", "boosted"),
                    ("described", "described"),
                ] {
                    let ids: Vec<&str> = fs.iter().map(|f| f.id.as_str()).collect();
                    let got = pick_from(selector, &fs);
                    assert_eq!(got.as_deref(), Some(want), "{selector} of {ids:?}");
                }
            }
        }

        // Levelled, the original is still nearer than a dub.
        let two = tracks([128, 140, 120, 0, 0]);
        assert_eq!(pick_from("ba", &two[1..3]).as_deref(), Some("levelled"));
        // Among originals, and among dubs, the bitrate decides as ever.
        let mut best = tracks([128; 5]).to_vec();
        best.push(track("better", Some("English original"), "en", 160));
        best.push(track("worse", None, "en", 48));
        assert_eq!(pick_from("ba", &best).as_deref(), Some("better"));
        assert_eq!(pick_from("wa", &best).as_deref(), Some("worse"));
        let dubs = [
            track("low", Some("Arabic, dubbed"), "ar", 48),
            track("high", Some("German, dubbed"), "de", 130),
            track("mid", Some("Arabic, dubbed"), "ar", 120),
        ];
        assert_eq!(pick_from("ba", &dubs).as_deref(), Some("high"));
        assert_eq!(pick_from("wa", &dubs).as_deref(), Some("low"));
    }

    #[test]
    fn a_file_with_the_original_sound_comes_first() {
        use FormatKind::*;
        let file = |id: &str, note: &str, height, tbr| Format {
            note: Some(note.to_owned()),
            ..f(id, Muxed, "mp4", Some(height), tbr)
        };
        let fs = [
            file("360", "360p", 360, 500),
            file("360-ar", "360p, dubbed", 360, 510),
            file("240-ar", "240p, dubbed", 240, 300),
            file("240", "240p", 240, 310),
        ];
        assert_eq!(pick_from("b", &fs).as_deref(), Some("360"));
        assert_eq!(pick_from("w", &fs).as_deref(), Some("240"));
        // But a larger picture is what `b` is about.
        assert_eq!(pick_from("b", &fs[1..]).as_deref(), Some("360-ar"));
    }

    #[test]
    fn parse_errors() {
        for bad in [
            "",
            "b+",
            "b+b+b",
            "b[",
            "b[height]",
            "b[size<3]",
            "b[height^=1]",
            "b[ext>3]",
            "b[height<abc]",
            "b]",
        ] {
            assert!(Selector::parse(bad).is_err(), "{bad:?} should fail");
        }
        let e = Selector::parse("b[colour=red]").expect_err("unknown field");
        assert!(e.to_string().contains("colour"));
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_number("720"), Some(720.0));
        assert_eq!(parse_number("1.5k"), Some(1500.0));
        assert_eq!(parse_number("50M"), Some(50e6));
        assert_eq!(parse_number("50MB"), Some(50e6));
        assert_eq!(parse_number("1Mi"), Some(1_048_576.0));
        assert_eq!(parse_number("5x"), None);
    }
}
