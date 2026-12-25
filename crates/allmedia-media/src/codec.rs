//! Our own names for codecs.
//!
//! Sites and manifests name a codec in many ways: the registered string of an
//! HLS or DASH manifest (`avc1.64001F`, `mp4a.40.2`), or a loose word
//! (`h264`, `H.265`, `opus`). These enums are the one spelling the rest of
//! the pipeline uses. A backend maps them to its own ids inside its own crate.
//!
//! A string that is not recognised parses to `None`. Nothing here guesses.

use std::fmt;

/// A video codec the pipeline knows by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VideoCodec {
    /// H.264, also called AVC.
    H264,
    /// H.265, also called HEVC.
    Hevc,
    Vp9,
    Av1,
}

impl VideoCodec {
    /// Reads a codec from what an extractor or a manifest carries.
    ///
    /// Understands the registered strings (`avc1.64001F`, `avc3...`,
    /// `hvc1...`, `hev1...`, `vp09...`, `av01...`) and the loose names sites
    /// write (`h264`, `h.264`, `avc`, `h265`, `h.265`, `hevc`, `vp9`, `av1`),
    /// in any letter case. Anything else is `None`: VP8, Dolby Vision, an
    /// empty string, a list of several codecs.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        match text.as_str() {
            "h264" | "h.264" | "avc" => return Some(Self::H264),
            "h265" | "h.265" | "hevc" => return Some(Self::Hevc),
            _ => {}
        }
        // One codec, not a list: which of several would be the video?
        if text.contains(',') {
            return None;
        }
        // A registered string is a sample entry name, then details after dots.
        match text.split('.').next()? {
            "avc1" | "avc3" => Some(Self::H264),
            "hvc1" | "hev1" => Some(Self::Hevc),
            "vp09" | "vp9" => Some(Self::Vp9),
            "av01" | "av1" => Some(Self::Av1),
            _ => None,
        }
    }
}

impl fmt::Display for VideoCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Vp9 => "VP9",
            Self::Av1 => "AV1",
        })
    }
}

/// An audio codec the pipeline knows by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioCodec {
    /// AAC of the kinds players handle everywhere: LC, and HE and HE v2,
    /// which are LC with extensions on top. The other kinds that carry the
    /// name (Main, SSR, LTP, low-delay, xHE-AAC) are not meant: a decoder
    /// for LC does not play them, so one name for all would promise too
    /// much.
    Aac,
    Opus,
    Mp3,
    Vorbis,
    Flac,
}

impl AudioCodec {
    /// Reads a codec from what an extractor or a manifest carries.
    ///
    /// Understands the plain names (`aac`, `opus`, `mp3`, `vorbis`, `flac`)
    /// in any letter case, and the `mp4a` family:
    ///
    /// - `mp4a.40.N` by its audio object type `N`, a number written in
    ///   digits and nothing else: 2 (LC), 5 (HE) and 29 (HE v2) are AAC, 34
    ///   is MP3. Every other type is `None`, the ones that are AAC by name
    ///   included: Main, SSR and LTP (1, 3 and 4), low-delay AAC, xHE-AAC.
    ///   See [`AudioCodec::Aac`] for why.
    /// - `mp4a.67` is AAC LC as MPEG-2 defines it; `mp4a.69` and `mp4a.6B`
    ///   are MP3. `mp4a.66` and `mp4a.68` are MPEG-2's Main and SSR, and
    ///   `None` like their MPEG-4 counterparts.
    /// - `mp4a` and `mp4a.40` with nothing after are read as AAC. Sites
    ///   write them for their AAC tracks, and nothing else is in use under
    ///   that name without its number.
    ///
    /// Anything else is `None`: AC-3, E-AC-3, DTS, an empty string, a list
    /// of several codecs.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        match text.as_str() {
            "aac" => return Some(Self::Aac),
            "opus" => return Some(Self::Opus),
            "mp3" => return Some(Self::Mp3),
            "vorbis" => return Some(Self::Vorbis),
            "flac" => return Some(Self::Flac),
            _ => {}
        }
        let mut parts = text.split('.');
        if parts.next()? != "mp4a" {
            return None;
        }
        let codec = match (parts.next(), parts.next()) {
            (None, _) | (Some("40"), None) => Self::Aac,
            (Some("40"), Some(object_type)) => {
                // Digits only: `parse` alone would also take a sign ("+2").
                if !object_type.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                match object_type.parse::<u8>().ok()? {
                    2 | 5 | 29 => Self::Aac,
                    34 => Self::Mp3,
                    _ => return None,
                }
            }
            (Some("67"), None) => Self::Aac,
            (Some("69" | "6b"), None) => Self::Mp3,
            _ => return None,
        };
        // Nothing may follow: "mp4a.40.2.1" is not a string anyone defines.
        parts.next().is_none().then_some(codec)
    }
}

impl fmt::Display for AudioCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Aac => "AAC",
            Self::Opus => "Opus",
            Self::Mp3 => "MP3",
            Self::Vorbis => "Vorbis",
            Self::Flac => "FLAC",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_codecs_from_plain_names() {
        for (text, want) in [
            ("aac", AudioCodec::Aac),
            ("AAC", AudioCodec::Aac),
            ("opus", AudioCodec::Opus),
            ("Opus", AudioCodec::Opus),
            ("mp3", AudioCodec::Mp3),
            ("vorbis", AudioCodec::Vorbis),
            ("flac", AudioCodec::Flac),
            ("fLaC", AudioCodec::Flac),
            (" opus\n", AudioCodec::Opus),
        ] {
            assert_eq!(AudioCodec::parse(text), Some(want), "{text}");
        }
    }

    #[test]
    fn audio_codecs_from_the_mp4a_family() {
        for (text, want) in [
            ("mp4a.40.2", AudioCodec::Aac),
            ("mp4a.40.02", AudioCodec::Aac),
            ("mp4a.40.5", AudioCodec::Aac),
            ("mp4a.40.29", AudioCodec::Aac),
            ("MP4A.40.2", AudioCodec::Aac),
            ("mp4a.67", AudioCodec::Aac),
            ("mp4a", AudioCodec::Aac),
            ("mp4a.40", AudioCodec::Aac),
            ("mp4a.40.34", AudioCodec::Mp3),
            ("mp4a.69", AudioCodec::Mp3),
            ("mp4a.6B", AudioCodec::Mp3),
        ] {
            assert_eq!(AudioCodec::parse(text), Some(want), "{text}");
        }
    }

    #[test]
    fn unknown_audio_codecs_stay_unknown() {
        for text in [
            "",
            "none",
            "ac-3",
            "ec-3",
            "mp4a.a5",
            "mp4a.a6",
            // AAC by name, but not the AAC every player handles.
            "mp4a.40.1",
            "mp4a.40.3",
            "mp4a.40.4",
            "mp4a.66",
            "mp4a.68",
            "mp4a.40.17",
            "mp4a.40.23",
            "mp4a.40.39",
            "mp4a.40.42",
            "mp4a.40.x",
            "mp4a.40.+2",
            "mp4a.40.-2",
            "mp4a.40.",
            "mp4a.40. 2",
            "mp4a.40.2a",
            "mp4a.40.0x2",
            "mp4a.40.300",
            "mp4a.40.2.1",
            "mp4a.67.2",
            "mp4ax",
            "dtsc",
            "pcm",
            "wma",
            "aacp",
            "avc1.64001F",
            "vp9",
            "mp4a.40.2,avc1.64001F",
            "mp4a, opus",
        ] {
            assert_eq!(AudioCodec::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn audio_codecs_have_plain_names() {
        assert_eq!(AudioCodec::Aac.to_string(), "AAC");
        assert_eq!(AudioCodec::Opus.to_string(), "Opus");
        assert_eq!(AudioCodec::Mp3.to_string(), "MP3");
        assert_eq!(AudioCodec::Vorbis.to_string(), "Vorbis");
        assert_eq!(AudioCodec::Flac.to_string(), "FLAC");
    }

    #[test]
    fn video_codecs_from_registered_strings() {
        for (text, want) in [
            ("avc1.64001F", VideoCodec::H264),
            ("avc1.4d401e", VideoCodec::H264),
            ("avc3.640028", VideoCodec::H264),
            ("avc1", VideoCodec::H264),
            ("hvc1.1.6.L93.B0", VideoCodec::Hevc),
            ("hev1.2.4.L120.90", VideoCodec::Hevc),
            ("vp09.00.40.08", VideoCodec::Vp9),
            ("vp09", VideoCodec::Vp9),
            ("av01.0.08M.08", VideoCodec::Av1),
        ] {
            assert_eq!(VideoCodec::parse(text), Some(want), "{text}");
        }
    }

    #[test]
    fn video_codecs_from_loose_names() {
        for (text, want) in [
            ("h264", VideoCodec::H264),
            ("H264", VideoCodec::H264),
            ("H.264", VideoCodec::H264),
            ("avc", VideoCodec::H264),
            ("h265", VideoCodec::Hevc),
            ("h.265", VideoCodec::Hevc),
            ("HEVC", VideoCodec::Hevc),
            ("vp9", VideoCodec::Vp9),
            ("VP9", VideoCodec::Vp9),
            ("vp9.2", VideoCodec::Vp9),
            ("av1", VideoCodec::Av1),
            (" av1 ", VideoCodec::Av1),
        ] {
            assert_eq!(VideoCodec::parse(text), Some(want), "{text}");
        }
    }

    #[test]
    fn unknown_video_codecs_stay_unknown() {
        for text in [
            "",
            "none",
            "unknown",
            "vp8",
            "vp08.00.10.08",
            "dvh1.05.06",
            "theora",
            "mp4v.20.9",
            "avc1x",
            "h263",
            "h2645",
            "mp4a.40.2",
            "opus",
            "avc1.64001F,mp4a.40.2",
            "avc1.64001F, mp4a.40.2",
        ] {
            assert_eq!(VideoCodec::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn video_codecs_have_plain_names() {
        assert_eq!(VideoCodec::H264.to_string(), "H.264");
        assert_eq!(VideoCodec::Hevc.to_string(), "HEVC");
        assert_eq!(VideoCodec::Vp9.to_string(), "VP9");
        assert_eq!(VideoCodec::Av1.to_string(), "AV1");
    }
}
