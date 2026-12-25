//! Finds out whether a stream is under DRM, from its manifest: an HLS
//! playlist or a DASH MPD. Protected streams are only reported, never
//! downloaded.
//!
//! Text goes in as fetched and may be anything at all. Nothing here panics,
//! and the time taken grows with the length of the text and no faster.

use allmedia_hls::{DrmSystem, HlsError, Playlist, Protection};
use allmedia_types::Protocol;
use tracing::debug;
use url::Url;

use crate::{
    ExtractCx,
    html::unescape,
    util::{ext_from_mime, protocol_from_ext},
};

/// The patch set entry that names more streaming services whose video is
/// protected: `{"streaming": {"domains": ["service.example"]}}`.
const SERVICES: (&str, &str) = ("streaming", "domains");

/// Whether the patch set lists the host of `url` as a streaming service
/// whose video is protected.
pub(crate) fn is_listed_service(cx: &ExtractCx, url: &Url) -> bool {
    let (extractor, name) = SERVICES;
    let domains = cx.patches().get(extractor, name).and_then(|v| v.as_array());
    domains.into_iter().flatten().any(|domain| {
        domain
            .as_str()
            .is_some_and(|domain| crate::host_matches(url, domain.trim()))
    })
}

/// Whether a file of this extension or MIME type is a stream manifest.
pub(crate) fn is_manifest_type(ext: &str, mime: &str) -> bool {
    let is_stream = |ext: &str| protocol_from_ext(ext) != Protocol::Http;
    is_stream(ext) || ext_from_mime(mime).is_some_and(is_stream)
}

/// Whether `text` is an HLS playlist or a DASH manifest, by its content.
pub(crate) fn is_manifest(text: &str) -> bool {
    is_hls(text) || is_dash(text)
}

/// Fetches the manifest at `url` and looks for DRM in it. A manifest that
/// cannot be fetched counts as clear: a network fault is not DRM.
pub(crate) async fn is_protected_at(cx: &ExtractCx, url: &Url, headers: &[(&str, &str)]) -> bool {
    match cx.get_text(url, headers).await {
        Ok((base, text)) => is_protected(cx, &base, &text, headers).await,
        Err(error) => {
            debug!(%url, %error, "manifest not checked for DRM");
            false
        }
    }
}

/// Whether the manifest `text`, fetched from `base`, is under DRM.
///
/// A master playlist need not announce its keys, so when it names no DRM
/// system the media playlist of its first variant is fetched too, with the
/// same `headers`.
pub(crate) async fn is_protected(
    cx: &ExtractCx,
    base: &Url,
    text: &str,
    headers: &[(&str, &str)],
) -> bool {
    let mut system = system_in(text, base);
    if system.is_none()
        && let Some(variant) = first_variant(text, base)
    {
        match cx.get_text(&variant, headers).await {
            Ok((base, text)) => system = system_in(&text, &base),
            Err(error) => debug!(url = %variant, %error, "variant not checked for DRM"),
        }
    }
    if let Some(system) = &system {
        debug!(url = %base, %system, "protected stream");
    }
    system.is_some()
}

/// The DRM system this one manifest names, if any. No I/O.
fn system_in(text: &str, base: &Url) -> Option<DrmSystem> {
    if !is_hls(text) {
        return dash_system(text);
    }
    match allmedia_hls::parse(text, base) {
        Ok(playlist) => drm(playlist.protection()),
        // Broken, or cut off at the page limit. A key that names a DRM
        // system still says what it says.
        Err(_) => text
            .lines()
            .map(str::trim)
            .filter(|line| {
                line.starts_with("#EXT-X-KEY:") || line.starts_with("#EXT-X-SESSION-KEY:")
            })
            .find_map(|line| drm(key_protection(line, base).ok()?)),
    }
}

/// The DRM system named in a manifest its parser refuses, if any. No I/O.
///
/// One that parses says more: `manifest` asks it, for each format. This is
/// for a manifest that is broken, or cut off at the page limit. A key that
/// names a DRM system still says what it says.
pub(crate) fn system_in_broken(text: &str, base: &Url) -> Option<DrmSystem> {
    if !is_hls(text) {
        return dash_system(text);
    }
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with("#EXT-X-KEY:") || line.starts_with("#EXT-X-SESSION-KEY:"))
        .find_map(|line| drm(key_protection(line, base).ok()?))
}

/// What one key tag means, read as a playlist of its own.
fn key_protection(line: &str, base: &Url) -> Result<Protection, HlsError> {
    Ok(allmedia_hls::parse(&format!("#EXTM3U\n{line}\n"), base)?.protection())
}

fn drm(protection: Protection) -> Option<DrmSystem> {
    match protection {
        Protection::Drm(system) => Some(system),
        _ => None,
    }
}

/// The media playlist of a master playlist's first variant.
fn first_variant(text: &str, base: &Url) -> Option<Url> {
    if !is_hls(text) {
        return None;
    }
    let Ok(Playlist::Master(master)) = allmedia_hls::parse(text, base) else {
        return None;
    };
    let variant = master.variants.into_iter().next()?;
    matches!(variant.uri.scheme(), "http" | "https").then_some(variant.uri)
}

/// Whether `text` starts as an HLS playlist does.
pub(crate) fn is_hls(text: &str) -> bool {
    text.trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with("#EXTM3U")
}

/// Whether `text` is XML with a DASH manifest at its root.
pub(crate) fn is_dash(text: &str) -> bool {
    start_tags(text)
        .next()
        .is_some_and(|tag| local_name(tag) == "MPD")
}

/// The DRM system a DASH manifest names in its `ContentProtection` elements.
///
/// Common encryption without a system named beside it counts as well: the
/// samples are encrypted, and the manifest offers no key.
fn dash_system(text: &str) -> Option<DrmSystem> {
    if !is_dash(text) {
        return None;
    }
    let mut unnamed = None;
    for tag in start_tags(text).filter(|tag| local_name(tag) == "ContentProtection") {
        match attribute(tag, "schemeIdUri").and_then(|scheme| system_of_scheme(&unescape(scheme))) {
            Some(DrmSystem::Other(name)) => {
                unnamed.get_or_insert(DrmSystem::Other(name));
            }
            None => {}
            named => return named,
        }
    }
    unnamed
}

/// What a `ContentProtection` scheme stands for. Systems are named by the
/// UUIDs they are registered under; one we have no name for holds its keys
/// back just the same. Other schemes (whole segments encrypted with an
/// openly served key) are not DRM.
fn system_of_scheme(scheme: &str) -> Option<DrmSystem> {
    let scheme = scheme.trim().to_ascii_lowercase();
    match scheme.as_str() {
        "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed" => Some(DrmSystem::Widevine),
        "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95" => Some(DrmSystem::PlayReady),
        "urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2" => Some(DrmSystem::FairPlay),
        "urn:mpeg:dash:mp4protection:2011" => {
            Some(DrmSystem::Other("common encryption".to_owned()))
        }
        other if other.starts_with("urn:uuid:") => Some(DrmSystem::Other(scheme)),
        _ => None,
    }
}

/// The inside of every start tag, without the angle brackets, in document
/// order. Comments, CDATA sections, declarations and processing instructions
/// are skipped. A tag cut off by the end of the text is left out.
fn start_tags(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            rest = &rest[rest.find('<')? + 1..];
            let skip_to = [("!--", "-->"), ("![CDATA[", "]]>"), ("?", "?>")]
                .into_iter()
                .find(|(open, _)| rest.starts_with(open))
                .map(|(_, close)| close);
            if let Some(close) = skip_to {
                rest = &rest[rest.find(close)? + close.len()..];
                continue;
            }
            let end = tag_end(rest)?;
            let tag = &rest[..end];
            rest = &rest[end + 1..];
            if !tag.starts_with(['/', '!']) {
                return Some(tag);
            }
        }
    })
}

/// Where the `>` that closes a tag is. One inside a quoted value is part of
/// the value.
fn tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    text.bytes().position(|b| {
        match quote {
            Some(open) if b == open => quote = None,
            Some(_) => {}
            None if matches!(b, b'"' | b'\'') => quote = Some(b),
            None => return b == b'>',
        }
        false
    })
}

/// A tag's element name without its namespace prefix.
fn local_name(tag: &str) -> &str {
    let name = tag
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .next()
        .unwrap_or("");
    name.rsplit(':').next().unwrap_or(name)
}

/// The value of attribute `name` in a tag, as written.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    loop {
        let (before, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, next) = after[1..].split_once(quote)?;
        if before.split_ascii_whitespace().next_back() == Some(name) {
            return Some(value);
        }
        rest = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDEVINE: &str = "urn:uuid:EDEF8BA9-79D6-4ACE-A3C8-27DCD51D21ED";
    const CENC: &str = "urn:mpeg:dash:mp4protection:2011";

    fn base() -> Url {
        Url::parse("https://cdn.example/show/manifest").expect("url")
    }

    fn mpd(inside: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<!-- made > by hand --><MPD type=\"static\"><Period>\
             <AdaptationSet mimeType=\"video/mp4\">{inside}<Representation id=\"1\"/>\
             </AdaptationSet></Period></MPD>"
        )
    }

    fn protection(scheme: &str) -> String {
        format!("<ContentProtection schemeIdUri=\"{scheme}\"/>")
    }

    #[test]
    fn dash_systems_by_their_ids() {
        let other = |name: &str| Some(DrmSystem::Other(name.to_owned()));
        for (scheme, want) in [
            (WIDEVINE, Some(DrmSystem::Widevine)),
            (
                "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95",
                Some(DrmSystem::PlayReady),
            ),
            (
                " urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2 ",
                Some(DrmSystem::FairPlay),
            ),
            (CENC, other("common encryption")),
            ("urn:uuid:0", other("urn:uuid:0")),
            ("urn:mpeg:dash:sea:aes128-cbc:2013", None),
            ("", None),
        ] {
            assert_eq!(dash_system(&mpd(&protection(scheme))), want, "{scheme}");
        }
        assert_eq!(dash_system(&mpd("")), None);
        // A named system says more than common encryption beside it.
        let both = protection(CENC) + &protection(WIDEVINE);
        assert_eq!(dash_system(&mpd(&both)), Some(DrmSystem::Widevine));
    }

    #[test]
    fn dash_as_real_packagers_write_it() {
        for inside in [
            format!(
                "<ContentProtection\n  value='a>b'\n  schemeIdUri = '{WIDEVINE}'>\n<cenc:pssh>AAAA</cenc:pssh></ContentProtection>"
            ),
            format!(
                "<mpd:ContentProtection cenc:default_KID=\"1\" schemeIdUri=\"{WIDEVINE}\"></mpd:ContentProtection>"
            ),
            protection(&WIDEVINE.replace(':', "&#58;")),
        ] {
            let found = dash_system(&mpd(&inside));
            assert_eq!(found, Some(DrmSystem::Widevine), "{inside}");
        }
        let prefixed = format!("\u{feff}<x:MPD>{}</x:MPD>", protection(WIDEVINE));
        assert_eq!(dash_system(&prefixed), Some(DrmSystem::Widevine));
    }

    #[test]
    fn what_only_mentions_protection_is_clear() {
        let tag = protection(WIDEVINE);
        for inside in [
            format!("<!-- {tag} -->"),
            format!("<Title><![CDATA[{tag}]]></Title>"),
            format!("<Label note='{tag}'/>"),
            format!("<ContentProtectionNote schemeIdUri=\"{WIDEVINE}\"/>"),
            format!("<ContentProtection value=\"{WIDEVINE}\"/>"),
        ] {
            assert_eq!(dash_system(&mpd(&inside)), None, "{inside}");
        }
        // A web page about manifests is not one.
        assert_eq!(dash_system(&format!("<html><MPD>{tag}</MPD></html>")), None);
        assert!(!is_manifest("<html></html>"));
        assert!(!is_manifest(""));
    }

    #[test]
    fn a_broken_playlist_still_names_its_system() {
        let key = |method: &str| format!("#EXT-X-KEY:METHOD={method},URI=\"k\"");
        let broken = |key: String| format!("#EXTM3U\n{key}\n#EXTINF:soon,\na.ts\n");
        assert!(allmedia_hls::parse(&broken(key("AES-128")), &base()).is_err());
        assert_eq!(system_in(&broken(key("AES-128")), &base()), None);
        let fairplay = key("SAMPLE-AES") + ",KEYFORMAT=\"com.apple.streamingkeydelivery\"";
        assert_eq!(
            system_in(&broken(fairplay), &base()),
            Some(DrmSystem::FairPlay)
        );
    }

    /// A xorshift generator: the same inputs on every run.
    struct Random(u64);

    impl Random {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % bound as u64) as usize
        }
    }

    #[test]
    fn hostile_manifests_never_panic() {
        let whole = mpd(&(protection(CENC) + &protection(WIDEVINE)));
        let read = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes);
            let _ = (is_manifest(&text), system_in(&text, &base()));
            let _ = first_variant(&text, &base());
        };
        // Cut off at every byte.
        for end in 0..whole.len() {
            read(&whole.as_bytes()[..end]);
        }
        let pieces: [&[u8]; 20] = [
            b"<",
            b">",
            b"\"",
            b"'",
            b"=",
            b"/",
            b":",
            b"<!--",
            b"-->",
            b"<![CDATA[",
            b"]]>",
            b"<?",
            b"&#58;",
            b"<ContentProtection ",
            b"schemeIdUri=",
            b"schemeIdUri=\"urn:uuid:",
            b"\xff\xfe",
            "\u{e9}\u{1f600}".as_bytes(),
            b"\0",
            b"#EXTM3U\n#EXT-X-KEY:METHOD=",
        ];
        let mut random = Random(0x5eed);
        for _ in 0..5_000 {
            let mut bytes = whole.clone().into_bytes();
            for _ in 0..=random.below(8) {
                let at = random.below(bytes.len());
                match random.below(3) {
                    0 => bytes[at] = random.below(256) as u8,
                    1 => {
                        let piece = pieces[random.below(pieces.len())];
                        bytes.splice(at..at, piece.iter().copied());
                    }
                    _ => bytes.truncate(at.max(1)),
                }
            }
            read(&bytes);
        }
        // Only pieces, no manifest around them.
        for _ in 0..5_000 {
            let mut bytes = b"<MPD>".to_vec();
            for _ in 0..random.below(30) {
                bytes.extend_from_slice(pieces[random.below(pieces.len())]);
            }
            read(&bytes);
        }
    }

    #[test]
    fn huge_attributes_and_open_tags_are_read_once() {
        let huge = "x".repeat(4 * 1024 * 1024);
        let inside = format!("<ContentProtection value=\"{huge}\" schemeIdUri=\"{WIDEVINE}\"/>");
        assert_eq!(dash_system(&mpd(&inside)), Some(DrmSystem::Widevine));
        // Millions of openings that never close. Reading the rest of the
        // text again for each of them would not end in a test's time.
        for open in ["<", "<a ", "<!--", "<a b=\"", "<a b='"] {
            let text = format!("<MPD>{}", open.repeat(2 * 1024 * 1024));
            assert_eq!(dash_system(&text), None, "{open}");
        }
    }
}
