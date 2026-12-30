//! What this ffmpeg can convert to.
//!
//! Which encoders are in an ffmpeg is up to whoever built it: MP3 and Opus
//! come from libraries that a build can leave out. So the list is asked for
//! once, when ffmpeg is found, and remembered.

use allmedia_media::AudioCodec;

/// The encoders this backend uses, and whether they are there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Encoders {
    mp3: bool,
    aac: bool,
    opus: bool,
    /// Subtitles as MP4 stores them.
    pub(crate) mov_text: bool,
    /// Subtitles as WebM stores them.
    pub(crate) webvtt: bool,
}

/// The encoder for an audio codec, by ffmpeg's name; `None` for a codec
/// this backend does not convert to.
pub(crate) fn encoder(codec: AudioCodec) -> Option<&'static str> {
    match codec {
        AudioCodec::Mp3 => Some("libmp3lame"),
        AudioCodec::Aac => Some("aac"),
        AudioCodec::Opus => Some("libopus"),
        _ => None,
    }
}

impl Encoders {
    /// Reads the output of `ffmpeg -encoders`: a line for each, with flags,
    /// a name and a description.
    pub(crate) fn read(output: &str) -> Self {
        let mut found = Self::default();
        for line in output.lines() {
            let mut words = line.split_whitespace();
            let (Some(flags), Some(name)) = (words.next(), words.next()) else {
                continue;
            };
            if flags.len() != 6 || !flags.starts_with(['V', 'A', 'S']) {
                continue;
            }
            match name {
                "libmp3lame" => found.mp3 = true,
                "aac" => found.aac = true,
                "libopus" => found.opus = true,
                "mov_text" => found.mov_text = true,
                "webvtt" => found.webvtt = true,
                _ => {}
            }
        }
        found
    }

    /// Whether audio can be converted to this codec here.
    pub(crate) fn audio(&self, codec: AudioCodec) -> bool {
        match codec {
            AudioCodec::Mp3 => self.mp3,
            AudioCodec::Aac => self.aac,
            AudioCodec::Opus => self.opus,
            _ => false,
        }
    }

    /// Everything there, as in the builds that are offered for download.
    pub(crate) fn all() -> Self {
        Self {
            mp3: true,
            aac: true,
            opus: true,
            mov_text: true,
            webvtt: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ------
";

    #[test]
    fn a_full_list() {
        let list = format!(
            "{HEADER} V....D libx264              libx264 H.264 (codec h264)
 A....D aac                  AAC (Advanced Audio Coding)
 A....D libmp3lame           libmp3lame MP3 (MPEG audio layer 3) (codec mp3)
 A..X.D opus                 Opus
 A....D libopus              libopus Opus (codec opus)
 S..... mov_text             3GPP Timed Text subtitle
 S..... webvtt               WebVTT subtitle
"
        );
        assert_eq!(Encoders::read(&list), Encoders::all());
    }

    #[test]
    fn what_is_missing_stays_missing() {
        // An Opus encoder of ffmpeg's own is there, marked experimental; it
        // is not the one used. A description that names an encoder is not one.
        let list = format!(
            "{HEADER} A....D aac                  AAC (Advanced Audio Coding)
 A..X.D opus                 Opus
 A....D mp2                  like libmp3lame but older
"
        );
        let found = Encoders::read(&list);
        assert!(found.audio(AudioCodec::Aac));
        assert!(!found.audio(AudioCodec::Opus));
        assert!(!found.audio(AudioCodec::Mp3));
        assert!(!found.mov_text);
        assert_eq!(Encoders::read(""), Encoders::default());
        assert_eq!(Encoders::read(HEADER), Encoders::default());
    }

    #[test]
    fn only_codecs_with_an_encoder_are_ever_there() {
        for codec in [AudioCodec::Mp3, AudioCodec::Aac, AudioCodec::Opus] {
            assert!(encoder(codec).is_some());
            assert!(Encoders::all().audio(codec));
        }
        for codec in [AudioCodec::Vorbis, AudioCodec::Flac] {
            assert_eq!(encoder(codec), None);
            assert!(!Encoders::all().audio(codec));
        }
    }
}
