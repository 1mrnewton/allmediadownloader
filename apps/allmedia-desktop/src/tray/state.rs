//! What the icon and its menu say, made from the downloads as the window
//! knows them. Plain data, so it can be tested without a system.

use std::borrow::Cow;

use allmedia_core::{JobState, JobView};
use allmedia_tray::{Recent, TrayState};

/// How many finished files the menu has room for.
const MOST_RECENT: usize = 5;

/// What there is to know of a download.
pub(crate) trait Download {
    fn job(&self) -> &JobView;
    /// Bytes per second.
    fn speed(&self) -> u64;
    /// The name that the list shows.
    fn name(&self) -> Cow<'_, str>;
}

/// The icon and its menu for these downloads. `limit` is the speed limit in
/// bytes per second.
pub(crate) fn state(downloads: &[impl Download], limit: Option<u64>) -> TrayState {
    let mut state = TrayState {
        limit,
        ..TrayState::default()
    };
    let (mut can_pause, mut can_resume) = (false, false);
    let mut recent = Vec::with_capacity(MOST_RECENT + 1);
    for download in downloads {
        let job = download.job();
        if job.state == JobState::Downloading {
            state.downloading += 1;
            state.speed += download.speed();
        }
        state.needs_attention |= matches!(job.state, JobState::Failed { .. });
        can_pause |= job.state.can_pause() || job.details.waits_for_network || sends(job);
        can_resume |= is_paused(job);
        if job.state == JobState::Completed && job.dest.is_some() {
            // The latest first, and of two at the same time the later one in
            // the list. Only the names of those that are shown are needed.
            let at = job.details.completed_at;
            let place = recent.partition_point(|&(other, _)| other > at);
            if place < MOST_RECENT {
                recent.insert(place, (at, download));
                recent.truncate(MOST_RECENT);
            }
        }
    }
    state.paused_all = !can_pause && can_resume;
    state.recent = recent
        .into_iter()
        .map(|(_, download)| Recent {
            id: download.job().id.to_string(),
            name: download.name().into_owned(),
        })
        .collect();
    state
}

/// Whether the app has something to stay for when its window is closed: a
/// download that is under "Active", one that waits for its time (§5.22), or
/// one that goes on by itself when the network is back.
pub(crate) fn has_work(downloads: &[impl Download]) -> bool {
    downloads.iter().any(|download| {
        let job = download.job();
        match &job.state {
            JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing => {
                true
            }
            // To the core it is stopped, and under "Active" it waits for its
            // quality.
            JobState::Paused => job.details.awaiting_choice,
            // A torrent that sends, or goes on sending at the next of the
            // schedule's times.
            JobState::Completed => sends(job) || job.details.scheduled,
            JobState::Failed { .. } => job.details.waits_for_network,
        }
    })
}

/// Whether something comes in or is put together now. That keeps the computer
/// awake (§5.13): what is stopped, or waits, or only sends, does not.
///
/// A page that is read counts, though nothing comes in yet. Otherwise the
/// computer, untouched for hours, could go to sleep between two of a queue.
pub(crate) fn comes_in(downloads: &[impl Download]) -> bool {
    let mut states = downloads.iter().map(|download| &download.job().state);
    states.any(JobState::is_active)
}

/// Whether it is a torrent that is complete and sends to others.
fn sends(job: &JobView) -> bool {
    let torrent = job.details.torrent.as_ref();
    job.state == JobState::Completed && torrent.is_some_and(|torrent| torrent.is_seeding())
}

/// Whether "Resume all" has it go on.
fn is_paused(job: &JobView) -> bool {
    let torrent = job.details.torrent.as_ref();
    match job.state {
        JobState::Paused => !job.details.awaiting_choice,
        JobState::Completed => torrent.is_some_and(|torrent| torrent.is_seeding_paused),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use allmedia_core::{JobDetails, JobId, TorrentFacts, TorrentStage};

    use super::*;

    struct One {
        job: JobView,
        speed: u64,
    }

    impl Download for One {
        fn job(&self) -> &JobView {
            &self.job
        }
        fn speed(&self) -> u64 {
            self.speed
        }
        fn name(&self) -> Cow<'_, str> {
            Cow::Borrowed(&self.job.name)
        }
    }

    fn one(name: &str, state: JobState) -> One {
        let dest = Path::new("/nowhere").join(name);
        One {
            speed: 0,
            job: JobView {
                id: JobId::new(),
                url: format!("https://files.test/{name}"),
                name: name.to_owned(),
                dest: (state == JobState::Completed).then_some(dest),
                state,
                total: Some(1000),
                downloaded: 250,
                created_at: 0,
                details: JobDetails::default(),
            },
        }
    }

    fn with(mut one: One, change: impl FnOnce(&mut JobDetails)) -> One {
        change(&mut one.job.details);
        one
    }

    fn running(speed: u64) -> One {
        let one = one("a.zip", JobState::Downloading);
        One { speed, ..one }
    }

    fn done(name: &str, at: i64) -> One {
        with(one(name, JobState::Completed), |details| {
            details.completed_at = Some(at);
        })
    }

    fn failed() -> One {
        let reason = "403".to_owned();
        one("f.zip", JobState::Failed { reason })
    }

    fn torrent(change: impl FnOnce(&mut TorrentFacts)) -> One {
        let mut facts = TorrentFacts::default();
        change(&mut facts);
        with(done("t.iso", 1), |details| details.torrent = Some(facts))
    }

    fn sending() -> One {
        torrent(|facts| facts.stage = TorrentStage::Seeding)
    }

    fn paused() -> One {
        one("p.zip", JobState::Paused)
    }

    fn choosing() -> One {
        with(paused(), |details| details.awaiting_choice = true)
    }

    fn no_network() -> One {
        with(failed(), |details| details.waits_for_network = true)
    }

    fn scheduled() -> One {
        with(one("s.zip", JobState::Queued), |details| {
            details.scheduled = true;
        })
    }

    const NOTHING: TrayState = TrayState {
        downloading: 0,
        speed: 0,
        paused_all: false,
        limit: None,
        needs_attention: false,
        recent: Vec::new(),
    };

    fn names(state: &TrayState) -> Vec<&str> {
        state.recent.iter().map(|file| &*file.name).collect()
    }

    #[test]
    fn the_tray_says_what_the_list_has() {
        let attention = TrayState {
            needs_attention: true,
            ..NOTHING
        };
        let resumes = TrayState {
            paused_all: true,
            ..NOTHING
        };
        let two = TrayState {
            downloading: 2,
            speed: 5_000_300,
            ..NOTHING
        };
        // What there is, what the tray says of it, and whether the app stays
        // for it when the window is closed.
        let table: Vec<(&str, Vec<One>, TrayState, bool)> = vec![
            ("nothing", vec![], NOTHING, false),
            (
                "two running",
                vec![running(5_000_000), running(300)],
                two.clone(),
                true,
            ),
            (
                "two running among others",
                vec![running(5_000_000), paused(), running(300), failed()],
                TrayState {
                    needs_attention: true,
                    ..two
                },
                true,
            ),
            ("one failed", vec![failed()], attention.clone(), false),
            // It goes on by itself, so there is something to pause.
            (
                "no network",
                vec![no_network(), paused()],
                attention.clone(),
                true,
            ),
            ("all paused", vec![paused(), paused()], resumes, false),
            (
                "paused and queued",
                vec![paused(), one("q.zip", JobState::Queued)],
                NOTHING,
                true,
            ),
            ("one waits for its time", vec![scheduled()], NOTHING, true),
            // Nothing resumes it but an answer.
            ("one waits for its quality", vec![choosing()], NOTHING, true),
            (
                "a page is read",
                vec![one("m", JobState::Probing)],
                NOTHING,
                true,
            ),
            (
                "one is finishing",
                vec![one("m", JobState::Finalizing)],
                NOTHING,
                true,
            ),
        ];
        for (what, downloads, says, stays) in table {
            assert_eq!(state(&downloads, None), says, "{what}");
            assert_eq!(has_work(&downloads), stays, "{what}");
        }
    }

    #[test]
    fn only_what_comes_in_keeps_the_computer_awake() {
        let table = [
            ("runs", running(300), true),
            ("runs, and nothing comes in", running(0), true),
            ("a page is read", one("m", JobState::Probing), true),
            ("is put together", one("m", JobState::Finalizing), true),
            ("in the queue", one("q.zip", JobState::Queued), false),
            ("waits for its time", scheduled(), false),
            ("waits for its quality", choosing(), false),
            ("waits for the network", no_network(), false),
            ("stopped", paused(), false),
            ("failed", failed(), false),
            ("done", done("a.zip", 1), false),
            ("sends", sending(), false),
        ];
        for (what, download, is_awake) in table {
            assert_eq!(comes_in(&[download]), is_awake, "{what}");
        }
        assert!(comes_in(&[paused(), running(0), sending()]));
        assert!(!comes_in(&[paused(), sending(), scheduled()]));
        let none: [One; 0] = [];
        assert!(!comes_in(&none));
    }

    #[test]
    fn a_torrent_that_sends_keeps_the_app_and_can_be_paused() {
        let seeding = [sending()];
        let says = state(&seeding, None);
        // It is a finished file like any other, and downloads nothing.
        assert_eq!((says.downloading, names(&says)), (0, vec!["t.iso"]));
        assert!(!says.paused_all && has_work(&seeding));
        // As long as it sends, the next thing to do is to pause.
        assert!(!state(&[sending(), paused()], None).paused_all);

        let paused = [torrent(|facts| facts.is_seeding_paused = true)];
        assert!(state(&paused, None).paused_all && !has_work(&paused));

        let over = [torrent(|_| {})];
        assert!(!state(&over, None).paused_all && !has_work(&over));

        let later = with(torrent(|_| {}), |details| details.scheduled = true);
        assert!(has_work(&[later]));
    }

    #[test]
    fn the_latest_five_files_are_there_with_all_of_their_names() {
        let long = |n: i64| format!("{} part {n}.mkv", "A very long name ".repeat(20));
        // Not in the order in which they were added. The tray cuts names.
        let mut files: Vec<One> = [3, 6, 1, 5, 2, 4].map(|n| done(&long(n), n * 1000)).into();
        files.push(paused());
        // One whose file has no place cannot be shown in its folder.
        let mut lost = done("lost.zip", 9000);
        lost.job.dest = None;
        files.push(lost);

        let says = state(&files, None);
        assert_eq!(names(&says), [6, 5, 4, 3, 2].map(long));
        assert_eq!(says.recent[0].id, files[1].job.id.to_string());
        assert!(!has_work(&files));

        assert_eq!(names(&state(&files[..2], None)), [6, 3].map(long));
        // At the same time: the one that was added last comes first.
        let twins = [done("a", 5), done("b", 5)];
        assert_eq!(names(&state(&twins, None)), ["b", "a"]);
    }

    #[test]
    fn the_limit_is_the_one_that_is_set() {
        let none: [One; 0] = [];
        assert_eq!(state(&none, Some(512 * 1024)).limit, Some(512 * 1024));
        assert_eq!(state(&none, None).limit, None);
    }
}
