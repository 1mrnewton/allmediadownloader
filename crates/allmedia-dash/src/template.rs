//! Link templates: `$RepresentationID$/$Number%05d$.m4s`.

use std::fmt::Write;

use crate::Limits;
use crate::error::DashError;

/// The longest a 64-bit number is written.
const MAX_DIGITS: usize = 20;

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
    /// The longest link it can make is worked out here, before any is made:
    /// a template may repeat a long id, or ask for a number a million digits
    /// wide.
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
                Some(format) => width(format)
                    .ok_or_else(|| place.invalid("a number format that is not %0Nd"))?,
                None => 0,
            };
            match name {
                "RepresentationID" if format.is_none() => {
                    let id = id.ok_or_else(|| place.invalid("$RepresentationID$ without an id"))?;
                    grow(id.len())?;
                    literal.push_str(id);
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

    pub(crate) fn uses_time(&self) -> bool {
        self.parts.iter().any(|part| matches!(part, Part::Time(_)))
    }

    /// Whether the link is the same for every segment.
    pub(crate) fn is_fixed(&self) -> bool {
        self.parts.iter().all(|part| matches!(part, Part::Text(_)))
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

/// Reads `%0Nd`. A width that is left out, or is 0, asks for nothing.
fn width(format: &str) -> Option<usize> {
    let digits = format.strip_prefix('%')?.strip_suffix('d')?;
    if digits.is_empty() {
        return Some(0);
    }
    // Without the zero the number would be padded with spaces.
    if !digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // More digits than a machine word holds is still a width, and far too
    // long a link.
    Some(digits.parse().unwrap_or(usize::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_link_that_would_be_huge_is_refused_before_it_is_made() {
        let too_long = Err(DashError::LinkTooLong { line: 9 });
        assert_eq!(template("$Number%0999999999d$"), too_long);
        assert_eq!(template("$Number%099999999999999999999999d$"), too_long);
        let id = "x".repeat(10_000);
        let text = "$RepresentationID$".repeat(10_000);
        assert_eq!(Template::new(&text, Some(&id), None, PLACE), too_long);
        assert_eq!(template(&"a".repeat(Limits::MAX_LINK_BYTES + 1)), too_long);
        assert!(template(&"a".repeat(Limits::MAX_LINK_BYTES)).is_ok());
    }
}
