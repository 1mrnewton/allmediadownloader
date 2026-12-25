use std::{fmt, str::FromStr};

/// The version of an app: `1.2.3`. Anything after it, as in `1.2.3-beta.1`,
/// is read and left out: a test version counts as the version it becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for Version {
    type Err = BadVersion;

    fn from_str(text: &str) -> Result<Self, BadVersion> {
        let end = text.find(['-', '+']).unwrap_or(text.len());
        let mut parts = text[..end].split('.').map(|part| {
            // `parse` would also take `+1`, but no sign gets here.
            part.parse::<u32>().map_err(|_| BadVersion)
        });
        let mut next = || parts.next().ok_or(BadVersion)?;
        let version = Self {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        match parts.next() {
            None => Ok(version),
            Some(_) => Err(BadVersion),
        }
    }
}

/// The text is not a version such as `1.2.3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadVersion;

impl fmt::Display for BadVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a version such as 1.2.3")
    }
}

impl std::error::Error for BadVersion {}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        text.parse().expect("a version")
    }

    #[test]
    fn versions_are_compared_by_their_numbers() {
        assert!(version("0.10.0") > version("0.9.9"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert_eq!(version("1.2.3-beta.4"), version("1.2.3"));
        assert_eq!(version("1.2.3+build-5"), version("1.2.3"));
        assert_eq!(version("1.2.3-beta").to_string(), "1.2.3");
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
            "1.2.4294967296",
        ] {
            assert_eq!(text.parse::<Version>(), Err(BadVersion), "{text}");
        }
    }
}
