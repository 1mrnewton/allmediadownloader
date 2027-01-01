//! How the servers of a post behave while its videos are opened one by one.
//!
//! A request is repeated when the server fails or does not answer, and with
//! patient timeouts that takes minutes. For one video that is right. A post of
//! ten on a server that is down would take them ten times.

use std::collections::HashMap;

use allmedia_net::NetError;
use allmedia_types::LeftOutReason;
use tracing::debug;
use url::{Origin, Url};

use super::borrowed;
use crate::{ExtractCx, ExtractError};

/// After this many videos in a row for which a server failed, it is not asked
/// for the others.
const ENOUGH: u32 = 2;

/// The most redirects followed for a request that is made once.
const MAX_REDIRECTS: usize = 5;

/// What is known of the servers of one post or list, kept from one video to
/// the next. For [`read_with`](super::read_with).
///
/// The first time a server fails, which is no answer or a status from 500 on,
/// it was asked as patiently as any other. From then on nothing it is asked
/// for is repeated. When it has failed for two videos in a row, it
/// [is down](Self::why_down), and there is no point in asking for the others.
/// An answer in between shows that it is not.
#[derive(Debug, Default)]
pub struct Servers {
    /// The number of the video that is being opened.
    video: u32,
    troubled: HashMap<Origin, Trouble>,
}

/// A server that has failed at least once.
#[derive(Debug, Default)]
struct Trouble {
    manifests: InARow,
    /// Asked for after a manifest, to look into it. A manifest that is there
    /// says nothing about them, and does without.
    variants: InARow,
    /// How it failed the last time.
    last: Option<Down>,
}

/// How a server failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Down {
    /// No answer, or one that it is at fault.
    pub reason: LeftOutReason,
    /// In words for the user, without a full stop.
    pub message: String,
}

/// For how many videos in a row something failed.
#[derive(Debug, Default)]
struct InARow {
    videos: u32,
    /// The last of them. A video with two manifests counts once.
    last: Option<u32>,
}

impl InARow {
    fn note(&mut self, failed: bool, video: u32) {
        if !failed {
            *self = Self::default();
        } else if self.last != Some(video) {
            self.videos += 1;
            self.last = Some(video);
        }
    }

    fn is_enough(&self) -> bool {
        self.videos >= ENOUGH
    }
}

/// What a request is for.
#[derive(Debug, Clone, Copy)]
pub(super) enum What {
    Manifest,
    Variant,
}

impl Servers {
    /// To be called before each video of the post.
    pub fn next_video(&mut self) {
        self.video += 1;
    }

    /// How the server of `url` failed for the last two videos that needed it,
    /// so that it should not be asked for another. `None` if it may be asked.
    pub fn why_down(&self, url: &Url) -> Option<&Down> {
        let trouble = self.troubled.get(&url.origin())?;
        let down = trouble.manifests.is_enough();
        trouble.last.as_ref().filter(|_| down)
    }

    /// Whether the variants of a manifest at `url` are worth a look: not when
    /// the server failed for them twice, although it has its manifests.
    pub(super) fn has_variants(&self, url: &Url) -> bool {
        let trouble = self.troubled.get(&url.origin());
        !trouble.is_some_and(|trouble| trouble.variants.is_enough())
    }

    /// The text at `url`, and where it came from.
    pub(super) async fn get_text(
        &mut self,
        cx: &ExtractCx,
        url: &Url,
        headers: &[(String, String)],
        what: What,
    ) -> Result<(Url, String), ExtractError> {
        let origin = url.origin();
        let reply = if self.troubled.contains_key(&origin) {
            get_once(cx, url, headers).await
        } else {
            cx.get_text(url, &borrowed(headers)).await
        };
        let failure = reply.as_ref().err().and_then(Down::of);
        let failed = failure.is_some();
        if failed {
            debug!(host = url.host_str(), ?what, "server failed");
            self.troubled.entry(origin.clone()).or_default().last = failure;
        }
        if let Some(trouble) = self.troubled.get_mut(&origin) {
            let row = match what {
                What::Manifest => &mut trouble.manifests,
                What::Variant => &mut trouble.variants,
            };
            row.note(failed, self.video);
        }
        reply
    }
}

impl Down {
    /// `None` for an error that is not the server's: a refusal is about the
    /// one thing that was asked for.
    fn of(error: &ExtractError) -> Option<Self> {
        let reason = LeftOutReason::from(error);
        matches!(reason, LeftOutReason::NoAnswer | LeftOutReason::ServerError).then(|| Self {
            reason,
            message: error.to_string(),
        })
    }
}

/// Why an item is not in its list, by the error of the attempt to open it.
impl From<&ExtractError> for LeftOutReason {
    fn from(error: &ExtractError) -> Self {
        match (error.http_status(), error.reason()) {
            (Some(404 | 410), _) | (None, ExtractError::NotFound) => Self::Gone,
            (Some(500..), _) => Self::ServerError,
            (Some(_), _)
            | (
                None,
                ExtractError::Refused(_)
                | ExtractError::LoginRequired
                | ExtractError::GeoBlocked
                | ExtractError::RateLimited,
            ) => Self::Refused,
            (None, ExtractError::Drm) => Self::Protected,
            (None, ExtractError::Net(NetError::Transport(_) | NetError::Proxy { .. })) => {
                Self::NoAnswer
            }
            _ => Self::Other,
        }
    }
}

/// [`ExtractCx::get_text`] without its repeats. The headers that came with
/// the user's link are not in it: only [`ExtractCx`] itself has those.
async fn get_once(
    cx: &ExtractCx,
    url: &Url,
    headers: &[(String, String)],
) -> Result<(Url, String), ExtractError> {
    let net = cx.net();
    let mut url = url.clone();
    let mut headers = headers;
    for _ in 0..=MAX_REDIRECTS {
        let mut request = net.get(url.clone());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let mut request = request.build().map_err(NetError::from)?;
        cx.hop_headers().add_to(&mut request);
        let reply = net.send_once(request, |_| true).await?;
        if let Some(to) = reply.redirect() {
            // They are for this server and no other.
            if to.origin() != url.origin() {
                headers = &[];
            }
            url = to;
            continue;
        }
        return match reply.status_error() {
            Some(refused) => Err(refused.into()),
            None => cx.read_text(reply).await,
        };
    }
    Err(ExtractError::RedirectLoop(url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_net::{
        HopHeaders, Net, NetConfig, RetryPolicy,
        header::{COOKIE, HeaderMap},
    };
    use allmedia_testkit::{Page, serve_pages_logged};

    /// Repeats as the app does, without the waits.
    fn cx() -> ExtractCx {
        let retry = RetryPolicy {
            base_delay: std::time::Duration::ZERO,
            ..RetryPolicy::default()
        };
        let config = NetConfig {
            retry,
            ..NetConfig::default()
        };
        ExtractCx::new(Net::new(&config).expect("net"))
    }

    #[tokio::test]
    async fn a_server_that_fails_is_asked_less_and_less() {
        let server = serve_pages_logged(vec![
            Page::new("/ok", "text/plain", "here"),
            Page::new("/broken", "text/plain", "").with_status(503),
            Page::new("/gone", "text/plain", "").with_status(404),
        ])
        .await;
        let url = |path: &str| Url::parse(&format!("{}{path}", server.base)).expect("url");
        let cx = cx();
        let mut servers = Servers::default();
        let manifest = What::Manifest;
        // What is asked for, whether the server is down then, and all the
        // requests for it until then.
        for (path, is_down, requests) in [
            // Its refusal is about this alone.
            ("/gone", false, 1),
            ("/gone", false, 2),
            ("/ok", false, 1),
            ("/broken", false, 4),
            // It answers, but it is not trusted again.
            ("/ok", false, 2),
            ("/broken", false, 5),
            ("/broken", true, 6),
        ] {
            servers.next_video();
            let reply = servers.get_text(&cx, &url(path), &[], manifest).await;
            assert_eq!(reply.is_ok(), path == "/ok");
            assert_eq!(servers.why_down(&url(path)).is_some(), is_down, "{path}");
            assert_eq!(server.requests_to(path).len(), requests, "{path}");
        }
        let down = servers.why_down(&url("/ok")).expect("down");
        assert_eq!(down.reason, LeftOutReason::ServerError);
        assert!(down.message.contains("503"), "{}", down.message);
        // Another server has done nothing.
        let other = Url::parse("http://127.0.0.1:1/").expect("url");
        assert_eq!(servers.why_down(&other), None);
    }

    #[tokio::test]
    async fn two_manifests_of_a_video_count_once() {
        let broken = |path: &str| Page::new(path, "text/plain", "").with_status(500);
        let server = serve_pages_logged(vec![broken("/a"), broken("/b"), broken("/v")]).await;
        let url = |path: &str| Url::parse(&format!("{}{path}", server.base)).expect("url");
        let cx = cx();
        let mut servers = Servers::default();
        let ask = async |servers: &mut Servers, path, what| {
            let reply = servers.get_text(&cx, &url(path), &[], what).await;
            assert!(reply.is_err(), "{path}");
        };
        servers.next_video();
        ask(&mut servers, "/a", What::Manifest).await;
        ask(&mut servers, "/b", What::Manifest).await;
        assert_eq!(servers.why_down(&url("/a")), None);
        servers.next_video();
        ask(&mut servers, "/a", What::Manifest).await;
        assert!(servers.why_down(&url("/a")).is_some());
        let asked = |path: &str| server.requests_to(path).len();
        assert_eq!((asked("/a"), asked("/b")), (5, 1));

        // What is only looked into is counted apart, and then left alone.
        let mut servers = Servers::default();
        for _ in 0..2 {
            assert!(servers.has_variants(&url("/v")));
            servers.next_video();
            ask(&mut servers, "/v", What::Variant).await;
        }
        assert!(!servers.has_variants(&url("/v")));
        assert_eq!(servers.why_down(&url("/v")), None);
        assert_eq!(asked("/v"), 5);
    }

    #[tokio::test]
    async fn why_something_was_left_out() {
        let status = |status: u16| {
            let status = allmedia_net::StatusCode::from_u16(status).expect("status");
            let url = Url::parse("https://cdn.example/a").expect("url");
            ExtractError::Net(NetError::Status {
                status,
                url: Box::new(url),
                retry_after: None,
            })
        };
        let nobody = Url::parse("http://127.0.0.1:1/").expect("url");
        let no_answer = cx().get_text(&nobody, &[]).await.expect_err("no server");
        for (error, want) in [
            (ExtractError::Drm, LeftOutReason::Protected),
            (status(503), LeftOutReason::ServerError),
            (status(403), LeftOutReason::Refused),
            (status(404), LeftOutReason::Gone),
            (ExtractError::NotFound, LeftOutReason::Gone),
            (no_answer, LeftOutReason::NoAnswer),
            (ExtractError::NoMedia(nobody.clone()), LeftOutReason::Other),
            (ExtractError::parse("hls", "?"), LeftOutReason::Other),
        ] {
            assert_eq!(LeftOutReason::from(&error), want, "{error}");
        }
    }

    #[tokio::test]
    async fn one_request_follows_redirects() {
        let there = serve_pages_logged(vec![Page::new("/text", "text/plain", "here")]).await;
        let to = |path: &str, location: &str| {
            Page::new(path, "text/plain", "")
                .with_status(302)
                .with_header("Location", location)
        };
        let here = serve_pages_logged(vec![
            to("/a", "/b"),
            to("/b", &format!("{}/text", there.base)),
            to("/round", "/round"),
        ])
        .await;
        let url = |path: &str| Url::parse(&format!("{}{path}", here.base)).expect("url");
        let headers = [("Referer".to_owned(), "https://site.test/".to_owned())];
        let (from, text) = get_once(&cx(), &url("/a"), &headers).await.expect("text");
        assert_eq!(text, "here");
        assert_eq!(from.as_str(), format!("{}/text", there.base));
        let referer = |asked: Vec<allmedia_testkit::RequestRecord>| {
            asked[0].header("referer").map(str::to_owned)
        };
        assert!(referer(here.requests_to("/b")).is_some());
        assert_eq!(referer(there.requests_to("/text")), None);

        // What depends on the link is asked for at each.
        let cx = cx().with_hop_headers(HopHeaders::new(|url, _| {
            let port = url.port().expect("port");
            HeaderMap::from_iter([(COOKIE, port.into())])
        }));
        get_once(&cx, &url("/a"), &headers).await.expect("text");
        for (server, path) in [(&here, "/a"), (&here, "/b"), (&there, "/text")] {
            let port = server.base.rsplit(':').next();
            let asked = server.requests_to(path);
            assert_eq!(asked[0].header("cookie"), None);
            assert_eq!(asked[1].header("cookie"), port);
        }

        let round = get_once(&cx, &url("/round"), &[]).await;
        assert!(matches!(round, Err(ExtractError::RedirectLoop(_))));
    }
}
