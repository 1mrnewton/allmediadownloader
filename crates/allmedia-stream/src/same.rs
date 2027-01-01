//! Whether another link leads to the stream whose pieces are in a folder.
//!
//! A piece on disk is known by its name and by the caller's word for what the
//! stream is ([`StreamRequest::identity`]), never by what is in it. Two videos
//! of one site often name their pieces alike. Whoever has a link from
//! somewhere else asks here before that word is given for it, so that no piece
//! of the one ends up among those of the other.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use allmedia_hls::{ByteRange, Decrypter};
use allmedia_net::{Net, NetError, NetResponse};

use crate::{
    FetchOptions, PieceError, PieceId, StreamError, StreamRequest,
    aes::Aes128,
    answer::{Failure, expect, refused, transport, turned_away},
    aside::aside,
    fetch::read_playlist,
    parts::{self, part_name},
    pieces::{Layout, Piece},
    request::Sender,
    state,
    work::file_size,
};

/// The most bytes that are compared of one piece. A whole number of blocks.
const SAMPLE: u64 = 64 * 1024;
/// The length of an AES block.
const BLOCK: u64 = 16;

/// What a folder holds of the stream that a link leads to: see [`holds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// Nothing that tells one video from another: no piece, or only the
    /// initialization section, which this stream has too. Many videos of a site
    /// have the same one.
    Nothing,
    /// Its pieces are pieces of this stream, and a fetch goes on with all of
    /// them.
    Same {
        /// How many pieces the stream has: as many as
        /// [`Progress::pieces_total`](crate::Progress::pieces_total) said of
        /// the one that was fetched.
        pieces: usize,
    },
    /// It has pieces that are not of this stream, or that a fetch would give
    /// up.
    Another,
}

/// Looks whether the pieces that an earlier fetch left in `folder` are pieces
/// of the media playlist at `request.url`. `request` has the
/// [`identity`](StreamRequest::identity) of that fetch, and `options` say as
/// for [`fetch`](crate::fetch) what may be asked for.
///
/// All of them have to be in the playlist, at the same places. Then the ends of
/// two are asked for, up to 64 KiB each, and compared with what is on disk: of
/// the last complete segment, where two videos that begin alike have gone apart
/// the longest, and of one in the middle. A piece under AES-128 is decrypted
/// for that, as [`Aes128`] does it.
///
/// Changes nothing, and does not claim the folder: no fetch may be running in
/// it.
///
/// # Errors
///
/// Those of [`fetch`](crate::fetch) for a playlist or a piece that can't be
/// had. Nothing is tried again.
pub async fn holds(
    net: &Net,
    request: &StreamRequest,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Held, StreamError> {
    let sender = Sender::new(net, request)?;
    let layout = read_playlist(&sender, request, options).await?;
    compare(&sender, layout, folder, options).await
}

/// The part of [`holds`] for a stream whose pieces are known.
pub(crate) async fn compare(
    sender: &Sender,
    layout: Layout,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Held, StreamError> {
    let folder = folder.to_owned();
    let pieces = layout.pieces.len();
    let samples = match aside(move |_| look(&folder, layout.pieces)).await? {
        Found::Nothing => return Ok(Held::Nothing),
        Found::Others => return Ok(Held::Another),
        Found::Pieces(samples) => samples,
    };
    let is_init = |sample: &Sample| sample.piece.id == PieceId::Init;
    let is_init_alone = samples.iter().all(is_init);
    let aes = Aes128::of(sender.clone());
    for sample in samples {
        if !sample.is_served(sender, &aes, options).await? {
            return Ok(Held::Another);
        }
    }
    Ok(match is_init_alone {
        true => Held::Nothing,
        false => Held::Same { pieces },
    })
}

/// What is in a folder.
enum Found {
    Nothing,
    /// Pieces that the stream doesn't have.
    Others,
    /// Pieces that it has, by their names. These are to be compared.
    Pieces(Vec<Sample>),
}

/// One piece on disk.
struct OnDisk {
    index: usize,
    /// How much of it is there.
    bytes: u64,
    /// How long it is as the server sends it, if it is not complete. Then what
    /// is there is as it was sent, too.
    sent: Option<u64>,
}

/// Lists what is in `folder`, and reads what is to be compared. Blocks.
fn look(folder: &Path, pieces: Vec<Piece>) -> Result<Found, StreamError> {
    let failed = |name: &str, error| StreamError::io(folder.join(name), error);
    let mut complete = state::load(folder).map_err(|e| failed(state::FILE_NAME, e))?;
    complete.retain(|name, entry| file_size(&folder.join(name)) == Some(entry.size));
    let mut begun = parts::load(folder).map_err(|e| failed(parts::FILE_NAME, e))?;
    begun.retain(|name, _| !complete.contains_key(name));
    if complete.is_empty() && begun.is_empty() {
        return Ok(Found::Nothing);
    }

    let (mut whole, mut parts) = (Vec::new(), Vec::new());
    for (index, piece) in pieces.iter().enumerate() {
        if let Some(entry) = complete.get(&piece.name)
            && entry.identity == piece.identity
        {
            let (bytes, sent) = (entry.size, None);
            complete.remove(&piece.name);
            whole.push(OnDisk { index, bytes, sent });
        } else if let Some(part) = begun.get(&piece.name)
            && part.identity == piece.identity
            && piece.range.is_none_or(|range| range.length == part.total)
        {
            let (bytes, sent) = (part.bytes, Some(part.total));
            begun.remove(&piece.name);
            parts.push(OnDisk { index, bytes, sent });
        }
    }
    if !complete.is_empty() || !begun.is_empty() {
        return Ok(Found::Others);
    }
    let samples = to_compare(whole, parts, |index| pieces[index].id == PieceId::Init);
    let read = |found: OnDisk| Sample::read(folder, &pieces[found.index], &found);
    let samples = samples.into_iter().map(read).collect::<Result<_, _>>()?;
    Ok(Found::Pieces(samples))
}

/// Which of the pieces on disk tell most about the stream, by their places in
/// it. Many videos of one site have the same initialization section, so that
/// one counts only when there is nothing else.
fn to_compare(
    whole: Vec<OnDisk>,
    mut parts: Vec<OnDisk>,
    is_init: impl Fn(usize) -> bool,
) -> Vec<OnDisk> {
    let (inits, mut segments): (Vec<_>, Vec<_>) =
        whole.into_iter().partition(|piece| is_init(piece.index));
    if let Some(last) = segments.pop() {
        let middle = segments.len() / 2;
        let middle = segments.into_iter().nth(middle);
        return [Some(last), middle].into_iter().flatten().collect();
    }
    parts.sort_by_key(|part| (is_init(part.index), std::cmp::Reverse(part.bytes)));
    parts.into_iter().chain(inits).take(2).collect()
}

/// The end of what is on disk of a piece.
struct Sample {
    piece: Piece,
    /// The piece is encrypted at the server and plain on disk.
    is_decrypted: bool,
    /// Where `bytes` begin in the piece.
    start: u64,
    bytes: Vec<u8>,
    /// How much of the piece is on disk.
    there: u64,
    /// See [`OnDisk::sent`].
    sent: Option<u64>,
}

impl Sample {
    /// Blocks.
    fn read(folder: &Path, piece: &Piece, found: &OnDisk) -> Result<Self, StreamError> {
        let is_decrypted = piece.key.is_some() && found.sent.is_none();
        let path: PathBuf = folder.join(match found.sent {
            Some(_) => part_name(&piece.name),
            None => piece.name.clone(),
        });
        // Only whole blocks can be decrypted. What follows the last one is
        // in a block with the padding.
        let end = match is_decrypted {
            true => found.bytes / BLOCK * BLOCK,
            false => found.bytes,
        };
        let start = end.saturating_sub(SAMPLE);
        let mut bytes = Vec::new();
        let read = File::open(&path).and_then(|mut file| {
            file.seek(SeekFrom::Start(start))?;
            file.take(end - start).read_to_end(&mut bytes)
        });
        read.map_err(|error| StreamError::io(&path, error))?;
        Ok(Self {
            piece: piece.clone(),
            is_decrypted,
            start,
            bytes,
            there: found.bytes,
            sent: found.sent,
        })
    }

    /// Whether the server has these bytes at this place.
    async fn is_served(
        &self,
        sender: &Sender,
        aes: &Aes128,
        options: &FetchOptions,
    ) -> Result<bool, StreamError> {
        if self.bytes.is_empty() {
            return Ok(false);
        }
        // The block before the first is what that one is decrypted with.
        let before = match self.is_decrypted && self.start > 0 {
            true => BLOCK,
            false => 0,
        };
        let from = self.start - before;
        let length = self.bytes.len() as u64 + before;
        let Some(sent) = self.ask(sender, from, length, options).await? else {
            return Ok(false);
        };
        let Some(key) = self.piece.key.as_ref().filter(|_| self.is_decrypted) else {
            return Ok(sent == self.bytes);
        };
        let failed = |error| self.failed(PieceError::Decrypt(Box::new(error)));
        let known = aes.key(&key.uri).await.map_err(failed)?;
        let (iv, blocks) = match sent.split_first_chunk() {
            Some((iv, blocks)) if before > 0 => (*iv, blocks),
            _ => (key.iv, &sent[..]),
        };
        let mut decrypter = Decrypter::new(&known, iv);
        let mut plain = Vec::with_capacity(sent.len());
        decrypter.update(blocks, &mut plain);
        // It holds the last block back, as it may be padding. This isn't.
        decrypter.update(&[0], &mut plain);
        Ok(plain == self.bytes)
    }

    /// The `length` bytes from `from` on of the piece as the server sends it.
    /// `None` if it has no such bytes, or if the piece is of another size.
    async fn ask(
        &self,
        sender: &Sender,
        from: u64,
        length: u64,
        options: &FetchOptions,
    ) -> Result<Option<Vec<u8>>, StreamError> {
        let most = options.limits.max_piece_bytes;
        let range = ByteRange {
            offset: self.piece.range.map_or(0, |range| range.offset) + from,
            length,
        };
        let _connection = options.connection().await;
        let request = sender.piece(&self.piece.url, Some(range));
        let response = match sender.send(request).await {
            Ok(response) => response,
            Err(NetError::Status { status, .. }) if status.as_u16() == 416 => return Ok(None),
            Err(error) => return self.ended(refused(sender, self.piece.id, error)),
        };
        // A server that sends no parts sends the whole file.
        let is_whole = response.status().as_u16() == 200 && self.piece.range.is_none();
        let (skip, file) = if is_whole {
            (from, response.content_length())
        } else {
            match expect(Some(range), &response, most) {
                Ok(expected) => (0, expected.file),
                Err(failure) => return self.ended(failure),
            }
        };
        // Of a piece that is a part of a file, that size is the range's.
        let size = match self.piece.range {
            Some(range) => Some(range.length),
            None => file,
        };
        if size.is_some_and(|size| !self.is_size(size)) || skip > most {
            return Ok(None);
        }
        self.receive(response, skip, length).await
    }

    /// Whether the piece on disk can be one of `size` bytes at the server.
    fn is_size(&self, size: u64) -> bool {
        match self.sent {
            Some(sent) => size == sent,
            // With padding, or without: some servers leave it out.
            None if self.is_decrypted => {
                size == self.there || size == (self.there / BLOCK + 1) * BLOCK
            }
            None => size == self.there,
        }
    }

    /// `length` bytes of an answer after the first `skip`.
    async fn receive(
        &self,
        mut response: NetResponse,
        mut skip: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, StreamError> {
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        let mut bytes = Vec::new();
        while bytes.len() < length {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => return Ok(None),
                Err(error) => return Err(self.failed(transport(error))),
            };
            let skipped = skip.min(chunk.len() as u64);
            skip -= skipped;
            // No longer than the chunk.
            let wanted = &chunk[skipped as usize..];
            bytes.extend_from_slice(&wanted[..wanted.len().min(length - bytes.len())]);
        }
        Ok(Some(bytes))
    }

    /// An answer that is of no use: it is about other bytes, or an error.
    fn ended<T>(&self, failure: Failure) -> Result<Option<T>, StreamError> {
        match failure {
            Failure::Stop(error) => Err(error),
            Failure::Busy(answer) => Err(turned_away(self.piece.id, 1, &answer)),
            Failure::Retry(PieceError::Short { .. })
            | Failure::Final(PieceError::Range(_) | PieceError::TooLarge { .. }) => Ok(None),
            Failure::Retry(cause) | Failure::Final(cause) => Err(self.failed(cause)),
        }
    }

    fn failed(&self, cause: PieceError) -> StreamError {
        StreamError::Piece {
            piece: self.piece.id,
            tries: 1,
            cause,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_segment_and_one_in_the_middle_are_compared() {
        let piece = |index| OnDisk {
            index,
            bytes: 10 * index as u64,
            sent: None,
        };
        // The piece at 0 is an initialization section.
        let chosen = |whole: &[usize], parts: &[usize]| {
            let list = |places: &[usize]| places.iter().copied().map(piece).collect();
            let chosen = to_compare(list(whole), list(parts), |index| index == 0);
            chosen.iter().map(|piece| piece.index).collect::<Vec<_>>()
        };
        assert_eq!(chosen(&[0, 1, 2, 3, 4, 5], &[6]), [5, 3]);
        assert_eq!(chosen(&[0, 1, 2], &[]), [2, 1]);
        assert_eq!(chosen(&[0, 4], &[1, 5]), [4]);
        // The longest beginnings, and what all videos may share at last.
        assert_eq!(chosen(&[0], &[1, 3, 2]), [3, 2]);
        assert_eq!(chosen(&[0], &[1]), [1, 0]);
        assert_eq!(chosen(&[], &[0, 1]), [1, 0]);
        assert_eq!(chosen(&[0], &[]), [0]);
    }
}
