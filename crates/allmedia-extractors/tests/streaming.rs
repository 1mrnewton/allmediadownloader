//! Links to paid streaming services: answered without a request.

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

/// Songs, albums, lists and artists, as the music services write them.
const MUSIC: &[&str] = &[
    // Spotify, also in a language, in its player for other sites, and with
    // the user a list belonged to.
    "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc",
    "https://open.spotify.com/album/6eUW0wxWtzkFdaEFsTJto6",
    "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
    "https://open.spotify.com/artist/0gxyHStUsqpMadRV0Di1Qt",
    "https://open.spotify.com/intl-de/track/4uLU6hMCjMI75M1A2tKUQC",
    "https://open.spotify.com/intl-pt/album/6eUW0wxWtzkFdaEFsTJto6",
    "https://open.spotify.com/embed/track/4uLU6hMCjMI75M1A2tKUQC",
    "https://open.spotify.com/user/spotify/playlist/37i9dQZF1DXcBWIGoYBM5M",
    "https://play.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC",
    // Apple Music, by country and without one.
    "https://music.apple.com/us/song/a-song/1559885421",
    "https://music.apple.com/us/album/a-song/1559885420?i=1559885421",
    "https://music.apple.com/gb/album/an-album/1559885420",
    "https://music.apple.com/gh/playlist/a-list/pl.f4d106fed2bd41149aaacabb233eb5eb",
    "https://music.apple.com/jp/artist/a-singer/669771",
    "https://music.apple.com/album/1559885420",
    "https://embed.music.apple.com/us/album/an-album/1559885420",
    "https://geo.music.apple.com/us/album/an-album/1559885420",
    // TIDAL.
    "https://tidal.com/track/77640617",
    "https://tidal.com/browse/track/77640617",
    "https://tidal.com/browse/album/77640615?u",
    "https://tidal.com/playlist/36ea71a8-445e-41a4-82ab-6628c581535d",
    "https://tidal.com/mix/00dd6a2e0ff0ec2c6b3a2e5a6b2f1c",
    "https://tidal.com/browse/artist/7804",
    "https://www.tidal.com/album/77640615",
    "https://listen.tidal.com/album/77640615/track/77640617",
    // Deezer, by country or language and without one.
    "https://www.deezer.com/track/3135556",
    "https://www.deezer.com/us/track/3135556",
    "https://www.deezer.com/fr/album/302127",
    "https://www.deezer.com/en/playlist/908622995",
    "https://www.deezer.com/de/artist/27",
    "http://deezer.com/track/3135556",
    // Amazon Music has a site for each country.
    "https://music.amazon.com/albums/B0013AQHVI",
    "https://music.amazon.com/albums/B0013AQHVI?trackAsin=B0013AMHT4",
    "https://music.amazon.co.uk/tracks/B0013AMHT4",
    "https://music.amazon.de/playlists/B07H8M7TQQ",
    "https://music.amazon.co.jp/artists/B000QJPYBG/a-singer",
    "https://music.amazon.com.br/user-playlists/abcdef0123456789",
    "https://music.amazon.in/albums/B0013AQHVI",
];

/// What the music services have besides songs, and the words for it.
const NOT_SONGS: &[(&str, &str)] = &[
    (
        "https://open.spotify.com/episode/7makk4oTQel546B0PZlDM5",
        "Spotify podcasts aren't supported yet",
    ),
    (
        "https://open.spotify.com/intl-de/show/5CfCWKI5pZ28U0uOzXkDHe",
        "Spotify podcasts aren't supported yet",
    ),
    (
        "https://open.spotify.com/embed/episode/7makk4oTQel546B0PZlDM5",
        "Spotify podcasts aren't supported yet",
    ),
    (
        "https://music.apple.com/us/music-video/a-song/299199411",
        "Apple Music videos aren't supported yet",
    ),
    (
        "https://tidal.com/browse/video/59727844",
        "TIDAL videos aren't supported yet",
    ),
    (
        "https://www.deezer.com/us/show/1235862",
        "Deezer podcasts aren't supported yet",
    ),
    (
        "https://www.deezer.com/episode/526673645",
        "Deezer podcasts aren't supported yet",
    ),
    (
        "https://music.amazon.com/podcasts/0a1b2c3d/a-show",
        "Amazon Music podcasts aren't supported yet",
    ),
    (
        "https://music.amazon.de/podcasts/0a1b2c3d/episodes/4e5f6a7b/an-episode",
        "Amazon Music podcasts aren't supported yet",
    ),
];

/// Prime Video, where it is a part of an Amazon shop.
const PRIME_VIDEO: &[&str] = &[
    "https://www.amazon.com/gp/video/detail/B07QQQ52B3",
    "https://www.amazon.com/gp/video/storefront",
    "https://www.amazon.com/gp/video",
    "https://www.amazon.com/Prime-Video/b?node=2676882011",
    "https://amazon.com/gp/video/detail/B07QQQ52B3/ref=atv_hm",
    "https://www.amazon.co.uk/gp/video/detail/B07QQQ52B3",
    "https://www.amazon.co.uk/Prime-Video/b/?node=3280626031",
    "https://www.amazon.de/gp/video/detail/B07QQQ52B3",
    "https://www.amazon.de/-/en/gp/video/storefront",
    "https://www.amazon.co.jp/gp/video/detail/B09X5HBYRS/",
    "https://www.amazon.co.jp/-/en/Prime-Video/b?node=2351649051",
    "https://www.amazon.com.au/gp/video/storefront",
    "https://www.amazon.in/gp/video/storefront",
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
    for link in [LINKS, MUSIC, PRIME_VIDEO].concat() {
        let url = Url::parse(link).expect("url");
        let found = registry.find(&url).map(Extractor::id);
        assert_eq!(found, Some("streaming"), "{link}");
        let got = registry.extract(&cx, &url).await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{link}: {got:?}");
    }
    for (link, words) in NOT_SONGS {
        let got = registry.extract(&cx, &Url::parse(link).expect("url")).await;
        let Err(error @ ExtractError::NotSupported(_)) = got else {
            panic!("{link}: {got:?}");
        };
        assert_eq!(error.to_string(), *words, "{link}");
    }
    assert!(server.request_log.lock().expect("log").is_empty());
}

/// The page of a song at an address that is not in the list. Its data gives a
/// clip of half a minute as the song.
#[tokio::test]
async fn a_page_of_apple_music_anywhere() {
    let page = include_str!("fixtures/apple-music-song.html");
    let server = serve_pages_logged(vec![Page::new("/saved", "text/html", page)]).await;
    let url = Url::parse(&format!("{}/saved", server.base)).expect("url");
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let got = allmedia_extractors::registry().extract(&cx, &url).await;
    assert!(matches!(got, Err(ExtractError::Drm)), "{got:?}");
    assert_eq!(server.requests_to("/saved").len(), 1);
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
        // Other pages of the music services.
        "https://open.spotify.com/",
        "https://open.spotify.com/search",
        "https://open.spotify.com/track/",
        "https://open.spotify.com/user/spotify",
        "https://support.spotify.com/us/article/web-player-help/",
        "https://developer.spotify.com/documentation/web-playback-sdk",
        "https://www.spotify.com/us/premium/",
        "https://music.apple.com/us/browse",
        "https://music.apple.com/us/album",
        "https://www.apple.com/apple-music/",
        "https://podcasts.apple.com/us/podcast/a-show/id1200361736",
        "https://support.apple.com/en-us/109328",
        "https://tidal.com/pricing",
        "https://support.tidal.com/hc/en-us/articles/1",
        "https://www.deezer.com/us/offers",
        "https://www.deezer.com/legal/cgu",
        "https://support.deezer.com/hc/en-gb/articles/1",
        "https://music.amazon.com/",
        "https://music.amazon.com/help",
        "https://music.youtube.com/watch?v=abc",
        // Hosts that only look like theirs.
        "https://open.spotify.com.example/track/1",
        "https://notopen.spotify.com/track/1",
        "https://open-spotify.com/track/1",
        "https://a.open.spotify.com/track/1",
        "https://spotify.com/track/1",
        "https://music.apple.com.example/us/album/a/1",
        "https://mymusic.apple.com/us/album/a/1",
        "https://nottidal.com/track/1",
        "https://tidal.com.example/track/1",
        "https://www.deezer.com.example/track/1",
        "https://notdeezer.com/track/1",
        "https://music.amazon.example/albums/B0013AQHVI",
        "https://music.amazon.com.example/albums/B0013AQHVI",
        "ftp://open.spotify.com/track/1",
        // Everything in Amazon's shops that is not Prime Video, films by the
        // address of a product among them.
        "https://www.amazon.com/",
        "https://www.amazon.com/A-Film/dp/B00FZPHWK8",
        "https://www.amazon.com/gp/product/B000000000",
        "https://www.amazon.com/gp/videos/1",
        "https://www.amazon.com/s?k=prime+video",
        "https://www.amazon.com/s/gp/video/1",
        "https://www.amazon.co.uk/dp/B000000000",
        "https://www.amazon.de/-/en/dp/B000000000",
        "https://www.amazon.co.jp/dp/B000000000",
        "https://notamazon.com/gp/video/detail/B07QQQ52B3",
        "https://www.amazon.com.example/gp/video/detail/B07QQQ52B3",
        "https://www.example.com/gp/video/detail/B07QQQ52B3",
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

    // One that is a part of a site, beside entries as they always were.
    let got = extract(r#"{"streaming": {"domains": ["a.example", "127.0.0.1/title"]}}"#).await;
    assert!(matches!(got, Err(ExtractError::Drm)), "{got:?}");
    assert!(server.request_log.lock().expect("log").is_empty());

    // Another domain or path, or a value of the wrong kind, changes nothing.
    for patches in [
        r#"{"streaming": {"domains": ["127.0.0.1/titles"]}}"#,
        r#"{"streaming": {"domains": ["service.example"]}}"#,
        r#"{"streaming": {"domains": "127.0.0.1"}}"#,
    ] {
        assert!(extract(patches).await.is_ok(), "{patches}");
    }
}
