//! What the pane says.

use gpui::SharedString;

use super::data::{DiskRange, Download, Several, TrackerStatus};
use crate::{format, ui::Work};

pub(super) const NOTHING_SELECTED: &str = "Select a download to see its details.";
pub(super) const NO_SPEED: &str = "No speed recorded yet.";
pub(super) const NO_PEERS: &str = "No peers connected.";
pub(super) const NO_TRACKERS: &str =
    "This torrent has no trackers. Peers are found through the DHT.";
pub(super) const NO_TRACKERS_AND_NO_DHT: &str =
    "This torrent has no trackers, and the DHT is off. Peers can still connect to this app.";
pub(super) const ONLY_TRACKERS: &str = "Private torrent: its peers come from its trackers only.";
pub(super) const NO_DETAILS: &str = "It isn’t known yet what is in this torrent.";
pub(super) const NO_LOG: &str = "Nothing logged.";

/// In place of a value that is not known, or that there is none of.
pub(super) const NO_VALUE: &str = "–";

/// Parts of a line, those that are there, with a dot between them.
fn joined(parts: impl IntoIterator<Item = Option<String>>) -> SharedString {
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    parts.join(" · ").into()
}

fn counted(count: usize, one: &str, many: &str) -> Option<String> {
    let noun = if count == 1 { one } else { many };
    (count > 0).then(|| format!("{} {noun}", format::count(count)))
}

/// How much of it is there: `3.61 GB of 5.82 GB`.
fn progress(done: u64, total: Option<u64>, is_complete: bool) -> Option<String> {
    match total {
        Some(total) if is_complete => Some(format::size(total)),
        Some(total) => Some(format::of_total(done.min(total), total)),
        None => (done > 0).then(|| format::size(done)),
    }
}

/// At the right of the name. A torrent has peers where others have
/// connections.
pub(super) fn summary(download: &Download) -> SharedString {
    let (one, many) = if download.torrent.is_some() {
        ("peer", "peers")
    } else {
        ("connection", "connections")
    };
    joined([
        counted(download.connections, one, many),
        progress(download.done, download.total, download.state.is_complete()),
    ])
}

pub(super) fn selected(several: &Several) -> SharedString {
    format!("{} downloads selected", format::count(several.count)).into()
}

pub(super) fn summary_of_several(several: &Several) -> SharedString {
    let is_complete = several.total == Some(several.done);
    joined([
        counted(several.connections, "connection", "connections"),
        progress(several.done, several.total, is_complete),
    ])
}

/// The tooltip of a range in the details bar:
/// `Connection 3 · 412 MB of 728 MB · 310 KB/s`.
pub(super) fn range(range: &DiskRange) -> SharedString {
    let on_disk = range.end.saturating_sub(range.start);
    let Some(connection) = range.connection else {
        return format::size(on_disk).into();
    };
    let part = range.until.saturating_sub(range.start).max(on_disk);
    joined([
        Some(format!("Connection {connection}")),
        (range.work == Work::Retrying).then(|| "retrying".to_owned()),
        Some(format::of_total(on_disk, part)),
        (range.work == Work::Writing).then(|| format::speed(range.speed)),
    ])
}

/// How much of a file is there, where a file that is whole says so.
pub(super) fn percent(done: u64, total: u64) -> String {
    if done >= total {
        return format::PERCENT_COMPLETE.to_owned();
    }
    format::percent(done, total)
}

/// How much of a torrent a peer has.
pub(super) fn share(progress: f32) -> String {
    let progress = progress.clamp(0., 1.);
    percent((progress * 1000.) as u64, 1000)
}

pub(super) fn tracker_status(status: TrackerStatus) -> &'static str {
    match status {
        TrackerStatus::Working => "Working",
        TrackerStatus::NotAnswering => "Not answering",
        TrackerStatus::Refused => "Refused",
    }
}

/// `in 12m`: a wait of minutes, or of seconds when there is no minute.
pub(super) fn next_check(secs: u64) -> String {
    match secs {
        0..60 => format!("in {secs}s"),
        60..3600 => format!("in {}m", secs / 60),
        _ => format!("in {}", format::duration(secs)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::details::{State, Torrent};

    const MB: u64 = 1024 * 1024;

    #[test]
    fn a_range_says_who_writes_it_and_how_far_it_is() {
        let mut writing = DiskRange {
            start: 100 * MB,
            end: 512 * MB,
            until: 828 * MB,
            work: Work::Writing,
            connection: Some(3),
            speed: 310 * 1024,
        };
        let expected = "Connection 3 · 412 MB of 728 MB · 310 KB/s";
        assert_eq!(range(&writing), expected);
        writing.work = Work::Retrying;
        let expected = "Connection 3 · retrying · 412 MB of 728 MB";
        assert_eq!(range(&writing), expected);
        writing.work = Work::Resting;
        assert_eq!(range(&writing), "Connection 3 · 412 MB of 728 MB");
        writing.connection = None;
        assert_eq!(range(&writing), "412 MB");
    }

    #[test]
    fn the_summary_leaves_out_what_is_not_known() {
        let mut download = Download {
            state: State::Downloading,
            connections: 16,
            done: 512 * MB,
            total: Some(700 * MB),
            ..Download::default()
        };
        let expected = "16 connections · 512 MB of 700 MB";
        assert_eq!(summary(&download), expected);
        download.torrent = Some(Torrent::default());
        download.connections = 1;
        assert_eq!(summary(&download), "1 peer · 512 MB of 700 MB");
        download.connections = 0;
        download.total = None;
        assert_eq!(summary(&download), "512 MB");
        download.done = 0;
        assert_eq!(summary(&download), "");
        download.state = State::Done;
        download.total = Some(700 * MB);
        assert_eq!(summary(&download), "700 MB");
    }

    #[test]
    fn a_file_that_is_there_has_all_its_percent() {
        assert_eq!(percent(10, 10), "100%");
        assert_eq!(percent(0, 0), "100%");
        assert_eq!(percent(999, 1000), "99%");
        assert_eq!(share(1.), "100%");
        assert_eq!(share(0.005), "<1%");
        assert_eq!(share(f32::NAN), "0%");
    }

    #[test]
    fn the_next_check_is_told_in_one_unit_up_to_an_hour() {
        assert_eq!(next_check(45), "in 45s");
        assert_eq!(next_check(12 * 60 + 40), "in 12m");
        assert_eq!(next_check(3600 + 120), "in 1h 02m");
    }
}
