//! Link templates: `$RepresentationID$/$Number%05d$.m4s`.

use std::fmt::Write;

use crate::Limits;
use crate::error::DashError;
use crate::room::ALLOCATION;

/// The longest a 64-bit number is written.
const MAX_DIGITS: usize = 20;

/// The widest number a template may ask for. The longest there is has
/// [`MAX_DIGITS`] digits, and real templates ask for 3 to 10. Whatever is
/// wider is made of zeros, once more for each segment.
const MAX_WIDTH: usize = 32;

/// Where a template stands, for its errors.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) line: usize,
}

impl Place {
    fn invalid(self, reason: &'static str) -> DashError {
        DashError::InvalidElement {
            line: self.line,
            element: "SegmentTemplate",
            reason,
        }
    }
}

/// A template with everything filled in that is the same for the whole
/// representation. What is left differs from segment to segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Template {
    parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    /// `$Number$`, with at least this many digits.
    Number(usize),
    /// `$Time$`, with at least this many digits.
    Time(usize),
}

impl Template {
    /// Reads a template for one representation.
    ///
    /// Its number formats are read here and once, however many segments there
    /// are. The longest link it can make is worked out here as well, before
    /// any is made: a template may repeat a long id.
    pub(crate) fn new(
        text: &str,
        id: Option<&str>,
        bandwidth: Option<u64>,
        place: Place,
    ) -> Result<Self, DashError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut longest = 0_usize;
        let mut grow = |by: usize| {
            longest = longest.saturating_add(by);
            if longest > Limits::MAX_LINK_BYTES {
                Err(DashError::LinkTooLong { line: place.line })
            } else {
                Ok(())
            }
        };

        // Split at `$`, every second piece is between two of them.
        let mut pieces = text.split('$');
        loop {
            let outside = pieces.next().unwrap_or_default();
            grow(outside.len())?;
            literal.push_str(outside);
            let Some(inside) = pieces.next() else {
                break;
            };
            if pieces.clone().next().is_none() {
                return Err(place.invalid("a $ without its partner"));
            }
            if inside.is_empty() {
                grow(1)?;
                literal.push('$');
                continue;
            }

            let (name, format) = match inside.find('%') {
                Some(at) => (&inside[..at], Some(&inside[at..])),
                None => (inside, None),
            };
            let width = match format {
                Some(format) => width(format).map_err(|reason| place.invalid(reason))?,
                None => 0,
            };
            match name {
                "RepresentationID" if format.is_none() => {
                    let id = id.ok_or_else(|| place.invalid("$RepresentationID$ without an id"))?;
                    // A `#` in an id is part of a name. As it is, it would
                    // cut off the rest of the link. A `?` stays: what
                    // follows it is sent.
                    let hashes = id.bytes().filter(|byte| *byte == b'#').count();
                    grow(id.len().saturating_add(2 * hashes))?;
                    literal.push_str(&id.replace('#', "%23"));
                }
                "Bandwidth" => {
                    let bandwidth = bandwidth
                        .ok_or_else(|| place.invalid("$Bandwidth$ without a bandwidth"))?;
                    grow(width.max(MAX_DIGITS))?;
                    write_number(&mut literal, bandwidth, width);
                }
                "Number" | "Time" => {
                    grow(width.max(MAX_DIGITS))?;
                    if !literal.is_empty() {
                        parts.push(Part::Text(std::mem::take(&mut literal)));
                    }
                    parts.push(if name == "Number" {
                        Part::Number(width)
                    } else {
                        Part::Time(width)
                    });
                }
                _ => return Err(place.invalid("a placeholder that is not known")),
            }
        }
        if !literal.is_empty() {
            parts.push(Part::Text(literal));
        }
        Ok(Self { parts })
    }

    /// The memory it takes, with room that was left over.
    pub(crate) fn bytes(&self) -> usize {
        let text = |part: &Part| match part {
            Part::Text(text) => ALLOCATION + text.capacity(),
            Part::Number(_) | Part::Time(_) => 0,
        };
        let parts = self.parts.capacity() * size_of::<Part>();
        parts + self.parts.iter().map(text).sum::<usize>()
    }

    pub(crate) fn uses_time(&self) -> bool {
        self.parts.iter().any(|part| matches!(part, Part::Time(_)))
    }

    /// Whether the link is the same for every segment.
    pub(crate) fn is_fixed(&self) -> bool {
        self.parts.iter().all(|part| matches!(part, Part::Text(_)))
    }

    /// Whether every segment's link leads to the same file: nothing differs
    /// before a `#`, and what follows one is never sent.
    pub(crate) fn is_one_file(&self) -> bool {
        self.parts
            .iter()
            .take_while(|part| !matches!(part, Part::Text(text) if text.contains('#')))
            .all(|part| matches!(part, Part::Text(_)))
    }

    /// The link of one segment, not resolved yet.
    pub(crate) fn fill(&self, number: u64, time: u64) -> String {
        let mut link = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => link.push_str(text),
                Part::Number(width) => write_number(&mut link, number, *width),
                Part::Time(width) => write_number(&mut link, time, *width),
            }
        }
        link
    }
}

fn write_number(to: &mut String, number: u64, width: usize) {
    // Writing to a string does not fail.
    let _ = write!(to, "{number:0width$}");
}

/// Reads `%0Nd`, or says what is wrong with it. A width that is left out, or
/// is 0, asks for nothing.
fn width(format: &str) -> Result<usize, &'static str> {
    #[cfg(test)]
    tests::WIDTHS_READ.with(|count| count.set(count.get() + 1));

    let digits = format
        .strip_prefix('%')
        .and_then(|rest| rest.strip_suffix('d'))
        // Without the zero the number would be padded with spaces.
        .filter(|digits| digits.is_empty() || digits.starts_with('0'))
        .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or("a number format that is not %0Nd")?;
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Ok(0);
    }
    // One that does not fit in a machine word is too wide as well.
    let width = digits.parse().ok().filter(|width| *width <= MAX_WIDTH);
    width.ok_or("a number format for more than 32 digits")
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        /// How many number formats this thread has read.
        pub(super) static WIDTHS_READ: Cell<usize> = const { Cell::new(0) };
    }

    const PLACE: Place = Place { line: 9 };

    fn template(text: &str) -> Result<Template, DashError> {
        Template::new(text, Some("v1"), Some(2500), PLACE)
    }

    fn fill(text: &str, number: u64, time: u64) -> String {
        template(text).unwrap().fill(number, time)
    }

    #[test]
    fn every_placeholder() {
        assert_eq!(fill("seg.m4s", 1, 2), "seg.m4s");
        assert_eq!(
            fill("$RepresentationID$/$Bandwidth$/$Number$-$Time$.m4s", 7, 900),
            "v1/2500/7-900.m4s"
        );
        assert_eq!(fill("$Number$$Time$", 7, 900), "7900");
        assert_eq!(fill("a$$b$$$Number$$$", 7, 0), "a$b$7$");
        assert_eq!(fill("100%/$Number$%20", 7, 0), "100%/7%20");
        assert_eq!(fill("", 7, 0), "");
    }

    #[test]
    fn widths_pad_and_never_cut() {
        assert_eq!(fill("$Number%05d$", 42, 0), "00042");
        assert_eq!(fill("$Number%05d$", 1_234_567, 0), "1234567");
        assert_eq!(
            fill("$Number%d$|$Number%0d$|$Number%01d$", 42, 0),
            "42|42|42"
        );
        assert_eq!(fill("$Time%09d$", 0, 900), "000000900");
        assert_eq!(fill("$Bandwidth%08d$", 0, 0), "00002500");
        assert_eq!(fill("$Time$", 0, u64::MAX), "18446744073709551615");
    }

    #[test]
    fn what_is_left_to_fill() {
        assert!(
            template("a/$RepresentationID$$Bandwidth$")
                .unwrap()
                .is_fixed()
        );
        assert!(!template("$Number$").unwrap().is_fixed());
        assert!(!template("$Number$").unwrap().uses_time());
        assert!(template("$Time$").unwrap().uses_time());
    }

    #[test]
    fn a_link_that_differs_only_after_a_hash_is_one_file() {
        for (text, expected) in [
            ("a", true),
            ("a#$Number$", true),
            ("a#b$RepresentationID$/$Time$", true),
            ("$RepresentationID$#$Number$/$Time$", true),
            ("$Number$", false),
            ("$Number$#a", false),
            ("a$Time$#$Number$", false),
            ("a?n=$Number$", false),
        ] {
            assert_eq!(template(text).unwrap().is_one_file(), expected, "{text}");
        }
    }

    #[test]
    fn a_hash_in_an_id_is_part_of_the_name() {
        let with_id =
            |id: &str| Template::new("$RepresentationID$/$Number$", Some(id), None, PLACE);
        let template = with_id("a#1#").unwrap();
        assert_eq!(template.fill(7, 0), "a%231%23/7");
        assert!(!template.is_one_file());
        assert_eq!(with_id("a?b=1&c").unwrap().fill(7, 0), "a?b=1&c/7");
        // What it grows by is counted.
        let hashes = "#".repeat(Limits::MAX_LINK_BYTES / 2);
        assert_eq!(with_id(&hashes), Err(DashError::LinkTooLong { line: 9 }));
    }

    #[test]
    fn what_cannot_be_filled() {
        for (text, reason) in [
            ("a$b", "a $ without its partner"),
            ("$Number$$", "a $ without its partner"),
            ("$number$", "a placeholder that is not known"),
            ("$SubNumber$", "a placeholder that is not known"),
            ("$RepresentationID%05d$", "a placeholder that is not known"),
            ("$Number%5d$", "a number format that is not %0Nd"),
            ("$Number%05x$", "a number format that is not %0Nd"),
            ("$Number%0-5d$", "a number format that is not %0Nd"),
            ("$Number%$", "a number format that is not %0Nd"),
        ] {
            assert_eq!(template(text), Err(PLACE.invalid(reason)), "{text}");
        }
        for text in ["$RepresentationID$", "$Bandwidth$"] {
            assert!(Template::new(text, None, None, PLACE).is_err());
        }
    }

    #[test]
    fn a_number_that_would_be_mostly_zeros_is_refused() {
        let too_wide = Err(PLACE.invalid("a number format for more than 32 digits"));
        for name in ["Number", "Time", "Bandwidth"] {
            let text = |digits: &str| format!("${name}%0{digits}d$");
            assert_eq!(template(&text("32")).unwrap().fill(1, 1).len(), 32);
            for digits in ["33", "8192", "999999999", "99999999999999999999999"] {
                assert_eq!(template(&text(digits)), too_wide, "{digits}");
            }
            // The zeros in front are no digits of the width.
            let zeros = "0".repeat(1000) + "5";
            assert!(template(&text(&zeros)).unwrap().fill(1, 1).len() >= 5);
        }
    }

    #[test]
    fn a_width_is_read_once_for_all_segments() {
        let text = "<MPD mediaPresentationDuration='PT10000S'><Period><AdaptationSet>\
            <Representation id='v'><SegmentTemplate media='$Number%05d$.m4s' duration='1'/>\
            </Representation></AdaptationSet></Period></MPD>";
        let address = crate::Url::parse("https://cdn.example/a.mpd").unwrap();
        let before = WIDTHS_READ.get();
        let manifest = crate::parse(text, &address).unwrap();
        let track = &manifest.periods[0].adaptation_sets[0].representations[0];
        let links: Vec<_> = (track.segments().unwrap())
            .map(|segment| segment.unwrap().url)
            .collect();
        assert_eq!(links.len(), 10_000);
        assert_eq!(links[41].path(), "/00042.m4s");
        assert_eq!(WIDTHS_READ.get() - before, 1);
    }

    #[test]
    fn a_link_that_would_be_huge_is_refused_before_it_is_made() {
        let too_long = Err(DashError::LinkTooLong { line: 9 });
        let id = "x".repeat(10_000);
        let text = "$RepresentationID$".repeat(10_000);
        assert_eq!(Template::new(&text, Some(&id), None, PLACE), too_long);
        assert_eq!(template(&"a".repeat(Limits::MAX_LINK_BYTES + 1)), too_long);
        assert!(template(&"a".repeat(Limits::MAX_LINK_BYTES)).is_ok());
    }
}
