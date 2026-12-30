use std::{cmp::Ordering, fmt, str::FromStr};

/// Longer than any version that makes sense. It becomes part of a file name.
const MAX_LEN: usize = 100;

/// A version as <https://semver.org> has it: `1.2.3`, or `1.2.3-beta.1` for
/// one that comes before `1.2.3`.
///
/// Build metadata (`1.2.3+build.5`) is read and left out, because it says
/// nothing about which of two versions is newer.
///
/// ```
/// use allmedia_update::Version;
///
/// let version = |text: &str| text.parse::<Version>().unwrap();
/// assert!(version("0.10.0") > version("0.9.9"));
/// assert!(version("1.0.0-rc.1") < version("1.0.0"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    numbers: [u64; 3],
    /// What follows the `-`. Empty: a release.
    pre: String,
}

impl Version {
    /// Whether it has a pre-release part.
    pub fn is_pre_release(&self) -> bool {
        !self.pre.is_empty()
    }

    /// `1.2.3` for `1.2.3-beta.1`.
    pub(crate) fn without_pre(&self) -> Self {
        Self {
            numbers: self.numbers,
            pre: String::new(),
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let pre = match (self.pre.is_empty(), other.pre.is_empty()) {
            // A release comes after everything that led to it.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            // Of two lists with the same beginning, the longer one is later.
            _ => self
                .pre
                .split('.')
                .map(Identifier)
                .cmp(other.pre.split('.').map(Identifier)),
        };
        self.numbers.cmp(&other.numbers).then(pre)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// One of the parts of a pre-release that are separated by dots.
#[derive(PartialEq, Eq)]
struct Identifier<'a>(&'a str);

impl Identifier<'_> {
    fn is_number(&self) -> bool {
        self.0.bytes().all(|b| b.is_ascii_digit())
    }
}

impl Ord for Identifier<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_number(), other.is_number()) {
            // Without zeros in front, the longer number is the larger one.
            // No number is too large that way.
            (true, true) => (self.0.len(), self.0).cmp(&(other.0.len(), other.0)),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.0.cmp(other.0),
        }
    }
}

impl PartialOrd for Identifier<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.numbers;
        write!(f, "{major}.{minor}.{patch}")?;
        match self.pre.as_str() {
            "" => Ok(()),
            pre => write!(f, "-{pre}"),
        }
    }
}

impl FromStr for Version {
    type Err = BadVersion;

    fn from_str(text: &str) -> Result<Self, BadVersion> {
        if text.len() > MAX_LEN {
            return Err(BadVersion);
        }
        let (text, build) = split(text, '+');
        let (numbers, pre) = split(text, '-');
        if build.is_some_and(|build| !build.split('.').all(is_identifier)) {
            return Err(BadVersion);
        }
        let is_pre = |part: &str| is_identifier(part) && !has_zero_in_front(part);
        if pre.is_some_and(|pre| !pre.split('.').all(is_pre)) {
            return Err(BadVersion);
        }

        let mut parts = numbers.split('.').map(|part| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            if !digits || has_zero_in_front(part) {
                return Err(BadVersion);
            }
            part.parse().map_err(|_| BadVersion)
        });
        let mut next = || parts.next().ok_or(BadVersion)?;
        let numbers = [next()?, next()?, next()?];
        if parts.next().is_some() {
            return Err(BadVersion);
        }
        Ok(Self {
            numbers,
            pre: pre.unwrap_or_default().to_owned(),
        })
    }
}

/// What is before the first `mark`, and what is after it if there is one.
fn split(text: &str, mark: char) -> (&str, Option<&str>) {
    match text.split_once(mark) {
        Some((before, after)) => (before, Some(after)),
        None => (text, None),
    }
}

fn is_identifier(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether it is a number such as `01`.
fn has_zero_in_front(part: &str) -> bool {
    part.len() > 1 && part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit())
}

/// The text is not a version such as `1.2.3` or `1.2.3-beta.1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadVersion;

impl fmt::Display for BadVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a version such as 1.2.3 or 1.2.3-beta.1")
    }
}

impl std::error::Error for BadVersion {}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        text.parse().unwrap_or_else(|_| panic!("{text}"))
    }

    /// The chains of semver.org, item 11 (read on 2026-12-25), and a few more.
    #[test]
    fn the_order_is_that_of_semver_org() {
        for chain in [
            &["1.0.0", "2.0.0", "2.1.0", "2.1.1"][..],
            &["1.0.0-alpha", "1.0.0"],
            &[
                "1.0.0-alpha",
                "1.0.0-alpha.1",
                "1.0.0-alpha.beta",
                "1.0.0-beta",
                "1.0.0-beta.2",
                "1.0.0-beta.11",
                "1.0.0-rc.1",
                "1.0.0",
            ],
            // Item 2: numbers, not texts.
            &["1.9.0", "1.10.0", "1.11.0"],
            &["0.9.9", "0.10.0-a", "0.10.0", "0.10.1-0", "0.10.1"],
            // Upper case is first in ASCII, and `-` before the digits.
            &["1.0.0-1", "1.0.0--1", "1.0.0-1a", "1.0.0-A", "1.0.0-a"],
            // More than any integer type holds.
            &[
                "1.0.0-99999999999999999999999999999999999999998",
                "1.0.0-99999999999999999999999999999999999999999",
                "1.0.0-100000000000000000000000000000000000000000",
            ],
        ] {
            for (i, a) in chain.iter().enumerate() {
                for (j, b) in chain.iter().enumerate() {
                    assert_eq!(version(a).cmp(&version(b)), i.cmp(&j), "{a} and {b}");
                }
            }
        }
    }

    /// The examples of items 9 and 10.
    #[test]
    fn a_version_is_read_as_it_is_written() {
        for text in [
            "0.0.0",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-0.3.7",
            "1.0.0-x.7.z.92",
            "1.0.0-x-y-z.--",
            "18446744073709551615.0.0",
        ] {
            assert_eq!(version(text).to_string(), text);
            assert_eq!(version(text).is_pre_release(), text.contains('-'));
        }
        for (text, without) in [
            ("1.0.0-alpha+001", "1.0.0-alpha"),
            ("1.0.0+20130313144700", "1.0.0"),
            ("1.0.0-beta+exp.sha.5114f85", "1.0.0-beta"),
            ("1.0.0+21AF26D3----117B344092BD", "1.0.0"),
        ] {
            assert_eq!(version(text), version(without));
            assert_eq!(version(text).to_string(), without);
        }
        assert!(env!("CARGO_PKG_VERSION").parse::<Version>().is_ok());
    }

    #[test]
    fn other_text_is_no_version() {
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "v1.2.3",
            "1..3",
            "1.2.+3",
            "1.2.-3",
            " 1.2.3",
            "1.2.3 ",
            "01.2.3",
            "1.2.03",
            "1.2.18446744073709551616",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3-01",
            "1.2.3-a_b",
            "1.2.3-../../x",
            "1.2.3-é",
            "1.2.3+",
            "1.2.3+a+b",
            &format!("1.2.3-{}", "x".repeat(100)),
        ] {
            assert_eq!(text.parse::<Version>(), Err(BadVersion), "{text}");
        }
    }
}
