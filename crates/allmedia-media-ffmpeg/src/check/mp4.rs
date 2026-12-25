//! MP4 boxes, as far as three questions need them: is the file whole, is it
//! encrypted, does it describe its streams.

use std::io::{self, Read, Seek, SeekFrom};

use super::Fault;

/// Boxes an MP4 file or a piece of a stream can begin with.
const FIRST: &[&[u8; 4]] = &[
    b"ftyp", b"styp", b"moov", b"moof", b"mdat", b"sidx", b"emsg", b"prft", b"free", b"skip",
    b"wide", b"pssh", b"uuid", b"pnot", b"meta",
];

/// Sample entries of protected streams: common encryption's, then the ones
/// older stores used.
const PROTECTED: &[&[u8; 4]] = &[
    b"encv", b"enca", b"encs", b"enct", b"encm", b"encu", b"drmi", b"drms",
];

/// Whether a file that starts like this is MP4.
pub(super) fn starts(head: &[u8]) -> bool {
    head.get(4..8)
        .is_some_and(|name| FIRST.iter().any(|first| name == *first))
}

/// Whether this could be the beginning of a box at all: the name is in
/// letters, whatever it is.
pub(super) fn might_start(head: &[u8]) -> bool {
    head.get(4..8)
        .is_some_and(|name| name.iter().all(|byte| (b' '..=b'~').contains(byte)))
}

/// What a look through the boxes tells.
#[derive(Debug, Default)]
pub(super) struct Boxes {
    /// Whether it has the part that describes the streams. A piece of a
    /// fragmented file has none of its own.
    pub(super) describes_streams: bool,
    /// Whether it has media in fragments, as a piece has.
    pub(super) fragments: bool,
}

/// Looks through the file's boxes, without reading the media.
pub(super) fn look(file: &mut (impl Read + Seek), len: u64) -> Result<Boxes, Fault> {
    let mut found = Boxes::default();
    let mut at = 0;
    while let Some(header) = header(file, at, len)? {
        if header.end > len {
            return Err(Fault::CutShort);
        }
        match &header.name {
            b"moov" => {
                found.describes_streams = true;
                descend(
                    file,
                    &header,
                    &[b"trak", b"mdia", b"minf", b"stbl", b"stsd"],
                )?;
            }
            b"moof" => found.fragments = true,
            _ => {}
        }
        at = header.end;
    }
    Ok(found)
}

struct Header {
    name: [u8; 4],
    body: u64,
    end: u64,
}

/// The header at `at`, or `None` at the end and where no box can be. `end`
/// may be past `limit`; what that means is for the caller to say.
fn header(file: &mut (impl Read + Seek), at: u64, limit: u64) -> io::Result<Option<Header>> {
    if limit.saturating_sub(at) < 8 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(at))?;
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    let [a, b, c, d, name @ ..] = bytes;
    // Bytes after the last box are none of ours: some writers leave zeros.
    if !name.iter().all(|&byte| byte >= 0x20) {
        return Ok(None);
    }
    let (size, body) = match u32::from_be_bytes([a, b, c, d]) {
        // To the end of the file.
        0 => (limit - at, 8),
        1 => {
            let mut long = [0; 8];
            if limit - at < 16 {
                return Ok(None);
            }
            file.read_exact(&mut long)?;
            (u64::from_be_bytes(long), 16)
        }
        size => (size.into(), 8),
    };
    if size < body {
        return Ok(None);
    }
    Ok(Some(Header {
        name,
        body: at + body,
        end: at.saturating_add(size),
    }))
}

/// Follows one path of nested boxes through every track, to the list of
/// sample entries at its end.
fn descend(file: &mut (impl Read + Seek), parent: &Header, path: &[&[u8; 4]]) -> Result<(), Fault> {
    let Some((next, rest)) = path.split_first() else {
        // `stsd`: a version and a count come before the entries.
        let mut at = parent.body + 8;
        while let Some(entry) = header(file, at, parent.end)? {
            if PROTECTED.iter().any(|name| entry.name == **name) {
                let name = String::from_utf8_lossy(&entry.name).into_owned();
                return Err(Fault::Protected(name));
            }
            at = entry.end;
        }
        return Ok(());
    };
    let mut at = parent.body;
    while let Some(child) = header(file, at, parent.end)? {
        if child.name == **next {
            let inside = Header {
                end: child.end.min(parent.end),
                ..child
            };
            descend(file, &inside, rest)?;
        }
        at = child.end;
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Cursor;

    use super::*;

    pub(crate) fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .expect("small")
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        out
    }

    /// A `moov` with a track for each sample entry.
    pub(crate) fn moov(entries: &[&[u8; 4]]) -> Vec<u8> {
        let tracks: Vec<u8> = entries
            .iter()
            .flat_map(|entry| {
                let mut list = vec![0, 0, 0, 0, 0, 0, 0, 1];
                list.extend(boxed(entry, &[0; 40]));
                let stbl = boxed(b"stbl", &boxed(b"stsd", &list));
                let mut minf = boxed(b"vmhd", &[0; 12]);
                minf.extend(stbl);
                boxed(b"trak", &boxed(b"mdia", &boxed(b"minf", &minf)))
            })
            .collect();
        let mut body = boxed(b"mvhd", &[0; 100]);
        body.extend(tracks);
        boxed(b"moov", &body)
    }

    fn look_at(bytes: &[u8]) -> Result<Boxes, Fault> {
        look(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn a_whole_file() {
        let mut file = boxed(b"ftyp", b"isomiso2");
        file.extend(moov(&[b"avc1", b"mp4a"]));
        file.extend(boxed(b"mdat", &[7; 1000]));
        assert!(starts(&file));
        assert!(look_at(&file).expect("sound").describes_streams);

        // Zeros at the end, and a last box that runs to the end of the file.
        let mut padded = file.clone();
        padded.extend([0; 64]);
        assert!(look_at(&padded).is_ok());
        let mut open = moov(&[b"avc1"]);
        open.extend([0, 0, 0, 0]);
        open.extend(b"mdat");
        open.extend([7; 100]);
        assert!(look_at(&open).is_ok());
    }

    #[test]
    fn a_file_that_ends_early() {
        let mut file = moov(&[b"avc1"]);
        file.extend(boxed(b"mdat", &[7; 1000]));
        for keep in [file.len() - 1, file.len() - 999] {
            assert!(
                matches!(look_at(&file[..keep]), Err(Fault::CutShort)),
                "{keep}"
            );
        }
        // A size of 64 bits.
        let mut long = 1u32.to_be_bytes().to_vec();
        long.extend(b"mdat");
        long.extend(5_000_000_000u64.to_be_bytes());
        long.extend([7; 100]);
        assert!(matches!(look_at(&long), Err(Fault::CutShort)));
    }

    #[test]
    fn a_protected_track_anywhere() {
        for entries in [
            &[b"encv"][..],
            &[b"avc1", b"enca"][..],
            &[b"mp4a", b"avc1", b"drms"][..],
        ] {
            let file = moov(entries);
            assert!(
                matches!(look_at(&file), Err(Fault::Protected(_))),
                "{entries:?}"
            );
        }
        // Clear at the start and encrypted after: two entries in one list.
        let mut list = vec![0, 0, 0, 0, 0, 0, 0, 2];
        list.extend(boxed(b"avc1", &[0; 40]));
        list.extend(boxed(b"encv", &[0; 40]));
        let stsd = boxed(b"stsd", &list);
        let minf = boxed(b"minf", &boxed(b"stbl", &stsd));
        let file = boxed(b"moov", &boxed(b"trak", &boxed(b"mdia", &minf)));
        assert!(matches!(look_at(&file), Err(Fault::Protected(_))));
    }

    #[test]
    fn a_piece_does_not_describe_its_streams() {
        let mut piece = boxed(b"styp", b"msdh");
        piece.extend(boxed(b"moof", &[0; 20]));
        piece.extend(boxed(b"mdat", &[0; 20]));
        assert!(starts(&piece));
        let boxes = look_at(&piece).expect("sound");
        assert!(boxes.fragments && !boxes.describes_streams);
    }

    #[test]
    fn nonsense_ends_the_look() {
        // Sizes that go nowhere, and boxes that claim to be longer than
        // what they are in.
        for size in [2u32, 7, 0] {
            let mut file = size.to_be_bytes().to_vec();
            file.extend(b"moov");
            file.extend([0; 50]);
            let _ = look_at(&file);
        }
        let mut inner = 0x7fff_ffffu32.to_be_bytes().to_vec();
        inner.extend(b"trak");
        inner.extend([0xff; 30]);
        assert!(look_at(&boxed(b"moov", &inner)).is_ok());
        assert!(look_at(&[]).is_ok());
        assert!(!starts(b"\0\0\0"));
        assert!(!starts(b"\0\0\0\x18junk"));
    }
}
