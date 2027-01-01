//! The details pane in the window: what it shows, whose, and when it is
//! drawn.

use allmedia_core::JobRange;

use super::{super::needs::tests::only, *};
use crate::{
    details::{Details, DetailsPane, Download, State as Shown, Tab},
    theme::{DETAILS_H, MS_SPEED_SAMPLE, SIDEBAR_W, STATUS_BAR_H},
    ui::Work,
    view::{model::Bar, row::bar_range},
};

/// What a link can have that is nobody's business.
const SECRETS: [&str; 5] = ["bob", "hunter2", "tok3n", "sess10n", "Cookie"];

impl Screen<'_> {
    pub(super) fn pane<T>(&mut self, read: impl FnOnce(&DetailsPane) -> T) -> T {
        let pane = self.read(|view| view.pane.view.clone());
        pane.read_with(self.cx, |pane, _| read(pane))
    }

    /// Where it is now. gpui keeps what the last two frames say of that, and
    /// a view that has not changed is in only one of them.
    #[track_caller]
    pub(super) fn at(&mut self, name: &'static str) -> Bounds<Pixels> {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        self.place(name)
    }

    pub(super) fn tab(&mut self, name: &'static str) {
        let at = self.at(name).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn is_open(&mut self) -> bool {
        self.read(|view| view.pane.is_open())
    }

    /// What the pane says of the one download that is selected.
    pub(super) fn shown(&mut self) -> Download {
        match self.pane(|pane| pane.shown().clone()) {
            Details::One(download) => *download,
            other => panic!("not one download: {other:?}"),
        }
    }

    pub(super) fn pane_has_focus(&mut self) -> bool {
        let view = self.view.clone();
        self.cx.update(|window, cx| {
            let pane = &view.read(cx).pane;
            pane.focus.contains_focused(window, cx)
        })
    }

    /// How often the pane and the regions beside it were drawn.
    pub(super) fn drawn(&mut self) -> (usize, usize) {
        let content = self.read(|view| view.content.clone());
        let content = content.read_with(self.cx, |content, _| content.drawn);
        (self.pane(|pane| pane.drawn), content)
    }

    /// Everything the pane says is of the download that is selected.
    #[track_caller]
    fn agrees(&mut self) {
        let selected = self.selected();
        let [id] = selected[..] else {
            panic!("{} are selected", selected.len());
        };
        let shown = self.shown();
        assert_eq!(shown.id, id.as_uuid().as_u128());
        self.read(|view| {
            let row = view.list.get(id).unwrap();
            assert_eq!(shown.name, row.name().into_owned());
            assert_eq!(shown.done, row.job.downloaded);
            assert_eq!(shown.total, row.job.total);
            assert_eq!(shown.connections, usize::from(row.connections));
            assert_eq!(shown.time_left, row.eta);
            assert_eq!(shown.added, Some(row.job.created_at));
            assert_eq!(shown.link, allmedia_log::bare_link(&row.job.url));
            assert_eq!(
                shown.message,
                row.failure_message(&only("")).map(Into::into)
            );
            assert!(row.history.log().eq(shown.log.iter()));
        });
    }

    /// The last line of the log that is shown.
    fn last_line(&mut self) -> String {
        let shown = self.shown();
        shown.log.last().expect("a line").text.to_string()
    }

    fn double_click(&mut self, name: &'static str) {
        let position = self.at(name).center();
        for click_count in [1, 2] {
            self.cx.simulate_event(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count,
                ..Default::default()
            });
            self.cx.simulate_event(gpui::MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count,
                ..Default::default()
            });
        }
        self.cx.run_until_parked();
    }

    pub(super) fn second(&mut self) {
        let second = Duration::from_millis(MS_SPEED_SAMPLE);
        self.cx.executor().advance_clock(second);
        self.cx.run_until_parked();
    }
}

fn progress(id: JobId, downloaded: u64) -> JobProgress {
    JobProgress {
        id,
        downloaded,
        total: Some(1000),
        speed: 40,
        connections: 2,
        eta_secs: Some(10),
        ranges: None,
    }
}

// ---- what it shows ----------------------------------------------------------

/// The core, a server on this machine and eight connections to it.
#[gpui::test]
fn the_pane_and_the_row_have_the_ranges_that_are_on_disk(cx: &mut TestAppContext) {
    let ground = Ground::new("details-ranges");
    let config = CoreConfig {
        connections: Some(8),
        ..CoreConfig::new(&ground.folders.0.downloads)
    };
    let mut screen = open_on(ground, config, cx);
    let id = screen.download("/big.bin", 32 << 20, JobState::Downloading);
    screen.select(&[id]);
    screen.keys("secondary-i");
    screen.until("eight connections", |view| {
        let row = view.list.get(id).unwrap();
        let ranges = row.job.details.ranges.as_ref();
        row.connections == 8 && ranges.is_some_and(|ranges| ranges.len() >= 8)
    });
    screen.agrees();
    let shown = screen.shown();
    assert_eq!((shown.state, shown.connections), (Shown::Downloading, 8));
    assert!(shown.ranges.len() >= 2, "{:?}", shown.ranges);
    let on_disk: u64 = shown.ranges.iter().map(|it| it.end - it.start).sum();
    assert_eq!(on_disk, shown.done);
    let writing = shown.ranges.iter().filter(|it| it.work == Work::Writing);
    assert!(writing.count() >= 2);

    // The bar of the row has the same ones, and so has the bar of the pane.
    screen.read(|view| {
        let Bar::Ranges { ranges, total, .. } = view.list.get(id).unwrap().bar() else {
            panic!("the row has no ranges");
        };
        assert_eq!(Some(total), shown.total);
        let row: Vec<_> = ranges.iter().map(bar_range).collect();
        let row = row.iter().map(|it| (it.start, it.end, it.work));
        let pane = shown.ranges.iter().map(|it| (it.start, it.end, it.work));
        assert!(row.eq(pane));
    });
    let bar = screen.at("details bar");
    for name in ["range 0", "range 1"] {
        let range = screen.at(name);
        assert!(bar.left() <= range.left() && range.right() <= bar.right());
    }

    // It is paused: the ranges stay, and nothing is written.
    screen.keys("escape space");
    screen.until("the pause", |view| {
        view.list.get(id).unwrap().job.state == JobState::Paused
    });
    screen.agrees();
    let shown = screen.shown();
    assert!(shown.ranges.len() >= 2);
    assert!(shown.ranges.iter().all(|it| it.work == Work::Resting));
    let on_disk: u64 = shown.ranges.iter().map(|it| it.end - it.start).sum();
    assert_eq!(on_disk, shown.done);
}

#[gpui::test]
fn the_pane_follows_the_download_it_shows(cx: &mut TestAppContext) {
    let mut screen = open("details-follow", cx);
    let other = screen.download("/other.bin", 4 << 20, JobState::Downloading);
    let id = screen.download("/file.bin", 4 << 20, JobState::Downloading);
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("secondary-i");
    screen.agrees();
    assert_eq!(screen.shown().state, Shown::Downloading);
    assert_eq!(screen.shown().host.unwrap(), "127.0.0.1");

    screen.keys("space");
    screen.until("the pause", |view| {
        view.list.get(id).unwrap().job.state == JobState::Paused
    });
    screen.agrees();
    assert_eq!(screen.shown().state, Shown::Paused);
    assert!(screen.last_line().starts_with("Paused. "));

    screen.keys("space");
    screen.until("the download to go on", |view| {
        view.list.get(id).unwrap().job.state == JobState::Downloading
    });
    screen.agrees();
    assert_eq!(screen.shown().state, Shown::Downloading);

    screen.server.set_chunk_delay("/file.bin", Duration::ZERO);
    screen.until("the end", |view| view.list.get(id).unwrap().is_done());
    screen.agrees();
    let shown = screen.shown();
    assert_eq!((shown.state, shown.done), (Shown::Done, 4 << 20));
    assert_eq!(shown.folder.unwrap(), screen.folders.0.downloads);
    assert!(screen.last_line().starts_with("Done: "));

    // It goes, and with it everything that was said of it.
    let core = screen.read(|view| view.core.clone());
    wait_for(core.remove(id, false), PATIENCE).unwrap().unwrap();
    screen.until("the row to go", |view| view.list.get(id).is_none());
    match screen.selected()[..] {
        [] => assert_eq!(screen.pane(|pane| pane.shown().clone()), Details::Nothing),
        _ => screen.agrees(),
    }
    screen.select(&[other]);
    screen.agrees();
    assert_eq!(screen.shown().name, "other.bin");
}

#[gpui::test]
fn a_failure_is_told_in_the_pane_and_a_retry_takes_it_away(cx: &mut TestAppContext) {
    let mut screen = open("details-fail", cx);
    let id = screen.show("b.zip", JobState::Downloading);
    screen.show("c.zip", JobState::Downloading);
    screen.select(&[id]);
    screen.keys("secondary-i");
    let mut job = screen.read(|view| view.list.get(id).unwrap().job.clone());
    let mut become_ = |screen: &mut Screen, state: JobState| {
        job.state = state;
        screen.change(CoreEvent::Changed(job.clone()));
        screen.agrees();
        screen.shown()
    };
    let shown = become_(&mut screen, failed());
    assert_eq!(shown.state, Shown::Failed);
    assert!(shown.message.is_some());
    assert!(shown.log.last().unwrap().is_error);
    screen.at("error dot");
    let shown = become_(&mut screen, JobState::Queued);
    assert_eq!((shown.state, shown.message), (Shown::Queued, None));
    // What happened stays to be read.
    assert!(shown.log.iter().any(|line| line.is_error));
    assert_eq!(
        become_(&mut screen, JobState::Finalizing).state,
        Shown::Finishing
    );
    screen.change(CoreEvent::Removed(id));
    assert_eq!(screen.pane(|pane| pane.shown().clone()), Details::Nothing);
}

#[gpui::test]
fn several_downloads_have_their_totals_and_none_has_a_line(cx: &mut TestAppContext) {
    let mut screen = open("details-several", cx);
    let first = screen.show_with("a.zip", JobState::Downloading, 100);
    let second = screen.show_with("b.zip", JobState::Downloading, 300);
    let done = screen.show_with("c.zip", JobState::Completed, 1000);
    screen.keys("secondary-i");
    assert_eq!(screen.pane(|pane| pane.shown().clone()), Details::Nothing);
    let mut other = progress(second, 400);
    (other.speed, other.eta_secs) = (60, Some(25));
    screen.change(CoreEvent::Progress(vec![progress(first, 200), other]));
    screen.select(&[first, second, done]);
    let Details::Several(several) = screen.pane(|pane| pane.shown().clone()) else {
        panic!("not several");
    };
    assert_eq!((several.count, several.live), (3, true));
    assert_eq!((several.done, several.total), (1600, Some(3000)));
    assert_eq!((several.connections, several.speed), (4, 100));
    // The last of them ends them all.
    assert_eq!(several.time_left, Some(25));

    // Of one nobody knows when it ends, and of another how large it is.
    let mut other = progress(second, 400);
    (other.total, other.eta_secs) = (None, None);
    screen.change(CoreEvent::Progress(vec![other]));
    let Details::Several(several) = screen.pane(|pane| pane.shown().clone()) else {
        panic!("not several");
    };
    assert_eq!(several.time_left, None);
}

// ---- the log ----------------------------------------------------------------

/// A link with a login, a query and a header, to a file that isn't there.
#[gpui::test]
fn the_log_has_no_login_query_or_header(cx: &mut TestAppContext) {
    let mut screen = open("details-log", cx);
    let link = screen.server.url_for("/missing.zip");
    let link = link.as_str().replacen("://", "://bob:hunter2@", 1) + "?token=tok3n";
    let request = AddRequest {
        headers: vec![("Cookie".to_owned(), "id=sess10n".to_owned())],
        ..AddRequest::new(link)
    };
    let core = screen.read(|view| view.core.clone());
    let id = wait_for(core.add(request), PATIENCE).unwrap().unwrap();
    screen.until("the failure", |view| {
        let row = view.list.get(id);
        row.is_some_and(|row| matches!(row.job.state, JobState::Failed { .. }))
    });
    screen.select(&[id]);
    screen.keys("secondary-i");
    screen.tab("tab Log");
    assert_eq!(screen.pane(DetailsPane::tab), Tab::Log);
    let shown = screen.shown();
    let lines: Vec<_> = shown.log.iter().map(|line| line.text.to_string()).collect();
    let bare = screen.server.url_for("/missing.zip");
    assert_eq!(lines[0], format!("Added {bare}"));
    assert!(lines.last().unwrap().starts_with("Failed: "), "{lines:?}");
    assert!(shown.log.iter().all(|line| line.at.is_some()));

    // Nor has what is copied, nor the rest of the pane.
    screen.keys("secondary-l shift-tab shift-tab enter");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    let copied = copied.expect("the log");
    assert_eq!(copied.lines().count(), lines.len(), "{copied}");
    assert_eq!(screen.told(), ["Log copied."]);
    let all = format!("{lines:?} {copied} {shown:?}");
    for secret in SECRETS {
        assert!(!all.contains(secret), "{secret} in {all}");
    }

    // The button beside the link gives all of it, to use it elsewhere.
    screen.tab("tab Overview");
    // Between it and the field are Close and the message.
    screen.keys("secondary-l shift-tab shift-tab shift-tab enter");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied,
        Some(screen.read(|view| view.list.get(id).unwrap().job.url.clone()))
    );
}

// ---- the keyboard and the mouse ---------------------------------------------

#[gpui::test]
fn the_pane_opens_and_closes_and_keeps_its_tab_and_height(cx: &mut TestAppContext) {
    let mut screen = open("details-opens", cx);
    screen.show("done.zip", JobState::Completed);
    let id = screen.show("a.zip", JobState::Paused);
    let before = screen.at("the list");
    // From the link field too.
    assert!(screen.field_has_focus());
    screen.keys("secondary-i");
    assert!(screen.is_open() && screen.field_has_focus());
    let place = screen.at("details");
    assert_eq!(place.size.height, px(DETAILS_H));
    assert_eq!(place.left(), px(SIDEBAR_W));
    assert_eq!(place.bottom(), px(720. - STATUS_BAR_H));
    // The list ends where it begins.
    let list = screen.at("the list");
    assert_eq!((list.top(), list.bottom()), (before.top(), place.top()));

    // Its edge goes no further than half of the main column.
    let edge = screen.at("edge").center();
    let top = point(edge.x, px(0.));
    let (left, none) = (MouseButton::Left, Modifiers::default());
    screen.cx.simulate_mouse_down(edge, left, none);
    screen.cx.simulate_mouse_move(top, left, none);
    screen.cx.simulate_mouse_up(top, left, none);
    // The list has made room by itself.
    let height = screen.pane(DetailsPane::height);
    assert_eq!(screen.read(|view| view.pane.left), height);
    let half = (720. - STATUS_BAR_H) / 2.;
    let tall = screen.at("details");
    assert!((f32::from(tall.size.height) - half).abs() <= 1., "{tall:?}");
    assert_eq!(screen.at("the list").bottom(), tall.top());

    screen.select(&[id]);
    screen.tab("tab Log");
    screen.keys("secondary-i");
    assert!(!screen.is_open());
    assert_eq!(screen.at("the list"), before);

    // Return shows it for a download with nothing else to open, and so does a
    // second click, which also hides it.
    screen.focus_list();
    screen.keys("enter");
    assert!(screen.is_open());
    screen.keys("enter");
    assert!(screen.is_open());
    assert_eq!(screen.at("details"), tall);
    assert_eq!(screen.pane(DetailsPane::tab), Tab::Log);
    screen.double_click("row a.zip");
    assert!(!screen.is_open());
    screen.double_click("row a.zip");
    assert!(screen.is_open());
    screen.agrees();
}

#[gpui::test]
fn tab_goes_through_the_pane_after_the_list(cx: &mut TestAppContext) {
    let mut screen = open("details-tab", cx);
    let id = screen.show("a.zip", JobState::Paused);
    screen.select(&[id]);
    for theme in [ThemeChoice::Dark, ThemeChoice::Light] {
        screen.cx.update(|window, cx| {
            cx.set_global(theme.theme(window.appearance()));
            window.refresh();
        });
        screen.focus_list();
        screen.keys("secondary-i");
        // The button of the row, and then the pane.
        let mut stops = 0;
        while !screen.pane_has_focus() {
            screen.keys("tab");
            stops += 1;
            assert!(stops < 4 && !screen.field_has_focus());
        }
        // The ring is around the word of the tab, clear of it.
        screen.keys("right");
        assert_eq!(screen.pane(DetailsPane::tab), Tab::Speed);
        let (ring, tab) = (screen.at("ring tab"), screen.at("tab Speed"));
        assert!(tab.left() < ring.left() && ring.right() < tab.right());
        assert_eq!(ring.center().x, tab.center().x);
        screen.keys("left");
        assert_eq!(screen.pane(DetailsPane::tab), Tab::Overview);

        // The keys of the list are the list's: Space does not resume here.
        screen.keys("space");
        assert!(screen.told().is_empty());
        assert_eq!(screen.shown().state, Shown::Paused);

        // Escape goes back to the list, and the pane stays.
        screen.keys("escape");
        assert!(screen.list_has_focus() && screen.is_open());
        assert_eq!(screen.selected(), [id]);
        screen.keys("tab tab");
        assert!(screen.pane_has_focus());

        // Its last stop is Close, and after it comes the link field.
        while screen.pane_has_focus() {
            screen.keys("tab");
        }
        assert!(screen.field_has_focus());
        screen.keys("shift-tab");
        assert!(screen.pane_has_focus());
        screen.keys("enter");
        assert!(!screen.is_open() && screen.list_has_focus());
    }
}

/// With no row to be on, the link field is the place to go on from.
#[gpui::test]
fn the_pane_is_left_for_the_link_field_when_the_list_is_empty(cx: &mut TestAppContext) {
    let mut screen = open("details-empty", cx);
    screen.keys("secondary-i");
    for leave in ["escape", "secondary-i"] {
        // The tabs, and Close after them.
        screen.keys("shift-tab");
        assert!(screen.pane_has_focus(), "{leave}");
        screen.keys(leave);
        assert!(screen.field_has_focus(), "{leave}");
    }
    assert!(!screen.is_open());
}

#[gpui::test]
fn a_folder_that_is_not_there_is_said_to_be_gone(cx: &mut TestAppContext) {
    let mut screen = open("details-folder", cx);
    let id = screen.show("a.zip", JobState::Completed);
    screen.select(&[id]);
    screen.keys("secondary-i");
    assert_eq!(screen.shown().folder.unwrap(), PathBuf::from("/nowhere"));
    // Close, the link's button and the folder's.
    screen.keys("shift-tab shift-tab shift-tab enter");
    assert_eq!(screen.told(), ["The folder isn’t there."]);
}

/// A video goes to one folder and its sound alone to another, so before one
/// of them is chosen there is none to name.
#[gpui::test]
fn a_folder_is_named_once_the_quality_is_chosen(cx: &mut TestAppContext) {
    let mut screen = open("details-waits", cx);
    let id = screen.show("talk", JobState::Paused);
    let mut job = screen.read(|view| view.list.get(id).unwrap().job.clone());
    screen.select(&[id]);
    screen.keys("secondary-i");
    let mut told = |awaiting_choice: bool, folder: &str| {
        job.details.awaiting_choice = awaiting_choice;
        job.details.folder = Some(folder.into());
        screen.change(CoreEvent::Changed(job.clone()));
        screen.shown().folder
    };
    assert_eq!(told(true, "/downloads"), None);
    let video = "/downloads/Video";
    assert_eq!(told(false, video), Some(video.into()));
}

#[gpui::test]
fn what_the_pane_is_about_stays_in_sight(cx: &mut TestAppContext) {
    let mut screen = open("details-sight", cx);
    screen.fill(15);
    // The tenth of them from the top is above the foot of the list, where the
    // pane will be.
    let list = screen.at("the list");
    let row = screen.at("row 6.zip");
    assert!(row.bottom() <= list.bottom() && row.bottom() > list.bottom() - px(DETAILS_H));
    screen.click("row 6.zip");
    screen.keys("secondary-i");
    let (list, row) = (screen.at("the list"), screen.at("row 6.zip"));
    assert!(row.top() >= list.top() && row.bottom() <= list.bottom());
}

// ---- what it costs ----------------------------------------------------------

/// Fifty downloads run, and the core tells of all of them ten times a second.
#[gpui::test]
fn the_pane_is_drawn_no_more_often_than_the_core_speaks(cx: &mut TestAppContext) {
    const TIMES: u64 = 50;
    let mut screen = open("details-cost", cx);
    let name = |at| format!("{at}.zip");
    let show = |at| screen.show_with(&name(at), JobState::Downloading, 1);
    let ids: Vec<_> = (0..50).map(show).collect();
    screen.select(&ids[..1]);
    let mut on_disk = 1;
    let mut run = |screen: &mut Screen, only_others: bool| {
        let before = screen.drawn();
        for _ in 0..TIMES {
            on_disk += 1;
            let all = ids.iter().skip(usize::from(only_others));
            let ranges: std::sync::Arc<[JobRange]> = [JobRange {
                start: 0,
                end: on_disk,
                is_writing: true,
            }]
            .into();
            let batch = all.map(|&id| JobProgress {
                ranges: Some(ranges.clone()),
                ..progress(id, on_disk)
            });
            screen.change(CoreEvent::Progress(batch.collect()));
            screen
                .cx
                .executor()
                .advance_clock(Duration::from_millis(100));
            screen.cx.run_until_parked();
        }
        let after = screen.drawn();
        (after.0 - before.0, after.1 - before.1)
    };

    let (pane, _) = run(&mut screen, false);
    assert_eq!(pane, 0, "closed");
    screen.keys("secondary-i");
    let (pane, _) = run(&mut screen, false);
    assert_eq!(pane as u64, TIMES);
    // Of the others it says nothing. What is left is its own graph, which
    // goes on by a second in each second.
    let (pane, _) = run(&mut screen, true);
    assert!(pane as u64 <= TIMES / 10 + 1);

    // What happens in the pane alone leaves the list as it is.
    screen.tab("tab Speed");
    screen.keys("left");
    let before = screen.drawn();
    screen.keys("right");
    assert_eq!(screen.pane(DetailsPane::tab), Tab::Speed);
    let after = screen.drawn();
    assert!(after.0 > before.0);
    assert_eq!(after.1, before.1);
}

#[gpui::test]
fn the_speed_has_a_sample_for_each_second(cx: &mut TestAppContext) {
    let mut screen = open("details-speed", cx);
    let id = screen.show_with("a.zip", JobState::Downloading, 100);
    let resting = screen.show("b.zip", JobState::Paused);
    screen.change(CoreEvent::Progress(vec![progress(id, 100)]));
    screen.second();
    screen.change(CoreEvent::Progress(vec![progress(id, 160)]));
    screen.second();
    screen.second();
    // They were taken while the pane was closed.
    screen.select(&[id]);
    screen.keys("secondary-i");
    let shown = screen.shown();
    let down: Vec<_> = shown.speeds.samples().iter().map(|it| it.down).collect();
    assert_eq!(down, [40, 40, 40]);
    // 60 bytes in the two seconds between the first look and the last.
    assert_eq!(shown.average_speed, Some(30));
    screen.tab("tab Speed");
    screen.at("speed graph");
    screen.second();
    assert_eq!(screen.shown().speeds.samples().len(), 4);

    screen.select(&[resting]);
    let shown = screen.shown();
    assert!(shown.speeds.samples().is_empty());
    assert_eq!(shown.average_speed, None);
}
