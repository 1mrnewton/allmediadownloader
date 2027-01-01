//! New words in an MP4 that is finished.
//!
//! All that is said about a file lies in the description of the movie, `moov`.
//! So the file is copied as it is, with a new `moov` in the place of the old
//! one. The media is never looked at.
//!
//! The description also says where in the file the media is, counted from its
//! start. Where the media comes behind the description and that grows, all of
//! it moves, and every such place has to be corrected:
//!
//! - **If there is free space behind the description**, as many programs leave
//!   for this, that is used up first. Then nothing moves.
//! - **The tables of chunks** (`stco`, `co64`) get the new places. One whose
//!   places have no more room in 32 bits becomes one of 64.
//! - **A file in fragments** may have places in every fragment (`tfhd`), and an
//!   index of them at its end (`mfra`).
//!
//! What else can hold a place is not corrected, and a file that has it in front
//! of its media and no free space is refused: the index of a stream before the
//! description (`sidx`), and where the keys of protected media are (`saio`).

use std::{
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
};

use allmedia_media::MediaError;
use cutlass_isobmff::{MAX_METADATA_BYTES, Source as _};

use crate::{
    boxes::{Boxes, Broken, boxed},
    fault,
    files::Pieces,
    heads::{self, number},
    job::Control,
    tags::{
        Said, id3,
        list::{self, Trouble},
    },
};

/// The most boxes a file may have at its top. A recording in fragments has two
/// every second or so.
const MOST_BOXES: u32 = 1 << 20;

/// The most tables of chunks: one to a track.
const MOST_TABLES: usize = 4096;

/// The media is copied in pieces of this size.
const PIECE: usize = 1 << 20;

const DAMAGED: &str = "it is damaged: the description of its media does not fit";
const NO_ROOM: &str = "it says where its media is in a way that can't be corrected yet, so there is no room for new tags";
const OTHER_KIND: &str = "its tags are in a list of another kind, which can't be changed yet";

/// How the new file is made from the old one.
#[derive(Debug)]
pub(crate) struct Layout {
    /// Where the description lies in the old file.
    old: Range<u64>,
    /// What takes its place: the new one, and the start of free space where that
    /// is needed.
    new: Vec<u8>,
    /// Where the old file goes on after it, which may be inside of free space.
    rest: u64,
    /// How far what comes after it moves.
    shift: i64,
    /// Whether the media is in fragments.
    fragments: bool,
}

impl Layout {
    /// That of an MP3: a tag and the media behind it, which does not say where
    /// it is.
    pub(crate) fn of_mp3(change: id3::Change) -> Self {
        Self {
            old: 0..0,
            new: change.new,
            rest: change.media.start,
            shift: 0,
            fragments: false,
        }
    }
}

/// The description of the movie, and what is around it.
struct Found {
    /// Where the box lies.
    whole: Range<u64>,
    /// Where its contents start.
    contents: u64,
    /// Where the free space behind it ends; where the box ends without any.
    room: u64,
    /// Whether anything else comes after it.
    is_followed: bool,
    /// Whether the index of a stream comes before it.
    has_index: bool,
    fragments: bool,
}

/// Looks at a file and works out how it can say this. Nothing is written.
pub(crate) fn plan(
    pieces: &mut Pieces<'_>,
    control: &Control,
    said: &Said,
) -> Result<Layout, MediaError> {
    heads::pass_over_scrap(pieces);
    let found = find(pieces, control)?;
    let path = name(pieces);
    let damaged = || MediaError::unreadable(&path, DAMAGED);
    let unfit = |reason| MediaError::unfit(&path, reason, Vec::new());

    let size = found.whole.end - found.contents;
    if size > MAX_METADATA_BYTES {
        return Err(damaged());
    }
    let mut movie = vec![0; usize::try_from(size).map_err(|_| damaged())?];
    pieces
        .read_exact_at(found.contents, &mut movie)
        .map_err(|error| fault::read_failed(pieces, control, 0, &error))?;
    let movie = list::change(&movie, said).map_err(|trouble| match trouble {
        Trouble::Damaged => damaged(),
        Trouble::OtherKind => unfit(OTHER_KIND),
    })?;

    let mut layout = Layout {
        rest: found.whole.end,
        old: found.whole,
        new: Vec::new(),
        shift: 0,
        fragments: found.fragments,
    };
    let needed = length(&movie) + 8;
    let free = (found.room - layout.old.start).checked_sub(needed);
    layout.new = match free {
        _ if !found.is_followed => boxed(b"moov", &movie),
        // A box of free space has eight bytes at least.
        Some(free) if free == 0 || free >= 8 => {
            let mut new = boxed(b"moov", &movie);
            let head = free_head(free);
            new.extend(&head);
            // What is in it may be gigabytes, and is passed over like the
            // media. Only what the old description had there is made empty,
            // and that is no longer than it was.
            let inside = found.room - (free - length(&head));
            layout.rest = inside.max(layout.old.end);
            let empty = usize::try_from(layout.rest - inside).map_err(|_| damaged())?;
            new.resize(new.len() + empty, 0);
            new
        }
        _ if found.has_index => return Err(unfit(NO_ROOM)),
        _ => {
            let old = layout.old.end - layout.old.start;
            let moved = moved(movie, old, layout.old.end);
            let (movie, shift) = moved.map_err(|moved| match moved {
                Unmoved::Damaged => damaged(),
                Unmoved::Unknown => unfit(NO_ROOM),
            })?;
            layout.shift = shift;
            boxed(b"moov", &movie)
        }
    };
    Ok(layout)
}

/// The header of a box of free space with so many bytes in all, and nothing for
/// none. One of four gigabytes has its size in eight bytes.
fn free_head(size: u64) -> Vec<u8> {
    match u32::try_from(size) {
        Ok(0) => Vec::new(),
        Ok(size) => [&size.to_be_bytes(), &b"free"[..]].concat(),
        Err(_) => [&b"\0\0\0\x01free"[..], &size.to_be_bytes()].concat(),
    }
}

fn length(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// Goes through the boxes at the top of a file.
fn find(pieces: &mut Pieces<'_>, control: &Control) -> Result<Found, MediaError> {
    let mut found: Option<Found> = None;
    let (mut at, mut has_index) = (0, false);
    let path = name(pieces);
    for _ in 0..MOST_BOXES {
        if at >= pieces.len() {
            return found.ok_or_else(|| {
                let reason = "it is cut short or damaged: the description of its media is missing";
                MediaError::unreadable(&path, reason)
            });
        }
        let (kind, body) = match heads::top(pieces, control, at) {
            Err(MediaError::InputUnreadable { .. }) if at == 0 => return Err(no_movie(pieces)),
            other => other?,
        };
        // A box at the very start is how an MP4 is known.
        if at == 0 && !heads::is_known(&kind) {
            return Err(no_movie(pieces));
        }
        match (&kind, &mut found) {
            (b"moov", None) => {
                found = Some(Found {
                    whole: at..body.end,
                    contents: body.start,
                    room: body.end,
                    is_followed: false,
                    has_index,
                    fragments: false,
                });
            }
            (b"free" | b"skip", Some(found)) if at == found.room => found.room = body.end,
            (b"sidx" | b"moof", None) => has_index = true,
            (_, None) => {}
            (kind, Some(found)) => {
                found.is_followed = true;
                found.fragments |= kind == b"moof";
            }
        }
        at = body.end;
    }
    Err(MediaError::unfit(
        path,
        "it is in more parts than can be read yet",
        Vec::new(),
    ))
}

fn no_movie(pieces: &mut Pieces<'_>) -> MediaError {
    let path = name(pieces);
    let reason = "it is not an MP4 file";
    if fault::is_other_media(pieces, 0) {
        MediaError::unfit(path, reason, Vec::new())
    } else {
        MediaError::unreadable(path, reason)
    }
}

/// The new file while it is written.
pub(crate) struct Copy<'c, 'p, W> {
    pub(crate) pieces: &'c mut Pieces<'p>,
    pub(crate) control: &'c Control,
    /// The name of the new file, for an error of writing it.
    pub(crate) name: &'c Path,
    pub(crate) out: W,
}

impl<W: Write> Copy<'_, '_, W> {
    pub(crate) fn write(&mut self, layout: &Layout) -> Result<(), MediaError> {
        self.pass(0..layout.old.start)?;
        self.put(&layout.new)?;
        let end = self.pieces.len();
        if layout.shift == 0 || !layout.fragments {
            return self.pass(layout.rest..end);
        }
        let rule = Rule {
            from: layout.old.end,
            shift: layout.shift,
        };
        let mut at = layout.rest;
        while at < end {
            let (kind, body) = heads::top(self.pieces, self.control, at)?;
            let correct = match &kind {
                b"moof" => fragment,
                b"mfra" => index,
                _ => {
                    self.pass(at..body.end)?;
                    at = body.end;
                    continue;
                }
            };
            self.pass(at..body.start)?;
            let size = body.end - body.start;
            let size = usize::try_from(size)
                .ok()
                .filter(|_| size <= MAX_METADATA_BYTES);
            let mut contents = vec![0; size.ok_or_else(|| self.damaged())?];
            self.read(body.start, &mut contents)?;
            correct(&mut contents, rule).ok_or_else(|| self.damaged())?;
            self.put(&contents)?;
            at = body.end;
        }
        Ok(())
    }

    /// Copies bytes as they are.
    fn pass(&mut self, from: Range<u64>) -> Result<(), MediaError> {
        let mut at = from.start;
        let mut piece = vec![0; PIECE];
        while at < from.end {
            let some = usize::try_from(from.end - at).unwrap_or(PIECE).min(PIECE);
            self.read(at, &mut piece[..some])?;
            self.put(&piece[..some])?;
            at += length(&piece[..some]);
        }
        Ok(())
    }

    fn read(&mut self, at: u64, bytes: &mut [u8]) -> Result<(), MediaError> {
        let read = self.pieces.read_exact_at(at, bytes);
        read.map_err(|error| fault::read_failed(self.pieces, self.control, 0, &error))
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), MediaError> {
        let written = self.out.write_all(bytes);
        written.map_err(|error| MediaError::io(self.name, error))
    }

    fn damaged(&self) -> MediaError {
        MediaError::unreadable(name(self.pieces), DAMAGED)
    }
}

fn name(pieces: &Pieces<'_>) -> PathBuf {
    pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// How places in the file change.
#[derive(Debug, Clone, Copy)]
struct Rule {
    /// What lies from here on moves.
    from: u64,
    shift: i64,
}

impl Rule {
    fn of(self, place: u64) -> Option<u64> {
        if place < self.from {
            return Some(place);
        }
        place.checked_add_signed(self.shift)
    }

    /// Corrects the number of `N` bytes, four or eight, at `at`.
    fn apply<const N: usize>(self, bytes: &mut [u8], at: usize) -> Option<()> {
        let number: [u8; N] = number(bytes, at)?;
        let mut long = [0; 8];
        long[8 - N..].copy_from_slice(&number);
        let long = self.of(u64::from_be_bytes(long))?.to_be_bytes();
        if long[..8 - N].iter().any(|byte| *byte != 0) {
            return None;
        }
        bytes[at..at + N].copy_from_slice(&long[8 - N..]);
        Some(())
    }
}

/// Corrects the contents of a `moof`.
fn fragment(contents: &mut [u8], rule: Rule) -> Option<()> {
    let mut places = Vec::new();
    for track in Boxes::of(contents) {
        let track = track.ok()?;
        if track.kind != *b"traf" {
            continue;
        }
        let start = track.at + track.whole.len() - track.contents.len();
        for part in Boxes::of(track.contents) {
            let part = part.ok()?;
            let flags = u32::from_be_bytes(number(part.contents, 0).unwrap_or_default());
            if part.kind == *b"tfhd" && flags & 1 != 0 {
                // Its flags and the number of its track come first.
                let inside = part.whole.len() - part.contents.len() + 8;
                places.push(start + part.at + inside);
            }
        }
        if places.len() > MOST_TABLES {
            return None;
        }
    }
    places
        .into_iter()
        .try_for_each(|at| rule.apply::<8>(contents, at))
}

/// Corrects the contents of an `mfra`: the places of the fragments in it.
fn index(contents: &mut [u8], rule: Rule) -> Option<()> {
    let mut at = 0;
    loop {
        // One after the other, as each is changed where it lies.
        let (start, next, kind) = {
            let Some(part) = Boxes::of(contents.get(at..)?).next() else {
                return Some(());
            };
            let part = part.ok()?;
            let end = at + part.whole.len();
            (end - part.contents.len(), end, part.kind)
        };
        if kind == *b"tfra" {
            entries(&mut contents[start..next], rule)?;
        }
        at = next;
    }
}

/// Corrects the contents of a `tfra`: for each fragment when it starts, where
/// it lies, and three numbers whose lengths are stated in front.
fn entries(table: &mut [u8], rule: Rule) -> Option<()> {
    let lengths = u32::from_be_bytes(number(table, 8)?);
    let of = |bits: u32| ((lengths >> bits) & 3) as usize + 1;
    let others = of(4) + of(2) + of(0);
    let count = usize::try_from(u32::from_be_bytes(number(table, 12)?)).ok()?;
    let wide = table.first()? == &1;
    let size = if wide { 16 } else { 8 };
    for entry in 0..count {
        let at = entry
            .checked_mul(size + others)?
            .checked_add(16 + size / 2)?;
        if wide {
            rule.apply::<8>(table, at)?;
        } else {
            rule.apply::<4>(table, at)?;
        }
    }
    Some(())
}

/// Why places can't be corrected.
#[derive(Debug, PartialEq, Eq)]
enum Unmoved {
    Damaged,
    /// Something has places that is not understood here.
    Unknown,
}

impl From<Broken> for Unmoved {
    fn from(Broken: Broken) -> Self {
        Self::Damaged
    }
}

/// A table of places in the contents of a `moov`.
struct Table {
    /// Where the boxes start that it is in, and where all of it lies.
    around: [usize; 4],
    place: Range<usize>,
    /// Where its entries lie.
    entries: Range<usize>,
    wide: bool,
    /// The last place in the file, as the table has it now.
    furthest: u64,
}

/// The contents of a `moov` that takes the place of one of `old` bytes before
/// the byte `from`, with every place in it corrected, and how far what is
/// behind it moves.
fn moved(mut movie: Vec<u8>, old: u64, from: u64) -> Result<(Vec<u8>, i64), Unmoved> {
    let mut tables = Vec::new();
    collect(&movie, 0, [0; 4], 0, &mut tables)?;
    let grown = i64::try_from(length(&movie) + 8).unwrap_or(i64::MAX);
    let grown = grown - i64::try_from(old).map_err(|_| Unmoved::Damaged)?;

    // A table that is made wider moves the media further, and with it may take
    // another one over the limit.
    let mut widened = vec![false; tables.len()];
    let shift = loop {
        let wider: usize = tables
            .iter()
            .zip(&widened)
            .filter(|(_, widened)| **widened)
            .map(|(table, _)| table.entries.len())
            .sum();
        let shift = grown + i64::try_from(wider).unwrap_or(i64::MAX / 2);
        let rule = Rule { from, shift };
        let mut is_stable = true;
        for (table, widened) in tables.iter().zip(&mut widened) {
            let furthest = rule.of(table.furthest).ok_or(Unmoved::Damaged)?;
            if !table.wide && !*widened && furthest > u64::from(u32::MAX) {
                *widened = true;
                is_stable = false;
            }
        }
        if is_stable {
            break shift;
        }
    };

    let rule = Rule { from, shift };
    // From the last to the first, so that those before stay where they are.
    for (table, widened) in tables.iter().zip(widened).rev() {
        if widened {
            widen(&mut movie, table, rule).ok_or(Unmoved::Damaged)?;
            continue;
        }
        let width = if table.wide { 8 } else { 4 };
        for at in table.entries.clone().step_by(width) {
            if table.wide {
                rule.apply::<8>(&mut movie, at)
            } else {
                rule.apply::<4>(&mut movie, at)
            }
            .ok_or(Unmoved::Damaged)?;
        }
    }
    Ok((movie, shift))
}

/// The boxes from a track to its tables, each in the one before.
const WAY: [&[u8; 4]; 4] = [b"trak", b"mdia", b"minf", b"stbl"];

/// Finds the tables in the contents of a box, which start at `start` in the
/// movie and are `depth` steps on the way.
fn collect(
    contents: &[u8],
    start: usize,
    around: [usize; 4],
    depth: usize,
    tables: &mut Vec<Table>,
) -> Result<(), Unmoved> {
    for part in Boxes::of(contents) {
        let part = part?;
        let at = start + part.at;
        let inside = at + part.whole.len() - part.contents.len();
        if let Some(step) = WAY.get(depth) {
            if part.kind == **step {
                let mut around = around;
                around[depth] = at;
                collect(part.contents, inside, around, depth + 1, tables)?;
            }
            continue;
        }
        let wide = match &part.kind {
            b"stco" => false,
            b"co64" => true,
            b"saio" => return Err(Unmoved::Unknown),
            _ => continue,
        };
        if inside != at + 8 {
            return Err(Unmoved::Unknown);
        }
        let table = table(part.contents, wide).ok_or(Unmoved::Damaged)?;
        tables.push(Table {
            around,
            place: at..at + part.whole.len(),
            entries: inside + 8..inside + 8 + table.0,
            wide,
            furthest: table.1,
        });
        if tables.len() > MOST_TABLES {
            return Err(Unmoved::Damaged);
        }
    }
    Ok(())
}

/// How many bytes of entries there are in the contents of a table, and the
/// largest of them.
fn table(contents: &[u8], wide: bool) -> Option<(usize, u64)> {
    let count = usize::try_from(u32::from_be_bytes(number(contents, 4)?)).ok()?;
    let width = if wide { 8 } else { 4 };
    let size = count.checked_mul(width)?;
    let entries = contents.get(8..)?.get(..size)?.chunks_exact(width);
    let furthest = entries
        .map(|entry| {
            entry
                .iter()
                .fold(0, |sum, byte| sum << 8 | u64::from(*byte))
        })
        .max();
    Some((size, furthest.unwrap_or(0)))
}

/// Puts a table of 64 bits in the place of one of 32.
fn widen(movie: &mut Vec<u8>, table: &Table, rule: Rule) -> Option<()> {
    let mut contents = movie
        .get(table.entries.start - 8..table.entries.start)?
        .to_vec();
    for entry in movie.get(table.entries.clone())?.as_chunks().0 {
        let place = u64::from(u32::from_be_bytes(*entry));
        contents.extend(rule.of(place)?.to_be_bytes());
    }
    contents.extend(movie.get(table.entries.end..table.place.end)?);
    let wide = boxed(b"co64", &contents);
    let more = wide.len().checked_sub(table.place.len())?;
    movie.splice(table.place.clone(), wide);
    for at in table.around {
        // One without a size ends where the box around it does.
        let size = u32::from_be_bytes(number(movie, at)?);
        if size == 1 {
            let size = u64::from_be_bytes(number(movie, at + 8)?) + u64::try_from(more).ok()?;
            movie[at + 8..at + 16].copy_from_slice(&size.to_be_bytes());
        } else if size != 0 {
            let size = size.checked_add(u32::try_from(more).ok()?)?;
            movie[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};

    use cutlass_isobmff::{Demux as _, Error, IsoBmff, Packet, Source};

    use super::*;
    use crate::files::Watch;

    fn titled(title: &str) -> Said {
        let mut said = Said::default();
        said.text.title = Some(title.into());
        said
    }

    fn folder(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit")
            .join(name);
        fs::create_dir_all(&dir).expect("make the folder");
        dir
    }

    fn fixture(name: &str) -> Vec<u8> {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fs::read(fixtures.join(name)).expect("a fixture")
    }

    /// The top of a file by the kinds of its boxes, and where each lies.
    fn top(bytes: &[u8]) -> Vec<([u8; 4], Range<usize>)> {
        Boxes::of(bytes)
            .map(|part| part.expect("whole"))
            .map(|part| (part.kind, part.at..part.at + part.whole.len()))
            .collect()
    }

    /// A new file as a reader sees it, without writing it.
    struct Planned<'a, 'p> {
        pieces: &'a mut Pieces<'p>,
        layout: &'a Layout,
    }

    impl Source for Planned<'_, '_> {
        fn len(&self) -> u64 {
            let rest = self.pieces.len() - self.layout.rest;
            self.layout.old.start + length(&self.layout.new) + rest
        }

        fn read_exact_at(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Error> {
            let (start, new) = (self.layout.old.start, &self.layout.new);
            let end = start + length(new);
            for (at, byte) in (at..).zip(buf.iter_mut()) {
                if (start..end).contains(&at) {
                    *byte = new[usize::try_from(at - start).expect("small")];
                    continue;
                }
                let at = if at < start {
                    at
                } else {
                    at - end + self.layout.rest
                };
                self.pieces.peek(at, std::slice::from_mut(byte))?;
            }
            Ok(())
        }
    }

    fn samples(source: &mut impl Source) -> Vec<Packet> {
        let mut demux = IsoBmff::open(source).expect("an MP4");
        let next = || demux.read_packet(source).expect("readable");
        std::iter::from_fn(next).collect()
    }

    /// Two tables in two tracks, whose second is in the wide form, and the
    /// contents of a `moov` with them.
    fn two(narrow: &[u32], wide: &[u64]) -> Vec<u8> {
        let count = |entries: usize| u32::try_from(entries).expect("few").to_be_bytes();
        let narrow = [
            vec![0; 4],
            count(narrow.len()).to_vec(),
            narrow.iter().flat_map(|at| at.to_be_bytes()).collect(),
        ];
        let wide = [
            vec![0; 4],
            count(wide.len()).to_vec(),
            wide.iter().flat_map(|at| at.to_be_bytes()).collect(),
        ];
        let track = |table: Vec<u8>| {
            let table = [boxed(b"stsc", &[9; 6]), table, boxed(b"stss", &[8; 3])].concat();
            let media = boxed(b"mdia", &boxed(b"minf", &boxed(b"stbl", &table)));
            boxed(b"trak", &[boxed(b"tkhd", &[7; 5]), media].concat())
        };
        let tracks = [
            track(boxed(b"stco", &narrow.concat())),
            track(boxed(b"co64", &wide.concat())),
        ];
        [boxed(b"mvhd", &[6; 4]), tracks.concat()].concat()
    }

    #[test]
    fn places_behind_the_description_move_and_others_do_not() {
        let movie = two(&[10, 500, 499], &[10, 500, 1 << 33]);
        // It takes the place of one that was 20 bytes shorter.
        let old = length(&movie) + 8 - 20;
        let (movie, shift) = moved(movie, old, 500).expect("moved");
        assert_eq!(shift, 20);
        assert_eq!(movie, two(&[10, 520, 499], &[10, 520, (1 << 33) + 20]));
    }

    #[test]
    fn a_table_without_room_for_its_places_becomes_a_wide_one() {
        let high = u32::MAX - 30;
        let (few, far) = ([500, high], [500, u64::from(high)]);
        // Twenty bytes more are fine for the first table, and it stays.
        let movie = two(&few, &far);
        let old = length(&movie) + 8 - 20;
        let (same, shift) = moved(movie, old, 500).expect("moved");
        assert_eq!(shift, 20);
        assert_eq!(same.len(), two(&few, &far).len());
        // With forty it has to grow, by eight more.
        let movie = two(&few, &far);
        let old = length(&movie) + 8 - 40;
        let before = movie.len();
        let (movie, shift) = moved(movie, old, 500).expect("moved");
        assert_eq!((shift, movie.len()), (48, before + 8));
        let mut tables = Vec::new();
        collect(&movie, 0, [0; 4], 0, &mut tables).expect("well formed");
        assert!(tables.iter().all(|table| table.wide));
        for table in tables {
            assert_eq!(table.furthest, u64::from(high) + 48);
            let first = number(&movie, table.entries.start).map(u64::from_be_bytes);
            assert_eq!(first, Some(548));
        }
    }

    #[test]
    fn one_wide_table_may_take_another_over_the_limit() {
        let mut both = two(&[500, u32::MAX - 42], &[]);
        both.extend(two(&[500, u32::MAX - 39], &[]));
        let old = length(&both) + 8 - 40;
        // Forty are too much for the second only, and its eight for the first.
        let (_, shift) = moved(both, old, 500).expect("moved");
        assert_eq!(shift, 56);
    }

    #[test]
    fn a_table_that_does_not_fit_is_damage() {
        let track = |table: Vec<u8>| {
            let media = boxed(b"mdia", &boxed(b"minf", &boxed(b"stbl", &table)));
            boxed(b"trak", &media)
        };
        let endless = boxed(b"stco", b"\0\0\0\0\xFF\xFF\xFF\xFF\0\0\0\x01");
        let short = boxed(b"co64", b"\0\0\0\0");
        for table in [endless, short] {
            assert_eq!(moved(track(table), 0, 0), Err(Unmoved::Damaged));
        }
        let keys = track(boxed(b"saio", &[0; 12]));
        assert_eq!(moved(keys, 0, 0), Err(Unmoved::Unknown));
    }

    #[test]
    fn places_in_fragments_are_corrected() {
        let rule = Rule {
            from: 100,
            shift: 7,
        };
        let header = |flags: u8, rest: &[u8]| {
            boxed(b"tfhd", &[&[0, 0, 0, flags, 0, 0, 0, 1][..], rest].concat())
        };
        let track = |header| boxed(b"traf", &[header, boxed(b"trun", &[1; 9])].concat());
        let file = |place: u64| {
            let parts = [
                boxed(b"mfhd", &[0; 8]),
                track(header(1, &place.to_be_bytes())),
                track(header(2, &place.to_be_bytes())),
            ];
            parts.concat()
        };
        let mut contents = file(200);
        fragment(&mut contents, rule).expect("well formed");
        let mut expected = file(200);
        let at = 16 + 8 + 8 + 8;
        expected[at..at + 8].copy_from_slice(&207u64.to_be_bytes());
        assert_eq!(contents, expected);

        let table = |wide: bool, places: [u64; 2]| {
            let mut out = vec![u8::from(wide), 0, 0, 0, 0, 0, 0, 1];
            // One, two and three bytes behind each.
            out.extend([0, 0, 0, 0b00_01_10, 0, 0, 0, 2]);
            for place in places {
                let (time, place) = (5u64.to_be_bytes(), place.to_be_bytes());
                let from = if wide { 0 } else { 4 };
                out.extend([&time[from..], &place[from..], &[9; 6]].concat());
            }
            boxed(b"tfra", &out)
        };
        for wide in [false, true] {
            let file = |places| {
                let end = boxed(b"mfro", &[0; 8]);
                [table(wide, places), table(true, places), end].concat()
            };
            let mut contents = file([50, 100]);
            index(&mut contents, rule).expect("well formed");
            assert_eq!(contents, file([50, 107]));
        }
        // More entries than there are, and a place with no room.
        let mut cut = table(true, [1, 2]);
        let end = cut.len();
        cut[end - 30] = 0;
        cut[23] = 200;
        assert_eq!(index(&mut cut, rule), None);
        let last = u64::from(u32::MAX);
        assert_eq!(index(&mut table(false, [1, last]), rule), None);
    }

    /// The fixture with its description in front of the media, which ends at
    /// `end` in the file, behind a hole. Only what is not zero is written.
    #[cfg(unix)]
    fn far(path: &Path, end: u64) -> Vec<Packet> {
        use std::os::unix::fs::FileExt as _;

        let bytes = fixture("av.mp4");
        let parts = top(&bytes);
        let of = |kind: &[u8; 4]| {
            let found = parts.iter().find(|(other, _)| other == kind);
            found.expect("there").1.clone()
        };
        let (start, media, old) = (of(b"ftyp"), of(b"mdat"), of(b"moov"));
        let inside = media.start + 8..media.end;
        let front = length(&bytes[start.clone()]) + length(&bytes[old.clone()]);
        let to = end - length(&bytes[inside.clone()]);
        let shift = to - u64::try_from(inside.start).expect("small");
        let rule = Rule {
            from: 0,
            shift: i64::try_from(shift).expect("fits"),
        };
        let mut movie = bytes[old.start + 8..old.end].to_vec();
        let mut tables = Vec::new();
        collect(&movie, 0, [0; 4], 0, &mut tables).expect("well formed");
        for table in tables {
            for at in table.entries.step_by(4) {
                rule.apply::<4>(&mut movie, at).expect("has room");
            }
        }
        let size = (end - front).to_be_bytes();
        let head = [
            &bytes[start],
            &boxed(b"moov", &movie),
            b"\0\0\0\x01mdat",
            &size,
        ]
        .concat();
        let file = File::create(path).expect("create");
        file.write_all_at(&head, 0).expect("write");
        file.write_all_at(&bytes[inside], to).expect("write");
        samples(&mut cutlass_isobmff::SliceSource::new(&bytes))
    }

    #[cfg(unix)]
    #[test]
    fn media_that_moves_past_four_gigabytes_is_still_found() {
        let path = folder("far").join("far.mp4");
        // Every place fits 32 bits as it is, and none does with a longer title.
        let expected = far(&path, u64::from(u32::MAX));
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(std::slice::from_ref(&path), &watch).expect("open");
        let said = titled(&"long ".repeat(2000));
        let layout = plan(&mut pieces, &control, &said).expect("planned");
        assert!(layout.shift > 10_000);
        let count = |kind: &[u8; 4]| layout.new.windows(4).filter(|four| four == kind).count();
        assert_eq!((count(b"stco"), count(b"co64")), (0, 2));
        let mut planned = Planned {
            pieces: &mut pieces,
            layout: &layout,
        };
        assert_eq!(samples(&mut planned), expected);
        fs::remove_file(&path).expect("remove");
    }

    /// Writes the file with this title and gives it back.
    fn rewritten(name: &str, bytes: &[u8], said: &Said) -> Result<Vec<u8>, MediaError> {
        let path = folder("edit").join(name);
        fs::write(&path, bytes).expect("write");
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(std::slice::from_ref(&path), &watch).expect("open");
        let layout = plan(&mut pieces, &control, said)?;
        let mut copy = Copy {
            pieces: &mut pieces,
            control: &control,
            name: &path,
            out: Vec::new(),
        };
        copy.write(&layout)?;
        Ok(copy.out)
    }

    #[test]
    fn free_space_is_used_to_the_last_byte() {
        let old = fixture("noted.m4a");
        let parts = top(&old);
        let kinds: Vec<_> = parts.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, [*b"ftyp", *b"moov", *b"free", *b"mdat"]);
        let media = parts[3].1.clone();
        // How long the description is with a title of one letter.
        let one = top(&rewritten("free", &old, &titled("x")).expect("written"))[1]
            .1
            .len();
        let room = media.start - parts[1].1.start;
        // All of it, a box without contents left over, seven bytes, which are
        // too few for a box, and one byte more than there is.
        for (left, moves) in [(0, false), (8, false), (7, true), (1, true), (-1, true)] {
            let title = usize::try_from(room as isize - one as isize + 1 - left).expect("long");
            let new = rewritten("free", &old, &titled(&"x".repeat(title))).expect("written");
            let parts = top(&new);
            let at = parts.last().expect("the media").1.start;
            assert_eq!(at != media.start, moves, "{left}");
            let has_free = parts.iter().any(|(kind, _)| kind == b"free");
            assert_eq!(has_free, left != 0, "{left}");
            let read = |bytes| samples(&mut cutlass_isobmff::SliceSource::new(bytes));
            assert_eq!(read(&new), read(&old));
        }
    }

    #[test]
    fn what_the_old_description_said_is_not_left_in_free_space() {
        let old = fixture("noted.m4a");
        let long = rewritten("less", &old, &titled(&"secret ".repeat(100))).expect("written");
        let short = rewritten("less", &long, &titled("t")).expect("written");
        assert_eq!(short.len(), long.len());
        assert!(!short.windows(6).any(|six| six == b"secret"));
        let read = |bytes| samples(&mut cutlass_isobmff::SliceSource::new(bytes));
        assert_eq!(read(&short), read(&old));
    }

    /// Free space that is larger than a size of four bytes can say, in one box
    /// and in two. Hardly any of it is on the disk.
    #[cfg(unix)]
    #[test]
    fn free_space_of_any_size_is_passed_over() {
        use std::os::unix::fs::FileExt as _;

        let old = fixture("noted.m4a");
        let parts = top(&old);
        let (free, media) = (parts[2].1.clone(), parts[3].1.clone());
        let expected = samples(&mut cutlass_isobmff::SliceSource::new(&old));
        let path = folder("space").join("space.m4a");
        for boxes in [vec![5u64 << 30], vec![3 << 30, 3 << 30], vec![1 << 30]] {
            // The media is so much further behind than it was.
            let by = boxes.iter().sum::<u64>() - length(&old[free.clone()]);
            let rule = Rule {
                from: 0,
                shift: i64::try_from(by).expect("fits"),
            };
            let mut movie = old[parts[1].1.clone()][8..].to_vec();
            let size = length(&movie) + 8;
            let mut tables = Vec::new();
            collect(&movie, 0, [0; 4], 0, &mut tables).expect("well formed");
            for table in tables.iter().rev() {
                widen(&mut movie, table, rule).expect("widened");
            }
            // Wider tables take from the free space.
            let wider = length(&movie) + 8 - size;
            let file = File::create(&path).expect("create");
            let front = [&old[..parts[1].1.start], &boxed(b"moov", &movie)].concat();
            file.write_all_at(&front, 0).expect("write");
            let mut at = length(&front);
            for (number, whole) in boxes.iter().enumerate() {
                let whole = whole - if number == 0 { wider } else { 0 };
                file.write_all_at(&free_head(whole), at).expect("write");
                at += whole;
            }
            file.write_all_at(&old[media.clone()], at).expect("write");

            let control = Control::idle();
            let watch = Watch::new(&control);
            let mut pieces = Pieces::open(std::slice::from_ref(&path), &watch).expect("open");
            let layout = plan(&mut pieces, &control, &titled("t")).expect("planned");
            assert!(layout.new.len() < 10_000, "{}", layout.new.len());
            assert_eq!(layout.shift, 0);
            let mut planned = Planned {
                pieces: &mut pieces,
                layout: &layout,
            };
            assert_eq!(planned.len(), at + length(&old[media.clone()]));
            assert_eq!(samples(&mut planned), expected);
            // All of it is one box, which ends where the media starts.
            let moov = u64::from(u32::from_be_bytes(number(&layout.new, 0).expect("a size")));
            let inside = usize::try_from(moov).expect("small");
            let head = free_head(at - layout.old.start - moov);
            assert_eq!(head.len(), if boxes == [1 << 30] { 8 } else { 16 });
            assert_eq!(layout.new[inside..][..head.len()], head);
        }
        fs::remove_file(&path).expect("remove");
    }

    #[test]
    fn what_is_no_mp4_is_told_apart_from_what_is_broken() {
        let whole = fixture("av.mp4");
        let media = top(&whole)[2].1.clone();
        let cases: [(&str, &[u8], bool, &str); 5] = [
            ("text", b"<html>not here</html>", false, "not an MP4"),
            ("empty", b"", false, "missing"),
            ("webm", &fixture("webm/vp9.webm"), true, "not an MP4"),
            ("cut", &whole[..media.end], false, "missing"),
            ("torn", &whole[..whole.len() - 9], false, "cut short"),
        ];
        for (name, bytes, is_other, reason) in cases {
            let error = rewritten(name, bytes, &titled("t")).expect_err("refused");
            let is_unfit = matches!(error, MediaError::InputUnfit { .. });
            assert_eq!(is_unfit, is_other, "{name}: {error:?}");
            assert!(error.to_string().contains(reason), "{name}: {error}");
        }
    }

    #[test]
    fn an_index_in_front_needs_free_space() {
        let noted = fixture("noted.m4a");
        let parts = top(&noted);
        let index = boxed(b"sidx", &[0; 24]);
        let start = parts[0].1.end;
        let with_index = [&noted[..start], &index, &noted[start..]].concat();
        rewritten("index", &with_index, &titled("t")).expect("there is room");
        let long = titled(&"x".repeat(5000));
        let error = rewritten("index", &with_index, &long).expect_err("no room");
        assert!(matches!(error, MediaError::InputUnfit { .. }), "{error:?}");
    }
}
