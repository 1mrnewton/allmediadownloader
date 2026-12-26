//! The words of the format sheet (sections 5.10 and 8 of the design system).

use std::time::Duration;

use allmedia_core::{Format, FormatKind};
use gpui::SharedString;

use super::offer::{Contents, Offer, Preset, Size, SoundOffer, SubtitleOffer};
use crate::format;
pub(super) use crate::format::container;

/// Facts on one line.
pub(super) fn joined(facts: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let mut line = String::new();
    for fact in facts {
        if !line.is_empty() {
            line.push_str(" · ");
        }
        line.push_str(fact.as_ref());
    }
    line
}

impl Preset {
    pub(super) fn name(self) -> SharedString {
        match self {
            Self::Best => "Best available".into(),
            Self::UpTo(lines) => format!("Up to {lines}p").into(),
            Self::Compatible => "Most compatible".into(),
            Self::Audio => "Audio only".into(),
        }
    }
}

impl Size {
    /// "142 MB", "about 142 MB", "size unknown".
    pub(super) fn text(self) -> String {
        match self {
            Self::Exact(bytes) => format::size(bytes),
            Self::About(bytes) => format!("about {}", format::size(bytes)),
            Self::Unknown => "size unknown".to_owned(),
        }
    }
}

fn videos(n: usize) -> String {
    let noun = if n == 1 { "video" } else { "videos" };
    format!("{} {noun}", format::count(n))
}

/// The title of the sheet: the video's, the playlist's, or "5 videos".
pub(super) fn heading(offer: &Offer) -> SharedString {
    offer
        .title
        .clone()
        .unwrap_or_else(|| videos(offer.videos().len()).into())
}

/// The line under the title. What is unknown is left out.
pub(super) fn under_heading(offer: &Offer) -> String {
    let caught = offer
        .caught_in
        .as_ref()
        .map(|browser| format!("caught in {browser}"));
    let length = match &offer.contents {
        Contents::One { duration, .. } => duration.map(media_length),
        Contents::Several(_) => None,
    };
    let number = match &offer.contents {
        // Without a title the number is the heading.
        Contents::Several(list) if offer.title.is_some() => Some(videos(list.len())),
        _ => None,
    };
    let text = |fact: &Option<SharedString>| fact.as_ref().map(ToString::to_string);
    joined(
        [
            number,
            text(&offer.uploader),
            length,
            text(&offer.host),
            caught,
        ]
        .into_iter()
        .flatten(),
    )
}

/// One or two sites by name, more of them by their number.
#[allow(dead_code)] // For the shared sheet (§5.10.2).
pub(super) fn hosts(hosts: &[SharedString]) -> Option<SharedString> {
    match hosts {
        [] => None,
        [one] => Some(one.clone()),
        [one, two] => Some(format!("{one}, {two}").into()),
        more => Some(format!("from {} sites", format::count(more.len())).into()),
    }
}

/// "12:48", "1:02:07": hours only when needed.
pub(crate) fn media_length(length: Duration) -> String {
    // Something that plays is never 0:00 long.
    let secs = length.as_secs().max(1);
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Bits in units of 1000: "128 kbps", "4.5 Mbps".
pub(super) fn bitrate(kbps: u32) -> String {
    let mbps = f64::from(kbps) / 1000.;
    match kbps {
        0..1000 => format!("{kbps} kbps"),
        // 99.95 rounds up to a number with three digits before the point.
        1000..99_950 => format!("{mbps:.1} Mbps"),
        _ => format!("{mbps:.0} Mbps"),
    }
}

pub(super) fn contains(kind: FormatKind) -> &'static str {
    match kind {
        FormatKind::Muxed => "Video + sound",
        FormatKind::VideoOnly => "Video only",
        FormatKind::AudioOnly => "Sound only",
    }
}

/// "MP4 · H.264 · AAC", and the language where that tells rows apart.
pub(super) fn format_facts(format: &Format, with_language: bool) -> String {
    let codec =
        |has: bool, codec: &Option<String>| codec.as_deref().filter(|_| has).and_then(codec_name);
    let kind = format.kind;
    let language = format.language.as_deref().filter(|_| with_language);
    joined(
        [
            container(&format.ext),
            codec(kind.has_video(), &format.vcodec),
            codec(kind.has_audio(), &format.acodec),
            language.map(language_name),
        ]
        .into_iter()
        .flatten(),
    )
}

/// A file name that fits its column of the table. The end stays, where names
/// of one video mostly differ.
pub(super) fn short_name(name: &str) -> String {
    const START: usize = 6;
    const END: usize = 13;
    let len = name.chars().count();
    if len <= START + 1 + END {
        return name.to_owned();
    }
    let start: String = name.chars().take(START).collect();
    let end: String = name.chars().skip(len - END).collect();
    format!("{start}…{end}")
}

/// A codec as people write it, from the way manifests write it.
fn codec_name(codec: &str) -> Option<String> {
    let codec = codec.trim();
    let lower = codec.to_ascii_lowercase();
    let family = lower.split('.').next().unwrap_or_default();
    let name = match family {
        "" | "none" => return None,
        "avc1" | "avc3" | "h264" => "H.264",
        "hvc1" | "hev1" | "hevc" | "h265" => "H.265",
        "dvh1" | "dvhe" => "Dolby Vision",
        "av01" | "av1" => "AV1",
        "vp8" | "vp08" => "VP8",
        "vp9" | "vp09" => "VP9",
        // The two MP3 kinds an MP4 names by a number.
        "mp4a" if matches!(lower.as_str(), "mp4a.6b" | "mp4a.69" | "mp4a.40.34") => "MP3",
        "mp4a" | "aac" => "AAC",
        "mp3" => "MP3",
        "opus" => "Opus",
        "vorbis" => "Vorbis",
        "flac" => "FLAC",
        "ac-3" | "ac3" => "AC-3",
        "ec-3" | "eac3" => "E-AC-3",
        _ => return Some(codec.to_owned()),
    };
    Some(name.to_owned())
}

pub(super) fn sound_name(sound: &SoundOffer) -> SharedString {
    language_name(&sound.lang).into()
}

pub(super) fn subtitle_name(subtitle: &SubtitleOffer) -> SharedString {
    let name = language_name(&subtitle.lang);
    if subtitle.automatic {
        format!("{name}, automatic").into()
    } else {
        name.into()
    }
}

/// The name of a language from its BCP 47 tag, with everything the tag says
/// after it: "Chinese (Traditional, Taiwan)". A part that is not in the lists
/// shows as it is, so two languages never get one name.
fn language_name(tag: &str) -> String {
    let mut parts = tag.split(['-', '_']);
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    let Some((_, name)) = LANGUAGES.iter().find(|(code, _)| *code == language) else {
        return tag.to_owned();
    };
    let more: Vec<&str> = parts
        .filter(|part| !part.is_empty())
        .map(|part| {
            PLACES
                .iter()
                .find(|(code, _)| code.eq_ignore_ascii_case(part))
                .map_or(part, |(_, name)| name)
        })
        .collect();
    if more.is_empty() {
        (*name).to_owned()
    } else {
        format!("{name} ({})", more.join(", "))
    }
}

const LANGUAGES: [(&str, &str); 49] = [
    ("af", "Afrikaans"),
    ("ak", "Akan"),
    ("am", "Amharic"),
    ("ar", "Arabic"),
    ("bg", "Bulgarian"),
    ("bn", "Bengali"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("ee", "Ewe"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fil", "Filipino"),
    ("fr", "French"),
    ("ha", "Hausa"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hr", "Croatian"),
    ("hu", "Hungarian"),
    ("id", "Indonesian"),
    ("ig", "Igbo"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("ms", "Malay"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sk", "Slovak"),
    ("sr", "Serbian"),
    ("sv", "Swedish"),
    ("sw", "Swahili"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("tw", "Twi"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("vi", "Vietnamese"),
    ("yo", "Yoruba"),
    ("zh", "Chinese"),
    ("zu", "Zulu"),
];

/// The regions and scripts that most often tell two of a language apart.
const PLACES: [(&str, &str); 22] = [
    ("419", "Latin America"),
    ("AR", "Argentina"),
    ("AU", "Australia"),
    ("Arab", "Arabic script"),
    ("BR", "Brazil"),
    ("CA", "Canada"),
    ("CN", "China"),
    ("Cyrl", "Cyrillic"),
    ("ES", "Spain"),
    ("FR", "France"),
    ("GB", "United Kingdom"),
    ("HK", "Hong Kong"),
    ("Hans", "Simplified"),
    ("Hant", "Traditional"),
    ("IN", "India"),
    ("Latn", "Latin"),
    ("MO", "Macao"),
    ("MX", "Mexico"),
    ("PT", "Portugal"),
    ("SG", "Singapore"),
    ("TW", "Taiwan"),
    ("US", "United States"),
];

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    #[test]
    fn a_size_says_how_well_it_is_known() {
        assert_eq!(Size::Exact(142 * MB).text(), "142 MB");
        assert_eq!(Size::About(142 * MB).text(), "about 142 MB");
        assert_eq!(Size::Unknown.text(), "size unknown");
    }

    #[test]
    fn a_length_has_hours_only_when_needed() {
        let text = |secs| media_length(Duration::from_secs(secs));
        assert_eq!(text(768), "12:48");
        assert_eq!(text(485), "8:05");
        assert_eq!(text(3727), "1:02:07");
        assert_eq!(text(0), "0:01");
    }

    #[test]
    fn a_bitrate_is_in_units_of_a_thousand() {
        assert_eq!(bitrate(128), "128 kbps");
        assert_eq!(bitrate(999), "999 kbps");
        assert_eq!(bitrate(4500), "4.5 Mbps");
        assert_eq!(bitrate(99_949), "99.9 Mbps");
        assert_eq!(bitrate(99_950), "100 Mbps");
    }

    #[test]
    fn formats_keep_their_own_spelling() {
        assert_eq!(container("mp4").unwrap(), "MP4");
        assert_eq!(container("webm").unwrap(), "WebM");
        assert_eq!(container(" "), None);
        for (codec, name) in [
            ("avc1.640028", "H.264"),
            ("hev1.1.6.L93.B0", "H.265"),
            ("vp09.00.40.08", "VP9"),
            ("av01.0.08M.08", "AV1"),
            ("mp4a.40.2", "AAC"),
            ("mp4a.40.34", "MP3"),
            ("Opus", "Opus"),
            ("theora", "theora"),
        ] {
            assert_eq!(codec_name(codec).as_deref(), Some(name), "{codec}");
        }
        assert_eq!(codec_name("none"), None);
    }

    #[test]
    fn a_long_file_name_keeps_its_end() {
        assert_eq!(short_name("talk.mp4"), "talk.mp4");
        assert_eq!(short_name("a-talk-in-1080p.mp4"), "a-talk-in-1080p.mp4");
        assert_eq!(
            short_name("the-talk-of-the-year-1080p.mp4"),
            "the-ta…ear-1080p.mp4"
        );
        assert_eq!(
            short_name("Ɛyɛ-asɛm-a-ɛyɛ-dɛ-paa-360p.mp4"),
            "Ɛyɛ-as…-paa-360p.mp4"
        );
    }

    #[test]
    fn a_language_has_a_name_or_its_tag() {
        assert_eq!(language_name("en"), "English");
        assert_eq!(language_name("pt-BR"), "Portuguese (Brazil)");
        assert_eq!(language_name("zh-Hans"), "Chinese (Simplified)");
        assert_eq!(language_name("sr-Latn"), "Serbian (Latin)");
        assert_eq!(language_name("en-ZZ"), "English (ZZ)");
        assert_eq!(language_name("qaa"), "qaa");
    }

    #[test]
    fn two_languages_never_share_a_name() {
        for (tag, name) in [
            ("zh-Hant", "Chinese (Traditional)"),
            ("zh-Hant-HK", "Chinese (Traditional, Hong Kong)"),
            ("zh_Hant_TW", "Chinese (Traditional, Taiwan)"),
            ("zh-TW", "Chinese (Taiwan)"),
            ("de-DE-1996", "German (DE, 1996)"),
            ("de-DE-1901", "German (DE, 1901)"),
        ] {
            assert_eq!(language_name(tag), name);
        }
        for (ix, (_, name)) in PLACES.iter().enumerate() {
            assert!(
                PLACES[..ix].iter().all(|(_, other)| other != name),
                "{name}"
            );
        }
    }
}
