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
    /// The media is private, deleted, or the link is wrong.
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
    Net(NetError),
}

impl ExtractError {
    /// Shorthand for [`ExtractError::Parse`].
    pub fn parse(extractor: &'static str, what: impl Into<String>) -> Self {
        Self::Parse {
            extractor,
            what: what.into(),
        }
    }

    /// The HTTP status behind a network failure, if the server answered.
    /// Sites use it to turn a refusal into its own kind: 404 is usually
    /// [`ExtractError::NotFound`], 429 [`ExtractError::RateLimited`].
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Net(e) => e.status().map(|s| s.as_u16()),
            _ => None,
        }
    }

    /// The full link that answered with [`ExtractError::http_status`], after
    /// redirects. Sites that explain a refusal in the address (`?errno=378`)
    /// are read from here: messages leave the query out, because it can hold
    /// secrets. Don't log it.
    pub fn http_url(&self) -> Option<&Url> {
        match self {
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
            Self::NotFound => f.write_str("this media is private, deleted or doesn't exist"),
            Self::GeoBlocked => f.write_str("this media isn't available in your country"),
            Self::Drm => f.write_str("this content is DRM-protected and can't be downloaded"),
            Self::RateLimited => {
                f.write_str("the site is limiting requests right now; try again later")
            }
            Self::Refused(why) => write!(f, "the site refused: {why}"),
            Self::RedirectLoop(url) => write!(f, "too many redirects between sites at {url}"),
            Self::Net(e) => e.fmt(f),
        }
    }
}

impl Error for ExtractError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Net(e) => Some(e),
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
    use super::ExtractError;

    #[test]
    fn what_to_do_instead_ends_the_sentence() {
        let words = |what| ExtractError::NotSupported(what).to_string();
        assert_eq!(words("photo posts"), "photo posts aren't supported yet");
        assert_eq!(
            words("tag pages; open a video and copy its link"),
            "tag pages aren't supported yet; open a video and copy its link"
        );
    }
}
