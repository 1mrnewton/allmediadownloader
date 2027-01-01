//! Reading the segment index of a file, so that it can be fetched in pieces.

use allmedia_dash::{SegmentBase, SegmentIndex, read_sidx};
use allmedia_hls::ByteRange;

use crate::{
    FetchOptions, PieceError, PieceId, StreamError,
    answer::{Failure, Retries, expect, is_web_page, refused, transport, with_retries},
    crowd::Crowd,
    request::Sender,
};

/// The longest index that is read, in bytes. One entry takes twelve, and
/// there can be 65 535 of them.
const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;

/// What there is to go by when a file is to be cut up.
#[derive(Debug)]
pub(super) enum Index {
    Read(SegmentIndex),
    /// There is none, and the file is to be fetched whole.
    None,
    /// It did not come, for a reason that may pass. The file can be fetched
    /// whole, but the pieces an earlier fetch left are worth nothing then.
    Unreached(StreamError),
}

/// Reads the index of `file`. `first` is the segment the file begins with: a
/// link that has run out is told as that one's.
///
/// # Errors
///
/// Only when the link has run out or the server wants to be left alone: the
/// whole file would not come either.
pub(super) async fn read(
    sender: &Sender,
    file: &SegmentBase,
    first: PieceId,
    options: &FetchOptions,
) -> Result<Index, StreamError> {
    let Some(range) = file.index_range else {
        return Ok(Index::None);
    };
    if range.length == 0 || range.length > MAX_INDEX_BYTES {
        return Ok(Index::None);
    }
    let range = ByteRange {
        length: range.length,
        offset: range.offset,
    };
    let crowd = Crowd::default();
    let retries = Retries {
        most: options.piece_retries,
        delay: options.retry_delay,
        stop: &options.cancel,
        crowd: &crowd,
    };
    let part = with_retries(
        first,
        retries,
        || 0,
        |turn| {
            // There is nobody else whose turn it could be.
            drop(turn);
            read_part(sender, file, range, first, options)
        },
    );
    let (bytes, size) = match part.await {
        Ok(part) => part,
        Err(StreamError::Piece { cause, .. }) if !is_passing(&cause) => return Ok(Index::None),
        Err(StreamError::Piece { tries, cause, .. }) => {
            return Ok(Index::Unreached(StreamError::Index { tries, cause }));
        }
        // A server that asks for a long wait is not asked for the file either.
        Err(error @ StreamError::RateLimited { wait: None, .. }) => {
            return Ok(Index::Unreached(error));
        }
        Err(error) => return Err(error),
    };
    let Ok(index) = read_sidx(&bytes, range.offset) else {
        return Ok(Index::None);
    };
    // An index of some other version of the file ends somewhere else, and
    // going by it would leave out media without a word.
    let end = index.references.last().map(|piece| piece.range.end());
    if size.is_some() && size != end {
        return Ok(Index::None);
    }
    Ok(Index::Read(index))
}

/// A failure of the moment. Any other says that the index is not there.
fn is_passing(cause: &PieceError) -> bool {
    match cause {
        PieceError::Transport(_) => true,
        // 501: the server does not know how, and will not a moment later.
        PieceError::Status(501) => false,
        PieceError::Status(status) => *status >= 500 || matches!(status, 408 | 429),
        _ => false,
    }
}

/// One try: the bytes in `range`, and the size of the whole file when the
/// server says it.
async fn read_part(
    sender: &Sender,
    file: &SegmentBase,
    range: ByteRange,
    first: PieceId,
    options: &FetchOptions,
) -> Result<(Vec<u8>, Option<u64>), Failure> {
    let _connection = options.connection().await;
    options.consume(0).await;
    let request = sender.piece(&file.url, Some(range));
    let mut response = match sender.send(request).await {
        Ok(response) => response,
        Err(error) => {
            return Err(match refused(sender, first, error) {
                // Asking again would not help.
                Failure::Retry(cause) if !is_passing(&cause) => Failure::Final(cause),
                failure => failure,
            });
        }
    };
    if is_web_page(&response) {
        return Err(Failure::Final(PieceError::WebPage));
    }
    let expected = expect(Some(range), &response, range.length)?;
    let mut bytes = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => return Err(Failure::Retry(transport(error))),
        };
        if (bytes.len() + chunk.len()) as u64 > expected.most {
            return Err(Failure::Final(PieceError::TooLarge {
                limit: expected.most,
            }));
        }
        options.consume(chunk.len() as u64).await;
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != range.length {
        return Err(Failure::Retry(PieceError::Short {
            expected: range.length,
            received: bytes.len() as u64,
        }));
    }
    Ok((bytes, expected.file))
}
