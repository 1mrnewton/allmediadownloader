//! The tag at the start of an MP3: ID3v2.3, and 2.4 where a file has that.
//!
//! It is a list of frames with a name of four letters each. Those that are not
//! set anew stay as they are, which goes for the note about gapless playing
//! too. 2.3 is what a new tag is written in, because every player reads it.
//!
//! What differs between the two versions is how a size is written, the text
//! (UTF-16 in 2.3, UTF-8 in 2.4) and the date, which is a year and a day in 2.3.
//!
//! Older files have their words in the last 128 bytes, ID3v1, with room for
//! 30 letters each. A file with both would say two things, so these go. What
//! only they say moves into the tag.

use allmedia_media::MediaError;
use cutlass_isobmff::Source as _;
use cutlass_mp3_container::id3v2_tag_bytes;

use crate::{
    files::Pieces,
    tags::{Picture, Said, fields, fields_mut, found},
};

/// The header of a tag, and of a frame.
pub(crate) const HEAD: usize = 10;

const TITLE: &[u8; 4] = b"TIT2";
const ARTIST: &[u8; 4] = b"TPE1";
const ALBUM: &[u8; 4] = b"TALB";
const COMMENT: &[u8; 4] = b"COMM";
const COVER: &[u8; 4] = b"APIC";
const GENRE: &[u8; 4] = b"TCON";
const TRACK: &[u8; 4] = b"TRCK";
/// The year and the day of 2.3, and the time of that day.
const DATE: [&[u8; 4]; 3] = [b"TYER", b"TDAT", b"TIME"];
/// The whole date of 2.4.
const WHOLE_DATE: &[u8; 4] = b"TDRC";

/// How long the words at the end are.
const V1: usize = 128;

const OTHER_KIND: &str = "its tag is of a kind that can't be changed yet";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    Three,
    Four,
}

impl Version {
    fn size(self, size: usize) -> [u8; 4] {
        match self {
            Self::Three => u32::try_from(size).unwrap_or(u32::MAX).to_be_bytes(),
            Self::Four => in_sevens(size),
        }
    }

    /// A text with the number of its kind in front, and `between` the two.
    fn text(self, between: &[u8], text: &str) -> Vec<u8> {
        match self {
            Self::Four => [b"\x03", between, text.as_bytes()].concat(),
            Self::Three if text.is_ascii() => [b"\0", between, text.as_bytes()].concat(),
            Self::Three => {
                let units = text.encode_utf16().flat_map(u16::to_le_bytes);
                let mut out = [b"\x01", between, b"\xFF\xFE"].concat();
                out.extend(units);
                out
            }
        }
    }
}

/// A number with seven bits in each byte, as sizes are written here.
fn in_sevens(size: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|by| u8::try_from((size >> by) & 0x7F).unwrap_or(0))
}

fn of_sevens(bytes: [u8; 4]) -> Option<usize> {
    let mut size = 0;
    for byte in bytes {
        if byte > 0x7F {
            return None;
        }
        size = size << 7 | usize::from(byte);
    }
    Some(size)
}

/// A whole tag with these frames.
fn tag(version: Version, frames: &[u8]) -> Vec<u8> {
    let number = match version {
        Version::Three => 3,
        Version::Four => 4,
    };
    let head = [b'I', b'D', b'3', number, 0, 0];
    [&head[..], &in_sevens(frames.len()), frames].concat()
}

fn put(out: &mut Vec<u8>, version: Version, name: &[u8; 4], contents: &[u8]) {
    out.extend(name);
    out.extend(version.size(contents.len()));
    out.extend([0; 2]);
    out.extend(contents);
}

/// The frames with these words.
fn frames(said: &Said, version: Version) -> Vec<u8> {
    let mut out = Vec::new();
    let [title, artist, album, date, comment] =
        fields(&said.text).map(|text| text.filter(|text| !text.is_empty()));
    for (name, text) in [(TITLE, title), (ARTIST, artist), (ALBUM, album)] {
        if let Some(text) = text {
            put(&mut out, version, name, &version.text(b"", text));
        }
    }
    match (version, date) {
        (_, None) => {}
        (Version::Four, Some(date)) => {
            put(&mut out, version, WHOLE_DATE, &version.text(b"", date));
        }
        (Version::Three, Some(date)) => {
            let (year, day) = split(date);
            put(&mut out, version, DATE[0], &version.text(b"", year));
            if let Some(day) = day {
                put(&mut out, version, DATE[1], &version.text(b"", &day));
            }
        }
    }
    if let Some(text) = comment {
        // In English, because nobody says in what, and with no name.
        let mut contents = version.text(b"eng", text);
        let name: &[u8] = match contents[0] {
            1 => b"\xFF\xFE\0\0",
            _ => b"\0",
        };
        contents.splice(4..4, name.iter().copied());
        put(&mut out, version, COMMENT, &contents);
    }
    if let Some(cover) = &said.cover {
        let kind = match cover.picture {
            Picture::Jpeg => "image/jpeg",
            Picture::Png => "image/png",
        };
        // The front cover, and no words about it.
        let head = [b"\0", kind.as_bytes(), b"\0\x03\0"].concat();
        put(
            &mut out,
            version,
            COVER,
            &[&head, &cover.bytes[..]].concat(),
        );
    }
    out
}

/// The year of a date, and its day and month in four figures where it has
/// them: `2024-05-17` is 2024 and 1705.
fn split(date: &str) -> (&str, Option<String>) {
    let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let Some((year, rest)) = date.split_at_checked(4).filter(|(year, _)| is_number(year)) else {
        return (date, None);
    };
    let mut parts = rest.split(['-', 'T', ' ']);
    let day = match (parts.next(), parts.next(), parts.next()) {
        (Some(""), Some(month), Some(day))
            if [month, day]
                .iter()
                .all(|two| two.len() == 2 && is_number(two)) =>
        {
            Some(format!("{day}{month}"))
        }
        _ => None,
    };
    (year, day)
}

/// A tag with these words for a file that is being made, or nothing when there
/// are none.
pub(crate) fn new(said: &Said) -> Vec<u8> {
    let frames = frames(said, Version::Three);
    match frames.is_empty() {
        true => frames,
        false => tag(Version::Three, &frames),
    }
}

/// Two tags of 2.3, one behind the other, as one of the same length. Most
/// players read only the first.
pub(crate) fn joined(first: &[u8], second: &[u8]) -> Option<Vec<u8>> {
    let frames = |tag: &[u8]| match tag.get(..HEAD)? {
        [b'I', b'D', b'3', 3, _, 0, ..] => Some(tag[HEAD..].to_vec()),
        _ => None,
    };
    // The space for the second header is left empty, which ends the list.
    let all = [frames(first)?, frames(second)?, vec![0; HEAD]].concat();
    Some(tag(Version::Three, &all))
}

/// Which of [`fields`] a frame is about.
fn field(name: [u8; 4], contents: &[u8]) -> Option<usize> {
    match &name {
        TITLE => Some(0),
        ARTIST => Some(1),
        ALBUM => Some(2),
        name if name == WHOLE_DATE || DATE.contains(&name) => Some(3),
        // Those with a name are about something else.
        COMMENT => {
            let wide = matches!(contents.first(), Some(1 | 2));
            let name = contents.get(4..).unwrap_or_default();
            let is_bare = match wide {
                true => matches!(
                    name,
                    [0, 0, ..] | [0xFF, 0xFE, 0, 0, ..] | [0xFE, 0xFF, 0, 0, ..]
                ),
                false => name.first() == Some(&0),
            };
            is_bare.then_some(4)
        }
        _ => None,
    }
}

/// What stays of a tag.
#[derive(Debug, Default, PartialEq, Eq)]
struct Kept {
    frames: Vec<u8>,
    /// Which of [`fields`] are among them.
    fields: [bool; 5],
    genre: bool,
    track: bool,
}

fn is_name(name: [u8; 4]) -> bool {
    name.iter()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// How long the contents of a frame are, which `rest` starts with. `None` when
/// that can't be told.
///
/// A size has seven bits in each byte in 2.4. Some programs wrote it like one of
/// 2.3 all the same. The two are the same up to 127. Above, the right one is the
/// one that leads to another frame, to free space or to the end.
fn size_of(version: Version, size: [u8; 4], rest: &[u8]) -> Option<usize> {
    let plain = usize::try_from(u32::from_be_bytes(size)).ok()?;
    let sevens = of_sevens(size);
    if version == Version::Three || sevens == Some(plain) {
        return Some(plain);
    }
    let leads_on = |size: &usize| {
        rest.get(*size..).is_some_and(|next| {
            let name = next.first_chunk().filter(|_| next.len() > HEAD);
            name.is_some_and(|name| is_name(*name)) || next.iter().all(|byte| *byte == 0)
        })
    };
    sevens.into_iter().chain([plain]).find(leads_on)
}

/// The frames of a tag that stay. The list ends at free space, or where it is
/// broken. `None` when it is written in a way that is not known here.
fn kept(version: Version, mut list: &[u8], said: &Said) -> Option<Kept> {
    let new = fields(&said.text);
    let mut kept = Kept::default();
    while let Some((head, rest)) = list.split_first_chunk::<HEAD>() {
        let [a, b, c, d, size @ .., _, _] = *head;
        let name = [a, b, c, d];
        if !is_name(name) {
            break;
        }
        let size = size_of(version, size, rest)?;
        let Some((contents, next)) = rest.split_at_checked(size) else {
            break;
        };
        list = next;
        let field = field(name, contents);
        if field.is_some_and(|field| new[field].is_some()) || name == *COVER && said.cover.is_some()
        {
            continue;
        }
        if let Some(field) = field {
            kept.fields[field] = true;
        }
        kept.genre |= name == *GENRE;
        kept.track |= name == *TRACK;
        kept.frames.extend(name);
        kept.frames.extend(version.size(size));
        kept.frames.extend(&head[8..]);
        kept.frames.extend(contents);
    }
    Some(kept)
}

/// What the last 128 bytes say, in the letters of western Europe.
fn of_v1(end: &[u8; V1]) -> (Said, Option<u8>) {
    let mut said = Said::default();
    let places = [3..33, 33..63, 63..93, 93..97, 97..127];
    for (place, field) in places.into_iter().zip(fields_mut(&mut said.text)) {
        let text: String = end[place]
            .iter()
            .take_while(|byte| **byte != 0)
            .map(|byte| char::from(*byte))
            .collect();
        *field = found(text.trim_end().as_bytes());
    }
    (said, Some(end[127]).filter(|genre| *genre < 192))
}

/// How the start of an MP3 is changed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) new: Vec<u8>,
    /// Where the media starts in the old file, and where it ends.
    pub(crate) media: std::ops::Range<u64>,
}

/// Works out the new tag of a file that is known to be MP3.
pub(crate) fn plan(pieces: &mut Pieces<'_>, said: &Said) -> Result<Change, MediaError> {
    let path = pieces
        .first_path()
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    let other_kind = || MediaError::unfit(&path, OTHER_KIND, Vec::new());
    let len = pieces.len();
    let mut read = |at: u64, bytes: &mut [u8]| {
        let result = pieces.read_exact_at(at, bytes);
        result.map_err(|error| match pieces.take_fault() {
            Some((path, system)) => MediaError::input(path, &system),
            None => MediaError::unreadable(&path, format!("it is damaged: {error}")),
        })
    };

    let mut head = [0; HEAD];
    read(0, &mut head)?;
    let old = id3v2_tag_bytes(&head).ok().flatten();
    let (mut version, mut stay, start) = (Version::Three, Kept::default(), old.unwrap_or(0));
    if let Some(old) = old {
        // Flags are for tags that are packed or go on at the end.
        version = match head {
            [_, _, _, 3, _, 0, ..] => Version::Three,
            [_, _, _, 4, _, 0, ..] => Version::Four,
            _ => return Err(other_kind()),
        };
        let mut list = vec![0; usize::try_from(old).unwrap_or(0).saturating_sub(HEAD)];
        read(u64::try_from(HEAD).unwrap_or(0), &mut list)?;
        stay = kept(version, &list, said).ok_or_else(other_kind)?;
        let mut next = [0; HEAD];
        read(old, &mut next)?;
        if id3v2_tag_bytes(&next).ok().flatten().is_some() {
            return Err(other_kind());
        }
    }

    let mut media = start..len;
    let mut end = [0; V1];
    if let Some(at) = len.checked_sub(128).filter(|at| *at >= start) {
        read(at, &mut end)?;
        if end.starts_with(b"TAG") {
            media.end = at;
            let words = moved(&end, version, &stay, said);
            stay.frames.extend(words);
        }
    }
    let frames = [stay.frames, frames(said, version)].concat();
    let new = match frames.is_empty() {
        true => frames,
        false => tag(version, &frames),
    };
    // No reader goes through a longer one, the one here among them.
    if new
        .get(..HEAD)
        .is_some_and(|head| id3v2_tag_bytes(head).is_err())
    {
        return Err(MediaError::unfit(
            &path,
            "its tag would have more than 16 MB",
            Vec::new(),
        ));
    }
    Ok(Change { new, media })
}

/// The frames for what the end of a file says, and neither the frames that stay
/// nor the new words do.
fn moved(end: &[u8; V1], version: Version, stay: &Kept, said: &Said) -> Vec<u8> {
    let (mut old, genre) = of_v1(end);
    let others = stay.fields.iter().zip(fields(&said.text));
    for (old, (stays, new)) in fields_mut(&mut old.text).into_iter().zip(others) {
        if *stays || new.is_some() {
            *old = None;
        }
    }
    let mut out = frames(&old, version);
    // The last byte of a comment that is over before it.
    let track = (end[125] == 0 && end[126] != 0).then_some(end[126]);
    if let Some(track) = track.filter(|_| !stay.track) {
        let text = version.text(b"", &track.to_string());
        put(&mut out, version, TRACK, &text);
    }
    if let Some(genre) = genre.filter(|_| !stay.genre) {
        let text = match version {
            Version::Three => format!("({genre})"),
            Version::Four => genre.to_string(),
        };
        put(&mut out, version, GENRE, &version.text(b"", &text));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(title: &str) -> Said {
        let mut said = Said::default();
        said.text.title = Some(title.into());
        said
    }

    #[test]
    fn a_date_becomes_a_year_and_a_day() {
        let day = |text: &str| Some(text.to_owned());
        assert_eq!(split("2024-05-17"), ("2024", day("1705")));
        assert_eq!(split("2024-05-17T10:00:00Z"), ("2024", day("1705")));
        assert_eq!(split("2024"), ("2024", None));
        assert_eq!(split("2024-05"), ("2024", None));
        assert_eq!(split("20240517"), ("2024", None));
        assert_eq!(split("May 2024"), ("May 2024", None));
        assert_eq!(split("été"), ("été", None));
    }

    #[test]
    fn a_size_has_seven_bits_in_a_byte() {
        for size in [0, 127, 128, 300, (1 << 28) - 1] {
            assert_eq!(of_sevens(in_sevens(size)), Some(size));
        }
        assert_eq!(in_sevens(300), [0, 0, 2, 44]);
        assert_eq!(of_sevens([0, 0, 0, 128]), None);
    }

    #[test]
    fn text_is_in_letters_that_the_version_has() {
        let three = frames(&said("a"), Version::Three);
        assert_eq!(three, b"TIT2\0\0\0\x02\0\0\0a");
        let three = frames(&said("é"), Version::Three);
        assert_eq!(three, b"TIT2\0\0\0\x05\0\0\x01\xFF\xFE\xE9\0");
        let four = frames(&said("é"), Version::Four);
        assert_eq!(four, b"TIT2\0\0\0\x03\0\0\x03\xC3\xA9");
    }

    #[test]
    fn what_is_not_set_stays_and_a_broken_rest_goes() {
        let mut list = frames(&said("old"), Version::Three);
        let note = b"\0engiTunSMPB\0 0";
        let mut others = Vec::new();
        put(&mut others, Version::Three, b"TCON", b"\0Jazz");
        put(&mut others, Version::Three, COMMENT, note);
        list.extend(&others);
        put(&mut list, Version::Three, COMMENT, b"\0eng\0words");
        let mut new = said("new");
        new.text.comment = Some(String::new());
        let kept = |list: &[u8]| kept(Version::Three, list, &new).map(|kept| kept.frames);
        assert_eq!(kept(&list), Some(others.clone()));
        list.extend([0; 40]);
        assert_eq!(kept(&list), Some(others.clone()));
        let broken = [&others[..], b"TPE1\xFF\xFF\xFF\xFF\0\0?"].concat();
        assert_eq!(kept(&broken), Some(others));
        assert_eq!(kept(b"TPE1"), Some(Vec::new()));
    }

    #[test]
    fn two_tags_become_one_of_the_same_length() {
        let (a, b) = (new(&said("a")), new(&said("é")));
        let one = joined(&a, &b).expect("joined");
        assert_eq!(one.len(), a.len() + b.len());
        assert_eq!(
            of_sevens([one[6], one[7], one[8], one[9]]),
            Some(one.len() - HEAD)
        );
        assert_eq!(one[HEAD..a.len()], a[HEAD..]);
        assert!(one.ends_with(&[&b[HEAD..], &[0; HEAD]].concat()));
        assert_eq!(joined(&a, b"none"), None);
        assert_eq!(new(&Said::default()), b"");
    }

    #[test]
    fn the_words_at_the_end_move_to_the_start() {
        let mut end = [0; V1];
        end[..3].copy_from_slice(b"TAG");
        end[3..6].copy_from_slice(b"old");
        end[33..38].copy_from_slice(b"Zo\xEB  ");
        end[127] = 8;
        end[126] = 5;
        let mut new = said("new");
        new.text.date = Some("2024".into());
        let want = [
            frames(
                &{
                    let mut old = Said::default();
                    old.text.artist = Some("Zoë".into());
                    old
                },
                Version::Three,
            ),
            b"TRCK\0\0\0\x02\0\0\x005".to_vec(),
            b"TCON\0\0\0\x04\0\0\0(8)".to_vec(),
        ];
        let none = Kept::default();
        assert_eq!(moved(&end, Version::Three, &none, &new), want.concat());
        // What the tag has already counts, and the rest is added to it.
        let mut stay = Kept {
            track: true,
            ..Kept::default()
        };
        let four = b"TPE1\0\0\0\x05\0\0\x03Zo\xC3\xABTCON\0\0\0\x02\0\0\x038";
        assert_eq!(moved(&end, Version::Four, &stay, &new), four);
        stay.fields[1] = true;
        stay.genre = true;
        assert_eq!(moved(&end, Version::Four, &stay, &new), b"");
    }

    #[test]
    fn a_size_that_is_written_the_old_way_is_found_out() {
        let frame = |name: &[u8; 4], size: [u8; 4], contents: &[u8]| {
            [&name[..], &size, b"\0\0", contents].concat()
        };
        // Zeros in the picture do not pass for free space.
        let mut picture = vec![7; 320];
        picture[180..250].fill(0);
        let plain = frame(COVER, 320u32.to_be_bytes(), &picture);
        let right = frame(COVER, in_sevens(320), &picture);
        // One whose size has a byte that no number of seven bits has.
        let odd = frame(b"PRIV", 200u32.to_be_bytes(), &[9; 200]);
        let right_odd = frame(b"PRIV", in_sevens(200), &[9; 200]);
        let artist = frame(ARTIST, in_sevens(4), b"\x03she");
        let track = frame(TRACK, in_sevens(2), b"\x037");
        let of = |list: &[u8]| kept(Version::Four, list, &said("new"));
        let want = [&right[..], &artist, &right_odd, &track].concat();
        for list in [
            [&plain[..], &artist, &odd, &track].concat(),
            [&right[..], &artist, &right_odd, &track, &[0; 30]].concat(),
        ] {
            let kept = of(&list).expect("understood");
            assert_eq!(kept.frames, want);
            assert_eq!(kept.fields, [false, true, false, false, false]);
            assert!(kept.track && !kept.genre);
        }
        // At the end, and in front of free space.
        for end in [0, 5, 40] {
            let list = [&plain[..], &vec![0; end]].concat();
            assert_eq!(of(&list).map(|kept| kept.frames), Some(right.clone()));
        }
        // One that leads nowhere either way.
        let lost = frame(COVER, 300u32.to_be_bytes(), &picture);
        assert_eq!(of(&[&lost[..], &artist].concat()), None);
    }
}
