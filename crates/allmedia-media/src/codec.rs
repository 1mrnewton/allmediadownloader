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

#[cfg(test)]
mod tests {
    use super::*;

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
