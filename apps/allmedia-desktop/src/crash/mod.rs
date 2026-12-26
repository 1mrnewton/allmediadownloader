//! Crash reports (§5.23). `allmedia_log::crash` writes one when the app
//! crashes and finds it again at the next start. Here is what the app does
//! around that: when it begins to watch, when a run has ended as it should,
//! and which report is offered. Nothing is ever sent.

mod rows;
#[cfg(test)]
pub(crate) mod tests;
mod text_box;
mod view;

use std::path::{Path, PathBuf};

use allmedia_log::crash::{self, About, Installed, LastRun, Report};
use gpui::{App, Entity, Window};
use tracing::{info, warn};

pub(crate) use self::view::{CrashDialog, CrashEvent, OpenLink};
use crate::APP_NAME;

/// Watches this run of the app for crashes.
#[derive(Debug)]
pub(crate) struct Watch {
    installed: Installed,
    folder: PathBuf,
}

impl Watch {
    /// Begins to watch. Only for the process that is the app, on its main
    /// thread, and once. The reports go to a folder of their own in the data
    /// folder.
    pub(crate) fn begin(data: &Path) -> Self {
        let folder = data.join("crashes");
        let about = About {
            name: APP_NAME,
            version: env!("CARGO_PKG_VERSION"),
        };
        Self {
            installed: crash::install(&folder, about),
            folder,
        }
    }

    /// Tells the log how the run before this one ended, and returns the
    /// report to offer, if there is one.
    pub(crate) fn look_back(&self) -> Option<Report> {
        // Nobody is asked about this: there is nothing to show, and mostly it
        // was the user or the system that ended the app.
        if self.installed.last_run() == LastRun::Killed {
            info!("the last run was ended from outside, or crashed without a report");
        }
        to_offer(&self.folder)
    }

    /// Has the app say that it ends as it should, on every way out. Call it
    /// after whatever else is to happen on the way: gpui runs the hooks in the
    /// order they came in, and only then what they left to be done later.
    pub(crate) fn until_quit(self, cx: &mut App) {
        cx.on_app_quit(move |_| {
            self.installed.ended();
            async {}
        })
        .detach();
    }
}

/// The report of the newest crash nobody has seen yet. It counts as seen once
/// it is on screen, not now: this start may still fail. The older ones do from
/// here on, and so do reports of panics that the app has survived.
fn to_offer(folder: &Path) -> Option<Report> {
    let mut reports = crash::unseen(folder);
    for report in &reports {
        let file = file_name(report);
        if report.ended_the_app() {
            warn!(%file, "the app has crashed; there is a report in the data folder");
        } else {
            warn!(%file, "something went wrong and the app went on; there is a report in the data folder");
        }
    }
    let newest = reports.iter().rposition(Report::ended_the_app);
    let newest = newest.map(|at| reports.remove(at));
    for report in &mut reports {
        mark_seen(report);
    }
    newest
}

/// Opens the dialog about this report. From now on the report counts as seen:
/// should the app crash again while the dialog is open, or be ended, the next
/// start does not begin with the same. For that reason there is no dialog if
/// the report can't be marked.
pub(crate) fn offer(
    mut report: Report,
    open_link: OpenLink,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<CrashDialog>> {
    if !mark_seen(&mut report) {
        return None;
    }
    info!(file = %file_name(&report), "offering the report of the crash");
    Some(CrashDialog::open(report, open_link, window, cx))
}

/// Has no later start offer this report. Says whether that worked.
fn mark_seen(report: &mut Report) -> bool {
    let marked = report.mark_seen();
    if let Err(e) = &marked {
        warn!(file = %file_name(report), "a crash report can't be marked as seen: {e}");
    }
    marked.is_ok()
}

/// The log is read by others, too, and the folders in front of the name are
/// nobody's business.
fn file_name(report: &Report) -> String {
    let name = report.path().file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}
