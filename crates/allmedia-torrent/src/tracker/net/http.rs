//! One request to an HTTP tracker.

use allmedia_net::{Net, NetError, Url};

use crate::tracker::reply::Wording;
use crate::tracker::{Error, TrackerName, http};

/// The longest reply that is read, unpacked if it came compressed. A
/// thousand peers in the longest form are a tenth of this.
pub(super) const MAX_REPLY: usize = 1024 * 1024;

/// Asks `link`, a complete one, and gives the body of the reply. `wording` is
/// for the reason of a tracker that refuses.
///
/// The request goes out once. `Net::send` would repeat it, but whom to ask
/// next is for the tiers to say, and it logs the path of a link that failed.
pub(super) async fn get(net: &Net, link: &str, wording: &Wording<'_>) -> Result<Vec<u8>, Error> {
    let unusable = || Error::UnsupportedLink(TrackerName::of(link));
    let url = Url::parse(link).map_err(|_| unusable())?;
    let request = net.get(url.clone()).build().map_err(|_| unusable())?;
    // Held until the reply has been read.
    let _slot = net.limiter().acquire(&url).await.map_err(|_| unusable())?;

    let mut response = net
        .client()
        .execute(request)
        .await
        .map_err(|error| failed(error.without_url().into()))?;
    let status = response.status();
    let mut body = Vec::new();
    let read = async {
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| failed(error.without_url().into()))?
        {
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

/// The error in words. The link is gone from it already: its path would show.
fn failed(error: NetError) -> Error {
    Error::Http(error.to_string())
}
