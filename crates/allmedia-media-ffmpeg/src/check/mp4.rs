//! MP4 boxes, as far as three questions need them: is the file whole, is it
//! encrypted, does it describe its streams.

use std::io::{Read, Seek};

use super::{Bytes, Fault, SCRAP};

/// Boxes an MP4 file or a piece of a stream can begin with.
const FIRST: &[&[u8; 4]] = &[
    b"ftyp", b"styp", b"moov", b"moof", b"mdat", b"sidx", b"emsg", b"prft", b"free", b"skip",
    b"wide", b"pssh", b"uuid", b"pnot", b"meta",
];

/// Boxes with nothing in them. One that is cut off has lost nothing.
const FILLING: &[&[u8; 4]] = &[b"free", b"skip", b"wide"];

/// Sample entries of protected streams: common encryption's, then the ones
/// older stores used.
const PROTECTED: &[&[u8; 4]] = &[
    b"encv", b"enca", b"encs", b"enct", b"encm", b"encu", b"drmi", b"drms",
];

/// Marks of encryption in a box that carries something for each sample: the
/// ways of common encryption.
const SCHEMES: &[&[u8; 4]] = &[b"cenc", b"cbc1", b"cens", b"cbcs"];

/// What common encryption has boxes of its own for, in the form it had
/// before it was a standard: what each sample was encrypted with, and what a
/// DRM system needs to hand out the key.
const OLD_SENC: [u8; 16] = [
    0xa2, 0x39, 0x4f, 0x52, 0x5a, 0x9b, 0x4f, 0x14, 0xa2, 0x44, 0x6c, 0x42, 0x7c, 0x64, 0x8d, 0xf4,
];
const OLD_PSSH: [u8; 16] = [
    0xd0, 0x8a, 0x4f, 0x18, 0x10, 0xf3, 0x4a, 0x82, 0xb6, 0xc8, 0x32, 0xd8, 0xab, 0xa1, 0x83, 0xd3,
];

/// How many boxes nobody knows may come before one that says it is MP4.
const STRANGERS: usize = 8;

/// Whether a file that starts like this is MP4.
pub(super) fn starts(head: &[u8]) -> bool {
    name_in(head).is_some_and(|name| FIRST.contains(&name))
}

/// Whether this could be the beginning of a box at all: the name is in
/// letters, whatever it is.
pub(super) fn might_start(head: &[u8]) -> bool {
    name_in(head).is_some_and(|name| name.iter().all(|byte| (b' '..=b'~').contains(byte)))
}

fn name_in(head: &[u8]) -> Option<&[u8; 4]> {
    head.get(4..)?.first_chunk()
}

/// Whether this is MP4 with some box in front that is not known here.
/// ffmpeg goes past such a box, so it has to be looked past here too, or
/// nobody would have asked whether the file is protected.
pub(super) fn starts_late(bytes: &mut Bytes<'_, impl Read + Seek>) -> Result<bool, Fault> {
    let (mut at, len) = (0, bytes.len());
    for _ in 0..STRANGERS {
        match header(bytes, at, len)? {
            Some(header) if FIRST.contains(&&header.name) => return Ok(true),
            Some(header) if header.has_a_name() && header.end < len => at = header.end,
            _ => break,
        }
    }
    Ok(false)
}

/// What a look through the boxes tells.
#[derive(Debug, Default)]
struct Boxes {
    /// Whether it has the part that describes the streams. A piece of a
    /// fragmented file has none of its own.
    describes_streams: bool,
    /// Whether its media is in fragments, or is said to be.
    fragmented: bool,
    /// Whether there is any fragment or any media.
    media: bool,
    /// Whether the last box has no length and goes on to the end.
    open: bool,
    /// Where the boxes end, when there is something after them.
    rest: Option<Rest>,
}

#[derive(Debug, Clone, Copy)]
struct Rest {
    at: u64,
    /// Whether it could be a box with a part of it missing.
    overruns: bool,
}

/// Checks a file.
pub(super) fn file(bytes: &mut Bytes<'_, impl Read + Seek>) -> Result<(), Fault> {
    let boxes = look(bytes)?;
    if let Some(rest) = boxes.rest {
        if rest.at == 0 {
            return Err(Fault::Damaged(0));
        }
        if rest.overruns && !boxes.describes_streams {
            return Err(Fault::CutShort);
        }
        // With one description of the whole file, nobody reads on after the
        // last box, and tags of other programs are found there. Fragments
        // are found one after another, so whatever comes between them hides
        // the ones behind it. And where no media came first, this was it.
        let hides = boxes.fragmented && bytes.len() - rest.at > SCRAP;
        if hides || !boxes.media {
            return Err(Fault::Damaged(rest.at));
        }
    }
    if !boxes.describes_streams {
        return Err(Fault::Wrong(no_description(&boxes)));
    }
    Ok(())
}

/// Checks a piece of a stream.
///
/// ffmpeg gets the pieces as one, and reads box after box. At anything else,
/// a few zeros included, it stops, says nothing and calls it a success. So a
/// piece is boxes from its beginning to its end, but for zeros after the
/// `last`.
pub(super) fn piece(
    bytes: &mut Bytes<'_, impl Read + Seek>,
    first: bool,
    last: bool,
) -> Result<(), Fault> {
    let boxes = look(bytes)?;
    if let Some(rest) = boxes.rest
        && !(last && bytes.is_blank_from(rest.at)?)
    {
        return Err(Fault::Damaged(rest.at));
    }
    if first && !boxes.describes_streams {
        return Err(Fault::Wrong(no_description(&boxes)));
    }
    if !boxes.media && !boxes.describes_streams {
        return Err(Fault::Wrong("there is no media in it"));
    }
    if boxes.open && !last {
        return Err(Fault::Wrong(
            "it does not say where it ends, and pieces come after it",
        ));
    }
    Ok(())
}

fn no_description(boxes: &Boxes) -> &'static str {
    if boxes.fragmented {
        "it is a piece of a stream, and the piece that describes the stream is missing"
    } else {
        "it is not complete: the part that describes its streams is missing"
    }
}

/// Looks through the boxes, without reading the media.
fn look(bytes: &mut Bytes<'_, impl Read + Seek>) -> Result<Boxes, Fault> {
    let len = bytes.len();
    let mut found = Boxes::default();
    let mut at = 0;
    while at < len {
        let Some(header) = header(bytes, at, len)?.filter(Header::has_a_name) else {
            found.rest = Some(Rest {
                at,
                overruns: false,
            });
            break;
        };
        if header.end > len {
            let name = &header.name;
            if (FIRST.contains(&name) || name == b"mfra") && !FILLING.contains(&name) {
                return Err(Fault::CutShort);
            }
            found.rest = Some(Rest { at, overruns: true });
            break;
        }
        match &header.name {
            b"moov" => {
                found.describes_streams = true;
                found.fragmented |= descend(bytes, &header, DEEPEST)?;
            }
            b"moof" => {
                (found.fragmented, found.media) = (true, true);
                descend(bytes, &header, DEEPEST)?;
            }
            b"mdat" => found.media = true,
            _ => clear(bytes, &header)?,
        }
        found.open = header.open;
        at = header.end;
    }
    Ok(found)
}

/// Boxes that hold what is looked for: the description of a track, and the
/// tracks of a fragment.
const HOLDERS: &[&[u8; 4]] = &[b"trak", b"mdia", b"minf", b"stbl", b"traf"];

/// How far down a box in a box is looked for. A sound file needs five.
const DEEPEST: usize = 10;

struct Header {
    name: [u8; 4],
    body: u64,
    end: u64,
    /// Whether it has no length of its own.
    open: bool,
}

impl Header {
    /// Whether the name could be one. Only asked where something else may
    /// come: inside a box there are boxes, and ffmpeg takes any name.
    fn has_a_name(&self) -> bool {
        self.name.iter().all(|&byte| byte >= 0x20)
    }
}

/// The header at `at`, or `None` at the end and where no box can be. `end`
/// may be past `limit`; what that means is for the caller to say.
fn header(
    bytes: &mut Bytes<'_, impl Read + Seek>,
    at: u64,
    limit: u64,
) -> Result<Option<Header>, Fault> {
    let room = limit.saturating_sub(at);
    let head = bytes.at(at, 16)?;
    let (Some(size), Some(&name)) = (head.first_chunk::<4>(), name_in(head)) else {
        return Ok(None);
    };
    let (size, body, open) = match u32::from_be_bytes(*size) {
        0 => (room, 8, true),
        1 => match head.get(8..).and_then(|long| long.first_chunk::<8>()) {
            Some(long) => (u64::from_be_bytes(*long), 16, false),
            None => return Ok(None),
        },
        size => (size.into(), 8, false),
    };
    if size < body || room < body {
        return Ok(None);
    }
    Ok(Some(Header {
        name,
        body: at + body,
        end: at.saturating_add(size),
        open,
    }))
}

/// Goes through what is in a `moov` or a `moof`, and refuses it when
/// anything there says that samples are encrypted. Says whether the file is
/// said to go on in fragments.
fn descend(
    bytes: &mut Bytes<'_, impl Read + Seek>,
    parent: &Header,
    deeper: usize,
) -> Result<bool, Fault> {
    let mut fragmented = false;
    let mut at = parent.body;
    while let Some(child) = header(bytes, at, parent.end)? {
        let inside = Header {
            end: child.end.min(parent.end),
            ..child
        };
        match &inside.name {
            b"mvex" => fragmented = true,
            b"stsd" => entries(bytes, &inside)?,
            name if HOLDERS.contains(&name) => {
                if deeper > 0 {
                    descend(bytes, &inside, deeper - 1)?;
                }
            }
            _ => clear(bytes, &inside)?,
        }
        at = inside.end;
    }
    Ok(fragmented)
}

/// Looks at the sample entries of a track, each of which is named after its
/// codec, or after its protection.
fn entries(bytes: &mut Bytes<'_, impl Read + Seek>, stsd: &Header) -> Result<(), Fault> {
    // A version and a count come before them.
    let mut at = stsd.body + 8;
    while let Some(entry) = header(bytes, at, stsd.end)? {
        if PROTECTED.contains(&&entry.name) {
            let name = String::from_utf8_lossy(&entry.name).into_owned();
            return Err(Fault::Protected(name));
        }
        at = entry.end;
    }
    Ok(())
}

/// Refuses a box that is there only because samples are encrypted.
///
/// The sample entries do not tell the whole story. A programme can have a
/// clear opening and go on protected, and when the description that belongs
/// to the second part was left out, the first one's says nothing of it. The
/// fragments do: each has what its samples were encrypted with. Where one
/// key and one start serve all samples there is no such list, and what the
/// DRM system needs, `pssh`, may be the only sign. A clear file has no use
/// for any of them.
fn clear(bytes: &mut Bytes<'_, impl Read + Seek>, header: &Header) -> Result<(), Fault> {
    let room = usize::try_from(header.end.saturating_sub(header.body)).unwrap_or(usize::MAX);
    let body = bytes.at(header.body, room.min(16))?;
    let mark = match &header.name {
        b"senc" => "senc",
        b"pssh" => "pssh",
        b"saiz" if is_for_encryption(body) => "saiz",
        b"saio" if is_for_encryption(body) => "saio",
        b"sgpd" | b"sbgp" | b"csgp" if body.get(4..8) == Some(b"seig") => "seig",
        b"uuid" if body == OLD_SENC => "senc",
        b"uuid" if body == OLD_PSSH => "pssh",
        _ => return Ok(()),
    };
    Err(Fault::Protected(mark.into()))
}

/// Whether the boxes that say where the extras of each sample are speak of
/// encryption. They do when no type is given, and there are types for other
/// things.
fn is_for_encryption(body: &[u8]) -> bool {
    let has_a_type = body.get(3).is_some_and(|flags| flags & 1 != 0);
    let kind = body.get(4..8).unwrap_or(&[]);
    !has_a_type || SCHEMES.iter().any(|scheme| *scheme == kind)
}

#[cfg(test)]
pub(super) mod tests {
    use super::{super::bytes::tests::bytes, *};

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

    fn look_at(file: &[u8]) -> Result<Boxes, Fault> {
        look(&mut bytes(file))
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
        assert!(boxes.fragmented && !boxes.describes_streams);
    }

    /// A piece of a stream with one more box in its track.
    pub(crate) fn fragment_with(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let track = [
            boxed(b"tfhd", &[0; 8]),
            boxed(b"trun", &[0; 60]),
            boxed(name, body),
        ];
        let moof = [
            boxed(b"mfhd", &[0; 8]),
            boxed(b"traf", &[&track[..2]].concat().concat()),
            boxed(b"traf", &track.concat()),
        ];
        [boxed(b"moof", &moof.concat()), boxed(b"mdat", &[7; 300])].concat()
    }

    #[test]
    fn encrypted_samples_under_a_clear_description() {
        let old_pssh = [&OLD_PSSH[..], &[0; 20]].concat();
        let old_senc = [&OLD_SENC[..], &[0; 20]].concat();
        for (name, body, mark) in [
            (b"senc", &[0; 30][..], "senc"),
            (b"uuid", &old_senc, "senc"),
            (b"pssh", &[0; 30], "pssh"),
            (b"uuid", &old_pssh, "pssh"),
            // Without a type, and with the type of an encryption.
            (b"saiz", b"\0\0\0\0\0\0\0\0\x08\x10", "saiz"),
            (b"saiz", b"\0\0\0\x01cbcs\0\0\0\0", "saiz"),
            (b"saio", b"\0\0\0\0\0\0\0\x01\0\0\0\xd8", "saio"),
            (b"saio", b"\0\0\0\x01cenc\0\0\0\0", "saio"),
            (b"sbgp", b"\0\0\0\0seig\0\0\0\x01", "seig"),
            (b"sgpd", b"\x01\0\0\0seig\0\0\0\x14", "seig"),
            (b"csgp", b"\0\0\0\0seig\0\0\0\x01", "seig"),
        ] {
            let bad = fragment_with(name, body);
            let clear = fragment();
            let same_file = [&init()[..], &clear, &bad, &clear].concat();
            // A track that is described whole has them beside its samples.
            let stbl = [boxed(b"stsd", &[0; 8]), boxed(name, body)].concat();
            let track = boxed(b"mdia", &boxed(b"minf", &boxed(b"stbl", &stbl)));
            let described = boxed(b"moov", &boxed(b"trak", &track));
            for found in [
                super::piece(&mut bytes(&bad), false, false),
                super::file(&mut bytes(&same_file)),
                super::file(&mut bytes(&described)),
            ] {
                match found {
                    Err(Fault::Protected(found)) => assert_eq!(found, mark),
                    other => panic!("{name:?} was not noticed: {other:?}"),
                }
            }
        }
        // Keys for what comes after them.
        let file = [init(), boxed(b"pssh", &[0; 30]), fragment()].concat();
        let found = super::file(&mut bytes(&file));
        assert!(matches!(found, Err(Fault::Protected(_))), "{found:?}");
    }

    #[test]
    fn boxes_of_clear_samples() {
        for (name, body) in [
            (b"sbgp", &b"\0\0\0\0roll\0\0\0\x01"[..]),
            (b"sgpd", b"\x01\0\0\0rap \0\0\0\x01"),
            (b"saiz", b"\0\0\0\x01what\0\0\0\0"),
            (b"uuid", &[9; 40]),
            (b"uuid", &[9; 3]),
            (b"sbgp", &[]),
        ] {
            let piece = fragment_with(name, body);
            let found = super::piece(&mut bytes(&piece), false, false);
            assert!(found.is_ok(), "{name:?}: {found:?}");
        }
    }

    #[test]
    fn boxes_in_boxes_without_end() {
        let mut deep = boxed(b"senc", &[]);
        for _ in 0..50_000 {
            deep = [
                &u32::try_from(deep.len() + 8).expect("small").to_be_bytes()[..],
                b"traf",
                &deep,
            ]
            .concat();
        }
        assert!(look_at(&boxed(b"moof", &deep)).is_ok());
    }

    fn whole() -> Vec<u8> {
        let mut file = moov(&[b"avc1", b"mp4a"]);
        file.extend(boxed(b"mdat", &[7; 1000]));
        file
    }

    /// The beginning of a stream, whose description says that it goes on.
    fn init() -> Vec<u8> {
        let mut body = moov(&[b"avc1"])[8..].to_vec();
        body.extend(boxed(b"mvex", &boxed(b"trex", &[0; 24])));
        boxed(b"moov", &body)
    }

    fn fragment() -> Vec<u8> {
        [
            boxed(b"styp", b"msdh"),
            boxed(b"moof", &[0; 20]),
            boxed(b"mdat", &[7; 3000]),
        ]
        .concat()
    }

    #[test]
    fn something_behind_the_last_box() {
        // A tag of 128 bytes, some words, and what looks like a long box.
        let mut tag = b"TAGSome song".to_vec();
        tag.resize(128, 0);
        for rest in [&tag[..], b"\nadded by hand\n", b"~~~~junk", &[0; 5000]] {
            let file = [&whole()[..], rest].concat();
            assert!(super::file(&mut bytes(&file)).is_ok(), "{rest:?}");
        }
        // A part of the file itself is another matter.
        let more = boxed(b"moof", &[7; 500]);
        let file = [&whole()[..], &more[..200]].concat();
        let found = super::file(&mut bytes(&file));
        assert!(matches!(found, Err(Fault::CutShort)), "{found:?}");
        // And so is a file whose description never came.
        let mdat = boxed(b"mdat", &[7; 1000]);
        let unknown = boxed(b"what", &[7; 1000]);
        let file = [&mdat[..], &unknown[..500]].concat();
        let found = super::file(&mut bytes(&file));
        assert!(matches!(found, Err(Fault::CutShort)), "{found:?}");
        // The media was never written.
        let file = [moov(&[b"avc1"]), vec![0; 1000]].concat();
        let found = super::file(&mut bytes(&file));
        assert!(matches!(found, Err(Fault::Damaged(_))), "{found:?}");
    }

    #[test]
    fn a_hole_between_fragments() {
        let start = [init(), fragment()].concat();
        let sound = [&start[..], &fragment(), b"some words"].concat();
        assert!(super::file(&mut bytes(&sound)).is_ok());
        let mut hole = [&start[..], &fragment(), &fragment()].concat();
        hole[start.len()..start.len() + 3000].fill(0);
        let found = super::file(&mut bytes(&hole));
        assert!(
            matches!(found, Err(Fault::Damaged(at)) if at == start.len() as u64),
            "{found:?}"
        );
    }

    #[test]
    fn pieces_are_boxes_to_the_end() {
        let check = |piece: &[u8], first, last| super::piece(&mut bytes(piece), first, last);
        assert!(check(&init(), true, false).is_ok());
        assert!(check(&fragment(), false, false).is_ok());
        assert!(check(&boxed(b"mdat", &[7; 40]), false, false).is_ok());
        assert!(check(&fragment(), true, false).is_err());

        // ffmpeg reads nothing that comes after these.
        for rest in [&[0; 7][..], &[0; 64], b"Not Found", &[7; 20]] {
            let piece = [&fragment()[..], rest].concat();
            let at = fragment().len() as u64;
            let found = check(&piece, false, false);
            assert!(
                matches!(found, Err(Fault::Damaged(place)) if place == at),
                "{found:?}"
            );
            let blank = rest.iter().all(|byte| *byte == 0);
            assert_eq!(check(&piece, false, true).is_ok(), blank, "{rest:?}");
        }
        let mut open = fragment();
        let at = open.len() - 3008;
        open[at..at + 4].fill(0);
        assert!(check(&open, false, false).is_err());
        assert!(check(&open, false, true).is_ok());
        // Boxes, and nothing to play.
        assert!(check(&boxed(b"free", &[0; 40]), false, false).is_err());
        assert!(check(&boxed(b"abcd", &[0; 40]), false, false).is_err());
        for cut in [1, 2000, 3001, 3010] {
            let piece = fragment();
            let found = check(&piece[..piece.len() - cut], false, false);
            assert!(found.is_err(), "{cut}");
        }
    }

    #[test]
    fn mp4_behind_a_box_nobody_knows() {
        let late = |file: &[u8]| starts_late(&mut bytes(file)).expect("in memory");
        for name in [b"thum", b"junk", b"PICT"] {
            let empty = boxed(name, &[]);
            assert!(!starts(&empty));
            assert!(late(&[&empty[..], &whole()].concat()));
            let two = boxed(name, &[9; 70_000]).repeat(2);
            assert!(late(&[&two[..], &whole()].concat()));
        }
        assert!(!late(b"FLV\x01\x05\0\0\0\x09\0\0\0\0"));
        assert!(!late(b""));
        assert!(!late(&boxed(b"junk", &[])));
    }

    #[test]
    fn no_name_hides_a_protected_track() {
        let track = &moov(&[b"encv"])[8 + 108..];
        let odd = boxed(&[1, 2, 3, 4], &[0; 9]);
        let file = boxed(b"moov", &[&odd[..], track].concat());
        assert!(matches!(look_at(&file), Err(Fault::Protected(_))));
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
