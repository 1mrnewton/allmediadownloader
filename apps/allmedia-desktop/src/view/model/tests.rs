//! The tests of what the window shows, as plain data.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use allmedia_core::{
    Change, DiskProblem, FailureKind, JobDetails, JobRange, Limit, settings::standard,
};

use super::{super::needs::tests::only, *};

fn job(state: JobState) -> JobView {
    JobView {
        id: JobId::new(),
        url: "https://example.com/file.zip".to_owned(),
        name: "file.zip".to_owned(),
        dest: None,
        state,
        total: Some(1000),
        downloaded: 250,
        created_at: 0,
        details: JobDetails::default(),
    }
}

/// Read, and waiting for its quality.
fn waiting() -> JobView {
    let mut job = job(JobState::Paused);
    (job.total, job.downloaded) = (None, 0);
    job.details.awaiting_choice = true;
    job
}

fn state_of(state: &JobState) -> State {
    State::of(&job(state.clone()))
}

fn failed() -> JobState {
    JobState::Failed {
        reason: "the server said no".to_owned(),
    }
}

fn every_state() -> [JobState; 7] {
    [
        JobState::Queued,
        JobState::Probing,
        JobState::Downloading,
        JobState::Paused,
        JobState::Finalizing,
        JobState::Completed,
        failed(),
    ]
}

#[test]
fn a_new_row_has_no_live_numbers() {
    let row = Row::new(job(JobState::Queued));
    assert_eq!((row.speed, row.eta, row.connections), (0, None, 0));
}

#[test]
fn the_fraction_comes_from_the_sizes() {
    let mut row = Row::new(job(JobState::Downloading));
    assert_eq!(row.fraction(), Some(0.25));
    row.job.total = None;
    assert_eq!(row.fraction(), None);
    // An empty file is complete.
    row.job.total = Some(0);
    assert_eq!(row.fraction(), Some(1.0));
}

#[test]
fn all_holds_every_state() {
    for state in every_state() {
        assert!(Filter::All.matches(state_of(&state)), "{state:?}");
    }
}

#[test]
fn every_state_is_in_exactly_one_filter_below_all() {
    for state in every_state() {
        let holders = Filter::EVERY
            .iter()
            .filter(|f| **f != Filter::All && f.matches(state_of(&state)))
            .count();
        assert_eq!(holders, 1, "{state:?}");
    }
}

#[test]
fn waiting_and_working_states_are_active() {
    for state in [
        JobState::Queued,
        JobState::Probing,
        JobState::Downloading,
        JobState::Finalizing,
    ] {
        assert!(Filter::Active.matches(state_of(&state)), "{state:?}");
    }
    assert!(Filter::Paused.matches(State::Paused));
    assert!(Filter::Done.matches(State::Done));
    assert!(Filter::NeedsAttention.matches(State::Failed));
}

#[test]
fn filters_are_named_as_the_sidebar_names_them() {
    let labels = Filter::EVERY.map(Filter::label);
    assert_eq!(
        labels,
        ["All", "Active", "Paused", "Done", "Needs attention"]
    );
}

fn progress(id: JobId, downloaded: u64) -> CoreEvent {
    CoreEvent::Progress(vec![JobProgress {
        id,
        downloaded,
        total: Some(1000),
        speed: 300,
        connections: 4,
        eta_secs: Some(2),
        ranges: None,
    }])
}

#[test]
fn before_the_list_arrives_nothing_is_said_about_it() {
    let mut list = Downloads::default();
    for filter in Filter::EVERY {
        assert_eq!(list.area(filter), Area::Blank, "{filter:?}");
        assert_eq!(list.counts().of(filter), 0);
    }
    // Nor is the meter "Idle".
    assert!(!list.is_known());
    // News about a download is not the list: it would show as the only
    // one there is.
    assert!(!list.apply(CoreEvent::Added(job(JobState::Queued))));
    assert_eq!(list.area(Filter::All), Area::Blank);
    assert_eq!(list.counts(), Counts::default());

    list.reset(Vec::new());
    assert!(list.is_known());
    for filter in Filter::EVERY {
        assert_eq!(list.area(filter), Area::NoDownloads, "{filter:?}");
    }
    assert!(list.apply(CoreEvent::Added(job(JobState::Queued))));
    assert_eq!(list.area(Filter::All), Area::Rows);
}

#[test]
fn the_list_area_follows_the_filter() {
    let mut list = Downloads::default();
    list.reset(vec![job(JobState::Paused), job(JobState::Completed)]);
    for filter in [Filter::All, Filter::Paused, Filter::Done] {
        assert_eq!(list.area(filter), Area::Rows, "{filter:?}");
    }
    for filter in [Filter::Active, Filter::NeedsAttention] {
        let line = filter.empty_text().expect("a line");
        assert_eq!(list.area(filter), Area::EmptyFilter(line));
    }
}

#[test]
fn a_list_that_cannot_be_read_is_not_an_empty_one() {
    let mut list = Downloads::default();
    list.set_unreadable();
    for filter in Filter::EVERY {
        assert_eq!(list.area(filter), Area::Unreadable, "{filter:?}");
    }
    assert!(!list.is_known());
    // Rows from before go: they may not be true any more.
    list.reset(vec![job(JobState::Downloading)]);
    list.set_unreadable();
    assert!(list.rows().is_empty());
    assert_eq!(list.counts(), Counts::default());
    // A list that arrives after all is shown.
    list.reset(vec![job(JobState::Downloading)]);
    assert_eq!(list.area(Filter::All), Area::Rows);
}

#[test]
fn added_twice_updates_and_does_not_duplicate() {
    let mut list = Downloads::default();
    list.reset(Vec::new());
    let first = job(JobState::Queued);
    assert!(list.apply(CoreEvent::Added(first.clone())));
    assert!(list.apply(CoreEvent::Added(JobView {
        state: JobState::Probing,
        ..first.clone()
    })));
    assert_eq!(list.rows().len(), 1);
    assert_eq!(list.rows()[0].job.state, JobState::Probing);
}

#[test]
fn progress_sets_the_live_numbers() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    assert!(list.apply(progress(j.id, 600)));
    let row = &list.rows()[0];
    assert_eq!(row.job.downloaded, 600);
    assert_eq!((row.speed, row.eta, row.connections), (300, Some(2), 4));
    assert_eq!(list.total_speed(), 300);
}

#[test]
fn progress_for_an_unknown_download_is_ignored() {
    let mut list = Downloads::default();
    list.reset(vec![job(JobState::Downloading)]);
    list.apply(progress(JobId::new(), 600));
    assert_eq!(list.rows()[0].job.downloaded, 250);
}

#[test]
fn a_change_while_active_does_not_lower_the_progress() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    list.apply(progress(j.id, 600));
    // The saved figure (250) lags the live one (600).
    list.apply(CoreEvent::Changed(j.clone()));
    assert_eq!(list.rows()[0].job.downloaded, 600);
    assert_eq!(list.rows()[0].speed, 300);
}

#[test]
fn a_change_to_a_resting_state_clears_the_live_numbers() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    list.apply(progress(j.id, 600));
    list.apply(CoreEvent::Changed(JobView {
        state: JobState::Paused,
        downloaded: 580,
        ..j
    }));
    let row = &list.rows()[0];
    // At rest the saved figure is the truth.
    assert_eq!(row.job.downloaded, 580);
    assert_eq!((row.speed, row.eta, row.connections), (0, None, 0));
}

#[test]
fn a_change_to_finishing_clears_the_live_numbers() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    list.apply(progress(j.id, 1000));
    assert_eq!(list.total_speed(), 300);
    for state in [JobState::Finalizing, JobState::Probing] {
        list.apply(progress(j.id, 1000));
        list.apply(CoreEvent::Changed(JobView {
            state: state.clone(),
            downloaded: 990,
            ..j.clone()
        }));
        let row = &list.rows()[0];
        assert_eq!(
            (row.speed, row.eta, row.connections),
            (0, None, 0),
            "{state:?}"
        );
        // Still at work, so the live figure is not taken back.
        assert_eq!(row.job.downloaded, 1000, "{state:?}");
        // Nothing transfers: the meter says "Idle" and draws no speed.
        assert!(!list.is_transferring());
        assert_eq!(list.total_speed(), 0);
    }
}

#[test]
fn a_change_that_keeps_downloading_keeps_the_live_numbers() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    list.apply(progress(j.id, 600));
    list.apply(CoreEvent::Changed(JobView {
        name: "renamed.zip".to_owned(),
        ..j
    }));
    let row = &list.rows()[0];
    assert_eq!((row.speed, row.eta, row.connections), (300, Some(2), 4));
}

#[test]
fn a_late_speed_for_a_stopped_download_is_not_counted() {
    let mut list = Downloads::default();
    let j = job(JobState::Paused);
    list.reset(vec![j.clone()]);
    // The last progress report of a transfer can arrive after its pause.
    list.apply(progress(j.id, 600));
    assert_eq!(list.total_speed(), 0);
}

#[test]
fn removed_takes_the_row_away() {
    let mut list = Downloads::default();
    let (a, b) = (job(JobState::Paused), job(JobState::Completed));
    list.reset(vec![a.clone(), b.clone()]);
    assert!(list.apply(CoreEvent::Removed(a.id)));
    assert_eq!(list.position(a.id), None);
    assert_eq!(list.position(b.id), Some(0));
}

#[test]
fn visible_rows_are_newest_first_and_filtered() {
    let mut list = Downloads::default();
    list.reset(vec![
        job(JobState::Completed),
        job(JobState::Downloading),
        job(JobState::Completed),
    ]);
    assert_eq!(list.visible(Filter::All), [2, 1, 0]);
    assert_eq!(list.visible(Filter::Done), [2, 0]);
    assert_eq!(list.visible(Filter::Active), [1]);
    assert!(list.visible(Filter::Paused).is_empty());
}

#[test]
fn states_use_the_fixed_words() {
    let words: Vec<&str> = every_state()
        .iter()
        .map(|state| state_of(state).word())
        .collect();
    assert_eq!(
        words,
        [
            "Queued",
            "Finding media",
            "Downloading",
            "Paused",
            "Finishing",
            "Done",
            "Failed"
        ]
    );
}

#[test]
fn every_state_has_a_mark_and_only_working_states_turn() {
    let marks: Vec<&str> = every_state()
        .iter()
        .map(|state| state_of(state).mark())
        .collect();
    assert_eq!(
        marks,
        [
            "mark-queued",
            "mark-spinner",
            "mark-down",
            "mark-paused",
            "mark-spinner",
            "mark-done",
            "mark-failed"
        ]
    );
    for state in every_state() {
        let state = state_of(&state);
        assert_eq!(state.is_busy(), state.mark() == "mark-spinner");
    }
}

#[test]
fn colour_means_moving_done_or_failed() {
    use State::*;
    for moving in [FindingMedia, Downloading, Finishing] {
        assert_eq!(moving.tone(), Tone::Downloading);
    }
    // A pause is the user's own choice and a queue needs nothing.
    assert_eq!(Paused.tone(), Tone::Paused);
    assert_eq!(Queued.tone(), Tone::Queued);
    assert_eq!(Done.tone(), Tone::Done);
    assert_eq!(Failed.tone(), Tone::Failed);
}

/// The four states that a download is in for what is around it.
fn waiting_for() -> [JobView; 4] {
    let of = |state, learn: fn(&mut JobDetails)| {
        let mut job = job(state);
        (job.downloaded, job.total) = (250, Some(1000));
        learn(&mut job.details);
        job
    };
    [
        of(JobState::Queued, |details| details.scheduled = true),
        of(failed(), |details| {
            details.failure = Some(FailureKind::NeedsFfmpeg);
        }),
        of(failed(), |details| {
            details.failure = Some(FailureKind::Network);
            details.waits_for_network = true;
        }),
        of(failed(), |details| {
            details.failure = Some(FailureKind::Disk);
            details.facts.disk = Some(DiskProblem::Full { room: None });
        }),
    ]
}

#[test]
fn what_a_download_waits_for_has_its_word_and_keeps_what_is_on_disk() {
    use State::{DiskFull, NeedsFfmpeg, NoNetwork, Scheduled};
    let attention = (Filter::NeedsAttention, "mark-warning", Tone::Warning);
    let table = [
        (
            Scheduled,
            "Scheduled",
            (Filter::Paused, "mark-queued", Tone::Paused),
            Action::StartNow,
        ),
        (NeedsFfmpeg, "Needs ffmpeg", attention, Action::Settings),
        (NoNetwork, "No network", attention, Action::Retry),
        (DiskFull, "Disk full", attention, Action::Retry),
    ];
    for (job, (state, word, look, action)) in waiting_for().into_iter().zip(table) {
        let mut row = Row::new(job);
        assert_eq!((row.state(), row.state().word()), (state, word));
        let filter = Filter::of(state);
        assert_eq!((filter, state.mark(), state.tone()), look, "{word}");
        assert_eq!(row.action(), Some(action), "{word}");
        // The buttons of a row at rest, or one that is always there.
        assert_eq!(row.is_more_last(), state == Scheduled, "{word}");
        assert!(matches!(row.bar(), Bar::Range { moving: false, .. }));
        assert_eq!(row.progress_text().0.as_deref(), Some("25%"), "{word}");
        assert_eq!(row.rate_text(Day::today()), (None, None), "{word}");
        row.job.downloaded = 0;
        assert_eq!(row.bar(), Bar::Empty, "{word}");
    }
}

#[test]
fn a_scheduled_download_says_when_it_starts() {
    let [mut job, ..] = waiting_for();
    job.url = "https://example.com/film.mp4".to_owned();
    // Nobody knows when: the table has no time.
    assert_eq!(Row::new(job.clone()).facts(), ["example.com"]);
    let soon = now() + 3_600_000;
    job.details.starts_at = Some(soon);
    let time = format::starts(soon, now()).unwrap();
    let facts = Row::new(job).facts();
    assert_eq!(facts, [format!("starts {time}"), "example.com".to_owned()]);
}

#[test]
fn a_download_that_waits_for_the_network_has_not_failed_for_good() {
    let [scheduled, joins, offline, full] = waiting_for();
    let mut list = Downloads::default();
    list.reset(vec![scheduled.clone()]);
    // The log has a line for the others, once each.
    for job in [&joins, &full] {
        assert!(list.newly_failed(&CoreEvent::Added(job.clone())).is_some());
    }
    let event = CoreEvent::Added(offline.clone());
    assert_eq!(list.newly_failed(&event), None);
    list.apply(event);
    assert_eq!(list.counts().failed, 0);
    // The server is there again, and says no.
    let mut gone = offline;
    gone.details.waits_for_network = false;
    let event = CoreEvent::Changed(gone);
    assert!(list.newly_failed(&event).is_some());
    list.apply(event.clone());
    assert_eq!(list.newly_failed(&event), None);
    assert_eq!(list.counts().failed, 1);
}

#[test]
fn what_waits_for_the_network_is_paused_with_others_and_retried_alone() {
    let [scheduled, joins, offline, full] = waiting_for();
    let running = job(JobState::Downloading);
    let [plan, join, net, disk, run] =
        [&scheduled, &joins, &offline, &full, &running].map(|job| job.id);
    let mut list = Downloads::default();
    list.reset(vec![scheduled, joins, offline.clone(), full, running]);
    assert!(list.pausable(&[net]).is_empty());
    assert!(matches!(list.toggle(&[net]), Some(Toggle::Resume(ids)) if ids == [net]));
    let mut both = list.pausable(&[net, run]);
    both.sort_unstable();
    let mut wanted = [net, run];
    wanted.sort_unstable();
    assert_eq!(both, wanted);
    // The other two stand still as it is.
    assert_eq!(list.pausable(&[join, disk, run]), [run]);
    for id in [join, net, disk] {
        assert_eq!(list.failed(&[id]), [id]);
    }
    assert_eq!(list.queued(&[plan, join, net, disk]), [plan]);
    // It alone is a reason for "Pause all": it would go on by itself.
    list.reset(vec![offline]);
    assert!(list.any_can_pause());
}

#[test]
fn counts_agree_with_the_filters() {
    let mut list = Downloads::default();
    assert_eq!(list.counts(), Counts::default());
    let mut jobs: Vec<JobView> = every_state().into_iter().map(job).collect();
    jobs.push(job(JobState::Completed));
    jobs.push(job(failed()));
    jobs.push(job(failed()));
    list.reset(jobs);
    let counts = list.counts();
    assert_eq!(
        counts,
        Counts {
            all: 10,
            active: 4,
            paused: 1,
            done: 2,
            attention: 3,
            failed: 3,
            // Nobody knows a category yet.
            categories: Vec::new(),
            other: 10,
            torrents: 0,
        }
    );
    for filter in Filter::EVERY {
        assert_eq!(counts.of(filter), list.visible(filter).len(), "{filter:?}");
    }
}

/// A download the core has in this category.
fn sorted(name: &str, category: Option<&str>) -> JobView {
    let mut job = job(JobState::Queued);
    job.name = name.to_owned();
    job.details.category = category.map(str::to_owned);
    job
}

/// A torrent, which the core puts in a category as well, and a magnet link of
/// which nothing else is known.
fn two_torrents() -> [JobView; 2] {
    let mut known = sorted("film.mkv", Some("Video"));
    known.details.torrent = Some(TorrentFacts::default());
    let mut magnet = sorted("magnet", None);
    magnet.url = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a".to_owned();
    [known, magnet]
}

fn labels(list: &Downloads) -> Vec<&str> {
    let items = list.nav().into_iter();
    items.map(|item| list.nav_label(item)).collect()
}

#[test]
fn the_categories_stand_under_the_filters_in_the_order_of_the_settings() {
    let mut list = Downloads::default();
    let filters = Filter::EVERY.map(Filter::label);
    // Before the core has said what there is.
    assert_eq!(labels(&list), filters);

    let mut all = standard();
    all.swap(0, 1);
    all.push(Category {
        name: "Letters".to_owned(),
        ..Category::default()
    });
    list.set_categories(&all);
    let (above, below) = filters.split_at(filters.len());
    assert!(below.is_empty());
    let shown = labels(&list);
    assert_eq!(&shown[..above.len()], above);
    assert_eq!(
        &shown[above.len()..],
        [
            "Audio",
            "Video",
            "Images",
            "Archives",
            "Documents",
            "Programs",
            "Letters",
            "Other",
            "Torrents"
        ]
    );

    list.set_categories(&[]);
    assert_eq!(&labels(&list)[filters.len()..], ["Other", "Torrents"]);
}

#[test]
fn every_download_is_in_exactly_one_item_below_the_filters() {
    let mut list = Downloads::default();
    list.set_categories(&standard());
    let [known, magnet] = two_torrents();
    let jobs = vec![
        sorted("a.mp4", Some("Video")),
        sorted("b.zip", Some("Archives")),
        sorted("c.xyz", None),
        // The core is a moment behind the settings.
        sorted("d.abc", Some("Gone")),
        known,
        magnet,
    ];
    let ids: Vec<_> = jobs.iter().map(|job| job.id).collect();
    list.reset(jobs);
    let counts = list.counts();
    for (item, wanted) in [
        (NavItem::Category(0), &ids[0..1]),
        (NavItem::Category(1), &[]),
        (NavItem::Category(3), &ids[1..2]),
        (NavItem::Other, &ids[2..4]),
        (NavItem::Torrents, &ids[4..6]),
    ] {
        let mut order = list.order(item);
        order.reverse();
        assert_eq!(order, wanted, "{item:?}");
        assert_eq!(counts.of(item), wanted.len(), "{item:?}");
        let area = match wanted {
            [] => Area::EmptyFilter("Nothing here yet."),
            _ => Area::Rows,
        };
        assert_eq!(list.area(item), area, "{item:?}");
    }
    let items = list.nav().into_iter().skip(Filter::EVERY.len());
    assert_eq!(items.map(|item| counts.of(item)).sum::<usize>(), ids.len());
    assert_eq!(counts.all, ids.len());

    // One that leaves the list leaves both.
    list.apply(CoreEvent::Removed(ids[0]));
    let counts = list.counts();
    assert_eq!((counts.of(NavItem::Category(0)), counts.all), (0, 5));
}

#[test]
fn an_item_is_followed_through_a_change_of_the_categories() {
    let mut list = Downloads::default();
    assert_eq!(list.set_categories(&standard()), Some(Vec::new()));
    assert_eq!(list.set_categories(&standard()), None);
    list.reset(vec![sorted("a.mp4", Some("Video"))]);
    let video = NavItem::Category(0);

    // To the end.
    let mut all = standard();
    all.rotate_left(1);
    let places = list.set_categories(&all).unwrap();
    let video = video.moved(&places).unwrap();
    assert_eq!(video, NavItem::Category(5));
    assert_eq!(
        (list.nav_label(video), list.counts().of(video)),
        ("Video", 1)
    );

    // Under another name, and its downloads with it before the core says so.
    all[5].name = "Films".to_owned();
    let places = list.set_categories(&all).unwrap();
    assert_eq!(video.moved(&places), Some(video));
    assert_eq!(
        (list.nav_label(video), list.counts().of(video)),
        ("Films", 1)
    );

    // One that stands over it is gone, and it moves up.
    all.remove(2);
    let places = list.set_categories(&all).unwrap();
    assert_eq!(NavItem::Category(2).moved(&places), None);
    let video = video.moved(&places).unwrap();
    assert_eq!(video, NavItem::Category(4));

    // It is gone itself. The items that are always there stay.
    all.pop();
    let places = list.set_categories(&all).unwrap();
    assert_eq!(video.moved(&places), None);
    for item in [Filter::Done.into(), NavItem::Other, NavItem::Torrents] {
        assert_eq!(item.moved(&places), Some(item));
    }
    assert_eq!(list.counts().of(NavItem::Other), 1);

    // Another kind in the place of one is not that one with a new name.
    let last = all.len() - 1;
    all[last] = Category {
        name: "Letters".to_owned(),
        ..Category::default()
    };
    let places = list.set_categories(&all).unwrap();
    assert_eq!(NavItem::Category(last).moved(&places), None);
}

fn row(state: JobState, downloaded: u64, total: Option<u64>) -> Row {
    Row::new(JobView {
        downloaded,
        total,
        ..job(state)
    })
}

const MB: u64 = 1024 * 1024;

/// Ranges of a file by their first byte and the first that is missing.
fn on_disk(ranges: &[(u64, u64)], is_writing: bool) -> Arc<[JobRange]> {
    let range = |&(start, end): &(u64, u64)| JobRange {
        start,
        end,
        is_writing,
    };
    ranges.iter().map(range).collect()
}

#[test]
fn a_transfer_of_which_only_a_figure_is_known_draws_one_range() {
    let bar = |connections| {
        let mut row = row(JobState::Downloading, 250, Some(1000));
        row.connections = connections;
        row.bar()
    };
    let range = |head| Bar::Range {
        fraction: 0.25,
        moving: true,
        head,
    };
    assert_eq!(bar(1), range(true));
    // Nobody writes before the server has answered.
    assert_eq!(bar(0), range(false));
}

#[test]
fn the_bar_has_the_ranges_the_core_tells() {
    let told = |downloaded, connections, ranges| JobProgress {
        id: JobId::new(),
        downloaded,
        total: Some(1000),
        speed: 0,
        connections,
        eta_secs: None,
        ranges,
    };
    let running = job(JobState::Downloading);
    let mut d = Downloads::default();
    d.reset(vec![running.clone()]);
    let mut hear = |progress| {
        let id = running.id;
        d.apply(CoreEvent::Progress(vec![JobProgress { id, ..progress }]));
        d.rows()[0].bar()
    };
    let bar = |ranges, moving| Bar::Ranges {
        ranges,
        total: 1000,
        moving,
    };
    let some = on_disk(&[(0, 100), (500, 650)], true);
    assert_eq!(
        hear(told(250, 2, Some(some.clone()))),
        bar(some.clone(), true)
    );
    // It goes on, and the server is still to answer: what was on disk is.
    assert_eq!(hear(told(0, 0, None)), bar(some.clone(), true));
    assert_eq!(d.rows()[0].job.downloaded, 250);

    // At rest it is what the core has saved.
    let saved = on_disk(&[(0, 100), (500, 640)], false);
    let mut paused = running.clone();
    (paused.state, paused.downloaded) = (JobState::Paused, 240);
    (paused.total, paused.details.ranges) = (Some(1000), Some(saved.clone()));
    d.apply(CoreEvent::Changed(paused.clone()));
    assert_eq!(d.rows()[0].bar(), bar(saved.clone(), false));

    // While it runs, what was saved lags what was told.
    for (at, shown) in [(200, &some), (400, &saved)] {
        let mut d = Downloads::default();
        d.reset(vec![running.clone()]);
        let id = running.id;
        let progress = told(250, 2, Some(some.clone()));
        d.apply(CoreEvent::Progress(vec![JobProgress { id, ..progress }]));
        let mut changed = paused.clone();
        (changed.state, changed.downloaded) = (JobState::Downloading, at);
        d.apply(CoreEvent::Changed(changed));
        assert_eq!(d.rows()[0].bar(), bar(shown.clone(), true), "{at}");
    }

    // A list that says nothing of what is on disk is no list.
    paused.details.ranges = Some(on_disk(&[], false));
    d.apply(CoreEvent::Changed(paused));
    let one = Bar::Range {
        fraction: 0.24,
        moving: false,
        head: false,
    };
    assert_eq!(d.rows()[0].bar(), one);
}

/// The log of the only download, with a mark at what is an error.
fn log_of(d: &Downloads) -> Vec<String> {
    let lines = d.rows()[0].history.log();
    let text = |line: &crate::details::LogLine| match line.is_error {
        true => format!("! {}", line.text),
        false => line.text.to_string(),
    };
    lines.map(text).collect()
}

#[test]
fn the_log_says_what_happened_while_the_window_was_there() {
    let mut d = Downloads::default();
    d.reset(Vec::new());
    let mut job = job(JobState::Queued);
    job.url = "https://bob:hunter2@files.test/b.zip?token=tok3n".to_owned();
    job.downloaded = 0;
    d.apply(CoreEvent::Added(job.clone()));
    let mut change = |state, downloaded| {
        job.state = state;
        (job.downloaded, job.total) = (downloaded, Some(1000));
        d.apply(CoreEvent::Changed(job.clone()));
        log_of(&d).last().cloned().unwrap()
    };
    assert_eq!(change(JobState::Probing, 0), "Finding media.");
    assert_eq!(change(JobState::Downloading, 0), "Downloading.");
    // It is the same state: nothing happened.
    assert_eq!(change(JobState::Downloading, 400), "Downloading.");
    let paused = "Paused. 400 B of 1000 B on disk.";
    assert_eq!(change(JobState::Paused, 400), paused);
    let reason = "GET https://bob:hunter2@files.test/b.zip?token=tok3n: 403".to_owned();
    let failed = JobState::Failed { reason };
    let why = "! Failed: GET https://files.test/b.zip: 403";
    assert_eq!(change(failed, 400), why);
    let begins = ["Added https://files.test/b.zip", "Queued."];
    assert_eq!(log_of(&d)[..2], begins);
    assert_eq!(log_of(&d).len(), 6);

    // The window was too far behind, and reads the list again.
    let log = log_of(&d);
    d.reset(vec![job.clone()]);
    assert_eq!(log_of(&d), log);
    job.state = JobState::Queued;
    d.reset(vec![job.clone()]);
    assert_eq!(log_of(&d).len(), log.len() + 1);
    // What was removed and added again is another download.
    d.apply(CoreEvent::Removed(job.id));
    d.apply(CoreEvent::Added(job));
    assert_eq!(log_of(&d), begins);
}

#[test]
fn the_log_of_an_earlier_failure_says_why() {
    let mut d = Downloads::default();
    d.reset(vec![job(failed())]);
    let lines: Vec<_> = d.rows()[0].history.log().collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].is_error && lines[0].at.is_none());
    assert!(lines[0].text.starts_with("Failed: "), "{}", lines[0].text);
    // Of any other nothing is known.
    d = Downloads::default();
    d.reset(vec![job(JobState::Paused)]);
    assert_eq!(d.rows()[0].history.log().count(), 0);
}

#[test]
fn the_seconds_are_noted_of_what_transfers_and_go_with_the_row() {
    let (running, paused) = (job(JobState::Downloading), job(JobState::Paused));
    let mut d = Downloads::default();
    d.reset(vec![running.clone(), paused]);
    d.apply(progress(running.id, 600));
    d.second(Instant::now(), 5000);
    let samples = |d: &Downloads, ix: usize| d.rows()[ix].history.speeds().samples().len();
    assert_eq!((samples(&d, 0), samples(&d, 1)), (1, 0));
    assert_eq!(d.rows()[0].history.speeds().samples()[0].down, 300);
    d.apply(CoreEvent::Removed(running.id));
    d.apply(CoreEvent::Added(running));
    assert_eq!(samples(&d, 1), 0);
}

#[test]
fn work_without_a_number_is_indeterminate() {
    assert_eq!(row(JobState::Probing, 0, None).bar(), Bar::Indeterminate);
    assert_eq!(
        row(JobState::Downloading, 4096, None).bar(),
        Bar::Indeterminate
    );
}

#[test]
fn a_resting_bar_has_no_head() {
    for state in [JobState::Paused, JobState::Queued] {
        assert_eq!(
            row(state.clone(), 340, Some(1000)).bar(),
            Bar::Range {
                fraction: 0.34,
                moving: false,
                head: false
            },
            "{state:?}"
        );
        // Nothing on disk yet: the track alone.
        assert_eq!(row(state.clone(), 0, Some(1000)).bar(), Bar::Empty);
        assert_eq!(row(state, 0, None).bar(), Bar::Empty);
    }
}

#[test]
fn finishing_is_full_and_records_have_no_bar() {
    assert_eq!(
        row(JobState::Finalizing, 990, Some(1000)).bar(),
        Bar::Range {
            fraction: 1.0,
            moving: true,
            head: false
        }
    );
    assert_eq!(row(JobState::Completed, 1000, Some(1000)).bar(), Bar::None);
    assert_eq!(row(failed(), 10, Some(1000)).bar(), Bar::None);
}

fn changed(job: &JobView, state: JobState) -> CoreEvent {
    CoreEvent::Changed(JobView {
        state,
        downloaded: 1000,
        ..job.clone()
    })
}

#[test]
fn a_download_that_completes_shows_the_completion_step_once() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    let done = changed(&j, JobState::Completed);
    assert_eq!(list.newly_done(&done), Some(j.id));
    list.apply(done.clone());
    assert_eq!(list.rows()[0].bar(), Bar::Completed);
    // The same news again neither restarts the step nor ends it.
    assert_eq!(list.newly_done(&done), None);
    list.apply(done.clone());
    assert_eq!(list.rows()[0].bar(), Bar::Completed);
    // The view ends it after the hold and the fade: a record has no bar.
    assert!(list.end_completion(j.id));
    assert_eq!(list.rows()[0].bar(), Bar::None);
    assert!(!list.end_completion(j.id));
    list.apply(done);
    assert_eq!(list.rows()[0].bar(), Bar::None);
}

#[test]
fn finishing_then_done_completes_too() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    let finishing = changed(&j, JobState::Finalizing);
    assert_eq!(list.newly_done(&finishing), None);
    list.apply(finishing);
    assert!(!list.rows()[0].completing);
    let done = changed(&j, JobState::Completed);
    assert_eq!(list.newly_done(&done), Some(j.id));
    list.apply(done);
    assert_eq!(list.rows()[0].bar(), Bar::Completed);
}

#[test]
fn a_download_found_done_is_a_record_from_the_start() {
    let mut list = Downloads::default();
    let j = job(JobState::Completed);
    list.reset(vec![j.clone()]);
    assert_eq!(list.rows()[0].bar(), Bar::None);
    assert_eq!(list.newly_done(&changed(&j, JobState::Completed)), None);
    // Nor does one the window first hears of when it is already done.
    let other = job(JobState::Completed);
    assert_eq!(list.newly_done(&CoreEvent::Added(other.clone())), None);
    list.apply(CoreEvent::Added(other));
    assert_eq!(list.rows()[1].bar(), Bar::None);
    // A download the list does not hold completes nothing.
    let unknown = job(JobState::Downloading);
    assert_eq!(
        list.newly_done(&changed(&unknown, JobState::Completed)),
        None
    );
    assert!(!list.end_completion(unknown.id));
}

#[test]
fn a_download_started_again_stops_completing() {
    let mut list = Downloads::default();
    let j = job(JobState::Downloading);
    list.reset(vec![j.clone()]);
    list.apply(changed(&j, JobState::Completed));
    list.apply(changed(&j, JobState::Queued));
    assert!(!list.rows()[0].completing);
    assert_ne!(list.rows()[0].bar(), Bar::Completed);
}

#[test]
fn connections_are_a_fact_only_above_one() {
    let mut r = row(JobState::Downloading, 250, Some(1000));
    assert_eq!(r.facts(), ["example.com"]);
    r.connections = 1;
    assert_eq!(r.facts(), ["example.com"]);
    r.connections = 8;
    assert_eq!(r.facts(), ["example.com", "8 connections"]);
    // Only while transferring, and only with a size to split.
    r.job.total = None;
    assert_eq!(r.facts(), ["example.com"]);
    r.job.total = Some(1000);
    r.job.state = JobState::Paused;
    assert_eq!(r.facts(), ["example.com"]);
}

#[test]
fn a_queued_row_says_its_place_in_the_queue_first() {
    let mut r = row(JobState::Queued, 0, None);
    r.job.details.queue_position = Some(2);
    // The format waits until there is a transfer it says something about.
    r.job.details.format = Some("1080p mp4".to_owned());
    assert_eq!(r.facts(), ["2nd in queue", "example.com"]);
    r.job.details.queue_position = Some(1);
    assert_eq!(r.facts(), ["1st in queue", "example.com"]);
    // The place is only told while there is one.
    for state in every_state() {
        if state != JobState::Queued {
            r.job.state = state;
            assert!(!r.facts().iter().any(|fact| fact.contains("queue")));
        }
    }
}

#[test]
fn a_media_row_names_the_chosen_format() {
    let mut r = row(JobState::Downloading, 250, Some(1000));
    r.connections = 8;
    r.job.details.format = Some("1080p mp4".to_owned());
    assert_eq!(r.facts(), ["example.com", "1080p MP4", "8 connections"]);
    r.job.total = None;
    assert_eq!(r.facts(), ["example.com"]);
    r.job.state = JobState::Paused;
    assert_eq!(r.facts(), ["example.com"]);
    r.job.state = JobState::Completed;
    assert_eq!(r.facts(), ["example.com", "1080p MP4"]);
    r.job.details.format = Some("audio m4a".to_owned());
    assert_eq!(r.facts(), ["example.com", "audio M4A"]);
    // A plain file has none.
    r.job.details.format = None;
    assert_eq!(r.facts(), ["example.com"]);
}

#[test]
fn the_host_is_the_one_the_core_names() {
    let mut r = row(JobState::Paused, 0, None);
    r.job.details.host = Some("media.example.org".to_owned());
    assert_eq!(r.facts(), ["media.example.org"]);
    r.job.state = failed();
    r.job.details.failure = Some(FailureKind::RateLimited);
    let message = r.failure_message(&only("Downloads")).unwrap();
    assert!(message.contains("media.example.org"), "{message}");
}

#[test]
fn the_source_host_is_a_fact_of_the_states_that_name_it() {
    for state in [
        JobState::Queued,
        JobState::Probing,
        JobState::Downloading,
        JobState::Paused,
        JobState::Completed,
    ] {
        let mut r = row(state.clone(), 0, None);
        r.job.url = "https://www.media.example.org:8080/v/1?t=2".to_owned();
        assert_eq!(r.facts(), ["media.example.org"], "{state:?}");
        // A link without a host leaves the fact out.
        r.job.url = "magnet:?xt=urn:btih:abc".to_owned();
        assert!(r.facts().is_empty(), "{state:?}");
    }
    assert!(row(JobState::Finalizing, 0, None).facts().is_empty());
}

#[test]
fn a_failed_row_says_the_message_and_keeps_the_detail_apart() {
    let r = row(failed(), 10, Some(1000));
    assert!(r.facts().is_empty());
    assert_eq!(
        r.failure_message(&only("~")).as_deref(),
        Some(failures::UNKNOWN)
    );
    assert_eq!(r.failure_detail(), Some("the server said no"));
    let paused = row(JobState::Paused, 0, None);
    assert_eq!(paused.failure_detail(), None);
    assert_eq!(paused.failure_message(&only("~")), None);
    // With a kind the message is about it, and names the link's host.
    let mut r = row(failed(), 10, Some(1000));
    r.job.url = "https://bob:hunter2@www.example.com/f?token=tok3n".to_owned();
    r.job.details.failure = Some(FailureKind::Network);
    assert_eq!(
        r.failure_message(&only("~")).as_deref(),
        Some("Can’t reach example.com. Check the connection, then retry.")
    );
}

#[test]
fn every_byte_in_is_99_percent_until_the_download_finishes() {
    let text = |state| row(state, 86 * MB, Some(86 * MB)).progress_text();
    let some = |s: &str| Some(s.to_owned());
    // All bytes have arrived and the file is not closed or moved yet.
    assert_eq!(
        text(JobState::Downloading),
        (some("99%"), some("86.0 MB of 86.0 MB"))
    );
    assert_eq!(
        text(JobState::Paused),
        (some("99%"), some("86.0 MB of 86.0 MB"))
    );
    assert_eq!(
        text(JobState::Queued),
        (some("99%"), some("86.0 MB of 86.0 MB"))
    );
    // The core says it is finishing: now it is 100%.
    assert_eq!(text(JobState::Finalizing), (some("100%"), some("86.0 MB")));
    // An empty file is the same.
    assert_eq!(
        row(JobState::Downloading, 0, Some(0)).progress_text().0,
        some("99%")
    );
}

#[test]
fn progress_text_follows_the_state() {
    let text = |state, done, total| row(state, done, total).progress_text();
    let some = |s: &str| Some(s.to_owned());
    assert_eq!(
        text(JobState::Downloading, 584 * MB, Some(1454 * MB)),
        (some("40%"), some("584 MB of 1.42 GB"))
    );
    assert_eq!(
        text(JobState::Paused, 412 * MB, Some(1239 * MB)),
        (some("33%"), some("412 MB of 1.21 GB"))
    );
    assert_eq!(
        text(JobState::Queued, 0, Some(10 * MB)),
        (some("0%"), some("0 B of 10.0 MB"))
    );
    // Size unknown: the bytes so far.
    for state in [JobState::Downloading, JobState::Paused, JobState::Queued] {
        assert_eq!(text(state, 3 * MB, None), (None, some("3.00 MB")));
    }
    assert_eq!(
        text(JobState::Finalizing, MB, None),
        (None, some("1.00 MB"))
    );
    assert_eq!(text(JobState::Completed, MB, None), (None, some("1.00 MB")));
    // Nothing yet of an unknown size: never an empty line under a bar.
    assert_eq!(text(JobState::Queued, 0, None), (some("0%"), None));
    assert_eq!(text(JobState::Paused, 0, None), (some("0%"), None));
    assert_eq!(text(JobState::Downloading, 0, None), (None, some("0 B")));
    assert_eq!(
        text(JobState::Finalizing, 86 * MB, Some(86 * MB)),
        (some("100%"), some("86.0 MB"))
    );
    // A record shows its size and nothing else.
    assert_eq!(
        text(JobState::Completed, 212 * MB, Some(212 * MB)),
        (None, some("212 MB"))
    );
    assert_eq!(text(JobState::Probing, 0, None), (None, None));
    assert_eq!(text(failed(), 5 * MB, Some(9 * MB)), (None, None));
}

#[test]
fn only_a_transfer_has_a_rate() {
    let today = Day::today();
    let mut r = row(JobState::Downloading, 250, Some(1000));
    // The speed is always written, so the column does not blink.
    assert_eq!(r.rate_text(today), (Some("0 B/s".to_owned()), None));
    r.speed = 3 * MB;
    r.eta = Some(292);
    assert_eq!(
        r.rate_text(today),
        (Some("3.00 MB/s".to_owned()), Some("4m 52s left".to_owned()))
    );
    for state in every_state() {
        if state != JobState::Downloading {
            r.job.state = state;
            assert_eq!(r.rate_text(today), (None, None));
        }
    }
}

#[test]
fn a_done_row_says_when_it_finished() {
    let today = Day::today();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = i64::try_from(now.as_millis()).unwrap();
    let mut r = row(JobState::Completed, 1000, Some(1000));
    r.job.details.completed_at = Some(now);
    let (speed, time) = r.rate_text(today);
    assert_eq!(speed, None);
    let time = time.unwrap();
    assert_eq!(Some(&time), format::when(now, today.unwrap()).as_ref());
    // Long ago it is a date.
    r.job.details.completed_at = Some(1_765_540_800_000);
    let time = r.rate_text(today).1.unwrap();
    assert!(time.ends_with(" Dec 2025"), "{time}");

    // Nothing is made up: no time, or no calendar to tell it by.
    assert_eq!(r.rate_text(None), (None, None));
    r.job.details.completed_at = None;
    assert_eq!(r.rate_text(today), (None, None));
    // A time left over from before says nothing of another state.
    r.job.details.completed_at = Some(now);
    for state in every_state() {
        if state != JobState::Completed {
            r.job.state = state;
            assert_ne!(r.rate_text(today).1.as_deref(), Some(time.as_str()));
        }
    }
}

#[test]
fn the_first_action_fits_the_state() {
    let action = |state| row(state, 0, None).action();
    assert_eq!(action(JobState::Queued), Some(Action::StartNow));
    assert_eq!(action(JobState::Probing), Some(Action::Cancel));
    assert_eq!(action(JobState::Downloading), Some(Action::Pause));
    assert_eq!(action(JobState::Paused), Some(Action::Resume));
    assert_eq!(action(JobState::Finalizing), None);
    assert_eq!(action(JobState::Completed), Some(Action::Reveal));
    assert_eq!(action(failed()), Some(Action::Retry));
}

#[test]
fn finding_media_offers_pause_as_soon_as_there_is_data_on_disk() {
    let action = |downloaded| row(JobState::Probing, downloaded, None).action();
    assert_eq!(action(0), Some(Action::Cancel));
    assert_eq!(action(1), Some(Action::Pause));
    assert_eq!(action(12_000_000), Some(Action::Pause));
}

#[test]
fn a_retried_download_with_data_on_disk_is_paused_and_never_cancelled() {
    let mut list = Downloads::default();
    let failed = job(failed());
    let id = failed.id;
    list.reset(vec![failed.clone()]);
    let mut change = |state| {
        let job = JobView {
            state,
            ..failed.clone()
        };
        list.apply(CoreEvent::Changed(job));
        let row = list.get(id).expect("the row");
        row.action()
    };
    // The button before Pause takes nothing away, and Pause keeps its
    // place from then on: a press meant for it never lands on Cancel.
    assert_eq!(change(JobState::Queued), Some(Action::StartNow));
    for state in [JobState::Probing, JobState::Downloading] {
        assert_eq!(change(state.clone()), Some(Action::Pause), "{state:?}");
    }
    // It fails again: what is on disk is still there to go on from.
    assert_eq!(change(failed.state.clone()), Some(Action::Retry));
}

#[test]
fn only_the_search_for_media_offers_cancel() {
    for state in every_state() {
        for done in [0, 250] {
            let row = row(state.clone(), done, Some(1000));
            let is_cancel = state == JobState::Probing && done == 0;
            assert_eq!(row.has_cancel(), is_cancel, "{state:?} with {done}");
        }
    }
}

#[test]
fn a_row_knows_when_it_changed_and_when_remove_changed_its_place() {
    let mut list = Downloads::default();
    let download = job(failed());
    list.reset(vec![download.clone()]);
    let row = &list.rows()[0];
    assert_eq!((row.changed, row.remove_moved), (None, None));
    let mut change = |state| {
        let before = Instant::now();
        list.apply(changed(&download, state));
        let row = &list.rows()[0];
        let is_new = |at: Option<Instant>| at.is_some_and(|at| at >= before);
        (is_new(row.changed), is_new(row.remove_moved))
    };
    // Tried again: Remove goes to the end, where Retry was, and stays.
    assert_eq!(change(JobState::Queued), (true, true));
    assert_eq!(change(JobState::Probing), (true, false));
    assert_eq!(change(JobState::Downloading), (true, false));
    assert_eq!(change(JobState::Downloading), (false, false));
    // A failure brings Retry back.
    assert_eq!(change(failed()), (true, true));
    assert_eq!(change(failed()), (false, false));
}

#[test]
fn a_row_that_gets_another_place_knows_when() {
    let start = Instant::now();
    let mut list = Downloads::default();
    let jobs = [(); 4].map(|()| job(JobState::Downloading));
    // Listed newest first.
    let [d, c, b, a] = jobs.each_ref().map(|job| job.id);
    list.reset(jobs.to_vec());
    let mut moved = |before: &[JobId], after: &[JobId]| {
        for row in &mut list.rows {
            row.remove_moved = None;
        }
        list.note_moved(before, after, start);
        [a, b, c, d].map(|id| list.get(id).expect("the row").remove_moved == Some(start))
    };
    // The second leaves: those below it move up.
    assert_eq!(moved(&[a, b, c, d], &[a, c, d]), [false, false, true, true]);
    // A new one on top moves all, and is new under the pointer itself.
    assert_eq!(moved(&[b, c, d], &[a, b, c, d]), [true; 4]);
    // The last leaves, or nothing does.
    assert_eq!(moved(&[a, b, c, d], &[a, b, c]), [false; 4]);
    assert_eq!(moved(&[a, b, c, d], &[a, b, c, d]), [false; 4]);
}

#[test]
fn bytes_left_counts_what_is_under_way() {
    let mut list = Downloads::default();
    assert_eq!(list.bytes_left(), 0);
    list.reset(vec![
        // 750 to come.
        job(JobState::Downloading),
        // Waiting for a slot: 750 more.
        job(JobState::Queued),
        // Not coming until someone acts.
        job(JobState::Paused),
        job(failed()),
        job(JobState::Completed),
        // Size unknown.
        JobView {
            total: None,
            ..job(JobState::Downloading)
        },
        // More arrived than was announced: nothing is left, not less.
        JobView {
            downloaded: 2000,
            ..job(JobState::Downloading)
        },
    ]);
    assert_eq!(list.bytes_left(), 1500);
}

#[test]
fn pause_all_and_resume_all_know_when_they_would_do_nothing() {
    let mut list = Downloads::default();
    assert!(!list.any_can_pause() && !list.any_can_resume());
    list.reset(vec![job(JobState::Completed), job(failed())]);
    assert!(!list.any_can_pause() && !list.any_can_resume());
    list.reset(vec![job(JobState::Queued)]);
    assert!(list.any_can_pause() && !list.any_can_resume());
    list.reset(vec![job(JobState::Paused)]);
    assert!(!list.any_can_pause() && list.any_can_resume());
}

/// Two links that were added in the same moment, and one before them.
#[test]
fn the_items_of_a_list_take_the_place_of_its_link() {
    let at = |created_at| JobView {
        created_at,
        ..job(JobState::Queued)
    };
    let item = |link: &JobView, path: &[usize]| {
        let mut item = at(link.created_at);
        let mut place = allmedia_core::PlaylistPlace::default();
        (place.root, place.path) = (Some(link.id), path.to_vec());
        item.details.playlist = Some(place);
        item
    };
    let (old, first, second) = (at(1), at(7), at(7));
    let items = [&[0][..], &[1, 0], &[1, 1], &[2]].map(|path| item(&first, path));
    let mut list = Downloads::default();
    list.reset(vec![old.clone(), first.clone(), second.clone()]);
    // The core tells of a list in a list last.
    for item in [&items[0], &items[3], &items[1], &items[2]] {
        assert!(list.apply(CoreEvent::Added(item.clone())));
    }
    assert!(list.apply(CoreEvent::Removed(first.id)));
    let ids = |jobs: &[&JobView]| jobs.iter().map(|job| job.id).collect::<Vec<_>>();
    let rows: Vec<JobId> = list.rows().iter().map(|row| row.job.id).collect();
    let [a, b, c, d] = &items;
    assert_eq!(rows, ids(&[&old, a, b, c, d, &second]));
    // The next link is the newest.
    let next = at(7);
    list.apply(CoreEvent::Added(next.clone()));
    assert_eq!(list.order(Filter::All)[0], next.id);
}

#[test]
fn a_download_that_waits_for_its_quality_is_not_a_paused_one() {
    let mut list = Downloads::default();
    let (paused, waits) = (job(JobState::Paused), waiting());
    let (first, second) = (paused.id, waits.id);
    list.reset(vec![waits.clone()]);
    let counts = list.counts();
    assert_eq!((counts.active, counts.paused), (1, 0));
    assert_eq!(list.visible(Filter::Active), [0]);
    assert!(list.visible(Filter::Paused).is_empty());
    // Resuming says nothing about the quality: the core would refuse.
    assert!(!list.any_can_resume() && !list.any_can_pause());
    assert_eq!(list.toggle(&[second]), None);
    assert_eq!(list.bytes_left(), 0);
    list.reset(vec![paused, waits]);
    assert_eq!(list.resumable(&[first, second]), [first]);

    let mut row = list.get(second).unwrap().clone();
    assert_eq!(row.state().word(), "Choose quality");
    assert_eq!(
        (row.state().mark(), row.state().tone()),
        ("mark-queued", Tone::Queued)
    );
    assert_eq!(row.bar(), Bar::None);
    assert_eq!(row.progress_text(), (None, None));
    assert_eq!(row.rate_text(Day::today()), (None, None));
    assert_eq!(row.facts(), ["example.com"]);
    row.job.details.duration_ms = Some(768_000);
    assert_eq!(row.facts(), ["example.com", "12:48"]);
    // Its button stands at the end, as Retry does, and takes nothing away.
    assert_eq!(row.action(), Some(Action::Choose));
    assert!(!row.is_more_last() && !row.has_cancel());
    // Chosen: the mark of the choice may outlive the state.
    row.job.state = JobState::Queued;
    assert_eq!(row.state(), State::Queued);
}

#[test]
fn the_window_looks_first_into_what_began_to_wait_while_it_ran() {
    let mut list = Downloads::default();
    let [old, mut new] = [waiting(), waiting()];
    new.state = JobState::Probing;
    new.details.awaiting_choice = false;
    list.reset(vec![old.clone(), new.clone()]);
    // From an earlier run: that is for the user.
    assert!(list.waits(old.id) && list.unopened().is_empty());

    new.state = JobState::Paused;
    new.details.awaiting_choice = true;
    let waits = CoreEvent::Changed(new.clone());
    list.apply(waits.clone());
    assert_eq!(list.unopened(), [new.id]);
    let row = list.get(new.id).unwrap();
    assert_eq!(row.state(), State::FindingMedia);
    assert_eq!(row.action(), Some(Action::Cancel));
    // The core takes neither before it has its answer.
    assert_eq!(list.toggle(&[new.id]), None);
    assert_eq!(list.waiting(), [old.id]);

    // It stays so, whatever else is said of it.
    list.apply(waits.clone());
    list.reset(vec![old.clone(), new.clone()]);
    assert_eq!(list.unopened(), [new.id]);
    list.leave_to_user(new.id, true);
    assert!(list.waits(new.id) && !list.is_unopened(new.id));
    list.apply(waits);
    list.reset(vec![old.clone(), new.clone()]);
    assert_eq!(list.waiting(), [old.id, new.id]);

    // One that the window missed is news as well.
    let missed = waiting();
    list.reset(vec![old, new, missed.clone()]);
    assert_eq!(list.unopened(), [missed.id]);
}

#[test]
fn the_title_stands_for_a_name_until_there_is_a_file() {
    let mut list = Downloads::default();
    let mut page = waiting();
    page.name = "talk.html".to_owned();
    page.details.title = Some("A talk,\n  part 1.zip".to_owned());
    // As after a restart, when nobody has looked at the page yet.
    list.reset(vec![page.clone()]);
    let shown = |list: &Downloads| {
        let row = list.get(page.id).unwrap();
        (row.name().into_owned(), row.kind())
    };
    let title = "A talk, part 1.zip".to_owned();
    assert_eq!(shown(&list), (title.clone(), FileKind::Video));
    list.note_media(page.id, FileKind::Audio);
    assert_eq!(shown(&list), (title.clone(), FileKind::Audio));
    // Chosen, and not begun.
    let mut next = page.clone();
    next.state = JobState::Queued;
    next.details.awaiting_choice = false;
    list.apply(CoreEvent::Changed(next.clone()));
    assert_eq!(shown(&list), (title, FileKind::Audio));
    next.state = JobState::Downloading;
    next.name = "A talk, part 1.zip.mp4".to_owned();
    next.dest = Some(PathBuf::from("/downloads").join(&next.name));
    list.apply(CoreEvent::Changed(next.clone()));
    assert_eq!(shown(&list), (next.name, FileKind::Video));
}

#[test]
fn a_page_without_a_title_is_named_by_its_link() {
    let mut page = waiting();
    (page.name, page.url) = ("song.mp3".into(), "https://example.com/song.mp3".into());
    for title in [None, Some(" \n".to_owned())] {
        page.details.title = title;
        let row = Row::new(page.clone());
        assert_eq!(row.name(), "song.mp3");
        assert_eq!(row.kind(), FileKind::Audio);
    }
    // Some are called by their address, with all that is in it.
    page.details.title = Some("https://me:pw@example.com/a?key=1".to_owned());
    assert_eq!(Row::new(page).name(), "https://example.com/a");
}

/// The core calls a download by its title until it has a file, so the
/// type is in the link only.
#[test]
fn a_title_does_not_hide_that_the_link_is_of_a_song() {
    let mut page = waiting();
    page.url = "https://me:pw@example.com/song.mp3?key=1".into();
    for title in ["song", "A song.zip"] {
        page.name = title.to_owned();
        page.details.title = Some(title.to_owned());
        assert_eq!(Row::new(page.clone()).kind(), FileKind::Audio, "{title}");
    }
    // The end of a title says nothing, that of a chosen name does.
    page.url = "https://example.com/watch".into();
    page.name = "How to make an.mp3".to_owned();
    page.details.title = Some(page.name.clone());
    assert_eq!(Row::new(page.clone()).kind(), FileKind::Video);
    page.name = "mine.mp3".to_owned();
    assert_eq!(Row::new(page).kind(), FileKind::Audio);
}

#[test]
fn what_failed_in_the_window_alone_stays_so_until_it_is_tried_again() {
    let mut list = Downloads::default();
    let waits = waiting();
    let id = waits.id;
    list.reset(vec![waits.clone()]);
    let mut gone = waits.clone();
    gone.state = failed();
    gone.details.failure = Some(FailureKind::NotFound);
    list.apply(CoreEvent::Changed(gone.clone()));
    let is_stuck = |list: &Downloads| {
        let row = list.get(id).unwrap();
        assert_eq!(row.is_stuck(), row.state() == State::Failed);
        row.is_stuck()
    };
    assert!(is_stuck(&list));
    assert_eq!(list.counts().attention, 1);
    assert!(list.waiting().is_empty());
    assert_eq!(list.toggle(&[id]), Some(Toggle::Resume(vec![id])));

    // The core goes on saying that it waits.
    list.apply(CoreEvent::Changed(waits.clone()));
    assert!(is_stuck(&list));
    list.reset(vec![waits.clone()]);
    assert!(is_stuck(&list));
    let row = list.get(id).unwrap();
    assert_eq!(row.job.details.failure, Some(FailureKind::NotFound));

    let again = list.let_wait_again(id).unwrap();
    assert_eq!(again, waits);
    list.apply(CoreEvent::Changed(again));
    assert!(!is_stuck(&list) && list.is_unopened(id));
    assert_eq!(list.let_wait_again(id), None);

    // Whatever else the core says of it counts.
    list.apply(CoreEvent::Changed(gone));
    let mut queued = waits;
    queued.state = JobState::Queued;
    queued.details.awaiting_choice = false;
    list.apply(CoreEvent::Changed(queued));
    assert_eq!(list.get(id).unwrap().state(), State::Queued);
}

#[test]
fn those_that_wait_are_counted_from_the_oldest() {
    let mut list = Downloads::default();
    let jobs = [waiting(), job(JobState::Paused), waiting()];
    let ids = jobs.each_ref().map(|job| job.id);
    list.reset(jobs.to_vec());
    assert_eq!(list.waiting(), [ids[0], ids[2]]);
    // Whatever the order they are asked for in.
    assert_eq!(list.waiting_of(&[ids[2], ids[1], ids[0]]), [ids[0], ids[2]]);
    assert_eq!(list.waiting_of(&[ids[1]]), []);
    assert!(list.waits(ids[0]) && !list.waits(ids[1]) && !list.waits(JobId::new()));
}

#[test]
fn a_failure_is_reported_once_with_its_technical_text() {
    let mut list = Downloads::default();
    let mut download = job(JobState::Downloading);
    list.reset(vec![download.clone()]);
    assert_eq!(
        list.newly_failed(&CoreEvent::Changed(download.clone())),
        None
    );

    download.state = failed();
    let event = CoreEvent::Changed(download.clone());
    assert_eq!(
        list.newly_failed(&event),
        Some(("file.zip".into(), "the server said no"))
    );
    list.apply(event.clone());
    // The same failure again is not news.
    assert_eq!(list.newly_failed(&event), None);
    // A download that arrives failed is.
    let other = CoreEvent::Added(job(failed()));
    assert!(list.newly_failed(&other).is_some());
    assert_eq!(list.newly_failed(&CoreEvent::Removed(download.id)), None);
}

#[test]
fn every_filter_but_all_has_one_line_for_when_it_is_empty() {
    assert_eq!(Filter::All.empty_text(), None);
    for filter in &Filter::EVERY[1..] {
        let text = filter.empty_text().expect("a line");
        assert!(text.ends_with('.') && !text.contains('!'), "{text}");
    }
}

#[test]
fn columns_leave_whole_at_the_two_widths() {
    use crate::theme::{
        COL_ACTIONS_W, COL_RATE_W, NAME_MIN_W, SIDEBAR_W, SLOT, SP_12, SP_16, WINDOW_DEFAULT,
        WINDOW_MIN,
    };
    assert_eq!(
        Columns::for_width(WINDOW_DEFAULT.0 - SIDEBAR_W),
        Columns::Full
    );
    assert_eq!(Columns::for_width(728.), Columns::Full);
    assert_eq!(Columns::for_width(727.), Columns::NoActions);
    assert_eq!(Columns::for_width(648.), Columns::NoActions);
    assert_eq!(Columns::for_width(647.), Columns::Narrow);
    assert_eq!(
        Columns::for_width(WINDOW_MIN.0 - SIDEBAR_W),
        Columns::Narrow
    );
    assert!(Columns::Full.has_actions());
    assert!(!Columns::NoActions.has_actions() && !Columns::Narrow.has_actions());
    assert!(Columns::NoActions.shows_bytes() && !Columns::Narrow.shows_bytes());

    // At each width where a layout begins, and at the smallest window,
    // the name still has its least width.
    let fixed = |columns: Columns| {
        let actions = if columns.has_actions() {
            SP_16 + COL_ACTIONS_W
        } else {
            0.
        };
        SP_16
            + SLOT.0
            + SP_12
            + SP_16
            + columns.progress_width()
            + SP_16
            + COL_RATE_W
            + actions
            + SP_16
    };
    for width in [728., 648., WINDOW_MIN.0 - SIDEBAR_W] {
        let name = width - fixed(Columns::for_width(width));
        assert!(name >= NAME_MIN_W, "{width}: the name has {name}");
    }
}

#[test]
fn the_status_line_leaves_out_what_is_zero() {
    assert_eq!(status_text(0, 0, 0), "");
    assert_eq!(status_text(1, 0, 0), "1 item");
    assert_eq!(status_text(8, 0, 0), "8 items");
    assert_eq!(
        status_text(8, 0, 3 * 1024 * MB + 51 * MB),
        "8 items · 3.05 GB left"
    );
    assert_eq!(
        status_text(8, 1, 3 * 1024 * MB + 51 * MB),
        "8 items · 1 selected · 3.05 GB left"
    );
    assert_eq!(status_text(1204, 1204, 0), "1,204 items · 1,204 selected");
    assert_eq!(status_text(0, 0, 5 * MB), "5.00 MB left");
    assert_eq!(status_text(1204, 0, 0), "1,204 items");
}

#[test]
fn links_are_told_from_words() {
    assert!(looks_like_link("https://example.org/a.zip"));
    assert!(looks_like_link("  ftp://example.org/a.zip"));
    assert!(looks_like_link("magnet:?xt=urn:btih:abc"));
    assert!(looks_like_link(" MAGNET:?xt=urn:btih:abc"));
    assert!(looks_like_link("this one: magnet:?xt=urn:btih:abc"));
    assert!(!looks_like_link(""));
    assert!(!looks_like_link("example"));
    assert!(!looks_like_link("a video about magnets"));
}

#[test]
fn links_are_told_apart_by_the_space_between_them() {
    let one = "https://example.com/1.zip";
    for (text, links) in [
        (one, &[one][..]),
        ("  https://example.com/1.zip\n", &[one]),
        (
            "https://example.com/1.zip magnet:?xt=a\r\n\n\tnotalink",
            &[one, "magnet:?xt=a", "notalink"],
        ),
        ("See https://example.com/1.zip", &["See", one]),
        // A magnet link has no "://", and is one in capitals too.
        ("See magnet:?xt=a", &["See", "magnet:?xt=a"]),
        (
            "MAGNET:?xt=1\nMagnet:?xt=2",
            &["MAGNET:?xt=1", "Magnet:?xt=2"],
        ),
        // Nothing in it could be one, so nothing in it was meant as one.
        ("a video about magnets", &["a video about magnets"]),
        ("magnet: a film", &["magnet: a film"]),
        (" example ", &["example"]),
        (" \n", &[]),
    ] {
        assert_eq!(links_in(text), links, "{text:?}");
    }
}

#[test]
fn only_a_download_under_way_is_a_transfer() {
    let mut list = Downloads::default();
    assert!(!list.is_transferring());
    for state in every_state() {
        let transfers = state == JobState::Downloading;
        list.reset(vec![job(state)]);
        assert_eq!(list.is_transferring(), transfers);
    }
}

#[test]
fn the_speed_limit_follows_the_settings() {
    let mut list = Downloads::default();
    list.reset(Vec::new());
    assert_eq!(list.speed_limit(), None);
    let mut limited = Settings::default();
    let limit = Limit {
        on: true,
        kbs: 2 * 1024,
    };
    limited.apply(Change::LimitDownload(limit)).unwrap();
    let limited = std::sync::Arc::new(limited);
    assert!(list.apply(CoreEvent::Settings(limited.clone())));
    assert_eq!(list.speed_limit(), Some(2 * MB));
    // The same settings again change nothing on screen.
    assert!(!list.apply(CoreEvent::Settings(limited)));
    assert!(list.set_settings(&Settings::default()));
    assert_eq!(list.speed_limit(), None);
}

fn ids<const N: usize>() -> [JobId; N] {
    std::array::from_fn(|_| JobId::new())
}

#[test]
fn a_click_selects_one_row_and_the_modifier_toggles() {
    let order = ids::<4>();
    let [a, b, c, _] = order;
    let mut s = Selection::default();
    assert!(s.shown(&order).is_empty());
    s.select(a);
    s.select(b);
    assert_eq!(s.shown(&order), [b]);
    s.toggle(a, &order);
    s.toggle(c, &order);
    // Always from the top, in whatever order they were clicked.
    assert_eq!(s.shown(&order), [a, b, c]);
    s.toggle(b, &order);
    assert_eq!(s.shown(&order), [a, c]);
    assert_eq!(s.cursor(), Some(b));
    assert!(s.contains(a) && !s.contains(b));
}

#[test]
fn a_range_runs_from_the_row_last_chosen_either_way() {
    let order = ids::<5>();
    let mut s = Selection::default();
    // With nothing chosen before, it is a click.
    s.select_to(order[2], &order);
    assert_eq!(s.shown(&order), [order[2]]);
    s.select_to(order[4], &order);
    assert_eq!(s.shown(&order), order[2..=4]);
    // The start stays: the range turns around it.
    s.select_to(order[0], &order);
    assert_eq!(s.shown(&order), order[0..=2]);
    assert_eq!(s.cursor(), Some(order[0]));
    // A toggled row is the next range's start.
    s.toggle(order[4], &order);
    s.select_to(order[3], &order);
    assert_eq!(s.shown(&order), order[3..=4]);
}

#[test]
fn arrows_move_the_selection_and_stop_at_the_ends() {
    let order = ids::<3>();
    let mut s = Selection::default();
    // The first press lands on the first row.
    assert_eq!(s.step(Step::Down, &order), Some(order[0]));
    assert_eq!(s.step(Step::Down, &order), Some(order[1]));
    assert_eq!(s.shown(&order), [order[1]]);
    assert_eq!(s.step(Step::Down, &order), Some(order[2]));
    assert_eq!(s.step(Step::Down, &order), Some(order[2]));
    s.select_all(&order);
    // From many rows it moves on from the one the keyboard is on.
    assert_eq!(s.step(Step::Up, &order), Some(order[1]));
    assert_eq!(s.shown(&order), [order[1]]);
    s.step(Step::Up, &order);
    assert_eq!(s.step(Step::Up, &order), Some(order[0]));
    assert_eq!(Selection::default().step(Step::Down, &[]), None);
}

#[test]
fn the_keyboard_lands_on_the_selected_row_or_on_the_first() {
    let order = ids::<3>();
    let mut s = Selection::default();
    assert_eq!(s.land(&[]), None);
    assert_eq!(s.land(&order), Some(order[0]));
    assert_eq!(s.shown(&order), [order[0]]);
    s.select(order[2]);
    assert_eq!(s.land(&order), Some(order[2]));
    // Landing changes nothing about a selection that is there.
    s.toggle(order[1], &order);
    s.toggle(order[1], &order);
    assert_eq!(s.land(&order), Some(order[2]));
    assert_eq!(s.shown(&order), [order[2]]);
    // With the last row taken out of the selection none is left, and it
    // is the first row again, not the one the keyboard was on.
    s.toggle(order[2], &order);
    assert_eq!(s.cursor(), Some(order[2]));
    assert_eq!(s.land(&order), Some(order[0]));
}

#[test]
fn a_filter_hides_selected_rows_and_brings_them_back() {
    let order = ids::<4>();
    let [a, b, c, d] = order;
    let mut s = Selection::default();
    s.select(b);
    s.toggle(d, &order);
    let filtered = [a, d];
    // Only what is on screen is acted on.
    assert_eq!(s.shown(&filtered), [d]);
    assert!(s.shown(&[a, c]).is_empty());
    assert_eq!(s.shown(&order), [b, d]);
    // A range cannot start at a row that is not there.
    s.select(b);
    s.select_to(d, &filtered);
    assert_eq!(s.shown(&order), [d]);
    // A selection made by hand under a filter leaves nothing behind it.
    s.select(b);
    s.toggle(a, &filtered);
    assert_eq!(s.shown(&order), [a]);
    s.select(b);
    s.select_all(&filtered);
    assert_eq!(s.shown(&order), [a, d]);
    assert_eq!(s.cursor(), Some(a));
    // The row the keyboard was on is hidden: it starts at the top.
    s.select(b);
    assert_eq!(s.step(Step::Down, &filtered), Some(a));
}

/// A row leaves the list, as the window sees it.
fn remove(s: &mut Selection, id: JobId, before: &[JobId]) -> Vec<JobId> {
    let after: Vec<JobId> = before
        .iter()
        .copied()
        .filter(|&other| other != id)
        .collect();
    s.follow(before, &after);
    s.forget(id);
    after
}

#[test]
fn removed_rows_leave_the_selection_and_the_keyboard_keeps_its_place() {
    let order = ids::<4>();
    let [a, b, c, d] = order;
    let mut s = Selection::default();
    s.select(b);
    s.toggle(c, &order);
    let order = remove(&mut s, c, &order);
    assert_eq!(s.shown(&order), [b]);
    assert_eq!(s.cursor(), Some(d));
    let order = remove(&mut s, d, &order);
    assert_eq!(s.cursor(), Some(b));
    // With the only selected row gone nothing is selected, so a second
    // press of the key does nothing; an arrow takes the next row.
    let order = remove(&mut s, b, &order);
    assert!(s.shown(&order).is_empty());
    assert_eq!(s.step(Step::Down, &order), Some(a));
    remove(&mut s, a, &order);
    assert_eq!(s, Selection::default());
    // A row that was not selected takes nothing with it.
    s.select(b);
    remove(&mut s, a, &[a, b]);
    assert_eq!((s.shown(&[b]), s.cursor()), (vec![b], Some(b)));
}

#[test]
fn a_row_that_leaves_the_filter_gives_its_place_to_the_next() {
    let (mut list, jobs) = list_of(&[
        JobState::Downloading,
        JobState::Downloading,
        JobState::Downloading,
    ]);
    let order = list.order(Filter::Active);
    let mut s = Selection::default();
    s.select(order[1]);
    // Space pauses it under Active.
    let mut pause = |id: JobId, s: &mut Selection| {
        let before = list.order(Filter::Active);
        let job = list.get(id).expect("the row").job.clone();
        list.apply(changed(&job, JobState::Paused));
        let after = list.order(Filter::Active);
        s.follow(&before, &after);
        after
    };
    let active = pause(order[1], &mut s);
    assert!(s.shown(&active).is_empty());
    let paused = s.clone();
    assert_eq!(s.step(Step::Down, &active), Some(order[2]));
    // Paused, it is still selected where it can be seen.
    assert_eq!(paused.shown(&jobs), [order[1]]);

    // The last row passes the place up, and the only one keeps it.
    let active = pause(order[2], &mut s);
    assert_eq!((active.len(), s.cursor()), (1, Some(order[0])));
    assert!(pause(order[0], &mut s).is_empty());
    assert_eq!(s.cursor(), Some(order[0]));
}

#[test]
fn a_fresh_list_drops_what_it_no_longer_holds() {
    let order = ids::<3>();
    let mut s = Selection::default();
    s.select_all(&order);
    s.keep(|id| id != order[0]);
    assert_eq!(s.shown(&order), order[1..]);
    assert_eq!(s.cursor(), None);
}

#[test]
fn the_selection_follows_its_rows_through_updates() {
    let mut list = Downloads::default();
    let (a, b) = (job(JobState::Downloading), job(JobState::Paused));
    list.reset(vec![a.clone(), b.clone()]);
    let mut s = Selection::default();
    s.select(a.id);
    list.apply(CoreEvent::Added(job(JobState::Queued)));
    list.apply(progress(a.id, 600));
    assert_eq!(list.order(Filter::All)[2], a.id);
    assert_eq!(s.shown(&list.order(Filter::All)), [a.id]);
    // It leaves the filter it is shown in, and waits in the next.
    assert_eq!(s.shown(&list.order(Filter::Active)), [a.id]);
    list.apply(changed(&a, JobState::Completed));
    assert!(s.shown(&list.order(Filter::Active)).is_empty());
    assert_eq!(s.shown(&list.order(Filter::Done)), [a.id]);
}

fn list_of(states: &[JobState]) -> (Downloads, Vec<JobId>) {
    let jobs: Vec<JobView> = states.iter().cloned().map(job).collect();
    let ids = jobs.iter().map(|job| job.id).collect();
    let mut list = Downloads::default();
    list.reset(jobs);
    (list, ids)
}

#[test]
fn no_action_touches_a_selected_row_the_filter_hides() {
    let (mut list, ids) = list_of(&[
        JobState::Queued,
        JobState::Paused,
        failed(),
        JobState::Completed,
    ]);
    for (at, row) in list.rows.iter_mut().enumerate() {
        row.job.downloaded = 0;
        row.job.dest = Some("/tmp/file.zip".into());
        row.job.url = format!("https://example.com/{at}");
    }
    let [queued, paused, broken, done] = ids[..] else {
        panic!("four downloads");
    };
    let mut s = Selection::default();
    s.select_all(&list.order(Filter::All));
    // What each action would take while this filter is on.
    let taken = |filter| {
        let shown = s.shown(&list.order(filter));
        (
            list.toggle(&shown),
            list.failed(&shown),
            list.finished(&shown, s.cursor()),
            list.links(&shown),
            list.failure_report(&shown, &only("~")).is_empty(),
        )
    };
    let link = |at| format!("https://example.com/{at}");
    let resume = |id| Some(Toggle::Resume(vec![id]));
    assert_eq!(
        taken(Filter::Paused),
        (resume(paused), vec![], None, link(1), true)
    );
    assert_eq!(
        taken(Filter::Done),
        (None, vec![], Some(done), link(3), true)
    );
    assert_eq!(
        taken(Filter::NeedsAttention),
        (resume(broken), vec![broken], None, link(2), false)
    );
    assert_eq!(
        taken(Filter::Active),
        (
            Some(Toggle::Pause(vec![queued])),
            vec![],
            None,
            link(0),
            true
        )
    );
}

#[test]
fn space_goes_one_way_for_the_whole_selection() {
    let (list, ids) = list_of(&[
        JobState::Downloading,
        JobState::Queued,
        JobState::Paused,
        failed(),
        JobState::Completed,
    ]);
    // Anything that can pause: it pauses, those that wait first.
    assert_eq!(list.toggle(&ids), Some(Toggle::Pause(vec![ids[1], ids[0]])));
    // As listed, newest first; resumed oldest first.
    assert_eq!(
        list.toggle(&[ids[4], ids[3], ids[2]]),
        Some(Toggle::Resume(vec![ids[2], ids[3]]))
    );
    assert_eq!(list.toggle(&[ids[4]]), None);
    assert_eq!(list.toggle(&[]), None);
    assert_eq!(list.failed(&ids), [ids[3]]);
}

#[test]
fn return_opens_the_finished_download_the_keyboard_is_on() {
    let (mut list, ids) = list_of(&[
        JobState::Completed,
        JobState::Paused,
        JobState::Completed,
        JobState::Completed,
    ]);
    // Without a file there is nothing to open.
    assert_eq!(list.finished(&ids, None), None);
    for row in &mut list.rows[..3] {
        row.job.dest = Some("/tmp/file.zip".into());
    }
    assert_eq!(list.finished(&ids, Some(ids[2])), Some(ids[2]));
    assert_eq!(list.finished(&ids, Some(ids[1])), Some(ids[0]));
    assert_eq!(list.finished(&ids[1..2], Some(ids[1])), None);
}

#[test]
fn no_unfinished_download_leaves_without_a_question() {
    for state in every_state() {
        for downloaded in [0, 250] {
            let (mut list, ids) = list_of(&[state.clone(), JobState::Completed]);
            list.rows[0].job.downloaded = downloaded;
            let is_done = state == JobState::Completed;
            for ids in [&ids[..1], &ids] {
                let question = list.remove_question(ids);
                assert_eq!(question.is_none(), is_done, "{state:?} with {downloaded}");
            }
        }
    }
    let (list, ids) = list_of(&[JobState::Completed]);
    assert!(list.remove_question(&ids).is_none());
    assert!(list.remove_question(&[]).is_none());
}

#[test]
fn a_question_counts_every_download_that_is_not_done() {
    let body = |states: &[JobState], on_disk: &[u64]| {
        let (mut list, ids) = list_of(states);
        for (row, &on_disk) in list.rows.iter_mut().zip(on_disk) {
            row.job.downloaded = on_disk;
        }
        list.remove_question(&ids).unwrap().body
    };
    let [queued, done] = [JobState::Queued, JobState::Completed];
    assert_eq!(
        body(&[queued.clone(), failed(), failed()], &[0, 0, 0]),
        "They aren’t finished. To get them later, add their links again."
    );
    let mixed = [queued, failed(), done];
    assert_eq!(
        body(&mixed, &[0, 0, 1000]),
        "2 of them aren’t finished. To get them later, add their links again."
    );
    // What the finished one has on disk is not counted: it stays.
    assert_eq!(
        body(&mixed, &[0, 5 << 20, 1000]),
        "2 of them aren’t finished. The 5.00 MB they have on disk will be deleted."
    );
}

#[test]
fn links_and_failures_are_copied_as_text() {
    let (list, ids) = list_of(&[JobState::Paused, failed()]);
    let link = "https://example.com/file.zip";
    assert_eq!(list.links(&ids), format!("{link}\n{link}"));
    let report = list.failure_report(&ids, &only("~"));
    let message = failures::UNKNOWN;
    assert_eq!(
        report,
        format!("file.zip\n{link}\n{message}\nthe server said no")
    );
    assert_eq!(list.failure_report(&ids[..1], &only("~")), "");
}

#[test]
fn a_name_that_is_a_link_is_clean_wherever_it_is_said() {
    // The core has no better name for a link without a path.
    let link = "http://bob:hunter2@h.test:8080/?token=tok3n";
    let named = |state| JobView {
        url: link.to_owned(),
        name: link.to_owned(),
        dest: Some("/nowhere/a".into()),
        ..job(state)
    };
    let event = CoreEvent::Added(named(failed()));
    let mut list = Downloads::default();
    list.reset(vec![named(JobState::Completed), named(failed())]);
    let ids: Vec<_> = list.rows().iter().map(|row| row.job.id).collect();
    let (logged, _) = list.newly_failed(&event).unwrap();
    for said in [
        logged,
        list.rows()[0].name().into_owned(),
        list.remove_question(&ids[1..]).unwrap().title,
        list.delete_question(&ids[..1]).title,
        list.failure_report(&ids, &only("~")),
    ] {
        assert!(said.contains("http://h.test:8080/"), "{said}");
        for secret in ["bob", "hunter2", "token", "tok3n"] {
            assert!(!said.contains(secret), "{said}");
        }
    }
}

#[test]
fn a_report_has_no_login_and_no_query() {
    let link = "https://bob:hunter2@h.test/v?token=tok3n";
    let mut broken = job(JobState::Failed {
        reason: format!("no video or audio found on {link}, sorry"),
    });
    broken.url = link.to_owned();
    let ids = [broken.id];
    let mut list = Downloads::default();
    list.reset(vec![broken]);
    let report = list.failure_report(&ids, &only("~"));
    assert!(report.contains("h.test/v"), "{report}");
    for secret in ["bob", "hunter2", "token", "tok3n"] {
        assert!(!report.contains(secret), "{report}");
    }
    // The link itself is another matter: it is what was asked for.
    assert_eq!(list.links(&ids), link);
}
