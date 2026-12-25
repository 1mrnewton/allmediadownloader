//! What a person or an installer asks of this program on the command line.

use std::{
    env,
    ffi::OsString,
    path::{self, PathBuf},
};

use crate::{
    manifest::{self, Browser, Found},
    paths,
};

pub(crate) const USAGE: &str = "\
Browsers start this program to hand links to All Media Downloader.

  allmedia-native-host manifest  --browser <browser> --id <extension id> [--host-path <path>]
  allmedia-native-host install   --browser <browser> --id <extension id> [--host-path <path>] [--root <folder>]
  allmedia-native-host uninstall --browser <browser> [--root <folder>]

<browser> is chrome, edge, chromium or firefox.
--host-path is the program the browser starts; without it, this one.
--root is a folder to use in place of your home folder.
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Help,
    Manifest,
    Install,
    Uninstall,
}

impl Command {
    /// `None` for what a browser passes: the origin of the extension, or the
    /// path of the manifest.
    pub(crate) fn from_arg(arg: &OsString) -> Option<Self> {
        Some(match arg.to_str()? {
            "help" | "--help" | "-h" => Self::Help,
            "manifest" => Self::Manifest,
            "install" => Self::Install,
            "uninstall" => Self::Uninstall,
            _ => return None,
        })
    }
}

#[derive(Debug, Default)]
struct Options {
    browser: Option<Browser>,
    id: Option<String>,
    host: Option<PathBuf>,
    root: Option<PathBuf>,
}

/// Does what `command` says. The text for stdout, or what went wrong.
pub(crate) fn run(
    command: Command,
    args: impl Iterator<Item = OsString>,
) -> Result<String, String> {
    if command == Command::Help {
        return Ok(USAGE.to_owned());
    }
    let options = Options::from_args(args)?;
    let browser = options.browser.ok_or("--browser is missing")?;
    match command {
        Command::Help | Command::Manifest => options.manifest(browser),
        Command::Install | Command::Uninstall if cfg!(windows) => Err(format!(
            "on Windows this is up to the installer: write the output of `manifest` to a file \
             and its path to the default value of the key {}",
            browser.registry_key()
        )),
        Command::Install => {
            let text = options.manifest(browser)?;
            let host = options.host()?;
            if !host.is_file() {
                return Err(format!("there is no program at {}", host.display()));
            }
            let place = options.place(browser)?;
            manifest::install(&place, &text)
                .map_err(|e| format!("couldn't write {}: {e}", place.display()))?;
            Ok(format!("Wrote {}\n", place.display()))
        }
        Command::Uninstall => {
            let place = options.place(browser)?;
            let shown = place.display();
            match manifest::uninstall(&place) {
                Ok(Found::Removed) => Ok(format!("Removed {shown}\n")),
                Ok(Found::Nothing) => Ok(format!("There is no {shown}\n")),
                Ok(Found::Other) => Err(format!("{shown} is not of this program; left as it is")),
                Err(e) => Err(format!("couldn't remove {shown}: {e}")),
            }
        }
    }
}

impl Options {
    fn from_args(mut args: impl Iterator<Item = OsString>) -> Result<Self, String> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            let name = arg.to_string_lossy().into_owned();
            let mut value = || {
                args.next()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| format!("{name} needs a value"))
            };
            match name.as_str() {
                "--browser" => {
                    let browser = value()?;
                    let browser = browser.to_str().and_then(Browser::from_name);
                    options.browser =
                        Some(browser.ok_or("--browser is chrome, edge, chromium or firefox")?);
                }
                "--id" => options.id = Some(value()?.to_string_lossy().into_owned()),
                "--host-path" => options.host = Some(value()?.into()),
                "--root" => options.root = Some(value()?.into()),
                _ => return Err(format!("unknown option {name}\n\n{USAGE}")),
            }
        }
        Ok(options)
    }

    fn manifest(&self, browser: Browser) -> Result<String, String> {
        let id = self.id.as_deref().ok_or("--id is missing")?;
        if !browser.takes(id) {
            return Err(format!("{id:?} can't be the id of an extension there"));
        }
        manifest::text(browser, id, &self.host()?).map_err(|e| e.to_string())
    }

    /// Absolute, as macOS and Linux want it.
    fn host(&self) -> Result<PathBuf, String> {
        let host = self.host.clone().map_or_else(env::current_exe, Ok);
        host.and_then(path::absolute)
            .map_err(|e| format!("couldn't find the path of the host: {e}"))
    }

    fn place(&self, browser: Browser) -> Result<PathBuf, String> {
        let home = self.root.clone().or_else(paths::home);
        Ok(browser.place(&home.ok_or("there is no home folder; use --root")?))
    }
}
