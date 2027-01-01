//! The YouTube extractor through the registry, over local HTTP.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Selection, Selector, Url,
    types::{FormatKind, Protocol},
    util::percent_decode,
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages, serve_pages_logged};

/// The page around the player data, as the site writes it.
const PAGE: &str = include_str!("fixtures/youtube/watch-page.html");
const AGE: &str = include_str!("fixtures/youtube/age.json");
const COUNTRY: &str = include_str!("fixtures/youtube/country.json");
const DUBBED: &str = include_str!("fixtures/youtube/dubbed.json");
const GONE: &str = include_str!("fixtures/youtube/gone.json");
const LIVE: &str = include_str!("fixtures/youtube/live.json");
const LIVE_ENDED: &str = include_str!("fixtures/youtube/live-ended.json");
const PRIVATE: &str = include_str!("fixtures/youtube/private.json");
const PROTECTED: &str = include_str!("fixtures/youtube/protected.json");
const REMOVED: &str = include_str!("fixtures/youtube/removed.json");
const SHORT: &str = include_str!("fixtures/youtube/short.json");
const SIGN_IN_CHECK: &str = include_str!("fixtures/youtube/sign-in-check.json");
/// Made for the tests: no reply seen had links like it.
const WITH_LINKS: &str = include_str!("fixtures/youtube/with-links.json");

fn url(s: &str) -> Url {
    Url::parse(s).expect("url")
}

/// A watch page with this player data, on the path the extractor asks.
fn watch_page(id: &str, player_data: &str) -> Page {
    let html = format!(
        "<!DOCTYPE html><html><body><script>var ytInitialPlayerResponse = {};</script>\
         <div id=\"player\"></div></body></html>",
        player_data.trim()
    );
    Page::new(&format!("/watch?v={id}"), "text/html; charset=utf-8", html)
}

/// A context whose watch pages come from `base`.
fn cx(base: &str, more: &[(&str, &str)]) -> ExtractCx {
    let mut patches = PatchSet::new();
    patches.set("youtube", "watch_url", format!("{base}/watch").into());
    for (name, value) in more {
        patches.set("youtube", name, (*value).into());
    }
    ExtractCx::new(net(None)).with_patches(Arc::new(patches))
}

/// A context as the product has it, except that every request, whatever its
/// address, ends up at `proxy`. Nothing reaches the site.
fn cx_behind(proxy: &str) -> ExtractCx {
    ExtractCx::new(net(Some(url(proxy))))
}

fn net(proxy: Option<Url>) -> Net {
    // One try: the rate-limit answer is not waited out.
    let config = NetConfig {
        proxy,
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    Net::new(&config).expect("net")
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    allmedia_extractors::registry()
        .extract(cx, &url(link))
        .await
}

#[test]
fn every_link_form_is_this_extractors() {
    let registry = allmedia_extractors::registry();
    let site = |link: &str| registry.find(&url(link)).map(|e| e.id());
    for link in [
        // One video.
        "https://www.youtube.com/watch?v=jNQXAC9IVRw",
        "https://youtube.com/watch?v=jNQXAC9IVRw",
        "https://m.youtube.com/watch?v=jNQXAC9IVRw",
        "https://music.youtube.com/watch?v=jNQXAC9IVRw",
        "https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL0123456789",
        "https://youtu.be/jNQXAC9IVRw",
        "https://www.youtube.com/shorts/jNQXAC9IVRw",
        "https://www.youtube.com/embed/jNQXAC9IVRw",
        "https://www.youtube.com/live/jNQXAC9IVRw",
        "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
        // Lists: claimed, to be answered in the site's name.
        "https://www.youtube.com/playlist?list=PL0123456789",
        "https://www.youtube.com/channel/UC4QobU6STFB0P71PMvOGN5A",
        "https://www.youtube.com/@jawed",
        "https://www.youtube.com/c/jawed",
        "https://www.youtube.com/user/jawed",
        "https://www.youtube.com/results?search_query=zoo",
        "https://www.youtube.com/feed/trending",
        "https://www.youtube.com/%40jawed",
        "https://music.youtube.com/search?q=zoo",
    ] {
        assert_eq!(site(link), Some("youtube"), "{link}");
    }
    // Pages that are neither stay with the fallback.
    for link in [
        "https://www.youtube.com/about",
        "https://www.youtube.com/",
        "https://www.youtube.com/t/terms",
        "https://example.org/watch?v=jNQXAC9IVRw",
    ] {
        assert_eq!(site(link), Some("generic"), "{link}");
    }
}

#[tokio::test]
async fn lists_are_answered_without_a_request() {
    let server = serve_pages_logged(vec![]).await;
    let cx = cx_behind(&server.base);
    for link in [
        "https://www.youtube.com/playlist?list=PL0123456789",
        "https://www.youtube.com/watch?list=PL0123456789",
        "https://www.youtube.com/embed/videoseries?list=PL0123456789",
        "https://www.youtube.com/channel/UC4QobU6STFB0P71PMvOGN5A",
        "https://www.youtube.com/c/jawed",
        "https://www.youtube.com/user/jawed",
        "https://www.youtube.com/@jawed/videos",
        "https://www.youtube.com/results?search_query=zoo",
        "https://www.youtube.com/feed/subscriptions",
        "https://www.youtube.com/%40jawed/videos",
        "https://music.youtube.com/search?q=zoo",
    ] {
        let err = extract(&cx, link).await.expect_err("list");
        assert!(
            matches!(
                err,
                ExtractError::NotSupported("YouTube playlists and channels")
            ),
            "{link}: {err}"
        );
        assert_eq!(
            err.to_string(),
            "YouTube playlists and channels aren't supported yet"
        );
    }
    assert!(server.request_log.lock().expect("log").is_empty());
}

#[tokio::test]
async fn nothing_but_the_site_itself_is_asked_and_once() {
    // The proxy refuses to open a connection, so this ends at the first
    // request, and shows whose server it was for.
    let server = serve_pages_logged(vec![]).await;
    let cx = cx_behind(&server.base);
    let links = [
        "https://www.youtube.com/watch?v=jNQXAC9IVRw",
        "https://youtu.be/jNQXAC9IVRw",
        "https://m.youtube.com/shorts/jNQXAC9IVRw",
        "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
        "http://www.youtube.com/live/jNQXAC9IVRw",
    ];
    for link in links {
        let err = extract(&cx, link).await.expect_err("no connection");
        assert!(matches!(err, ExtractError::Net(_)), "{link}: {err}");
    }
    let log = server.request_log.lock().expect("log");
    let asked: Vec<(&str, &str)> = log
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(asked, [("CONNECT", "www.youtube.com:443"); 5]);
}

#[tokio::test]
async fn a_video_as_the_site_answers_today() {
    // The site hands out a cookie with each page. It is not kept.
    let page = Page::new("/watch?v=jNQXAC9IVRw", "text/html; charset=utf-8", PAGE)
        .with_header("Set-Cookie", "given=1; Path=/");
    let server = serve_pages_logged(vec![
        page,
        watch_page("BGQWPY4IigY", SHORT),
        watch_page("0e3GPea1Tyg", DUBBED),
    ])
    .await;
    let cx = cx(&server.base, &[]);

    // Every form of the link asks the same page, and none of its encodings
    // has a link: the answer names the site, not another address.
    for link in [
        "https://www.youtube.com/watch?v=jNQXAC9IVRw",
        "https://youtu.be/jNQXAC9IVRw?t=2",
        "https://www.youtube.com/embed/jNQXAC9IVRw",
        "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
        "https://www.youtube.com/live/jNQXAC9IVRw",
        "https://music.youtube.com/watch?v=jNQXAC9IVRw&list=PL0123456789",
        "https://www.youtube.com/shorts/BGQWPY4IigY",
        "https://www.youtube.com/watch?v=0e3GPea1Tyg",
    ] {
        let err = extract(&cx, link).await.expect_err("no links");
        assert!(
            matches!(err, ExtractError::NotSupported("YouTube videos")),
            "{link}: {err}"
        );
        assert_eq!(err.to_string(), "YouTube videos aren't supported yet");
    }
    let asked = server.requests_to("/watch?v=jNQXAC9IVRw");
    assert_eq!(asked.len(), 6);
    for request in &asked {
        assert_eq!(request.method, "GET");
        assert!(request.body.is_empty());
        assert_eq!(request.header("Accept-Language"), Some("en"));
        assert_eq!(request.header("Cookie"), None);
    }
    assert_eq!(server.request_log.lock().expect("log").len(), 8);
}

#[tokio::test]
async fn refusals_become_their_errors() {
    let base = serve_pages(vec![
        watch_page("aaaaaaaaaa1", AGE),
        watch_page("aaaaaaaaaa2", SIGN_IN_CHECK),
        watch_page("aaaaaaaaaa3", PRIVATE),
        watch_page("aaaaaaaaaa4", GONE),
        watch_page("aaaaaaaaaa5", COUNTRY),
        watch_page("aaaaaaaaaa6", REMOVED),
        watch_page("aaaaaaaaaa7", LIVE_ENDED),
        watch_page("aaaaaaaaaa8", LIVE),
        watch_page("aaaaaaaaaa9", PROTECTED),
        Page::new("/watch?v=bbbbbbbbbb1", "text/html", "slow down").with_status(429),
        Page::new("/watch?v=bbbbbbbbbb2", "text/html", "<html>no data</html>"),
    ])
    .await;
    let cx = cx(&base, &[]);
    let refused = async |id: &str| {
        let link = format!("https://www.youtube.com/watch?v={id}");
        extract(&cx, &link).await.expect_err("refusal")
    };

    assert!(matches!(
        refused("aaaaaaaaaa1").await,
        ExtractError::LoginRequired
    ));
    // A public video, which a login would not open.
    let bot_check = refused("aaaaaaaaaa2").await;
    assert!(matches!(bot_check, ExtractError::Refused(_)), "{bot_check}");
    assert_eq!(
        bot_check.to_string(),
        "the site refused: YouTube refused this request. Downloads from YouTube don't work yet"
    );
    assert!(matches!(
        refused("aaaaaaaaaa3").await,
        ExtractError::NotFound
    ));
    assert!(matches!(
        refused("aaaaaaaaaa4").await,
        ExtractError::NotFound
    ));
    assert!(matches!(
        refused("aaaaaaaaaa5").await,
        ExtractError::GeoBlocked
    ));
    let removed = refused("aaaaaaaaaa6").await;
    assert!(
        removed
            .to_string()
            .starts_with("the site refused: This video has been removed for"),
        "{removed}"
    );
    assert!(matches!(
        refused("aaaaaaaaaa7").await,
        ExtractError::Refused(why) if why == "This live stream recording is not available"
    ));
    assert!(matches!(
        refused("aaaaaaaaaa8").await,
        ExtractError::NotSupported("YouTube live streams")
    ));
    assert!(matches!(refused("aaaaaaaaaa9").await, ExtractError::Drm));
    assert!(matches!(
        refused("bbbbbbbbbb1").await,
        ExtractError::RateLimited
    ));
    let no_data = refused("bbbbbbbbbb2").await;
    assert!(
        matches!(
            no_data,
            ExtractError::Parse {
                extractor: "youtube",
                ..
            }
        ),
        "{no_data}"
    );
    assert!(no_data.to_string().contains("no player data"), "{no_data}");
    // A page that isn't there is the network failure it is.
    assert_eq!(refused("bbbbbbbbbb3").await.http_status(), Some(404));
}

#[tokio::test]
async fn a_reply_with_links_gives_formats() {
    let base = serve_pages(vec![watch_page("jNQXAC9IVRw", WITH_LINKS)]).await;
    let cx = cx(&base, &[]);
    let Ok(Extraction::Media(info)) = extract(&cx, "https://youtu.be/jNQXAC9IVRw").await else {
        panic!("expected media");
    };
    assert_eq!(info.extractor, "youtube");
    assert_eq!(info.id, "jNQXAC9IVRw");
    assert_eq!(info.title, "Me at the zoo");
    assert_eq!(
        info.webpage_url.as_str(),
        "https://www.youtube.com/watch?v=jNQXAC9IVRw"
    );
    assert_eq!(
        info.uploader.as_ref().map(|u| u.name.as_str()),
        Some("jawed")
    );
    assert_eq!(info.duration_ms, Some(19_000));
    assert_eq!(info.timestamp, Some(1_114_313_512));
    assert_eq!(info.thumbnails.len(), 5);
    assert!(!info.is_live && !info.drm);

    let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    for (i, id) in ids.iter().enumerate() {
        assert!(!ids[..i].contains(id), "{id} twice");
    }
    let kinds = |kind: FormatKind| {
        info.formats
            .iter()
            .filter(|f| f.kind == kind && f.protocol == Protocol::Http)
            .count()
    };
    assert_eq!(kinds(FormatKind::Muxed), 1);
    assert_eq!(kinds(FormatKind::VideoOnly), 3);
    assert_eq!(kinds(FormatKind::AudioOnly), 8);
    for format in info.formats.iter().filter(|f| f.protocol == Protocol::Http) {
        assert!(
            format.filesize.is_some_and(|size| size > 0),
            "{}",
            format.id
        );
        assert_eq!(format.vcodec.is_some(), format.kind.has_video());
        assert_eq!(format.acodec.is_some(), format.kind.has_audio());
        assert!(format.tbr_kbps.is_some(), "{}", format.id);
    }
    let languages: Vec<(&str, &str)> = info
        .formats
        .iter()
        .filter_map(|f| Some((f.id.as_str(), f.language.as_deref()?)))
        .collect();
    assert_eq!(languages, [("139-es.3", "es"), ("139-en-US.4", "en-US")]);
    // These need the site's player code, or have no link at all.
    for left_out in ["242", "250", "250-drc", "278", "395", "dash"] {
        assert!(!ids.contains(&left_out), "{left_out}");
    }

    // What downloads today: the file that already has sound.
    let pick = |selector: &str| {
        let selector = Selector::parse(selector).expect("selector");
        match selector.select(&info.formats, info.duration_ms) {
            Some(Selection::Single(format)) => format.id.clone(),
            other => panic!("expected one format: {other:?}"),
        }
    };
    assert_eq!(pick("b/ba"), "18");
    assert_eq!(pick("ba"), "140");
    assert_eq!(pick("bv"), "133");
    for id in &ids {
        assert_eq!(&pick(id), id);
    }
}

#[tokio::test]
async fn patches_change_the_request_and_the_reading() {
    // The same data under another name, on another path.
    let moved = PAGE.replace("ytInitialPlayerResponse", "ytNewName");
    let server = serve_pages_logged(vec![
        Page::new("/watch?v=jNQXAC9IVRw", "text/html", PAGE),
        Page::new("/v2/watch?v=jNQXAC9IVRw", "text/html", moved),
    ])
    .await;
    let link = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
    let no_links = |err: &ExtractError| matches!(err, ExtractError::NotSupported("YouTube videos"));

    let plain = cx(&server.base, &[]);
    let err = extract(&plain, link).await.expect_err("no links");
    assert!(no_links(&err), "{err}");

    // The new name is not found until the patch says so.
    let moved_url = format!("{}/v2/watch", server.base);
    let path_only = cx(&server.base, &[("watch_url", &moved_url)]);
    let err = extract(&path_only, link).await.expect_err("no data");
    assert!(matches!(err, ExtractError::Parse { .. }), "{err}");

    let patched = cx(
        &server.base,
        &[
            ("watch_url", &moved_url),
            ("player_marker", "ytNewName"),
            ("language", "en-GB"),
        ],
    );
    let err = extract(&patched, link).await.expect_err("no links");
    assert!(no_links(&err), "{err}");

    let first = &server.requests_to("/watch?v=jNQXAC9IVRw")[0];
    assert_eq!(first.header("Accept-Language"), Some("en"));
    let asked = server.requests_to("/v2/watch?v=jNQXAC9IVRw");
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1].header("Accept-Language"), Some("en-GB"));
}

/// Real replies hold signed links, addresses and ids of whoever asked. What
/// is kept of them here must not.
#[test]
fn fixtures_are_small_and_name_nobody() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/youtube");
    let mut seen = 0;
    for entry in std::fs::read_dir(folder).expect("folder") {
        let path = entry.expect("entry").path();
        let text = std::fs::read_to_string(&path).expect("text");
        assert!(text.len() <= 40_000, "{path:?}: {} bytes", text.len());
        if let Err(found) = names_nobody(&text) {
            panic!("{path:?}: {found}");
        }
        seen += 1;
    }
    assert_eq!(seen, 14);
}

/// Checks a fixture as it is written, and again for every time it can be
/// percent-decoded: a link inside a link is escaped, and so is what it says
/// about who asked. `Err` with what should not be there.
fn names_nobody(text: &str) -> Result<(), String> {
    for (at, name) in text.match_indices("signatureCipher\": \"") {
        let signed = to_quote(text, at + name.len());
        if !signed.starts_with("s=placeholder&sp=sig&url=")
            || !signed.contains("%2F%2Fmedia.example%2F")
        {
            return Err(format!("a signed link: {signed}"));
        }
    }
    let mut layer = text.to_owned();
    loop {
        links_are_harmless(&layer)?;
        no_address(&layer)?;
        no_visitor(&layer)?;
        let decoded = percent_decode(&layer);
        if decoded == layer {
            return Ok(());
        }
        layer = decoded;
    }
}

/// From `at` to the end of the string.
fn to_quote(text: &str, at: usize) -> &str {
    text[at..].split('"').next().unwrap_or_default()
}

fn links_are_harmless(text: &str) -> Result<(), String> {
    let links = ["http://", "https://"].map(|scheme| text.match_indices(scheme));
    for (at, _) in links.into_iter().flatten() {
        let written = to_quote(text, at);
        let link = Url::parse(written).map_err(|e| format!("{e}: {written}"))?;
        let host = link.host_str().unwrap_or_default();
        if !["media.example", "i.ytimg.com", "www.youtube.com"].contains(&host) {
            return Err(format!("a link to {host}: {link}"));
        }
        for (parameter, value) in link.query_pairs() {
            let harmless = match &*parameter {
                "itag" | "track" | "crop" => value.len() < 10,
                "n" => value == "placeholder",
                _ => false,
            };
            if !harmless {
                return Err(format!("{parameter} in {link}"));
            }
        }
    }
    Ok(())
}

/// No IP address, of either kind, with or without a port.
fn no_address(text: &str) -> Result<(), String> {
    let is_address = |s: &str| s.parse::<std::net::IpAddr>().is_ok();
    for number in text.split(|c: char| !c.is_ascii_hexdigit() && c != '.' && c != ':') {
        let number = number.trim_matches(['.', ':']);
        if is_address(number) || number.split(':').any(is_address) {
            return Err(format!("an address: {number}"));
        }
    }
    Ok(())
}

/// Not the id the site gives a visitor: neither a field for it, whatever is in
/// it, nor anything that looks like one. Those are long, mix small and capital
/// letters, and have digits or end on `=`. A channel's id is like that too, but
/// has 24 characters.
fn no_visitor(text: &str) -> Result<(), String> {
    let letters = text.to_ascii_lowercase().replace(['_', '-'], "");
    for name in ["visitordata", "visitorid", "visitorinfo"] {
        if letters.contains(name) {
            return Err(format!("a field for the visitor: {name}"));
        }
    }
    let words = text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '='));
    for word in words.filter(|w| w.len() > 24) {
        let has = |kind: fn(&u8) -> bool| word.as_bytes().iter().any(kind);
        if has(u8::is_ascii_uppercase)
            && has(u8::is_ascii_lowercase)
            && (has(u8::is_ascii_digit) || word.ends_with('='))
        {
            return Err(format!("an id or a key: {word}"));
        }
    }
    Ok(())
}

/// The guard itself. Everything planted here is invented; the addresses are
/// from the ranges for documentation.
#[test]
fn a_fixture_that_names_someone_is_caught() {
    let title = "\"title\": \"Me at the zoo\"";
    assert!(WITH_LINKS.contains(title));
    let plant = |what: &str| {
        let text = WITH_LINKS.replacen(title, &format!("{title}, {what}"), 1);
        names_nobody(&text)
    };
    // As it is, and with what a fixture may hold.
    for fine in [
        "\"a\": 1",
        "\"channelId\": \"UC4QobU6STFB0P71PMvOGN5A\"",
        "\"codecs\": \"av01.0.08M.08\"",
        "\"at\": \"2005-04-23T20:31:52-07:00\"",
        "\"url\": \"https://media.example/a%2520b?itag=18\"",
        "\"sale\": \"100% off\"",
    ] {
        assert_eq!(plant(fine), Ok(()), "{fine}");
    }

    for (planted, found) in [
        // The visitor's id: its field, also empty; its name in other places;
        // the id alone, escaped or not.
        (
            "\"visitorData\": \"CgtBQkNERUZHSElKSyiAgICABg%3D%3D\"",
            "a field for the visitor",
        ),
        ("\"visitorData\": \"\"", "a field for the visitor"),
        ("\"VISITOR_DATA\": \"abc\"", "a field for the visitor"),
        ("\"X-Goog-Visitor-Id\": \"abc\"", "a field for the visitor"),
        ("\"a\": \"visitor%44ata%3Dabc\"", "a field for the visitor"),
        (
            "\"a\": \"CgtBQkNERUZHSElKSyiAgICABg%3D%3D\"",
            "an id or a key",
        ),
        ("\"a\": \"CgtBQkNERUZHSElKSyiAgICABg==\"", "an id or a key"),
        ("\"a\": \"CgtBYjNkRWY2aElqOSiV5bTKBg\"", "an id or a key"),
        // Addresses, plain, escaped, escaped twice, with a port.
        ("\"a\": \"203.0.113.7\"", "an address: 203.0.113.7"),
        ("\"a\": \"203%2E0%2E113%2E7\"", "an address: 203.0.113.7"),
        (
            "\"a\": \"ip=203%2e0%2e113%2e7&b\"",
            "an address: 203.0.113.7",
        ),
        (
            "\"a\": \"203%252E0%252E113%252E7\"",
            "an address: 203.0.113.7",
        ),
        ("\"a\": \"From 203.0.113.7.\"", "an address: 203.0.113.7"),
        ("\"a\": \"203.0.113.7:443\"", "an address: 203.0.113.7:443"),
        ("\"a\": \"2001:db8::7\"", "an address: 2001:db8::7"),
        ("\"a\": \"2001%3Adb8%3A%3A7\"", "an address: 2001:db8::7"),
        // Links to other places, or that say more than which file it is.
        ("\"a\": \"https://cdn.example/v\"", "a link to cdn.example"),
        (
            "\"a\": \"https%3A%2F%2Fcdn.example%2Fv\"",
            "a link to cdn.example",
        ),
        ("\"a\": \"https://media.example/v?ei=abc\"", "ei in https:"),
        ("\"a\": \"https://media.example/v?n=abc\"", "n in https:"),
        (
            "\"signatureCipher\": \"s=abc&sp=sig&url=https%3A%2F%2Fmedia.example%2Fv\"",
            "a signed link",
        ),
    ] {
        let got = plant(planted).expect_err(planted);
        assert!(got.starts_with(found), "{planted}: {got}");
    }
}
