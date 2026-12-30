//! What an MP4 says of a picture, as Matroska says it.
//!
//! An MP4 turns a picture with a matrix, and gives its colours and the screen
//! it was graded on in boxes of the sample entry. Matroska has elements for
//! each of them in the track's `Video`. What has no element there is refused.

use cutlass_isobmff::ColorTags;
use cutlass_matroska::{
    ebml::{put_float, put_master, put_uint},
    ids,
};

use super::names::{
    PROJECTION, PROJECTION_POSE_PITCH, PROJECTION_POSE_ROLL, PROJECTION_POSE_YAW, PROJECTION_TYPE,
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
) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    put_uint(&mut out, ids::PIXEL_WIDTH, u64::from(stored.0));
    put_uint(&mut out, ids::PIXEL_HEIGHT, u64::from(stored.1));
    if let Some(look) = look {
        if let Some([width, height]) = shown_size(stored, look)? {
            put_uint(&mut out, ids::DISPLAY_WIDTH, width);
            put_uint(&mut out, ids::DISPLAY_HEIGHT, height);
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

/// The size a picture is shown at, if that is not the size it is stored in.
/// The shape of its pixels counts before the size in the track's header, as in
/// players.
fn shown_size(stored: (u32, u32), look: &Look) -> Result<Option<[u64; 2]>, &'static str> {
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
    let size = if let Some(pasp) = look.contents(b"pasp") {
        let side = |at| {
            number(pasp, at)
                .map(u32::from_be_bytes)
                .map_or(1, u64::from)
        };
        let (across, down) = (side(0), side(4).max(1));
        [(width * across + down / 2) / down, height]
    } else if let (_, Some(size)) = look.shown() {
        size.map(|side| (u64::from(side) + (1 << 15)) >> 16)
    } else {
        return Ok(None);
    };
    if size.contains(&0) || size.iter().any(|side| *side > u64::from(u32::MAX)) {
        return Err("the shape of its pixels is one that can't be carried over");
    }
    Ok((size != [width, height]).then_some(size))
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
    let size = a * a + b * b;
    let is_same_size = (size - ONE * ONE).abs() <= ONE * 4;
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
