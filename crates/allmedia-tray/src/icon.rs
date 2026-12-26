//! The icon, drawn from the mark's geometry (section 6.5 of the design
//! system). There are no picture files: every size is drawn on whole pixels,
//! so its edges are sharp.

use crate::menu::IconKind;

/// The mark is defined on a grid of this many units a side.
const GRID: f64 = 18.0;

/// The bar's track, at 35% opacity.
const TRACK_ALPHA: u8 = 89;

// The mark's parts on the grid. All are centred on the middle line, so a part
// is its left edge, its width and its height.
const TRACK: (f64, f64) = (1.0, 16.0);
const RANGES: [(f64, f64); 2] = [(1.0, 6.0), (11.0, 3.0)];
const HEADS: [(f64, f64); 2] = [(7.0, 2.0), (14.0, 2.0)];
const BAR_HEIGHT: f64 = 2.0;
const HEAD_HEIGHT: f64 = 10.0;
const DOT: f64 = 4.0;

/// What the icon is drawn for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code, reason = "no system needs all of them")]
pub(crate) enum Ink {
    /// Black with alpha. macOS colours it to suit the menu bar.
    Template,
    /// The dark theme's ink, for a dark taskbar or panel.
    OnDark,
    /// The light theme's ink, for a light one.
    OnLight,
}

impl Ink {
    fn rgb(self) -> [u8; 3] {
        match self {
            Self::Template => [0, 0, 0],
            Self::OnDark => [0xED, 0xEA, 0xE4],
            Self::OnLight => [0x1C, 0x1A, 0x17],
        }
    }
}

/// How the icon has to be drawn for the place it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) ink: Ink,
    /// In pixels a side. More than one where the system picks.
    pub(crate) sizes: &'static [u32],
}

impl Look {
    pub(crate) fn draw(self, kind: IconKind) -> Vec<Picture> {
        self.sizes
            .iter()
            .map(|size| draw(kind, self.ink, *size))
            .collect()
    }
}

/// The size of the icon on a screen with this many pixels to a point: 16 at
/// one, 32 at two, and the steps Windows has between and above.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn size_at(scale: f32) -> &'static [u32] {
    const SIZES: [u32; 8] = [16, 20, 24, 28, 32, 40, 48, 64];
    let wanted = (16.0 * scale).round() as u32;
    let at = SIZES
        .iter()
        .position(|size| *size >= wanted)
        .unwrap_or(SIZES.len() - 1);
    &SIZES[at..=at]
}

/// A square picture: four bytes a pixel, red, green, blue and alpha, not
/// multiplied, from the top left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub(crate) size: u32,
    pub(crate) rgba: Vec<u8>,
}

impl Picture {
    /// The same with the alpha first, as D-Bus trays want it.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn argb(&self) -> Vec<u8> {
        let mut bytes = self.rgba.clone();
        for pixel in bytes.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        bytes
    }
}

/// Draws the icon `size` pixels a side. The size has to be even, which keeps
/// the middle line between two pixels; the systems ask for no other.
fn draw(kind: IconKind, ink: Ink, size: u32) -> Picture {
    let size = size.next_multiple_of(2).max(2);
    let mut canvas = Canvas {
        size,
        alpha: vec![0; (size * size) as usize],
    };
    let scale = f64::from(size) / GRID;
    let across = |units: f64| (units * scale).round() as u32;
    // Even, so that it can be centred.
    let even = |units: f64| ((units * scale / 2.0).round() as u32).max(1) * 2;

    canvas.bar(
        across(TRACK.0),
        across(TRACK.0 + TRACK.1),
        even(BAR_HEIGHT),
        TRACK_ALPHA,
    );
    for (left, width) in RANGES {
        canvas.bar(
            across(left),
            across(left + width),
            even(BAR_HEIGHT),
            u8::MAX,
        );
    }
    if kind.transferring {
        for (left, width) in HEADS {
            // From its own width and not from its right edge, so that both
            // heads are equally wide in every size.
            let (left, width) = (across(left), across(width).max(1));
            canvas.bar(left, left + width, even(HEAD_HEIGHT), u8::MAX);
        }
    }
    if kind.attention {
        // A little air around it, or it would grow together with the head
        // below.
        canvas.dot(even(DOT), across(1.0).max(1));
    }

    let [r, g, b] = ink.rgb();
    // What cannot be seen has no colour: a template is black and nothing else.
    let rgba = canvas
        .alpha
        .iter()
        .flat_map(|&a| if a == 0 { [0; 4] } else { [r, g, b, a] });
    Picture {
        size,
        rgba: rgba.collect(),
    }
}

struct Canvas {
    size: u32,
    alpha: Vec<u8>,
}

impl Canvas {
    /// A rectangle on the middle line. It replaces what is under it.
    fn bar(&mut self, left: u32, right: u32, height: u32, alpha: u8) {
        let top = (self.size - height) / 2;
        for y in top..top + height {
            for x in left..right.min(self.size) {
                self.alpha[(y * self.size + x) as usize] = alpha;
            }
        }
    }

    /// A round dot in the top right corner, with `air` around it.
    fn dot(&mut self, across: u32, air: u32) {
        let left = self.size - across;
        for y in 0..across + air {
            for x in left.saturating_sub(air)..self.size {
                self.alpha[(y * self.size + x) as usize] = if x >= left && y < across {
                    covered(x - left, y, across)
                } else {
                    0
                };
            }
        }
    }
}

/// How much of a pixel a circle covers that fills a square `across` pixels a
/// side: measured at 8 × 8 points of the pixel.
fn covered(x: u32, y: u32, across: u32) -> u8 {
    const POINTS: u32 = 8;
    let radius = f64::from(across) / 2.0;
    let from_middle = |pixel: u32, point: u32| {
        f64::from(pixel) + (f64::from(point) + 0.5) / f64::from(POINTS) - radius
    };
    let inside = (0..POINTS * POINTS).filter(|point| {
        let (dx, dy) = (
            from_middle(x, point % POINTS),
            from_middle(y, point / POINTS),
        );
        dx * dx + dy * dy <= radius * radius
    });
    (inside.count() as u32 * 255 / (POINTS * POINTS)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn kind(transferring: bool, attention: bool) -> IconKind {
        IconKind {
            transferring,
            attention,
        }
    }

    const KINDS: [IconKind; 4] = [
        kind(false, false),
        kind(true, false),
        kind(false, true),
        kind(true, true),
    ];

    fn alpha(picture: &Picture) -> Vec<u8> {
        picture
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .collect()
    }

    /// `.` nothing, `-` the track, `#` solid, `+` the edge of the dot.
    fn rows(picture: &Picture) -> Vec<String> {
        let letter = |a: &u8| match *a {
            0 => '.',
            TRACK_ALPHA => '-',
            255 => '#',
            _ => '+',
        };
        alpha(picture)
            .chunks_exact(picture.size as usize)
            .map(|row| row.iter().map(letter).collect())
            .collect()
    }

    /// The rows that are not empty, from the first to the last, and how many
    /// empty ones are above them.
    fn drawn(size: u32, kind: IconKind) -> (usize, Vec<String>) {
        let mut rows = rows(&draw(kind, Ink::Template, size));
        let empty = |row: &String| row.chars().all(|c| c == '.');
        let above = rows.iter().take_while(|row| empty(row)).count();
        rows.drain(..above);
        while rows.last().is_some_and(empty) {
            rows.pop();
        }
        (above, rows)
    }

    #[test]
    fn the_four_forms_at_18() {
        let idle = [".######----###---."; 2];
        assert_eq!(
            drawn(18, kind(false, false)),
            (8, idle.map(str::to_owned).to_vec())
        );

        let (head, bar) = (".......##.....##..", ".########--#####-.");
        let mark = [head, head, head, head, bar, bar, head, head, head, head];
        assert_eq!(
            drawn(18, kind(true, false)),
            (4, mark.map(str::to_owned).to_vec())
        );

        let dot = ["++++", "+##+", "+##+", "++++"].map(|dot| format!("{}{dot}", ".".repeat(14)));
        let empty = ".".repeat(18);
        let mut rows = dot.to_vec();
        rows.extend([&empty, &empty, &empty, &empty].map(String::clone));
        rows.extend(idle.map(str::to_owned));
        assert_eq!(drawn(18, kind(false, true)), (0, rows));

        // The second head begins one lower, to leave air under the dot.
        let mut rows = dot.to_vec();
        rows.push(".......##.........".to_owned());
        rows.extend(mark[1..].iter().map(|row| (*row).to_owned()));
        assert_eq!(drawn(18, kind(true, true)), (0, rows));
    }

    #[test]
    fn the_four_forms_at_16() {
        let idle = [".#####----##---."; 2];
        assert_eq!(
            drawn(16, kind(false, false)),
            (7, idle.map(str::to_owned).to_vec())
        );

        let (head, bar) = ("......##....##..", ".#######--####-.");
        let mark = [head, head, head, bar, bar, head, head, head];
        assert_eq!(
            drawn(16, kind(true, false)),
            (4, mark.map(str::to_owned).to_vec())
        );

        let dot = ["++++", "+##+", "+##+", "++++"].map(|dot| format!("{}{dot}", ".".repeat(12)));
        let (above, rows) = drawn(16, kind(false, true));
        assert_eq!(
            (above, &rows[..4], &rows[7..]),
            (0, &dot[..], &idle.map(str::to_owned)[..])
        );

        let (above, rows) = drawn(16, kind(true, true));
        assert_eq!((above, &rows[..4]), (0, &dot[..]));
        assert_eq!(rows[4], "......##........");
        assert_eq!(rows[5..], mark[1..]);
    }

    /// The larger sizes by their parts: how many pixels are bare track, solid,
    /// and the soft edge of the dot.
    #[test]
    fn the_four_forms_at_32_and_36() {
        // At 32 the bar is 4 high: 10 and 5 of range on a track of 28, and
        // two heads of 4 × 18. At 36 it is 12 and 6 on 32, and 4 × 20. The dot
        // is a circle of 8: 32 solid pixels and 28 on its edge. The air under
        // it takes 3 and 2 rows of the second head.
        let forms = [
            (32, kind(false, false), 13 * 4, 15 * 4, 0),
            (32, kind(true, false), 5 * 4, 23 * 4 + 8 * 14, 0),
            (32, kind(false, true), 13 * 4, 15 * 4 + 32, 28),
            (
                32,
                kind(true, true),
                5 * 4,
                23 * 4 + 8 * 14 - 3 * 4 + 32,
                28,
            ),
            (36, kind(false, false), 14 * 4, 18 * 4, 0),
            (36, kind(true, false), 6 * 4, 26 * 4 + 8 * 16, 0),
            (36, kind(false, true), 14 * 4, 18 * 4 + 32, 28),
            (
                36,
                kind(true, true),
                6 * 4,
                26 * 4 + 8 * 16 - 2 * 4 + 32,
                28,
            ),
        ];
        for (size, kind, track, solid, edge) in forms {
            let rows = rows(&draw(kind, Ink::Template, size)).concat();
            let count = |letter| rows.matches(letter).count();
            assert_eq!(
                (count('-'), count('#'), count('+')),
                (track, solid, edge),
                "{size} {kind:?}"
            );
        }
    }

    #[test]
    fn at_36_every_pixel_of_18_is_four() {
        for transferring in [false, true] {
            let small = rows(&draw(kind(transferring, false), Ink::Template, 18));
            let twice = small.iter().flat_map(|row| {
                let row: String = row.chars().flat_map(|c| [c, c]).collect();
                [row.clone(), row]
            });
            let large = rows(&draw(kind(transferring, false), Ink::Template, 36));
            assert_eq!(large, twice.collect::<Vec<_>>());
        }
    }

    #[test]
    fn heads_are_equally_wide_and_everything_is_centred() {
        for size in (16..=64).step_by(2) {
            let rows = rows(&draw(kind(true, false), Ink::Template, size));
            assert!(
                rows.iter().eq(rows.iter().rev()),
                "{size} is not the same upside down"
            );
            let heads = rows.iter().find(|row| row.contains('#')).unwrap();
            let widths: Vec<usize> = heads
                .split('.')
                .map(str::len)
                .filter(|width| *width > 0)
                .collect();
            assert_eq!(widths.len(), 2, "{size}");
            assert_eq!(widths[0], widths[1], "{size}");
            assert!(
                rows.iter()
                    .all(|row| row.starts_with('.') && row.ends_with('.'))
            );
        }
    }

    #[test]
    fn one_colour_and_a_template_is_black() {
        for size in [16, 18, 32, 36] {
            for kind in KINDS {
                let template = draw(kind, Ink::Template, size);
                assert_eq!(template.rgba.len(), (size * size * 4) as usize);
                assert!(
                    template
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pixel| pixel[..3] == [0, 0, 0])
                );
                for ink in [Ink::OnDark, Ink::OnLight] {
                    let picture = draw(kind, ink, size);
                    assert_eq!(alpha(&picture), alpha(&template));
                    let seen = picture
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|pixel| pixel[3] > 0);
                    assert!(seen.into_iter().all(|pixel| pixel[..3] == ink.rgb()));
                }
            }
        }
    }

    #[test]
    fn the_alpha_can_come_first() {
        let picture = Picture {
            size: 1,
            rgba: vec![1, 2, 3, 4],
        };
        assert_eq!(picture.argb(), [4, 1, 2, 3]);
    }

    #[test]
    fn the_size_follows_the_scale() {
        for (scale, size) in [
            (1.0, 16),
            (1.25, 20),
            (1.5, 24),
            (1.75, 28),
            (2.0, 32),
            (2.25, 40),
            (9.0, 64),
        ] {
            assert_eq!(size_at(scale), [size]);
        }
        assert_eq!(size_at(f32::NAN), [16]);
    }

    #[test]
    fn an_odd_size_becomes_the_next_even_one() {
        assert_eq!(
            draw(KINDS[1], Ink::Template, 17),
            draw(KINDS[1], Ink::Template, 18)
        );
        assert_eq!(draw(KINDS[1], Ink::Template, 0).size, 2);
    }
}
