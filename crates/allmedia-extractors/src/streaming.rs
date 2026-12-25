//! Film and TV streaming services whose video is DRM-protected. They are
//! never downloaded: a link to one is answered with "DRM-protected", without
//! asking the service anything. That goes for its trailers too.
//!
//! The list holds services that sell or rent films and series and protect
//! them. A service belongs here only if a whole host is its own. Left out on
//! purpose:
//!
//! - Services that are a path on a company's site: Amazon's `/gp/video`
//!   (its own site `primevideo.com` is listed), ITVX on `itv.com`, and
//!   Channel 4, whose site also carries open news clips.
//! - Hosts that also serve open media: RTL+ in Germany (podcasts).
//! - Free services with many unprotected streams, such as Tubi and Pluto TV,
//!   and general video sites. The manifest check of the generic extractor
//!   finds what is protected there.
//!
//! More domains can be added without a new build, through the patch set:
//! `{"streaming": {"domains": ["service.example"]}}`. Matching a link has no
//! access to the patch set, so [`Generic`] answers for those, in the same
//! way and also before any request.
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

/// Film and TV streaming services whose video is DRM-protected.
#[derive(Debug, Clone, Copy, Default)]
pub struct Streaming;

impl Extractor for Streaming {
    fn id(&self) -> &'static str {
        "streaming"
    }

    fn matches(&self, url: &Url) -> bool {
        DOMAINS.iter().any(|domain| host_matches(url, domain))
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        _url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async { Err(ExtractError::Drm) })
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
}
