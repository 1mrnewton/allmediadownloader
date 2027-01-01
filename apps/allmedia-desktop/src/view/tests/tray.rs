//! The app without its window: closing it, what goes on, and what the menu in
//! the tray does. The icon is a stand-in, and the core and its server are
//! real.

use std::{
    cell::{Cell, RefCell},
    fs,
    rc::Rc,
    sync::Arc,
};

use allmedia_core::settings::{Change, OnClose};
use allmedia_notify::Unavailable;
use allmedia_tray::{LimitChoice, Panel, TrayEvent, TrayState};
use gpui::App;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::{
    settings::{Desk, config, start},
    *,
};
use crate::{
    quit::{LastSave, QUIT_WAIT},
    settings::place_of_icon,
    tray::{self, Chosen, Hiding, Icon, Setup, System},
};

/// As on a Mac: within reach from the Dock, whatever becomes of the icon.
const DOCK: System = System {
    has_dock: true,
    hiding: Hiding::Close,
};
const NO_DOCK: System = System {
    has_dock: false,
    hiding: Hiding::Close,
};
/// As on Linux.
const MINIMISES: System = System {
    has_dock: false,
    hiding: Hiding::Minimise,
};
const WENT_ON: &str = "The app kept running while its window was closed.";

/// Stands in for the icon.
#[derive(Default)]
struct Seen {
    states: Vec<TrayState>,
    /// The panel that shows it has gone.
    is_lost: bool,
}

/// What was asked of the system for the main window.
#[derive(Clone, Default)]
struct Asked {
    /// The files to show in their folders.
    revealed: Rc<RefCell<Vec<PathBuf>>>,
    /// How often to minimise. Nothing else comes of it, as on a desktop that
    /// does not do that.
    minimised: Rc<Cell<usize>>,
}

struct StandIn(Rc<RefCell<Seen>>);

impl Icon for StandIn {
    fn set(&mut self, state: &TrayState) -> Option<Duration> {
        self.0.borrow_mut().states.push(state.clone());
        None
    }

    fn flush(&mut self) -> Option<Duration> {
        None
    }

    fn set_panel(&mut self, _: Panel) -> Option<Duration> {
        None
    }

    fn is_shown(&self) -> bool {
        !self.0.borrow().is_lost
    }
}

impl Chosen for UnboundedReceiver<TrayEvent> {
    async fn next(&mut self) -> Option<TrayEvent> {
        self.recv().await
    }
}

impl Screen<'_> {
    /// Gives the window to the keeper, as the app does when it opens. `quit`
    /// is its way out.
    pub(super) fn keep(&mut self, quit: impl Fn(&mut App) + 'static) {
        self.keep_on(DOCK, &Asked::default(), quit);
    }

    pub(super) fn keep_out_of_reach(&mut self) {
        self.keep_on(NO_DOCK, &Asked::default(), |_| panic!("it quits"));
    }

    fn keep_on(&mut self, system: System, asked: &Asked, quit: impl Fn(&mut App) + 'static) {
        let main = self.cx.window_handle().downcast().unwrap();
        let Asked {
            revealed,
            minimised,
        } = asked.clone();
        let setup = Setup {
            data: self.folders.0.data.clone(),
            quit: Rc::new(quit),
            reveal: Rc::new(move |file, _| revealed.borrow_mut().push(file.to_owned())),
            minimise: Rc::new(move |_| minimised.set(minimised.get() + 1)),
            system,
        };
        // Not from inside the window.
        let cx: &TestAppContext = self.cx;
        cx.update(|cx| tray::begin(main, setup, cx)).unwrap();
    }

    /// The main windows there are.
    fn windows(&self) -> Vec<gpui::WindowHandle<MainView>> {
        let all = self.cx.windows();
        all.iter().filter_map(|window| window.downcast()).collect()
    }

    pub(super) fn is_hidden(&self) -> bool {
        self.windows().is_empty()
    }

    /// Goes on with the window that is there now.
    pub(super) fn follow(&mut self) {
        self.cx.run_until_parked();
        let [window] = self.windows()[..] else {
            panic!("{} windows", self.windows().len());
        };
        let now = VisualTestContext::from_window(window.into(), self.cx);
        *self.cx = now;
    }

    /// Does this in the app, with no window around it.
    pub(super) fn app<T>(&mut self, f: impl FnOnce(&mut App) -> T) -> T {
        let cx: &TestAppContext = self.cx;
        let done = cx.update(f);
        self.cx.run_until_parked();
        done
    }

    /// The app ends, as it does after its last save.
    pub(super) fn end(&mut self) {
        self.app(App::shutdown);
    }

    pub(super) fn close(&mut self) {
        // It never goes by itself: the app decides.
        assert!(!self.cx.simulate_close());
        self.cx.run_until_parked();
    }

    pub(super) fn show_again(&mut self) {
        self.app(|cx| assert!(tray::show(cx).is_some()));
        self.follow();
    }
}

/// The app with its icon and its way out.
struct Kept<'a> {
    desk: Desk<'a>,
    seen: Rc<RefCell<Seen>>,
    menu: UnboundedSender<TrayEvent>,
    asked: Asked,
    last_save: Arc<LastSave>,
}

fn kept<'a>(name: &str, system: System, cx: &'a mut TestAppContext) -> Kept<'a> {
    let ground = Ground::new(name);
    let config = config(&ground);
    kept_on(ground, config, system, cx)
}

fn kept_on(
    ground: Ground,
    config: CoreConfig,
    system: System,
    cx: &mut TestAppContext,
) -> Kept<'_> {
    let mut desk = start(ground, config, cx);
    let last_save = Arc::new(LastSave::new(desk.screen.core(), QUIT_WAIT));
    let asked = Asked::default();
    let quit = {
        let last_save = last_save.clone();
        move |cx: &mut App| crate::quit(last_save.clone(), cx)
    };
    desk.screen.keep_on(system, &asked, quit);
    let seen: Rc<RefCell<Seen>> = Rc::default();
    let (menu, chosen) = unbounded_channel();
    let icon = Box::new(StandIn(seen.clone()));
    desk.screen.app(|cx| tray::put(icon, chosen, cx));
    Kept {
        desk,
        seen,
        menu,
        asked,
        last_save,
    }
}

impl Kept<'_> {
    fn choose(&mut self, event: TrayEvent) {
        self.menu.send(event).unwrap();
        self.desk.screen.cx.run_until_parked();
    }

    /// Whether the app has ended: its core has stopped, and saved before it.
    fn has_quit(&self) -> bool {
        wait(self.desk.screen.core().list()).is_err()
    }

    fn says(&self) -> TrayState {
        self.seen.borrow().states.last().unwrap().clone()
    }

    fn set(&mut self, change: Change) {
        wait(self.desk.screen.core().change_setting(change)).unwrap();
    }

    fn quit_when_closed(&mut self) {
        self.set(Change::OnClose(OnClose::Quit));
        self.desk.screen.until("the setting", |view| {
            view.settings.on_close == OnClose::Quit
        });
    }

    /// Lets a download run to its end, and compares every byte of it.
    fn ends_right(&mut self, path: &str, id: JobId) {
        self.desk
            .screen
            .server
            .set_chunk_delay(path, Duration::ZERO);
        let done = |view: &MainView| view.list.get(id).unwrap().job.state == JobState::Completed;
        self.desk.screen.until("the end", done);
        let file = self.desk.screen.read(|view| {
            let row = view.list.get(id).unwrap();
            row.job.dest.clone().unwrap()
        });
        // What the server gives for a file that was added.
        let there = allmedia_testkit::body_salted(LEN, 101);
        // Not `assert_eq`: it would print all of it.
        assert!(fs::read(file).unwrap() == there, "another file");
    }
}

/// More than comes in while a test looks at it, at [`SLOW`].
const LEN: usize = 4 << 20;

// ---- closing ----------------------------------------------------------------

#[gpui::test]
fn a_download_ends_right_after_its_window_was_closed(cx: &mut TestAppContext) {
    let mut app = kept("tray-goes-on", DOCK, cx);
    let id = app
        .desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    app.desk.screen.close();
    assert!(app.desk.screen.is_hidden() && !app.has_quit());
    app.ends_right("/a.bin", id);
    // It has nothing left to do, and stays until somebody comes.
    assert!(app.desk.screen.is_hidden() && !app.has_quit());
    app.desk.screen.show_again();
    assert!(app.desk.screen.has_drawn("row a.bin"));

    // Now there is nothing to stay for.
    app.desk.screen.close();
    assert!(app.has_quit() && app.last_save.run());
}

#[gpui::test]
fn the_window_comes_back_as_it_was(cx: &mut TestAppContext) {
    let mut app = kept("tray-as-before", DOCK, cx);
    app.desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    let screen = &mut app.desk.screen;
    screen.fill(30);
    let ids: Vec<JobId> = screen.read(MainView::order);
    screen.cx.simulate_resize(size(px(980.), px(640.)));
    screen.select(&[ids[12], ids[14]]);
    screen.focus_list();
    let view = screen.view.clone();
    view.update(screen.cx, |view, cx| view.open_details(cx));
    screen.wheel(7.5 * ROW_H);
    screen.rest();
    let offset = |view: &MainView| view.scroll.0.borrow().base_handle.offset();
    // Which row is which: the first is the last one that was added.
    let (before, row) = (screen.read(offset), screen.place("row 18.zip"));
    assert!(before.y < px(-100.));

    screen.close();
    assert!(screen.is_hidden());
    screen.show_again();
    assert_eq!(screen.read(offset), before);
    assert_eq!(screen.place("row 18.zip"), row);
    assert!(screen.read(|view| view.pane.is_open()));
    assert_eq!(screen.selected(), [ids[12], ids[14]]);
    assert!(screen.list_has_focus());

    // It works like the one before, with the keys, the mouse and the wheel.
    screen.keys("down");
    assert_eq!(screen.selected(), [ids[15]]);
    screen.keys("secondary-i");
    assert!(!screen.read(|view| view.pane.is_open()));
    screen.keys("secondary-l");
    assert!(screen.field_has_focus());
    screen.wheel(-100. * ROW_H);
    screen.press("row 29.zip", MouseButton::Right);
    assert!(screen.has_menu());
    screen.keys("escape secondary-w");
    assert!(screen.is_hidden());
}

/// Most buttons have their focus from the window they are in.
#[gpui::test]
fn the_keyboard_is_on_something_that_is_there_when_the_window_comes_back(cx: &mut TestAppContext) {
    let mut app = kept("tray-keyboard", DOCK, cx);
    let screen = &mut app.desk.screen;
    let id = screen.download("/a.bin", LEN, JobState::Downloading);
    screen.select(&[id]);
    let again = |screen: &mut Screen| {
        screen.close();
        screen.show_again();
    };
    let field = screen.focused();
    assert!(screen.field_has_focus());
    again(screen);
    assert_eq!(screen.focused(), field);

    // A button of the toolbar.
    screen.keys("tab");
    assert!(!screen.field_has_focus() && !screen.list_has_focus());
    again(screen);
    assert!(screen.list_has_focus());
    screen.keys("secondary-l");
    assert!(screen.field_has_focus());

    // The filters.
    let nav = screen.read(|view| view.nav_focus.clone());
    screen.cx.update(|window, _| window.focus(&nav));
    again(screen);
    assert_eq!(screen.focused(), Some(nav));

    // The details have controls of their own. Tab goes on from there.
    let (view, pane) = (
        screen.view.clone(),
        screen.read(|view| view.pane.focus.clone()),
    );
    view.update(screen.cx, |view, cx| view.open_details(cx));
    screen.cx.run_until_parked();
    let is_inside = |screen: &mut Screen| {
        screen
            .cx
            .update(|window, cx| pane.contains_focused(window, cx))
    };
    screen.focus_list();
    // Past the button of the row.
    screen.keys("tab tab");
    assert!(is_inside(screen));
    let first = screen.focused();
    again(screen);
    assert!(is_inside(screen));
    assert_eq!(screen.focused(), first);
    screen.keys("tab");
    assert!(is_inside(screen) && screen.focused() != first);

    // A banner that is there no more.
    let banner = screen.read(|view| view.choosing.banner_button.clone());
    screen.cx.update(|window, _| window.focus(&banner));
    again(screen);
    assert!(screen.list_has_focus());

    // No row is shown, so the list can't have it.
    screen.keys("secondary-3 secondary-l tab");
    assert!(screen.read(|view| view.order().is_empty()));
    assert!(!screen.field_has_focus());
    again(screen);
    assert!(screen.field_has_focus());
}

#[gpui::test]
fn what_was_open_over_the_window_is_gone_and_nothing_was_done(cx: &mut TestAppContext) {
    let mut app = kept("tray-overlays", DOCK, cx);
    let id = app
        .desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    let screen = &mut app.desk.screen;
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("backspace");
    assert!(screen.asks().is_some());
    screen.close();
    screen.show_again();
    assert_eq!(screen.asks(), None);
    assert!(screen.read(|view| view.list.get(id).is_some()));
    // The keyboard is on the list, and the question can be asked again.
    assert!(screen.list_has_focus());
    screen.keys("backspace");
    assert!(screen.asks().is_some());
}

#[gpui::test]
fn closing_with_nothing_to_do_quits(cx: &mut TestAppContext) {
    let mut app = kept("tray-idle", DOCK, cx);
    app.desk
        .screen
        .download("/a.bin", 2000, JobState::Completed);
    app.desk.screen.close();
    assert!(app.has_quit());
}

#[gpui::test]
fn closing_quits_whatever_there_is_to_do_if_the_user_wants_it(cx: &mut TestAppContext) {
    let mut app = kept("tray-quits", DOCK, cx);
    app.desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    app.quit_when_closed();
    app.desk.screen.keys("secondary-w");
    assert!(app.has_quit());
}

#[gpui::test]
fn closing_quits_where_nobody_could_reach_the_app(cx: &mut TestAppContext) {
    let mut app = kept("tray-none", NO_DOCK, cx);
    app.desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    // With an icon it goes on.
    app.desk.screen.close();
    assert!(app.desk.screen.is_hidden() && !app.has_quit());
    app.desk.screen.show_again();
    // The panel goes away while the app runs.
    app.seen.borrow_mut().is_lost = true;
    app.desk.screen.close();
    assert!(app.has_quit());
}

#[gpui::test]
fn closing_quits_without_an_icon_and_without_a_dock(cx: &mut TestAppContext) {
    let mut screen = open("tray-no-icon", cx);
    let quits = Rc::new(Cell::new(0));
    let count = quits.clone();
    screen.keep_on(NO_DOCK, &Asked::default(), move |_| {
        count.set(count.get() + 1)
    });
    screen.download("/a.bin", LEN, JobState::Downloading);
    screen.close();
    assert_eq!(quits.get(), 1);
    assert!(!screen.is_hidden());
}

/// A click on the icon in the Dock is told of only if there is no window.
#[gpui::test]
fn the_settings_are_never_the_only_window(cx: &mut TestAppContext) {
    let mut app = kept("tray-settings", DOCK, cx);
    app.desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    app.choose(TrayEvent::Settings);
    assert!(app.desk.pane().is_some());
    app.desk.screen.close();
    assert!(app.desk.screen.cx.windows().is_empty() && !app.has_quit());

    // From the menu in the tray, and as the menu bar does it.
    for in_the_tray in [true, false] {
        if in_the_tray {
            app.choose(TrayEvent::Settings);
        } else {
            app.desk
                .screen
                .app(|cx| crate::settings_window::open(None, cx));
        }
        app.desk.screen.follow();
        assert!(app.desk.pane().is_some());
        assert_eq!(app.desk.screen.cx.windows().len(), 2);
        // The settings are in front.
        assert!(
            !app.desk
                .screen
                .cx
                .update(|window, _| window.is_window_active())
        );
        app.desk.screen.close();
        assert!(app.desk.screen.cx.windows().is_empty() && !app.has_quit());
    }
}

#[gpui::test]
fn an_unseen_window_takes_the_place_of_the_last_one(cx: &mut TestAppContext) {
    let system = System {
        hiding: Hiding::StandIn,
        ..NO_DOCK
    };
    let mut app = kept("tray-stand-in", system, cx);
    app.desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    for _ in 0..3 {
        app.desk.screen.close();
        assert!(app.desk.screen.is_hidden());
        assert_eq!(app.desk.screen.cx.windows().len(), 1);
        app.desk.screen.show_again();
        assert_eq!(app.desk.screen.cx.windows().len(), 1);
    }
}

/// The app where closing minimises, closed once with a running download. The
/// window is still there, and can be closed again.
fn minimised<'a>(name: &str, cx: &'a mut TestAppContext) -> (Kept<'a>, JobId) {
    let mut app = kept(name, MINIMISES, cx);
    let screen = &mut app.desk.screen;
    let id = screen.download("/a.bin", LEN, JobState::Downloading);
    screen.close();
    assert_eq!((screen.windows().len(), app.asked.minimised.get()), (1, 1));
    assert!(!app.has_quit());
    (app, id)
}

#[gpui::test]
fn a_minimised_window_is_minimised_again_and_quits_when_all_is_done(cx: &mut TestAppContext) {
    let (mut app, id) = minimised("tray-min-done", cx);
    app.desk.screen.close();
    assert_eq!(app.asked.minimised.get(), 2);
    assert!(!app.has_quit());
    app.ends_right("/a.bin", id);
    app.desk.screen.close();
    assert!(app.has_quit() && app.last_save.run());
    assert_eq!(app.asked.minimised.get(), 2);
}

#[gpui::test]
fn closing_a_minimised_window_quits_if_the_user_wants_it(cx: &mut TestAppContext) {
    let (mut app, _) = minimised("tray-min-quit", cx);
    app.quit_when_closed();
    app.desk.screen.close();
    assert!(app.has_quit());
}

#[gpui::test]
fn closing_a_minimised_window_quits_without_an_icon(cx: &mut TestAppContext) {
    let (mut app, _) = minimised("tray-min-lost", cx);
    app.seen.borrow_mut().is_lost = true;
    app.desk.screen.close();
    assert!(app.has_quit());
}

#[gpui::test]
fn a_minimised_window_comes_back_with_and_without_the_app(cx: &mut TestAppContext) {
    let (mut app, _) = minimised("tray-min-back", cx);
    // The task bar brings it back: all the app hears is that it is active.
    app.desk.screen.cx.deactivate_window();
    assert_eq!(app.desk.screen.told(), [""; 0]);
    app.desk
        .screen
        .cx
        .update(|window, _| window.activate_window());
    app.desk.screen.cx.run_until_parked();
    assert_eq!(app.desk.screen.told(), [WENT_ON]);
    // The menu does the same, with the same window.
    app.desk.screen.close();
    assert_eq!(app.asked.minimised.get(), 2);
    app.choose(TrayEvent::Open);
    app.desk.screen.follow();
    assert!(app.desk.screen.has_drawn("row a.bin") && !app.has_quit());
}

#[gpui::test]
fn quick_closing_and_opening_never_gives_two_windows(cx: &mut TestAppContext) {
    let mut app = kept("tray-quick", DOCK, cx);
    let id = app
        .desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    // One after the other, each with a moment for the window.
    for _ in 0..20 {
        app.desk.screen.close();
        assert!(app.desk.screen.is_hidden());
        app.desk.screen.show_again();
    }
    // All at once: nothing has settled between them.
    let menu = app.menu.clone();
    app.desk.screen.app(|cx| {
        for at in 0..20 {
            tray::close_soon(cx);
            menu.send(TrayEvent::Open).unwrap();
            if at % 3 == 0 {
                tray::show(cx);
                tray::close_soon(cx);
            }
        }
    });
    assert!(app.desk.screen.windows().len() <= 1);
    app.choose(TrayEvent::Open);
    app.choose(TrayEvent::Open);
    app.desk.screen.follow();
    assert!(!app.has_quit());
    app.ends_right("/a.bin", id);
}

#[gpui::test]
fn the_user_hears_once_that_the_app_went_on(cx: &mut TestAppContext) {
    let mut app = kept("tray-told", DOCK, cx);
    app.desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    app.desk.screen.show_again();
    assert_eq!(app.desk.screen.told(), [""; 0]);
    app.desk.screen.close();
    assert_eq!(app.desk.screen.told(), [""; 0]);
    app.desk.screen.show_again();
    assert_eq!(app.desk.screen.told(), [WENT_ON]);
    // Its button leads to the setting.
    assert!(app.desk.pane().is_none());
    app.desk.screen.keys("tab");
    app.desk.screen.click("toast action");
    assert!(app.desk.pane().is_some());
    let told = |app: &mut Kept| {
        app.desk.screen.cx.executor().advance_clock(PATIENCE);
        app.desk.screen.a_while();
        app.desk.screen.told()
    };
    assert_eq!(told(&mut app), [""; 0]);
    app.desk.screen.close();
    app.desk.screen.show_again();
    assert_eq!(app.desk.screen.told(), [""; 0]);
}

#[gpui::test]
fn a_notification_says_that_the_app_goes_on(cx: &mut TestAppContext) {
    let mut app = kept("tray-notes", DOCK, cx);
    let system = app.desk.screen.notice();
    system.answers(Ok(()));
    let screen = &mut app.desk.screen;
    screen.download("/a.bin", LEN, JobState::Downloading);
    assert!(system.notes().is_empty());
    screen.close();
    let body = format!("Downloads continue. Open it from {}.", place_of_icon());
    let note = ["All Media Downloader is still running".to_owned(), body];
    assert_eq!(system.notes(), [note]);
    // Nobody has to hear it twice.
    screen.show_again();
    assert_eq!(screen.told(), [""; 0]);
    screen.close();
    screen.show_again();
    assert_eq!(screen.told(), [""; 0]);
    assert!(system.notes().is_empty());
}

/// Closes the window and shows it again, where the system answers this to a
/// notification.
fn is_told_by_a_toast(name: &str, answer: Option<Unavailable>, cx: &mut TestAppContext) {
    let mut app = kept(name, DOCK, cx);
    let system = app.desk.screen.notice();
    if let Some(why) = answer {
        system.answers(Err(why));
    }
    let screen = &mut app.desk.screen;
    screen.download("/a.bin", LEN, JobState::Downloading);
    screen.close();
    assert_eq!(system.notes().len(), 1);
    screen.show_again();
    assert_eq!(screen.told(), [WENT_ON]);
}

#[gpui::test]
fn a_toast_says_it_if_notifications_are_not_allowed(cx: &mut TestAppContext) {
    is_told_by_a_toast("tray-refused", Some(Unavailable::NotAllowed), cx);
}

#[gpui::test]
fn a_toast_says_it_as_long_as_the_system_has_not_answered(cx: &mut TestAppContext) {
    is_told_by_a_toast("tray-no-answer", None, cx);
}

#[gpui::test]
fn a_toast_says_it_if_no_notifications_are_wanted(cx: &mut TestAppContext) {
    let mut app = kept("tray-not-wanted", DOCK, cx);
    app.set(Change::Notify(false));
    let screen = &mut app.desk.screen;
    screen.until("the setting", |view| !view.settings.notify);
    let system = screen.notice();
    system.answers(Ok(()));
    screen.download("/a.bin", LEN, JobState::Downloading);
    screen.close();
    assert!(system.notes().is_empty());
    screen.show_again();
    assert_eq!(screen.told(), [WENT_ON]);
}

/// Whether it counts as said when the app ends without its window.
fn is_said_at_the_end(
    name: &str,
    answer: Result<(), Unavailable>,
    cx: &mut TestAppContext,
) -> bool {
    let mut app = kept(name, DOCK, cx);
    app.desk.screen.notice().answers(answer);
    let screen = &mut app.desk.screen;
    screen.download("/a.bin", LEN, JobState::Downloading);
    screen.close();
    screen.end();
    screen.folders.0.data.join("told-of-background").exists()
}

#[gpui::test]
fn what_a_notification_has_said_is_not_said_after_the_next_start(cx: &mut TestAppContext) {
    assert!(is_said_at_the_end("tray-said", Ok(()), cx));
}

#[gpui::test]
fn what_no_notification_has_said_is_said_after_the_next_start(cx: &mut TestAppContext) {
    let refused = Err(Unavailable::NotAllowed);
    assert!(!is_said_at_the_end("tray-not-said", refused, cx));
}

// ---- the menu ---------------------------------------------------------------

#[gpui::test]
fn the_menu_acts_once_for_each_choice(cx: &mut TestAppContext) {
    let mut app = kept("tray-menu", DOCK, cx);
    app.desk
        .screen
        .server
        .add_file("/copied.bin", LEN, "\"v1\"");
    app.desk.screen.server.set_chunk_delay("/copied.bin", SLOW);
    let link = app.desk.screen.server.url_for("/copied.bin").to_string();
    app.desk.screen.copy(&link);
    // The clipboard is nobody's business before the click.
    app.desk.screen.a_while();
    assert!(app.desk.screen.read(|view| view.list.rows().is_empty()));

    // The window comes, as after a second start.
    let first = app
        .desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    app.desk.screen.close();
    app.choose(TrayEvent::AddFromClipboard);
    app.desk.screen.follow();
    app.desk.screen.until("both", |view| {
        let rows = view.list.rows();
        rows.len() == 2 && rows.iter().all(|row| row.job.downloaded > 0)
    });
    app.desk.screen.a_while();
    assert_eq!(app.desk.screen.read(|view| view.list.rows().len()), 2);
    assert_eq!((app.says().downloading, app.says().paused_all), (2, false));

    // The rest is done without a window.
    app.desk.screen.close();
    let all = |state: JobState| {
        move |view: &MainView| view.list.rows().iter().all(|row| row.job.state == state)
    };
    app.choose(TrayEvent::PauseAll);
    app.desk.screen.until("the pause", all(JobState::Paused));
    assert_eq!((app.says().downloading, app.says().paused_all), (0, true));
    app.choose(TrayEvent::ResumeAll);
    app.desk
        .screen
        .until("them to go on", all(JobState::Downloading));

    // The same setting as everywhere.
    let mut events = app.desk.screen.core().subscribe();
    let limit = |app: &Kept| app.desk.settings().limit_download.bytes_per_second();
    app.choose(TrayEvent::SetLimit(LimitChoice::To(2 << 20)));
    app.desk
        .screen
        .until("the limit", |view| view.list.speed_limit() == Some(2 << 20));
    assert_eq!(
        (limit(&app), app.says().limit),
        (Some(2 << 20), Some(2 << 20))
    );
    app.choose(TrayEvent::SetLimit(LimitChoice::None));
    app.desk
        .screen
        .until("no limit", |view| view.list.speed_limit().is_none());
    assert_eq!((limit(&app), app.says().limit), (None, None));
    let mut changes = 0;
    while let Ok(event) = events.try_recv() {
        changes += usize::from(matches!(event, CoreEvent::Settings(_)));
    }
    assert_eq!(changes, 2);

    // Its file, and nothing for one that is not there.
    app.ends_right("/a.bin", first);
    let recent = app.says().recent;
    assert_eq!(recent.len(), 1);
    app.choose(TrayEvent::ShowFile(recent[0].id.clone()));
    let file = app.asked.revealed.borrow().clone();
    assert_eq!(file.len(), 1);
    assert!(file[0].ends_with("a.bin"));
    fs::remove_file(&file[0]).unwrap();
    app.choose(TrayEvent::ShowFile(recent[0].id.clone()));
    app.choose(TrayEvent::ShowFile(JobId::new().to_string()));
    app.choose(TrayEvent::ShowFile("nothing".into()));
    assert_eq!(app.asked.revealed.borrow().len(), 1);
    assert_eq!(
        app.desk.screen.told(),
        [WENT_ON, "The file isn’t in its folder any more."]
    );
    assert!(app.desk.screen.is_hidden());

    app.choose(TrayEvent::Open);
    app.desk.screen.follow();
    app.choose(TrayEvent::Open);
    app.desk.screen.follow();

    assert!(app.desk.pane().is_none());
    app.choose(TrayEvent::Settings);
    assert!(app.desk.pane().is_some());

    assert!(!app.has_quit());
    app.choose(TrayEvent::Quit);
    assert!(app.has_quit() && app.last_save.run());
}

#[gpui::test]
fn a_limit_of_the_users_own_is_set_in_the_settings(cx: &mut TestAppContext) {
    let mut app = kept("tray-custom", DOCK, cx);
    app.choose(TrayEvent::SetLimit(LimitChoice::Custom));
    let pane = app.desk.pane().expect("the settings");
    assert!(pane.rows().contains(&crate::settings::Row::LimitDownload));
    // Nothing is set by that, and the tick goes back to where it was.
    let states = app.seen.borrow().states.len();
    app.choose(TrayEvent::SetLimit(LimitChoice::Custom));
    assert!(app.seen.borrow().states.len() > states);
    assert_eq!(app.says().limit, None);
}

#[gpui::test]
fn quitting_without_a_window_saves(cx: &mut TestAppContext) {
    let mut app = kept("tray-quit", DOCK, cx);
    let id = app
        .desk
        .screen
        .download("/a.bin", LEN, JobState::Downloading);
    app.desk.screen.close();
    app.choose(TrayEvent::Quit);
    assert!(app.has_quit() && app.last_save.run());

    let Screen {
        folders,
        server,
        runtime,
        ..
    } = app.desk.screen;
    let ground = Ground {
        folders,
        server,
        runtime,
    };
    let config = config(&ground);
    let mut app = kept_on(ground, config, DOCK, cx);
    assert!(app.desk.screen.read(|view| {
        let job = &view.list.get(id).unwrap().job;
        job.downloaded > 0 && job.downloaded < LEN as u64
    }));
    app.ends_right("/a.bin", id);
}

#[cfg(unix)]
#[gpui::test]
fn a_signal_quits_with_a_question_open(cx: &mut TestAppContext) {
    let mut app = kept("tray-signal", DOCK, cx);
    a_signal_quits(&mut app, |_| {});
}

#[cfg(unix)]
#[gpui::test]
fn a_signal_quits_without_a_window(cx: &mut TestAppContext) {
    let mut app = kept("tray-unseen", DOCK, cx);
    a_signal_quits(&mut app, |screen| {
        screen.close();
        assert!(screen.is_hidden());
    });
}

#[cfg(unix)]
fn a_signal_quits(app: &mut Kept, before: impl FnOnce(&mut Screen)) {
    use crate::quit::Signal;
    let (told, signals) = unbounded_channel();
    let last_save = app.last_save.clone();
    let screen = &mut app.desk.screen;
    screen.app(|cx| crate::quit_on_signals(signals, Some(last_save), cx));
    let id = screen.download("/a.bin", LEN, JobState::Downloading);
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("backspace");
    assert!(screen.asks().is_some());
    before(screen);
    assert!(!app.has_quit());
    // Two, as from somebody who is in a hurry.
    told.send(Signal::Terminate).unwrap();
    told.send(Signal::Interrupt).unwrap();
    app.desk.screen.cx.run_until_parked();
    assert!(app.has_quit() && app.last_save.run());
}

// ---- other processes --------------------------------------------------------

#[gpui::test]
fn a_second_start_shows_the_window_and_adds_its_link_once(cx: &mut TestAppContext) {
    let mut app = kept("tray-second", DOCK, cx);
    let screen = &mut app.desk.screen;
    let data = screen.folders.0.data.clone();
    let Place::App(Ok(claimed)) = take_place(&data, &[]) else {
        panic!("not the app");
    };
    let (_reception, tasks) = claimed.serve(screen.core());
    screen.app(|cx| do_for_others(tasks, cx));
    screen.download("/a.bin", LEN, JobState::Downloading);
    screen.server.add_file("/handed.bin", 2000, "\"v1\"");
    let links = [Link::new(screen.server.url_for("/handed.bin"))];

    screen.close();
    assert!(screen.is_hidden());
    let second = thread::spawn(move || take_place(&data, &links));
    while !second.is_finished() {
        screen.a_while();
    }
    assert!(matches!(second.join().unwrap(), Place::HandedOver));
    screen.follow();
    screen.until("the link", |view| {
        let rows = view.list.rows();
        rows.iter().any(|row| row.job.state == JobState::Completed)
    });
    screen.a_while();
    let named = |view: &MainView| {
        let rows = view.list.rows().iter();
        rows.filter(|row| row.job.name == "handed.bin").count()
    };
    assert_eq!(screen.read(named), 1);
    assert_eq!(screen.windows().len(), 1);
}

// ---- nothing is drawn -------------------------------------------------------

#[gpui::test]
fn nothing_is_drawn_without_a_window(cx: &mut TestAppContext) {
    let mut app = kept("tray-drawn", DOCK, cx);
    let screen = &mut app.desk.screen;
    let ids: Vec<JobId> = (0..20)
        .map(|at| screen.show(&format!("{at}.bin"), JobState::Downloading))
        .collect();
    screen.select(&[ids[19]]);
    let view = screen.view.clone();
    view.update(screen.cx, |view, cx| view.open_details(cx));
    let drawn = |screen: &mut Screen| {
        let (content, pane) = screen.read(|view| (view.content.clone(), view.pane.view.clone()));
        (
            content.read_with(screen.cx, |content, _| content.drawn),
            pane.read_with(screen.cx, |pane, _| pane.drawn),
            screen.read(|view| view.rows_drawn.get()),
        )
    };
    let tick = |screen: &mut Screen, at: u64| {
        let jobs = ids.iter().map(|id| JobProgress {
            id: *id,
            downloaded: 250 + at,
            total: Some(1000),
            speed: 1000 + at,
            connections: 1,
            eta_secs: Some(9),
            ranges: None,
        });
        screen.change(CoreEvent::Progress(jobs.collect()));
        screen.cx.executor().advance_clock(Duration::from_secs(1));
        screen.cx.run_until_parked();
    };
    // The count works: with a window every tick is drawn.
    let before = drawn(screen);
    tick(screen, 0);
    let with_window = drawn(screen);
    assert!(with_window.0 > before.0 && with_window.1 > before.1 && with_window.2 > before.2);

    screen.close();
    assert!(screen.is_hidden());
    let before = drawn(screen);
    for at in 1..=10 {
        tick(screen, at);
        // The model goes on, and the tray with it.
        let says = app.seen.borrow().states.last().unwrap().clone();
        assert_eq!((says.downloading, says.speed), (20, 20 * (1000 + at)));
    }
    assert_eq!(drawn(screen), before);

    screen.show_again();
    assert!(drawn(screen).0 > before.0);
    let row = |view: &MainView| view.list.get(ids[0]).unwrap().job.downloaded;
    assert_eq!(screen.read(row), 260);
}
