use serde::{Deserialize, Serialize};
use url::Url;

use crate::Headers;

/// Everything an extractor knows about one piece of media.
///
/// Extractors fill in what the site exposes and leave the rest as `None`.
/// Picking a format is not the extractor's job. The format selector does that
/// from `formats`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    /// Extractor that produced this, e.g. `"youtube"`.
    pub extractor: String,
    /// The site's own id for the media.
    pub id: String,
    pub title: String,
    /// The page the user gave us (after redirects). For a link that is a media
    /// file itself, that link.
    pub webpage_url: Url,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<Author>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Upload/publish time as a Unix timestamp in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thumbnails: Vec<Thumbnail>,
    pub formats: Vec<Format>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitles: Vec<Subtitle>,
    /// Headers every request for this media needs (on top of per-format ones).
    #[serde(default, skip_serializing_if = "Headers::is_empty")]
    pub http_headers: Headers,
    /// The content is DRM-protected. Downloaders must not try to fetch it; show
    /// a clear message instead.
    #[serde(default)]
    pub drm: bool,
    #[serde(default)]
    pub is_live: bool,
    /// Its page has these too, and they could not be had this time. With them
    /// it would be a list ([`Playlist::left_out`]). Whoever shows or downloads
    /// the one that is left should say so: on the page of a film under DRM it
    /// can be the trailer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<LeftOut>,
}

impl MediaInfo {
    /// Largest thumbnail by area, falling back to the first one listed.
    pub fn best_thumbnail(&self) -> Option<&Thumbnail> {
        // `max_by_key` keeps the last of equals, so go backwards.
        self.thumbnails
            .iter()
            .rev()
            .max_by_key(|t| t.width.unwrap_or(0) as u64 * t.height.unwrap_or(0) as u64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Url>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: Url,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// How a format's bytes are delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// A single file over HTTP(S); the accelerator can segment it.
    Http,
    /// HLS playlist (`.m3u8`).
    Hls,
    /// MPEG-DASH manifest (`.mpd`).
    Dash,
}

/// Which tracks a format carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatKind {
    /// Video and audio in one stream.
    Muxed,
    VideoOnly,
    AudioOnly,
}

impl FormatKind {
    pub fn has_video(self) -> bool {
        matches!(self, Self::Muxed | Self::VideoOnly)
    }

    pub fn has_audio(self) -> bool {
        matches!(self, Self::Muxed | Self::AudioOnly)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Format {
    /// Unique within one `MediaInfo`. Must stay stable across re-extraction,
    /// because link refresh looks the format up again by this id.
    pub id: String,
    pub kind: FormatKind,
    pub protocol: Protocol,
    pub url: Url,
    /// Which track of a manifest this is, for a format whose `url` is a
    /// manifest that lists several: the `id` of a DASH `Representation`.
    /// `None` when `url` leads to this format alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Container extension without the dot, e.g. `"mp4"`, `"webm"`, `"m4a"`.
    pub ext: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcodec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acodec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
    /// Total bitrate in kbit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tbr_kbps: Option<u32>,
    /// Exact size in bytes, when the site says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesize: Option<u64>,
    /// Audio language (BCP 47), for sites with multiple audio tracks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Short human label from the site, e.g. `"HD"` or `"Original"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Headers::is_empty")]
    pub http_headers: Headers,
}

impl Format {
    /// Approximate size: the exact size if known, otherwise bitrate × duration.
    /// `None` for numbers no media has, whose product is past counting.
    pub fn estimated_size(&self, duration_ms: Option<u64>) -> Option<u64> {
        self.filesize.or_else(|| {
            let kbps = u64::from(self.tbr_kbps?);
            let ms = duration_ms?;
            // kbit/s * ms = bits / 1000 * 1000 → bits; / 8 → bytes.
            Some(kbps.checked_mul(ms)? / 8)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subtitle {
    /// BCP 47 language tag, e.g. `"en"`, `"pt-BR"`.
    pub lang: String,
    pub url: Url,
    /// `"vtt"`, `"srt"`, `"ttml"`, ...
    pub ext: String,
    /// Machine-generated captions (e.g. YouTube auto-captions).
    #[serde(default)]
    pub auto_generated: bool,
}

/// A list of items, such as a channel, an album or a carousel post.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub extractor: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub webpage_url: Url,
    pub entries: Vec<PlaylistEntry>,
    /// The items that belong in the list and are not in `entries`, because
    /// they could not be had this time. In the order of the list.
    ///
    /// A web page of any site is a list only while two or more of its videos
    /// can be had. With one it is that video, and [`MediaInfo::left_out`] says
    /// what became of the others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<LeftOut>,
}

impl Playlist {
    /// What is known about the item with this id, which is not in `entries`.
    /// `None` if it was not left out: it is there, or was never in the list.
    pub fn why_left_out(&self, id: &str) -> Option<&LeftOut> {
        self.left_out.iter().find(|item| item.id == id)
    }
}

/// An item of a [`Playlist`] that could not be had, or another video on the
/// page of a [`MediaInfo`]. It is still part of the post, list or page: a
/// download of it should say what went wrong with it, and not that it is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LeftOut {
    /// The [`MediaInfo::id`] it has when it can be had.
    pub id: String,
    /// Its place in the whole list, counted from 0, with the others that were
    /// left out.
    pub index: usize,
    pub reason: LeftOutReason,
    /// What went wrong, in words for the user, without a full stop.
    pub message: String,
}

impl LeftOut {
    pub fn new(
        id: impl Into<String>,
        index: usize,
        reason: LeftOutReason,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            index,
            reason,
            message: message.into(),
        }
    }
}

/// Why an item is not in its list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LeftOutReason {
    /// DRM. It will stay so.
    Protected,
    /// The server did not answer. It may later.
    NoAnswer,
    /// The server answered that something is wrong with it. That may be over
    /// later.
    ServerError,
    /// The server refuses to give it.
    Refused,
    /// The server no longer has it.
    Gone,
    /// Anything else, such as an answer that makes no sense. Also what a
    /// reason written by a newer version reads as.
    #[serde(other)]
    Other,
}

/// One playlist item. Sites often list only links, which are then extracted
/// one by one; some (like carousels) give full media up front.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PlaylistEntry {
    /// Made with [`PlaylistEntry::link`] or [`PlaylistEntry::titled`].
    #[non_exhaustive]
    Url {
        url: Url,
        /// What the list calls it, such as the name of a file in a folder.
        /// What it is called when it is downloaded is not known before its
        /// link was read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Media(Box<MediaInfo>),
}

impl PlaylistEntry {
    /// A link that the list says nothing else about.
    pub fn link(url: Url) -> Self {
        Self::titled(url, None)
    }

    /// A link with what the list calls it, if it does.
    pub fn titled(url: Url, title: Option<String>) -> Self {
        let title = title.filter(|title| !title.trim().is_empty());
        Self::Url { url, title }
    }
}

/// An ordinary file behind a link, such as a shared cloud file or a release
/// asset. There are no formats to choose from: it downloads as it is.
///
/// Build it with [`FileInfo::new`] and set the optional fields after, so a
/// field added later does not break callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileInfo {
    /// Extractor that produced this, e.g. `"dropbox"`.
    pub extractor: String,
    /// The file's own name as the site shows it, extension included.
    pub name: String,
    /// The direct link to the file's bytes.
    pub url: Url,
    /// The page the user gave us (after redirects).
    pub webpage_url: Url,
    /// Size in bytes, when the site states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Headers the request for `url` needs (a cookie, a Referer).
    #[serde(default, skip_serializing_if = "Headers::is_empty")]
    pub http_headers: Headers,
}

impl FileInfo {
    pub fn new(
        extractor: impl Into<String>,
        name: impl Into<String>,
        url: Url,
        webpage_url: Url,
    ) -> Self {
        Self {
            extractor: extractor.into(),
            name: name.into(),
            url,
            webpage_url,
            size: None,
            http_headers: Headers::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn format(id: &str) -> Format {
        Format {
            id: id.into(),
            kind: FormatKind::Muxed,
            protocol: Protocol::Http,
            url: url("https://cdn.example.com/v.mp4"),
            track: None,
            ext: "mp4".into(),
            vcodec: Some("avc1.64001F".into()),
            acodec: Some("mp4a.40.2".into()),
            width: Some(1280),
            height: Some(720),
            fps: Some(30.0),
            tbr_kbps: None,
            filesize: None,
            language: None,
            note: None,
            http_headers: Headers::new(),
        }
    }

    #[test]
    fn format_kind_tracks() {
        assert!(FormatKind::Muxed.has_video() && FormatKind::Muxed.has_audio());
        assert!(FormatKind::VideoOnly.has_video() && !FormatKind::VideoOnly.has_audio());
        assert!(!FormatKind::AudioOnly.has_video() && FormatKind::AudioOnly.has_audio());
    }

    #[test]
    fn estimated_size_prefers_exact_size() {
        let mut f = format("a");
        f.filesize = Some(1234);
        f.tbr_kbps = Some(1000);
        assert_eq!(f.estimated_size(Some(60_000)), Some(1234));
    }

    #[test]
    fn estimated_size_from_bitrate_and_duration() {
        let mut f = format("a");
        f.tbr_kbps = Some(1000); // 1000 kbit/s = 125_000 B/s
        assert_eq!(f.estimated_size(Some(60_000)), Some(7_500_000));
        assert_eq!(f.estimated_size(None), None);
    }

    #[test]
    fn estimated_size_of_absurd_numbers_is_unknown() {
        let mut f = format("a");
        f.tbr_kbps = Some(1000);
        assert_eq!(f.estimated_size(Some(u64::MAX)), None);
        f.tbr_kbps = Some(u32::MAX);
        assert_eq!(f.estimated_size(Some(u64::MAX / 1000)), None);
    }

    #[test]
    fn best_thumbnail_is_largest() {
        let info = MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "t".into(),
            webpage_url: url("https://example.com/watch/1"),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: vec![
                Thumbnail {
                    url: url("https://i.example.com/s.jpg"),
                    width: Some(120),
                    height: Some(90),
                },
                Thumbnail {
                    url: url("https://i.example.com/l.jpg"),
                    width: Some(1280),
                    height: Some(720),
                },
            ],
            formats: vec![format("a")],
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
            left_out: vec![],
        };
        assert_eq!(info.best_thumbnail().unwrap().url.path(), "/l.jpg");
    }

    #[test]
    fn best_thumbnail_keeps_the_first_on_a_tie() {
        let thumb = |path: &str, size: Option<u32>| Thumbnail {
            url: url("https://i.example.com").join(path).unwrap(),
            width: size,
            height: size,
        };
        let mut info = MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "t".into(),
            webpage_url: url("https://example.com/watch/1"),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: vec![thumb("/a", None), thumb("/b", None)],
            formats: vec![],
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
            left_out: vec![],
        };
        assert_eq!(info.best_thumbnail().unwrap().url.path(), "/a");
        info.thumbnails = vec![
            thumb("/small", Some(10)),
            thumb("/first", Some(90)),
            thumb("/second", Some(90)),
        ];
        assert_eq!(info.best_thumbnail().unwrap().url.path(), "/first");
        info.thumbnails.clear();
        assert_eq!(info.best_thumbnail(), None);
    }

    #[test]
    fn media_info_json_roundtrip_skips_empty_fields() {
        let info = MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "t".into(),
            webpage_url: url("https://example.com/watch/1"),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: Some(1000),
            thumbnails: vec![],
            formats: vec![format("a")],
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
            left_out: vec![],
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("uploader"));
        assert!(!json.contains("thumbnails"));
        // As it was written before anything was said of the others.
        assert!(!json.contains("left_out"));
        let back: MediaInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, info);

        let film = LeftOut::new("film", 0, LeftOutReason::Protected, "DRM");
        let trailer = MediaInfo {
            left_out: vec![film],
            ..info
        };
        let json = serde_json::to_string(&trailer).unwrap();
        assert_eq!(serde_json::from_str::<MediaInfo>(&json).unwrap(), trailer);
    }

    #[test]
    fn a_list_says_what_was_left_out() {
        let mut list = Playlist {
            extractor: "test".into(),
            id: "1".into(),
            title: None,
            webpage_url: url("https://example.com/post/1"),
            entries: vec![],
            left_out: vec![],
        };
        // As it was written before there was anything to say.
        let json = serde_json::to_string(&list).unwrap();
        assert!(!json.contains("left_out"));
        assert_eq!(serde_json::from_str::<Playlist>(&json).unwrap(), list);

        list.left_out = vec![LeftOut::new("1-b", 1, LeftOutReason::NoAnswer, "no answer")];
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(serde_json::from_str::<Playlist>(&json).unwrap(), list);
        let why = list
            .why_left_out("1-b")
            .map(|item| (item.index, item.reason));
        assert_eq!(why, Some((1, LeftOutReason::NoAnswer)));
        assert_eq!(list.why_left_out("1-a"), None);

        let newer = json.replace("no_answer", "on_holiday");
        let read: Playlist = serde_json::from_str(&newer).unwrap();
        assert_eq!(read.left_out[0].reason, LeftOutReason::Other);
    }

    #[test]
    fn file_info_json_roundtrip_skips_empty_fields() {
        let mut file = FileInfo::new(
            "test",
            "notes.tar.gz",
            url("https://cdn.example.com/f/1"),
            url("https://example.com/share/1"),
        );
        let json = serde_json::to_string(&file).unwrap();
        assert!(!json.contains("size"));
        assert!(!json.contains("http_headers"));
        assert_eq!(serde_json::from_str::<FileInfo>(&json).unwrap(), file);

        file.size = Some(42);
        file.http_headers.insert("Cookie".into(), "a=b".into());
        let json = serde_json::to_string(&file).unwrap();
        assert_eq!(serde_json::from_str::<FileInfo>(&json).unwrap(), file);
    }

    #[test]
    fn playlist_entry_is_tagged() {
        let link = || url("https://example.com/v/2");
        let titled = |title: &str| PlaylistEntry::titled(link(), Some(title.into()));
        for (entry, want) in [
            (
                PlaylistEntry::link(link()),
                r#"{"type":"url","url":"https://example.com/v/2"}"#,
            ),
            (
                titled("a b.txt"),
                r#"{"type":"url","url":"https://example.com/v/2","title":"a b.txt"}"#,
            ),
            // No name at all.
            (
                titled(" "),
                r#"{"type":"url","url":"https://example.com/v/2"}"#,
            ),
        ] {
            let json = serde_json::to_string(&entry).unwrap();
            assert_eq!(json, want);
            assert_eq!(serde_json::from_str::<PlaylistEntry>(want).unwrap(), entry);
        }
    }
}
