//! One request to an HTTP tracker.

use allmedia_net::{Net, NetError, SendOptions, Url};

use crate::tracker::reply::Wording;
use crate::tracker::{Error, TrackerName, http};

/// The longest reply that is read, unpacked if it came compressed. A
/// thousand peers in the longest form are a tenth of this.
pub(super) const MAX_REPLY: usize = 1024 * 1024;

/// Asks `link`, a complete one, and gives the body of the reply. `wording` is
/// for the reason of a tracker that refuses.
///
/// The request goes out once: whom to ask next is for the tiers to say. It is
/// only repeats that are logged with the path of the link.
pub(super) async fn get(net: &Net, link: &str, wording: &Wording<'_>) -> Result<Vec<u8>, Error> {
    let unusable = || Error::UnsupportedLink(TrackerName::of(link));
    let url = Url::parse(link).map_err(|_| unusable())?;
    let request = net.get(url).build().map_err(|_| unusable())?;

    // It holds its place at the server until the reply has been read.
    let sent = net.send_any_with(request, &SendOptions::new().once()).await;
    let mut response = sent.map_err(|error| match error {
        NetError::NoHost(_) => unusable(),
        error => failed(error),
    })?;
    let status = response.status();
    let mut body = Vec::new();
    let read = async {
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if chunk.len() > MAX_REPLY - body.len() {
                return Err(Error::TooLarge(MAX_REPLY));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(())
    };
    let read = read.await;
    if status.is_success() {
        return read.map(|()| body);
    }
    // Some trackers refuse with a status and still say why.
    match http::read_announce_worded(&body, wording) {
        Err(refused @ Error::Failure(_)) => Err(refused),
        _ => Err(Error::Status(status.as_u16())),
    }
}

/// The error in words, without the link: its path may be the user's key.
fn failed(error: NetError) -> Error {
    Error::Http(match error {
        NetError::Transport(error) => NetError::from(error.without_url()).to_string(),
        // The proxy's address and nothing else.
        NetError::Proxy { .. } => error.to_string(),
        NetError::BadRedirect { .. } => {
            "network error: the tracker redirected to a link that can't be fetched".into()
        }
        // No other comes from a request that is sent like this one. If that
        // changes, its text may have the link in it.
        _ => "the request to the tracker failed".into(),
    })
}
