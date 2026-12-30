use std::{env::consts, fmt, fs, str::FromStr};

use crate::install::bundle::strings;

/// A system and processor that an app is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum System {
    MacosAarch64,
    MacosX86_64,
    WindowsX86_64,
    LinuxX86_64,
    LinuxAarch64,
}

impl System {
    pub const ALL: [Self; 5] = [
        Self::MacosAarch64,
        Self::MacosX86_64,
        Self::WindowsX86_64,
        Self::LinuxX86_64,
        Self::LinuxAarch64,
    ];

    /// What this program was built for. `None` if that is not on the list.
    ///
    /// A program for Intel that runs on a Mac with an Apple processor is
    /// still one for Intel, and goes on as that.
    pub fn current() -> Option<Self> {
        format!("{}-{}", consts::OS, consts::ARCH).parse().ok()
    }

    /// The name it has in a manifest.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MacosAarch64 => "macos-aarch64",
            Self::MacosX86_64 => "macos-x86_64",
            Self::WindowsX86_64 => "windows-x86_64",
            Self::LinuxX86_64 => "linux-x86_64",
            Self::LinuxAarch64 => "linux-aarch64",
        }
    }

    /// Whether [`OsVersion::current`] knows the version of such a system.
    pub(crate) const fn tells_version(self) -> bool {
        matches!(self, Self::MacosAarch64 | Self::MacosX86_64)
    }
}

impl fmt::Display for System {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for System {
    type Err = UnknownSystem;

    fn from_str(name: &str) -> Result<Self, UnknownSystem> {
        let system = Self::ALL.into_iter().find(|system| system.name() == name);
        system.ok_or(UnknownSystem)
    }
}

/// The text does not name a [`System`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownSystem;

impl fmt::Display for UnknownSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a system such as ")?;
        f.write_str(System::MacosAarch64.name())
    }
}

impl std::error::Error for UnknownSystem {}

/// The version of a system, such as `13.3.1`: one to four numbers. What is
/// missing at the end is 0, so `26` and `26.0` are the same.
///
/// ```
/// use allmedia_update::OsVersion;
///
/// let version = |text: &str| text.parse::<OsVersion>().unwrap();
/// assert!(version("10.15.7") < version("11"));
/// assert_eq!(version("26"), version("26.0"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OsVersion([u32; 4]);

impl OsVersion {
    /// That of the system this program runs on, as far as it can be read
    /// without help: a Mac has it in a file. `None` anywhere else.
    ///
    /// A Mac tells a program that was built with the tools of long ago a lower
    /// version than the true one. So it can be too low, and never too high.
    pub fn current() -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let file = "/System/Library/CoreServices/SystemVersion.plist";
        let list = fs::read_to_string(file).ok()?;
        strings(&list)?.get("ProductVersion")?.parse().ok()
    }
}

impl fmt::Display for OsVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, rest @ ..] = self.0;
        write!(f, "{major}.{minor}")?;
        let len = rest.iter().rposition(|number| *number > 0);
        for number in &rest[..len.map_or(0, |last| last + 1)] {
            write!(f, ".{number}")?;
        }
        Ok(())
    }
}

impl FromStr for OsVersion {
    type Err = BadOsVersion;

    fn from_str(text: &str) -> Result<Self, BadOsVersion> {
        let mut numbers = [0; 4];
        for (i, part) in text.split('.').enumerate() {
            let place = numbers.get_mut(i).ok_or(BadOsVersion)?;
            // Digits only: `+1` is a number to Rust.
            if !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(BadOsVersion);
            }
            *place = part.parse().map_err(|_| BadOsVersion)?;
        }
        Ok(Self(numbers))
    }
}

/// The text is not the version of a system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadOsVersion;

impl fmt::Display for BadOsVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not the version of a system, such as 13.3")
    }
}

impl std::error::Error for BadOsVersion {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_versions_of_systems_are_in_order() {
        let chain = [
            "9", "10.9.5", "10.15", "10.15.7", "11", "11.0.1", "13.3", "26.1",
        ];
        let chain = chain.map(|text| text.parse::<OsVersion>().unwrap());
        assert!(chain.is_sorted_by(|a, b| a < b), "{chain:?}");
        for (text, shown) in [
            ("26", "26.0"),
            ("26.0.0", "26.0"),
            ("13.3.1", "13.3.1"),
            ("10.0.0.7", "10.0.0.7"),
            ("10.0.19045", "10.0.19045"),
        ] {
            let version: OsVersion = text.parse().unwrap();
            assert_eq!(version.to_string(), shown);
            assert_eq!(shown.parse(), Ok(version));
        }
        for text in [
            "",
            ".",
            "13.",
            "13..1",
            "1.2.3.4.5",
            "+13",
            "-1",
            "13.x",
            " 13",
            "4294967296",
        ] {
            assert_eq!(text.parse::<OsVersion>(), Err(BadOsVersion), "{text}");
        }
    }

    /// What a program of the system says itself.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_mac_tells_its_version() {
        let tool = std::process::Command::new("/usr/bin/sw_vers");
        let output = { tool }.arg("-productVersion").output().unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        assert_eq!(OsVersion::current(), said.trim().parse().ok());
        assert!(OsVersion::current().is_some());
        assert!(System::current().unwrap().tells_version());
    }

    #[test]
    fn a_system_is_read_as_it_is_written() {
        for system in System::ALL {
            assert_eq!(system.to_string().parse(), Ok(system));
        }
        for name in ["", "macos", "macos-arm64", "MACOS-aarch64"] {
            assert_eq!(name.parse::<System>(), Err(UnknownSystem));
        }
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn this_system_is_known() {
        assert_eq!(System::current(), Some(System::MacosAarch64));
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_name_is_the_one_rust_has_for_it() {
        let name = System::current().map(System::name);
        let name = name.expect("a system the tests run on");
        assert!(name.starts_with(consts::OS) && name.ends_with(consts::ARCH));
    }
}
