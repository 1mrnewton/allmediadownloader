//! The app's log: where the technical text of a failure goes, and how the
//! user gets to it.

use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

use allmedia_log::Config;
use gpui::{App, Global, actions};
use tracing::{info, warn};

actions!(allmedia, [OpenLog]);

/// Where the log is, for [`OpenLog`].
struct LogFile {
    /// `None` if the log could not be started.
    file: Option<PathBuf>,
    data: PathBuf,
}

impl Global for LogFile {}

/// Starts writing `logs/allmedia.log` in the data folder and returns the
/// file. The app runs without a log if there can be none.
pub(crate) fn start(data: &Path) -> Option<PathBuf> {
    let config = Config {
        // For a developer. Started from the desktop there is no terminal.
        stderr: io::stderr().is_terminal(),
        ..Config::new(data.join("logs").join("allmedia.log"))
    };
    match allmedia_log::init(config) {
        Ok(log) => Some(log.path().to_owned()),
        Err(e) => {
            // The only place left to say it.
            eprintln!("{e}");
            None
        }
    }
}

/// Registers what the log needs on the app.
pub(crate) fn init(file: Option<PathBuf>, data: PathBuf, cx: &mut App) {
    cx.set_global(LogFile { file, data });
    cx.on_action(|_: &OpenLog, cx| {
        // Before the file is looked for: if it was deleted, this line makes
        // it again.
        info!("opening the log");
        let log = cx.global::<LogFile>();
        match log.file.as_deref().filter(|file| file.is_file()) {
            Some(file) => cx.open_with_system(file),
            // There is no log. The folder it would be in is the next best.
            None => {
                warn!("no log file to open; showing the data folder");
                show_folder(&log.data, cx);
            }
        }
    });
}

/// Opens a folder in the system's file manager. For a folder that does not
/// exist, shows the closest thing above it that does: often what is in the
/// way of making it.
pub(crate) fn show_folder(folder: &Path, cx: &App) {
    match closest(folder) {
        Some(found) if found.is_dir() => cx.open_with_system(found),
        Some(found) => cx.reveal_path(found),
        None => warn!("nothing of the data folder's path exists"),
    }
}

fn closest(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use allmedia_core::{AddRequest, JobState};
    use allmedia_testkit::serve_pages;
    use tokio::runtime::Runtime;

    use super::*;
    use crate::{
        quit::wait_for,
        start_core,
        testing::{Folders, PATIENCE, only_job, wait_until},
    };

    #[test]
    fn a_missing_folder_leads_to_what_exists_above_it() {
        let folders = Folders::new("closest");
        let dir = folders.0.data.as_path();
        let file = dir.join("file");
        fs::write(&file, "").unwrap();
        assert_eq!(closest(dir), Some(dir));
        assert_eq!(closest(&dir.join("a").join("b")), Some(dir));
        // A file where a folder should be is the thing to see.
        assert_eq!(closest(&file.join("data")), Some(file.as_path()));
    }

    /// The only test that starts the log: a process has one.
    #[test]
    fn a_failed_download_leaves_its_reason_in_the_log() {
        let server_runtime = Runtime::new().unwrap();
        let base = server_runtime.block_on(serve_pages(Vec::new()));
        let folders = Folders::new("failed");
        let file = start(&folders.0.data).unwrap();
        assert_eq!(file, folders.0.data.join("logs").join("allmedia.log"));

        let core = start_core(&folders.0.paths()).unwrap();
        let link = AddRequest::new(format!("{base}/gone.mp4?token=t0psecret"));
        wait_for(core.add(link), PATIENCE).unwrap().unwrap();
        wait_until("the download to fail", || {
            matches!(only_job(&core).state, JobState::Failed { .. })
        });
        let JobState::Failed { reason } = only_job(&core).state else {
            unreachable!()
        };

        assert!(reason.contains("404"), "{reason}");

        // The reason, as the log may hold it: without the link's query.
        let reason = reason.replace("?token=t0psecret", "");
        let text = fs::read_to_string(&file).unwrap();
        // Downloads of the tests beside this one may have failed as well.
        let mut failed = text.lines().filter(|line| line.contains("download failed"));
        assert!(
            failed.any(|line| line.contains(&reason)),
            "{reason}: {text}"
        );
        assert!(!text.contains("token"), "{text}");
        assert!(!text.contains("t0psecret"), "{text}");
    }
}
