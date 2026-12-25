//! What the markup of a page says about its media. No I/O.

use allmedia_types::{Format, Thumbnail};
use serde_json::{Map, Value};
use url::Url;

use super::{
    format, media,
    players::{self, Player},
};
use crate::{
    ExtractError, Extraction, html, manifest,
    util::{ext_from_mime, ext_from_url, is_media_ext, name_from_url, parse_iso_duration},
};

/// Deepest JSON-LD nesting we look into.
const MAX_JSON_DEPTH: usize = 8;

/// Finds media described by a page's markup. No I/O; `page_url` resolves
/// relative links. A stream is listed as found, as one format: only
/// [`Generic`] reads its manifest, lists what is in it and leaves out what is
/// under DRM.
pub fn from_page(page_url: &Url, page: &str) -> Result<Extraction, ExtractError> {
    let meta = html::meta(page);
    let get = |key: &str| html::meta_value(&meta, key);
    let ld = json_ld_media(page);

    let mut found = Found::new(page_url);

    // Open Graph and Twitter cards.
    let og_type = get("og:video:type");
    for key in ["og:video:secure_url", "og:video:url", "og:video"] {
        if let Some(link) = get(key) {
            found.add("og", link, og_type);
        }
    }
    if let Some(link) = get("twitter:player:stream") {
        found.add("twitter", link, get("twitter:player:stream:content_type"));
    }
    if let Some(link) = get("twitter:player") {
        found.add("twitter", link, Some("text/html"));
    }
    for key in ["og:audio:secure_url", "og:audio:url", "og:audio"] {
        if let Some(link) = get(key) {
            found.add("og", link, get("og:audio:type"));
        }
    }
    // JSON-LD VideoObject / AudioObject.
    for object in &ld {
        if let Some(link) = object.get("contentUrl").and_then(Value::as_str) {
            found.add(
                "ld",
                link,
                object.get("encodingFormat").and_then(Value::as_str),
            );
        }
        if let Some(link) = object.get("embedUrl").and_then(Value::as_str) {
            found.add("ld", link, Some("text/html"));
        }
    }
    // Plain HTML5 players.
    found.add_players(&players::on_page(page));
    // Manifests mentioned anywhere (inline player configs).
    for link in manifest_links(page) {
        found.add("manifest", &link, None);
    }
    if found.formats.is_empty() {
        // Perhaps a script writes the player into the page.
        found.add_players(&players::with_scripts(page));
    }

    if found.formats.is_empty() {
        // Only an embedded player: let whichever extractor knows that site
        // take it.
        return match found.embed {
            Some(embed) if embed != *page_url => Ok(Extraction::Redirect(embed)),
            _ => Err(ExtractError::NoMedia(page_url.clone())),
        };
    }

    // Size hints from Open Graph apply to the Open Graph video.
    let og_w = get("og:video:width").and_then(|v| v.parse().ok());
    let og_h = get("og:video:height").and_then(|v| v.parse().ok());
    for f in found.formats.iter_mut().filter(|f| f.id.starts_with("og-")) {
        if f.kind.has_video() {
            f.width = f.width.or(og_w);
            f.height = f.height.or(og_h);
        }
    }

    let ld_str = |key: &str| {
        ld.iter()
            .find_map(|o| o.get(key).and_then(Value::as_str))
            .map(|s| html::unescape(s).into_owned())
    };
    let title = get("og:title")
        .or_else(|| get("twitter:title"))
        .map(str::to_owned)
        .or_else(|| ld_str("name"))
        .or_else(|| html::title(page))
        .unwrap_or_else(|| name_from_url(page_url));

    let mut info = media(page_url, title, found.formats);
    // Many hosts serve a file only to visitors of the page it is on.
    info.http_headers
        .insert("Referer".into(), referer(page_url));
    info.description = get("og:description")
        .or_else(|| get("description"))
        .map(str::to_owned)
        .or_else(|| ld_str("description"));
    info.duration_ms = ld_str("duration")
        .and_then(|d| parse_iso_duration(&d))
        .or_else(|| {
            get("og:video:duration")
                .or_else(|| get("video:duration"))
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|secs| secs.checked_mul(1000))
        })
        .and_then(manifest::real_duration);
    let thumbs = get("og:image")
        .or_else(|| get("twitter:image"))
        .map(str::to_owned)
        .into_iter()
        .chain(ld.iter().flat_map(|o| strings(o.get("thumbnailUrl"))));
    for thumb in thumbs {
        if let Ok(url) = page_url.join(&thumb)
            && !info.thumbnails.iter().any(|t| t.url == url)
        {
            info.thumbnails.push(Thumbnail {
                url,
                width: None,
                height: None,
            });
        }
    }
    Ok(Extraction::Media(Box::new(info)))
}

/// The page as a `Referer`: without the parts a browser never sends.
fn referer(page: &Url) -> String {
    let mut page = page.clone();
    page.set_fragment(None);
    // These fail only for URLs without a host, which have no login either.
    let _ = page.set_username("");
    let _ = page.set_password(None);
    page.into()
}

/// Candidate links, de-duplicated, in the order found.
struct Found<'a> {
    page: &'a Url,
    formats: Vec<Format>,
    counts: Vec<(&'static str, usize)>,
    embed: Option<Url>,
}

impl<'a> Found<'a> {
    fn new(page: &'a Url) -> Self {
        Self {
            page,
            formats: Vec::new(),
            counts: Vec::new(),
            embed: None,
        }
    }

    fn add_players(&mut self, players: &[Player]) {
        for tag in players.iter().flat_map(Player::tags) {
            if let Some(link) = tag.attr("src") {
                self.add("html", link, tag.attr("type"));
            }
        }
    }

    fn add(&mut self, source: &'static str, link: &str, mime: Option<&str>) {
        let Ok(url) = self.page.join(link.trim()) else {
            return;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return; // blob:, data:, javascript:
        }
        if self.formats.iter().any(|f| f.url == url) {
            return;
        }
        let ext = ext_from_url(&url)
            .filter(|e| is_media_ext(e))
            .or_else(|| mime.and_then(ext_from_mime).map(str::to_owned));
        let Some(ext) = ext else {
            // Not a media file: an HTML player page, or unknown.
            if mime.is_some_and(|m| m.contains("html")) || source != "html" {
                self.embed.get_or_insert(url);
            }
            return;
        };
        let n = match self.counts.iter_mut().find(|(s, _)| *s == source) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                self.counts.push((source, 0));
                0
            }
        };
        self.formats.push(format(
            &format!("{source}-{n}"),
            url,
            &ext,
            mime.unwrap_or(""),
        ));
    }
}

/// Every `VideoObject`, `AudioObject` or `MediaObject` in the page's JSON-LD,
/// however deeply nested (`@graph`, `video`, `mainEntity`, ...).
fn json_ld_media(page: &str) -> Vec<Map<String, Value>> {
    fn walk(value: &Value, depth: usize, out: &mut Vec<Map<String, Value>>) {
        if depth > MAX_JSON_DEPTH {
            return;
        }
        match value {
            Value::Object(object) => {
                let is_media = strings(object.get("@type"))
                    .iter()
                    .any(|t| matches!(t.as_str(), "VideoObject" | "AudioObject" | "MediaObject"));
                if is_media {
                    out.push(object.clone());
                }
                for v in object.values() {
                    walk(v, depth + 1, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, depth + 1, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for script in html::scripts(page, "application/ld+json") {
        if let Ok(value) = serde_json::from_str::<Value>(script.trim()) {
            walk(&value, 0, &mut out);
        }
    }
    out
}

/// A JSON string, or the strings in a JSON array.
fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// Absolute `.m3u8`/`.mpd` links anywhere in the page, including inside
/// scripts, where some characters are often escaped.
fn manifest_links(page: &str) -> Vec<String> {
    let text = unescape_script(page);
    let mut out: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("http") {
        let start = from + i;
        let end = text[start..]
            .find(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`') || c.is_whitespace())
            .map_or(text.len(), |e| start + e);
        from = end.max(start + 4);
        let candidate = &text[start..end];
        if !(candidate.starts_with("http://") || candidate.starts_with("https://")) {
            continue;
        }
        let path = candidate.split(['?', '#']).next().unwrap_or("");
        let is_manifest = path.ends_with(".m3u8") || path.ends_with(".mpd");
        let candidate = html::unescape(candidate).into_owned();
        if is_manifest && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// Undoes the escapes that JSON writers put into links: `\/`, and `\u0026`
/// for `&` and its like. Others stay as they are.
fn unescape_script(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let escape = &rest[i + 1..];
        let ascii = escape
            .strip_prefix("u00")
            .and_then(|hex| hex.get(..2))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            .filter(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\'' | b'\\'));
        rest = if let Some(byte) = ascii {
            out.push(char::from(byte));
            &escape["u0026".len()..]
        } else if let Some(after) = escape.strip_prefix('/') {
            out.push('/');
            after
        } else {
            out.push('\\');
            escape
        };
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use allmedia_types::{FormatKind, MediaInfo, Protocol};

    use super::*;

    fn page_url() -> Url {
        Url::parse("https://site.example/watch/42").expect("url")
    }

    fn media_of(page: &str) -> MediaInfo {
        match from_page(&page_url(), page) {
            Ok(Extraction::Media(m)) => *m,
            other => panic!("expected media, got {other:?}"),
        }
    }

    #[test]
    fn open_graph_video() {
        let m = media_of(
            r#"<meta property="og:title" content="Sunset">
               <meta property="og:video" content="https://cdn.example/v/42.mp4">
               <meta property="og:video:secure_url" content="https://cdn.example/v/42.mp4">
               <meta property="og:video:width" content="1280">
               <meta property="og:video:height" content="720">
               <meta property="og:image" content="/thumbs/42.jpg">"#,
        );
        assert_eq!(m.title, "Sunset");
        assert_eq!(m.formats.len(), 1, "duplicates are merged");
        let f = &m.formats[0];
        assert_eq!((f.id.as_str(), f.ext.as_str()), ("og-0", "mp4"));
        assert_eq!((f.width, f.height), (Some(1280), Some(720)));
        assert_eq!(f.kind, FormatKind::Muxed);
        assert_eq!(
            m.thumbnails[0].url.as_str(),
            "https://site.example/thumbs/42.jpg"
        );
    }

    #[test]
    fn json_ld_in_a_graph() {
        let m = media_of(
            r#"<title>Fallback</title>
               <script type="application/ld+json">
               {"@context":"https://schema.org","@graph":[
                 {"@type":"WebPage","name":"page"},
                 {"@type":["VideoObject"],"name":"Talk &amp; demo",
                  "contentUrl":"https://cdn.example/talk.webm",
                  "thumbnailUrl":["https://cdn.example/t1.jpg","https://cdn.example/t2.jpg"],
                  "duration":"PT12M5S"}]}
               </script>"#,
        );
        assert_eq!(m.title, "Talk & demo");
        assert_eq!(m.duration_ms, Some(725_000));
        assert_eq!(m.formats[0].ext, "webm");
        assert_eq!(m.thumbnails.len(), 2);
    }

    #[test]
    fn html5_tags_and_manifests() {
        let m = media_of(
            r#"<title>Radio</title>
               <audio src="/stream/show.mp3"></audio>
               <video><source src="clip.mp4" type="video/mp4"><source src="blob:x"></video>
               <script>player.setup({"hls":"https:\/\/cdn.example\/live\/master.m3u8?token=a&amp;b=1"})</script>"#,
        );
        assert_eq!(m.title, "Radio");
        let ids: Vec<_> = m.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["html-0", "html-1", "manifest-0"]);
        assert_eq!(m.formats[0].kind, FormatKind::AudioOnly);
        assert_eq!(
            m.formats[1].url.as_str(),
            "https://site.example/watch/clip.mp4"
        );
        assert_eq!(m.formats[2].protocol, Protocol::Hls);
        assert_eq!(
            m.formats[2].url.as_str(),
            "https://cdn.example/live/master.m3u8?token=a&b=1"
        );
    }

    #[test]
    fn links_escaped_in_scripts() {
        for (text, plain) in [
            (r"https:\/\/a.test\/b", "https://a.test/b"),
            (r"a?b=1\u0026c\u003d2\u002Fd", "a?b=1&c=2/d"),
            (
                r"\n \\ \u00e9 \u0022 \u005c \u+026 \u002 \",
                r"\n \\ \u00e9 \u0022 \u005c \u+026 \u002 \",
            ),
            (r"é\u00é \é", r"é\u00é \é"),
        ] {
            assert_eq!(unescape_script(text), plain);
        }
        let page = r#"<script>{"a":"https:\/\/x.test\/v.m3u8?a=1\u0026b=2"}</script>"#;
        assert_eq!(manifest_links(page), ["https://x.test/v.m3u8?a=1&b=2"]);
    }

    #[test]
    fn embedded_player_redirects() {
        let page = r#"<meta property="og:video" content="https://player.example/embed/9">
                      <meta property="og:video:type" content="text/html">"#;
        match from_page(&page_url(), page) {
            Ok(Extraction::Redirect(u)) => assert_eq!(u.as_str(), "https://player.example/embed/9"),
            other => panic!("expected redirect, got {other:?}"),
        }
    }

    #[test]
    fn page_media_carries_a_referer() {
        let page = Url::parse("https://me:pw@site.example/watch?v=42#t=9").expect("url");
        let Ok(Extraction::Media(m)) = from_page(&page, r#"<video src="/a.mp4">"#) else {
            panic!("expected media");
        };
        assert_eq!(
            m.http_headers.get("Referer").map(String::as_str),
            Some("https://site.example/watch?v=42")
        );
    }

    #[test]
    fn audio_types_are_audio_only() {
        let m = media_of(
            r#"<audio><source src="/a.webm" type="audio/webm"></audio>
               <video><source src="/v.webm" type="video/webm"></video>"#,
        );
        assert_eq!(m.formats[0].kind, FormatKind::AudioOnly);
        assert_eq!(m.formats[1].kind, FormatKind::Muxed);
    }

    #[test]
    fn players_that_are_not_on_the_page() {
        let script =
            r#"<script>show('<video><source src="/b.mp4" type="video/mp4"></video>')</script>"#;
        let paths = |page: &str| -> Vec<String> {
            let formats = media_of(page).formats;
            formats.iter().map(|f| f.url.path().to_owned()).collect()
        };
        // A template in a script says nothing beside a real player, but it is
        // better than nothing.
        let player = r#"<!-- <video src="/old.mp4"> --><video src="/a.mp4"></video>"#;
        assert_eq!(paths(&format!("{player}{script}")), ["/a.mp4"]);
        assert_eq!(paths(script), ["/b.mp4"]);
    }

    #[test]
    fn no_media() {
        assert!(matches!(
            from_page(&page_url(), "<html><title>Blog</title><p>text</p></html>"),
            Err(ExtractError::NoMedia(_))
        ));
    }
}
