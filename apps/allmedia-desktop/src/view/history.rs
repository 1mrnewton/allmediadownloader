//! What the window has seen of a download while it was there to watch: how
//! fast it was, second by second, and what happened to it. The core keeps
//! neither, so both go with the row, and with the window.

use std::{
    collections::VecDeque,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use allmedia_core::JobState;

use super::{
    model::{Row, State},
    words,
};
use crate::{
    details::{LogLine, Speeds},
    format, paths,
    ui::Sample,
};

/// The lines that are kept of a download. The Log tab lays all of them out.
const LOG_LINES: usize = 300;
/// The characters that are kept of a line. The text of a failure can be all
/// that another program has said.
const LINE_MOST: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct History {
    speeds: Speeds,
    average: Average,
    log: VecDeque<LogLine>,
}

/// The bytes that came in while the window watched, and how long that was.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Average {
    bytes: u64,
    time: Duration,
    /// When the window last looked, and what was on disk then, while the
    /// download runs.
    last: Option<(Instant, u64)>,
}

impl History {
    /// Notes the speed of a second. `running` is the speed of a download that
    /// transfers, and what it has on disk.
    ///
    /// One that has stopped goes on with nothing until all of the graph is
    /// flat: its right edge is now, whatever the download does. One that has
    /// not run yet has no samples.
    pub(super) fn second(&mut self, running: Option<(u64, u64)>, now: Instant, at: i64) {
        self.average.look(running.map(|(_, on_disk)| on_disk), now);
        if running.is_some() || !self.speeds.is_flat() {
            // The core says nothing of uploads.
            let down = running.map_or(0, |(speed, _)| speed);
            self.speeds.push(Sample { down, up: 0 }, at);
        }
    }

    pub(super) fn speeds(&self) -> &Speeds {
        &self.speeds
    }

    /// Bytes per second over all the time that the window saw it transfer.
    pub(super) fn average_speed(&self) -> Option<u64> {
        self.average.speed()
    }

    /// The oldest line first.
    pub(super) fn log(&self) -> impl Iterator<Item = &LogLine> {
        self.log.iter()
    }

    fn push(&mut self, at: Option<i64>, text: &str, is_error: bool) {
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        // Whoever wrote it, a link in it has no login and no query here. The
        // name of a file can be a stranger's, and hides nothing.
        let text: String = text.chars().filter(|c| !format::is_hidden(*c)).collect();
        let text = words::without_secrets(text.trim());
        let text = match text.char_indices().nth(LINE_MOST) {
            Some((end, _)) => format!("{}…", text[..end].trim_end()),
            None => text,
        };
        self.log.push_back(LogLine {
            at,
            text: text.into(),
            is_error,
        });
    }
}

impl Average {
    fn look(&mut self, on_disk: Option<u64>, now: Instant) {
        let last = std::mem::replace(&mut self.last, on_disk.map(|bytes| (now, bytes)));
        if let (Some((then, before)), Some((now, bytes))) = (last, self.last) {
            // It may have begun again from the start.
            self.bytes += bytes.saturating_sub(before);
            self.time += now.saturating_duration_since(then);
        }
    }

    fn speed(&self) -> Option<u64> {
        let millis = self.time.as_millis();
        let speed = (u128::from(self.bytes) * 1000).checked_div(millis)?;
        u64::try_from(speed).ok()
    }
}

/// In Unix milliseconds.
pub(super) fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

impl Row {
    /// It was added while the window was there.
    pub(super) fn log_added(&mut self) {
        let link = allmedia_log::bare_link(&self.job.url);
        let text = format!("Added {link}");
        self.history.push(Some(self.job.created_at), &text, false);
        self.log_state();
    }

    /// It is in another state than before.
    pub(super) fn log_state(&mut self) {
        let (text, is_error) = self.state_line();
        self.history.push(Some(now()), &text, is_error);
    }

    /// It had failed before the window looked: why is what the user is told
    /// to look for in the log. Nobody knows when that was.
    pub(super) fn log_failed_before(&mut self) {
        if self.has_failed() {
            let (text, is_error) = self.state_line();
            self.history.push(None, &text, is_error);
        }
    }

    fn state_line(&self) -> (String, bool) {
        let (on_disk, total) = (self.job.downloaded, self.job.total);
        let progress = || match total {
            _ if on_disk == 0 => String::new(),
            Some(total) => format!(" {} on disk.", format::of_total(on_disk, total)),
            None => format!(" {} on disk.", format::size(on_disk)),
        };
        let text = match self.state() {
            State::Queued => "Queued.".to_owned(),
            State::Scheduled => "Waiting for its time.".to_owned(),
            State::FindingMedia => "Finding media.".to_owned(),
            State::GettingDetails => "Getting details from peers.".to_owned(),
            State::ChooseFiles => "Waiting for a choice of files.".to_owned(),
            State::Checking => format!("Checking what is on disk.{}", progress()),
            State::Seeding => "Seeding.".to_owned(),
            State::ChooseQuality => "Waiting for a choice of quality.".to_owned(),
            State::Downloading => format!("Downloading.{}", progress()),
            // It has all there is to have.
            State::Paused if self.is_done() => "Paused.".to_owned(),
            State::Paused => format!("Paused.{}", progress()),
            State::Finishing => "Finishing.".to_owned(),
            State::Done => match &self.job.dest {
                Some(file) => format!("Done: {}", paths::shown(file)),
                None => "Done.".to_owned(),
            },
            State::NoNetwork => format!("Waiting for the network.{}", progress()),
            State::Failed | State::NeedsFfmpeg | State::DiskFull => match &self.job.state {
                JobState::Failed { reason } => return (format!("Failed: {reason}"), true),
                _ => return ("Failed.".to_owned(), true),
            },
        };
        (text, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::SPEED_SAMPLES_GRAPH;

    const MB: u64 = 1024 * 1024;

    fn after(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn a_download_that_has_not_run_has_no_speed() {
        let (mut history, start) = (History::default(), Instant::now());
        for second in 0..5 {
            history.second(None, after(start, second), 0);
        }
        assert!(history.speeds().samples().is_empty());
        assert_eq!(history.average_speed(), None);
    }

    #[test]
    fn a_pause_is_in_the_graph_until_all_of_it_is_flat() {
        let (mut history, start) = (History::default(), Instant::now());
        let mut second = 0;
        let mut go = |history: &mut History, running| {
            second += 1;
            history.second(running, after(start, second), second as i64 * 1000);
        };
        go(&mut history, Some((3 * MB, 0)));
        go(&mut history, Some((3 * MB, 3 * MB)));
        go(&mut history, None);
        let down = |history: &History| -> Vec<u64> {
            let samples = history.speeds().samples().iter();
            samples.map(|sample| sample.down).collect()
        };
        assert_eq!(down(&history), [3 * MB, 3 * MB, 0]);
        for _ in 0..2 * SPEED_SAMPLES_GRAPH {
            go(&mut history, None);
        }
        assert_eq!(down(&history), vec![0; SPEED_SAMPLES_GRAPH]);
        // Then nothing goes on, and nothing is drawn again for it.
        let flat = history.clone();
        go(&mut history, None);
        assert_eq!(history, flat);
    }

    #[test]
    fn the_average_leaves_out_the_time_at_rest() {
        let (mut history, start) = (History::default(), Instant::now());
        let mut look = |second, on_disk: Option<u64>| {
            let running = on_disk.map(|on_disk| (0, on_disk));
            history.second(running, after(start, second), 0);
            history.average_speed()
        };
        // What was on disk before is nobody's speed.
        assert_eq!(look(0, Some(500 * MB)), None);
        assert_eq!(look(2, Some(504 * MB)), Some(2 * MB));
        assert_eq!(look(3, None), Some(2 * MB));
        assert_eq!(look(60, None), Some(2 * MB));
        assert_eq!(look(61, Some(504 * MB)), Some(2 * MB));
        assert_eq!(look(63, Some(512 * MB)), Some(3 * MB));
        // The file has changed, and all of it is fetched again.
        assert_eq!(look(65, Some(0)), Some(2 * MB));
    }

    #[test]
    fn a_log_has_an_end() {
        let mut history = History::default();
        for ix in 0..2 * LOG_LINES {
            history.push(Some(ix as i64), &format!("Line {ix}."), false);
        }
        assert_eq!(history.log().count(), LOG_LINES);
        let first = history.log().next().unwrap();
        assert_eq!(first.text, format!("Line {LOG_LINES}."));
        history.push(None, &"wörd ".repeat(LINE_MOST), true);
        let last = history.log().last().unwrap();
        assert!(last.text.ends_with('…') && last.text.chars().count() <= LINE_MOST + 1);
    }

    #[test]
    fn no_line_hides_a_part_of_a_name() {
        let mut history = History::default();
        let name = "a\u{202e}gpj\u{200b}\u{2060}\u{e0041}.exe";
        history.push(None, &format!("Done: ~/Downloads/{name}"), false);
        history.push(None, &format!("Failed: can't write {name}"), true);
        let lines: Vec<_> = history.log().map(|line| line.text.to_string()).collect();
        assert_eq!(
            lines,
            ["Done: ~/Downloads/agpj.exe", "Failed: can't write agpj.exe"]
        );
    }

    #[test]
    fn no_line_has_a_login_or_a_query() {
        let mut history = History::default();
        let link = "https://bob:hunter2@files.test/b.zip?token=tok3n#part";
        history.push(None, &format!("Failed: GET {link}: 403"), true);
        let line = history.log().next().unwrap();
        assert_eq!(line.text, "Failed: GET https://files.test/b.zip: 403");
    }
}
