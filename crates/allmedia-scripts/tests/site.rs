//! The script of the README reads a made-up site from a local server, side by
//! side with an extractor in Rust.

#![allow(clippy::unwrap_used, unreachable_pub)]

mod support;

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url,
    types::Author,
    util::{new_format, new_media},
};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};
use serde::Deserialize;
use serde_json::json;
use support::{cx, is_built_in, registry, url};

/// The first block of JavaScript in the README.
fn readme_script() -> &'static str {
    let readme = include_str!("../README.md");
    let (_, rest) = readme.split_once("```js\n").unwrap();
    rest.split_once("```").unwrap().0
}

/// The site, in which `42` is a video, `43` a protected one and `44` a page of
/// another make.
async fn site() -> PageServer {
    let page = |id: u32| {
        let html = format!("<div class=player data-video=\"{id}\" data-key=\"k3y\"></div>");
        Page::new(&format!("/watch/{id}"), "text/html", html)
    };
    let stream = |width: u32, height: u32, kbps: u32| {
        let src = format!("https://cdn.example/42/{height}.mp4?sig=abc");
        json!({"src": src, "width": width, "height": height, "kbps": kbps})
    };
    let video = json!({
        "title": "A walk in Accra", "by": "Ama", "seconds": 90,
        "streams": [stream(640, 360, 500), stream(1280, 720, 2000), stream(1920, 1080, 4500)],
    });
    serve_pages_logged(vec![
        page(42),
        Page::new("/watch/44", "text/html", "<p>all new</p>"),
        Page::new("/api/streams", "application/json", video.to_string()),
    ])
    .await
}

/// What the script does, as a built-in extractor would.
struct InRust;

#[derive(Deserialize)]
struct Video {
    title: String,
    by: String,
    seconds: u64,
    streams: Vec<Stream>,
}

#[derive(Deserialize)]
struct Stream {
    src: Url,
    width: u32,
    height: u32,
    kbps: u32,
}

impl Extractor for InRust {
    fn id(&self) -> &'static str {
        "site"
    }

    fn matches(&self, _: &Url) -> bool {
        true
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let (_, page) = cx.get_text(url, &[]).await?;
            let after = |mark: &str| {
                let (_, rest) = page.split_once(mark)?;
                Some(rest.split_once('"')?.0.to_owned())
            };
            let changed = || ExtractError::parse("site", "no player on the page");
            let id = after("data-video=\"").ok_or_else(changed)?;
            let key = after("data-key=\"").ok_or_else(changed)?;
            let api = url.join("/api/streams").unwrap();
            let body = json!({"video": id});
            let headers = [("X-Key", key.as_str())];
            let video: Video = cx.post_json("site", &api, &headers, &body).await?;

            let formats = video.streams.into_iter().map(|stream| {
                let mut format = new_format(format!("{}p", stream.height), stream.src, "mp4");
                format.width = Some(stream.width);
                format.height = Some(stream.height);
                format.tbr_kbps = Some(stream.kbps);
                format
            });
            let mut info = new_media("site", id, video.title, url.clone(), formats.collect());
            info.duration_ms = Some(video.seconds * 1000);
            info.uploader = Some(Author {
                name: video.by,
                id: None,
                url: None,
            });
            Ok(Extraction::Media(Box::new(info)))
        })
    }
}

#[tokio::test]
async fn the_script_of_the_readme_gives_what_an_extractor_in_rust_gives() {
    let site = site().await;
    let link = url(&format!("{}/watch/42", site.base));
    let scripted = registry(readme_script()).extract(&cx(), &link).await;

    let Ok(Extraction::Media(media)) = scripted else {
        panic!("{scripted:?}");
    };
    assert_eq!(media.title, "A walk in Accra");
    let heights: Vec<_> = media.formats.iter().map(|f| f.height.unwrap()).collect();
    assert_eq!(heights, [360, 720, 1080]);

    let asked: Vec<_> = site.request_log.lock().unwrap().clone();
    let lines: Vec<_> = asked.iter().map(|r| (&*r.method, &*r.path)).collect();
    assert_eq!(lines, [("GET", "/watch/42"), ("POST", "/api/streams")]);
    assert_eq!(asked[1].header("x-key"), Some("k3y"));
    assert_eq!(asked[1].body, br#"{"video":"42"}"#);

    let in_rust = InRust.extract(&cx(), &link).await.unwrap();
    assert_eq!(Extraction::Media(media), in_rust);
}

#[tokio::test]
async fn a_script_that_does_not_know_the_page_leaves_it_to_the_built_in_extractor() {
    let site = site().await;
    let registry = registry(readme_script());
    let link = url(&format!("{}/watch/44", site.base));
    assert!(is_built_in(&registry.extract(&cx(), &link).await));
    // A video that is gone is an answer, and nobody else is asked.
    let link = url(&format!("{}/watch/1", site.base));
    let gone = registry.extract(&cx(), &link).await;
    assert!(matches!(gone, Err(ExtractError::NotFound)), "{gone:?}");
}
