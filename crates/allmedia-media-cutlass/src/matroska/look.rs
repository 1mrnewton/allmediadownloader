//! What an MP4 says of a picture, as Matroska says it.
//!
//! An MP4 turns a picture with a matrix, and gives its colours and the screen
//! it was graded on in boxes of the sample entry. Matroska has elements for
//! each of them in the track's `Video`. What has no element there is refused.

use allmedia_media::Container;
use cutlass_isobmff::ColorTags;
use cutlass_matroska::{
    ebml::{put_float, put_master, put_uint},
    ids,
};

use super::names::{
    DISPLAY_UNIT, PROJECTION, PROJECTION_POSE_PITCH, PROJECTION_POSE_ROLL, PROJECTION_POSE_YAW,
    PROJECTION_TYPE,
};
use crate::{
    entry::Look,
    heads::{children, number},
};

const ONE: i64 = 1 << 16;

/// A number of a colour that means "not stated".
const UNKNOWN: u16 = 2;

/// How bright a picture gets and the screen it was graded on, for HDR.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Light {
    /// The brightest pixel, and the brightest picture on average, in candela
    /// per square metre.
    most: Option<[u16; 2]>,
    /// x and y of red, green, blue and white, and the most and the least light.
    screen: Option<([f64; 8], [f64; 2])>,
}

impl Light {
    /// Reads it for the track with this id from the contents of a `moov`.
    pub(super) fn read(movie: &[u8], track: u32) -> Self {
        Self::find(movie, track).unwrap_or_default()
    }

    fn find(movie: &[u8], track: u32) -> Option<Self> {
        let inside = |contents, kind: &[u8; 4]| {
            let mut parts = children(contents)?.into_iter();
            parts.find(|(name, _)| name == kind).map(|part| part.1)
        };
        let mut tracks = children(movie)?
            .into_iter()
            .filter(|(kind, _)| kind == b"trak");
        let (_, mut contents) = tracks.find(|(_, contents)| {
            inside(contents, b"tkhd").is_some_and(|header| {
                let at = if header.first() == Some(&0) { 12 } else { 20 };
                number(header, at).map(u32::from_be_bytes) == Some(track)
            })
        })?;
        for kind in [b"mdia", b"minf", b"stbl", b"stsd"] {
            contents = inside(contents, kind)?;
        }
        let (_, entry) = *children(contents.get(8..)?)?.first()?;
        let mut light = Self::default();
        // The boxes of a picture's entry start behind 78 bytes. There may be
        // a rest behind them that is none.
        let mut rest = entry.get(78..)?;
        while let Some(size) = number(rest, 0).map(u32::from_be_bytes) {
            let size = usize::try_from(size).ok()?;
            let Some(contents) = rest.get(8..size) else {
                break;
            };
            match &rest[4..8] {
                b"clli" => light.most = Some([half(contents, 0)?, half(contents, 2)?]),
                b"mdcv" => light.screen = screen(contents),
                _ => {}
            }
            rest = &rest[size..];
        }
        Some(light)
    }
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// A `mdcv` box: colours in steps of 0.00002, green first, and light in steps
/// of a ten-thousandth candela.
fn screen(contents: &[u8]) -> Option<([f64; 8], [f64; 2])> {
    let mut points = [0.0; 8];
    for (to, from) in [4, 5, 0, 1, 2, 3, 6, 7].into_iter().enumerate() {
        points[to] = f64::from(half(contents, 2 * from)?) / 50_000.0;
    }
    let light = |at| Some(f64::from(u32::from_be_bytes(number(contents, at)?)) / 10_000.0);
    Some((points, [light(16)?, light(20)?]))
}

/// The contents of a track's `Video`.
pub(super) fn video(
    stored: (u32, u32),
    look: Option<&Look>,
    color: Option<ColorTags>,
    light: &Light,
    out: Container,
) -> Result<Vec<u8>, &'static str> {
    let is_webm = out == Container::WebM;
    let mut out = Vec::new();
    put_uint(&mut out, ids::PIXEL_WIDTH, u64::from(stored.0));
    put_uint(&mut out, ids::PIXEL_HEIGHT, u64::from(stored.1));
    let shown = look.map(|look| shown_size(stored, look, is_webm));
    if let Some(shown) = shown.transpose()?.flatten() {
        put_uint(&mut out, ids::DISPLAY_WIDTH, shown.size[0]);
        put_uint(&mut out, ids::DISPLAY_HEIGHT, shown.size[1]);
        if shown.is_ratio {
            put_uint(&mut out, DISPLAY_UNIT, 3);
        }
    }
    let colours = colour(color, light);
    if !colours.is_empty() {
        put_master(&mut out, ids::COLOUR, &colours);
    }
    if let Some((yaw, roll)) = look.map(turn).transpose()?.flatten() {
        let mut turned = Vec::new();
        // A flat picture.
        put_uint(&mut turned, PROJECTION_TYPE, 0);
        put_float(&mut turned, PROJECTION_POSE_YAW, yaw);
        put_float(&mut turned, PROJECTION_POSE_PITCH, 0.0);
        put_float(&mut turned, PROJECTION_POSE_ROLL, roll);
        put_master(&mut out, PROJECTION, &turned);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    size: [u64; 2],
    /// The size is no number of pixels, and says the shape alone.
    is_ratio: bool,
}

/// The size a picture is shown at, if that is not the size it is stored in.
/// The shape of its pixels counts before the size in the track's header, as in
/// players. When it comes to a part of a pixel, Matroska can have the exact
/// shape in place of the size. The guidelines of WebM allow pixels alone, so
/// there it is the next whole number of them.
fn shown_size(
    stored: (u32, u32),
    look: &Look,
    is_webm: bool,
) -> Result<Option<Shown>, &'static str> {
    let [width, height] = [stored.0, stored.1].map(u64::from);
    if let Some(clap) = look.contents(b"clap") {
        let at = |n: usize| number(clap, 4 * n).map(u32::from_be_bytes).map(u64::from);
        let whole = |n: usize, side: u64| {
            at(n)
                .zip(at(n + 1))
                .is_some_and(|(up, down)| up == side * down)
        };
        if !whole(0, width) || !whole(2, height) || at(4) != Some(0) || at(6) != Some(0) {
            return Err("a part of its picture is cut off, which can't be carried over yet");
        }
    }
    let mut is_ratio = false;
    let size = if let Some(pasp) = look.contents(b"pasp") {
        let side = |at| {
            number(pasp, at)
                .map(u32::from_be_bytes)
                .map_or(1, u64::from)
        };
        let (across, down) = (side(0), side(4).max(1));
        is_ratio = !is_webm && width * across % down != 0;
        if is_ratio {
            let ratio = [width * across, height * down];
            let by = common(ratio[0], ratio[1]);
            ratio.map(|side| side / by)
        } else {
            [(width * across + down / 2) / down, height]
        }
    } else if let (_, Some(size)) = look.shown() {
        size.map(|side| (u64::from(side) + (1 << 15)) >> 16)
    } else {
        return Ok(None);
    };
    if size.contains(&0) || size.iter().any(|side| *side > u64::from(u32::MAX)) {
        return Err("the shape of its pixels is one that can't be carried over");
    }
    Ok((size != [width, height]).then_some(Shown { size, is_ratio }))
}

/// The largest number that both can be divided by.
fn common(a: u64, b: u64) -> u64 {
    if b == 0 { a.max(1) } else { common(b, a % b) }
}

/// Whether the picture is mirrored (180) or not (0), and how far it is turned
/// after that, against the clock, in degrees. `None` when it stands as it is.
fn turn(look: &Look) -> Result<Option<(f64, f64)>, &'static str> {
    let [a, b, u, c, d, v, ..] = look.shown().0.map(i64::from);
    let yaw = match () {
        () if a == d && b == -c => 0.0,
        () if a == -d && b == c => 180.0,
        () => f64::NAN,
    };
    // Nothing may be drawn larger or smaller by it.
    let size = (a * a).saturating_add(b * b);
    let is_same_size = size.abs_diff(ONE * ONE) <= ONE.unsigned_abs() * 4;
    if yaw.is_nan() || !is_same_size || (u, v) != (0, 0) {
        return Err("its picture is skewed or stretched, which can't be carried over yet");
    }
    let roll = (c as f64).atan2(d as f64).to_degrees();
    Ok((yaw != 0.0 || roll != 0.0).then_some((yaw, roll)))
}

/// The contents of `Colour`.
fn colour(color: Option<ColorTags>, light: &Light) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(color) = color {
        for (id, value) in [
            (ids::MATRIX_COEFFICIENTS, color.matrix),
            (ids::TRANSFER_CHARACTERISTICS, color.transfer),
            (ids::PRIMARIES, color.primaries),
        ] {
            if value != UNKNOWN {
                put_uint(&mut out, id, u64::from(value));
            }
        }
        put_uint(&mut out, ids::RANGE, if color.full_range { 2 } else { 1 });
    }
    if let Some([pixel, picture]) = light.most {
        put_uint(&mut out, ids::MAX_CLL, u64::from(pixel));
        put_uint(&mut out, ids::MAX_FALL, u64::from(picture));
    }
    if let Some((points, [most, least])) = light.screen {
        let mut screen = Vec::new();
        let names = ids::PRIMARY_R_CHROMATICITY_X..=ids::PRIMARY_R_CHROMATICITY_X + 7;
        for (id, value) in names.zip(points) {
            put_float(&mut screen, id, value);
        }
        put_float(&mut screen, ids::LUMINANCE_MAX, most);
        put_float(&mut screen, ids::LUMINANCE_MIN, least);
        put_master(&mut out, ids::MASTERING_METADATA, &screen);
    }
    out
}

#[cfg(test)]
mod tests {
    use cutlass_matroska::ebml::{Children, float, uint};

    use super::*;

    const UP: [i32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

    fn matrix(a: i32, b: i32, c: i32, d: i32) -> [i32; 9] {
        [a, b, 0, c, d, 0, 0, 0, 1 << 30]
    }

    fn sized(kind: &[u8; 4], numbers: &[u32]) -> Vec<u8> {
        let mut out = u32::try_from(8 + 4 * numbers.len())
            .expect("small")
            .to_be_bytes()
            .to_vec();
        out.extend(kind);
        out.extend(numbers.iter().flat_map(|number| number.to_be_bytes()));
        out
    }

    fn part(contents: &[u8], id: u32) -> Option<Vec<u8>> {
        let found = Children::new(contents).flatten().find(|part| part.id == id);
        found.map(|part| part.data.to_vec())
    }

    #[test]
    fn a_picture_is_turned_and_mirrored_as_its_matrix_says() {
        let one = 1 << 16;
        // ffmpeg 8.1.1 reads them back as the matrix they are from.
        for (numbers, wanted) in [
            (matrix(one, 0, 0, one), None),
            (matrix(0, -one, one, 0), Some((0.0, 90.0))),
            (matrix(-one, 0, 0, -one), Some((0.0, 180.0))),
            (matrix(0, one, -one, 0), Some((0.0, -90.0))),
            (matrix(-one, 0, 0, one), Some((180.0, 0.0))),
            (matrix(one, 0, 0, -one), Some((180.0, 180.0))),
        ] {
            let look = Look::of(numbers, None, Vec::new());
            assert_eq!(turn(&look), Ok(wanted), "{numbers:?}");
            let video = video(
                (64, 48),
                Some(&look),
                None,
                &Light::default(),
                Container::Mkv,
            )
            .expect("carried");
            let turned = part(&video, PROJECTION);
            assert_eq!(turned.is_some(), wanted.is_some());
            if let (Some(turned), Some((yaw, roll))) = (turned, wanted) {
                let is = |id| {
                    let data = part(&turned, id).expect("a number");
                    float(id, &data).expect("a number")
                };
                assert_eq!(
                    (is(PROJECTION_POSE_YAW), is(PROJECTION_POSE_ROLL)),
                    (yaw, roll)
                );
            }
        }
        // An eighth of a turn is one as well.
        let (_, roll) = turn(&Look::of(
            matrix(46341, -46341, 46341, 46341),
            None,
            Vec::new(),
        ))
        .expect("carried")
        .expect("turned");
        assert!((roll - 45.0).abs() < 1e-9);
        for numbers in [
            matrix(2 * one, 0, 0, 2 * one),
            matrix(one, 0, 0, 2 * one),
            matrix(one, one, 0, one),
            matrix(0, 0, 0, 0),
            matrix(i32::MIN, i32::MIN, i32::MAX, i32::MIN),
            [one, 0, 5, 0, one, 0, 0, 0, 1 << 30],
        ] {
            assert!(
                turn(&Look::of(numbers, None, Vec::new())).is_err(),
                "{numbers:?}"
            );
        }
    }

    #[test]
    fn the_shape_of_pixels_becomes_a_size() {
        let pasp = |across, down| sized(b"pasp", &[across, down]);
        let shown = |size, boxes, is_webm| {
            let shown = shown_size((64, 48), &Look::of(UP, size, boxes), is_webm)?;
            Ok::<_, &str>(shown.map(|shown| (shown.size, shown.is_ratio)))
        };
        // Not a whole number of pixels.
        let pixels = pasp(4, 3);
        assert_eq!(
            shown(None, pixels.clone(), true),
            Ok(Some(([85, 48], false)))
        );
        assert_eq!(shown(None, pixels, false), Ok(Some(([16, 9], true))));
        let size = |size, boxes| Ok::<_, &str>(shown(size, boxes, false)?.map(|shown| shown.0));
        assert_eq!(size(None, Vec::new()), Ok(None));
        assert_eq!(size(Some([64 << 16, 48 << 16]), Vec::new()), Ok(None));
        let wide = Some([128 << 16, 48 << 16]);
        assert_eq!(size(wide, Vec::new()), Ok(Some([128, 48])));
        // The pixels count before the size.
        assert_eq!(size(wide, pasp(1, 1)), Ok(None));
        assert_eq!(size(None, pasp(3, 2)), Ok(Some([96, 48])));
        for (across, down) in [(0, 1), (u32::MAX, 1)] {
            assert!(size(None, pasp(across, down)).is_err());
        }
        assert!(size(None, pasp(1, 0)).is_ok());

        let clap = |numbers: [u32; 8]| sized(b"clap", &numbers);
        assert_eq!(size(None, clap([64, 1, 48, 1, 0, 1, 0, 1])), Ok(None));
        assert!(size(None, clap([60, 1, 48, 1, 0, 1, 0, 1])).is_err());
        assert!(size(None, clap([64, 1, 48, 1, 2, 1, 0, 1])).is_err());
    }

    #[test]
    fn the_light_of_hdr_is_found_and_written() {
        let nest = |kind: &[u8; 4], contents: &[u8]| {
            let mut out = sized(kind, &[]);
            out.extend(contents);
            let size = u32::try_from(out.len()).expect("small");
            out[..4].copy_from_slice(&size.to_be_bytes());
            out
        };
        let mut screen = Vec::new();
        for half in [13250u16, 34500, 7500, 3000, 34000, 16000, 15635, 16450] {
            screen.extend(half.to_be_bytes());
        }
        screen.extend(10_000_000u32.to_be_bytes());
        screen.extend(50u32.to_be_bytes());
        let mut entry = vec![0; 78];
        entry.extend(nest(b"mdcv", &screen));
        entry.extend(nest(b"clli", &[3, 232, 1, 144]));
        entry.extend([0; 4]);
        let table = [vec![0; 8], nest(b"hvc1", &entry)].concat();
        let mut media = nest(b"stsd", &table);
        for kind in [b"stbl", b"minf", b"mdia"] {
            media = nest(kind, &media);
        }
        let mut header = vec![0; 84];
        header[15] = 7;
        let track = [nest(b"tkhd", &header), media].concat();
        let movie = nest(b"trak", &track);

        let light = Light::read(&movie, 7);
        assert_eq!(light.most, Some([1000, 400]));
        let (points, range) = light.screen.expect("a screen");
        assert_eq!(points, [0.68, 0.32, 0.265, 0.69, 0.15, 0.06, 0.3127, 0.329]);
        assert_eq!(range, [1000.0, 0.005]);
        assert_eq!(Light::read(&movie, 8), Light::default());
        for end in 0..movie.len() {
            Light::read(&movie[..end], 7);
        }

        let colours = part(
            &video((64, 48), None, None, &light, Container::Mkv).expect("carried"),
            ids::COLOUR,
        );
        let colours = colours.expect("colours");
        let most = part(&colours, ids::MAX_CLL).expect("a number");
        assert_eq!(uint(ids::MAX_CLL, &most).ok(), Some(1000));
        let screen = part(&colours, ids::MASTERING_METADATA).expect("a screen");
        assert_eq!(Children::new(&screen).count(), 10);
    }
}
