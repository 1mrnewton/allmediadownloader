use std::{error::Error, fmt};

use allmedia_net::NetError;
use url::Url;

/// Why extraction failed. Messages are written for end users.
///
/// Hand-written instead of using `thiserror`, like the other crates.
#[derive(Debug)]
#[non_exhaustive]
pub enum ExtractError {
    /// No extractor handles this link.
    Unsupported(Url),
    /// The page loaded but has no media we can find.
    NoMedia(Url),
    /// The link is an ordinary file (not a web page, not audio or video).
    /// Callers that also download plain files can fetch it as it is.
    PlainFile(Url),
    /// The site answered in a shape the extractor doesn't understand; usually
    /// the site changed and the extractor needs an update.
    Parse {
        extractor: &'static str,
        what: String,
    },
    /// A kind of post the extractor recognises but can't download yet,
    /// e.g. "TikTok photo posts". What to do instead can follow after "; ":
    /// "GitHub issues; copy the link of an attached file".
    NotSupported(&'static str),
    /// The media exists but needs the user to be signed in.
    LoginRequired,
    /// The media or file is private, deleted, or the link is wrong.
    NotFound,
    /// Not available in the user's country.
    GeoBlocked,
    /// DRM-protected. Never downloaded; reported instead.
    Drm,
    /// The site is limiting how often we may ask. Trying again later works.
    RateLimited,
    /// The site refused for a reason of its own that fits nothing above (a
    /// download quota, an age check, a post taken down for a rights claim).
    /// The text is the reason, in words for the user, without a full stop.
    Refused(String),
    /// Extractors handed the link to each other in a loop.
    RedirectLoop(Url),
    /// The link led to another page, such as an embedded player, and that one
    /// failed in words about an address of its own. [`ExtractError::reason`]
    /// tells what went wrong.
    Elsewhere(Box<Elsewhere>),
    Net(NetError),
}

/// See [`ExtractError::Elsewhere`].
#[derive(Debug)]
pub struct Elsewhere {
    /// The link the user gave.
    pub link: Url,
    /// Where it led to.
    pub to: Url,
    /// What went wrong there.
    pub error: ExtractError,
}

impl ExtractError {
    /// Shorthand for [`ExtractError::Parse`].
    pub fn parse(extractor: &'static str, what: impl Into<String>) -> Self {
        Self::Parse {
            extractor,
            what: what.into(),
        }
    }

    /// This failure as the user should read it, who gave `link` and was led to
    /// `to`. One that names an address names the link instead, or as well:
    /// nobody knows the address of a player they never saw. Others say the
    /// same wherever they happen, and stay as they are.
    pub(crate) fn led_from(self, link: &Url, to: &Url) -> Self {
        match self {
            Self::Unsupported(_) | Self::NoMedia(_) | Self::Net(_) => {
                Self::Elsewhere(Box::new(Elsewhere {
                    link: link.clone(),
                    to: to.clone(),
                    error: self,
                }))
            }
            other => other,
        }
    }

    /// What went wrong, wherever the link led to. Ask this one for its kind.
    pub fn reason(&self) -> &Self {
        match self {
            Self::Elsewhere(elsewhere) => elsewhere.error.reason(),
            own => own,
        }
    }

    /// The HTTP status behind a network failure, if the server answered.
    /// Sites use it to turn a refusal into its own kind: 404 is usually
    /// [`ExtractError::NotFound`], 429 [`ExtractError::RateLimited`].
    pub fn http_status(&self) -> Option<u16> {
        match self.reason() {
            Self::Net(e) => e.status().map(|s| s.as_u16()),
            _ => None,
        }
    }

    /// The full link that answered with [`ExtractError::http_status`], after
    /// redirects. Sites that explain a refusal in the address (`?errno=378`)
    /// are read from here: messages leave the query out, because it can hold
    /// secrets. Don't log it.
    pub fn http_url(&self) -> Option<&Url> {
        match self.reason() {
            Self::Net(e) => e.url(),
            _ => None,
        }
    }
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(url) => write!(f, "this link isn't supported: {url}"),
            Self::NoMedia(url) => write!(f, "no video or audio found on {url}"),
            Self::PlainFile(url) => write!(f, "{url} is a file, not video or audio"),
            Self::Parse { extractor, what } => write!(
                f,
                "{extractor}: unexpected response from the site ({what}); the extractor may need an update"
            ),
            Self::NotSupported(what) => match what.split_once("; ") {
                Some((what, instead)) => write!(f, "{what} aren't supported yet; {instead}"),
                None => write!(f, "{what} aren't supported yet"),
            },
            Self::LoginRequired => f.write_str("this media requires signing in"),
            Self::NotFound => {
                f.write_str("what this link leads to is private, deleted or doesn't exist")
            }
            Self::GeoBlocked => f.write_str("this media isn't available in your country"),
            Self::Drm => f.write_str("this content is DRM-protected and can't be downloaded"),
            Self::RateLimited => {
                f.write_str("the site is limiting requests right now; try again later")
            }
            Self::Refused(why) => write!(f, "the site refused: {why}"),
            Self::RedirectLoop(url) => write!(f, "too many redirects between sites at {url}"),
            Self::Elsewhere(elsewhere) => {
                let Elsewhere { link, to, error } = elsewhere.as_ref();
                let host = to.host_str().filter(|host| link.host_str() != Some(host));
                match (error.reason(), host) {
                    (Self::NoMedia(_), None) => write!(f, "no video or audio found on {link}"),
                    (Self::NoMedia(_), Some(host)) => {
                        write!(
                            f,
                            "no video or audio found on {link}, which leads to {host}"
                        )
                    }
                    (Self::Unsupported(_), Some(host)) => {
                        write!(
                            f,
                            "this link isn't supported: {link}, which leads to {host}"
                        )
                    }
                    (Self::Unsupported(_), None) => write!(f, "this link isn't supported: {link}"),
                    (reason, None) => write!(f, "{link}: {reason}"),
                    (reason, Some(host)) => write!(f, "{link} leads to {host}: {reason}"),
                }
            }
            Self::Net(e) => e.fmt(f),
        }
    }
}

impl Error for ExtractError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Net(e) => Some(e),
            Self::Elsewhere(elsewhere) => Some(&elsewhere.error),
            _ => None,
        }
    }
}

impl From<NetError> for ExtractError {
    fn from(e: NetError) -> Self {
        Self::Net(e)
    }
}

#[cfg(test)]
mod tests {
    use allmedia_net::StatusCode;

    use super::*;

    #[test]
    fn a_failure_elsewhere_names_the_link_first() {
        let url = |s: &str| Url::parse(s).expect("url");
        let page = url("https://blog.example/post");
        let player = url("https://p.example/embed/1");
        let own = url("https://blog.example/embed/1");
        let gone = |at: &Url| {
            ExtractError::Net(NetError::Status {
                status: StatusCode::NOT_FOUND,
                url: at.clone(),
            })
        };
        let words = |error: ExtractError, to: &Url| error.led_from(&page, to).to_string();
        for (words, want) in [
            (
                words(ExtractError::NoMedia(player.clone()), &player),
                "no video or audio found on https://blog.example/post, which leads to p.example",
            ),
            (
                words(ExtractError::NoMedia(own.clone()), &own),
                "no video or audio found on https://blog.example/post",
            ),
            (
                words(ExtractError::Unsupported(player.clone()), &player),
                "this link isn't supported: https://blog.example/post, which leads to p.example",
            ),
            (
                words(ExtractError::Drm, &player),
                "this content is DRM-protected and can't be downloaded",
            ),
        ] {
            assert_eq!(words, want);
        }
        let text = words(gone(&player), &player);
        let start = "https://blog.example/post leads to p.example: ";
        assert!(text.starts_with(start) && text.contains("404"), "{text}");
        let text = words(gone(&own), &own);
        assert!(text.starts_with("https://blog.example/post: "), "{text}");

        let error = gone(&player).led_from(&page, &player);
        assert_eq!(error.http_status(), Some(404));
        assert_eq!(error.http_url(), Some(&player));
        assert!(matches!(error.reason(), ExtractError::Net(_)));
        assert!(matches!(
            ExtractError::PlainFile(player.clone()).led_from(&page, &player),
            ExtractError::PlainFile(_)
        ));
    }
}
