//! Paid streaming services whose films, series and songs are DRM-protected.
//! They are never downloaded: a link to one is answered with "DRM-protected",
//! without asking the service anything. That goes for trailers and for the
//! short previews of songs too. See `docs/extractors/streaming.md`.
//!
//! There are three lists:
//!
//! - [`DOMAINS`]: services for films and series that sell or rent them, each
//!   with a whole host of its own.
//! - [`SHOPS`]: Prime Video, where it is a path on one of Amazon's shops.
//! - [`MUSIC`]: paid music services. Only their songs, albums, lists and
//!   artists are called protected. Podcasts and videos are "not supported
//!   yet", and their other pages are left alone.
//!
//! Left out on purpose:
//!
//! - ITVX on `itv.com` and Channel 4, whose sites also carry open news clips.
//! - Hosts that also serve open media: RTL+ in Germany (podcasts).
//! - Free services with many unprotected streams, such as Tubi and Pluto TV,
//!   and general video sites. The manifest check of the generic extractor
//!   finds what is protected there.
//! - Qobuz, whose own pages don't say that its streams are under DRM and
//!   whose shop sells files without it, and Napster, whose music service has
//!   ended.
//!
//! More services can be added without a new build, through the patch set:
//! `{"streaming": {"domains": ["service.example", "shop.example/video"]}}`.
//! Matching a link has no access to the patch set, so [`Generic`] answers for
//! those, in the same way and also before any request.
//!
//! [`Generic`]: allmedia_extract::Generic

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
};

/// The services' domains, each with its subdomains.
const DOMAINS: &[&str] = &[
    // Worldwide, or in many countries.
    "netflix.com",       // Netflix
    "disneyplus.com",    // Disney+
    "primevideo.com",    // Prime Video
    "hbomax.com",        // HBO Max
    "max.com",           // HBO Max, while it was called Max
    "tv.apple.com",      // Apple TV+; the rest of apple.com is not the service
    "paramountplus.com", // Paramount+
    "discoveryplus.com", // discovery+
    "crunchyroll.com",   // Crunchyroll, anime
    "mubi.com",          // MUBI, art-house films
    "britbox.com",       // BritBox, British series
    "viki.com",          // Rakuten Viki, Asian series
    "rakuten.tv",        // Rakuten TV, film rental in Europe
    "dazn.com",          // DAZN, sport
    // The Americas.
    "hulu.com",            // Hulu
    "peacocktv.com",       // Peacock
    "starz.com",           // Starz
    "mgmplus.com",         // MGM+
    "amcplus.com",         // AMC+
    "shudder.com",         // Shudder, horror films, from AMC
    "hidive.com",          // HIDIVE, anime, from AMC
    "philo.com",           // Philo, live TV
    "sling.com",           // Sling TV, live TV
    "fubo.tv",             // Fubo, live TV
    "crave.ca",            // Crave, Canada
    "globoplay.globo.com", // Globoplay, Brazil; the rest of globo.com is news
    // Europe.
    "nowtv.com",           // NOW, United Kingdom and Ireland, from Sky
    "nowtv.it",            // NOW, Italy
    "skyshowtime.com",     // SkyShowtime
    "viaplay.com",         // Viaplay, Nordic countries and the Netherlands
    "canalplus.com",       // Canal+, France
    "joyn.de",             // Joyn, Germany
    "videoland.com",       // Videoland, Netherlands
    "mediasetinfinity.es", // Mediaset Infinity, Spain
    // Middle East.
    "shahid.mbc.net", // Shahid; the rest of mbc.net is the broadcaster
    "osnplus.com",    // OSN+
    // Asia and Australia.
    "hotstar.com",      // JioHotstar, India
    "sonyliv.com",      // SonyLIV, India
    "zee5.com",         // ZEE5, India
    "aha.video",        // aha, India
    "hulu.jp",          // Hulu Japan, a company of its own
    "video.unext.jp",   // U-NEXT, Japan
    "fod.fujitv.co.jp", // FOD, Japan; the rest is the broadcaster Fuji TV
    "tving.com",        // TVING, South Korea
    "wavve.com",        // Wavve, South Korea
    "watcha.com",       // Watcha, South Korea
    "stan.com.au",      // Stan, Australia
    "binge.com.au",     // Binge, Australia
];

/// Amazon's shops, each with its subdomains. Prime Video is a part of them;
/// see [`is_prime_video`].
const SHOPS: &[&str] = &[
    "amazon.com",
    "amazon.ca",
    "amazon.com.mx",
    "amazon.com.br",
    "amazon.co.uk",
    "amazon.ie",
    "amazon.de",
    "amazon.fr",
    "amazon.it",
    "amazon.es",
    "amazon.nl",
    "amazon.com.be",
    "amazon.se",
    "amazon.pl",
    "amazon.com.tr",
    "amazon.ae",
    "amazon.sa",
    "amazon.eg",
    "amazon.co.za",
    "amazon.in",
    "amazon.co.jp",
    "amazon.sg",
    "amazon.com.au",
];

/// A paid music service.
struct Music {
    /// Exactly these hosts: the others of the same domain are help pages,
    /// shops or sites for developers.
    hosts: &'static [&'static str],
    /// How many parts of a path come before the kind of page, such as a
    /// country.
    skip: fn(&[&str]) -> usize,
    /// The kinds of page that stand for protected songs.
    songs: &'static [&'static str],
    /// Kinds that are something else to listen to or to watch, and what
    /// [`ExtractError::NotSupported`] calls them. Their pages offer a preview
    /// as well, so they are not left to the generic extractor.
    others: &'static [(&'static str, &'static str)],
}

const MUSIC: &[Music] = &[
    Music {
        hosts: &["open.spotify.com", "play.spotify.com"],
        skip: |parts| match parts {
            // How lists were written when they belonged to a user.
            ["user", _, "playlist", ..] => 2,
            ["embed", ..] => 1,
            [first, ..] if first.starts_with("intl-") => 1,
            _ => 0,
        },
        songs: &["track", "album", "playlist", "artist"],
        others: &[
            ("episode", "Spotify podcasts"),
            ("show", "Spotify podcasts"),
        ],
    },
    Music {
        hosts: &[
            "music.apple.com",
            "embed.music.apple.com",
            "geo.music.apple.com",
        ],
        skip: country,
        songs: &["song", "album", "playlist", "artist"],
        others: &[("music-video", "Apple Music videos")],
    },
    Music {
        hosts: &["tidal.com", "www.tidal.com", "listen.tidal.com"],
        skip: |parts| usize::from(parts.first() == Some(&"browse")),
        songs: &["track", "album", "playlist", "mix", "artist"],
        others: &[("video", "TIDAL videos")],
    },
    Music {
        hosts: &["www.deezer.com", "deezer.com"],
        skip: country,
        songs: &["track", "album", "playlist", "artist"],
        others: &[("episode", "Deezer podcasts"), ("show", "Deezer podcasts")],
    },
    Music {
        // Every country Amazon Music has a site for.
        hosts: &[
            "music.amazon.com",
            "music.amazon.ca",
            "music.amazon.com.mx",
            "music.amazon.com.br",
            "music.amazon.co.uk",
            "music.amazon.de",
            "music.amazon.fr",
            "music.amazon.it",
            "music.amazon.es",
            "music.amazon.ae",
            "music.amazon.sa",
            "music.amazon.eg",
            "music.amazon.in",
            "music.amazon.co.jp",
            "music.amazon.com.au",
        ],
        skip: |_| 0,
        songs: &["tracks", "albums", "playlists", "user-playlists", "artists"],
        others: &[("podcasts", "Amazon Music podcasts")],
    },
];

/// Skips a country or a language in front: `/us/album/1`.
fn country(parts: &[&str]) -> usize {
    let is_code = |s: &&str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic());
    usize::from(parts.first().is_some_and(is_code))
}

impl Music {
    /// What a link to this service is answered with. None for a page that is
    /// nothing to listen to.
    fn answer(&self, host: &str, parts: &[&str]) -> Option<ExtractError> {
        if !self.hosts.contains(&host) {
            return None;
        }
        // Without an id behind it, a kind is only an overview.
        let [kind, _id, ..] = parts.get((self.skip)(parts)..)? else {
            return None;
        };
        if self.songs.contains(kind) {
            return Some(ExtractError::Drm);
        }
        let (_, name) = self.others.iter().find(|(other, _)| other == kind)?;
        Some(ExtractError::NotSupported(name))
    }
}

/// Whether a link leads to the part of an Amazon shop that is Prime Video.
/// The page of a product can be a film too, but its address doesn't say so.
fn is_prime_video(url: &Url, parts: &[&str]) -> bool {
    // `/-/en/` in front is a shop in another language.
    let parts = match parts {
        ["-", _language, rest @ ..] => rest,
        all => all,
    };
    matches!(parts, ["gp", "video", ..] | ["Prime-Video", ..])
        && SHOPS.iter().any(|shop| host_matches(url, shop))
}

/// What a link to one of the services is answered with.
fn answer(url: &Url) -> Option<ExtractError> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if DOMAINS.iter().any(|domain| host_matches(url, domain)) || is_prime_video(url, &parts) {
        return Some(ExtractError::Drm);
    }
    MUSIC
        .iter()
        .find_map(|service| service.answer(host, &parts))
}

/// Streaming services whose films, series and songs are DRM-protected.
#[derive(Debug, Clone, Copy, Default)]
pub struct Streaming;

impl Extractor for Streaming {
    fn id(&self) -> &'static str {
        "streaming"
    }

    fn matches(&self, url: &Url) -> bool {
        answer(url).is_some()
    }

    fn refuses(&self, _url: &Url) -> bool {
        true
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async {
            Err(answer(url).unwrap_or_else(|| ExtractError::Unsupported(url.clone())))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_service_is_claimed_first() {
        let registry = crate::registry();
        for domain in DOMAINS {
            for host in [(*domain).to_owned(), format!("www.{domain}")] {
                let url = Url::parse(&format!("https://{host}/title/1")).expect("url");
                let found = registry.find(&url).map(Extractor::id);
                assert_eq!(found, Some("streaming"), "{url}");
            }
        }
    }

    #[test]
    fn every_shop_and_music_host_is_known() {
        let answer = |link: String| answer(&Url::parse(&link).expect("url"));
        for shop in SHOPS {
            for path in ["gp/video/detail/1", "-/en/gp/video", "Prime-Video/b"] {
                let got = answer(format!("https://www.{shop}/{path}"));
                assert!(matches!(got, Some(ExtractError::Drm)), "{shop}/{path}");
            }
            assert!(answer(format!("https://www.{shop}/dp/1")).is_none());
        }
        for service in MUSIC {
            for host in service.hosts {
                for kind in service.songs {
                    let got = answer(format!("https://{host}/{kind}/1"));
                    assert!(matches!(got, Some(ExtractError::Drm)), "{host}/{kind}");
                }
                for (kind, name) in service.others {
                    let got = answer(format!("https://{host}/{kind}/1"));
                    let named = matches!(got, Some(ExtractError::NotSupported(n)) if n == *name);
                    assert!(named, "{host}/{kind}: {got:?}");
                }
                assert!(answer(format!("https://{host}/")).is_none());
                assert!(answer(format!("https://{host}/help/1")).is_none());
            }
        }
    }
}
