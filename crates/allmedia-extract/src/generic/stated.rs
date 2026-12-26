//! What a page states about the file behind a link: the size of its picture
//! and what is in it.

use allmedia_types::{Format, FormatKind, Protocol};
use serde_json::{Map, Value};

use crate::{
    html::Tag,
    manifest::{Codecs, codec_kind},
};

/// The attributes of a `<source>` in which pages name its quality, the most
/// telling first. A title may be prose.
const LABELS: [&str; 4] = ["label", "res", "size", "data-res"];
const TITLE: &str = "title";
/// The sides a picture may have, in pixels. Other numbers are something else.
const SIDES: std::ops::RangeInclusive<u32> = 16..=16_384;
/// The heights that a number on its own may stand for.
const HEIGHTS: std::ops::RangeInclusive<u32> = 100..=8_640;
/// The heights that a number among other words stands for.
const USUAL_HEIGHTS: [u32; 12] = [
    144, 240, 270, 360, 480, 540, 576, 720, 1080, 1440, 2160, 4320,
];
/// Words for a quality, and about how many lines they stand for.
const WORDS: [(&str, u32); 4] = [("uhd", 2160), ("fhd", 1080), ("hd", 720), ("sd", 480)];
/// The most codecs read from one type.
const MAX_CODECS: usize = 16;

/// How good the picture is, as far as the page says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Quality {
    pub(super) width: Option<u32>,
    pub(super) height: Option<u32>,
    /// About how many lines a word such as `HD` stands for.
    lines: Option<u32>,
}

impl Quality {
    pub(super) fn of_size(width: Option<u32>, height: Option<u32>) -> Self {
        let side = |side: Option<u32>| side.filter(|side| SIDES.contains(side));
        Self {
            width: side(width),
            height: side(height),
            lines: None,
        }
    }

    /// What a `<source>` says of its file. Not for `<video>`: its size is that
    /// of the player on the page, and its title that of the video.
    pub(super) fn of_source(source: &Tag) -> Self {
        let side = |name: &str| source.attr(name).and_then(pixels);
        let size = Self::of_size(side("data-width"), side("data-height"));
        if size.height.is_some() {
            return size;
        }
        let labels = || LABELS.into_iter().filter_map(|name| source.attr(name));
        let title = source.attr(TITLE);
        labels()
            .find_map(|label| size_in(label).or_else(|| height_in(label)))
            .or_else(|| size_in(title?))
            .unwrap_or_else(|| Self {
                lines: labels().chain(title).find_map(lines_of_word),
                ..size
            })
    }

    /// What a JSON-LD object says of the file it links to.
    pub(super) fn of_object(object: &Map<String, Value>) -> Self {
        let side = |name: &str| {
            let value = object.get(name)?;
            // Some give a quantity: `{"value": 1280, "unitText": "px"}`.
            match value.get("value").unwrap_or(value) {
                Value::Number(number) => u32::try_from(number.as_u64()?).ok(),
                Value::String(text) => pixels(text),
                _ => None,
            }
        };
        Self::of_size(side("width"), side("height"))
    }

    /// Puts in what a later place says of the same file, which is as near to
    /// it as this one or nearer. Unless that says less: `HD` of a file whose
    /// size is known, or `1080p` of one of 1920x1080.
    pub(super) fn join(&mut self, later: Self) {
        let sides = [self.width, self.height];
        let says_less = match (later.width, later.height) {
            (None, None) => sides != [None, None] || !later.is_known(),
            (side, None) | (None, side) => sides.contains(&side),
            _ => false,
        };
        if !says_less {
            *self = later;
        }
    }

    /// Whether it says anything.
    fn is_known(self) -> bool {
        self != Self::default()
    }

    /// The height, or about what it is by the width, as of a wide picture, or
    /// by a word. Too vague to be told of a file on its own, but enough to tell
    /// the better of two.
    pub(super) fn about_height(self) -> Option<u32> {
        let by_width = || self.width.map(|width| width * 9 / 16);
        self.height.or_else(by_width).or(self.lines)
    }

    /// For comparing two: the higher the better, as the selector has it for a
    /// format of this width and [about this height](Self::about_height).
    pub(super) fn rank(self) -> u64 {
        let height = u64::from(self.about_height().unwrap_or(0));
        let area = u64::from(self.width.unwrap_or(0)) * height;
        area.max(height * height)
    }
}

/// Puts the codecs that a MIME type names into a format, and makes it what
/// they say it is. Of a stream its manifest knows better.
pub(super) fn add_codecs(format: &mut Format, mime: &str) {
    if format.protocol != Protocol::Http {
        return;
    }
    let list = codec_list(mime);
    let codecs = Codecs::of(&list);
    // One we do not know may be of either kind.
    if list.iter().all(|codec| codec_kind(codec).is_some()) {
        format.kind = match (&codecs.video, &codecs.audio) {
            (Some(_), Some(_)) => FormatKind::Muxed,
            (Some(_), None) => FormatKind::VideoOnly,
            (None, Some(_)) => FormatKind::AudioOnly,
            (None, None) => format.kind,
        };
    }
    format.vcodec = codecs.video;
    format.acodec = codecs.audio;
}

/// Whether a MIME type names codecs.
pub(super) fn names_codecs(mime: &str) -> bool {
    !codec_list(mime).is_empty()
}

/// The codecs in a type like `video/webm; codecs="vp9, opus"`. None if the
/// list is cut off, as by a quote in the wrong place.
fn codec_list(mime: &str) -> Vec<String> {
    let list = || {
        let mut parameters = mime.split_once(';')?.1;
        loop {
            let (name, value) = parameters.split_once('=')?;
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
            let (value, rest) = match quote {
                Some(quote) => value[1..].split_once(quote)?,
                None => value.split_once(';').unwrap_or((value, "")),
            };
            let name = name.trim_matches(|c: char| c == ';' || c.is_whitespace());
            if name.eq_ignore_ascii_case("codecs") {
                return Some(value);
            }
            parameters = rest;
        }
    };
    let codecs = list().unwrap_or_default().split(',').map(str::trim);
    codecs
        .filter(|codec| !codec.is_empty())
        .take(MAX_CODECS)
        .map(str::to_owned)
        .collect()
}

/// A number of pixels: `1280`, `1280px`, `4,000 px`.
fn pixels(text: &str) -> Option<u32> {
    let (number, rest) = leading_number(text.trim())?;
    let unit = rest.trim();
    (unit.is_empty() || unit.eq_ignore_ascii_case("px")).then_some(number)
}

/// The size in a text like `1920x1080`, `1080p60` or `4K`.
fn size_in(text: &str) -> Option<Quality> {
    let mut before = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let Some((number, after)) = leading_number(rest) else {
            before = Some(c);
            rest = rest.strip_prefix(c)?;
            continue;
        };
        if let Some(height) = after
            .trim_start()
            .strip_prefix(['x', 'X', '×'])
            .and_then(|after| leading_number(after.trim_start()))
            .map(|(height, _)| height)
        {
            let size = Quality::of_size(Some(number), Some(height));
            if size.width.is_some() && size.height.is_some() {
                return Some(size);
            }
        }
        let is_word = before.is_none_or(|c: char| !c.is_alphanumeric());
        let height = if let Some(after) = after.strip_prefix(['p', 'P', 'i', 'I']) {
            // Perhaps with a frame rate behind it.
            let after = after.trim_start_matches(|c: char| c.is_ascii_digit());
            Some(number).filter(|n| HEIGHTS.contains(n) && ends_word(after))
        } else if let Some(after) = after.strip_prefix(['k', 'K']) {
            let height = match number {
                2 => Some(1440),
                4 => Some(2160),
                8 => Some(4320),
                _ => None,
            };
            height.filter(|_| is_word && ends_word(after))
        } else {
            None
        };
        if height.is_some() {
            return Some(Quality::of_size(None, height));
        }
        before = Some('0');
        rest = after;
    }
    None
}

/// The height in a label that is a number, or has one that is a usual height
/// among its words: `720`, `HD 720`.
fn height_in(label: &str) -> Option<Quality> {
    let alone = label.trim().parse().ok().filter(|n| HEIGHTS.contains(n));
    let mut words = words(label).filter_map(|word| word.parse().ok());
    let height = alone.or_else(|| words.find(|n| USUAL_HEIGHTS.contains(n)))?;
    Some(Quality::of_size(None, Some(height)))
}

fn lines_of_word(text: &str) -> Option<u32> {
    let text = text.to_ascii_lowercase().replace("full hd", "fhd");
    let lines = |word: &str| WORDS.iter().find(|(w, _)| *w == word).map(|(_, n)| *n);
    words(&text).find_map(lines)
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
}

fn ends_word(rest: &str) -> bool {
    !rest.starts_with(|c: char| c.is_alphanumeric())
}

/// The whole number that `text` starts with, perhaps with commas between its
/// thousands, and what comes after it.
fn leading_number(text: &str) -> Option<(u32, &str)> {
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let mut end = digits(text);
    if (1..=3).contains(&end) {
        while text[end..].starts_with(',') && digits(&text[end + 1..]) == 3 {
            end += 4;
        }
    }
    if end == 0 {
        return None;
    }
    let number = text[..end].replace(',', "");
    // One that does not fit is no size, but it is still in the way.
    Some((number.parse().unwrap_or(u32::MAX), &text[end..]))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use url::Url;

    use super::*;
    use crate::util::new_format;

    fn source(attributes: &str) -> Quality {
        let html = format!("<source {attributes}>");
        Quality::of_source(&crate::html::tags(&html, "source")[0])
    }

    #[test]
    fn sizes_a_source_states() {
        for (attributes, width, height) in [
            (
                r#"data-width="1920" data-height="1080""#,
                Some(1920),
                Some(1080),
            ),
            (r#"data-height="720px""#, None, Some(720)),
            (r#"data-width="640" label="360p""#, None, Some(360)),
            (r#"data-width="640""#, Some(640), None),
            // What is said in numbers of its own goes first.
            (
                r#"label="1080p" data-width="640" data-height="360""#,
                Some(640),
                Some(360),
            ),
            (r#"label="1080p""#, None, Some(1080)),
            (r#"label="Full HD (1080P)""#, None, Some(1080)),
            (r#"label="2160p60 HDR""#, None, Some(2160)),
            (r#"label="1080i""#, None, Some(1080)),
            (r#"label="4K""#, None, Some(2160)),
            (r#"label="720""#, None, Some(720)),
            (r#"label="HD 720""#, None, Some(720)),
            (r#"label="1280 x 720""#, Some(1280), Some(720)),
            (r#"label="SD" res="480""#, None, Some(480)),
            (r#"res="640X360""#, Some(640), Some(360)),
            (r#"size="576""#, None, Some(576)),
            (r#"data-res="240p""#, None, Some(240)),
            (
                r#"title="Original file, 4,000 × 2,250 (5.44 Mbps)""#,
                Some(4000),
                Some(2250),
            ),
            (r#"title="clip.1080p.vp9.webm""#, None, Some(1080)),
            // Numbers that are something else.
            (r#"size="1048576""#, None, None),
            (r#"size="12.4 MB""#, None, None),
            (r#"label="60p""#, None, None),
            (r#"label="Camera 2""#, None, None),
            (r#"label="480 kbps" title="480""#, None, Some(480)),
            (r#"title="The summer of 720""#, None, None),
            (r#"title="5 x 5""#, None, None),
            (r#"label="mp4k""#, None, None),
            (r#"label="99999999999p""#, None, None),
            (r#"data-width="0" data-height="0""#, None, None),
            (r#"width="640" height="360""#, None, None),
            (r#"label="é×é 1x""#, None, None),
            ("", None, None),
        ] {
            let got = source(attributes);
            assert_eq!((got.width, got.height), (width, height), "{attributes}");
        }
    }

    #[test]
    fn words_and_widths_rank() {
        let hd = source(r#"label="HD""#);
        assert_eq!((hd.width, hd.height), (None, None));
        let ranked = ["", "SD", "HD", "Full HD", "UHD"].map(|label| {
            let quality = source(&format!(r#"label="{label}""#));
            quality.rank()
        });
        assert!(ranked.is_sorted_by(|a, b| a < b), "{ranked:?}");
        let ranked = [
            r#"label="360p""#,
            r#"label="SD""#,
            r#"label="540p""#,
            r#"label="HD""#,
            r#"data-width="1920""#,
            r#"label="UHD""#,
        ]
        .map(|attributes| source(attributes).rank());
        assert!(ranked.is_sorted_by(|a, b| a < b), "{ranked:?}");
        // A number goes before a word.
        let both = source(r#"data-width="640" label="HD""#);
        assert_eq!(both.about_height(), Some(360));
        assert!(!source(r#"label="High Definition""#).is_known());
    }

    #[test]
    fn what_two_places_say_of_one_file() {
        let full = r#"data-width="1920" data-height="1080""#;
        for (earlier, later, want) in [
            // A word says less than a size.
            (full, r#"label="HD""#, full),
            (full, r#"label="SD""#, full),
            (r#"label="1080p""#, r#"label="hd""#, r#"label="1080p""#),
            (
                r#"data-width="1920""#,
                r#"label="HD""#,
                r#"data-width="1920""#,
            ),
            // So does one side of it, in whichever way the picture lies.
            (full, r#"label="1080p""#, full),
            (
                r#"label="1080x1920""#,
                r#"label="1080p""#,
                r#"label="1080x1920""#,
            ),
            (full, r#"data-width="1920""#, full),
            (full, "", full),
            // Otherwise the later one knows it better.
            (full, r#"label="720p""#, r#"label="720p""#),
            (full, r#"label="1280x720""#, r#"label="1280x720""#),
            (full, r#"label="1080x1920""#, r#"label="1080x1920""#),
            (r#"label="1080p""#, full, full),
            (r#"label="HD""#, full, full),
            (r#"label="HD""#, r#"label="SD""#, r#"label="SD""#),
            (r#"label="HD""#, "", r#"label="HD""#),
            ("", r#"label="HD""#, r#"label="HD""#),
            ("", "", ""),
        ] {
            let mut quality = source(earlier);
            quality.join(source(later));
            assert_eq!(quality, source(want), "{earlier}, then {later}");
        }
    }

    #[test]
    fn sizes_an_object_states() {
        for (object, want) in [
            (
                json!({"width": 1280, "height": 720}),
                (Some(1280), Some(720)),
            ),
            (
                json!({"width": "4000 px", "height": "2,250"}),
                (Some(4000), Some(2250)),
            ),
            (
                json!({"width": {"@type": "QuantitativeValue", "value": 640}, "height": {"value": "360"}}),
                (Some(640), Some(360)),
            ),
            (json!({"width": "100%", "height": -5}), (None, None)),
            (json!({"width": [1], "height": null}), (None, None)),
        ] {
            let got = Quality::of_object(object.as_object().expect("object"));
            assert_eq!((got.width, got.height), want, "{object}");
        }
    }

    #[test]
    fn what_the_codecs_make_of_a_file() {
        use FormatKind::{AudioOnly, Muxed, VideoOnly};
        for (mime, kind, video, audio) in [
            (r#"video/webm; codecs="vp8, opus""#, Muxed, "vp8", "opus"),
            (r#"video/webm;codecs=vp9"#, VideoOnly, "vp9", ""),
            (
                r#"video/mp4; CODECS = 'avc1.42E01E'"#,
                VideoOnly,
                "avc1.42E01E",
                "",
            ),
            (
                r#"video/ogg; codecs="theora, vorbis""#,
                Muxed,
                "theora",
                "vorbis",
            ),
            (
                r#"video/mp4; codecs="mp4a.40.2""#,
                AudioOnly,
                "",
                "mp4a.40.2",
            ),
            (
                r#"video/mp4; profile="a;b"; codecs="avc1.4d,mp4a.40.2"; x=1"#,
                Muxed,
                "avc1.4d",
                "mp4a.40.2",
            ),
            // One that may be the sound.
            (r#"video/mp4; codecs="avc1.4d, new1""#, Muxed, "avc1.4d", ""),
            // Cut off by a quote in the wrong place.
            (r#"video/mp4; codecs="avc1.4d,"#, Muxed, "", ""),
            ("video/mp4; codecs=", Muxed, "", ""),
            ("video/mp4", Muxed, "", ""),
            ("", Muxed, "", ""),
        ] {
            let url = Url::parse("https://x.test/a.mp4").expect("url");
            let mut format = new_format("a", url, "mp4");
            add_codecs(&mut format, mime);
            let text = |codec: Option<String>| codec.unwrap_or_default();
            assert_eq!(format.kind, kind, "{mime}");
            assert_eq!(
                (text(format.vcodec), text(format.acodec)),
                (video.to_owned(), audio.to_owned()),
                "{mime}"
            );
        }
        // A stream is what its manifest says.
        let url = Url::parse("https://x.test/a.m3u8").expect("url");
        let mut stream = new_format("a", url, "m3u8");
        add_codecs(&mut stream, "application/x-mpegurl; codecs=avc1");
        assert_eq!((stream.kind, stream.vcodec), (Muxed, None));
    }
}
