//! Which ffmpeg this is, read from the first line of `ffmpeg -version`.

use std::fmt;

/// The oldest release this backend works with.
///
/// 4.4 is the oldest branch ffmpeg's own developers still publish fixes for
/// (checked on ffmpeg.org on 2026-12-25), and it is what Ubuntu 22.04
/// installs. Everything passed on the command line is in its source: Opus in
/// MP4 without an "experimental" switch, `-stats_period`, the format and
/// protocol lists. An older one would fail in the middle of a job.
const OLDEST: (u32, u32) = (4, 4);

/// The version an ffmpeg gives itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    text: String,
    /// Major and minor. `None` for a build made between releases, which
    /// carries a date or a commit and no release number.
    release: Option<(u32, u32)>,
}

impl Version {
    /// Reads the output of `ffmpeg -version`. `None` when it is not
    /// ffmpeg's: some other program that happens to have the name.
    ///
    /// Packagers write the version in their own ways: `8.1.1`, `n7.1`
    /// (Arch), `4.4.2-0ubuntu0.22.04.1`, `7:5.1.6-0+deb12u1`,
    /// `7.1-essentials_build-www.gyan.dev`, and for a build of the
    /// development tree `N-109542-g0b1ef26` or `2026-05-13-git-37db0454e4`.
    pub(crate) fn read(output: &str) -> Option<Self> {
        let text = output
            .lines()
            .next()?
            .strip_prefix("ffmpeg version ")?
            .split_whitespace()
            .next()?;
        Some(Self {
            text: text.to_owned(),
            release: release(text),
        })
    }

    /// Whether it is older than this backend can use. A development build is
    /// never called too old: it has no release number to compare, and whoever
    /// runs one is ahead of the releases, not behind.
    pub(crate) fn is_too_old(&self) -> bool {
        self.release.is_some_and(|release| release < OLDEST)
    }

    /// Whether this is a build of the development tree, with no release
    /// number.
    pub fn is_development(&self) -> bool {
        self.release.is_none()
    }
}

/// The version as ffmpeg writes it: `8.1.1`, `N-109542-g0b1ef26`.
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

fn release(text: &str) -> Option<(u32, u32)> {
    // Debian's epoch ("7:5.1.6"), then Arch's letter ("n7.1").
    let text = match text.split_once(':') {
        Some((epoch, rest)) if number(epoch).is_some() => rest,
        _ => text,
    };
    let text = text.strip_prefix('n').unwrap_or(text);
    let digits = text
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?;
    let mut parts = digits.split('.');
    let major = number(parts.next()?)?;
    // A release is "major.minor" at least. A lone number starts a date
    // ("2026-05-13-git-..."), and so does one no release will reach.
    let minor = number(parts.next()?)?;
    (major < 1000).then_some((major, minor))
}

fn number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(version: &str) -> Version {
        let output = format!(
            "ffmpeg version {version} Copyright (c) 2000-2026 the FFmpeg developers\n\
             built with gcc 13\nlibavformat    62. 12.101 / 62. 12.101\n"
        );
        Version::read(&output).unwrap_or_else(|| panic!("{version} is not read"))
    }

    #[test]
    fn releases_as_packagers_write_them() {
        for (text, release) in [
            ("8.1.1", (8, 1)),
            ("4.4", (4, 4)),
            ("n7.1", (7, 1)),
            ("n7.1.1-4-g9c8e4c4", (7, 1)),
            ("4.4.2-0ubuntu0.22.04.1", (4, 4)),
            ("5.1.6-0+deb12u1", (5, 1)),
            ("7:6.1.1-3ubuntu5", (6, 1)),
            ("7.1-essentials_build-www.gyan.dev", (7, 1)),
            ("6.0-static", (6, 0)),
            ("10.0", (10, 0)),
            ("4.10.1", (4, 10)),
        ] {
            let version = read(text);
            assert_eq!(version.release, Some(release), "{text}");
            assert!(!version.is_too_old(), "{text}");
            assert!(!version.is_development(), "{text}");
            assert_eq!(version.to_string(), text);
        }
    }

    #[test]
    fn old_releases_are_too_old() {
        for text in [
            "4.3.9",
            "4.2.7-0ubuntu0.1",
            "n4.3",
            "3.4.11",
            "7:4.1.9-0+deb10u1",
            "2.8.17",
            "0.8.17",
        ] {
            assert!(read(text).is_too_old(), "{text}");
        }
    }

    #[test]
    fn a_development_build_is_never_too_old() {
        for text in [
            "N-12345-g0123456",
            "N-109542-g0b1ef26-tessus",
            "2026-05-13-git-37db0454e4-full_build-www.gyan.dev",
            "git-2020-01-26-5e62100",
            "UNKNOWN",
            "master",
        ] {
            let version = read(text);
            assert!(version.is_development(), "{text}");
            assert!(!version.is_too_old(), "{text}");
        }
    }

    #[test]
    fn another_program_is_not_ffmpeg() {
        for output in [
            "",
            "\n",
            "ffprobe version 8.1.1 Copyright (c) 2007-2026 the FFmpeg developers",
            "ffmpeg version ",
            "usage: ffmpeg version 8",
            "hello",
        ] {
            assert_eq!(Version::read(output), None, "{output:?}");
        }
    }
}
