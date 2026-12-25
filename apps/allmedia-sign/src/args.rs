//! Hand-written argument parsing. No message repeats an argument that was
//! not understood: it may be a secret, given in the wrong place.

use std::{ffi::OsString, path::PathBuf};

use allmedia_signed::{Kind, PublicKey};

pub(crate) const USAGE: &str = "\
allmedia-sign: makes the signing key of All Media Downloader and signs files

USAGE:
    allmedia-sign keygen --out <KEYFILE>
        Make a new key. Prints the public half and its id.
    allmedia-sign public <KEYFILE>
        Print the public half of a key and its id.
    allmedia-sign sign --kind patches --serial <N> --key <KEYFILE> <PAYLOAD> --out <FILE>
        Check the payload and sign it. N is higher than in any file before.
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
    Sign {
        kind: Kind,
        serial: u64,
        key: PathBuf,
        payload: PathBuf,
        out: PathBuf,
    },
    Verify {
        public: PublicKey,
        file: PathBuf,
    },
    Help,
}

pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let Some(command) = args.next() else {
        return Ok(Command::Help);
    };
    let options: &[&'static str] = match command.to_str() {
        Some("help" | "--help" | "-h") => return Ok(Command::Help),
        Some("keygen") => &["--out"],
        Some("public") => &[],
        Some("sign") => &["--kind", "--serial", "--key", "--out"],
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
        Some("sign") => Command::Sign {
            kind: kind(&given.option("--kind")?)?,
            serial: serial(&given.option("--serial")?)?,
            key: given.option("--key")?.into(),
            payload: given.file("the payload")?,
            out: given.option("--out")?.into(),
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
                let value = args.next().ok_or(format!("`{name}` needs a value"))?;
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
        let place = self.options.iter().position(|(given, _)| *given == name);
        let place = place.ok_or(format!("`{name}` is missing"))?;
        Ok(self.options.swap_remove(place).1)
    }

    fn file(&mut self, what: &str) -> Result<PathBuf, String> {
        let file = self.file.take().ok_or(format!("{what} is missing"))?;
        Ok(file.into())
    }
}

fn kind(text: &OsString) -> Result<Kind, String> {
    let kind = Kind::ALL.into_iter().find(|kind| text == kind.name());
    kind.ok_or("`--kind` is `patches` or `update`".into())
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
        let sign = Command::Sign {
            kind: Kind::Patches,
            serial: 7,
            key: "k".into(),
            payload: "p.json".into(),
            out: "o".into(),
        };
        for line in [
            "sign --kind patches --serial 7 --key k p.json --out o",
            "sign p.json --out o --key k --serial 7 --kind patches",
        ] {
            assert_eq!(read(line).as_ref(), Ok(&sign), "{line}");
        }
        assert_eq!(
            read("keygen --out k"),
            Ok(Command::Keygen { out: "k".into() })
        );
        assert_eq!(read("public k"), Ok(Command::Public { key: "k".into() }));
        for line in ["", "--help", "help", "sign --help", "keygen -h"] {
            assert_eq!(read(line), Ok(Command::Help), "{line}");
        }
    }

    #[test]
    fn mistakes_are_refused_without_repeating_them() {
        for line in [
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
            "verify --public hunter2 f",
            "verify f",
        ] {
            let error = read(line).expect_err(line);
            assert!(!error.contains("hunter2"), "{line}: {error}");
        }
    }
}
