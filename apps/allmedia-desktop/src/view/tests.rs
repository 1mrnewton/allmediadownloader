//! The window as a whole, used with the keyboard and the mouse as a person
//! would. It is drawn without a screen, over a core that downloads from a
//! server on this machine.

use std::{path::PathBuf, thread, time::Instant};

use allmedia_core::{AddRequest, Core, CoreConfig, FailureKind, JobDetails, JobProgress, JobState};
use allmedia_ipc::{Client, Endpoint, Link, Reply, Request};
use allmedia_testkit::{Server, ServerConfig, serve};
use gpui::{
    Bounds, Entity, Modifiers, MouseButton, Pixels, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, point, px, size,
};
use tokio::runtime::Runtime;

use super::{model::Area, *};
mod choosing;
mod closed;
mod copied;
mod crashed;
mod details;
mod facts;
mod fresh;
mod hand_over;
mod logins;
mod notices;
mod offers;
mod opened;
mod pictures;
mod settings;
mod sidebar;
mod torrent_rows;
mod torrents;
mod tray;

use crate::{
    do_for_others, input,
    instance::{self, Place, take_place},
    quit::wait_for,
    testing::{Folders, PATIENCE},
    theme::{MS_SCROLLBAR_HIDE, ROW_H, ReduceMotion, ThemeChoice},
    ui::{Dialog, DialogText},
};

/// How long the server takes for each 16 KiB of a download that has to be
/// running for as long as a test looks at it.
const SLOW: Duration = Duration::from_millis(100);

struct Screen<'a> {
    view: Entity<MainView>,
    cx: &'a mut VisualTestContext,
    folders: Folders,
    server: Server,
    runtime: Runtime,
}

/// What a window works with, and what is left when it is closed.
struct Ground {
    folders: Folders,
    server: Server,
    runtime: Runtime,
}

impl Ground {
    fn new(name: &str) -> Self {
        let runtime = Runtime::new().unwrap();
        let server = runtime.block_on(serve(ServerConfig::new(64 * 1024)));
        Self {
            folders: Folders::new(name),
            server,
            runtime,
        }
    }
}

/// Opens the window with an empty list.
fn open<'a>(name: &str, cx: &'a mut TestAppContext) -> Screen<'a> {
    let ground = Ground::new(name);
    let config = CoreConfig::new(&ground.folders.0.downloads);
    let mut screen = open_on(ground, config, cx);
    screen.until("the empty list", |view| {
        view.list.area(Filter::All) == Area::NoDownloads
    });
    screen
}

/// Opens the window over a core that is set up like this.
fn open_on(ground: Ground, config: CoreConfig, cx: &mut TestAppContext) -> Screen<'_> {
    let Ground {
        folders,
        server,
        runtime,
    } = ground;
    let downloads = SaveFolder {
        system: config.download_dir.clone(),
        given: config.save_to.clone(),
    };
    let core = Core::start(config).unwrap();
    // The core answers from threads of its own.
    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_global(ThemeChoice::Dark.theme(cx.window_appearance()));
        cx.set_global(ReduceMotion(true));
        input::bind_keys(cx);
    });
    let (view, cx) = cx.add_window_view(move |window, cx| {
        let cookies = cx.new(|cx| Cookies::new(core.clone(), cx));
        MainView::new(core, ".SystemUIFont", downloads, cookies, window, cx)
    });
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.update(|window, _| window.activate_window());
    Screen {
        view,
        cx,
        folders,
        server,
        runtime,
    }
}

impl Screen<'_> {
    fn read<T>(&mut self, read: impl FnOnce(&MainView) -> T) -> T {
        self.view.read_with(self.cx, |view, _| read(view))
    }

    /// Lets the window work until `holds`.
    fn until(&mut self, what: &str, holds: impl Fn(&MainView) -> bool) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            if self.read(&holds) {
                return;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the window work for long enough to see that nothing comes.
    fn a_while(&mut self) {
        for _ in 0..20 {
            self.cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Puts a download in the list that the core knows nothing about.
    fn show(&mut self, name: &str, state: JobState) -> JobId {
        self.show_with(name, state, 250)
    }

    /// The same, with this many bytes on disk.
    fn show_with(&mut self, name: &str, state: JobState, downloaded: u64) -> JobId {
        let job = JobView {
            id: JobId::new(),
            url: format!("https://bob:hunter2@files.test/{name}?token=tok3n"),
            name: name.to_owned(),
            dest: (state == JobState::Completed).then(|| PathBuf::from("/nowhere").join(name)),
            state,
            total: Some(1000),
            downloaded,
            created_at: 0,
            details: JobDetails::default(),
        };
        let id = job.id;
        self.change(CoreEvent::Added(job));
        id
    }

    fn change(&mut self, event: CoreEvent) {
        self.view.update(self.cx, |view, cx| view.apply(event, cx));
        self.cx.run_until_parked();
    }

    /// Downloads a file from the server until it is in `state`.
    fn download(&mut self, path: &str, len: usize, state: JobState) -> JobId {
        self.server.add_file(path, len, "\"v1\"");
        if state != JobState::Completed {
            self.server.set_chunk_delay(path, SLOW);
        }
        let core = self.read(|view| view.core.clone());
        let link = self.server.url_for(path);
        let id = wait_for(core.add(AddRequest::new(link)), PATIENCE)
            .unwrap()
            .unwrap();
        self.until("the download", |view| {
            view.list
                .get(id)
                .is_some_and(|row| row.job.state == state && row.job.downloaded > 0)
        });
        id
    }

    fn select(&mut self, ids: &[JobId]) {
        let ids = ids.to_vec();
        self.view.update(self.cx, |view, cx| {
            let order = view.order();
            for (at, id) in ids.into_iter().enumerate() {
                if at == 0 {
                    view.selection.select(id);
                } else {
                    view.selection.toggle(id, &order);
                }
            }
            cx.notify();
        });
        self.cx.run_until_parked();
    }

    fn selected(&mut self) -> Vec<JobId> {
        self.read(MainView::selected)
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn place(&mut self, name: &'static str) -> gpui::Bounds<Pixels> {
        self.cx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name} is not on the screen"))
    }

    /// Whether it has been drawn. gpui does not forget what was drawn once,
    /// so this can't tell that something is gone.
    fn has_drawn(&mut self, name: &'static str) -> bool {
        self.cx.debug_bounds(name).is_some()
    }

    /// Draws every region of the window anew. gpui keeps what was drawn of the
    /// last two frames apart, and a frame that takes a region from the one
    /// before has nothing of it in its own: what was drawn once can't be found
    /// after the next frame.
    fn draw_again(&mut self) {
        self.view.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }

    fn press(&mut self, name: &'static str, button: MouseButton) {
        let at = self.place(name).center();
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx
            .simulate_mouse_down(at, button, Modifiers::default());
        self.cx.simulate_mouse_up(at, button, Modifiers::default());
        self.cx.run_until_parked();
    }

    /// A row shows its buttons under the pointer.
    fn point_at(&mut self, name: &'static str) {
        let at = self.place(name).center();
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn click(&mut self, name: &'static str) {
        self.press(name, MouseButton::Left);
    }

    /// The toasts that are open.
    fn told(&mut self) -> Vec<String> {
        let toasts = self.read(|view| view.toasts.clone());
        toasts.read_with(self.cx, |toasts, _| {
            toasts.texts().iter().map(|text| text.to_string()).collect()
        })
    }

    fn list_has_focus(&mut self) -> bool {
        let view = self.view.clone();
        self.cx
            .update(|window, cx| view.read(cx).list_focus.is_focused(window))
    }

    fn field_has_focus(&mut self) -> bool {
        let view = self.view.clone();
        self.cx
            .update(|window, cx| view.read(cx).input.focus_handle(cx).is_focused(window))
    }

    fn focus_list(&mut self) {
        let view = self.view.clone();
        self.cx
            .update(|window, cx| window.focus(&view.read(cx).list_focus));
        self.cx.run_until_parked();
    }

    fn has_menu(&mut self) -> bool {
        self.read(|view| view.row_menu.is_some())
    }

    /// The question that is open, as it is shown.
    fn asks(&mut self) -> Option<String> {
        let asking = self.read(|view| view.asking.as_ref().map(|open| open.dialog.clone()))?;
        Some(asking.read_with(self.cx, |dialog, _| dialog.title().to_string()))
    }

    /// What the link field holds that was refused, and what is said of it.
    fn refusal(&mut self) -> Option<(String, String)> {
        self.read(|view| {
            let refused = view.not_a_link.as_ref()?;
            Some((refused.text.clone(), refused.why.to_string()))
        })
    }

    fn copy(&mut self, text: &str) {
        self.cx
            .write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }

    fn typed(&mut self) -> String {
        let view = self.view.clone();
        self.cx
            .update(|_, cx| view.read(cx).input.read(cx).text().to_owned())
    }
}

fn failed() -> JobState {
    JobState::Failed {
        reason: "GET https://bob:hunter2@files.test/b.zip?token=tok3n: 403".to_owned(),
    }
}

// ---- the scrollbar ----------------------------------------------------------

impl Screen<'_> {
    /// Fifteen or three downloads that are all done, so nothing moves by
    /// itself. The first of them is the last row.
    fn fill(&mut self, count: usize) {
        for at in 0..count {
            self.show(&format!("{at}.zip"), JobState::Completed);
        }
    }

    /// The thumb of the list's scrollbar, while it shows. The window
    /// remembers where it was last, also when it is gone.
    fn thumb(&mut self) -> Option<Bounds<Pixels>> {
        self.cx.run_until_parked();
        let bar = self.read(|view| view.scrollbar.clone());
        let is_shown = bar.read_with(self.cx, |bar, _| bar.is_shown());
        self.cx.debug_bounds("thumb").filter(|_| is_shown)
    }

    fn wheel(&mut self, down: f32) {
        let position = self.place("the list").center();
        self.cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-down))),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    fn rest(&mut self) {
        let rest = Duration::from_millis(MS_SCROLLBAR_HIDE + 1);
        self.cx.executor().advance_clock(rest);
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn the_scrollbar_of_the_list_shows_while_it_is_needed(cx: &mut TestAppContext) {
    let mut screen = open("scrollbar", cx);
    screen.fill(15);
    let list = screen.place("the list");
    assert!(list.size.height < px(15. * ROW_H));
    assert_eq!(screen.thumb(), None);

    screen.wheel(ROW_H);
    let thumb = screen.thumb().expect("a thumb while it scrolls");
    assert!(list.contains(&thumb.origin) && thumb.top() > list.top());
    // It is beside what a row has at its end, and not over it.
    screen.point_at("row 10.zip");
    assert!(thumb.left() >= screen.place("more 10.zip").right());

    // Further than there is: the thumb is at the end, and so is the last row,
    // all of it and with no gap under it.
    screen.wheel(100. * ROW_H);
    let thumb = screen.thumb().expect("a thumb at the end");
    let last = screen.place("row 0.zip");
    assert_eq!(
        (thumb.bottom(), last.bottom()),
        (list.bottom(), list.bottom())
    );
    assert_eq!(last.size.height, px(ROW_H));
    screen.rest();
    assert_eq!(screen.thumb(), None);

    // While the pointer is in its lane, and a moment longer.
    let lane = point(list.right() - px(2.), list.center().y);
    screen
        .cx
        .simulate_mouse_move(lane, None, Modifiers::default());
    screen.rest();
    assert_eq!(screen.thumb(), Some(thumb));
    screen.point_at("row 0.zip");
    screen.rest();
    assert_eq!(screen.thumb(), None);

    // The keyboard and a filter take the list along.
    screen.focus_list();
    screen.keys("up");
    assert!(screen.thumb().is_some());
    screen.rest();
    screen.keys("secondary-4");
    assert_eq!(screen.thumb().expect("a thumb").top(), list.top());
}

#[gpui::test]
fn a_short_list_has_no_scrollbar(cx: &mut TestAppContext) {
    let mut screen = open("scrollbar-none", cx);
    screen.fill(3);
    screen.wheel(ROW_H);
    let list = screen.place("the list");
    let lane = point(list.right() - px(2.), list.center().y);
    screen
        .cx
        .simulate_mouse_move(lane, None, Modifiers::default());
    screen.focus_list();
    screen.keys("down down secondary-4");
    // Not once in all of that.
    assert!(!screen.has_drawn("thumb"));
}

// ---- the row menu -----------------------------------------------------------

#[gpui::test]
fn the_row_menu_opens_by_more_a_right_click_and_the_keyboard(cx: &mut TestAppContext) {
    let mut screen = open("menu-opens", cx);
    let first = screen.show("a.zip", JobState::Paused);
    let second = screen.show("b.zip", JobState::Paused);

    screen.point_at("row a.zip");
    screen.click("more a.zip");
    assert!(screen.has_menu());
    // It is about the row it stands beside.
    assert_eq!(screen.selected(), [first]);
    screen.keys("escape");
    assert!(!screen.has_menu());
    assert!(screen.list_has_focus());

    screen.press("row b.zip", MouseButton::Right);
    assert!(screen.has_menu());
    assert_eq!(screen.selected(), [second]);
    screen.keys("escape");
    assert!(!screen.has_menu() && screen.list_has_focus());

    screen.keys("alt-enter");
    assert!(screen.has_menu());
    assert_eq!(screen.selected(), [second]);
    // The first item is ready to be chosen, below the button.
    let (item, more) = (screen.place("item Resume"), screen.place("more b.zip"));
    assert!(item.top() > more.bottom(), "{item:?} {more:?}");
    screen.keys("escape");
    assert!(!screen.has_menu() && screen.list_has_focus());
    // The list goes on from where it was.
    screen.keys("down");
    assert_eq!(screen.selected(), [first]);
}

#[gpui::test]
fn the_row_menu_acts_on_the_whole_selection(cx: &mut TestAppContext) {
    let mut screen = open("menu-acts", cx);
    let first = screen.download("/a.bin", 4 << 20, JobState::Downloading);
    let second = screen.download("/b.bin", 4 << 20, JobState::Downloading);
    let other = screen.download("/c.bin", 4 << 20, JobState::Downloading);
    screen.select(&[first, second]);

    // A row of the selection leaves it as it is.
    screen.press("row a.bin", MouseButton::Right);
    let mut selected = screen.selected();
    selected.sort_by_key(|id| *id != first);
    assert_eq!(selected, [first, second]);
    screen.click("item Pause");
    assert!(!screen.has_menu());
    screen.until("both to be paused", |view| {
        [first, second]
            .iter()
            .all(|&id| view.list.get(id).unwrap().job.state == JobState::Paused)
    });
    let left = screen.read(|view| view.list.get(other).unwrap().job.state.clone());
    assert_eq!(left, JobState::Downloading);

    // A row outside of it is selected first.
    screen.press("row c.bin", MouseButton::Right);
    assert_eq!(screen.selected(), [other]);
}

/// Section 5.9 of the design: what does not apply is not there, nor is a line
/// with nothing beside it.
#[gpui::test]
fn the_row_menu_has_only_what_applies(cx: &mut TestAppContext) {
    const LAST: &str = " | Remove from list";
    let mut screen = open("menu-states", cx);
    let queued = screen.show("queued.zip", JobState::Queued);
    let finding = screen.show("finding.zip", JobState::Probing);
    let running = screen.show("running.zip", JobState::Downloading);
    let paused = screen.show("paused.zip", JobState::Paused);
    let finishing = screen.show("finishing.zip", JobState::Finalizing);
    let done = screen.show("done.zip", JobState::Completed);
    let broken = screen.show("broken.zip", failed());
    let waiting = screen.show("waiting", JobState::Paused);
    let mut job = screen.read(|view| view.list.get(waiting).unwrap().job.clone());
    job.details.awaiting_choice = true;
    screen.change(CoreEvent::Changed(job));
    screen.view.update(screen.cx, |view, _| {
        view.list.leave_to_user(waiting, true);
        assert!(view.list.waits(waiting));
    });

    let open_and_link = format!("Open · {} · Copy link", words::SHOW_IN_FOLDER);
    for (what, ids, items) in [
        ("queued", vec![queued], "Pause · Start now | Copy link"),
        ("finding media", vec![finding], "Pause | Copy link"),
        ("downloading", vec![running], "Pause | Copy link"),
        ("paused", vec![paused], "Resume | Copy link"),
        ("finishing", vec![finishing], "Copy link"),
        ("failed", vec![broken], "Retry | Copy link · Copy details"),
        ("waiting", vec![waiting], "Choose quality… | Copy link"),
        ("done", vec![done], &open_and_link),
        // Pause while there is anything to pause, and Retry only for failed
        // ones alone: Resume tries them again too.
        (
            "running and paused",
            vec![running, paused],
            "Pause | Copy link",
        ),
        (
            "running and failed",
            vec![running, broken],
            "Pause | Copy link · Copy details",
        ),
        (
            "paused and failed",
            vec![paused, broken],
            "Resume | Copy link · Copy details",
        ),
        (
            "paused and waiting",
            vec![paused, waiting],
            "Resume · Choose quality… | Copy link",
        ),
        (
            "done and failed",
            vec![done, broken],
            &format!("Retry | {open_and_link} · Copy details"),
        ),
        (
            "all of them",
            vec![
                queued, finding, running, paused, finishing, done, broken, waiting,
            ],
            &format!("Pause · Start now · Choose quality… | {open_and_link} · Copy details"),
        ),
    ] {
        let entries = screen
            .view
            .update(screen.cx, |view, cx| view.row_menu_entries(&ids, cx));
        let groups = entries.split(|entry| entry.text().is_none());
        let shown: Vec<String> = groups
            .map(|group| {
                let texts: Vec<&str> = group.iter().filter_map(|entry| entry.text()).collect();
                texts.join(" · ")
            })
            .collect();
        let has_file = ids.contains(&done);
        let deletes = if has_file { " · Delete file…" } else { "" };
        assert_eq!(
            shown.join(" | "),
            format!("{items}{LAST}{deletes}"),
            "{what}"
        );
    }
}

#[gpui::test]
fn the_keyboard_goes_through_the_items_that_are_there(cx: &mut TestAppContext) {
    let mut screen = open("menu-keys", cx);
    screen.show("a.zip", JobState::Paused);
    screen.press("row a.zip", MouseButton::Right);
    for gone in ["item Start now", "item Choose quality…", "item Open"] {
        assert!(!screen.has_drawn(gone), "{gone}");
    }
    screen.keys("escape alt-enter down enter");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|link| link.contains("files.test/a.zip")));
}

#[gpui::test]
fn the_menu_bar_offers_what_the_row_menu_has(cx: &mut TestAppContext) {
    let mut screen = open("menu-same", cx);
    for state in [
        JobState::Queued,
        JobState::Downloading,
        JobState::Paused,
        JobState::Finalizing,
        JobState::Completed,
        failed(),
    ] {
        let id = screen.show("a.zip", state.clone());
        screen.select(&[id]);
        let offers = screen.view.update(screen.cx, |view, _| view.offers());
        let every = commands::groups(offers.toggle).into_iter().flatten();
        for command in every {
            let allowed = screen.read(|view| view.list.allows(command, &[id]));
            assert_eq!(offers.allow(command), allowed);
            let Some(action) = command.action(offers.toggle, false) else {
                continue;
            };
            let on_offer = screen
                .cx
                .update(|window, cx| window.is_action_available(action.as_ref(), cx));
            assert_eq!(on_offer, allowed, "{command:?} for {state:?}");
        }
        screen.change(CoreEvent::Removed(id));
    }
}

#[gpui::test]
fn a_details_report_holds_no_secret(cx: &mut TestAppContext) {
    let mut screen = open("menu-report", cx);
    screen.show("b.zip", failed());
    screen.press("row b.zip", MouseButton::Right);
    screen.click("item Copy details");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    let copied = copied.unwrap();
    assert!(copied.contains("https://files.test/b.zip"), "{copied}");
    for secret in ["bob", "hunter2", "token", "tok3n"] {
        assert!(!copied.contains(secret), "{copied}");
    }
}

/// The link has no path to name it by, and the core names it by the host.
#[gpui::test]
fn a_download_named_by_its_link_shows_no_secret(cx: &mut TestAppContext) {
    let mut screen = open("named-by-link", cx);
    let core = screen.read(|view| view.core.clone());
    let link = screen.server.url_for("/?token=tok3n");
    let link = link.to_string().replacen("://", "://bob:hunter2@", 1);
    let request = AddRequest {
        paused: true,
        ..AddRequest::new(&link)
    };
    let id = wait(core.add(request)).unwrap();
    screen.until("the download", |view| view.list.get(id).is_some());
    let mut job = screen.read(|view| view.list.get(id).unwrap().job.clone());
    assert_eq!(job.name, "127.0.0.1");
    job.state = failed();
    job.downloaded = 250;
    screen.change(CoreEvent::Changed(job));

    screen.select(&[id]);
    screen.focus_list();
    let shown = screen.read(|view| view.list.get(id).unwrap().name().into_owned());
    screen.keys("delete");
    let title = screen.asks().unwrap();
    screen.keys("escape alt-enter");
    screen.click("item Copy details");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    for said in [shown, title, copied.unwrap()] {
        assert!(said.contains("127.0.0.1"), "{said}");
        for secret in ["bob", "hunter2", "token", "tok3n"] {
            assert!(!said.contains(secret), "{said}");
        }
    }
}

// ---- removing ---------------------------------------------------------------

#[gpui::test]
fn removing_a_finished_download_asks_nothing(cx: &mut TestAppContext) {
    let mut screen = open("remove-done", cx);
    let id = screen.download("/a.bin", 1000, JobState::Completed);
    let file = screen.folders.0.downloads.join("a.bin");
    assert!(file.exists());
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("delete");
    assert_eq!(screen.asks(), None);
    screen.until("the row to go", |view| view.list.get(id).is_none());
    assert!(file.exists());
}

#[gpui::test]
fn deleting_a_file_asks_first(cx: &mut TestAppContext) {
    let mut screen = open("delete-file", cx);
    let id = screen.download("/a.bin", 1000, JobState::Completed);
    let file = screen.folders.0.downloads.join("a.bin");
    let ask = |screen: &mut Screen| {
        screen.press("row a.bin", MouseButton::Right);
        screen.click("item Delete file…");
        assert_eq!(screen.asks().as_deref(), Some("Delete “a.bin”?"));
    };

    // Return does nothing: Cancel has the focus, and Space presses it.
    ask(&mut screen);
    screen.keys("enter");
    assert!(screen.asks().is_some());
    screen.keys("space");
    assert_eq!(screen.asks(), None);
    ask(&mut screen);
    screen.keys("escape");
    assert_eq!(screen.asks(), None);
    screen.a_while();
    assert!(file.exists() && screen.read(|view| view.list.get(id).is_some()));
    assert!(screen.list_has_focus());

    // On the button that deletes, it does.
    ask(&mut screen);
    screen.keys("tab enter");
    screen.until("the row to go", |view| view.list.get(id).is_none());
    // The core says that it is gone before it deletes it.
    screen.until("the file to go", |_| !file.exists());
}

#[gpui::test]
fn removing_a_running_download_asks_first(cx: &mut TestAppContext) {
    let mut screen = open("remove-running", cx);
    let id = screen.download("/a.bin", 4 << 20, JobState::Downloading);
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("backspace");
    assert_eq!(screen.asks().as_deref(), Some("Remove “a.bin”?"));
    // Not with the key that opened it, nor with any other.
    screen.keys("backspace delete enter");
    assert!(screen.asks().is_some());
    screen.a_while();
    assert!(screen.read(|view| view.list.get(id).is_some()));
    screen.keys("tab enter");
    assert_eq!(screen.asks(), None);
    screen.until("the row to go", |view| view.list.get(id).is_none());
}

#[gpui::test]
fn a_download_without_a_byte_is_not_dropped_without_a_question(cx: &mut TestAppContext) {
    let mut screen = open("remove-empty", cx);
    // Waiting its turn, stopped before it began, failed before it began,
    // waiting for the server.
    for (name, state) in [
        ("a.zip", JobState::Queued),
        ("b.zip", JobState::Paused),
        ("c.zip", failed()),
        ("d.zip", JobState::Probing),
    ] {
        let id = screen.show_with(name, state, 0);
        screen.select(&[id]);
        screen.focus_list();
        screen.keys("delete");
        let question = format!("Remove “{name}”?");
        assert_eq!(screen.asks(), Some(question));
        screen.keys("escape");
        assert_eq!(screen.asks(), None);
        assert!(screen.read(|view| view.list.get(id).is_some()));
    }

    // Cancel, the button before More, is the only one on a row that removes.
    screen.point_at("row d.zip");
    let more = screen.place("more d.zip");
    let cancel = more.center() - point(more.size.width + px(4.), px(0.));
    // A press on a button that has only just come there is ignored.
    screen.until("the row to have stood for a second", |view| {
        let moved = view.list.get(view.order()[0]).unwrap().remove_moved;
        moved.is_none_or(|then| then.elapsed() > Duration::from_secs(1))
    });
    screen.cx.simulate_click(cancel, Modifiers::default());
    screen.cx.run_until_parked();
    assert_eq!(screen.asks().as_deref(), Some("Remove “d.zip”?"));
}

#[gpui::test]
fn several_downloads_are_counted(cx: &mut TestAppContext) {
    let mut screen = open("remove-several", cx);
    let done = screen.download("/a.bin", 1000, JobState::Completed);
    let running = screen.download("/b.bin", 4 << 20, JobState::Downloading);
    let file = screen.folders.0.downloads.join("a.bin");
    screen.select(&[done, running]);
    screen.focus_list();
    screen.keys("delete");
    assert_eq!(screen.asks().as_deref(), Some("Remove 2 downloads?"));
    screen.keys("tab enter");
    screen.until("both to go", |view| view.list.order(Filter::All).is_empty());
    // Nobody ticked the box that deletes finished files.
    assert!(file.exists());
}

#[gpui::test]
fn unfinished_downloads_are_counted_in_the_question(cx: &mut TestAppContext) {
    let mut screen = open("remove-counts", cx);
    let ids = [
        screen.show("a.zip", JobState::Paused),
        screen.show("b.zip", JobState::Completed),
        screen.show("c.zip", failed()),
    ];
    let question = screen.read(|view| view.list.remove_question(&ids)).unwrap();
    assert!(
        question.body.starts_with("2 of them aren’t finished."),
        "{}",
        question.body
    );
    // Finished ones alone lose nothing.
    assert!(screen.read(|view| view.list.remove_question(&ids[1..2]).is_none()));
}

#[gpui::test]
fn a_change_that_some_refuse_is_told_with_the_numbers(cx: &mut TestAppContext) {
    let mut screen = open("some-refused", cx);
    let known = screen.download("/a.bin", 4 << 20, JobState::Downloading);
    // The core knows nothing of this one and refuses.
    let unknown = screen.show("b.zip", JobState::Downloading);
    screen.select(&[known, unknown]);
    screen.focus_list();
    screen.keys("space");
    screen.until("the first to be paused", |view| {
        view.list.get(known).unwrap().job.state == JobState::Paused
    });
    screen.a_while();
    let toasts = screen.read(|view| view.toasts.clone());
    let said = toasts.read_with(screen.cx, |toasts, _| toasts.texts());
    assert_eq!(said, ["1 of 2 downloads couldn’t be paused."]);
}

// ---- keys while something is open -------------------------------------------

#[gpui::test]
fn the_lists_keys_do_nothing_while_a_menu_or_a_dialog_is_open(cx: &mut TestAppContext) {
    const KEYS: [&str; 7] = [
        "delete",
        "backspace",
        "space",
        "secondary-a",
        "secondary-2",
        "secondary-l",
        "alt-enter",
    ];
    let mut screen = open("keys-closed", cx);
    let first = screen.download("/a.bin", 4 << 20, JobState::Downloading);
    screen.show("b.zip", JobState::Paused);
    let check = |screen: &mut Screen, open: &str| {
        for key in KEYS {
            screen.keys(key);
            assert_eq!(screen.selected(), [first], "{key} in a {open}");
            let (filter, state) = screen.read(|view| {
                let state = view.list.get(first).unwrap().job.state.clone();
                (view.filter, state)
            });
            assert_eq!(filter, Filter::All.into(), "{key} in a {open}");
            assert_eq!(state, JobState::Downloading, "{key} in a {open}");
        }
    };

    screen.press("row a.bin", MouseButton::Right);
    check(&mut screen, "menu");
    assert!(screen.has_menu());
    assert_eq!(screen.asks(), None);
    screen.keys("escape");

    // Here Space would press Cancel, which has the focus. So from the panel.
    screen.keys("delete tab");
    let title = screen.asks();
    assert!(title.is_some());
    for key in KEYS.into_iter().filter(|key| *key != "space") {
        screen.keys(key);
        assert_eq!(screen.asks(), title, "{key}");
        assert_eq!(screen.selected(), [first], "{key}");
    }
    screen.keys("shift-tab space");
    assert_eq!(screen.asks(), None);
    screen.a_while();
    let state = screen.read(|view| view.list.get(first).unwrap().job.state.clone());
    assert_eq!(state, JobState::Downloading);
}

#[gpui::test]
fn a_second_dialog_gives_the_focus_back_to_where_it_was_before_the_first(cx: &mut TestAppContext) {
    let mut screen = open("two-dialogs", cx);
    screen.show("a.zip", JobState::Paused);
    let second = screen.show("b.zip", JobState::Paused);
    screen.select(&[second]);
    screen.focus_list();
    screen.keys("delete");
    assert_eq!(screen.asks().as_deref(), Some("Remove “b.zip”?"));
    // Something else asks while that is open.
    let view = screen.view.clone();
    let text = DialogText {
        title: "Quit now?".into(),
        body: "Two downloads are running.".into(),
        action: "Quit".into(),
    };
    let other = screen
        .cx
        .update(|window, cx| Dialog::open(text, true, window, cx));
    screen.cx.run_until_parked();
    assert_eq!(screen.asks(), None);
    let has_it = screen
        .cx
        .update(|window, cx| view.read(cx).list_focus.is_focused(window));
    assert!(!has_it);
    drop(other);
    screen.cx.run_until_parked();
    screen.cx.update(|_, _| ());
    screen.cx.run_until_parked();
    assert!(screen.list_has_focus());

    // The same through the window: a question in the place of a question.
    for answer in ["escape", "tab enter"] {
        screen.keys("delete");
        let ids = [second];
        screen.view.update_in(screen.cx, |view, window, cx| {
            view.ask_to_remove(&ids, window, cx);
        });
        screen.cx.run_until_parked();
        assert_eq!(screen.asks().as_deref(), Some("Remove “b.zip”?"));
        screen.keys(answer);
        assert_eq!(screen.asks(), None);
        assert!(screen.list_has_focus(), "{answer}");
    }
}

// ---- the link field ---------------------------------------------------------

#[gpui::test]
fn escape_clears_the_link_field_and_then_leaves_it(cx: &mut TestAppContext) {
    let mut screen = open("field-escape", cx);
    let id = screen.show("a.zip", JobState::Paused);
    assert!(screen.field_has_focus());
    screen.cx.simulate_input("https://files.test/a");
    screen.keys("escape");
    assert_eq!(screen.typed(), "");
    assert!(screen.field_has_focus());
    // Undo brings it back.
    screen.keys("secondary-z");
    assert_eq!(screen.typed(), "https://files.test/a");
    screen.keys("escape escape");
    assert!(screen.list_has_focus());
    assert_eq!(screen.selected(), [id]);
}

#[gpui::test]
fn a_refused_text_stays_in_the_field_and_the_field_says_so(cx: &mut TestAppContext) {
    let mut screen = open("field-refused", cx);
    screen.cx.simulate_input("not a link");
    screen.keys("enter");
    screen.until("the refusal", |view| view.not_a_link.is_some());
    assert_eq!(screen.typed(), "not a link");
    screen.cx.simulate_input("x");
    screen.cx.run_until_parked();
    assert!(screen.read(|view| view.not_a_link.is_none()));
}

#[gpui::test]
fn the_field_tells_apart_what_it_can_and_cannot_take(cx: &mut TestAppContext) {
    let mut screen = open("field-kinds", cx);
    for (typed, said) in [
        (
            "magnet:?xt=urn:btih:abc",
            "This link has a mistake in it. Copy it again.",
        ),
        (
            "ftp://files.test/a.zip",
            "FTP links can’t be downloaded yet.",
        ),
        ("https://", "This link has a mistake in it. Copy it again."),
        (
            "notalink",
            "This isn’t a link. Links start with http://, https:// or magnet:",
        ),
    ] {
        screen.cx.simulate_input(typed);
        screen.keys("enter");
        screen.until("the refusal", |view| view.not_a_link.is_some());
        assert_eq!(screen.refusal(), Some((typed.to_owned(), said.to_owned())));
        // The message is under the field, and nothing came into the list.
        let (field, message) = (screen.place("link field"), screen.place("link message"));
        assert!(message.top() > field.bottom() && message.left() == field.left());
        assert_eq!(
            screen.read(|view| view.list.area(Filter::All)),
            Area::NoDownloads
        );
        screen.keys("secondary-a backspace");
        assert!(screen.read(|view| view.not_a_link.is_none()));
    }
}

/// Three links and a word that is none, as they are copied from a list.
fn three_links_and(screen: &Screen, others: &[&str]) -> String {
    let mut lines: Vec<String> = ["a", "b", "c"]
        .map(|name| screen.server.url_for(&format!("/{name}.bin")).to_string())
        .into();
    lines.insert(1, others.join("\t"));
    lines.join("\r\n")
}

#[gpui::test]
fn several_links_are_added_at_once_and_the_refused_ones_stay(cx: &mut TestAppContext) {
    let mut screen = open("field-several", cx);
    screen.show("a.zip", JobState::Paused);
    let one = "This isn’t a link. Links start with http://, https:// or magnet:";
    let two = "2 links weren’t added. This link has a mistake in it. Copy it again.";
    let magnet = "magnet:?xt=urn:btih:abc";
    let mut rows = 1;
    for (refused, said) in [
        (&["notalink"][..], Some(one)),
        (&[magnet, "notalink"], Some(two)),
        (&[], None),
    ] {
        screen.keys("secondary-3");
        assert_eq!(screen.read(|view| view.filter), Filter::Paused.into());
        let copied = three_links_and(&screen, refused);
        screen.copy(&copied);
        screen.keys("secondary-l secondary-v enter");
        rows += 3;
        screen.until("the links", |view| {
            view.adding.is_none() && view.list.rows().len() == rows
        });
        let left = refused.join(" ");
        assert_eq!(screen.typed(), left);
        assert_eq!(screen.refusal(), said.map(|said| (left, said.to_owned())));
        assert!(screen.field_has_focus());
        // They can be seen.
        assert_eq!(screen.read(|view| view.filter), Filter::All.into());
        // The good ones are not brought back.
        screen.keys("secondary-z");
        assert_eq!(screen.typed(), refused.join(" "));
        assert_eq!(screen.told(), Vec::<String>::new());
        screen.keys("escape");
        assert!(screen.refusal().is_none());
    }
}

/// The longest sentence, in the smallest window.
#[gpui::test]
fn the_message_under_the_field_fits_the_window(cx: &mut TestAppContext) {
    let mut screen = open("field-message", cx);
    let (width, height) = crate::theme::WINDOW_MIN;
    screen.cx.simulate_resize(size(px(width), px(height)));
    screen.copy(&vec!["a://b"; 1200].join(" "));
    screen.keys("secondary-v enter");
    screen.until("the refusal", |view| view.not_a_link.is_some());
    let said = "1,200 links weren’t added. This isn’t a link. \
                Links start with http://, https:// or magnet:";
    assert_eq!(screen.refusal().unwrap().1, said);
    let (field, message) = (screen.place("link field"), screen.place("link message"));
    assert!(message.left() == field.left());
    assert!(message.right() < px(width), "{message:?}");
    // It takes two lines there, and one where there is room.
    let lines = message.size.height;
    screen.keys("backspace");
    screen.cx.simulate_resize(size(px(1120.), px(height)));
    screen.keys("enter");
    screen.until("the refusal", |view| view.not_a_link.is_some());
    assert!(screen.place("link message").size.height < lines);
}

#[gpui::test]
fn several_links_are_added_from_the_clipboard_too(cx: &mut TestAppContext) {
    let mut screen = open("clipboard-several", cx);
    screen.cx.simulate_input("hello");
    let copied = three_links_and(&screen, &["notalink", "ftp://files.test/a.zip"]);
    screen.copy(&copied);
    screen.keys("secondary-shift-v");
    screen.until("the links", |view| view.list.rows().len() == 3);
    let mut said = vec!["2 of 5 links weren’t added. 1 of them isn’t a link.".to_owned()];
    assert_eq!(screen.told(), said);
    // What is being typed is left alone.
    assert_eq!((screen.typed().as_str(), screen.refusal()), ("hello", None));

    for (copied, told) in [
        ("two words", "There’s no link on the clipboard.".to_owned()),
        ("", "There’s no link on the clipboard.".to_owned()),
        (
            "word",
            "The link wasn’t added. This isn’t a link. Links start with http://, https:// or magnet:"
                .to_owned(),
        ),
    ] {
        screen.copy(copied);
        screen.keys("secondary-shift-v");
        said.retain(|said| *said != told);
        said.push(told);
        let last = said.last().cloned();
        for _ in 0..200 {
            if screen.told().last() == last.as_ref() {
                break;
            }
            screen.a_while();
        }
        assert_eq!(screen.told(), said);
    }
    assert_eq!(screen.read(|view| view.list.rows().len()), 3);
}

/// A text that was refused is told in the same words whichever way it came:
/// typed into the field, with the start of the app, with a second start, and
/// from the browser.
#[gpui::test]
fn a_refused_text_is_told_in_the_same_words_by_all_four_ways(cx: &mut TestAppContext) {
    let mut screen = open("four-ways", cx);
    let data = screen.folders.0.data.clone();
    let Place::App(Ok(claimed)) = take_place(&data, &[]) else {
        panic!("not the app");
    };
    let core = screen.read(|view| view.core.clone());
    let (_reception, tasks) = claimed.serve(core.clone());
    screen.keep(|_| {});
    screen.cx.update(|_, cx| do_for_others(tasks, cx));
    // The newest toast. Another one is shown before each of the ways.
    let told = |screen: &mut Screen| screen.told().pop().unwrap();
    let next = |screen: &mut Screen| {
        screen
            .view
            .update(screen.cx, |view, cx| view.say("Next.", cx));
    };

    for (text, said) in [
        (
            "magnet:?xt=urn:btih:abc",
            "This link has a mistake in it. Copy it again.",
        ),
        (
            "MAGNET:?xt=a",
            "This link has a mistake in it. Copy it again.",
        ),
        (
            "ftp://bob:hunter2@files.test/a.zip",
            "FTP links can’t be downloaded yet.",
        ),
        (
            "ftps://files.test/a.zip",
            "FTP links can’t be downloaded yet.",
        ),
        (
            " sftp://files.test/a.zip ",
            "FTP links can’t be downloaded yet.",
        ),
        ("https://", "This link has a mistake in it. Copy it again."),
        (
            "http://files.test:port/a.zip",
            "This link has a mistake in it. Copy it again.",
        ),
        // Every part of this one is also in the sentence.
        (
            "link",
            "This isn’t a link. Links start with http://, https:// or magnet:",
        ),
        (
            "not a link",
            "This isn’t a link. Links start with http://, https:// or magnet:",
        ),
        (
            "file:///tmp/a.zip",
            "This isn’t a link. Links start with http://, https:// or magnet:",
        ),
    ] {
        let toast = format!("The link wasn’t added. {said}");
        screen.cx.simulate_input(text);
        screen.keys("enter");
        screen.until("the refusal", |view| view.not_a_link.is_some());
        assert_eq!(screen.refusal(), Some((text.to_owned(), said.to_owned())));
        screen.keys("secondary-a backspace");

        let links = instance::links([text.into()]);
        next(&mut screen);
        let refused = wait_for(instance::add_each(&core, links.clone()), PATIENCE).unwrap();
        screen.view.update(screen.cx, |view, cx| {
            view.opened_links_refused(&refused.unwrap(), cx)
        });
        assert_eq!(told(&mut screen), toast);

        next(&mut screen);
        let second = thread::spawn({
            let (data, links) = (data.clone(), links.clone());
            move || take_place(&data, &links)
        });
        // It ends once the window has come forward.
        while !second.is_finished() {
            screen.a_while();
        }
        assert!(matches!(second.join().unwrap(), Place::HandedOver));
        assert_eq!(told(&mut screen), toast);

        next(&mut screen);
        let client = Client::new(&Endpoint::new(&data).unwrap());
        let request = Request::Add { links };
        let reply = screen.runtime.block_on(client.send(&request, PATIENCE));
        // The browser hears it in the same words, too.
        match reply.unwrap() {
            Reply::Refused(refusal) => assert_eq!(refusal.message, said),
            reply => panic!("{reply:?}"),
        }
        while told(&mut screen) == "Next." {
            screen.a_while();
        }
        assert_eq!(told(&mut screen), toast);
    }
    assert_eq!(screen.read(|view| view.list.rows().len()), 0);
}

#[gpui::test]
fn links_of_a_second_start_that_are_refused_are_told_in_a_toast(cx: &mut TestAppContext) {
    let mut screen = open("second-refused", cx);
    let data = screen.folders.0.data.clone();
    let Place::App(Ok(claimed)) = take_place(&data, &[]) else {
        panic!("not the app");
    };
    let (_reception, tasks) = claimed.serve(screen.read(|view| view.core.clone()));
    screen.keep(|_| {});
    screen.cx.update(|_, cx| do_for_others(tasks, cx));

    let good = screen.server.url().to_string();
    let links = ["magnet:?xt=urn:btih:abc", &good, "notalink"].map(Link::new);
    let second = thread::spawn(move || take_place(&data, &links));
    // It ends once the window has come forward.
    while !second.is_finished() {
        screen.a_while();
    }
    assert!(matches!(second.join().unwrap(), Place::HandedOver));
    assert_eq!(
        screen.told(),
        ["2 of 3 links weren’t added. 1 of them has a mistake in it."]
    );
    screen.until("the good link", |view| {
        view.list.order(Filter::All).len() == 1
    });
}

// ---- the buttons of a row ---------------------------------------------------

#[gpui::test]
fn the_buttons_over_a_row_hide_all_of_the_time_behind_them(cx: &mut TestAppContext) {
    let mut screen = open("row-patch", cx);
    let id = screen.show("a.zip", JobState::Downloading);
    // As long as a time gets.
    for (eta_secs, time) in [(1128, "18m 48s left"), (36_000 + 3540, "10h 59m left")] {
        screen.change(CoreEvent::Progress(vec![JobProgress {
            id,
            downloaded: 250,
            total: Some(1000),
            speed: 1023 << 20,
            connections: 8,
            eta_secs: Some(eta_secs),
            ranges: None,
        }]));
        let today = screen.read(|view| view.today);
        let shown = screen.read(|view| view.list.get(id).unwrap().rate_text(today));
        assert_eq!(shown.1.as_deref(), Some(time));
        for width in [720., 880., 927.] {
            screen.cx.simulate_resize(size(px(width), px(480.)));
            screen.cx.run_until_parked();
            screen.point_at("row a.zip");
            let (row, patch) = (screen.place("row a.zip"), screen.place("patch a.zip"));
            let (time, more) = (screen.place("time a.zip"), screen.place("more a.zip"));
            assert!(patch.left() <= time.left(), "{width}: {patch:?} {time:?}");
            assert!(patch.right() == row.right() && time.right() < patch.right());
            assert!(patch.top() == row.top() && patch.bottom() >= time.bottom());
            // The buttons are at its end, where the column would have them.
            assert_eq!(more.right(), row.right() - px(16.), "{width}");
        }
    }
}

// ---- the order of Tab -------------------------------------------------------

#[gpui::test]
fn tab_goes_through_the_window_in_the_order_it_is_read(cx: &mut TestAppContext) {
    let mut screen = open("tab-order", cx);
    let first = screen.show("a.zip", failed());
    screen.show("b.zip", JobState::Paused);
    let nav = |screen: &mut Screen| {
        let view = screen.view.clone();
        screen
            .cx
            .update(|window, cx| view.read(cx).nav_focus.is_focused(window))
    };
    assert!(screen.field_has_focus());
    screen.cx.simulate_input("x");
    // Download, Pause all, Settings.
    screen.keys("tab");
    assert!(!screen.field_has_focus() && !nav(&mut screen));
    screen.keys("tab tab tab");
    assert!(nav(&mut screen));
    // The arrows move the ring, and Return chooses.
    screen.keys("down down");
    assert_eq!(screen.read(|view| view.filter), Filter::All.into());
    screen.keys("enter");
    assert_eq!(screen.read(|view| view.filter), Filter::Paused.into());
    screen.keys("up up enter");
    assert_eq!(screen.read(|view| view.filter), Filter::All.into());

    screen.keys("tab");
    assert!(screen.list_has_focus());
    // It is on a row, and a row that failed has two buttons.
    assert_eq!(screen.selected().len(), 1);
    screen.select(&[first]);
    screen.keys("tab");
    assert!(!screen.list_has_focus());
    screen.keys("enter");
    assert!(screen.has_menu());
    screen.keys("escape");
    assert!(screen.list_has_focus());
    screen.keys("tab tab");
    assert!(!screen.list_has_focus());
    screen.keys("shift-tab shift-tab");
    assert!(screen.list_has_focus());
    screen.keys("tab tab tab");
    assert!(screen.field_has_focus());
    // Back in the list it is on the row, whose buttons come after it.
    screen.keys("shift-tab");
    assert!(screen.list_has_focus());
    screen.keys("shift-tab");
    assert!(nav(&mut screen));
}

/// Nothing downloads, so nothing but the keyboard itself has the window drawn
/// again.
#[gpui::test]
fn tab_lands_on_the_first_row_of_a_list_at_rest(cx: &mut TestAppContext) {
    let mut screen = open("tab-idle", cx);
    screen.show("b.zip", JobState::Completed);
    let first = screen.show("a.zip", failed());
    // Neither Download nor Pause all has anything to do: the settings, the
    // filters, and then the list.
    screen.keys("tab tab");
    assert!(screen.has_drawn("ring All") && !screen.has_drawn("ring a.zip"));
    screen.keys("tab");
    assert!(screen.list_has_focus());
    assert_eq!(screen.selected(), [first]);
    assert!(screen.has_drawn("ring a.zip"));

    screen.keys("alt-enter");
    assert!(screen.has_menu());
    screen.keys("escape");
    assert!(screen.list_has_focus());

    // More and Retry of that row, and only then out of the list.
    for _ in 0..2 {
        screen.keys("tab");
        assert!(!screen.list_has_focus() && !screen.field_has_focus());
    }
    screen.keys("tab");
    assert!(screen.field_has_focus());
}

/// The filters are left while the keyboard is on another one than the chosen.
#[gpui::test]
fn tab_comes_back_to_the_chosen_filter(cx: &mut TestAppContext) {
    let mut screen = open("tab-filters", cx);
    screen.show("a.zip", JobState::Completed);
    screen.keys("tab tab down down");
    assert_eq!(screen.read(|view| view.nav_at), Filter::Paused.into());
    // Before it comes back: what changes on the way in is not drawn.
    screen.keys("tab");
    assert!(screen.list_has_focus());
    assert_eq!(screen.read(|view| view.nav_at), Filter::All.into());
}

/// A link that is added comes into view, so the filter that hid it is left.
#[gpui::test]
fn the_ring_is_on_all_after_a_link_was_added_under_another_filter(cx: &mut TestAppContext) {
    let mut screen = open("filter-add", cx);
    screen.show("a.zip", JobState::Completed);
    screen.keys("secondary-4");
    assert_eq!(screen.read(|view| view.filter), Filter::Done.into());
    let link = screen.server.url().to_string();
    screen.cx.simulate_input(&link);
    screen.keys("enter");
    screen.until("the link", |view| view.list.order(Filter::All).len() == 2);
    screen.until("the empty field", |view| view.adding.is_none());

    let before = screen.read(|view| (view.filter, view.nav_at));
    assert_eq!(before, (Filter::All.into(), Filter::All.into()));
    // Past the buttons, to the filters.
    for _ in 0..5 {
        let view = screen.view.clone();
        let is_there = screen
            .cx
            .update(|window, cx| view.read(cx).nav_focus.is_focused(window));
        if is_there {
            break;
        }
        assert!(!screen.has_drawn("ring All"));
        screen.keys("tab");
    }
    assert!(screen.has_drawn("ring All") && !screen.has_drawn("ring Done"));
    assert_eq!(screen.read(|view| view.filter), Filter::All.into());
}

// ---- toasts and the banner ---------------------------------------------------

impl Screen<'_> {
    /// Has two toasts come and closes one of them. What is open takes no press
    /// that is meant for them, and keeps the focus.
    fn close_a_toast_over_this(&mut self) {
        let focused = self.focused().expect("what is open has the focus");
        self.view.update(self.cx, |view, cx| {
            view.complain("The first.", cx);
            view.complain("The second.", cx);
        });
        self.cx.run_until_parked();
        assert_eq!(self.told(), ["The first.", "The second."]);
        self.click("toast close");
        assert_eq!(self.told().len(), 1, "one of them is closed");
        assert_eq!(self.focused().as_ref(), Some(&focused));
        // Nor does it go to a press beside the button.
        let beside = self.place("toast close").center() - point(px(60.), px(0.));
        self.cx.simulate_click(beside, Modifiers::default());
        assert_eq!(self.focused().as_ref(), Some(&focused));
        assert_eq!(self.told().len(), 1);
    }
}

#[gpui::test]
fn a_toast_can_be_closed_while_a_dialog_is_open(cx: &mut TestAppContext) {
    let mut screen = open("toast-dialog", cx);
    let id = screen.show("a.bin", JobState::Paused);
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("backspace");
    assert_eq!(screen.asks().as_deref(), Some("Remove “a.bin”?"));
    screen.close_a_toast_over_this();
    // Tab goes round in the dialog, past the other toast.
    let focused = screen.focused();
    screen.keys("tab");
    assert_ne!(screen.focused(), focused);
    screen.keys("tab");
    assert_eq!(screen.focused(), focused);
    screen.keys("escape");
    assert_eq!(screen.asks(), None);
    assert!(screen.list_has_focus());
    assert_eq!(screen.told().len(), 1, "the other one stays");
}

#[gpui::test]
fn a_toast_can_be_closed_while_a_crash_is_reported(cx: &mut TestAppContext) {
    let mut screen = open("toast-crash", cx);
    screen.offer_report("x");
    screen.close_a_toast_over_this();
    screen.keys("escape");
    assert!(!screen.offers_report() && screen.field_has_focus());
}

#[gpui::test]
fn a_folder_that_cannot_be_written_to_has_a_banner_until_it_can(cx: &mut TestAppContext) {
    let mut screen = open("banner", cx);
    let folder = screen.folders.0.downloads.clone();
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, "in the way").unwrap();
    let id = screen.show("a.zip", JobState::Downloading);
    let mut job = screen.read(|view| view.list.get(id).unwrap().job.clone());
    job.state = JobState::Failed {
        reason: "Permission denied (os error 13)".to_owned(),
    };
    job.details.failure = Some(FailureKind::Disk);
    screen.change(CoreEvent::Changed(job));
    screen.until("the banner", |view| view.blocked_folder().is_some());
    screen.place("banner");

    std::fs::remove_file(&folder).unwrap();
    screen.cx.executor().advance_clock(Duration::from_secs(6));
    screen.until("the end of the banner", |view| {
        view.blocked_folder().is_none()
    });
}

// ---- the list from the core ---------------------------------------------------

fn wait<T>(future: impl Future<Output = T>) -> T {
    wait_for(future, PATIENCE).expect("an answer in time")
}

/// The core without a database: nothing is written.
fn core() -> CoreHandle {
    Core::start(CoreConfig::new(crate::testing::room())).expect("the core starts")
}

#[test]
fn a_new_list_is_read_as_empty() {
    let (jobs, ..) = wait(read_list(core())).expect("the list");
    let mut list = Downloads::default();
    list.reset(jobs);
    assert_eq!(list.area(Filter::All), Area::NoDownloads);
}

#[test]
fn a_core_that_is_gone_gives_an_error_and_not_an_empty_list() {
    let core = core();
    wait(core.shutdown()).expect("it stops");
    assert!(wait(read_list(core)).is_err());
}
