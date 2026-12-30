//! How a picture is to be shown: which way up, how large, and with pixels of
//! what shape.
//!
//! An MP4 says that beside its pictures, in two places of a track. The header
//! (`tkhd`) has a matrix, which turns, mirrors or moves the picture, and the
//! size it is shown at. The sample entry may have the shape of its pixels
//! (`pasp`) and the part of it that is to be seen (`clap`). Cutlass reads of
//! this a quarter turn and nothing else, and writes none of it: every picture
//! it writes stands upright, with square pixels.
//!
//! So both are done here. [`Look::read`] takes it from the description of an
//! input, and [`write()`] puts it into the finished file, before that gets its
//! name. What is said of sound beside its samples goes the same way, see
//! [`crate::gapless`].
//!
//! A transport stream says the shape of the pixels in the parameter sets of its
//! pictures and nowhere else. They still say it in the output, and players go
//! by that when there is no `pasp`, so nothing is done for one here.
//!
//! The description is the last box of what this crate writes, so it can
//! grow without anything else having to move. Its size is that of the index
//! Cutlass had in memory a moment before.

use std::{
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
};

use crate::heads::{children, number};

/// Numbers as a matrix has them: 1 with 16 bits behind the point, and with 30
/// in the last column.
const ONE: i32 = 1 << 16;
const UPRIGHT: [i32; 9] = [ONE, 0, 0, 0, ONE, 0, 0, 0, 1 << 30];

/// What stands in the sample entry of a picture before its boxes.
const ENTRY: usize = 78;

const DAMAGED: &str = "it is damaged: the description of its picture does not fit";

/// How a picture is to be shown, where that is not as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Look {
    matrix: [i32; 9],
    /// Width and height before it is turned, with 16 bits behind the point.
    /// `None` when none is stated.
    size: Option<[u32; 2]>,
    /// `pasp` and `clap`, whole, as they are.
    boxes: Vec<u8>,
}

impl Look {
    #[cfg(test)]
    pub(crate) fn of(matrix: [i32; 9], size: Option<[u32; 2]>, boxes: Vec<u8>) -> Self {
        Self {
            matrix,
            size,
            boxes,
        }
    }

    /// Reads it for the track with this id, whose pictures are stored in this
    /// size. `movie` is the contents of a `moov`. `None` when the picture is
    /// shown as it is stored. Or why it can't be carried over.
    pub(crate) fn read(
        movie: &[u8],
        track: u32,
        stored: (u32, u32),
    ) -> Result<Option<Self>, &'static str> {
        let parts = children(movie).ok_or(DAMAGED)?;
        let header = part(&parts, b"mvhd").ok_or(DAMAGED)?;
        let of_all = matrix(header, if long(header) { 48 } else { 36 }).ok_or(DAMAGED)?;
        for (_, contents) in parts.iter().filter(|(kind, _)| kind == b"trak") {
            let parts = children(contents).ok_or(DAMAGED)?;
            let header = part(&parts, b"tkhd").ok_or(DAMAGED)?;
            let places = Places::of(header).ok_or(DAMAGED)?;
            if number(header, places.id).map(u32::from_be_bytes) != Some(track) {
                continue;
            }
            let own = matrix(header, places.matrix).ok_or(DAMAGED)?;
            let side = |at| number(header, at).map(u32::from_be_bytes).ok_or(DAMAGED);
            let size = [side(places.size)?, side(places.size + 4)?];
            let look = Self {
                matrix: both(own, of_all).ok_or(
                    "its picture is turned by the file and by the track, which can't be carried over yet",
                )?,
                size: (!size.contains(&0)).then_some(size),
                boxes: entry_boxes(&parts).ok_or(DAMAGED)?,
            };
            return Ok((!look.is_usual(stored)).then_some(look));
        }
        Err(DAMAGED)
    }

    /// The matrix of the track, and the size its picture is shown at before
    /// it is turned, with 16 bits behind the point.
    pub(crate) fn shown(&self) -> ([i32; 9], Option<[u32; 2]>) {
        (self.matrix, self.size)
    }

    /// The contents of its `pasp` or `clap`, if it has one.
    pub(crate) fn contents(&self, kind: &[u8; 4]) -> Option<&[u8]> {
        part(&children(&self.boxes)?, kind)
    }

    /// Whether Cutlass writes the same without being told.
    fn is_usual(&self, stored: (u32, u32)) -> bool {
        let stored = [stored.0, stored.1].map(|side| side.checked_mul(1 << 16));
        self.matrix == UPRIGHT
            && self.size.is_none_or(|size| size.map(Some) == stored)
            && self.boxes.is_empty()
    }
}

/// Where the parts of a track's header lie in its contents.
struct Places {
    id: usize,
    matrix: usize,
    size: usize,
}

impl Places {
    fn of(header: &[u8]) -> Option<Self> {
        let (id, matrix) = if long(header) { (20, 52) } else { (12, 40) };
        let size = matrix + 36;
        (header.len() >= size + 8).then_some(Self { id, matrix, size })
    }
}

/// Whether a header has its times in eight bytes each.
fn long(header: &[u8]) -> bool {
    header.first().is_some_and(|version| *version != 0)
}

fn part<'a>(parts: &[([u8; 4], &'a [u8])], wanted: &[u8; 4]) -> Option<&'a [u8]> {
    let found = parts.iter().find(|(kind, _)| kind == wanted);
    found.map(|(_, contents)| *contents)
}

/// The matrix at this place of a header. One that would leave nothing of the
/// picture says nothing: some writers leave it empty.
fn matrix(header: &[u8], at: usize) -> Option<[i32; 9]> {
    let mut matrix = [0; 9];
    for (n, cell) in matrix.iter_mut().enumerate() {
        *cell = i32::from_be_bytes(number(header, at + 4 * n)?);
    }
    let [a, b, _, c, d, ..] = matrix.map(i64::from);
    Some(if a * d == b * c { UPRIGHT } else { matrix })
}

/// What a track's matrix and that of the whole file do one after the other.
/// `None` when a number of it has no room.
fn both(track: [i32; 9], movie: [i32; 9]) -> Option<[i32; 9]> {
    if movie == UPRIGHT {
        return Some(track);
    }
    let mut out = [0; 9];
    for (n, cell) in out.iter_mut().enumerate() {
        let (row, column) = (n / 3, n % 3);
        // The last number of a row has 30 bits behind the point.
        let products = [16, 16, 30].into_iter().enumerate().map(|(k, bits)| {
            (i128::from(track[row * 3 + k]) * i128::from(movie[k * 3 + column])) >> bits
        });
        *cell = i32::try_from(products.sum::<i128>()).ok()?;
    }
    Some(out)
}

/// The boxes of a track's first sample entry that say how its pictures are
/// shown. `None` when it is not well formed.
fn entry_boxes(parts: &[([u8; 4], &[u8])]) -> Option<Vec<u8>> {
    let mut contents = part(parts, b"mdia")?;
    for kind in [b"minf", b"stbl", b"stsd"] {
        contents = part(&children(contents)?, kind)?;
    }
    let entries = children(contents.get(8..)?)?;
    let entry = entries.first()?.1;
    // Some writers put a rest behind the boxes that is none, and the reader
    // passes over it.
    let boxes: Vec<_> = within(entry, &(0..entry.len()), ENTRY)
        .filter_map(|(kind, place)| Some((kind, entry.get(place.start + 8..place.end)?)))
        .collect();
    let mut out = Vec::new();
    for (kind, len) in [(b"pasp", 8), (b"clap", 32)] {
        // One of another length says nothing, nor do pixels without a side.
        let Some(contents) = part(&boxes, kind).filter(|contents| contents.len() == len) else {
            continue;
        };
        if kind == b"pasp" && contents.chunks(4).any(|side| side == [0; 4]) {
            continue;
        }
        out.extend(u32::try_from(8 + len).ok()?.to_be_bytes());
        out.extend(kind);
        out.extend(contents);
    }
    Some(out)
}

/// What a finished file is to say beside what Cutlass writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Addition<'a> {
    /// How the picture of a track is shown.
    Look(u32, &'a Look),
    /// Boxes for the table of a track's samples.
    Table(u32, Vec<u8>),
    /// Boxes for the whole movie.
    Movie(Vec<u8>),
}

/// Puts these into a file that Cutlass has finished, with its description at
/// the end.
pub(crate) fn write(
    file: &mut (impl Read + Write + Seek),
    additions: &[Addition<'_>],
) -> io::Result<()> {
    if additions.is_empty() {
        return Ok(());
    }
    let unexpected = || io::Error::other("the file that was written has no description at its end");
    let end = file.seek(SeekFrom::End(0))?;
    let mut at = 0;
    loop {
        let mut head = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head[..8])?;
        let [a, b, c, d, kind @ ..] = head[..8].try_into().unwrap_or([0; 8]);
        let mut size = u64::from(u32::from_be_bytes([a, b, c, d]));
        if kind == *b"moov" {
            if at.checked_add(size) != Some(end) {
                return Err(unexpected());
            }
            break;
        }
        if size == 1 {
            file.read_exact(&mut head[8..])?;
            size = u64::from_be_bytes(head[8..].try_into().unwrap_or([0; 8]));
        }
        if size < 8 {
            return Err(unexpected());
        }
        at = at.checked_add(size).ok_or_else(unexpected)?;
    }
    let mut movie = Vec::new();
    file.seek(SeekFrom::Start(at))?;
    file.read_to_end(&mut movie)?;
    for addition in additions {
        match addition {
            Addition::Look(track, look) => put(&mut movie, *track, look),
            Addition::Table(track, boxes) => tabled(&mut movie, *track, boxes),
            Addition::Movie(boxes) => {
                let whole = 0..movie.len();
                insert(&mut movie, &[whole], boxes)
            }
        }
        .ok_or_else(unexpected)?;
    }
    file.seek(SeekFrom::Start(at))?;
    file.write_all(&movie)?;
    file.flush()
}

/// Puts it into a whole `moov`, which grows by the boxes of the look. `None`
/// when that is not as Cutlass writes it.
fn put(movie: &mut Vec<u8>, track: u32, look: &Look) -> Option<()> {
    let (trak, header, places) = find(movie, track)?;

    let numbers = look.matrix.map(i32::to_be_bytes).concat();
    let mut set = |at: usize, bytes: &[u8]| {
        let at = header.start + 8 + at;
        movie[at..at + bytes.len()].copy_from_slice(bytes);
    };
    set(places.matrix, &numbers);
    if let Some(size) = look.size {
        set(places.size, &size.map(u32::to_be_bytes).concat());
    }

    if look.boxes.is_empty() {
        return Some(());
    }
    let mut around = down(movie, trak, &[b"mdia", b"minf", b"stbl", b"stsd"])?;
    // Its version and the number of entries come first.
    let (_, entry) = within(movie, around.last()?, 16).next()?;
    around.push(entry);
    insert(movie, &around, &look.boxes)
}

/// Puts boxes behind the others in the table of a track's samples.
fn tabled(movie: &mut Vec<u8>, track: u32, boxes: &[u8]) -> Option<()> {
    let (trak, ..) = find(movie, track)?;
    let around = down(movie, trak, &[b"mdia", b"minf", b"stbl"])?;
    insert(movie, &around, boxes)
}

/// Where a track lies in a whole `moov`, and its header, and the parts of that.
fn find(movie: &[u8], track: u32) -> Option<(Range<usize>, Range<usize>, Places)> {
    within(movie, &(0..movie.len()), 8).find_map(|(kind, trak)| {
        let header = child(movie, &trak, 8, b"tkhd").filter(|_| kind == *b"trak")?;
        let contents = header.start + 8..header.end;
        let places = Places::of(&movie[contents.clone()])?;
        let id = number(&movie[contents], places.id)?;
        (u32::from_be_bytes(id) == track).then_some((trak, header, places))
    })
}

/// The boxes from the movie through a track to the last of these, each in the
/// one before.
fn down(movie: &[u8], trak: Range<usize>, kinds: &[&[u8; 4]]) -> Option<Vec<Range<usize>>> {
    let mut around = vec![0..movie.len(), trak];
    for kind in kinds {
        around.push(child(movie, around.last()?, 8, kind)?);
    }
    Some(around)
}

/// Puts boxes at the end of the last of these, each of which is in the one
/// before, and grows them all by it.
fn insert(movie: &mut Vec<u8>, around: &[Range<usize>], boxes: &[u8]) -> Option<()> {
    for place in around {
        let size = u32::from_be_bytes(number(movie, place.start)?);
        let grown = size.checked_add(u32::try_from(boxes.len()).ok()?)?;
        movie[place.start..place.start + 4].copy_from_slice(&grown.to_be_bytes());
    }
    let end = around.last()?.end;
    movie.splice(end..end, boxes.iter().copied());
    Some(())
}

/// The boxes inside the one that lies there, which has so many bytes before
/// the first: the kind of each, and where all of it lies.
fn within<'a>(
    bytes: &'a [u8],
    outer: &Range<usize>,
    before: usize,
) -> impl Iterator<Item = ([u8; 4], Range<usize>)> + use<'a> {
    let (mut at, end) = (outer.start + before, outer.end);
    std::iter::from_fn(move || {
        let size = usize::try_from(u32::from_be_bytes(number(bytes, at)?)).ok()?;
        let place = at..at.checked_add(size)?;
        if size < 8 || place.end > end {
            return None;
        }
        let kind = number(bytes, at + 4)?;
        at = place.end;
        Some((kind, place))
    })
}

fn child(
    bytes: &[u8],
    outer: &Range<usize>,
    before: usize,
    wanted: &[u8; 4],
) -> Option<Range<usize>> {
    let mut all = within(bytes, outer, before);
    all.find_map(|(kind, place)| (kind == *wanted).then_some(place))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const TURNED: [i32; 9] = [0, ONE, 0, -ONE, 0, 0, 48 << 16, 0, 1 << 30];

    fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let size = u32::try_from(contents.len() + 8).expect("small");
        [&size.to_be_bytes(), &kind[..], contents].concat()
    }

    fn cells(matrix: [i32; 9]) -> Vec<u8> {
        matrix.map(i32::to_be_bytes).concat()
    }

    /// The contents of a `moov` with this matrix for all of it, and one track
    /// with this id, matrix, size and these boxes in its entry.
    fn movie(
        wide: bool,
        all: [i32; 9],
        id: u32,
        own: [i32; 9],
        size: [u32; 2],
        boxes: &[u8],
    ) -> Vec<u8> {
        let version = [u8::from(wide), 0, 0, 0];
        let times = if wide { 8 } else { 4 };
        let mvhd = [&version[..], &vec![0; 3 * times + 4], &[0; 16], &cells(all)].concat();
        let size = size.map(|side| (side << 16).to_be_bytes()).concat();
        let tkhd = [
            &version[..],
            &vec![0; 2 * times],
            &id.to_be_bytes(),
            &vec![0; 4 + times],
            &[0; 16],
            &cells(own),
            &size,
        ];
        let entry = boxed(b"avc1", &[&[0; ENTRY], boxes].concat());
        let stsd = boxed(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], &entry[..]].concat());
        let minf = boxed(b"minf", &boxed(b"stbl", &stsd));
        let trak = [boxed(b"tkhd", &tkhd.concat()), boxed(b"mdia", &minf)].concat();
        [boxed(b"mvhd", &mvhd), boxed(b"trak", &trak)].concat()
    }

    fn pasp(wide: u32, high: u32) -> Vec<u8> {
        boxed(b"pasp", &[wide.to_be_bytes(), high.to_be_bytes()].concat())
    }

    const STORED: (u32, u32) = (64, 48);

    #[test]
    fn a_picture_that_is_shown_as_it_is_stored_has_no_look() {
        for wide in [false, true] {
            for (matrix, size) in [(UPRIGHT, [64, 48]), (UPRIGHT, [0, 0]), ([0; 9], [64, 48])] {
                let movie = movie(wide, matrix, 3, matrix, size, &boxed(b"avcC", &[1]));
                assert_eq!(Look::read(&movie, 3, STORED), Ok(None));
            }
        }
    }

    #[test]
    fn what_differs_is_read() {
        for wide in [false, true] {
            let clap = boxed(b"clap", &[7; 32]);
            let boxes = [boxed(b"avcC", &[1]), clap.clone(), pasp(4, 3)].concat();
            let movie = movie(wide, UPRIGHT, 3, TURNED, [85, 48], &boxes);
            let look = Look::read(&movie, 3, STORED).expect("read");
            let want = Look {
                matrix: TURNED,
                size: Some([85 << 16, 48 << 16]),
                boxes: [pasp(4, 3), clap].concat(),
            };
            assert_eq!(look, Some(want));
            assert!(Look::read(&movie, 4, STORED).is_err(), "no such track");
        }
    }

    #[test]
    fn boxes_that_say_nothing_are_left_out() {
        let rest = [&boxed(b"avcC", &[1])[..], &[0; 20]].concat();
        for boxes in [pasp(0, 1), pasp(1, 0), boxed(b"clap", &[1; 31]), rest] {
            let movie = movie(false, UPRIGHT, 1, UPRIGHT, [64, 48], &boxes);
            assert_eq!(Look::read(&movie, 1, STORED), Ok(None));
        }
    }

    #[test]
    fn the_matrix_of_the_whole_file_counts() {
        // Two quarter turns are a half.
        let quarter = [0, ONE, 0, -ONE, 0, 0, 0, 0, 1 << 30];
        let turned = movie(false, quarter, 1, quarter, [64, 48], &[]);
        let look = Look::read(&turned, 1, STORED).expect("read").expect("one");
        assert_eq!(look.matrix, [-ONE, 0, 0, 0, -ONE, 0, 0, 0, 1 << 30]);
        // And one that moves the picture is not lost.
        assert_eq!(both(UPRIGHT, TURNED), Some(TURNED));
        assert_eq!(both(TURNED, UPRIGHT), Some(TURNED));

        let huge = [i32::MAX, 0, 0, 0, i32::MAX, 0, 0, 0, 1 << 30];
        let movie = movie(false, huge, 1, huge, [64, 48], &[]);
        let reason = Look::read(&movie, 1, STORED).expect_err("no room");
        assert!(reason.contains("can't be carried over"), "{reason}");
    }

    #[test]
    fn a_description_that_is_cut_short_is_no_crash() {
        let whole = movie(false, UPRIGHT, 1, TURNED, [64, 48], &pasp(4, 3));
        for len in 0..whole.len() {
            // Not well formed, or without the track.
            assert!(Look::read(&whole[..len], 1, STORED).is_err(), "{len}");
        }
    }

    /// A file as Cutlass lays it out, with a second track after the first.
    fn finished(large: bool) -> Vec<u8> {
        let one = movie(false, UPRIGHT, 1, UPRIGHT, [64, 48], &boxed(b"avcC", &[9]));
        let two = movie(false, UPRIGHT, 2, UPRIGHT, [64, 48], &[]);
        // The header of all is in both, and wanted once.
        let two = &two[8 + 36 + 36..];
        let media = b"media with moov in it";
        let mdat = if large {
            let size = u64::try_from(media.len() + 16).expect("small");
            [&[0, 0, 0, 1][..], b"mdat", &size.to_be_bytes(), media].concat()
        } else {
            boxed(b"mdat", media)
        };
        let moov = boxed(b"moov", &[&one[..], two].concat());
        [boxed(b"ftyp", b"isom"), mdat, moov].concat()
    }

    #[test]
    fn a_look_goes_into_a_finished_file_and_comes_out_again() {
        let look = Look {
            matrix: TURNED,
            size: Some([85 << 16, 48 << 16]),
            boxes: pasp(4, 3),
        };
        for large in [false, true] {
            for track in [1, 2] {
                let before = finished(large);
                let mut file = Cursor::new(before.clone());
                write(&mut file, &[Addition::Look(track, &look)]).expect("written");
                let after = file.into_inner();
                assert_eq!(after.len(), before.len() + look.boxes.len());
                let at = before.len() - (before.len() - find(&before, b"trak")) - 8;
                let start = after[..at].windows(4).rposition(|name| name == b"moov");
                let start = start.expect("moov") + 4;
                assert_eq!(after[..start - 8], before[..start - 8], "the media");
                let movie = &after[start..];
                let read = |track| Look::read(movie, track, STORED).expect("well formed");
                assert_eq!(read(track), Some(look.clone()));
                assert_eq!(read(3 - track), None, "the other track");
            }
        }
    }

    fn find(bytes: &[u8], name: &[u8]) -> usize {
        let found = bytes.windows(4).position(|window| window == name);
        found.expect("the box")
    }

    #[test]
    fn a_file_that_is_laid_out_in_another_way_is_not_touched() {
        let look = Look {
            matrix: TURNED,
            size: None,
            boxes: pasp(4, 3),
        };
        let whole = finished(false);
        let more = [&whole[..], &boxed(b"free", &[])].concat();
        let none = boxed(b"ftyp", b"isom");
        for (bytes, track) in [(more, 1), (none, 1), (whole.clone(), 7), (vec![0; 40], 1)] {
            let mut file = Cursor::new(bytes.clone());
            assert!(write(&mut file, &[Addition::Look(track, &look)]).is_err());
            assert_eq!(file.into_inner(), bytes);
        }
        let mut file = Cursor::new(whole.clone());
        write(&mut file, &[]).expect("nothing to do");
        assert_eq!(file.into_inner(), whole);
    }
}
