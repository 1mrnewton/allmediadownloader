//! Finding the ffmpeg that is installed.

use std::{
    env,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use crate::{
    FfmpegBackend, Version,
    encoders::Encoders,
    log::Log,
    process::{self, Ended, Fed, Feed, Listeners, Stopper},
};

/// How long a program gets to say its version. It takes a few hundredths of
/// a second; the first start after an install can take some seconds while
/// the system checks the file.
const TIME_LIMIT: Duration = Duration::from_secs(10);

/// More than ffmpeg prints about itself.
const LONGEST_ANSWER: usize = 1024 * 1024;

/// Where to look for ffmpeg.
///
/// The places are tried in this order, and the first ffmpeg that can be
/// used is taken:
///
/// 1. the program named with [`with_program`](Self::with_program);
/// 2. the folders of `PATH`;
/// 3. the folders package managers install into. An app that was started
///    from the desktop does not get the `PATH` of the user's shell, on macOS
///    in particular, so `PATH` alone would miss most installs.
///
/// ```no_run
/// use allmedia_media_ffmpeg::Discovery;
///
/// let backend = Discovery::new().with_program("/opt/ffmpeg/bin/ffmpeg").run();
/// println!("{}", backend.status());
/// ```
#[derive(Debug, Clone)]
pub struct Discovery {
    program: Option<PathBuf>,
    search_path: Option<OsString>,
    folders: Vec<PathBuf>,
    time_limit: Duration,
}

/// The places of this machine; the same as [`Discovery::new`].
impl Default for Discovery {
    fn default() -> Self {
        Self::new()
    }
}

impl Discovery {
    /// This process's `PATH`, and the usual folders of this system.
    pub fn new() -> Self {
        Self {
            program: None,
            search_path: env::var_os("PATH"),
            folders: usual_folders(),
            time_limit: TIME_LIMIT,
        }
    }

    /// The program the user chose, or the folder it is in. When it turns
    /// out to be of no use the other places are still tried, and
    /// [`FfmpegBackend::passed_over`] says what was wrong with it.
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = Some(program.into());
        self
    }

    /// Replaces `PATH`; `None` for none at all.
    pub fn with_search_path(mut self, search_path: Option<OsString>) -> Self {
        self.search_path = search_path;
        self
    }

    /// Replaces the usual folders.
    pub fn with_folders(mut self, folders: Vec<PathBuf>) -> Self {
        self.folders = folders;
        self
    }

    /// How long each program gets to answer before it is ended and passed
    /// over.
    pub fn with_time_limit(mut self, time_limit: Duration) -> Self {
        self.time_limit = time_limit;
        self
    }

    /// Looks for ffmpeg and returns a backend, whatever it finds: without
    /// ffmpeg the backend says no to everything, and why.
    ///
    /// This starts programs and waits for them, so it does not belong on a
    /// thread that must not block. What it finds is remembered. To look
    /// again, after the user has installed ffmpeg, make a new backend.
    pub fn run(&self) -> FfmpegBackend {
        let mut passed_over = Vec::new();
        let mut too_old = None;
        for program in self.candidates() {
            match self.ask(&program) {
                Ok(tool) if tool.version.is_too_old() => {
                    passed_over.push(PassedOver {
                        reason: format!("ffmpeg {} is too old", tool.version),
                        program,
                    });
                    too_old = too_old.or(Some(tool.version));
                }
                Ok(tool) => {
                    return FfmpegBackend {
                        status: Status::Ready(tool),
                        passed_over,
                    };
                }
                Err(reason) => passed_over.push(PassedOver { program, reason }),
            }
        }
        FfmpegBackend {
            status: too_old.map_or(Status::Missing, Status::TooOld),
            passed_over,
        }
    }

    /// The files to try, in order, each once.
    fn candidates(&self) -> Vec<PathBuf> {
        let name = format!("ffmpeg{}", env::consts::EXE_SUFFIX);
        let mut found = Vec::new();
        if let Some(program) = &self.program {
            // Tried even when it is not there, so that there is a reason to
            // show beside the setting.
            found.push(if program.is_dir() {
                program.join(&name)
            } else {
                program.clone()
            });
        }
        let path = self.search_path.as_deref().unwrap_or(OsStr::new(""));
        for folder in env::split_paths(path).chain(self.folders.iter().cloned()) {
            // An entry that is empty or relative means the current folder,
            // which may be one that downloads go to.
            if !folder.is_absolute() {
                continue;
            }
            let program = folder.join(&name);
            if program.is_file() && !found.contains(&program) {
                found.push(program);
            }
        }
        found
    }

    /// Asks a program for its version and its encoders. The error is the
    /// reason it is of no use.
    fn ask(&self, program: &Path) -> Result<Tool, String> {
        let about = self.answer(program, "-version")?;
        let version = Version::read(&about).ok_or("this program is not ffmpeg")?;
        // An old one is not used, whatever it can do.
        let encoders = if version.is_too_old() {
            Encoders::default()
        } else {
            Encoders::read(&self.answer(program, "-encoders")?)
        };
        Ok(Tool {
            program: program.to_owned(),
            version,
            encoders,
        })
    }

    /// What the program prints when it is asked one thing.
    fn answer(&self, program: &Path, question: &str) -> Result<String, String> {
        let heard = Arc::new(Mutex::new((String::new(), Log::default())));
        let (out, err) = (Arc::clone(&heard), Arc::clone(&heard));
        let ended = process::run(
            program,
            &["-hide_banner".into(), question.into()],
            Feed::Nothing,
            Listeners {
                stdout: Box::new(move |line| {
                    let mut heard = out.lock().unwrap_or_else(PoisonError::into_inner);
                    if heard.0.len() < LONGEST_ANSWER {
                        heard.0.push_str(line);
                    }
                }),
                stderr: Box::new(move |line| {
                    let mut heard = err.lock().unwrap_or_else(PoisonError::into_inner);
                    heard.1.push(line);
                }),
                fed: Box::new(|_| {}),
            },
            &Arc::new(Stopper::default()),
            Some(self.time_limit),
        );
        let heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
        match ended {
            Ok(Ended::Exited(status, Fed::All)) if status.success() => Ok(heard.0.clone()),
            Ok(Ended::Exited(status, _)) => {
                // Usually a library that is missing, and the loader says
                // which.
                let message = heard.1.message();
                Err(if message.is_empty() {
                    format!("it ended with {status}")
                } else {
                    message
                })
            }
            Ok(Ended::Stopped | Ended::TimedOut) => Err("it did not answer".into()),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// Where package managers put ffmpeg: Homebrew on either kind of Mac, the
/// Linux distributions, and winget, Scoop and Chocolatey on Windows.
#[cfg(not(windows))]
fn usual_folders() -> Vec<PathBuf> {
    ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        .map(PathBuf::from)
        .into()
}

#[cfg(windows)]
fn usual_folders() -> Vec<PathBuf> {
    [
        ("LOCALAPPDATA", r"Microsoft\WinGet\Links"),
        ("USERPROFILE", r"scoop\shims"),
        ("ProgramData", r"chocolatey\bin"),
    ]
    .into_iter()
    .filter_map(|(root, rest)| Some(PathBuf::from(env::var_os(root)?).join(rest)))
    .collect()
}

/// An ffmpeg that can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Tool {
    /// Where it is.
    pub program: PathBuf,
    pub version: Version,
    pub(crate) encoders: Encoders,
}

/// What a search came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ready(Tool),
    /// There is an ffmpeg, and it is older than this backend can use.
    TooOld(Version),
    Missing,
}

/// For a settings page: `ffmpeg 8.1.1 at /opt/homebrew/bin/ffmpeg`.
impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready(tool) => {
                write!(f, "ffmpeg {} at {}", tool.version, tool.program.display())
            }
            Self::TooOld(version) => write!(f, "ffmpeg {version} is too old"),
            Self::Missing => f.write_str("ffmpeg was not found"),
        }
    }
}

/// A program that was tried and not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PassedOver {
    pub program: PathBuf,
    /// In a few words, without a full stop.
    pub reason: String,
}
