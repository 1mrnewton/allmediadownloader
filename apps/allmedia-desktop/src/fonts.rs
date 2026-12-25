//! The bundled interface font. Three static files are compiled into the
//! binary and handed to gpui's text system at start-up, so glyph widths are
//! the same on every system.

use std::{borrow::Cow, fmt::Display};

use gpui::{App, TextSystem};

use crate::theme::{FONT_FALLBACK, FONT_UI};

/// Regular (400), Medium (500) and SemiBold (600). The licence that travels
/// with them is `assets/fonts/OFL.txt`.
const FILES: [(&str, &[u8]); 3] = [
    (
        "Inter-Regular.ttf",
        include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    ),
    (
        "Inter-Medium.ttf",
        include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    ),
    (
        "Inter-SemiBold.ttf",
        include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    ),
];

/// Registers the bundled font and returns the family the window root uses.
/// If the system refuses the files, that is the system's interface font: the
/// app looks different, and still opens.
pub(crate) fn register(cx: &App) -> &'static str {
    register_in(cx.text_system())
}

/// The registration in a text system. `tests/font_registration.rs` runs it
/// against the system's own, which only exists on the main thread.
pub(crate) fn register_in(text: &TextSystem) -> &'static str {
    family_after(|fonts| text.add_fonts(fonts), || text.all_font_names())
}

/// The registration with its two system calls passed in, so the failure
/// paths can be run without a text system.
fn family_after<E: Display>(
    add: impl FnOnce(Vec<Cow<'static, [u8]>>) -> Result<(), E>,
    names: impl FnOnce() -> Vec<String>,
) -> &'static str {
    let fonts = FILES
        .iter()
        .map(|(_, bytes)| Cow::Borrowed(*bytes))
        .collect();
    if let Err(e) = add(fonts) {
        eprintln!("can't register the bundled font, using the system's: {e}");
        return FONT_FALLBACK;
    }
    if !names().iter().any(|name| name == FONT_UI) {
        eprintln!("the bundled font registered without its family name, using the system's font");
        return FONT_FALLBACK;
    }
    FONT_UI
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_fonts_give_the_bundled_family() {
        let mut passed = 0;
        let family = family_after(
            |fonts| {
                passed = fonts.len();
                Ok::<(), String>(())
            },
            || vec!["Helvetica".to_owned(), FONT_UI.to_owned()],
        );
        assert_eq!(family, FONT_UI);
        assert_eq!(passed, 3);
    }

    #[test]
    fn a_refused_font_falls_back_without_a_panic() {
        let family = family_after(
            |_| Err("the font data is damaged"),
            || unreachable!("names are not read after a failed registration"),
        );
        assert_eq!(family, FONT_FALLBACK);
    }

    #[test]
    fn a_missing_family_name_falls_back() {
        let family = family_after(|_| Ok::<(), String>(()), || vec!["Helvetica".to_owned()]);
        assert_eq!(family, FONT_FALLBACK);
    }

    #[test]
    fn the_files_are_the_three_static_weights() {
        let weights: Vec<u16> = FILES
            .iter()
            .map(|(file, bytes)| {
                let font = Sfnt::parse(bytes).unwrap_or_else(|| panic!("{file} is not a font"));
                assert_eq!(font.family().as_deref(), Some(FONT_UI), "{file}");
                assert!(font.table(b"fvar").is_none(), "{file} is a variable font");
                font.weight()
                    .unwrap_or_else(|| panic!("{file} has no weight"))
            })
            .collect();
        assert_eq!(weights, [400, 500, 600]);
    }

    #[test]
    fn the_licence_travels_with_the_fonts() {
        let licence = include_str!("../assets/fonts/OFL.txt");
        assert!(licence.starts_with("Copyright (c) 2016 The Inter Project Authors"));
        assert!(licence.contains("SIL OPEN FONT LICENSE Version 1.1"));
    }

    /// Just enough of the font file format to read a family name and a weight.
    struct Sfnt<'a> {
        data: &'a [u8],
    }

    impl<'a> Sfnt<'a> {
        fn parse(data: &'a [u8]) -> Option<Self> {
            // TrueType outlines: version 1.0.
            (data.get(..4)? == [0, 1, 0, 0]).then_some(Self { data })
        }

        fn u16(&self, at: usize) -> Option<u16> {
            let b = self.data.get(at..at + 2)?;
            Some(u16::from_be_bytes([b[0], b[1]]))
        }

        fn u32(&self, at: usize) -> Option<usize> {
            let b = self.data.get(at..at + 4)?;
            Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
        }

        /// The offset of a table, from the directory after the 12-byte header.
        fn table(&self, tag: &[u8; 4]) -> Option<usize> {
            (0..self.u16(4)? as usize)
                .map(|i| 12 + i * 16)
                .find(|&record| self.data.get(record..record + 4) == Some(tag.as_slice()))
                .and_then(|record| self.u32(record + 8))
        }

        /// `usWeightClass` of the OS/2 table.
        fn weight(&self) -> Option<u16> {
            self.u16(self.table(b"OS/2")? + 4)
        }

        /// The typographic family (name 16), else the family (name 1), from
        /// the Windows English records, which are UTF-16.
        fn family(&self) -> Option<String> {
            let name = self.table(b"name")?;
            let strings = name + self.u16(name + 4)? as usize;
            let find = |wanted: u16| {
                (0..self.u16(name + 2)? as usize)
                    .map(|i| name + 6 + i * 12)
                    .find(|&r| {
                        self.u16(r) == Some(3)
                            && self.u16(r + 4) == Some(0x409)
                            && self.u16(r + 6) == Some(wanted)
                    })
                    .and_then(|r| {
                        let start = strings + self.u16(r + 10)? as usize;
                        let bytes = self.data.get(start..start + self.u16(r + 8)? as usize)?;
                        let units: Vec<u16> = bytes
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|pair| u16::from_be_bytes(*pair))
                            .collect();
                        String::from_utf16(&units).ok()
                    })
            };
            find(16).or_else(|| find(1))
        }
    }
}
