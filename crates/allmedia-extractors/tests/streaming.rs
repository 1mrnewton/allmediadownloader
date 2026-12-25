//! Links to film and TV streaming services: answered without a request.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extractor, PatchSet, Url};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages_logged};

/// One link of every listed service, as the services write them.
const LINKS: &[&str] = &[
    "https://www.netflix.com/title/80057281",
    "https://www.disneyplus.com/browse/entity-1",
    "https://www.primevideo.com/detail/0ABCDEF",
    "https://play.hbomax.com/show/1",
    "https://play.max.com/show/1",
    "https://tv.apple.com/us/show/a-show/umc.cmc.1",
    "https://www.paramountplus.com/shows/a-show/",
    "https://www.discoveryplus.com/show/a-show",
    "https://www.crunchyroll.com/watch/ABC123/an-episode",
    "https://mubi.com/films/a-film",
    "https://www.britbox.com/us/show/a_show_1",
    "https://www.viki.com/tv/1c-a-show",
    "https://www.rakuten.tv/uk/movies/a-film",
    "https://www.dazn.com/en-GB/home",
    "https://www.hulu.com/series/a-show-1",
    "https://www.peacocktv.com/watch/asset/tv/a-show/1",
    "https://www.starz.com/us/en/series/a-show/1",
    "https://www.mgmplus.com/series/a-show",
    "https://www.amcplus.com/shows/a-show--1",
    "https://www.shudder.com/movies/a-film--1",
    "https://www.hidive.com/season/1",
    "https://www.philo.com/player/show/1",
    "https://watch.sling.com/1/asset/1/watch",
    "https://www.fubo.tv/welcome/series/1/a-show",
    "https://www.crave.ca/en/series/a-show-1",
    "https://globoplay.globo.com/v/1234567/",
    "https://www.nowtv.com/watch/a-show/1",
    "https://www.nowtv.it/watch/home/asset/a-show/1",
    "https://www.skyshowtime.com/stream/tv/a-show",
    "https://viaplay.com/series/a-show",
    "https://www.canalplus.com/series/a-show/h/1_40099",
    "https://www.joyn.de/serien/a-show",
    "https://www.videoland.com/series/1/a-show",
    "https://www.mediasetinfinity.es/a-show/",
    "https://shahid.mbc.net/en/series/a-show/series-1",
    "https://osnplus.com/en-ae/watch/series/a-show-1",
    "https://www.hotstar.com/in/shows/a-show/1",
    "https://www.sonyliv.com/shows/a-show-1",
    "https://www.zee5.com/movies/details/a-film/0-0-1",
    "https://www.aha.video/movie/a-film",
    "https://www.hulu.jp/a-show",
    "https://video.unext.jp/title/SID0000001",
    "https://fod.fujitv.co.jp/title/0001/",
    "https://www.tving.com/contents/P000000001",
    "https://www.wavve.com/player/vod?programid=1",
    "https://watcha.com/contents/abc",
    "https://www.stan.com.au/watch/a-show",
    "https://binge.com.au/shows/show-a-show!1",
];

#[tokio::test]
async fn services_answer_drm_and_get_no_request() {
    // Every request of this client would end up at the counting server.
    let server = serve_pages_logged(vec![]).await;
    let config = NetConfig {
        proxy: Some(Url::parse(&server.base).expect("url")),
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));
    let registry = allmedia_extractors::registry();
    for link in LINKS {
        let url = Url::parse(link).expect("url");
        let found = registry.find(&url).map(Extractor::id);
        assert_eq!(found, Some("streaming"), "{link}");
        let got = registry.extract(&cx, &url).await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{link}: {got:?}");
    }
    assert!(server.request_log.lock().expect("log").is_empty());
}

#[test]
fn other_sites_are_not_claimed() {
    let registry = allmedia_extractors::registry();
    for link in [
        "https://www.youtube.com/watch?v=abc",
        "https://vimeo.com/1",
        "https://www.apple.com/newsroom/",
        "https://www.amazon.com/dp/B000000000",
        "https://g1.globo.com/a-news-clip",
        "https://www.mbc.net/",
        "https://notnetflix.com/title/1",
        "https://netflix.com.example/title/1",
    ] {
        let url = Url::parse(link).expect("url");
        let found = registry.find(&url).map(Extractor::id);
        assert_ne!(found, Some("streaming"), "{link}");
    }
}

#[tokio::test]
async fn a_patch_adds_a_service() {
    let page = r#"<video src="/trailer.mp4"></video>"#;
    let server = serve_pages_logged(vec![Page::new("/title/1", "text/html", page)]).await;
    let url = Url::parse(&format!("{}/title/1", server.base)).expect("url");
    let registry = allmedia_extractors::registry();
    let extract = async |patches: &str| {
        let patches = PatchSet::from_json(patches).expect("json");
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
            .with_patches(Arc::new(patches));
        registry.extract(&cx, &url).await
    };

    let got = extract(r#"{"streaming": {"domains": [7, "", "127.0.0.1"]}}"#).await;
    assert!(matches!(got, Err(ExtractError::Drm)), "{got:?}");
    assert!(server.request_log.lock().expect("log").is_empty());

    // Another domain, or a value of the wrong kind, changes nothing.
    for patches in [
        r#"{"streaming": {"domains": ["service.example"]}}"#,
        r#"{"streaming": {"domains": "127.0.0.1"}}"#,
    ] {
        assert!(extract(patches).await.is_ok(), "{patches}");
    }
}
