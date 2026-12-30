//! Hand-written argument parsing. No message repeats an argument that was
//! not understood: it may be a secret, given in the wrong place.

use std::{ffi::OsString, path::PathBuf};

use allmedia_signed::{Kind, PublicKey};
use allmedia_update::{OsVersion, System, Version};
use url::Url;

pub(crate) const USAGE: &str = "\
allmedia-sign: makes the signing keys of All Media Downloader and signs files

USAGE:
    allmedia-sign keygen --out <KEYFILE>
        Make a new key. Prints the public half and its id.
    allmedia-sign public <KEYFILE>
        Print the public half of a key and its id.
    allmedia-sign manifest --version <VERSION> --date <DAY> --notes <URL> --base <URL>
                  [--direct-from <VERSION>] [--min-macos <VERSION>]
                  --<SYSTEM> <FILE>...
        Print the update manifest for these files, with their sizes and
        hashes. A file is published at the base address plus its name. DAY is
        like 2026-12-25. SYSTEM is one or more of macos-aarch64, macos-x86_64,
        windows-x86_64, linux-x86_64 and linux-aarch64. With --min-macos, the
        files for macOS are not offered below that version of it.
    allmedia-sign sign --kind <KIND> --serial <N> --key <KEYFILE> <PAYLOAD> --out <FILE>
                  [--strict]
        Check the payload and sign it. KIND is patches, update or scripts. N
        is higher than in any file of that kind before. Warns of a value for an
        extractor that none reads; with --strict, such a file is not signed.
    allmedia-sign verify --public <KEY> <FILE>
        Check a signed file as the app does. KEY is the public half: 64
        hexadecimal digits.

No command replaces a file that is there. The key itself is never printed.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Keygen {
        out: PathBuf,
    },
    Public {
        key: PathBuf,
    },
    Manifest(Box<Manifest>),
    Sign {
        kind: Kind,
        serial: u64,
        key: PathBuf,
        payload: PathBuf,
        out: PathBuf,
        /// A name that nothing in the app reads is an error.
        strict: bool,
    },
    Verify {
        public: PublicKey,
        file: PathBuf,
    },
    Help,
}

/// What an update manifest is made of.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) version: Version,
    pub(crate) date: String,
    pub(crate) notes: Url,
    /// Ends with a slash.
    pub(crate) base: Url,
    pub(crate) direct_from: Option<Version>,
    /// For the files for macOS. There is one at least if this is set.
    pub(crate) min_macos: Option<OsVersion>,
    pub(crate) files: Vec<(System, PathBuf)>,
}

/// The options with a file for each system.
const FILES: [(&str, System); 5] = [
    ("--macos-aarch64", System::MacosAarch64),
    ("--macos-x86_64", System::MacosX86_64),
    ("--windows-x86_64", System::WindowsX86_64),
    ("--linux-x86_64", System::LinuxX86_64),
    ("--linux-aarch64", System::LinuxAarch64),
];

/// The only option that has no value.
const STRICT: &str = "--strict";

pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let Some(command) = args.next() else {
        return Ok(Command::Help);
    };
    let options: &[&'static str] = match command.to_str() {
        Some("help" | "--help" | "-h") => return Ok(Command::Help),
        Some("keygen") => &["--out"],
        Some("public") => &[],
        Some("manifest") => &[
            "--version",
            "--date",
            "--notes",
            "--base",
            "--direct-from",
            "--min-macos",
            FILES[0].0,
            FILES[1].0,
            FILES[2].0,
            FILES[3].0,
            FILES[4].0,
        ],
        Some("sign") => &["--kind", "--serial", "--key", "--out", STRICT],
        Some("verify") => &["--public"],
        _ => return Err("unknown command".into()),
    };
    let Some(mut given) = Given::read(args, options)? else {
        return Ok(Command::Help);
    };

    let command = match command.to_str() {
        Some("keygen") => Command::Keygen {
            out: given.option("--out")?.into(),
        },
        Some("public") => Command::Public {
            key: given.file("the key file")?,
        },
        Some("manifest") => Command::Manifest(Box::new(manifest(&mut given)?)),
        Some("sign") => Command::Sign {
            kind: kind(&given.option("--kind")?)?,
            serial: serial(&given.option("--serial")?)?,
            key: given.option("--key")?.into(),
            payload: given.file("the payload")?,
            out: given.option("--out")?.into(),
            strict: given.optional(STRICT).is_some(),
        },
        _ => Command::Verify {
            public: public(&given.option("--public")?)?,
            file: given.file("the signed file")?,
        },
    };
    match given.file {
        None => Ok(command),
        Some(_) => Err("this command takes no file by itself".into()),
    }
}

/// What followed the command.
struct Given {
    options: Vec<(&'static str, OsString)>,
    file: Option<OsString>,
}

impl Given {
    /// `None` if help was asked for.
    fn read(
        mut args: impl Iterator<Item = OsString>,
        known: &[&'static str],
    ) -> Result<Option<Self>, String> {
        let mut given = Self {
            options: Vec::new(),
            file: None,
        };
        while let Some(arg) = args.next() {
            if arg == "--help" || arg == "-h" {
                return Ok(None);
            }
            if let Some(name) = known.iter().copied().find(|name| arg == *name) {
                if given.options.iter().any(|(seen, _)| *seen == name) {
                    return Err(format!("`{name}` is there twice"));
                }
                let value = match name {
                    STRICT => Some(OsString::new()),
                    _ => args.next(),
                };
                let value = value.ok_or(format!("`{name}` needs a value"))?;
                given.options.push((name, value));
            } else if arg.as_encoded_bytes().starts_with(b"-") {
                return Err("an option this command does not have".into());
            } else if given.file.replace(arg).is_some() {
                return Err("more than one file".into());
            }
        }
        Ok(Some(given))
    }

    fn option(&mut self, name: &str) -> Result<OsString, String> {
        let given = self.optional(name);
        given.ok_or(format!("`{name}` is missing"))
    }

    fn optional(&mut self, name: &str) -> Option<OsString> {
        let place = self.options.iter().position(|(given, _)| *given == name)?;
        Some(self.options.swap_remove(place).1)
    }

    fn file(&mut self, what: &str) -> Result<PathBuf, String> {
        let file = self.file.take().ok_or(format!("{what} is missing"))?;
        Ok(file.into())
    }
}

fn manifest(given: &mut Given) -> Result<Manifest, String> {
    let version = |name: &str, text: &OsString| {
        let version = text.to_str().unwrap_or_default().parse::<Version>();
        version.map_err(|e| format!("`{name}` is {e}"))
    };
    let link = |name: &str, text: &OsString| {
        let link = text.to_str().and_then(|text| Url::parse(text).ok());
        link.ok_or(format!("`{name}` is not an address"))
    };
    let base = link("--base", &given.option("--base")?)?;
    // Without the slash, the last part would be replaced and not added to.
    if !base.path().ends_with('/') || base.query().is_some() || base.fragment().is_some() {
        return Err("`--base` does not end with a slash".into());
    }
    let files: Vec<_> = FILES
        .into_iter()
        .filter_map(|(name, system)| Some((system, given.optional(name)?.into())))
        .collect();
    if files.is_empty() {
        return Err("there is no file, such as `--macos-aarch64 <FILE>`".into());
    }
    let min_macos = match given.optional("--min-macos") {
        Some(text) => {
            let version = text.to_str().unwrap_or_default().parse();
            Some(version.map_err(|e| format!("`--min-macos` is {e}"))?)
        }
        None => None,
    };
    if min_macos.is_some() && !files.iter().any(|(system, _)| is_macos(*system)) {
        return Err("`--min-macos` is there, and no file for macOS".into());
    }
    Ok(Manifest {
        version: version("--version", &given.option("--version")?)?,
        date: given
            .option("--date")?
            .into_string()
            .map_err(|_| "`--date` is not a day such as 2026-12-25")?,
        notes: link("--notes", &given.option("--notes")?)?,
        base,
        direct_from: match given.optional("--direct-from") {
            Some(from) => Some(version("--direct-from", &from)?),
            None => None,
        },
        min_macos,
        files,
    })
}

pub(crate) fn is_macos(system: System) -> bool {
    matches!(system, System::MacosAarch64 | System::MacosX86_64)
}

fn kind(text: &OsString) -> Result<Kind, String> {
    let kind = Kind::ALL.into_iter().find(|kind| text == kind.name());
    kind.ok_or("`--kind` is `patches`, `update` or `scripts`".into())
}

fn serial(text: &OsString) -> Result<u64, String> {
    let serial = text.to_str().and_then(|text| text.parse().ok());
    serial
        .filter(|serial| *serial > 0)
        .ok_or("`--serial` is a whole number from 1".into())
}

fn public(text: &OsString) -> Result<PublicKey, String> {
    let text = text.to_str().unwrap_or_default();
    text.parse().map_err(|e| format!("`--public`: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Result<Command, String> {
        parse(line.split_whitespace().map(OsString::from))
    }

    #[test]
    fn commands_are_read_in_any_order() {
        let sign = |strict| Command::Sign {
            kind: Kind::Patches,
            serial: 7,
            key: "k".into(),
            payload: "p.json".into(),
            out: "o".into(),
            strict,
        };
        for (line, strict) in [
            (
                "sign --kind patches --serial 7 --key k p.json --out o",
                false,
            ),
            (
                "sign p.json --out o --key k --serial 7 --kind patches",
                false,
            ),
            (
                "sign --strict p.json --out o --key k --serial 7 --kind patches",
                true,
            ),
            (
                "sign --kind patches --serial 7 --key k p.json --out o --strict",
                true,
            ),
        ] {
            assert_eq!(read(line), Ok(sign(strict)), "{line}");
        }
        assert_eq!(
            read("keygen --out k"),
            Ok(Command::Keygen { out: "k".into() })
        );
        for kind in Kind::ALL {
            let line = format!("sign --kind {kind} --serial 7 --key k p --out o");
            assert!(matches!(read(&line), Ok(Command::Sign { kind: k, .. }) if k == kind));
            assert!(USAGE.contains(kind.name()));
        }
        assert_eq!(read("public k"), Ok(Command::Public { key: "k".into() }));
        for line in ["", "--help", "help", "sign --help", "keygen -h"] {
            assert_eq!(read(line), Ok(Command::Help), "{line}");
        }
    }

    #[test]
    fn a_manifest_is_put_together_from_options() {
        let line = "manifest --version 0.2.0 --date 2026-12-25 --notes https://a.example/n \
                    --base https://a.example/v/ --linux-x86_64 a.AppImage --macos-aarch64 a.dmg";
        let Ok(Command::Manifest(read)) = read(line) else {
            panic!("{line}");
        };
        assert_eq!(read.version.to_string(), "0.2.0");
        assert_eq!((read.direct_from, read.min_macos), (None, None));
        let files = [
            (System::MacosAarch64, "a.dmg".into()),
            (System::LinuxX86_64, "a.AppImage".into()),
        ];
        assert_eq!(read.files, files);
        // There is an option for every system.
        assert_eq!(FILES.map(|(_, system)| system), System::ALL);
        for (name, system) in FILES {
            assert_eq!(name, format!("--{system}"));
            assert!(USAGE.contains(system.name()));
        }
    }

    #[test]
    fn mistakes_are_refused_without_repeating_them() {
        let manifest = "manifest --date 2026-12-25 --notes https://a.example/n";
        for line in [
            &format!("{manifest} --version hunter2 --base https://a.example/ --macos-aarch64 f"),
            &format!("{manifest} --version 1.0.0 --base hunter2 --macos-aarch64 f"),
            &format!(
                "{manifest} --version 1.0.0 --base https://a.example/hunter2 --macos-aarch64 f"
            ),
            &format!("{manifest} --version 1.0.0 --base https://a.example/"),
            &format!("{manifest} --version 1.0.0 --macos-aarch64 f"),
            &format!(
                "{manifest} --version 1.0.0 --base https://a.example/ --macos-aarch64 f \
                 --min-macos hunter2"
            ),
            // There would be nothing to say it of.
            &format!(
                "{manifest} --version 1.0.0 --base https://a.example/ --linux-x86_64 f \
                 --min-macos 13.3"
            ),
            &format!(
                "{manifest} --version 1.0.0 --base https://a.example/ --macos-aarch64 f hunter2"
            ),
            "hunter2",
            "keygen",
            "keygen hunter2",
            "keygen --out",
            "keygen --out k hunter2",
            "keygen --out k --out hunter2",
            "keygen --force=hunter2 --out k",
            "public",
            "public k hunter2",
            "public --key hunter2",
            "sign --kind hunter2 --serial 7 --key k p --out o",
            "sign --kind patches --serial 0 --key k p --out o",
            "sign --kind patches --serial -1 --key k p --out o",
            "sign --kind patches --serial hunter2 --key k p --out o",
            "sign --kind patches --key k p --out o",
            "sign --kind patches --serial 7 p --out o",
            "sign --kind patches --serial 7 --key k --out o",
            "sign --kind patches --serial 7 --key k p",
            "sign --kind patches --serial 7 --key k p --out o --strict hunter2",
            "sign --kind patches --serial 7 --key k p --out o --strict --strict",
            "verify --strict --public hunter2 f",
            "verify --public hunter2 f",
            "verify f",
        ] {
            let error = read(line).expect_err(line);
            assert!(!error.contains("hunter2"), "{line}: {error}");
        }
    }
}
