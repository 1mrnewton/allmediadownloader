//! What a server answers to the request for a piece: the checks before its
//! bytes are read, and what is worth another try.

use std::time::Duration;

use allmedia_hls::ByteRange;
use allmedia_net::{
    NetError, NetResponse, ProxyFailure, RetryPolicy, StatusCode,
    header::{CONTENT_RANGE, CONTENT_TYPE},
};

use crate::{
    Cancel, PieceError, PieceId, StreamError,
    crowd::{Crowd, Turn},
    error::server_only,
    request::Sender,
};

/// The longest wait before a piece is asked for again.
pub(crate) const LONGEST_RETRY_DELAY: Duration = Duration::from_secs(10);

/// How one try at a piece failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Worth another try.
    Retry(PieceError),
    /// The server turned the request away with 429 or 503, and did not ask for a
    /// wait that is too long to sit out.
    Busy(NetError),
    /// This piece will not come, however often it is asked for.
    Final(PieceError),
    /// The whole fetch ends here.
    Stop(StreamError),
}

/// The most retries of a piece that the server says it does not have.
const RETRIES_OF_MISSING: u32 = 3;

/// How often something is tried again: see [`with_retries`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Retries<'a> {
    /// `retries`.
    pub(crate) most: u32,
    pub(crate) delay: Duration,
    pub(crate) stop: &'a Cancel,
    pub(crate) crowd: &'a Crowd,
}

/// Makes `attempt` until it succeeds, fails for good, or has been repeated
/// `retries` times in a row without getting any further. `reached` says how
/// far it is: a failure after more than ever before counts as the first one.
/// The wait before a repeat starts at `delay` and doubles. `stop` ends that
/// wait, and only that: an attempt watches it by itself.
///
/// That is for a server that is away. One that is there and says that it has
/// no such piece is asked only a few times. And one that turns requests away
/// is asked by one for the whole `crowd`, for as long as that has an answer
/// now and then: an attempt gets the [`Turn`] for it, if it is that one.
pub(crate) async fn with_retries<T, F>(
    piece: PieceId,
    Retries {
        most: retries,
        delay,
        stop,
        crowd,
    }: Retries<'_>,
    reached: impl Fn() -> u64,
    mut attempt: impl FnMut(Option<Turn>) -> F,
) -> Result<T, StreamError>
where
    F: Future<Output = Result<T, Failure>>,
{
    let mut turn = None;
    let mut tries = 0;
    let mut furthest = reached();
    // In a row, and how many of those said that there is no such piece.
    let (mut failures, mut missing) = (0, 0);
    loop {
        tries += 1;
        let had_turn = turn.is_some();
        let (cause, may_pass) = match attempt(turn.take()).await {
            Ok(done) => return Ok(done),
            Err(Failure::Stop(error)) => return Err(error),
            Err(Failure::Busy(answer)) => {
                if crowd.refused(had_turn, retries, &answer) {
                    return Err(turned_away(piece, tries, &answer));
                }
                tokio::select! {
                    biased;
                    () = stop.cancelled() => return Err(StreamError::Cancelled),
                    next = crowd.turn(delay) => turn = Some(next),
                }
                continue;
            }
            Err(Failure::Retry(cause)) => (cause, true),
            Err(Failure::Final(cause)) => (cause, false),
        };
        // Only more than ever before counts, or a piece that starts over could
        // go on like that for ever.
        let now = reached();
        if now > furthest {
            furthest = now;
            (failures, missing) = (0, 0);
        }
        failures += 1;
        missing += u32::from(says_missing(&cause));
        if !may_pass || failures > retries || missing > retries.min(RETRIES_OF_MISSING) {
            return Err(StreamError::Piece {
                piece,
                tries,
                cause,
            });
        }
        let doubled = delay.saturating_mul(2u32.saturating_pow(failures - 1));
        tokio::select! {
            biased;
            () = stop.cancelled() => return Err(StreamError::Cancelled),
            () = tokio::time::sleep(doubled.min(LONGEST_RETRY_DELAY)) => {}
        }
    }
}

/// The end for a piece whose server turns requests away and names no time.
pub(crate) fn turned_away(piece: PieceId, tries: u32, answer: &NetError) -> StreamError {
    match answer.status() {
        Some(status) if status != StatusCode::TOO_MANY_REQUESTS => StreamError::Piece {
            piece,
            tries,
            cause: PieceError::Status(status.as_u16()),
        },
        _ => StreamError::RateLimited {
            wait: None,
            answer: server_only(answer),
        },
    }
}

/// Whether the server answered, and had no piece to give.
fn says_missing(cause: &PieceError) -> bool {
    match cause {
        PieceError::Status(status) => {
            let status = StatusCode::from_u16(*status);
            !status.is_ok_and(RetryPolicy::is_retryable_status)
        }
        PieceError::Empty => true,
        // It sends the client round in circles.
        PieceError::Transport(NetError::Transport(error)) => error.is_redirect(),
        _ => false,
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

/// Whether a server says with this that it is asked too much.
pub(crate) fn is_busy(error: &NetError) -> bool {
    matches!(
        error.status(),
        Some(StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE)
    )
}

/// A request that `sender` sent and that ended without a usable answer.
pub(crate) fn refused(sender: &Sender, piece: PieceId, error: NetError) -> Failure {
    if error.is_link_expired() {
        return Failure::Stop(StreamError::expired(Some(piece), error));
    }
    if let Some(wait) = sender.long_wait(&error) {
        return Failure::Stop(StreamError::RateLimited {
            wait: Some(wait),
            answer: server_only(&error),
        });
    }
    match error {
        error if is_busy(&error) => Failure::Busy(error),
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
    use std::cell::Cell;

    use allmedia_net::{Net, NetConfig};

    use super::*;
    use crate::StreamRequest;

    /// The cause of a failure, and the bytes that are there after it.
    type Step = (fn() -> PieceError, u64);

    /// Tries a piece that fails like this, one step after the other. Returns
    /// the tries it took, and whether it came in the end.
    async fn tried(steps: &[Step], retries: u32) -> (usize, bool) {
        let (at, bytes) = (Cell::new(0), Cell::new(0));
        let (stop, crowd) = (Cancel::new(), Crowd::default());
        let result = with_retries(
            PieceId::Init,
            Retries {
                most: retries,
                delay: Duration::ZERO,
                stop: &stop,
                crowd: &crowd,
            },
            || bytes.get(),
            |_| {
                let step = steps.get(at.replace(at.get() + 1));
                bytes.set(step.map_or(bytes.get(), |step| step.1));
                async move { step.map_or(Ok(()), |step| Err(Failure::Retry(step.0()))) }
            },
        );
        let result = result.await;
        if let Err(StreamError::Piece { tries, .. }) = &result {
            assert_eq!(*tries as usize, at.get());
        }
        (at.get(), result.is_ok())
    }

    #[tokio::test]
    async fn only_failures_in_a_row_without_a_new_byte_count() {
        let away: fn() -> PieceError = || PieceError::Status(500);
        let gone: fn() -> PieceError = || PieceError::Status(404);
        assert_eq!(tried(&[(away, 0); 5], 5).await, (6, true));
        assert_eq!(tried(&[(away, 0); 6], 5).await, (6, false));
        // Every try brings something.
        let steps: Vec<_> = (1..=40).map(|bytes| (away, bytes)).collect();
        assert_eq!(tried(&steps, 2).await, (41, true));
        // The same bytes again and again are nothing new.
        let steps: Vec<_> = (0..40).map(|step| (away, step % 2 * 100)).collect();
        assert_eq!(tried(&steps, 2).await, (4, false));
        // A piece that is not there is not waited for that long, but a server
        // that was away before does not count for it.
        assert_eq!(tried(&[(gone, 0); 9], 8).await, (4, false));
        assert_eq!(tried(&[(gone, 0); 9], 1).await, (2, false));
        let steps = [[(away, 0); 5].as_slice(), &[(gone, 0); 3]].concat();
        assert_eq!(tried(&steps, 8).await, (9, true));
    }

    fn busy(status: StatusCode) -> Failure {
        Failure::Busy(NetError::Status {
            status,
            url: Box::new("http://media.example/seg-1.ts?sig=s3cr3t".parse().unwrap()),
            retry_after: None,
        })
    }

    /// Four pieces of one fetch, whose server turns every request away.
    /// Returns how many were made, and how the first ended.
    async fn crowded(status: StatusCode, retries: u32) -> (usize, StreamError) {
        let (stop, crowd, asked) = (Cancel::new(), Crowd::default(), Cell::new(0));
        let piece = |index| {
            let retries = Retries {
                most: retries,
                delay: Duration::from_millis(250),
                stop: &stop,
                crowd: &crowd,
            };
            let attempt = |_| {
                asked.set(asked.get() + 1);
                async { Err::<(), _>(busy(status)) }
            };
            with_retries(PieceId::Segment(index), retries, || 0, attempt)
        };
        let ended = tokio::select! {
            ended = piece(0) => ended,
            ended = piece(1) => ended,
            ended = piece(2) => ended,
            ended = piece(3) => ended,
        };
        (asked.get(), ended.unwrap_err())
    }

    #[tokio::test(start_paused = true)]
    async fn one_asks_for_all_when_a_server_turns_requests_away() {
        let (asked, ended) = crowded(StatusCode::TOO_MANY_REQUESTS, 6).await;
        assert_eq!(asked, 4 + 2);
        assert!(matches!(ended, StreamError::RateLimited { wait: None, .. }));
        assert_eq!(ended.to_string(), "media.example is limiting downloads");
        assert!(!format!("{ended:?}").contains("s3cr3t"), "{ended:?}");

        let (asked, ended) = crowded(StatusCode::SERVICE_UNAVAILABLE, 1).await;
        assert_eq!(asked, 4 + 1);
        let text = ended.to_string();
        assert!(text.ends_with("the server answered 503"), "{text}");
    }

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
        let net = Net::new(&NetConfig::default()).unwrap();
        let request = StreamRequest::new("http://media.example/a.m3u8".parse().unwrap());
        let sender = Sender::new(&net, &request).unwrap();
        for (failure, again) in [
            (ProxyFailure::Unreachable, true),
            (ProxyFailure::LoginRequired, false),
        ] {
            let error = NetError::Proxy {
                failure,
                proxy: Box::new("http://proxy.example:3128".parse().unwrap()),
                source: None,
            };
            let refused = refused(&sender, PieceId::Init, error);
            assert_eq!(matches!(refused, Failure::Retry(_)), again, "{failure:?}");
        }
    }
}
