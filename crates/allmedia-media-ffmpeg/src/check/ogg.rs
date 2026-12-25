//! Ogg pages: is there one after the other, to the end of the file.
//!
//! ffmpeg looks for the next page when something else comes, and says
//! nothing of what it passed over.

use std::io::{Read, Seek};

use super::{Bytes, Fault, SCRAP};

const MARK: &[u8] = b"OggS";

/// What comes before the list of lengths, and the most there is with it.
const HEADER: usize = 27;
const LONGEST_HEADER: usize = HEADER + 255;

/// Whether a page starts here.
pub(super) fn starts(head: &[u8]) -> bool {
    head.starts_with(MARK)
}

/// Goes through a file from `at` on, or through the pieces of a stream laid
/// end to end, which may be cut anywhere. A file may have a few bytes of
/// something else here and there, as other programs' tags. In pieces that
/// would be a whole piece that is something else.
pub(super) fn look(
    bytes: &mut Bytes<'_, impl Read + Seek>,
    mut at: u64,
    in_pieces: bool,
) -> Result<(), Fault> {
    let len = bytes.len();
    let scrap = usize::try_from(SCRAP).unwrap_or(usize::MAX);
    while at < len {
        let header = bytes.at(at, LONGEST_HEADER)?;
        if starts(header) {
            let end = page(header).map(|page| at + page as u64);
            at = end.filter(|end| *end <= len).ok_or(Fault::CutShort)?;
            continue;
        }
        if in_pieces {
            return Err(Fault::Damaged(at));
        }
        let near = bytes.at(at, scrap + MARK.len())?;
        match near.windows(MARK.len()).position(|bytes| bytes == MARK) {
            Some(skip) => at += skip as u64,
            None if at > 0 && len - at <= SCRAP => break,
            None => return Err(Fault::Damaged(at)),
        }
    }
    Ok(())
}

/// How long a page is, from its header; `None` when that is cut off.
fn page(header: &[u8]) -> Option<usize> {
    let count = usize::from(*header.get(HEADER - 1)?);
    let lengths = header.get(HEADER..HEADER + count)?;
    let body: usize = lengths.iter().map(|len| usize::from(*len)).sum();
    Some(HEADER + count + body)
}

#[cfg(test)]
pub(super) mod tests {
    use super::{super::bytes::tests::bytes, *};

    pub(crate) fn pages(count: usize) -> Vec<u8> {
        let one = [&b"OggS\0\0"[..], &[0; 20], &[3, 255, 255, 10], &[7; 520]].concat();
        one.repeat(count)
    }

    fn look_at(file: &[u8]) -> Result<(), Fault> {
        look(&mut bytes(file), 0, false)
    }

    #[test]
    fn page_after_page() {
        let file = pages(50);
        assert!(look_at(&file).is_ok());
        assert!(look(&mut bytes(&file), 0, true).is_ok());
        for keep in [file.len() - 1, file.len() - 530, file.len() - 545] {
            let cut = look_at(&file[..keep]);
            assert!(matches!(cut, Err(Fault::CutShort)), "{keep}: {cut:?}");
        }
    }

    #[test]
    fn holes_and_scraps() {
        let file = pages(50);
        let at = pages(20).len();
        let some = [&file[..at], b"TAG of some other program", &file[at..]].concat();
        assert!(look_at(&some).is_ok());
        assert!(look_at(&[&file[..], &[0; 128]].concat()).is_ok());
        // Between two pieces nothing is a trifle.
        for file in [some, [&file[..], b"Gone"].concat()] {
            let found = look(&mut bytes(&file), 0, true);
            assert!(matches!(found, Err(Fault::Damaged(_))), "{found:?}");
        }

        let mut hole = file.clone();
        hole[at..at + 5000].fill(0);
        let found = look_at(&hole);
        assert!(matches!(found, Err(Fault::Damaged(where_)) if where_ == at as u64));
        assert!(matches!(look_at(&[9; 50]), Err(Fault::Damaged(0))));
    }
}
