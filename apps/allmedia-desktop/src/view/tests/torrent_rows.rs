//! What the rows, the meter, the menu and the dialogs show of torrents in
//! each of their states. The torrents are made up, and the core knows nothing
//! of them.

use allmedia_core::{SeedingEnd, TorrentFacts, TorrentProblem, TorrentStage, TorrentTrouble};

use super::{super::commands::Command, *};
use crate::format;
use crate::theme::{COL_RATE_W, SIDEBAR_W, SP_16, WINDOW_DEFAULT, WINDOW_MIN};

const GB: u64 = 1 << 30;

/// A part of a row or of the meter, if it is on the screen.
fn part(screen: &mut Screen, name: String) -> Option<Bounds<Pixels>> {
    screen.cx.debug_bounds(Box::leak(name.into_boxed_str()))
}

impl Screen<'_> {
    /// Shows a torrent. The numbers are as wide as they get.
    fn show_torrent(
        &mut self,
        name: &str,
        state: JobState,
        learn: impl FnOnce(&mut JobView, &mut TorrentFacts),
    ) -> JobId {
        let id = self.show(name, JobState::Paused);
        let mut job = self.read(|view| view.list.get(id).unwrap().job.clone());
        job.url = "magnet:?xt=urn:btih:00".to_owned();
        job.state = state;
        (job.total, job.downloaded) = (Some(888 * GB), 700 * GB);
        let mut facts = TorrentFacts::default();
        facts.files = Some((8, 8));
        learn(&mut job, &mut facts);
        job.details.torrent = Some(facts);
        self.change(CoreEvent::Changed(job));
        id
    }

    pub(super) fn facts(&mut self, id: JobId) -> Vec<String> {
        self.read(|view| view.list.get(id).unwrap().facts())
    }

    fn set_window(&mut self, (width, height): (f32, f32)) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
    }
}

/// One of each state that only torrents are in, or that says something else
/// of them: its name, its word, and what it says besides.
fn every_state(screen: &mut Screen) -> Vec<(JobId, &'static str, &'static str, &'static str)> {
    let peers = |n| move |_: &mut JobView, facts: &mut TorrentFacts| facts.peers = n;
    let bare = |n| {
        move |job: &mut JobView, facts: &mut TorrentFacts| {
            (job.total, job.downloaded) = (None, 0);
            (facts.files, facts.peers) = (None, n);
        }
    };
    let mut rows = Vec::new();
    let mut add = |id, name, word, facts| rows.push((id, name, word, facts));
    let name = "looking";
    let id = screen.show_torrent(name, JobState::Probing, bare(0));
    add(id, name, "Getting details", "looking for peers");
    let name = "getting";
    let id = screen.show_torrent(name, JobState::Probing, bare(1234));
    add(id, name, "Getting details", "from 1,234 peers");
    let name = "choosing";
    let id = screen.show_torrent(name, JobState::Paused, |job, _| {
        job.downloaded = 0;
        job.details.awaiting_choice = true;
    });
    add(id, name, "Choose files", "8 files 888 GB");
    let name = "running";
    let id = screen.show_torrent(name, JobState::Downloading, peers(1234));
    add(id, name, "Downloading", "1,234 peers");
    let name = "alone";
    let id = screen.show_torrent(name, JobState::Downloading, peers(0));
    add(id, name, "Downloading", "no peers yet");
    let name = "refused";
    let id = screen.show_torrent(name, JobState::Downloading, |_, facts| {
        facts.trouble = Some(TorrentTrouble::TrackersRefused);
    });
    add(id, name, "Downloading", failures::TRACKERS_REFUSED);
    let name = "checking";
    let id = screen.show_torrent(name, JobState::Downloading, |_, facts| {
        facts.stage = TorrentStage::Checking {
            percent: 20,
            checked: 411,
            pieces: 2048,
        };
    });
    add(id, name, "Checking", "piece 412 of 2,048");
    let name = "seeding";
    let id = screen.show_torrent(name, JobState::Completed, |job, facts| {
        job.downloaded = 888 * GB;
        facts.stage = TorrentStage::Seeding;
        (facts.size, facts.uploaded) = (100, 12_345);
        (facts.peers, facts.up_speed) = (1234, 888 << 20);
    });
    add(id, name, "Seeding", "ratio 123.45 1,234 peers");
    // Only empty files are wanted of it.
    let name = "empty";
    let id = screen.show_torrent(name, JobState::Completed, |_, facts| {
        facts.stage = TorrentStage::Seeding;
        facts.peers = 2;
    });
    add(id, name, "Seeding", "2 peers");
    let name = "resting";
    let id = screen.show_torrent(name, JobState::Completed, |job, facts| {
        job.downloaded = 888 * GB;
        facts.is_seeding_paused = true;
    });
    add(id, name, "Paused", "");
    let name = "over";
    let id = screen.show_torrent(name, JobState::Completed, |job, facts| {
        job.downloaded = 888 * GB;
        job.details.completed_at = Some(history::now());
        facts.seeding_end = Some(SeedingEnd::Ratio);
        (facts.size, facts.uploaded) = (100, 200);
    });
    add(id, name, "Done", "ratio 2.00 ratio limit reached");
    let running = rows.iter().filter(|(_, _, word, _)| *word == "Downloading");
    let progress = running.map(|(id, ..)| JobProgress {
        id: *id,
        downloaded: 700 * GB,
        total: Some(888 * GB),
        speed: 888 << 20,
        connections: 12,
        eta_secs: Some(23 * 3600 + 59 * 60),
        ranges: None,
    });
    let progress = progress.collect();
    screen.change(CoreEvent::Progress(progress));
    rows
}

#[gpui::test]
fn each_state_of_a_torrent_says_what_it_does(cx: &mut TestAppContext) {
    let mut screen = open("torrent-states", cx);
    let rows = every_state(&mut screen);
    for (id, name, word, facts) in &rows {
        assert_eq!(screen.state(*id), Some(*word), "{name}");
        assert_eq!(screen.facts(*id).join(" "), *facts, "{name}");
    }
    let counts = screen.read(|view| view.list.counts());
    // One that nobody sends is no failure.
    assert_eq!((counts.failed, counts.attention), (0, 0));
    assert_eq!((counts.active, counts.paused, counts.done), (9, 1, 1));
    let of = |wanted: &str| rows.iter().find(|row| row.1 == wanted).unwrap().0;
    let shown = |screen: &mut Screen, name| {
        let id = of(name);
        screen.read(|view| {
            let row = view.list.get(id).unwrap();
            (row.progress_text(), row.rate_text(None))
        })
    };
    let some = |text: &str| Some(text.to_owned());
    assert_eq!(
        shown(&mut screen, "checking"),
        ((some("20%"), None), (None, None))
    );
    assert_eq!(
        shown(&mut screen, "seeding"),
        ((None, some("888 GB")), (some("↑ 888 MB/s"), None))
    );
}

#[gpui::test]
fn no_text_of_a_torrent_is_cut_without_a_tooltip(cx: &mut TestAppContext) {
    let mut screen = open("torrent-layout", cx);
    let rows = every_state(&mut screen);
    for window in [WINDOW_MIN, WINDOW_DEFAULT] {
        for look in [ThemeChoice::Dark, ThemeChoice::Light] {
            screen.set_look(look);
            screen.set_window(window);
            for (id, name, word, facts) in &rows {
                let id = *id;
                screen.view.update(screen.cx, |view, cx| {
                    let at = view.order().iter().position(|row| *row == id);
                    view.scroll_to(at.unwrap(), gpui::ScrollStrategy::Center, cx);
                    cx.notify();
                });
                screen.cx.run_until_parked();
                let what = format!("{name} at {window:?}");
                let row = part(&mut screen, format!("row {name}")).unwrap();
                assert!(row.size.height > px(0.), "{what}");
                // What an earlier frame has drawn is still known: only what
                // is in the row counts.
                let mut at = |what: &str| {
                    part(&mut screen, format!("{what} {name}"))
                        .filter(|part| row.contains(&part.origin))
                };
                let progress = at("progress");
                let button = at("choose");
                assert_eq!(progress.is_none(), *word == "Choose files", "{what}");
                let end = progress.or(button).unwrap().left() - px(SP_16);
                // The word is whole, and what is cut after it is in a box
                // that knows it.
                let label = at("word").unwrap();
                assert!(label.size.width > px(0.), "{what}: {word}");
                assert!(label.right() <= end, "{what}: {word}");
                if facts.is_empty() {
                    assert!(at("facts").is_none(), "{what}");
                } else {
                    let facts = at("facts").unwrap();
                    assert!(facts.left() >= label.right(), "{what}");
                    assert!(facts.right() <= end, "{what}");
                    assert!(facts.size.width >= px(24.), "{what}: {facts:?}");
                }
                if let Some(button) = button {
                    assert_eq!(button.right(), row.right() - px(SP_16), "{what}");
                }
                // The numbers are never cut, and have no tooltip.
                if let Some(progress) = progress {
                    let (percent, bytes) = (at("percent").unwrap(), at("bytes").unwrap());
                    assert!(percent.left() >= progress.left(), "{what}");
                    assert!(percent.right() <= bytes.left(), "{what}");
                    assert!(bytes.right() <= progress.right(), "{what}");
                    let rate = at("rate").unwrap();
                    assert_eq!(rate.size.width, px(COL_RATE_W));
                    assert!(rate.left() >= progress.right() + px(SP_16), "{what}");
                    for text in ["speed", "time"] {
                        let text = at(text).unwrap();
                        assert!(text.left() >= rate.left(), "{what}: {text:?}");
                        assert!(text.right() <= rate.right(), "{what}: {text:?}");
                    }
                }
            }
            // The meter has its upload line beside its reading.
            let reading = part(&mut screen, "meter reading".to_owned()).unwrap();
            let up = part(&mut screen, "meter-up".to_owned()).unwrap();
            assert!(up.left() > reading.left() + px(SP_16));
            assert!(up.right() <= px(SIDEBAR_W - SP_16));
        }
    }
}

#[gpui::test]
fn the_meter_says_what_is_sent_while_something_is(cx: &mut TestAppContext) {
    let mut screen = open("torrent-meter", cx);
    let send = |speed| {
        move |_: &mut JobView, facts: &mut TorrentFacts| {
            facts.stage = TorrentStage::Seeding;
            facts.up_speed = speed;
        }
    };
    screen.show_torrent("quiet", JobState::Completed, send(0));
    assert!(!screen.has_drawn("meter-up"));
    assert!(!screen.read(|view| view.list.is_transferring()));
    screen.show_torrent("one", JobState::Completed, send(1_000));
    screen.show_torrent("two", JobState::Completed, send(2_000));
    assert!(screen.has_drawn("meter-up"));
    let sent = screen.read(|view| (view.list.total_up_speed(), view.list.is_transferring()));
    assert_eq!(sent, (3_000, true));
}

#[gpui::test]
fn the_menu_of_a_torrent_has_its_commands(cx: &mut TestAppContext) {
    let mut screen = open("torrent-menu", cx);
    let rows = every_state(&mut screen);
    let offered = |screen: &mut Screen, name: &str, commands: &[Command]| {
        let id = rows.iter().find(|row| row.1 == name).unwrap().0;
        let offered = commands.iter().map(|command| {
            let command = *command;
            screen.read(|view| view.list.allows(command, &[id]))
        });
        offered.collect::<Vec<_>>()
    };
    let commands = [Command::InOrder, Command::StopSeeding, Command::SeedAgain];
    for (name, wanted) in [
        ("looking", [false, false, false]),
        ("running", [true, false, false]),
        ("seeding", [false, true, false]),
        ("resting", [false, true, false]),
        ("over", [false, false, true]),
    ] {
        assert_eq!(offered(&mut screen, name, &commands), wanted, "{name}");
    }
    // A plain file has none of these.
    screen.show("a.zip", JobState::Downloading);
    screen.press("row a.zip", MouseButton::Right);
    for item in ["item Stop seeding", "item Download in order"] {
        assert!(!screen.has_drawn(item), "{item}");
    }
    screen.keys("escape");
    screen.press("row over", MouseButton::Right);
    screen.click("item Copy magnet link");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("magnet:?xt=urn:btih:00"));
    assert_eq!(screen.told(), ["Magnet link copied."]);
}

#[gpui::test]
fn removing_a_torrent_says_what_stays(cx: &mut TestAppContext) {
    let mut screen = open("torrent-remove", cx);
    every_state(&mut screen);
    let ask = |screen: &mut Screen, name: &str| {
        let id = screen.read(|view| {
            let mut rows = view.list.rows().iter();
            rows.find(|row| row.job.name == name).unwrap().job.id
        });
        screen.read(|view| view.list.remove_question(&[id]))
    };
    let running = ask(&mut screen, "running").unwrap();
    assert!(running.is_danger);
    assert_eq!(running.title, "Remove “running”?");
    assert!(
        running
            .body
            .contains("files you added to its folder, stay."),
        "{}",
        running.body
    );
    // It has arrived, in a folder of its own.
    let mut job = screen.read(|view| {
        let mut rows = view.list.rows().iter();
        let row = rows.find(|row| row.job.name == "seeding").unwrap();
        row.job.clone()
    });
    job.dest = Some("/nowhere/seeding".into());
    screen.change(CoreEvent::Changed(job));
    let seeding = ask(&mut screen, "seeding").unwrap();
    assert!(!seeding.is_danger);
    assert_eq!(
        seeding.body,
        "This torrent stops seeding. Its files stay on disk unless you also delete them. Files \
         you added to its folder always stay."
    );
    assert!(seeding.option.is_some());
    assert_eq!(ask(&mut screen, "over"), None);
}

#[gpui::test]
fn names_from_strangers_are_shown_without_their_tricks(cx: &mut TestAppContext) {
    let mut screen = open("torrent-names", cx);
    let bad = "a\u{202e}gpj\u{200b}.exe";
    let id = screen.show_torrent(bad, JobState::Downloading, |_, _| ());
    let is_clean = |text: &str| !text.chars().any(format::is_hidden) && text.contains("gpj.exe");
    let name = screen.read(|view| view.list.get(id).unwrap().name().into_owned());
    assert!(is_clean(&name), "{name:?}");
    // In the dialog, which is asked for by the menu.
    screen.press("row a\u{202e}gpj\u{200b}.exe", MouseButton::Right);
    screen.click("item Remove from list");
    let title = screen.asks().unwrap();
    assert!(is_clean(&title), "{title:?}");
    screen.keys("escape");
    // And in what is told of it.
    let told = screen.read(|view| {
        let job = &view.list.get(id).unwrap().job;
        view.list.delete_question(&[job.id])
    });
    assert!(is_clean(&told.title), "{:?}", told.title);
}

#[gpui::test]
fn what_went_wrong_with_a_torrent_is_said_in_its_row(cx: &mut TestAppContext) {
    let mut screen = open("torrent-failures", cx);
    for (problem, sentence) in [
        (TorrentProblem::NoDetails, "details"),
        (TorrentProblem::Unreadable, "can’t be read"),
        (TorrentProblem::AlreadyInList, "already in the list"),
        (TorrentProblem::DataDamaged, "didn’t pass its check"),
    ] {
        let id = screen.show_torrent("bad", failed(), |job, _| {
            job.details.failure = Some(FailureKind::Other);
            job.details.facts.torrent = Some(problem);
        });
        assert_eq!(screen.state(id), Some("Failed"));
        let said = screen.read(|view| {
            let row = view.list.get(id).unwrap();
            row.failure_message(&view.surroundings()).unwrap()
        });
        assert!(said.contains(sentence), "{said}");
        assert!(said.chars().count() <= 100, "{said}");
        screen.change(CoreEvent::Removed(id));
    }
}
