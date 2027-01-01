//! Videos on YouTube (youtube.com, youtu.be). See `docs/extractors/youtube.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url,
    types::{Author, Format, FormatKind, MediaInfo, Protocol, Thumbnail},
    util::{
        DESCRIBED, DUBBED, LEVELLED, VOICE_BOOST, ext_from_mime, is_noted, link, new_format,
        new_media, number, percent_decode, query_value, rfc3339, small_number, text,
    },
};
use serde_json::Value;

use crate::names::youtube as name;

const ID: &str = "youtube";

/// Defaults for values kept in the [`PatchSet`].
const WATCH_URL: &str = "https://www.youtube.com/watch";
/// Refusals are told apart by their English words.
const LANGUAGE: &str = "en";
/// The name the page's script assigns the player data to.
const PLAYER_MARKER: &str = "ytInitialPlayerResponse";

/// Lists of videos are a later step.
const LISTS: ExtractError = ExtractError::NotSupported("YouTube playlists and channels");

/// What the user is told when the site takes the app for a robot.
const BOT_CHECK: &str = "YouTube refused this request. Downloads from YouTube don't work yet";

/// Videos on YouTube (youtube.com, youtu.be).
#[derive(Debug, Clone, Copy, Default)]
pub struct YouTube;

/// What a YouTube link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The video with this id.
    Video(String),
    /// A playlist, a channel, a search or a feed.
    List,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    // The `@` of a channel's name may come escaped (`/%40name`).
    let parts: Vec<String> = url
        .path_segments()?
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    if matches!(host.as_str(), "youtu.be" | "www.youtu.be") {
        return match parts.as_slice() {
            [id] => video(id),
            _ => None,
        };
    }
    if !is_site(&host) {
        return None;
    }
    match parts.as_slice() {
        // A video that is part of a list is still the one video.
        ["watch"] => match query_value(url, "v") {
            Some(id) => video(&id),
            None => query_value(url, "list").map(|_| Link::List),
        },
        ["embed", "videoseries" | "live_stream"] => Some(Link::List),
        ["shorts" | "embed" | "live" | "v" | "e", id] => video(id),
        ["playlist" | "results"] => Some(Link::List),
        // The music site has a search page of its own.
        ["search"] if host == "music.youtube.com" => Some(Link::List),
        [
            "channel" | "c" | "user" | "feed" | "hashtag" | "browse",
            _,
            ..,
        ] => Some(Link::List),
        [handle, ..] if handle.len() > 1 && handle.starts_with('@') => Some(Link::List),
        _ => None,
    }
}

/// `youtube.com` and the host its embedded players use, with any subdomain
/// (`www.`, `m.`, `music.`).
fn is_site(host: &str) -> bool {
    ["youtube.com", "youtube-nocookie.com"].iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// Ids are 11 letters, digits, `_` or `-`.
fn video(id: &str) -> Option<Link> {
    let valid = id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    valid.then(|| Link::Video(id.to_owned()))
}

impl Extractor for YouTube {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn refuses(&self, url: &Url) -> bool {
        matches!(classify(url), Some(Link::List))
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let id = match classify(url) {
                Some(Link::Video(id)) => id,
                Some(Link::List) => return Err(LISTS),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let patches = cx.patches();
            let request = watch_request(&id, patches)?;
            let (landed, page) = cx
                .get_text(&request, &request_headers(patches))
                .await
                .map_err(explain)?;
            let marker = patches.str(ID, name::player_marker, PLAYER_MARKER);
            let reply = player_data(&page, marker).ok_or_else(|| {
                let host = landed.host_str().unwrap_or_default();
                ExtractError::parse(ID, format!("no player data in the page from {host}"))
            })?;
            from_reply(&reply, &id)
        })
    }
}

/// The watch page of a video. Whatever form the link had, this is asked.
fn watch_request(id: &str, patches: &PatchSet) -> Result<Url, ExtractError> {
    let mut url = Url::parse(patches.str(ID, name::watch_url, WATCH_URL))
        .map_err(|e| ExtractError::parse(ID, format!("watch_url: {e}")))?;
    url.query_pairs_mut().append_pair("v", id);
    Ok(url)
}

/// The language, and nothing about who asks: no cookie, and the client's own
/// user agent.
fn request_headers(patches: &PatchSet) -> [(&'static str, &str); 1] {
    [("Accept-Language", patches.str(ID, name::language, LANGUAGE))]
}

fn explain(e: ExtractError) -> ExtractError {
    match e.http_status() {
        Some(429) => ExtractError::RateLimited,
        _ => e,
    }
}

/// The player data in a watch page: the object a script assigns to `marker`.
/// The name is used elsewhere in the page too, so only a place where `=` and
/// an object follow counts.
fn player_data(page: &str, marker: &str) -> Option<Value> {
    if marker.is_empty() {
        return None;
    }
    page.match_indices(marker).find_map(|(at, _)| {
        let rest = page[at + marker.len()..].trim_start();
        let object = rest.strip_prefix('=')?.trim_start();
        if !object.starts_with('{') {
            return None;
        }
        // The script goes on after the object; only the object is read.
        let mut values = serde_json::Deserializer::from_str(object).into_iter::<Value>();
        values.next()?.ok()
    })
}

/// Reads a player reply. No I/O.
fn from_reply(reply: &Value, id: &str) -> Result<Extraction, ExtractError> {
    let Reading { media, left_out } = read(reply, id)?;
    // Before what is only not supported yet: protected videos never will be.
    if media.formats.is_empty() && left_out.all_protected() {
        return Err(ExtractError::Drm);
    }
    if media.is_live {
        return Err(ExtractError::NotSupported("YouTube live streams"));
    }
    if media.formats.is_empty() {
        // Nothing is made up: a video without a link that can be fetched
        // is one we can't download yet.
        return Err(ExtractError::NotSupported("YouTube videos"));
    }
    Ok(Extraction::Media(Box::new(media)))
}

/// A video as a player reply describes it.
#[derive(Debug)]
struct Reading {
    /// With the formats whose link can be fetched as it is.
    media: MediaInfo,
    left_out: LeftOut,
}

/// How many encodings the reply lists without a link that can be fetched.
#[derive(Debug, Default, PartialEq, Eq)]
struct LeftOut {
    /// The reply gives no link to a file: the site serves the encoding only
    /// in pieces, through its own streaming requests.
    no_link: usize,
    /// The link has to be signed or rewritten by the site's player code.
    player_code: usize,
    /// DRM-protected.
    protected: usize,
}

/// Why an encoding has no link that can be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Missing {
    NoLink,
    PlayerCode,
    Protected,
}

impl LeftOut {
    /// Something was left out, and all of it because it is protected.
    fn all_protected(&self) -> bool {
        self.protected > 0 && self.no_link == 0 && self.player_code == 0
    }

    fn count(&mut self, why: Missing) {
        *match why {
            Missing::NoLink => &mut self.no_link,
            Missing::PlayerCode => &mut self.player_code,
            Missing::Protected => &mut self.protected,
        } += 1;
    }
}

/// Everything a player reply says about a video the site lets play.
fn read(reply: &Value, id: &str) -> Result<Reading, ExtractError> {
    refusal(&reply["playabilityStatus"])?;
    let details = &reply["videoDetails"];
    let micro = &reply["microformat"]["playerMicroformatRenderer"];
    let page = Url::parse(&format!("https://www.youtube.com/watch?v={id}"))
        .map_err(|e| ExtractError::parse(ID, format!("video id: {e}")))?;
    let title = text(&details["title"])
        .or_else(|| shown_text(&micro["title"]))
        .unwrap_or_else(|| format!("YouTube video {id}"));

    let (formats, left_out) = formats(&reply["streamingData"]);
    let mut media = new_media(ID, id, title, page, formats);
    media.uploader = uploader(details, micro);
    media.description = text(&details["shortDescription"]);
    media.timestamp = [&micro["uploadDate"], &micro["publishDate"]]
        .into_iter()
        .find_map(|time| rfc3339(time.as_str()?));
    // A running live stream says 0.
    media.duration_ms =
        positive(&details["lengthSeconds"]).and_then(|seconds| seconds.checked_mul(1000));
    media.thumbnails = thumbnails(&[&details["thumbnail"], &micro["thumbnail"]]);
    media.is_live = details["isLive"] == true || micro["liveBroadcastDetails"]["isLiveNow"] == true;
    Ok(Reading { media, left_out })
}

/// The formats of `streamingData`, worst to best: manifests, sound only,
/// video only, sound and picture.
fn formats(streaming: &Value) -> (Vec<Format>, LeftOut) {
    let mut left_out = LeftOut::default();
    let mut found: Vec<(Rank, Format)> = Vec::new();
    let entries = |list: &str| streaming[list].as_array().into_iter().flatten();
    // Where the player gets licences for the video. Then all of it is
    // protected, whether its entries say so or not.
    if names_any(&streaming["licenseInfos"]) {
        let listed = entries("adaptiveFormats").chain(entries("formats")).count();
        left_out.protected = listed.max(1);
        return (Vec::new(), left_out);
    }
    let names_original = entries("adaptiveFormats")
        .chain(entries("formats"))
        .any(|entry| track_name_has(entry, "original"));
    for (list, has_both) in [("adaptiveFormats", false), ("formats", true)] {
        for entry in entries(list) {
            match entry_link(entry) {
                // The same id twice: the first stays, so the id keeps
                // naming one encoding.
                Ok(url) => {
                    let origin = origin(entry, names_original);
                    if let Some(format) = format(entry, url, has_both, origin)
                        && !found.iter().any(|(_, f)| f.id == format.id)
                    {
                        found.push((rank(&format), format));
                    }
                }
                Err(why) => left_out.count(why),
            }
        }
    }
    found.sort_by_key(|(rank, _)| *rank);

    let mut formats = Vec::new();
    // A manifest lists the same encodings again. If any of them is protected,
    // the manifest would offer it too, so it is not listed either.
    if left_out.protected == 0 {
        for (name, id, ext) in [
            ("hlsManifestUrl", "hls", "m3u8"),
            ("dashManifestUrl", "dash", "mpd"),
        ] {
            match manifest_link(&streaming[name]) {
                Some(Ok(url)) => formats.push(new_format(id, url, ext)),
                Some(Err(why)) => left_out.count(why),
                None => {}
            }
        }
    }
    formats.extend(found.into_iter().map(|(_, format)| format));
    (formats, left_out)
}

/// The link of one encoding, if it can be fetched as it is.
fn entry_link(entry: &Value) -> Result<Url, Missing> {
    // The DRM systems an encoding is under.
    if names_any(&entry["drmFamilies"]) {
        return Err(Missing::Protected);
    }
    if let Some(url) = link(&entry["url"]) {
        return if player_rewrites(&url) {
            Err(Missing::PlayerCode)
        } else if in_pieces(entry) {
            Err(Missing::NoLink)
        } else {
            Ok(url)
        };
    }
    // The link is inside, and has to be signed by the player's code.
    if !entry["signatureCipher"].is_null() || !entry["cipher"].is_null() {
        return Err(Missing::PlayerCode);
    }
    Err(Missing::NoLink)
}

/// Whether a field that lists DRM systems or licences names any. Whatever is
/// not plainly "none" counts.
fn names_any(listed: &Value) -> bool {
    match listed {
        Value::Null => false,
        Value::Array(names) => !names.is_empty(),
        _ => true,
    }
}

/// Whether the link has a parameter `n`, which the site's player rewrites
/// with its own code before it asks. Parameters are in the query, or parts of
/// the path (`/name/value/...`), as in the links of manifests.
fn player_rewrites(url: &Url) -> bool {
    url.query_pairs().any(|(name, _)| name == "n")
        || url.path_segments().is_some_and(|mut p| p.any(|s| s == "n"))
}

/// Whether the link of an encoding leads to one piece of it at a time, as for
/// a live stream, and not to a file.
fn in_pieces(entry: &Value) -> bool {
    !entry["targetDurationSec"].is_null() || entry["type"] == "FORMAT_STREAM_TYPE_OTF"
}

fn manifest_link(value: &Value) -> Option<Result<Url, Missing>> {
    let url = link(value)?;
    Some(if player_rewrites(&url) {
        Err(Missing::PlayerCode)
    } else {
        Ok(url)
    })
}

/// Whether the site's name for the sound track of an entry has this word, as
/// in "English (US) original". The names are in the language asked for.
fn track_name_has(entry: &Value, word: &str) -> bool {
    text(&entry["audioTrack"]["displayName"]).is_some_and(|n| n.to_lowercase().contains(word))
}

/// The word for a sound track that is not the video's original. The site calls
/// the original so in its name (`names_original`). Where no track is, all
/// there is to go by is the track the site would play first; that may be a dub
/// in the visitor's language, so the name counts for more.
fn origin(entry: &Value, names_original: bool) -> Option<&'static str> {
    let track = &entry["audioTrack"];
    if !track.is_object() {
        return None;
    }
    if track_name_has(entry, "descriptive") {
        return Some(DESCRIBED);
    }
    let original = if names_original {
        track_name_has(entry, "original")
    } else {
        track["audioIsDefault"] != false
    };
    (!original).then_some(DUBBED)
}

/// One entry of `formats` (`has_both`: sound and picture) or
/// `adaptiveFormats`. `origin` is the word for a track that is not the
/// original.
fn format(entry: &Value, url: Url, has_both: bool, origin: Option<&str>) -> Option<Format> {
    let itag = text(&entry["itag"])?;
    // `video/mp4; codecs="avc1.42001E, mp4a.40.2"`
    let mime = entry["mimeType"].as_str()?;
    let (essence, parameters) = mime.split_once(';').unwrap_or((mime, ""));
    let essence = essence.trim().to_ascii_lowercase();
    let codecs = codecs(parameters);
    let codec = |at: usize| codecs.get(at).map(|c| (*c).to_owned());
    let (kind, vcodec, acodec) = if essence.starts_with("audio/") {
        (FormatKind::AudioOnly, None, codec(0))
    } else if !essence.starts_with("video/") {
        // Neither sound nor picture, whatever it is.
        return None;
    } else if has_both || codecs.len() > 1 {
        (FormatKind::Muxed, codec(0), codec(1))
    } else {
        (FormatKind::VideoOnly, codec(0), None)
    };
    let ext = match ext_from_mime(&essence) {
        Some(ext) => ext,
        None if essence.ends_with("/3gpp") => "3gp",
        None => "mp4",
    };

    // One format number is listed once for each sound track, and again for
    // the evened-out and the boosted-voice variant of a track.
    let track = text(&entry["audioTrack"]["id"]);
    let variant = if entry["isDrc"] == true {
        Some(("drc", LEVELLED))
    } else if entry["isVb"] == true {
        Some(("vb", VOICE_BOOST))
    } else {
        None
    };
    let mut id = itag;
    for part in [track.as_deref(), variant.map(|(short, _)| short)]
        .into_iter()
        .flatten()
    {
        id.push('-');
        id.push_str(part);
    }
    let label = if kind == FormatKind::AudioOnly {
        text(&entry["audioTrack"]["displayName"])
    } else {
        text(&entry["qualityLabel"])
    };
    let note: Vec<&str> = [label.as_deref(), origin, variant.map(|(_, word)| word)]
        .into_iter()
        .flatten()
        .collect();
    let bits = positive(&entry["averageBitrate"]).or_else(|| positive(&entry["bitrate"]));

    Some(Format {
        kind,
        protocol: Protocol::Http,
        vcodec,
        acodec,
        width: small(&entry["width"]),
        height: small(&entry["height"]),
        fps: small(&entry["fps"]).map(|fps| fps as f32),
        tbr_kbps: bits.and_then(|b| u32::try_from(b.saturating_add(500) / 1000).ok()),
        filesize: positive(&entry["contentLength"]),
        // `en-US.4`: the language, then a number of the site's own.
        language: track.map(|id| match id.rsplit_once('.') {
            Some((language, _)) => language.to_owned(),
            None => id,
        }),
        note: (!note.is_empty()).then(|| note.join(", ")),
        ..new_format(id, url, ext)
    })
}

/// The names in `codecs="avc1.42001E, mp4a.40.2"`, the picture's first.
fn codecs(parameters: &str) -> Vec<&str> {
    let list =
        parameters
            .split_once("codecs=")
            .map_or("", |(_, rest)| match rest.strip_prefix('"') {
                Some(quoted) => quoted.split('"').next().unwrap_or(quoted),
                None => rest.split(';').next().unwrap_or(rest),
            });
    list.split(',')
        .map(str::trim)
        .filter(|codec| !codec.is_empty())
        .collect()
}

/// A count or a size. The site writes some as numbers and some as strings;
/// 0 says nothing.
fn positive(v: &Value) -> Option<u64> {
    number(v).filter(|n| *n > 0)
}

fn small(v: &Value) -> Option<u32> {
    small_number(v).filter(|n| *n > 0)
}

/// Where a format stands among the others, worst first.
type Rank = (u8, bool, bool, u32, u32, u32);

fn rank(format: &Format) -> Rank {
    let kind = match format.kind {
        FormatKind::AudioOnly => 0,
        FormatKind::VideoOnly => 1,
        FormatKind::Muxed => 2,
    };
    // The sound as uploaded comes after its variants, and those after the
    // other tracks, as the selector ranks them.
    let without = |words: [&str; 2]| !words.iter().any(|w| is_noted(format, w));
    (
        kind,
        without([DUBBED, DESCRIBED]),
        without([LEVELLED, VOICE_BOOST]),
        format.height.unwrap_or(0),
        format.fps.map_or(0, |fps| fps as u32),
        format.tbr_kbps.unwrap_or(0),
    )
}

/// The channel, with its page.
fn uploader(details: &Value, micro: &Value) -> Option<Author> {
    let name = text(&details["author"]).or_else(|| text(&micro["ownerChannelName"]))?;
    let id = text(&details["channelId"]).or_else(|| text(&micro["externalChannelId"]));
    // The site writes its own page with `http:`.
    let own_page = link(&micro["ownerProfileUrl"]).and_then(|mut url| {
        url.set_scheme("https").ok()?;
        Some(url)
    });
    let by_id = || Url::parse(&format!("https://www.youtube.com/channel/{}", id.as_ref()?)).ok();
    let url = own_page.or_else(by_id);
    Some(Author { name, id, url })
}

/// The pictures of every list given, each link once, in the site's order
/// (small to large).
fn thumbnails(lists: &[&Value]) -> Vec<Thumbnail> {
    let mut found: Vec<Thumbnail> = Vec::new();
    for entry in lists
        .iter()
        .filter_map(|list| list["thumbnails"].as_array())
        .flatten()
    {
        if let Some(url) = link(&entry["url"])
            && !found.iter().any(|t| t.url == url)
        {
            found.push(Thumbnail {
                url,
                width: small(&entry["width"]),
                height: small(&entry["height"]),
            });
        }
    }
    found
}

/// A text the site shows, which it writes whole (`simpleText`) or, where a
/// part is a link or stands out, in pieces (`runs`).
fn shown_text(v: &Value) -> Option<String> {
    text(&v["simpleText"]).or_else(|| {
        let pieces = v["runs"].as_array()?.iter();
        let whole: String = pieces.filter_map(|piece| piece["text"].as_str()).collect();
        let whole = whole.trim();
        (!whole.is_empty()).then(|| whole.to_owned())
    })
}

/// Whether the site lets the video play, and if not, why not.
fn refusal(status: &Value) -> Result<(), ExtractError> {
    let Some(state) = status["status"].as_str() else {
        return Err(ExtractError::parse(ID, "no playability status"));
    };
    let reason = text(&status["reason"]).unwrap_or_default();
    let screen = &status["errorScreen"];
    let detail =
        text(
            &screen["playerInterstitialRenderer"]["content"]["interstitialViewModel"]["description"]
                ["content"],
        )
        .or_else(|| shown_text(&screen["playerErrorMessageRenderer"]["subreason"]))
        .unwrap_or_default();
    let said = |words: &str| {
        [&reason, &detail]
            .iter()
            .any(|s| s.to_lowercase().contains(words))
    };

    let age_check = positive(&status["desktopLegacyAgeGateReason"]).is_some()
        || matches!(state, "AGE_CHECK_REQUIRED" | "AGE_VERIFICATION_REQUIRED")
        || said("confirm your age");
    if age_check {
        return Err(ExtractError::LoginRequired);
    }
    // Its words ("Sign in to confirm you're not a bot") are not passed on. The
    // video is public, and a login would change nothing.
    if said("not a bot") {
        return Err(ExtractError::Refused(BOT_CHECK.to_owned()));
    }
    if state == "OK" {
        return Ok(());
    }
    if state == "LOGIN_REQUIRED" {
        return Err(if said("private video") {
            ExtractError::NotFound
        } else {
            ExtractError::LoginRequired
        });
    }
    // Not "in your country" alone: a removal notice ends on those words too.
    if said("available in your country") || said("blocked it in your country") {
        return Err(ExtractError::GeoBlocked);
    }
    // The longer text is the one that says why.
    let why = if detail.is_empty() { &reason } else { &detail };
    let why = why.trim_end_matches('.');
    let gone = matches!(
        why.to_lowercase().as_str(),
        "this video is unavailable" | "video unavailable"
    ) || said("removed by the uploader");
    Err(if state == "ERROR" && gone {
        ExtractError::NotFound
    } else if why.is_empty() {
        ExtractError::Refused(format!("YouTube answered {state}"))
    } else {
        ExtractError::Refused(why.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::{Selection, Selector};
    use serde_json::json;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn reply(fixture: &str) -> Value {
        serde_json::from_str(fixture).expect("fixture")
    }

    const PAGE: &str = include_str!("../tests/fixtures/youtube/watch-page.html");
    const AGE: &str = include_str!("../tests/fixtures/youtube/age.json");
    const COUNTRY: &str = include_str!("../tests/fixtures/youtube/country.json");
    const WITH_DUBS: &str = include_str!("../tests/fixtures/youtube/dubbed.json");
    const GONE: &str = include_str!("../tests/fixtures/youtube/gone.json");
    const LIVE: &str = include_str!("../tests/fixtures/youtube/live.json");
    const LIVE_ENDED: &str = include_str!("../tests/fixtures/youtube/live-ended.json");
    const PRIVATE: &str = include_str!("../tests/fixtures/youtube/private.json");
    const PROTECTED: &str = include_str!("../tests/fixtures/youtube/protected.json");
    const REMOVED: &str = include_str!("../tests/fixtures/youtube/removed.json");
    const SHORT: &str = include_str!("../tests/fixtures/youtube/short.json");
    const SIGN_IN_CHECK: &str = include_str!("../tests/fixtures/youtube/sign-in-check.json");
    const VIDEO: &str = include_str!("../tests/fixtures/youtube/video.json");
    /// Made for these tests from `VIDEO`: no reply seen had links like it.
    const WITH_LINKS: &str = include_str!("../tests/fixtures/youtube/with-links.json");

    #[test]
    fn links() {
        let video = Some(Link::Video("jNQXAC9IVRw".into()));
        for link in [
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "https://youtube.com/watch?v=jNQXAC9IVRw",
            "http://m.youtube.com/watch?v=jNQXAC9IVRw&t=5s",
            "https://music.youtube.com/watch?v=jNQXAC9IVRw&si=abc",
            "https://WWW.YouTube.com/watch?feature=share&v=jNQXAC9IVRw",
            // Part of a list, but one video.
            "https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL0123456789&index=2",
            "https://youtu.be/jNQXAC9IVRw",
            "https://youtu.be/jNQXAC9IVRw?t=3",
            "https://www.youtube.com/shorts/jNQXAC9IVRw",
            "https://www.youtube.com/shorts/jNQXAC9IVRw?feature=share",
            "https://www.youtube.com/embed/jNQXAC9IVRw",
            "https://www.youtube.com/live/jNQXAC9IVRw?si=abc",
            "https://www.youtube.com/v/jNQXAC9IVRw",
            "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
            "https://youtube-nocookie.com/embed/jNQXAC9IVRw?rel=0",
        ] {
            assert_eq!(classify(&url(link)), video, "{link}");
        }
        for link in [
            "https://www.youtube.com/playlist?list=PL0123456789",
            "https://www.youtube.com/watch?list=PL0123456789",
            "https://www.youtube.com/embed/videoseries?list=PL0123456789",
            "https://www.youtube.com/embed/live_stream?channel=UC0123456789",
            "https://www.youtube.com/channel/UC4QobU6STFB0P71PMvOGN5A",
            "https://www.youtube.com/channel/UC4QobU6STFB0P71PMvOGN5A/videos",
            "https://www.youtube.com/c/jawed",
            "https://www.youtube.com/user/jawed/videos",
            "https://www.youtube.com/@jawed",
            "https://www.youtube.com/@jawed/live",
            "https://m.youtube.com/@jawed/shorts",
            "https://www.youtube.com/results?search_query=zoo",
            "https://www.youtube.com/feed/trending",
            "https://www.youtube.com/hashtag/zoo",
            "https://music.youtube.com/playlist?list=PL0123456789",
            "https://music.youtube.com/browse/MPREb_0123456789",
            "https://music.youtube.com/search?q=zoo",
            "https://music.youtube.com/search?q=zoo+sounds&params=abc",
            "https://music.youtube.com/@jawed",
            "https://www.youtube.com/%40jawed",
            "https://www.youtube.com/%40jawed/videos",
            "https://m.youtube.com/%40jawed?si=abc",
            // A name in another script.
            "https://www.youtube.com/%40%E3%81%82%E3%81%84",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::List), "{link}");
        }
        for link in [
            "https://www.youtube.com/",
            "https://www.youtube.com/about",
            "https://www.youtube.com/premium",
            "https://www.youtube.com/t/terms",
            "https://www.youtube.com/watch",
            "https://www.youtube.com/watch?v=",
            // Not an id: too short, too long, a character ids don't have.
            "https://www.youtube.com/watch?v=jNQXAC9IVR",
            "https://youtu.be/jNQXAC9IVRwx",
            "https://youtu.be/jNQXAC9IVR!",
            "https://youtu.be/",
            "https://www.youtube.com/shorts/",
            "https://www.youtube.com/feed",
            "https://www.youtube.com/@",
            "https://www.youtube.com/%40",
            // Escaped twice, it names nobody.
            "https://www.youtube.com/%2540jawed",
            // Only the music site has this page.
            "https://www.youtube.com/search?q=zoo",
            "https://music.youtube.com/search/zoo",
            "https://www.youtube.com/clip/UgkxjNQXAC9IVRw",
            "https://notyoutube.com/watch?v=jNQXAC9IVRw",
            "https://youtube.com.example.org/watch?v=jNQXAC9IVRw",
            "https://example.org/watch?v=jNQXAC9IVRw",
            "ftp://youtu.be/jNQXAC9IVRw",
        ] {
            assert_eq!(classify(&url(link)), None, "{link}");
        }
    }

    #[test]
    fn the_page_request() {
        let mut patches = PatchSet::new();
        let request = watch_request("jNQXAC9IVRw", &patches).expect("request");
        assert_eq!(
            request.as_str(),
            "https://www.youtube.com/watch?v=jNQXAC9IVRw"
        );
        assert_eq!(request_headers(&patches), [("Accept-Language", "en")]);

        patches.set(ID, "watch_url", "http://127.0.0.1:9/w".into());
        patches.set(ID, "language", "en-GB".into());
        let request = watch_request("jNQXAC9IVRw", &patches).expect("request");
        assert_eq!(request.as_str(), "http://127.0.0.1:9/w?v=jNQXAC9IVRw");
        assert_eq!(request_headers(&patches), [("Accept-Language", "en-GB")]);

        patches.set(ID, "watch_url", "not a link".into());
        assert!(matches!(
            watch_request("jNQXAC9IVRw", &patches),
            Err(ExtractError::Parse { .. })
        ));
    }

    #[test]
    fn player_data_in_a_page() {
        let data = player_data(PAGE, PLAYER_MARKER).expect("player data");
        assert_eq!(data, reply(VIDEO));
        assert_eq!(player_data(PAGE, "ytOtherName"), None);
        assert_eq!(player_data(PAGE, ""), None);

        // Other uses of the name come first; the script goes on after.
        let page = r#"<script>window['data'] = window.data || {}; if (data == {}) {}
            data  =
            {"a": {"b": "};</script>"}}; var next = {"c": 1};</script>"#;
        let found = player_data(page, "data").expect("object");
        assert_eq!(found["a"]["b"], "};</script>");
        // Cut off, as a page over the size limit would be.
        assert_eq!(player_data(r#"var data = {"a": {"b": 1"#, "data"), None);
        assert_eq!(player_data("var data = [1];", "data"), None);
    }

    #[test]
    fn refusals() {
        let refused = |fixture: &str| {
            let reply = reply(fixture);
            refusal(&reply["playabilityStatus"]).expect_err("refusal")
        };
        assert!(matches!(refused(AGE), ExtractError::LoginRequired));
        assert!(matches!(
            refused(SIGN_IN_CHECK),
            ExtractError::Refused(why) if why == BOT_CHECK
        ));
        assert!(matches!(refused(PRIVATE), ExtractError::NotFound));
        assert!(matches!(refused(GONE), ExtractError::NotFound));
        assert!(matches!(refused(COUNTRY), ExtractError::GeoBlocked));
        // Its reason ends on "in your country", and is not about the country.
        assert!(matches!(
            refused(REMOVED),
            ExtractError::Refused(why) if why.starts_with("This video has been removed for")
                && !why.ends_with('.')
        ));
        assert!(matches!(
            refused(LIVE_ENDED),
            ExtractError::Refused(why) if why == "This live stream recording is not available"
        ));

        let reply = reply(VIDEO);
        assert!(refusal(&reply["playabilityStatus"]).is_ok());
    }

    #[test]
    fn refusals_in_other_shapes() {
        let refused = |status: Value| refusal(&status).expect_err("refusal");
        assert!(matches!(
            refused(json!({})),
            ExtractError::Parse { extractor: ID, .. }
        ));
        for state in ["AGE_CHECK_REQUIRED", "AGE_VERIFICATION_REQUIRED"] {
            assert!(matches!(
                refused(json!({ "status": state })),
                ExtractError::LoginRequired
            ));
        }
        assert!(matches!(
            refused(json!({ "status": "LOGIN_REQUIRED", "reason": "Please sign in" })),
            ExtractError::LoginRequired
        ));
        // The bot check, whatever state it comes with.
        for state in ["LOGIN_REQUIRED", "ERROR", "UNPLAYABLE"] {
            assert!(matches!(
                refused(json!({ "status": state,
                    "reason": "Sign in to confirm you\u{2019}re not a bot" })),
                ExtractError::Refused(why) if why == BOT_CHECK
            ));
        }
        // With a mark of the age check it is that one.
        assert!(matches!(
            refused(
                json!({ "status": "LOGIN_REQUIRED", "desktopLegacyAgeGateReason": 1,
                "reason": "Sign in to confirm you\u{2019}re not a bot" })
            ),
            ExtractError::LoginRequired
        ));
        // No age check: the mark is there and says no.
        let open = json!({ "status": "OK", "desktopLegacyAgeGateReason": 0 });
        assert!(refusal(&open).is_ok());
        assert!(matches!(
            refused(
                json!({ "status": "UNPLAYABLE", "reason": "This video contains content from \
                Someone, who has blocked it in your country on copyright grounds" })
            ),
            ExtractError::GeoBlocked
        ));
        // The older place for the longer reason, whole and in pieces.
        let with_subreason = |subreason: Value| {
            refused(
                json!({ "status": "UNPLAYABLE", "reason": "Video unavailable",
                "errorScreen": { "playerErrorMessageRenderer": { "subreason": subreason } } }),
            )
        };
        for subreason in [
            json!({ "simpleText":
                "The uploader has not made this video available in your country" }),
            json!({ "runs": [
                { "text": "The uploader has not made this video " },
                { "text": "available in your country", "bold": true },
            ] }),
        ] {
            assert!(matches!(
                with_subreason(subreason),
                ExtractError::GeoBlocked
            ));
        }
        assert!(matches!(
            with_subreason(json!({ "runs": [
                { "text": "This video requires payment to watch. " },
                { "text": "Learn more", "navigationEndpoint": {} },
                { "text": "." },
            ] })),
            ExtractError::Refused(why)
                if why == "This video requires payment to watch. Learn more"
        ));
        // Nothing in the pieces: the short reason is all there is.
        for empty in [
            json!({ "runs": [] }),
            json!({ "runs": [{ "text": " " }, { "icon": 1 }] }),
            json!({ "runs": "This" }),
        ] {
            assert!(matches!(
                with_subreason(empty),
                ExtractError::Refused(why) if why == "Video unavailable"
            ));
        }
        assert!(matches!(
            refused(json!({ "status": "ERROR",
                "reason": "This video has been removed by the uploader" })),
            ExtractError::NotFound
        ));
        // "Unavailable" for a stated reason is not "gone".
        assert!(matches!(
            refused(json!({ "status": "UNPLAYABLE", "reason": "Video unavailable" })),
            ExtractError::Refused(why) if why == "Video unavailable"
        ));
        assert!(matches!(
            refused(json!({ "status": "LIVE_STREAM_OFFLINE",
                "reason": "This live event will begin in 2 hours." })),
            ExtractError::Refused(why) if why == "This live event will begin in 2 hours"
        ));
        assert!(matches!(
            refused(json!({ "status": "UNPLAYABLE" })),
            ExtractError::Refused(why) if why == "YouTube answered UNPLAYABLE"
        ));
    }

    #[test]
    fn what_the_reply_says_about_a_video() {
        let media = read(&reply(VIDEO), "jNQXAC9IVRw").expect("video").media;
        assert_eq!(media.extractor, "youtube");
        assert_eq!(media.id, "jNQXAC9IVRw");
        assert_eq!(media.title, "Me at the zoo");
        assert_eq!(
            media.webpage_url.as_str(),
            "https://www.youtube.com/watch?v=jNQXAC9IVRw"
        );
        let uploader = media.uploader.expect("uploader");
        assert_eq!(uploader.name, "jawed");
        assert_eq!(uploader.id.as_deref(), Some("UC4QobU6STFB0P71PMvOGN5A"));
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://www.youtube.com/@jawed")
        );
        assert_eq!(media.duration_ms, Some(19_000));
        // 2005-04-23T20:31:52-07:00
        assert_eq!(media.timestamp, Some(1_114_313_512));
        assert!(media.description.is_some_and(|d| !d.is_empty()));
        assert!(!media.is_live);

        assert_eq!(media.thumbnails.len(), 5);
        let largest = media.thumbnails.last().expect("thumbnail");
        assert_eq!((largest.width, largest.height), (Some(480), Some(360)));
        assert!(largest.url.as_str().starts_with("https://i.ytimg.com/vi/"));
        let links: Vec<&Url> = media.thumbnails.iter().map(|t| &t.url).collect();
        for (i, link) in links.iter().enumerate() {
            assert!(!links[..i].contains(link), "{link} twice");
        }
    }

    #[test]
    fn a_short_reads_like_any_video() {
        let media = read(&reply(SHORT), "BGQWPY4IigY").expect("short").media;
        assert!(media.title.starts_with("MET THE LOVE OF MY LIFE"));
        assert_eq!(media.duration_ms, Some(14_000));
        assert_eq!(media.timestamp, Some(1_623_262_967));
        assert_eq!(
            media.uploader.map(|u| u.name).as_deref(),
            Some("Allie Schnacky")
        );
        // Asked by its watch page, named by its watch page.
        assert_eq!(
            media.webpage_url.as_str(),
            "https://www.youtube.com/watch?v=BGQWPY4IigY"
        );
    }

    #[test]
    fn a_running_live_stream() {
        let media = read(&reply(LIVE), "4t4AQ15yj1M").expect("live").media;
        assert!(media.is_live);
        assert_eq!(media.duration_ms, None);
        assert_eq!(media.uploader.map(|u| u.name).as_deref(), Some("Lofi Girl"));
        assert!(matches!(
            from_reply(&reply(LIVE), "4t4AQ15yj1M"),
            Err(ExtractError::NotSupported("YouTube live streams"))
        ));
        // Either sign is enough.
        let mut one = reply(LIVE);
        one["videoDetails"]["isLive"] = Value::Null;
        assert!(read(&one, "4t4AQ15yj1M").expect("live").media.is_live);
        let mut other = reply(LIVE);
        other["microformat"] = Value::Null;
        assert!(read(&other, "4t4AQ15yj1M").expect("live").media.is_live);
    }

    #[test]
    fn a_reply_with_little_in_it() {
        let media = read(
            &json!({ "playabilityStatus": { "status": "OK" } }),
            "jNQXAC9IVRw",
        )
        .expect("video")
        .media;
        assert_eq!(media.title, "YouTube video jNQXAC9IVRw");
        assert_eq!(media.uploader, None);
        assert_eq!(media.timestamp, None);
        assert!(media.thumbnails.is_empty());

        // No page of its own stated: the channel's page by its id.
        let reply = json!({ "playabilityStatus": { "status": "OK" },
            "microformat": { "playerMicroformatRenderer": {
                "title": { "simpleText": "From the page's own description" },
                "ownerChannelName": "Someone", "externalChannelId": "UC123",
                "publishDate": "2024-02-29T00:00:00Z" } } });
        let media = read(&reply, "jNQXAC9IVRw").expect("video").media;
        assert_eq!(media.title, "From the page's own description");
        assert_eq!(media.timestamp, Some(1_709_164_800));
        let uploader = media.uploader.expect("uploader");
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://www.youtube.com/channel/UC123")
        );
    }

    #[test]
    fn as_answered_no_encoding_has_a_link() {
        for (fixture, id, listed) in [
            (VIDEO, "jNQXAC9IVRw", 14),
            (SHORT, "BGQWPY4IigY", 24),
            (WITH_DUBS, "0e3GPea1Tyg", 19),
        ] {
            let reading = read(&reply(fixture), id).expect("video");
            assert!(reading.media.formats.is_empty(), "{id}");
            let none = LeftOut {
                no_link: listed,
                ..LeftOut::default()
            };
            assert_eq!(reading.left_out, none, "{id}");
            // Everything else was read; the end is the honest one.
            assert!(!reading.media.title.is_empty());
            assert!(matches!(
                from_reply(&reply(fixture), id),
                Err(ExtractError::NotSupported("YouTube videos"))
            ));
        }
        // The live stream's links all carry the parameter the player rewrites.
        let live = read(&reply(LIVE), "4t4AQ15yj1M").expect("live");
        assert!(live.media.formats.is_empty());
        assert_eq!(live.left_out.player_code, 13);
    }

    #[test]
    fn formats_of_a_reply_with_links() {
        let Ok(Extraction::Media(media)) = from_reply(&reply(WITH_LINKS), "jNQXAC9IVRw") else {
            panic!("expected media");
        };
        assert_eq!(media.title, "Me at the zoo");
        assert_eq!(media.duration_ms, Some(19_000));
        assert_eq!(
            media.uploader.as_ref().map(|u| u.name.as_str()),
            Some("jawed")
        );
        assert!(!media.thumbnails.is_empty());

        let ids: Vec<&str> = media.formats.iter().map(|f| f.id.as_str()).collect();
        // The manifest, then sound, video, and the file with both; the
        // evened-out variant of a sound encoding before the encoding itself.
        assert_eq!(
            ids,
            [
                "hls",
                "139-es.3",
                "249-drc",
                "251-drc",
                "140-drc",
                "249",
                "139-en-US.4",
                "251",
                "140",
                "160",
                "134",
                "133",
                "18"
            ]
        );
        let by_id = |id: &str| {
            media
                .formats
                .iter()
                .find(|f| f.id == id)
                .expect("format by id")
        };

        let both = by_id("18");
        assert_eq!(both.kind, FormatKind::Muxed);
        assert_eq!(both.protocol, Protocol::Http);
        assert_eq!(both.ext, "mp4");
        assert_eq!(both.vcodec.as_deref(), Some("avc1.42001E"));
        assert_eq!(both.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!((both.width, both.height), (Some(320), Some(240)));
        assert_eq!(both.fps, Some(15.0));
        assert_eq!(both.tbr_kbps, Some(246));
        assert_eq!(both.filesize, Some(584_000));
        assert_eq!(both.note.as_deref(), Some("240p"));
        assert_eq!(
            both.url.as_str(),
            "https://media.example/videoplayback?itag=18"
        );

        let video = by_id("133");
        assert_eq!(video.kind, FormatKind::VideoOnly);
        assert_eq!(video.ext, "mp4");
        assert_eq!(video.vcodec.as_deref(), Some("avc1.4D400C"));
        assert_eq!(video.acodec, None);
        assert_eq!((video.width, video.height), (Some(320), Some(240)));
        assert_eq!(video.filesize, Some(433_081));
        assert_eq!(video.tbr_kbps, Some(183));
        assert_eq!(video.language, None);

        let sound = by_id("140");
        assert_eq!(sound.kind, FormatKind::AudioOnly);
        assert_eq!(sound.ext, "m4a");
        assert_eq!(sound.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!(sound.vcodec, None);
        assert_eq!((sound.width, sound.height, sound.fps), (None, None, None));
        assert_eq!(sound.filesize, Some(309_288));
        assert_eq!(sound.note, None);
        let evened = by_id("140-drc");
        assert_eq!(evened.filesize, Some(309_197));
        assert_eq!(evened.note.as_deref(), Some("DRC"));
        let opus = by_id("251");
        assert_eq!(
            (opus.ext.as_str(), opus.kind),
            ("webm", FormatKind::AudioOnly)
        );
        assert_eq!(opus.acodec.as_deref(), Some("opus"));

        let manifest = by_id("hls");
        assert_eq!(manifest.protocol, Protocol::Hls);
        assert_eq!(manifest.ext, "m3u8");

        // Left out: one entry without a link; two entries and the DASH
        // manifest whose link the player rewrites; two that it signs.
        let reading = read(&reply(WITH_LINKS), "jNQXAC9IVRw").expect("video");
        assert_eq!(
            reading.left_out,
            LeftOut {
                no_link: 1,
                player_code: 5,
                protected: 0
            }
        );
        for id in ["278", "242", "250", "395", "250-drc", "dash"] {
            assert!(!ids.contains(&id), "{id}");
        }
    }

    #[test]
    fn sound_tracks_have_their_language() {
        // As answered the entries have no links; give each a plain one.
        let mut dubbed = reply(WITH_DUBS);
        let entries = dubbed["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .expect("entries");
        for (i, entry) in entries.iter_mut().enumerate() {
            entry["url"] = format!("https://media.example/videoplayback?entry={i}").into();
        }
        let media = read(&dubbed, "0e3GPea1Tyg").expect("video").media;
        assert_eq!(media.formats.len(), 19);
        let ids: Vec<&str> = media.formats.iter().map(|f| f.id.as_str()).collect();
        for (i, id) in ids.iter().enumerate() {
            assert!(!ids[..i].contains(id), "{id} twice");
        }

        let by_id = |id: &str| media.formats.iter().find(|f| f.id == id).expect("format");
        let arabic = by_id("140-ar.3");
        assert_eq!(arabic.language.as_deref(), Some("ar"));
        assert_eq!(arabic.note.as_deref(), Some("Arabic, dubbed"));
        assert_eq!(by_id("251-zh-Hans.3").language.as_deref(), Some("zh-Hans"));
        let original = by_id("251-en-US.4");
        assert_eq!(original.language.as_deref(), Some("en-US"));
        assert_eq!(original.note.as_deref(), Some("English (US) original"));
        assert_eq!(
            by_id("251-en-US.4-drc").note.as_deref(),
            Some("English (US) original, DRC")
        );
        assert_eq!(
            by_id("251-en-US.4-vb").note.as_deref(),
            Some("English (US) original, voice boost")
        );
        assert_eq!(by_id("137").language, None);
        assert_eq!(by_id("137").note.as_deref(), Some("1080p"));
        assert_eq!(by_id("399").vcodec.as_deref(), Some("av01.0.08M.08"));
        assert_eq!(by_id("248").ext, "webm");

        // The ids name the same encodings when the site lists them in
        // another order.
        let mut turned = dubbed.clone();
        turned["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .expect("entries")
            .reverse();
        let turned = read(&turned, "0e3GPea1Tyg").expect("video").media;
        assert_eq!(turned.formats.len(), media.formats.len());
        for format in &turned.formats {
            assert_eq!(by_id(&format.id).url, format.url, "{}", format.id);
        }

        // The sound as uploaded is the last of the sound formats, the
        // largest picture the last of all.
        let sound: Vec<&str> = media
            .formats
            .iter()
            .filter(|f| f.kind == FormatKind::AudioOnly)
            .map(|f| f.id.as_str())
            .collect();
        assert_eq!(sound.len(), 14);
        assert!(sound[..8].iter().all(|id| id.ends_with(".3")));
        assert!(sound[8..12].iter().all(|id| id.contains("-en-US.4-")));
        assert!(sound[12..].iter().all(|id| id.ends_with("-en-US.4")));
        assert_eq!(media.formats.last().map(|f| f.height), Some(Some(1080)));

        // The original is picked, although a dub has the highest bitrate.
        let sound = media
            .formats
            .iter()
            .filter(|f| f.kind == FormatKind::AudioOnly);
        let highest = sound.max_by_key(|f| f.tbr_kbps).expect("sound");
        assert_eq!(highest.id, "251-ar.3");
        let pick = |selector: &str| {
            let selector = Selector::parse(selector).expect("selector");
            match selector.select(&media.formats, media.duration_ms) {
                Some(Selection::Single(f)) => f.id.clone(),
                Some(Selection::Merge { video, audio }) => format!("{}+{}", video.id, audio.id),
                None => panic!("nothing picked"),
            }
        };
        assert_eq!(pick("ba"), "140-en-US.4");
        assert_eq!(pick("ba[ext=webm]"), "251-en-US.4");
        assert_eq!(pick("bv*+ba"), "137+140-en-US.4");
        assert_eq!(pick("ba[ext=webm][language=ar]"), "251-ar.3");
    }

    #[test]
    fn tracks_that_are_not_the_original() {
        let entry = |name: Value, default: Value| {
            json!({ "audioTrack":
                { "id": "en.4", "displayName": name, "audioIsDefault": default } })
        };
        for (entry, names_original, want) in [
            // The name decides, whichever track the site would play first.
            (entry("Japanese original".into(), false.into()), true, None),
            (entry("English".into(), true.into()), true, Some(DUBBED)),
            (entry(Value::Null, true.into()), true, Some(DUBBED)),
            // No track is called the original.
            (entry("English".into(), true.into()), false, None),
            (entry("Arabic".into(), false.into()), false, Some(DUBBED)),
            (entry("English".into(), Value::Null), false, None),
            // Its own kind, in the original's language or not.
            (
                entry("English descriptive".into(), false.into()),
                true,
                Some(DESCRIBED),
            ),
            (
                entry("English (US) Descriptive".into(), true.into()),
                false,
                Some(DESCRIBED),
            ),
            // The only sound there is.
            (json!({}), false, None),
            (json!({}), true, None),
        ] {
            assert_eq!(origin(&entry, names_original), want, "{entry}");
        }
    }

    #[test]
    fn a_protected_video() {
        let reading = read(&reply(PROTECTED), "jNQXAC9IVRw").expect("video");
        assert!(reading.media.formats.is_empty());
        assert_eq!(reading.left_out.protected, 14);
        assert!(matches!(
            from_reply(&reply(PROTECTED), "jNQXAC9IVRw"),
            Err(ExtractError::Drm)
        ));
        // Links change nothing: not on an entry, not to a manifest, which
        // would list the same encodings, nor one the player has to rewrite.
        let mut with_links = reply(PROTECTED);
        let streaming = &mut with_links["streamingData"];
        streaming["adaptiveFormats"][0]["url"] =
            "https://media.example/videoplayback?itag=133".into();
        streaming["adaptiveFormats"][1]["signatureCipher"] = "s=placeholder".into();
        streaming["hlsManifestUrl"] = "https://media.example/manifest/hls/index.m3u8".into();
        streaming["dashManifestUrl"] = "https://media.example/manifest/dash/n/abc".into();
        assert!(matches!(
            from_reply(&with_links, "jNQXAC9IVRw"),
            Err(ExtractError::Drm)
        ));
    }

    /// The licences of a video stand beside its encodings. No reply seen had
    /// them; this is `VIDEO` and the one with links, with the field added.
    #[test]
    fn a_video_that_takes_a_licence() {
        let licences = json!([{ "drmFamily": "WIDEVINE",
            "url": "https://media.example/licence" }]);
        for (fixture, listed) in [(VIDEO, 14), (WITH_LINKS, 17)] {
            let mut licensed = reply(fixture);
            licensed["streamingData"]["licenseInfos"] = licences.clone();
            let reading = read(&licensed, "jNQXAC9IVRw").expect("video");
            // Links and manifests are there, and none of them is offered.
            assert!(reading.media.formats.is_empty());
            let all = LeftOut {
                protected: listed,
                ..LeftOut::default()
            };
            assert_eq!(reading.left_out, all);
            assert!(matches!(
                from_reply(&licensed, "jNQXAC9IVRw"),
                Err(ExtractError::Drm)
            ));
            // A field that lists none says nothing.
            licensed["streamingData"]["licenseInfos"] = json!([]);
            let without = read(&reply(fixture), "jNQXAC9IVRw").expect("video");
            let empty = read(&licensed, "jNQXAC9IVRw").expect("video");
            assert_eq!(empty.left_out, without.left_out);
            assert_eq!(empty.media.formats, without.media.formats);
        }

        // Also where nothing else is listed, and for a live stream.
        let bare = json!({ "playabilityStatus": { "status": "OK" },
            "streamingData": { "licenseInfos": licences } });
        assert!(matches!(
            from_reply(&bare, "jNQXAC9IVRw"),
            Err(ExtractError::Drm)
        ));
        let mut live = reply(LIVE);
        live["streamingData"]["licenseInfos"] = licences;
        assert!(matches!(
            from_reply(&live, "4t4AQ15yj1M"),
            Err(ExtractError::Drm)
        ));
    }

    #[test]
    fn a_video_protected_in_part() {
        let entry = |itag: u32, more: Value| {
            let mut entry = json!({ "itag": itag, "mimeType": "video/mp4; codecs=\"avc1\"" });
            for (name, value) in more.as_object().expect("object") {
                entry[name] = value.clone();
            }
            entry
        };
        let answer = |entries: &[Value]| {
            let reply = json!({ "playabilityStatus": { "status": "OK" },
                "streamingData": { "adaptiveFormats": entries,
                    "hlsManifestUrl": "https://media.example/manifest/hls/index.m3u8" } });
            from_reply(&reply, "jNQXAC9IVRw")
        };
        let protected = entry(
            137,
            json!({ "drmFamilies": ["WIDEVINE"], "url": "https://media.example/v?itag=137" }),
        );
        let plain = entry(133, json!({ "url": "https://media.example/v?itag=133" }));
        let signed = entry(134, json!({ "signatureCipher": "s=placeholder" }));

        // What is clear is listed, and nothing else.
        let Ok(Extraction::Media(media)) = answer(&[protected.clone(), plain]) else {
            panic!("expected media");
        };
        let ids: Vec<&str> = media.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["133"]);
        // Clear encodings we can't get yet: "not yet" is the true answer.
        assert!(matches!(
            answer(&[protected.clone(), signed]),
            Err(ExtractError::NotSupported("YouTube videos"))
        ));
        assert!(matches!(answer(&[protected]), Err(ExtractError::Drm)));
    }

    #[test]
    fn links_that_can_and_cannot_be_fetched() {
        let state = |entry: Value| entry_link(&entry).map(|url| url.to_string());
        assert_eq!(
            state(json!({ "url": "https://media.example/v?itag=18&mime=video%2Fmp4" })).as_deref(),
            Ok("https://media.example/v?itag=18&mime=video%2Fmp4")
        );
        assert_eq!(
            state(json!({ "url": "https://media.example/v?itag=18&n=abc" })),
            Err(Missing::PlayerCode)
        );
        assert_eq!(
            state(json!({ "url": "https://media.example/v/itag/18/n/abc/mt/1" })),
            Err(Missing::PlayerCode)
        );
        // Another parameter that only ends in `n`.
        assert!(state(json!({ "url": "https://media.example/v?mn=abc&min=1" })).is_ok());
        // Not a file: a link to the pieces of a stream.
        for pieces in [
            json!({ "url": "https://media.example/v", "targetDurationSec": 5 }),
            json!({ "url": "https://media.example/v", "type": "FORMAT_STREAM_TYPE_OTF" }),
        ] {
            assert_eq!(state(pieces), Err(Missing::NoLink));
        }
        for signed in ["signatureCipher", "cipher"] {
            assert_eq!(
                state(json!({ signed: "s=abc&sp=sig&url=https%3A%2F%2Fmedia.example%2Fv" })),
                Err(Missing::PlayerCode)
            );
        }
        assert_eq!(state(json!({ "itag": 18 })), Err(Missing::NoLink));
        assert_eq!(state(json!({ "url": "not a link" })), Err(Missing::NoLink));
        for systems in [json!(["WIDEVINE"]), json!("FAIRPLAY"), json!({ "a": 1 })] {
            assert_eq!(
                state(json!({ "url": "https://media.example/v", "drmFamilies": systems })),
                Err(Missing::Protected)
            );
        }
        assert!(state(json!({ "url": "https://media.example/v", "drmFamilies": [] })).is_ok());

        let manifest = |link: &str| manifest_link(&json!(link));
        assert!(matches!(
            manifest("https://media.example/api/manifest/hls_variant/id/abc/file/index.m3u8"),
            Some(Ok(_))
        ));
        assert_eq!(
            manifest("https://media.example/api/manifest/dash/id/abc/n/def"),
            Some(Err(Missing::PlayerCode))
        );
        assert_eq!(manifest_link(&Value::Null), None);
    }

    #[test]
    fn an_entry_becomes_a_format() {
        let link = || url("https://media.example/v");
        // An entry under `formats` has sound and picture, however its
        // codecs are written.
        let entry = json!({ "itag": 18, "mimeType": "video/mp4", "bitrate": 499_600 });
        let format = format(&entry, link(), true, None).expect("format");
        assert_eq!(format.kind, FormatKind::Muxed);
        assert_eq!((format.vcodec, format.acodec), (None, None));
        assert_eq!(format.tbr_kbps, Some(500));
        assert_eq!(format.fps, None);

        let entry =
            json!({ "itag": "36", "mimeType": "video/3gpp; codecs=\"mp4v.20.3, mp4a.40.2\"" });
        let format = super::format(&entry, link(), false, None).expect("format");
        assert_eq!((format.id.as_str(), format.ext.as_str()), ("36", "3gp"));
        assert_eq!(format.kind, FormatKind::Muxed);
        assert_eq!(format.acodec.as_deref(), Some("mp4a.40.2"));

        // Nothing to name it by, nothing to say what it is, or neither
        // sound nor picture.
        for entry in [
            json!({ "mimeType": "video/mp4" }),
            json!({ "itag": 18 }),
            json!({ "itag": 18, "mimeType": "text/mp4; codecs=\"wvtt\"" }),
        ] {
            assert_eq!(super::format(&entry, link(), true, None), None, "{entry}");
        }
    }

    #[test]
    fn sizes_and_bitrates_as_numbers_and_as_strings() {
        let read = |entry: Value| {
            let mut entry = entry;
            entry["itag"] = 133.into();
            entry["mimeType"] = "video/mp4; codecs=\"avc1\"".into();
            super::format(&entry, url("https://media.example/v"), false, None).expect("format")
        };
        for entry in [
            json!({ "width": 1280, "height": 720, "fps": 30, "averageBitrate": 1_499_600,
                "bitrate": 2_000_000, "contentLength": 5_000_000_000_u64 }),
            json!({ "width": "1280", "height": "720", "fps": "30", "averageBitrate": "1499600",
                "bitrate": "2000000", "contentLength": "5000000000" }),
        ] {
            let format = read(entry);
            assert_eq!((format.width, format.height), (Some(1280), Some(720)));
            assert_eq!(format.fps, Some(30.0));
            assert_eq!(format.tbr_kbps, Some(1500));
            assert_eq!(format.filesize, Some(5_000_000_000));
        }

        // The average is missing or empty: the peak is the next best.
        for average in [Value::Null, json!(0), json!("0"), json!("")] {
            let format = read(json!({ "averageBitrate": average, "bitrate": "500000" }));
            assert_eq!(format.tbr_kbps, Some(500));
        }
        // Zero is not a size, and a number out of all range is none.
        let format = read(json!({ "width": 0, "height": "0", "fps": 0, "contentLength": "0" }));
        assert_eq!(
            (format.width, format.height, format.fps),
            (None, None, None)
        );
        assert_eq!((format.tbr_kbps, format.filesize), (None, None));
        let format = read(json!({ "height": u64::MAX, "bitrate": u64::MAX }));
        assert_eq!((format.height, format.tbr_kbps), (None, None));
        let reply = json!({ "playabilityStatus": { "status": "OK" },
            "videoDetails": { "lengthSeconds": u64::MAX } });
        let media = super::read(&reply, "jNQXAC9IVRw").expect("video").media;
        assert_eq!(media.duration_ms, None);
    }

    #[test]
    fn codecs_in_a_type() {
        let none: [&str; 0] = [];
        assert_eq!(codecs(""), none);
        assert_eq!(codecs(" charset=utf-8"), none);
        assert_eq!(codecs(" codecs=\"\""), none);
        assert_eq!(codecs(" codecs=\"opus\""), ["opus"]);
        assert_eq!(codecs(" codecs=opus; a=b"), ["opus"]);
        assert_eq!(
            codecs(" codecs=\"avc1.42001E, mp4a.40.2\"; a=\"b\""),
            ["avc1.42001E", "mp4a.40.2"]
        );
    }

    #[test]
    fn an_id_that_repeats_is_listed_once() {
        let entry = |size: &str| {
            json!({ "itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                "contentLength": size, "url": "https://media.example/v?itag=140" })
        };
        let (formats, left_out) = formats(&json!({ "adaptiveFormats": [entry("1"), entry("2")] }));
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].filesize, Some(1));
        assert_eq!(left_out, LeftOut::default());
    }
}
