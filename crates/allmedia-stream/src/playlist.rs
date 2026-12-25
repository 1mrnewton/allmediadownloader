//! Fetching a playlist or a manifest: a bounded read, then the parser.

use allmedia_hls::{HlsError, Playlist};
use url::Url;

use crate::{
    Limits, StreamError,
    aside::{Wanted, aside},
    estimate,
    request::Sender,
};

/// A playlist and where it really came from.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub(crate) playlist: Playlist,
    /// The address after redirects. Every link in `playlist` is resolved
    /// against it.
    pub(crate) url: Url,
}

/// The text of a playlist or a manifest, as it came.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) body: Vec<u8>,
    /// The address after redirects.
    pub(crate) url: Url,
}

impl Answer {
    /// The body as text. The bytes and a text made from them are never both
    /// kept.
    pub(crate) fn into_text(self) -> String {
        String::from_utf8(self.body)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }
}

/// Fetches the text at `url`.
///
/// No more than [`Limits::max_playlist_bytes`] are read, also when the
/// server declares less or nothing, and the bound counts the text after any
/// compression is undone. An address longer than
/// [`Limits::max_link_bytes`] is refused: the one asked for before it is
/// asked for, and the one a redirect led to before its answer is read.
pub(crate) async fn read(
    sender: &Sender,
    url: &Url,
    limits: &Limits,
) -> Result<Answer, StreamError> {
    let too_long = || StreamError::LinkTooLong {
        piece: None,
        limit: limits.max_link_bytes,
    };
    if url.as_str().len() > limits.max_link_bytes {
        return Err(too_long());
    }
    let request = sender.playlist(url);
    let mut response = match sender.net().send_builder(request).await {
        Ok(response) => response,
        Err(error) if error.is_link_expired() => {
            return Err(StreamError::Expired {
                piece: None,
                status: error.status().map_or(0, |status| status.as_u16()),
            });
        }
        Err(error) => return Err(StreamError::Net(error)),
    };

    // Every relative link in the playlist becomes as long as this address,
    // so its length is settled before a byte of the playlist is read.
    if response.url().as_str().len() > limits.max_link_bytes {
        return Err(too_long());
    }

    let limit = limits.max_playlist_bytes;
    let too_large = || StreamError::PlaylistTooLarge { limit };
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(StreamError::Net)? {
        if body.len() as u64 + chunk.len() as u64 > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    // The host slot is given back here, before anybody parses.
    Ok(Answer {
        body,
        url: response.url().clone(),
    })
}

/// Fetches and parses the playlist at `url`, as [`read`] does.
///
/// A playlist with a link longer than [`Limits::max_link_bytes`] in its
/// text, or whose links come to more than [`Limits::max_resolved_bytes`], is
/// refused before it is parsed.
pub(crate) async fn load(
    sender: &Sender,
    url: &Url,
    limits: &Limits,
) -> Result<Loaded, StreamError> {
    let answer = read(sender, url, limits).await?;
    let limits = limits.clone();
    aside(move |wanted| parse(answer, &limits, wanted)).await
}

fn parse(answer: Answer, limits: &Limits, wanted: &Wanted) -> Result<Loaded, StreamError> {
    let url = answer.url.clone();
    let text = answer.into_text();
    estimate::resolved_bytes(&text, &url, limits, wanted)?;
    let parser_limits = allmedia_hls::Limits {
        max_segments: limits.max_segments,
        ..allmedia_hls::Limits::default()
    };
    let playlist =
        allmedia_hls::parse_with(&text, &url, &parser_limits).map_err(|error| match error {
            HlsError::TooManySegments { limit } => StreamError::TooManySegments { limit },
            other => StreamError::Playlist(other),
        })?;
    Ok(Loaded { playlist, url })
}
