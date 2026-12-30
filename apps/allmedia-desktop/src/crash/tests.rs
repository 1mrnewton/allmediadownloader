//! The reports a start finds, and the dialog about one of them, used with
//! keys and a mouse in a window that is never on screen. How a start and the
//! main window go about it is tested with the main window.

use std::{cell::RefCell, fs, path::Path, rc::Rc, time::Duration};

use allmedia_core::Url;
use gpui::{
    ClipboardItem, Context, DismissEvent, FocusHandle, KeyDownEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, Render, TestAppContext,
    VisualTestContext, div, point, prelude::*, px, size,
};

use super::{text_box::TextBox, *};
use crate::{
    REPOSITORY,
    testing::{Folders, double_click},
    theme::{KeyboardNav, MS_PANEL_OUT, REPORT_BOX_H, ReduceMotion, SHEET_W, TEXT_SM, Theme},
    ui::keyboard_root,
};

/// The report of a run that began on this day, as the crate writes it.
/// Returns the name of its file.
pub(crate) fn leave_report(data: &Path, day: u32, ended: &str, message: &str) -> String {
    let folder = data.join("crashes");
    fs::create_dir_all(&folder).unwrap();
    let name = format!("crash-202612{day:02}T095519123Z-4711-1-new.txt");
    let text = format!(
        "{APP_NAME} 0.1.0 crash report\n\nTime: 2026-12-{day:02}T09:55:19.123Z\nSystem: macos \
         aarch64\nEnded the app: {ended}\nThread: main\nPlace: src/view/list.rs:108:13\nMessage: \
         {message}\n\nBacktrace, counted from allmedia_log::crash::on_panic:\n11: +0x5ed50 \
         core::panicking::panic_fmt\n"
    );
    fs::write(folder.join(&name), text).unwrap();
    name
}

/// What the message is in the report.
pub(crate) fn message(report: &str) -> &str {
    report
        .lines()
        .find_map(|line| line.strip_prefix("Message: "))
        .unwrap()
}

fn files(data: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(data.join("crashes"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// ---- which report -----------------------------------------------------------

#[test]
fn the_newest_crash_is_offered_and_the_others_count_as_seen() {
    let folders = Folders::new("crash-newest");
    let data = &folders.0.data;
    leave_report(data, 1, "yes", "first");
    let newest = leave_report(data, 3, "yes", "third");
    leave_report(data, 2, "yes", "second");
    // The app went on after this one, so it has not quit.
    leave_report(data, 4, "no ", "caught");

    let crashes = data.join("crashes");
    let mut report = to_offer(&crashes).unwrap();
    assert_eq!(message(report.text()), "third");
    let left: Vec<_> = files(data)
        .into_iter()
        .filter(|name| name.contains("-new"))
        .collect();
    assert_eq!(left, [newest]);
    // A start that fails has not shown it. The next one finds it again.
    assert!(to_offer(&crashes).is_some());
    assert!(mark_seen(&mut report));
    assert!(to_offer(&crashes).is_none());
    // Nothing is deleted.
    assert_eq!(files(data).len(), 4);
}

#[test]
fn an_app_that_never_crashed_has_nothing_to_offer() {
    let folders = Folders::new("crash-none");
    assert!(to_offer(&folders.0.data.join("crashes")).is_none());
    leave_report(&folders.0.data, 1, "no ", "caught");
    assert!(to_offer(&folders.0.data.join("crashes")).is_none());
}

// ---- the dialog -------------------------------------------------------------

/// A window with a field in it, behind the dialog.
struct Behind {
    root: FocusHandle,
    field: FocusHandle,
    dialog: Option<Entity<CrashDialog>>,
}

impl Render for Behind {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        keyboard_root(div(), &self.root)
            .size_full()
            .child(div().size_full().track_focus(&self.field))
            .children(self.dialog.clone())
    }
}

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    window: Entity<Behind>,
    dialog: Entity<CrashDialog>,
    /// The links that were opened.
    links: Rc<RefCell<Vec<String>>>,
    copied: Rc<RefCell<usize>>,
    folders: Folders,
}

/// The dialog over a window, with a report of this message. It comes and goes
/// at once.
fn open<'a>(name: &str, message: &str, cx: &'a mut TestAppContext) -> Harness<'a> {
    open_with(name, message, ReduceMotion(true), cx)
}

fn open_with<'a>(
    name: &str,
    message: &str,
    motion: ReduceMotion,
    cx: &'a mut TestAppContext,
) -> Harness<'a> {
    let folders = Folders::new(name);
    leave_report(&folders.0.data, 1, "yes", message);
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        cx.set_global(motion);
        cx.set_global(KeyboardNav::default());
    });
    let (window, cx) = cx.add_window_view(|window, cx| {
        let field = cx.focus_handle().tab_stop(true);
        window.focus(&field);
        Behind {
            root: cx.focus_handle(),
            field,
            dialog: None,
        }
    });
    cx.simulate_resize(size(px(1120.), px(720.)));
    let links: Rc<RefCell<Vec<String>>> = Rc::default();
    let copied: Rc<RefCell<usize>> = Rc::default();
    let dialog = cx.update(|window, _| window.window_handle()).downcast();
    let dialog = dialog.unwrap().update(cx, {
        let (links, copied) = (links.clone(), copied.clone());
        let crashes = folders.0.data.join("crashes");
        move |behind: &mut Behind, window, cx| {
            window.activate_window();
            let report = to_offer(&crashes).unwrap();
            let open_link =
                Rc::new(move |link: &str, _: &mut App| links.borrow_mut().push(link.into()));
            let dialog = offer(report, open_link, window, cx).unwrap();
            cx.subscribe(&dialog, move |_, _, _: &CrashEvent, _| {
                *copied.borrow_mut() += 1;
            })
            .detach();
            cx.subscribe(&dialog, |behind, _, _: &DismissEvent, cx| {
                behind.dialog = None;
                cx.notify();
            })
            .detach();
            behind.dialog = Some(dialog.clone());
            cx.notify();
            dialog
        }
    });
    cx.run_until_parked();
    Harness {
        cx,
        window,
        dialog: dialog.unwrap(),
        links,
        copied,
        folders,
    }
}

impl Harness<'_> {
    fn is_open(&mut self) -> bool {
        self.window
            .read_with(self.cx, |behind, _| behind.dialog.is_some())
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn click(&mut self, name: &'static str) {
        let at = self.cx.debug_bounds(name).unwrap().center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn wait_for_the_fade(&mut self) {
        let fade = Duration::from_millis(MS_PANEL_OUT);
        self.cx.executor().advance_clock(fade);
        self.cx.run_until_parked();
    }

    /// Which of the stops has the focus.
    fn focused(&mut self) -> Option<usize> {
        let dialog = self.dialog.clone();
        self.cx.update(|window, cx| {
            let stops = dialog.read(cx).stops(cx);
            stops.iter().position(|stop| stop.is_focused(window))
        })
    }

    fn field_has_focus(&mut self) -> bool {
        let window = self.window.clone();
        self.cx.update(|w, cx| window.read(cx).field.is_focused(w))
    }

    fn links(&self) -> Vec<String> {
        self.links.borrow().clone()
    }

    fn text_box(&mut self) -> Entity<TextBox> {
        self.dialog
            .read_with(self.cx, |dialog, _| dialog.text().clone())
    }

    fn text(&mut self) -> String {
        let text = self.text_box();
        text.read_with(self.cx, |text, _| text.text().to_owned())
    }

    fn selected(&mut self) -> String {
        let text = self.text_box();
        text.read_with(self.cx, |text, _| text.selected().to_owned())
    }

    fn work(&mut self) -> super::text_box::Work {
        let text = self.text_box();
        text.read_with(self.cx, |text, _| text.work())
    }

    /// The place on the screen in front of what comes first in the text.
    fn place_of(&mut self, what: &str) -> Point<Pixels> {
        let at = self.text().find(what).unwrap();
        self.place_at(at)
    }

    fn place_at(&mut self, at: usize) -> Point<Pixels> {
        let text = self.text_box();
        self.cx
            .update(|window, cx| text.read(cx).place_of(at, window))
    }

    fn press(&mut self, at: Point<Pixels>, clicks: usize, modifiers: Modifiers) {
        self.cx.simulate_event(MouseDownEvent {
            position: at,
            modifiers,
            button: MouseButton::Left,
            click_count: clicks,
            first_mouse: false,
        });
    }

    fn drag_to(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
    }

    fn let_go(&mut self, at: Point<Pixels>) {
        self.cx.simulate_event(MouseUpEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
    }

    fn clipboard(&mut self) -> Option<String> {
        self.cx.read_from_clipboard()?.text()
    }
}

/// A place a little inside the character that begins here.
fn inside(at: Point<Pixels>) -> Point<Pixels> {
    at + point(px(2.), px(0.))
}

#[gpui::test]
fn it_is_laid_out_as_designed(cx: &mut TestAppContext) {
    let open = open("crash-layout", "index out of bounds", cx);
    let mut place = |name| open.cx.debug_bounds(name).unwrap();
    let (panel, report) = (place("panel"), place("report"));
    let [copy, keep, issue] = ["copy", "keep", "issue"].map(place);
    assert_eq!(panel.size.width, px(SHEET_W));
    // Inside of the box's border.
    assert_eq!(report.size.height, px(REPORT_BOX_H - 2.));
    assert!(copy.left() < report.left() + px(2.));
    assert!(keep.right() < issue.left() && copy.right() < keep.left());
    assert!(issue.right() > report.right() && issue.bottom() < panel.bottom());
    assert!(copy.top() > report.bottom());
}

#[gpui::test]
fn tab_goes_round_inside(cx: &mut TestAppContext) {
    let mut open = open("crash-tab", "x", cx);
    // The report, Copy report, Don’t send, Open GitHub issue.
    assert_eq!(open.focused(), Some(3));
    for stop in [0, 1, 2, 3, 0] {
        open.keys("tab");
        assert_eq!(open.focused(), Some(stop));
    }
    for stop in [3, 2, 1, 0, 3] {
        open.keys("shift-tab");
        assert_eq!(open.focused(), Some(stop));
    }
    assert!(!open.field_has_focus());
}

#[gpui::test]
fn escape_is_dont_send_from_anywhere(cx: &mut TestAppContext) {
    let mut open = open("crash-escape", "x", cx);
    open.keys("tab tab escape");
    assert!(!open.is_open());
    assert!(open.links().is_empty());
    // The focus is back where it was.
    assert!(open.field_has_focus());
}

#[gpui::test]
fn dont_send_closes_and_sends_nothing(cx: &mut TestAppContext) {
    let mut open = open("crash-keep", "x", cx);
    open.click("keep");
    assert!(!open.is_open());
    assert!(open.links().is_empty());
}

#[gpui::test]
fn return_opens_the_issue_once(cx: &mut TestAppContext) {
    let long = format!("{} end", "a \u{1f600} long & strange message ".repeat(400));
    let mut open = open("crash-return", &long, cx);
    // Held down since before the dialog came up, it answers nothing: neither
    // on the button that would take it, nor in the report, which leaves it to
    // the dialog.
    for stop in [3, 0] {
        assert_eq!(open.focused(), Some(stop));
        let keystroke = Keystroke::parse("enter").unwrap();
        open.cx.simulate_event(KeyDownEvent {
            keystroke,
            is_held: true,
        });
        assert!(open.is_open() && open.links().is_empty(), "{stop}");
        open.keys("tab");
    }
    open.keys("shift-tab shift-tab");
    assert_eq!(open.focused(), Some(3));

    open.keys("enter");
    assert!(!open.is_open());
    let links = open.links();
    let [link] = links.as_slice() else {
        panic!("one link, not {links:?}");
    };
    assert!(link.starts_with(&format!("{REPOSITORY}/issues/new?")));
    let longest = if cfg!(windows) { 2000 } else { 3500 };
    assert!(link.len() <= longest, "{}", link.len());
    assert!(link.is_ascii());
}

#[gpui::test]
fn a_double_click_opens_one_issue(cx: &mut TestAppContext) {
    let mut open = open_with("crash-double", "x", ReduceMotion(false), cx);
    let at = open.cx.debug_bounds("issue").unwrap().center();
    double_click(at, open.cx);
    assert_eq!(open.links().len(), 1);
    // The panel can still be seen, and its buttons with it.
    assert!(open.is_open() && open.field_has_focus());
    // Tab leads into it once more, and there Return is for the same button.
    open.keys("tab");
    assert_eq!(open.focused(), Some(0));
    open.keys("enter");
    assert_eq!(open.links().len(), 1);
    open.wait_for_the_fade();
    assert!(!open.is_open() && open.field_has_focus());
}

#[gpui::test]
fn a_double_click_on_dont_send_gives_the_focus_back(cx: &mut TestAppContext) {
    let mut open = open_with("crash-double-keep", "x", ReduceMotion(false), cx);
    let at = open.cx.debug_bounds("keep").unwrap().center();
    double_click(at, open.cx);
    assert!(open.is_open() && open.field_has_focus());
    open.wait_for_the_fade();
    assert!(!open.is_open() && open.field_has_focus());
    assert!(open.links().is_empty());
}

#[gpui::test]
fn return_presses_the_button_that_has_the_focus(cx: &mut TestAppContext) {
    let mut open = open("crash-focus", "x", cx);
    open.keys("tab tab enter");
    assert_eq!(*open.copied.borrow(), 1);
    assert!(open.is_open());
    open.keys("tab enter");
    assert!(!open.is_open());
    assert!(open.links().is_empty());
}

#[gpui::test]
fn return_in_the_report_opens_the_issue(cx: &mut TestAppContext) {
    let mut open = open("crash-report-return", "x", cx);
    open.keys("tab enter");
    assert_eq!(open.links().len(), 1);
}

#[gpui::test]
fn copy_report_copies_all_of_it(cx: &mut TestAppContext) {
    let mut open = open("crash-copy", "a\tb\u{1b}[0m", cx);
    let text = open.text();
    assert!(text.contains("Message: a    b\\u{1b}[0m\n"));
    assert!(text.ends_with("core::panicking::panic_fmt"));
    open.click("copy");
    assert_eq!(open.clipboard().as_deref(), Some(text.as_str()));
    assert_eq!(*open.copied.borrow(), 1);
    // It is no answer.
    assert!(open.is_open());
}

#[gpui::test]
fn what_nobody_can_see_is_there_by_its_number(cx: &mut TestAppContext) {
    let hidden: Vec<char> = [
        '\u{ad}'..='\u{ad}',
        '\u{34f}'..='\u{34f}',
        '\u{180e}'..='\u{180e}',
        '\u{2060}'..='\u{206f}',
        '\u{fff9}'..='\u{fffb}',
        '\u{e0000}'..='\u{e0001}',
        '\u{e0041}'..='\u{e0041}',
        '\u{e007f}'..='\u{e007f}',
        // Those it knew before.
        '\u{200b}'..='\u{200b}',
        '\u{202e}'..='\u{202e}',
        '\u{feff}'..='\u{feff}',
    ]
    .into_iter()
    .flatten()
    .collect();
    let message: String = hidden.iter().map(|c| format!("[{c}]")).collect();
    let numbers: String = hidden
        .iter()
        .map(|c| format!("[{}]", c.escape_unicode()))
        .collect();
    let mut open = open("crash-hidden", &message, cx);
    let text = open.text();
    assert!(text.contains(&format!("Message: {numbers}\n")), "{text}");

    open.keys("enter");
    let links = open.links();
    let link = Url::parse(&links[0]).unwrap();
    let (_, body) = link.query_pairs().find(|(name, _)| name == "body").unwrap();
    assert!(body.contains(&numbers), "{body}");
    // Neither in it nor in the title.
    let mut filled = link.query_pairs();
    assert!(!filled.any(|(_, value)| value.contains(hidden.as_slice())));
}

#[gpui::test]
fn the_report_is_marked_before_the_dialog_is_closed(cx: &mut TestAppContext) {
    let mut open = open("crash-marked", "x", cx);
    assert!(open.is_open());
    assert!(to_offer(&open.folders.0.data.join("crashes")).is_none());
}

#[cfg(unix)]
#[gpui::test]
fn a_report_that_cannot_be_marked_is_not_shown(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let folders = Folders::new("crash-read-only");
    leave_report(&folders.0.data, 1, "yes", "x");
    let crashes = folders.0.data.join("crashes");
    let allow = |mode| fs::set_permissions(&crashes, fs::Permissions::from_mode(mode)).unwrap();
    let report = to_offer(&crashes).unwrap();
    allow(0o500);
    // It would come again at every start.
    let window = cx.add_empty_window();
    let shown = window.update(|window, cx| offer(report, Rc::new(|_, _| ()), window, cx));
    allow(0o700);
    // Somebody whom the system refuses nothing can mark it all the same.
    assert_eq!(shown.is_none(), to_offer(&crashes).is_some());
}

// ---- the text in the box ----------------------------------------------------

#[gpui::test]
fn text_is_selected_with_the_mouse_and_copied(cx: &mut TestAppContext) {
    let mut open = open("crash-select", "one two_three four", cx);
    open.cx
        .write_to_clipboard(ClipboardItem::new_string("before".into()));
    // Nothing is selected, so there is nothing to copy.
    open.keys("secondary-c");
    assert_eq!(open.clipboard().as_deref(), Some("before"));

    let (from, to) = (open.place_of("Place"), open.place_of(" two"));
    open.press(from, 1, Modifiers::default());
    assert_eq!(open.selected(), "");
    open.drag_to(to);
    let expected = "Place: src/view/list.rs:108:13\nMessage: one";
    assert_eq!(open.selected(), expected);
    open.let_go(to);
    // The button is up: a move selects nothing.
    open.cx
        .simulate_mouse_move(from, None, Modifiers::default());
    assert_eq!(open.selected(), expected);
    open.keys("secondary-c");
    assert_eq!(open.clipboard().as_deref(), Some(expected));
    // It works from a button, too, and the selection stays.
    open.cx
        .write_to_clipboard(ClipboardItem::new_string("before".into()));
    open.keys("tab secondary-c");
    assert_eq!(open.clipboard().as_deref(), Some(expected));

    // Backwards.
    open.press(to, 1, Modifiers::default());
    open.drag_to(from);
    assert_eq!(open.selected(), expected);
    open.let_go(from);

    // With Shift it grows and shrinks from where it began.
    let four = open.place_of(" four");
    open.press(four, 1, Modifiers::shift());
    open.let_go(four);
    assert_eq!(open.selected(), " two_three");
}

#[gpui::test]
fn a_double_click_takes_the_word_and_a_third_the_line(cx: &mut TestAppContext) {
    let mut open = open("crash-words", "one two_three four", cx);
    let word = open.place_of("three");
    open.press(inside(word), 1, Modifiers::default());
    open.let_go(word);
    open.press(inside(word), 2, Modifiers::default());
    assert_eq!(open.selected(), "two_three");
    // It grows by words from here, to both sides.
    let four = open.place_of("our");
    open.drag_to(inside(four));
    assert_eq!(open.selected(), "two_three four");
    let one = open.place_of("ne two");
    open.drag_to(inside(one));
    assert_eq!(open.selected(), "one two_three");
    open.let_go(one);
    open.press(inside(word), 3, Modifiers::default());
    assert_eq!(open.selected(), "Message: one two_three four");
    open.let_go(word);
}

#[gpui::test]
fn all_is_selected_with_a_key(cx: &mut TestAppContext) {
    let mut open = open("crash-all", "x", cx);
    let text = open.text();
    open.keys("secondary-a secondary-c");
    assert_eq!(open.selected(), text);
    assert_eq!(open.clipboard().as_deref(), Some(text.as_str()));
}

#[gpui::test]
fn a_selection_goes_on_past_the_edge_of_the_box(cx: &mut TestAppContext) {
    let lines: String = (0..200).map(|n| format!("line {n}\n")).collect();
    let mut open = open("crash-drag", &lines, cx);
    let start = open.place_at(0);
    let box_ = open.cx.debug_bounds("report").unwrap();
    open.press(start, 1, Modifiers::default());
    let below = point(box_.center().x, box_.bottom() + px(3. * TEXT_SM.line));
    open.drag_to(below);
    let first = open.selected().len();
    assert!(first > 0);
    // The text moves on under the pointer.
    for _ in 0..5 {
        open.drag_to(below);
    }
    let then = open.selected().len();
    assert!(then > first, "{then} {first}");
    // Back over the top, to where nothing is above any more.
    let above = point(box_.center().x, px(1.));
    for _ in 0..5 {
        open.drag_to(above);
    }
    assert_eq!(open.selected(), "");
    // Far below the end, all of the rest is taken.
    let far = point(box_.center().x, px(715.));
    let text = open.text();
    for _ in 0..text.lines().count() {
        open.drag_to(far);
    }
    assert_eq!(open.selected(), text);
    // Let go outside the window: the next move comes without a button.
    open.cx
        .simulate_mouse_move(start, None, Modifiers::default());
    open.drag_to(start);
    assert_eq!(open.selected(), text);
}

#[gpui::test]
fn the_keyboard_scrolls_the_report(cx: &mut TestAppContext) {
    let lines: String = (0..200).map(|n| format!("line {n}\n")).collect();
    let mut open = open("crash-scroll", &lines, cx);
    let box_ = open.cx.debug_bounds("report").unwrap();
    let mut top = |keys: &str| {
        open.keys(keys);
        f32::from(box_.top() - open.place_at(0).y)
    };
    let start = top("up");
    assert_eq!(top("down") - start, TEXT_SM.line);
    assert_eq!(top("up"), start);
    let page = top("pagedown") - start;
    assert_eq!(page, f32::from(box_.size.height) - TEXT_SM.line);
    assert_eq!(top("home"), start);
    let end = top("end");
    assert_eq!(top("pagedown down"), end);
    assert_eq!(top("home"), start);
    let last = open.text().len() - 1;
    open.keys("end");
    let last = open.place_at(last);
    assert!(box_.contains(&last), "{last:?} {box_:?}");
}

/// The most rows that can be seen in the box, some of them in part.
fn rows_in_view() -> usize {
    (REPORT_BOX_H / TEXT_SM.line) as usize + 2
}

#[gpui::test]
fn ten_thousand_lines_take_no_more_than_ten(cx: &mut TestAppContext) {
    // A file with more than 128 KiB is no report.
    let mut open = open("crash-lines", &"a log line\n".repeat(10_000), cx);
    assert!(open.text().lines().count() > 10_000);
    open.keys("down pagedown end up home end");
    open.keys("secondary-a");
    let work = open.work();
    // The text was cut into rows once, and not for each frame.
    assert_eq!(work.cuts, 1);
    assert!(work.rows > 5 && work.rows <= rows_in_view(), "{work:?}");
}

#[gpui::test]
fn a_line_of_a_hundred_kilobytes_is_drawn_in_parts(cx: &mut TestAppContext) {
    let mut open = open("crash-line", &"0123456789".repeat(10_240), cx);
    assert!(open.text().lines().any(|line| line.len() > 100 * 1024));
    open.keys("down pagedown pagedown");
    let work = open.work();
    assert_eq!(work.cuts, 1);
    assert!(work.rows > 5 && work.rows <= rows_in_view(), "{work:?}");
    assert!(work.longest < 200, "{work:?}");
    // A press far down in it finds its place.
    let digits = open.text().find("0123").unwrap() + 50_000;
    let text = open.text();
    let at = open.place_at(digits);
    let to_view = at.y - open.cx.debug_bounds("report").unwrap().center().y;
    let steps = (f32::from(to_view) / TEXT_SM.line) as usize;
    open.keys(&vec!["down"; steps].join(" "));
    let (from, to) = (open.place_at(digits), open.place_at(digits + 5));
    open.press(from, 1, Modifiers::default());
    open.drag_to(to);
    open.let_go(to);
    assert_eq!(open.selected(), &text[digits..digits + 5]);
}
