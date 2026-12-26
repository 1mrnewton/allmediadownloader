use std::{env::consts, fmt, str::FromStr};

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

#[cfg(test)]
mod tests {
    use super::*;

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
