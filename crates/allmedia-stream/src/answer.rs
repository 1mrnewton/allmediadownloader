//! What a server answers to the request for a piece: the checks before its
//! bytes are read, and what is worth another try.

use std::time::Duration;

use allmedia_hls::ByteRange;
use allmedia_net::{
    NetError, NetResponse, ProxyFailure,
    header::{CONTENT_RANGE, CONTENT_TYPE},
};

use crate::{Cancel, PieceError, PieceId, StreamError};

/// The longest wait before a piece is asked for again.
const LONGEST_RETRY_DELAY: Duration = Duration::from_secs(10);

/// How one try at a piece failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Worth another try.
    Retry(PieceError),
    /// This piece will not come, however often it is asked for.
    Final(PieceError),
    /// The whole fetch ends here.
    Stop(StreamError),
}

/// Makes `attempt` until it succeeds, fails for good, or has been repeated
/// `retries` times. The wait before a repeat starts at `delay` and doubles.
/// `stop` ends that wait, and only that: an attempt watches it by itself.
pub(crate) async fn with_retries<T, F>(
    piece: PieceId,
    retries: u32,
    delay: Duration,
    stop: &Cancel,
    mut attempt: impl FnMut() -> F,
) -> Result<T, StreamError>
where
    F: Future<Output = Result<T, Failure>>,
{
    let mut tries = 0;
    loop {
        tries += 1;
        match attempt().await {
            Ok(done) => return Ok(done),
            Err(Failure::Stop(error)) => return Err(error),
            // Asked for again below, after a wait.
            Err(Failure::Retry(_)) if tries <= retries => {}
            Err(Failure::Retry(cause) | Failure::Final(cause)) => {
                return Err(StreamError::Piece {
                    piece,
                    tries,
                    cause,
                });
            }
        }
        let doubled = delay.saturating_mul(2u32.saturating_pow(tries - 1));
        tokio::select! {
            biased;
            () = stop.cancelled() => return Err(StreamError::Cancelled),
            () = tokio::time::sleep(doubled.min(LONGEST_RETRY_DELAY)) => {}
        }
    }
}

/// Whether the answer calls itself a web page: what a server shows for a
/// folder, or instead of a file it no longer has.
pub(crate) fn is_web_page(response: &NetResponse) -> bool {
    let value = response.headers().get(CONTENT_TYPE);
    let value = value.and_then(|value| value.to_str().ok());
    value.is_some_and(names_a_web_page)
}

fn names_a_web_page(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or_default().trim();
    ["text/html", "application/xhtml+xml"]
        .iter()
        .any(|page| kind.eq_ignore_ascii_case(page))
}

/// How many bytes a piece's answer may and must bring.
#[derive(Debug)]
pub(crate) struct Expected {
    /// The answer must be exactly this long, when that is known.
    pub(crate) exact: Option<u64>,
    /// The answer may never be longer than this.
    pub(crate) most: u64,
    /// The size of the whole file, when the answer says so: one that is the
    /// whole of it by its length, one that is a part in `Content-Range`.
    pub(crate) file: Option<u64>,
}

/// Checks an answer's status and headers against what was asked for,
/// before a byte of the body is read. `range` is the part of the file that
/// was asked for.
pub(crate) fn expect(
    range: Option<ByteRange>,
    response: &NetResponse,
    max_piece_bytes: u64,
) -> Result<Expected, Failure> {
    // The file comes with 200 and a part of it with 206. Any other answer
    // the client lets through (204, say) brings no piece.
    let status = response.status().as_u16();
    if status != 200 && status != 206 {
        return Err(Failure::Retry(PieceError::Status(status)));
    }
    let partial = status == 206;
    let declared = response.content_length();
    let Some(range) = range else {
        if partial {
            return Err(Failure::Final(PieceError::Range(
                "a part of the file came, and the whole was asked for",
            )));
        }
        let most = max_piece_bytes;
        if declared.is_some_and(|length| length > most) {
            return Err(Failure::Final(PieceError::TooLarge { limit: most }));
        }
        return Ok(Expected {
            exact: declared,
            most,
            file: declared,
        });
    };

    let length = range.length;
    // Without `Content-Range` it is the whole file, or it is refused below.
    let mut file = declared;
    if partial {
        let answered = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(content_range);
        match answered {
            Some((first, last, total)) if (first, last) == (range.offset, range.end() - 1) => {
                file = total;
            }
            _ => {
                return Err(Failure::Final(PieceError::Range(
                    "the answer is not for the bytes that were asked for",
                )));
            }
        }
    } else if !(range.offset == 0 && declared == Some(length)) {
        // A server without range support answers with the whole file. That
        // is the piece only when the piece is the whole file.
        return Err(Failure::Final(PieceError::Range(
            "the server sent the whole file",
        )));
    }
    match declared {
        Some(more) if more > length => Err(Failure::Final(PieceError::TooLarge { limit: length })),
        Some(less) if less < length => Err(Failure::Retry(PieceError::Short {
            expected: length,
            received: less,
        })),
        _ => Ok(Expected {
            exact: Some(length),
            most: length,
            file,
        }),
    }
}

/// The numbers of `Content-Range: bytes first-last/total`. The last is
/// `None` when the server does not know it.
fn content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let bytes = value.trim().strip_prefix("bytes")?.trim_start();
    let (span, total) = bytes.split_once('/')?;
    let (first, last) = span.split_once('-')?;
    Some((
        first.trim().parse().ok()?,
        last.trim().parse().ok()?,
        total.trim().parse().ok(),
    ))
}

/// A request that ended without a usable answer.
pub(crate) fn refused(piece: PieceId, error: NetError) -> Failure {
    if error.is_link_expired() {
        return Failure::Stop(StreamError::Expired {
            piece: Some(piece),
            status: error.status().map_or(0, |status| status.as_u16()),
        });
    }
    match error {
        NetError::Status { status, .. } => Failure::Retry(PieceError::Status(status.as_u16())),
        error if may_pass(&error) => Failure::Retry(transport(error)),
        // The client cannot send this request at all.
        other => Failure::Final(PieceError::Transport(other)),
    }
}

/// True for a fault on the way to the server, the proxy's included, that
/// asking again can cure.
pub(crate) fn may_pass(error: &NetError) -> bool {
    match error {
        NetError::Transport(_) => true,
        // A proxy that wants a login wants the same one the next time.
        NetError::Proxy { failure, .. } => *failure != ProxyFailure::LoginRequired,
        _ => false,
    }
}

/// A connection failure, with the link taken out of what it prints.
pub(crate) fn transport(error: NetError) -> PieceError {
    PieceError::Transport(match error {
        NetError::Transport(inner) => NetError::Transport(inner.without_url()),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_is_read_in_the_forms_servers_write() {
        assert_eq!(
            content_range("bytes 800-1799/5000"),
            Some((800, 1799, Some(5000)))
        );
        assert_eq!(content_range("bytes 0-0/*"), Some((0, 0, None)));
        assert_eq!(content_range(" bytes  5-9/10 "), Some((5, 9, Some(10))));
        assert_eq!(content_range("bytes */5000"), None);
        assert_eq!(content_range("items 0-9/10"), None);
        assert_eq!(content_range("bytes 0-9"), None);
        assert_eq!(content_range("bytes a-b/10"), None);
    }

    #[test]
    fn web_pages_are_told_by_their_type() {
        for page in [
            "text/html",
            "Text/HTML; charset=utf-8",
            "application/xhtml+xml",
        ] {
            assert!(names_a_web_page(page), "{page}");
        }
        for media in ["video/mp4", "", "application/octet-stream", "text/plain"] {
            assert!(!names_a_web_page(media), "{media}");
        }
    }

    #[test]
    fn a_proxy_is_tried_again_unless_it_wants_another_login() {
        for (failure, again) in [
            (ProxyFailure::Unreachable, true),
            (ProxyFailure::LoginRequired, false),
        ] {
            let error = NetError::Proxy {
                failure,
                proxy: Box::new("http://proxy.example:3128".parse().unwrap()),
                source: None,
            };
            let refused = refused(PieceId::Init, error);
            assert_eq!(matches!(refused, Failure::Retry(_)), again, "{failure:?}");
        }
    }
}
