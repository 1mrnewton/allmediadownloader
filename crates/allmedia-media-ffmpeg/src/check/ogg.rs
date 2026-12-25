//! Ogg pages: is there one after the other, to the end of the file, and is
//! each what it was when it was written.
//!
//! ffmpeg looks for the next page when something else comes. It drops one
//! whose checksum is wrong, a second of sound mostly, and calls the rest a
//! success.

use std::io::{Read, Seek};

use super::{Bytes, Fault, SCRAP, crc::crc};

const MARK: &[u8] = b"OggS";

/// What comes before the list of lengths, and the most there is with it.
const HEADER: usize = 27;
const LONGEST_HEADER: usize = HEADER + 255;

/// Where in the header the checksum of the page is.
const CHECKSUM: std::ops::Range<usize> = 22..26;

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
            let page = page(header).ok_or(Fault::CutShort)?;
            let end = at + page as u64;
            if end > len {
                return Err(Fault::CutShort);
            }
            if !is_sound(bytes.at(at, page)?) {
                let goes_on = end == len || starts(bytes.at(end, MARK.len())?);
                return Err(Fault::Broken {
                    from: at,
                    to: end,
                    goes_on,
                });
            }
            at = end;
            continue;
        }
        let nothing = Fault::Broken {
            from: at,
            to: len.min(at + MARK.len() as u64),
            goes_on: false,
        };
        if in_pieces {
            return Err(nothing);
        }
        let near = bytes.at(at, scrap + MARK.len())?;
        match near.windows(MARK.len()).position(|bytes| bytes == MARK) {
            Some(skip) => at += skip as u64,
            None if at > 0 && len - at <= SCRAP => break,
            None => return Err(nothing),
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

/// Whether a page is what its checksum says. That is made with zeros in its
/// own place.
fn is_sound(page: &[u8]) -> bool {
    let (Some(before), Some(checksum), Some(after)) = (
        page.get(..CHECKSUM.start),
        page.get(CHECKSUM),
        page.get(CHECKSUM.end..),
    ) else {
        return false;
    };
    let found = crc(crc(crc(0, before), &[0; 4]), after);
    checksum == found.to_le_bytes()
}

#[cfg(test)]
pub(super) mod tests {
    use super::{super::bytes::tests::bytes, *};

    pub(crate) fn pages(count: usize) -> Vec<u8> {
        let mut one = [&b"OggS\0\0"[..], &[0; 20], &[3, 255, 255, 10], &[7; 520]].concat();
        let checksum = crc(0, &one).to_le_bytes();
        one[CHECKSUM].copy_from_slice(&checksum);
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
            assert!(matches!(found, Err(Fault::Broken { .. })), "{found:?}");
        }

        let mut hole = file.clone();
        hole[at..at + 5000].fill(0);
        let found = look_at(&hole);
        assert!(matches!(found, Err(Fault::Broken { from, .. }) if from == at as u64));
        assert!(matches!(
            look_at(&[9; 50]),
            Err(Fault::Broken { from: 0, .. })
        ));
    }

    #[test]
    fn wrong_bytes_inside_a_page() {
        let file = pages(50);
        let page = pages(1).len();
        assert!(is_sound(&file[..page]));
        for place in [4, 22, 25, 27, 30, 100, page - 1] {
            let mut bad = file.clone();
            bad[20 * page + place] ^= 1;
            for in_pieces in [false, true] {
                let found = look(&mut bytes(&bad), 0, in_pieces);
                assert!(
                    matches!(found, Err(Fault::Broken { from, .. }) if from == 20 * page as u64),
                    "{place}: {found:?}"
                );
            }
        }
        let mut blank = file.clone();
        blank[20 * page + 50..20 * page + 400].fill(0);
        assert!(look_at(&blank).is_err());
        assert!(!is_sound(b"OggS"));
    }
}
