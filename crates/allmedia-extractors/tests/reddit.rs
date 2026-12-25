//! The Reddit extractor through the registry, over local HTTP.

use std::{sync::Arc, time::Duration};

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::MediaInfo};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages, serve_pages_logged};

const EMBED: &str = include_str!("fixtures/reddit-embed-video.html");
const CROSSPOST: &str = include_str!("fixtures/reddit-embed-crosspost.html");
const GONE: &str = include_str!("fixtures/reddit-embed-gone.html");
const JSON: &str = include_str!("fixtures/reddit-video.json");

const LINK: &str = "https://www.reddit.com/r/aww/comments/1abc23/a_slug/";
const EMBED_PATH: &str = "/embed/r/aww/comments/1abc23/";
const JSON_PATH: &str = "/web/comments/1abc23/.json?raw_json=1";

const SHARE: &str = "http://www.reddit.com/r/aww/s/AbCdEf1234";
/// Where a share link leads: the post's own page.
const SHARED: &str = "http://www.reddit.com/r/aww/comments/1abc23/a_slug/?share_id=x";

fn config() -> NetConfig {
    NetConfig {
        retry: RetryPolicy {
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        },
        // Hangs an extractor that asks again while it holds on to a reply.
        max_connections_per_host: 1,
        ..NetConfig::default()
    }
}

/// Extracts `link` with the site's three hosts under these addresses.
async fn extract(link: &str, embed: &str, web: &str) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("reddit", "embed_base", format!("{embed}/embed").into());
    patches.set("reddit", "web_base", format!("{web}/web").into());
    patches.set("reddit", "video_base", format!("{embed}/video").into());
    let net = Net::new(&config()).expect("net");
    let cx = ExtractCx::new(net).with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &Url::parse(link).expect("url"))
        .await
}

/// Extracts [`SHARE`]. A share link is asked at its own address, so here the
/// server is the client's proxy and the paths of its pages are full links.
async fn extract_share(pages: Vec<Page>) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("reddit", "embed_base", "http://embed.reddit.com".into());
    patches.set("reddit", "web_base", "http://www.reddit.com".into());
    let config = NetConfig {
        proxy: Some(Url::parse(&serve_pages(pages).await).expect("url")),
        ..config()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &Url::parse(SHARE).expect("url"))
        .await
}

fn shared_embed() -> Page {
    let link = "http://embed.reddit.com/r/aww/comments/1abc23/";
    Page::new(link, "text/html", EMBED)
}

/// The same page, broken off: its body is a chunk that is announced longer
/// than what comes of it.
fn cut(mut page: Page) -> Page {
    page.body.splice(..0, *b"ffff\r\n");
    page.with_header("Transfer-Encoding", "chunked")
}

async fn from_pages(link: &str, pages: Vec<Page>) -> Result<Extraction, ExtractError> {
    let base = serve_pages(pages).await;
    extract(link, &base, &base).await
}

fn media(result: Result<Extraction, ExtractError>) -> MediaInfo {
    match result {
        Ok(Extraction::Media(info)) => *info,
        other => panic!("expected media: {other:?}"),
    }
}

fn ids(info: &MediaInfo) -> Vec<&str> {
    info.formats.iter().map(|f| f.id.as_str()).collect()
}

#[tokio::test]
async fn embed_page_is_asked_first() {
    let pages = vec![
        Page::new(EMBED_PATH, "text/html", EMBED),
        Page::new(JSON_PATH, "application/json", JSON),
    ];
    let info = media(from_pages(LINK, pages).await);
    assert_eq!(info.id, "1abc23");
    assert_eq!(
        ids(&info),
        ["hls", "dash", "mp4-480", "mp4-854", "mp4-1280"]
    );
}

/// The embed page of a crosspost only names the video, so what the original
/// post offers beyond its streams is missing, and the note says so.
#[tokio::test]
async fn crosspost_says_where_its_files_are() {
    let page = Page::new("/embed/r/otters/comments/1cross1/", "text/html", CROSSPOST);
    let link = "https://www.reddit.com/r/otters/comments/1cross1/look_at_this/";
    let info = media(from_pages(link, vec![page]).await);
    assert_eq!(info.id, "1cross1");
    assert_eq!(ids(&info), ["hls", "dash"]);
    for format in &info.formats {
        assert_eq!(
            format.note.as_deref(),
            Some("crosspost; the original post's link offers files with sound"),
            "{}",
            format.id
        );
    }
}

#[tokio::test]
async fn links_without_a_community() {
    let page = Page::new("/embed/r/reddit/comments/1abc23/", "text/html", EMBED);
    let info = media(from_pages("https://redd.it/1abc23", vec![page]).await);
    assert_eq!(info.id, "1abc23");
}

#[tokio::test]
async fn json_answers_where_the_embed_page_does_not() {
    let json = || Page::new(JSON_PATH, "application/json", JSON);
    let info = media(from_pages(LINK, vec![json()]).await);
    assert_eq!(ids(&info), ["fallback-1920", "hls", "dash"]);

    let pages = vec![Page::new(EMBED_PATH, "text/html", GONE), json()];
    assert_eq!(media(from_pages(LINK, pages).await).id, "1abc23");
}

#[tokio::test]
async fn missing_and_refused_posts() {
    assert!(matches!(
        from_pages(LINK, Vec::new()).await,
        Err(ExtractError::NotFound)
    ));

    // Answers 403 to everything asked here.
    let refusing = serve(ServerConfig::new(1)).await;
    assert!(matches!(
        extract(LINK, &refusing.base, &refusing.base).await,
        Err(ExtractError::LoginRequired)
    ));
    // With the JSON form refused, the embed page's word counts.
    let embed = serve_pages(vec![Page::new(EMBED_PATH, "text/html", GONE)]).await;
    assert!(matches!(
        extract(LINK, &embed, &refusing.base).await,
        Err(ExtractError::NotFound)
    ));
}

/// Reddit doesn't tell every network which post a video belongs to. The
/// streams are there without it, and their note says where the files are.
#[tokio::test]
async fn video_link_without_its_post() {
    let link = "https://v.redd.it/vid0example1";
    let blocked = "<p>You've been blocked by network security.</p>";
    let pages = vec![
        Page::new("/web/video/vid0example1", "text/html", blocked).with_status(403),
        Page::new(
            "/video/vid0example1/HLSPlaylist.m3u8",
            "application/x-mpegurl",
            "#EXTM3U\n",
        ),
    ];
    let info = media(from_pages(link, pages).await);
    assert_eq!(info.id, "vid0example1");
    assert_eq!(info.title, "Reddit video vid0example1");
    assert_eq!(info.webpage_url.as_str(), link);
    assert_eq!(ids(&info), ["hls", "dash"]);
    for format in &info.formats {
        assert_eq!(
            format.note.as_deref(),
            Some("the post's own link offers files with sound"),
            "{}",
            format.id
        );
    }

    assert!(matches!(
        from_pages(link, Vec::new()).await,
        Err(ExtractError::NotFound)
    ));

    // A plain 403 is the answer for a video that doesn't exist; the block page
    // says nothing about the video.
    let answer = async |body: &str| {
        let manifest = "/video/vid0example1/HLSPlaylist.m3u8";
        let page = Page::new(manifest, "text/html", body).with_status(403);
        from_pages(link, vec![page]).await
    };
    let got = answer("<Error><Code>AccessDenied</Code></Error>").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = answer(blocked).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("this network")),
        "{got:?}"
    );
}

/// Where Reddit says which post a video belongs to, both links to the video
/// offer the same files, also if the post's page itself is refused.
#[tokio::test]
async fn video_link_offers_the_files_of_its_post() {
    let direct = media(from_pages(LINK, vec![Page::new(EMBED_PATH, "text/html", EMBED)]).await);
    for status in [200, 403] {
        let post = "/web/r/aww/comments/1abc23/a_slug/?share=x";
        let pages = vec![
            Page::redirect("/web/video/vid0example1", post),
            Page::new(post, "text/html", "").with_status(status),
            Page::new(EMBED_PATH, "text/html", EMBED),
        ];
        let info = media(from_pages("https://v.redd.it/vid0example1", pages).await);
        assert_eq!(info.id, "1abc23");
        assert_eq!(ids(&info), ids(&direct));
        assert!(ids(&info).contains(&"mp4-1280"));
        // Nothing is missing, so there is nothing to say.
        assert!(info.formats.iter().all(|f| f.note.is_none()));
        let files = |info: &MediaInfo| -> Vec<Url> {
            let files = info.formats.iter().filter(|f| f.id.starts_with("mp4-"));
            files.map(|f| f.url.clone()).collect()
        };
        assert_eq!(files(&info), files(&direct));
    }
}

/// Only the address of the post's page is needed, not the page.
#[tokio::test]
async fn links_to_a_post_whose_page_breaks_off() {
    for status in [200, 403] {
        let post = "/web/r/aww/comments/1abc23/a_slug/?share=x";
        let pages = vec![
            Page::redirect("/web/video/vid0example1", post),
            cut(Page::new(post, "text/html", "<html>").with_status(status)),
            Page::new(EMBED_PATH, "text/html", EMBED),
        ];
        let info = media(from_pages("https://v.redd.it/vid0example1", pages).await);
        assert_eq!(info.id, "1abc23");

        let pages = vec![
            Page::redirect(SHARE, SHARED),
            cut(Page::new(SHARED, "text/html", "<html>").with_status(status)),
            shared_embed(),
        ];
        let info = media(extract_share(pages).await);
        assert_eq!(info.id, "1abc23");
        assert!(ids(&info).contains(&"mp4-1280"));
    }
}

/// A share link that leads nowhere says what Reddit answered, not always that
/// it takes signing in.
#[tokio::test]
async fn share_links_that_lead_nowhere() {
    let answer = async |status, body: &str| {
        let page = Page::new(SHARE, "text/html", body).with_status(status);
        let Err(error) = extract_share(vec![page]).await else {
            panic!("{status}: expected an error");
        };
        error
    };
    let blocked = "<p>You've been blocked by network security.</p>";
    for (status, body, words) in [
        (401, "", "without signing in"),
        (403, "", "without signing in"),
        (403, blocked, "from this network"),
        (200, "<html>", "which post this share link leads to"),
    ] {
        let got = answer(status, body).await;
        assert!(
            matches!(&got, ExtractError::Refused(why) if why.contains(words)),
            "{status}: {got:?}"
        );
    }
    assert!(matches!(answer(404, "").await, ExtractError::NotFound));
    assert!(matches!(answer(429, "").await, ExtractError::RateLimited));
    let got = answer(500, "").await;
    assert_eq!(got.http_status(), Some(500), "{got:?}");

    // An unknown code leads to the community, whose page may be refused.
    for status in [200, 403] {
        let front = "http://www.reddit.com/r/aww/";
        let pages = vec![
            Page::redirect(SHARE, front),
            Page::new(front, "text/html", blocked).with_status(status),
        ];
        let got = extract_share(pages).await;
        assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    }
}

/// A refusal counts whatever becomes of its body.
#[tokio::test]
async fn refusals_with_a_body_that_breaks_off() {
    let embed = |status| cut(Page::new(EMBED_PATH, "text/html", "<html>").with_status(status));

    let private = r#"{"reason":"private","message":"Forbidden","error":403}"#;
    let json = Page::new(JSON_PATH, "application/json", private).with_status(403);
    let got = from_pages(LINK, vec![embed(403), json]).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("private")),
        "{got:?}"
    );

    let json = cut(Page::new(JSON_PATH, "application/json", "{").with_status(403));
    let got = from_pages(LINK, vec![embed(403), json]).await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");

    let got = from_pages(LINK, vec![embed(429)]).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");
}

#[tokio::test]
async fn rate_limit_on_a_video_link_is_reported() {
    let page = Page::new("/web/video/vid0example1", "text/html", "")
        .with_status(429)
        .with_header("Retry-After", "0");
    assert!(matches!(
        from_pages("https://v.redd.it/vid0example1", vec![page]).await,
        Err(ExtractError::RateLimited)
    ));
}

#[tokio::test]
async fn listings_are_recognised_without_a_request() {
    // Every request of this client would arrive here, whatever its host.
    let proxy = serve_pages_logged(Vec::new()).await;
    let config = NetConfig {
        proxy: Some(Url::parse(&proxy.base).expect("url")),
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));
    for link in [
        "https://www.reddit.com/",
        "https://www.reddit.com/r/aww/",
        "https://old.reddit.com/r/aww/top/?t=all",
        "https://www.reddit.com/user/sample_user/submitted/",
    ] {
        let url = Url::parse(link).expect("url");
        let got = allmedia_extractors::registry().extract(&cx, &url).await;
        let Err(error @ ExtractError::NotSupported(_)) = got else {
            panic!("{link}: {got:?}");
        };
        assert_eq!(error.to_string(), "Reddit listings aren't supported yet");
    }
    assert!(proxy.request_log.lock().expect("log").is_empty());
}

/// The JSON form says why it refuses; the embed page only that it does.
#[tokio::test]
async fn refusals_with_a_reason() {
    let mut seen = Vec::new();
    for (reason, status, words) in [
        ("private", 403, "this community is private"),
        ("quarantined", 403, "this community is quarantined"),
        ("banned", 404, "Reddit has banned this community"),
    ] {
        let body = format!(r#"{{"reason":"{reason}","message":"No","error":{status}}}"#);
        let pages = vec![
            Page::new(EMBED_PATH, "text/html", GONE),
            Page::new(JSON_PATH, "application/json", body).with_status(status),
        ];
        let got = from_pages(LINK, pages).await;
        let Err(ExtractError::Refused(why)) = got else {
            panic!("{reason}: {got:?}");
        };
        assert!(why.starts_with(words), "{reason}: {why}");
        assert!(!seen.contains(&why), "{reason} reads like another: {why}");
        seen.push(why);
    }
}
