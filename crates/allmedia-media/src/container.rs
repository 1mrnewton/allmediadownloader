//! Our own names for file formats: containers and subtitle files.

use std::{fmt, path::Path};

/// A file format that holds streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Container {
    /// MP4 (ISO base media), plain or fragmented.
    Mp4,
    /// MP4 that holds only audio, under the name players expect for it.
    M4a,
    WebM,
    /// Matroska.
    Mkv,
    /// MP3 frames as a file, with or without ID3 tags.
    Mp3,
    Ogg,
    /// MPEG transport stream.
    Ts,
    /// AAC frames as a file (ADTS), with no container around them.
    Aac,
}

impl Container {
    /// The container a file extension stands for, with or without its dot,
    /// in any letter case.
    ///
    /// `None` for an extension that names no container here (`mov`, `flv`,
    /// `m2ts`) and for a playlist or manifest (`m3u8`, `mpd`), which says
    /// nothing about what its pieces are.
    pub fn from_extension(ext: &str) -> Option<Self> {
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        Some(match ext.as_str() {
            // `m4s` is one piece of a fragmented MP4.
            "mp4" | "m4v" | "m4s" => Self::Mp4,
            "m4a" => Self::M4a,
            // `weba` is WebM with only audio.
            "webm" | "weba" => Self::WebM,
            // `mka` is Matroska with only audio.
            "mkv" | "mka" => Self::Mkv,
            "mp3" => Self::Mp3,
            // `.opus` files are Opus in Ogg.
            "ogg" | "oga" | "opus" => Self::Ogg,
            "ts" => Self::Ts,
            "aac" => Self::Aac,
            _ => return None,
        })
    }

    /// The container a path's extension stands for; see
    /// [`Container::from_extension`]. Reads the name only, never the file.
    pub fn from_path(path: &Path) -> Option<Self> {
        Self::from_extension(path.extension()?.to_str()?)
    }

    /// The usual file extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::M4a => "m4a",
            Self::WebM => "webm",
            Self::Mkv => "mkv",
            Self::Mp3 => "mp3",
            Self::Ogg => "ogg",
            Self::Ts => "ts",
            Self::Aac => "aac",
        }
    }
}

impl fmt::Display for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mp4 => "MP4",
            Self::M4a => "M4A",
            Self::WebM => "WebM",
            Self::Mkv => "MKV",
            Self::Mp3 => "MP3",
            Self::Ogg => "Ogg",
            Self::Ts => "MPEG-TS",
            Self::Aac => "AAC",
        })
    }
}

/// A subtitle file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SubtitleFormat {
    WebVtt,
    /// SubRip.
    Srt,
    /// Timed Text Markup Language, the XML format also saved as `.dfxp`.
    Ttml,
    /// Advanced SubStation Alpha.
    Ass,
}

impl SubtitleFormat {
    /// The format a file extension stands for, with or without its dot, in
    /// any letter case: `vtt`, `srt`, `ttml`, `dfxp`, `ass`. `None` for
    /// anything else, including the formats only one site uses.
    pub fn from_extension(ext: &str) -> Option<Self> {
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        Some(match ext.as_str() {
            "vtt" => Self::WebVtt,
            "srt" => Self::Srt,
            "ttml" | "dfxp" => Self::Ttml,
            "ass" => Self::Ass,
            _ => return None,
        })
    }

    /// The format a path's extension stands for. Reads the name only.
    pub fn from_path(path: &Path) -> Option<Self> {
        Self::from_extension(path.extension()?.to_str()?)
    }

    /// The usual file extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::WebVtt => "vtt",
            Self::Srt => "srt",
            Self::Ttml => "ttml",
            Self::Ass => "ass",
        }
    }
}

impl fmt::Display for SubtitleFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WebVtt => "WebVTT",
            Self::Srt => "SubRip",
            Self::Ttml => "TTML",
            Self::Ass => "ASS",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Container; 8] = [
        Container::Mp4,
        Container::M4a,
        Container::WebM,
        Container::Mkv,
        Container::Mp3,
        Container::Ogg,
        Container::Ts,
        Container::Aac,
    ];

    #[test]
    fn containers_from_extensions() {
        for (ext, want) in [
            ("mp4", Container::Mp4),
            ("m4v", Container::Mp4),
            ("m4s", Container::Mp4),
            ("m4a", Container::M4a),
            ("webm", Container::WebM),
            ("weba", Container::WebM),
            ("mkv", Container::Mkv),
            ("mka", Container::Mkv),
            ("mp3", Container::Mp3),
            ("ogg", Container::Ogg),
            ("oga", Container::Ogg),
            ("opus", Container::Ogg),
            ("ts", Container::Ts),
            ("aac", Container::Aac),
            ("MP4", Container::Mp4),
            (".webm", Container::WebM),
            (" .Mkv ", Container::Mkv),
        ] {
            assert_eq!(Container::from_extension(ext), Some(want), "{ext}");
        }
    }

    #[test]
    fn unknown_extensions_stay_unknown() {
        for ext in [
            "", ".", "m3u8", "mpd", "mov", "flv", "avi", "3gp", "m2ts", "mts", "flac", "wav",
            "mp4x", "jpg", "vtt",
        ] {
            assert_eq!(Container::from_extension(ext), None, "{ext:?}");
        }
    }

    #[test]
    fn containers_from_paths() {
        let from = |path: &str| Container::from_path(Path::new(path));
        assert_eq!(from("/tmp/a clip.mp4"), Some(Container::Mp4));
        assert_eq!(from("clip.final.WEBM"), Some(Container::WebM));
        assert_eq!(from("segments/0001.ts"), Some(Container::Ts));
        assert_eq!(from("clip"), None);
        assert_eq!(from("clip.mp4.amdpart"), None);
    }

    #[test]
    fn every_container_reads_back_from_its_own_extension() {
        for container in ALL {
            assert_eq!(
                Container::from_extension(container.extension()),
                Some(container)
            );
        }
    }

    #[test]
    fn containers_have_plain_names() {
        let names: Vec<String> = ALL.iter().map(Container::to_string).collect();
        assert_eq!(
            names,
            ["MP4", "M4A", "WebM", "MKV", "MP3", "Ogg", "MPEG-TS", "AAC"]
        );
    }

    #[test]
    fn subtitle_formats_from_extensions() {
        for (ext, want) in [
            ("vtt", SubtitleFormat::WebVtt),
            (".VTT", SubtitleFormat::WebVtt),
            ("srt", SubtitleFormat::Srt),
            ("ttml", SubtitleFormat::Ttml),
            ("dfxp", SubtitleFormat::Ttml),
            ("ass", SubtitleFormat::Ass),
        ] {
            assert_eq!(SubtitleFormat::from_extension(ext), Some(want), "{ext}");
        }
        for ext in ["", "ssa", "json3", "srv3", "xml", "txt", "mp4", "sub"] {
            assert_eq!(SubtitleFormat::from_extension(ext), None, "{ext:?}");
        }
        assert_eq!(
            SubtitleFormat::from_path(Path::new("clip.en.vtt")),
            Some(SubtitleFormat::WebVtt)
        );
        assert_eq!(SubtitleFormat::from_path(Path::new("clip")), None);
    }

    #[test]
    fn every_subtitle_format_reads_back_from_its_own_extension() {
        for format in [
            SubtitleFormat::WebVtt,
            SubtitleFormat::Srt,
            SubtitleFormat::Ttml,
            SubtitleFormat::Ass,
        ] {
            assert_eq!(
                SubtitleFormat::from_extension(format.extension()),
                Some(format)
            );
        }
        assert_eq!(SubtitleFormat::WebVtt.to_string(), "WebVTT");
    }
}
