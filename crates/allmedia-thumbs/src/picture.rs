//! What kind of picture a file is and how large, read from its first bytes.
//!
//! The file comes from a stranger, and whoever shows it decodes it whole. So
//! the readers here refuse what they don't understand completely, and look
//! for every size that a decoder would make room for, not only for the first.
//!
//! They also look for the end of the picture. Not every server says how long a
//! file is, and then one that was cut on the way looks like a whole one. The
//! window would show half of it or nothing, for as long as the file is kept.

/// The kinds of picture that are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Jpeg,
    Png,
    WebP,
    Gif,
}

impl Format {
    pub(crate) const ALL: [Self; 4] = [Self::Jpeg, Self::Png, Self::WebP, Self::Gif];

    /// The usual ending of a file name, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::WebP => "webp",
            Self::Gif => "gif",
        }
    }

    /// The format of a file that starts with `bytes`. [`Format::KNOWN_AFTER`]
    /// of them are enough.
    pub(crate) fn of(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0xff, 0xd8, 0xff, ..] => Some(Self::Jpeg),
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some(Self::Png),
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some(Self::Gif),
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => Some(Self::WebP),
            _ => None,
        }
    }

    /// So many bytes tell every format from everything else.
    pub(crate) const KNOWN_AFTER: usize = 12;
}

/// What the headers of a picture say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) format: Format,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The longest side of anything in the file. One frame of an animation can
    /// claim to be larger than the picture.
    pub(crate) longest_side: u32,
    /// The points of all frames together. That is what a decoder makes room
    /// for: an animation is kept as one whole picture for each frame.
    pub(crate) points: u64,
}

/// Reads the headers of a whole file. `None` if it is none of our formats, is
/// cut off before its end, or contradicts itself.
pub(crate) fn read(file: &[u8]) -> Option<Header> {
    let format = Format::of(file)?;
    let (size, frames) = match format {
        Format::Jpeg => jpeg(file).map(still)?,
        Format::Png => png(file).map(still)?,
        Format::WebP => webp(file)?,
        Format::Gif => gif(file)?,
    };
    if size.width == 0 || size.height == 0 {
        return None;
    }
    Some(Header {
        format,
        width: size.width,
        height: size.height,
        longest_side: frames.longest_side.max(size.width).max(size.height),
        points: frames.points,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    width: u32,
    height: u32,
}

impl Size {
    fn points(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// What all frames of a picture add up to.
#[derive(Default)]
struct Frames {
    longest_side: u32,
    points: u64,
}

impl Frames {
    fn add(&mut self, size: Size) {
        self.longest_side = self.longest_side.max(size.width).max(size.height);
        self.points = self.points.saturating_add(size.points());
    }
}

fn still(size: Size) -> (Size, Frames) {
    let mut frames = Frames::default();
    frames.add(size);
    (size, frames)
}

/// The size in the frame header, which comes after any number of segments, if
/// the mark for the end follows.
fn jpeg(file: &[u8]) -> Option<Size> {
    let mut size = None;
    let mut rest = file.get(2..)?;
    loop {
        // A marker is an FF and a byte that is neither 00 nor FF. Decoders
        // skip what stands between two segments.
        let at = rest
            .windows(2)
            .position(|pair| pair[0] == 0xff && !matches!(pair[1], 0x00 | 0xff))?;
        let marker = rest[at + 1];
        rest = &rest[at + 2..];
        match marker {
            // The picture itself starts here. An FF in it is followed by 00,
            // so this is the end and nothing else. Some programs write more
            // behind it.
            0xda => return size.filter(|_| rest.windows(2).any(|pair| pair == b"\xff\xd9")),
            // Markers without a length have no place in front of it.
            0x01..=0xbf | 0xd0..=0xd9 => return None,
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes(array(rest, 0)?));
        let segment = rest.get(..length)?.get(2..)?;
        // C4, C8 and CC are tables, the others the header of a frame.
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            // A second one could be the size a decoder goes by.
            if size.is_some() {
                return None;
            }
            size = Some(Size {
                height: u16::from_be_bytes(array(segment, 1)?).into(),
                width: u16::from_be_bytes(array(segment, 3)?).into(),
            });
        }
        rest = &rest[length..];
    }
}

/// The size in `IHDR`, which has to be the first chunk, if the last one is
/// there as well.
fn png(file: &[u8]) -> Option<Size> {
    if file.get(8..16)? != b"\0\0\0\x0dIHDR" {
        return None;
    }
    let mut rest = &file[8..];
    loop {
        // Length, name, that many bytes, and a checksum.
        let length = usize::try_from(u32::from_be_bytes(array(rest, 0)?)).ok()?;
        let name: [u8; 4] = array(rest, 4)?;
        rest = rest.get(8..)?.get(length..)?.get(4..)?;
        if &name == b"IEND" {
            break;
        }
    }
    Some(Size {
        width: u32::from_be_bytes(array(file, 16)?),
        height: u32::from_be_bytes(array(file, 20)?),
    })
}

/// The size of the screen, on which each frame is drawn, if the mark for the
/// end is there.
fn gif(file: &[u8]) -> Option<(Size, Frames)> {
    /// The length of the colour table that `flags` announce.
    fn table(flags: u8) -> usize {
        if flags & 0x80 == 0 {
            return 0;
        }
        3 << ((flags & 7) + 1)
    }
    /// Where the row of blocks ends that starts at `at`.
    fn after_blocks(file: &[u8], mut at: usize) -> Option<usize> {
        loop {
            let length = *file.get(at)?;
            at += 1 + usize::from(length);
            if length == 0 {
                return Some(at);
            }
        }
    }

    let screen = Size {
        width: u16::from_le_bytes(array(file, 6)?).into(),
        height: u16::from_le_bytes(array(file, 8)?).into(),
    };
    let mut frames = Frames::default();
    let mut at = 13 + table(*file.get(10)?);
    loop {
        match file.get(at)? {
            // An extension: its kind, then blocks.
            0x21 => at = after_blocks(file, at + 2)?,
            // A frame: place, size and flags, a colour table, the size of the
            // first code, then blocks.
            0x2c => {
                let flags = *file.get(at + 9)?;
                let frame = Size {
                    width: u16::from_le_bytes(array(file, at + 5)?).into(),
                    height: u16::from_le_bytes(array(file, at + 7)?).into(),
                };
                frames.add(Size {
                    width: frame.width.max(screen.width),
                    height: frame.height.max(screen.height),
                });
                at = after_blocks(file, at + 10 + table(flags) + 1)?;
            }
            0x3b => break,
            // Nothing else has a place here, and the window's decoder gives up.
            _ => return None,
        }
    }
    (frames.points > 0).then_some((screen, frames))
}

fn webp(file: &[u8]) -> Option<(Size, Frames)> {
    // How long the file is after the first 8 bytes. An odd length is filled
    // up, except by some programs at the end.
    let length = usize::try_from(u32::from_le_bytes(array(file, 4)?)).ok()?;
    if length > file.len() - 8 + 1 {
        return None;
    }
    let mut chunks = Chunks::new(file.get(12..)?);
    let (name, data) = chunks.next()?;
    if &name != b"VP8X" {
        return webp_frame(&name, data).map(still);
    }

    const ANIMATED: u8 = 0x02;
    let canvas = Size {
        width: u24(data, 4)? + 1,
        height: u24(data, 7)? + 1,
    };
    let mut frames = Frames::default();
    if data[0] & ANIMATED == 0 {
        // A decoder makes room for the size in here before it compares.
        for (name, data) in chunks.by_ref().filter(is_frame) {
            if webp_frame(&name, data)? != canvas {
                return None;
            }
            frames.add(canvas);
        }
    } else {
        for (_, data) in chunks.by_ref().filter(|(name, _)| name == b"ANMF") {
            let place = (u24(data, 0)? * 2, u24(data, 3)? * 2);
            let frame = Size {
                width: u24(data, 6)? + 1,
                height: u24(data, 9)? + 1,
            };
            if place.0 + frame.width > canvas.width || place.1 + frame.height > canvas.height {
                return None;
            }
            let mut parts = Chunks::new(data.get(16..)?);
            for (name, data) in parts.by_ref().filter(is_frame) {
                if webp_frame(&name, data)? != frame {
                    return None;
                }
            }
            if parts.cut {
                return None;
            }
            frames.add(canvas);
        }
    }
    // Decoders also show a last frame that says it reaches past the end.
    (frames.points > 0 && !chunks.cut).then_some((canvas, frames))
}

/// Whether a chunk holds the points of a picture.
fn is_frame((name, _): &Chunk) -> bool {
    matches!(name, b"VP8 " | b"VP8L")
}

/// The size in a chunk that holds the points of a picture.
fn webp_frame(name: &[u8; 4], data: &[u8]) -> Option<Size> {
    const SIDE: u32 = 0x3fff;
    match name {
        // Lossy: three bytes, of which the first bit is 0 for a picture that
        // needs no other, a mark, then two sides with a scale on top.
        b"VP8 " => {
            if data.first()? & 1 != 0 || data.get(3..6)? != b"\x9d\x01\x2a" {
                return None;
            }
            Some(Size {
                width: u32::from(u16::from_le_bytes(array(data, 6)?)) & SIDE,
                height: u32::from(u16::from_le_bytes(array(data, 8)?)) & SIDE,
            })
        }
        // Lossless: a mark, then both sides less one in 14 bits each, one bit
        // for transparency and three for the version, which is 0.
        b"VP8L" => {
            let bits = u32::from_le_bytes(array(data, 1)?);
            if data[0] != 0x2f || bits >> 29 != 0 {
                return None;
            }
            Some(Size {
                width: (bits & SIDE) + 1,
                height: (bits >> 14 & SIDE) + 1,
            })
        }
        _ => None,
    }
}

type Chunk<'a> = ([u8; 4], &'a [u8]);

/// The chunks of a WebP file, up to the first that is cut off.
struct Chunks<'a> {
    rest: &'a [u8],
    /// The last chunk says it is longer than what is left.
    cut: bool,
}

impl<'a> Chunks<'a> {
    fn new(rest: &'a [u8]) -> Self {
        Self { rest, cut: false }
    }
}

impl<'a> Iterator for Chunks<'a> {
    type Item = Chunk<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let name = array(self.rest, 0)?;
        let length = usize::try_from(u32::from_le_bytes(array(self.rest, 4)?)).ok()?;
        let rest = &self.rest[8..];
        let Some(data) = rest.get(..length) else {
            self.cut = true;
            return None;
        };
        // An odd length is filled up, except by some programs at the end.
        self.rest = rest.get(length + length % 2..).unwrap_or_default();
        Some((name, data))
    }
}

fn u24(bytes: &[u8], at: usize) -> Option<u32> {
    let [a, b, c] = array(bytes, at)?;
    Some(u32::from_le_bytes([a, b, c, 0]))
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASELINE: &[u8] = include_bytes!("../tests/pictures/baseline.jpg");
    const PROGRESSIVE: &[u8] = include_bytes!("../tests/pictures/progressive.jpg");
    const PNG: &[u8] = include_bytes!("../tests/pictures/plain.png");
    const LOSSY: &[u8] = include_bytes!("../tests/pictures/lossy.webp");
    const LOSSLESS: &[u8] = include_bytes!("../tests/pictures/lossless.webp");
    const EXTENDED: &[u8] = include_bytes!("../tests/pictures/extended.webp");
    const MOVING_WEBP: &[u8] = include_bytes!("../tests/pictures/moving.webp");
    const GIF: &[u8] = include_bytes!("../tests/pictures/still.gif");
    const MOVING_GIF: &[u8] = include_bytes!("../tests/pictures/moving.gif");

    const FILES: [&[u8]; 9] = [
        BASELINE,
        PROGRESSIVE,
        PNG,
        LOSSY,
        LOSSLESS,
        EXTENDED,
        MOVING_WEBP,
        GIF,
        MOVING_GIF,
    ];

    /// Format, width, height and number of frames.
    fn facts(file: &[u8]) -> Option<(Format, u32, u32, u64)> {
        let header = read(file)?;
        let one = u64::from(header.width) * u64::from(header.height);
        assert_eq!(header.points % one, 0);
        Some((
            header.format,
            header.width,
            header.height,
            header.points / one,
        ))
    }

    #[test]
    fn real_files() {
        use Format::*;
        assert_eq!(facts(BASELINE), Some((Jpeg, 48, 27, 1)));
        assert_eq!(facts(PROGRESSIVE), Some((Jpeg, 48, 27, 1)));
        assert_eq!(facts(PNG), Some((Png, 33, 17, 1)));
        assert_eq!(facts(LOSSY), Some((WebP, 40, 30, 1)));
        assert_eq!(facts(LOSSLESS), Some((WebP, 21, 35, 1)));
        assert_eq!(facts(EXTENDED), Some((WebP, 37, 23, 1)));
        assert_eq!(facts(MOVING_WEBP), Some((WebP, 16, 12, 3)));
        assert_eq!(facts(GIF), Some((Gif, 64, 36, 1)));
        assert_eq!(facts(MOVING_GIF), Some((Gif, 16, 12, 3)));
    }

    #[test]
    fn everything_else_is_no_picture() {
        for file in [
            "",
            "<!doctype html><title>Not found</title>",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"/>",
            "<?xml version=\"1.0\"?><svg/>",
            "\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf",
            "\0\0\0\x18ftypheic\0\0\0\0mif1heic",
            "BM\x3a\0\0\0\0\0\0\0\x36\0\0\0",
            "\0\0\x01\0\x01\0\x10\x10\0\0",
            "RIFF\x24\0\0\0WAVEfmt ",
            "GIF88a\x01\0\x01\0\0\0\0",
            "%PDF-1.7",
        ] {
            assert_eq!(Format::of(file.as_bytes()), None, "{file}");
            assert_eq!(read(file.as_bytes()), None, "{file}");
        }
    }

    #[test]
    fn a_format_is_known_after_its_first_bytes() {
        for file in FILES {
            let whole = Format::of(file);
            assert!(whole.is_some());
            assert_eq!(Format::of(&file[..Format::KNOWN_AFTER]), whole);
        }
    }

    /// `file` with `new` in place of what stands at `at`.
    fn with(file: &[u8], at: usize, new: &[u8]) -> Vec<u8> {
        let mut file = file.to_vec();
        file[at..at + new.len()].copy_from_slice(new);
        file
    }

    /// `file` with `new` put in at `at`.
    fn insert(file: &[u8], at: usize, new: &[u8]) -> Vec<u8> {
        [&file[..at], new, &file[at..]].concat()
    }

    fn find(file: &[u8], what: &[u8]) -> usize {
        let at = file.windows(what.len()).position(|part| part == what);
        at.expect("not in the file")
    }

    #[test]
    fn the_small_picture_inside_a_photo_is_not_its_size() {
        // As cameras write it: a whole JPEG of its own in the first segment.
        let mut segment = b"\xff\xe1\0\0Exif\0\0".to_vec();
        segment.extend_from_slice(PROGRESSIVE);
        segment[2..4].copy_from_slice(&(6 + 2 + PROGRESSIVE.len() as u16).to_be_bytes());
        let frame = find(BASELINE, b"\xff\xc0");
        let large = with(BASELINE, frame + 5, &[0x02, 0x00, 0x03, 0x00]);
        let photo = insert(&large, 2, &segment);
        assert_eq!(facts(&photo), Some((Format::Jpeg, 768, 512, 1)));
    }

    #[test]
    fn a_jpeg_with_two_sizes_is_refused() {
        let frame = find(BASELINE, b"\xff\xc0");
        let length = usize::from(BASELINE[frame + 3]) + 2;
        let second = BASELINE[frame..frame + length].to_vec();
        assert_eq!(facts(&insert(BASELINE, frame, &second)), None);
        // No size at all, or one without lines.
        assert_eq!(facts(&with(BASELINE, frame, &[0xff, 0xe5])), None);
        assert_eq!(facts(&with(BASELINE, frame + 5, &[0, 0])), None);
    }

    #[test]
    fn jpeg_markers_may_be_padded() {
        let frame = find(BASELINE, b"\xff\xc0");
        let padded = insert(BASELINE, frame, &[0xff, 0xff, 0xff]);
        assert_eq!(facts(&padded), Some((Format::Jpeg, 48, 27, 1)));
    }

    #[test]
    fn sizes_are_read_as_they_are_claimed() {
        let huge = 60_000u32.to_be_bytes();
        let png = with(&with(PNG, 16, &huge), 20, &huge);
        let header = read(&png).unwrap();
        assert_eq!((header.width, header.height), (60_000, 60_000));
        assert_eq!(header.points, 3_600_000_000);
        // The first chunk has to be the one with the size.
        assert_eq!(read(&with(PNG, 12, b"tEXt")), None);
        assert_eq!(read(&with(PNG, 16, &[0; 4])), None);
    }

    #[test]
    fn a_gif_frame_larger_than_the_screen_counts() {
        let frame = find(GIF, b"\x2c\0\0\0\0");
        let sides = [0x10, 0x27, 0x02, 0x00];
        let header = read(&with(GIF, frame + 5, &sides)).unwrap();
        assert_eq!((header.width, header.height), (64, 36));
        assert_eq!(header.longest_side, 10_000);
        assert_eq!(header.points, 10_000 * 36);
    }

    #[test]
    fn every_frame_of_a_gif_counts() {
        // One point each, on a screen of 4000 x 4000.
        let mut gif = b"GIF89a\xa0\x0f\xa0\x0f\0\0\0".to_vec();
        for _ in 0..1000 {
            gif.extend_from_slice(b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0");
        }
        gif.push(0x3b);
        assert_eq!(facts(&gif), Some((Format::Gif, 4000, 4000, 1000)));
        // Without a frame there is nothing to show.
        assert_eq!(facts(b"GIF89a\x01\0\x01\0\0\0\0\x3b"), None);
    }

    #[test]
    fn a_webp_that_contradicts_itself_is_refused() {
        // The canvas is smaller than the picture on it.
        assert_eq!(facts(&with(EXTENDED, 24, &[9, 0, 0])), None);
        // A frame reaches out of the canvas, or is not of its own size.
        let frame = find(MOVING_WEBP, b"ANMF") + 8;
        assert_eq!(facts(&with(MOVING_WEBP, frame, &[1, 0, 0])), None);
        assert_eq!(facts(&with(MOVING_WEBP, frame + 6, &[7, 0, 0])), None);
        // The last frame reaches past the end of the file. A decoder shows it.
        let last = MOVING_WEBP
            .windows(4)
            .rposition(|name| name == b"ANMF")
            .unwrap();
        assert_eq!(facts(&with(MOVING_WEBP, last + 6, &[1])), None);
        // Said to be animated and has no frames.
        assert_eq!(facts(&with(EXTENDED, 20, &[0x12])), None);
        // A frame that needs another, a version that does not exist.
        assert_eq!(facts(&with(LOSSY, 20, &[LOSSY[20] | 1])), None);
        assert_eq!(facts(&with(LOSSLESS, 24, &[0xe0])), None);
    }

    #[test]
    fn the_last_chunk_may_lack_its_filling() {
        let odd = LOSSLESS[..LOSSLESS.len() - 1].to_vec();
        assert_eq!(LOSSLESS[16] % 2, 1);
        assert_eq!(facts(&odd), Some((Format::WebP, 21, 35, 1)));
    }

    #[test]
    fn a_picture_that_is_cut_is_refused() {
        for file in FILES {
            // The last byte of this one only fills it up.
            let whole = file.len() - usize::from(file == LOSSLESS);
            for end in 0..whole {
                assert_eq!(read(&file[..end]), None, "{end} of {}", file.len());
            }
            assert!(read(&file[..whole]).is_some());
        }
    }

    #[test]
    fn something_behind_the_end_does_no_harm() {
        for file in FILES {
            for more in [&b"\0"[..], b"\n", b"\0\0\0\0\0\0\0\0", b"</html>"] {
                assert_eq!(read(&[file, more].concat()), read(file));
            }
        }
    }

    /// Numbers that look random and are the same in every run (xorshift).
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, end: usize) -> usize {
            (self.next() % end as u64) as usize
        }
    }

    #[test]
    fn no_input_makes_the_readers_panic() {
        let mut numbers = Numbers(0x5eed_0fa1_1ed1_a5ed);
        let mut read_well = 0;
        for round in 0..100_000 {
            let start = FILES[numbers.below(FILES.len())];
            let file = if round % 3 == 0 {
                // The first bytes of a picture, then anything.
                let mut file = start[..Format::KNOWN_AFTER].to_vec();
                let length = numbers.below(200);
                file.extend((0..length).map(|_| numbers.next() as u8));
                file
            } else {
                // A picture with a few bytes changed, and every other one cut.
                let end = match round % 3 {
                    1 => numbers.below(start.len()) + 1,
                    _ => start.len(),
                };
                let mut file = start[..end].to_vec();
                for _ in 0..numbers.below(6) {
                    let at = numbers.below(file.len());
                    file[at] = match numbers.below(3) {
                        0 => 0xff,
                        1 => 0,
                        _ => numbers.next() as u8,
                    };
                }
                file
            };
            if let Some(header) = read(&file) {
                read_well += 1;
                assert!(header.width > 0 && header.height > 0);
                assert!(header.longest_side >= header.width.max(header.height));
                assert!(header.points >= u64::from(header.width) * u64::from(header.height));
            }
        }
        // Enough of them got past the first bytes to mean something.
        assert!((10_000..90_000).contains(&read_well), "{read_well}");
    }
}
