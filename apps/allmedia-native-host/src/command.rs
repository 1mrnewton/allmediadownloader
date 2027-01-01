//! What a person or an installer asks of this program on the command line.

use std::{
    env,
    ffi::OsString,
    path::{self, Path, PathBuf},
};

#[cfg(not(windows))]
use crate::manifest::Found;
#[cfg(windows)]
use crate::windows::{self, Folder, Registry, User};
use crate::{
    manifest::{self, Browser},
    paths,
};

pub(crate) const USAGE: &str = "\
Browsers start this program to hand links to All Media Downloader.

  allmedia-native-host manifest  --browser <browser> --id <extension id> [--host-path <path>]
  allmedia-native-host install   --browser <browser> --id <extension id> [--host-path <path>] [--root <folder>]
  allmedia-native-host installed --browser <browser> [--root <folder>]
  allmedia-native-host uninstall --browser <browser> [--root <folder>]

<browser> is chrome, edge, chromium or firefox.
--host-path is the program the browser starts; without it, this one.
--root is a folder to use in place of your home folder, and of the registry.
";

/// The exit code when an entry of another program is where ours would be. Then
/// that entry is on stdout, so that whoever started this can name it.
pub(crate) const TAKEN: u8 = 3;

/// Why a command was not done.
#[derive(Debug)]
pub(crate) struct Problem {
    /// For stderr.
    pub(crate) text: String,
    /// The file of another program that was in the way, and that is still
    /// there.
    pub(crate) taken_by: Option<String>,
}

impl Problem {
    pub(crate) fn taken(text: String, by: impl ToString) -> Self {
        let taken_by = Some(by.to_string());
        Self { text, taken_by }
    }

    /// The file at the place of ours is not of this program.
    pub(crate) fn not_ours(place: &Path) -> Self {
        let shown = place.display();
        Self::taken(
            format!("{shown} is not of this program; left as it is"),
            shown,
        )
    }
}

impl From<String> for Problem {
    fn from(text: String) -> Self {
        Self {
            text,
            taken_by: None,
        }
    }
}

impl From<&str> for Problem {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Help,
    Manifest,
    Install,
    Installed,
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
            "installed" => Self::Installed,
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
) -> Result<String, Problem> {
    if command == Command::Help {
        return Ok(USAGE.to_owned());
    }
    let options = Options::from_args(args)?;
    let browser = options.browser.ok_or("--browser is missing")?;
    match command {
        Command::Help | Command::Manifest => Ok(options.manifest(browser)?),
        Command::Install => {
            let text = options.manifest(browser)?;
            let host = options.host()?;
            if !host.is_file() {
                return Err(format!("there is no program at {}", host.display()).into());
            }
            options.install(browser, &text)
        }
        Command::Installed => {
            let id = options.installed(browser)?;
            Ok(id.map(|id| id + "\n").unwrap_or_default())
        }
        Command::Uninstall => options.uninstall(browser),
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
        let host = host
            .and_then(path::absolute)
            .map_err(|e| format!("couldn't find the path of the host: {e}"))?;
        #[cfg(windows)]
        if let Some(host) = host.to_str() {
            return Ok(windows::plain(host).into());
        }
        Ok(host)
    }
}

const NO_HOME: &str = "there is no home folder; use --root";

#[cfg(not(windows))]
impl Options {
    fn place(&self, browser: Browser) -> Result<PathBuf, String> {
        let home = self.root.clone().or_else(paths::home);
        Ok(browser.place(&home.ok_or(NO_HOME)?))
    }

    fn install(&self, browser: Browser, text: &str) -> Result<String, Problem> {
        let place = self.place(browser)?;
        let shown = place.display();
        match manifest::install(&place, text) {
            Ok(true) => Ok(format!("Wrote {shown}\n")),
            Ok(false) => Err(Problem::not_ours(&place)),
            Err(e) => Err(format!("couldn't write {shown}: {e}").into()),
        }
    }

    fn installed(&self, browser: Browser) -> Result<Option<String>, Problem> {
        let place = self.place(browser)?;
        let id = manifest::installed(&place, browser);
        Ok(id.map_err(|e| format!("couldn't read {}: {e}", place.display()))?)
    }

    fn uninstall(&self, browser: Browser) -> Result<String, Problem> {
        let place = self.place(browser)?;
        let shown = place.display();
        match manifest::uninstall(&place) {
            Ok(Found::Removed) => Ok(format!("Removed {shown}\n")),
            Ok(Found::Nothing) => Ok(format!("There is no {shown}\n")),
            Ok(Found::Other) => Err(Problem::not_ours(&place)),
            Err(e) => Err(format!("couldn't remove {shown}: {e}").into()),
        }
    }
}

#[cfg(windows)]
impl Options {
    /// The registry, and where the manifest for `browser` belongs.
    fn places(&self, browser: Browser) -> Result<(Box<dyn Registry>, PathBuf), String> {
        let (registry, local): (Box<dyn Registry>, _) = match &self.root {
            Some(root) => {
                let root = path::absolute(root).map_err(|e| format!("--root: {e}"))?;
                let local = paths::local_data(&root);
                (Box::new(Folder(root)), local)
            }
            None => {
                let local = paths::var("LOCALAPPDATA")
                    .or_else(|| paths::home().map(|home| paths::local_data(&home)));
                (Box::new(User), local.ok_or(NO_HOME)?)
            }
        };
        Ok((registry, windows::place(&local, browser)))
    }

    fn install(&self, browser: Browser, text: &str) -> Result<String, Problem> {
        let (registry, place) = self.places(browser)?;
        windows::install(&*registry, &browser.registry_key(), &place, text)
    }

    fn installed(&self, browser: Browser) -> Result<Option<String>, Problem> {
        let (registry, place) = self.places(browser)?;
        windows::installed(&*registry, &place, browser)
    }

    fn uninstall(&self, browser: Browser) -> Result<String, Problem> {
        let (registry, place) = self.places(browser)?;
        windows::uninstall(&*registry, &browser.registry_key(), &place)
    }
}
