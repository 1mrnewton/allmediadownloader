//! The way from a file to cookies that are saved, over a core that is a real
//! one. All files are made here, and so is what is in them.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
    time::Instant,
};

use allmedia_core::{CookieSource, Core, CoreConfig};
use gpui::{
    Context, Entity, FocusHandle, IntoElement, Modifiers, Render, Task, TestAppContext,
    VisualTestContext, Window, div, prelude::*, px, size,
};

use super::{
    words::{NOTHING_HANDED_OVER, ONE_AT_A_TIME, Place},
    *,
};
use crate::{
    input,
    settings::PickPath,
    testing::{Folders, PATIENCE, double_click},
    theme::{KeyboardNav, ReduceMotion, Theme},
    ui::{keyboard_root, shows_ring},
};

/// In the name and in the value of every cookie of these tests. Whoever looks
/// for it in what the app shows or writes finds a cookie there.
pub(crate) const SECRET: &str = "s3cr3t";
/// Until the year 2100, and since 1970.
pub(crate) const VALID: u64 = 4_102_444_800;
pub(crate) const PAST: u64 = 1000;

/// A `cookies.txt` with one cookie for each of these hosts.
pub(crate) fn cookies_txt(folder: &Path, name: &str, hosts: &[(&str, u64)]) -> PathBuf {
    let lines = hosts.iter().map(|(host, until)| {
        format!("{host}\tFALSE\t/\tFALSE\t{until}\tsid-{SECRET}\tvalue-{SECRET}\n")
    });
    let head = "# Netscape HTTP Cookie File\n\n".to_owned();
    write(folder, name, &(head + &lines.collect::<String>()))
}

pub(crate) fn write(folder: &Path, name: &str, text: &str) -> PathBuf {
    let file = folder.join(name);
    fs::write(&file, text).unwrap();
    file
}

/// What the extension sends for a page of this host.
fn json(host: &str, until: u64) -> Vec<u8> {
    format!(
        r#"[{{"name":"sid-{SECRET}","value":"value-{SECRET}","domain":"{host}",
             "hostOnly":true,"path":"/","secure":false,"httpOnly":true,"session":false,
             "expirationDate":{until}}}]"#
    )
    .into_bytes()
}

/// A window with a control that has the focus, and the importer over it.
struct Host {
    root: FocusHandle,
    behind: FocusHandle,
    importer: Entity<Importer>,
    /// Why nothing was imported, each time.
    told: Vec<String>,
    /// The sites that were.
    imported: Vec<String>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        keyboard_root(div().size_full(), &self.root)
            .child(div().size_full().track_focus(&self.behind))
            .children(self.importer.read(cx).dialog())
    }
}

struct Stage<'a> {
    cx: &'a mut VisualTestContext,
    host: Entity<Host>,
    cookies: Entity<Cookies>,
    folders: Folders,
}

fn open<'a>(name: &str, theme: Theme, cx: &'a mut TestAppContext) -> Stage<'a> {
    let folders = Folders::new(name);
    let core = Core::start(CoreConfig::new(&folders.0.downloads)).unwrap();
    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_global(theme);
        cx.set_global(ReduceMotion(true));
        cx.set_global(KeyboardNav::default());
        input::bind_keys(cx);
    });
    let cookies = cx.new(|cx| Cookies::new(core, cx));
    let of_host = cookies.clone();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let behind = cx.focus_handle();
        window.focus(&behind);
        let importer = cx.new(|cx| Importer::new(of_host.clone(), Place::Settings, cx));
        cx.observe(&importer, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&importer, |host: &mut Host, _, NotImported(why), _| {
            host.told.push(why.to_string());
        })
        .detach();
        cx.subscribe(&of_host, |host: &mut Host, _, Imported(site), _| {
            host.imported.push(site.clone());
        })
        .detach();
        Host {
            root: cx.focus_handle(),
            behind,
            importer,
            told: Vec::new(),
            imported: Vec::new(),
        }
    });
    cx.simulate_resize(size(px(760.), px(560.)));
    cx.update(|window, _| window.activate_window());
    Stage {
        cx,
        host,
        cookies,
        folders,
    }
}

impl Stage<'_> {
    fn data(&self) -> PathBuf {
        self.folders.0.data.clone()
    }

    fn until(&mut self, what: &str, holds: impl Fn(&mut Self) -> bool) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            if holds(self) {
                return;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn pick(&mut self, file: &Path, wanted: Option<&str>) {
        let file = file.to_owned();
        let pick: PickPath = Rc::new(move |_, _, _| Task::ready(Some(file.clone())));
        let wanted = wanted.map(|host| Wanted::new([host.to_owned()], None::<String>));
        let importer = self.importer();
        importer.update_in(self.cx, |importer, window, cx| {
            importer.pick_file(wanted, &pick, window, cx);
        });
    }

    /// Picks a file, and waits for the dialog.
    fn ask(&mut self, file: &Path, wanted: Option<&str>) {
        self.pick(file, wanted);
        self.until("the dialog", |stage| stage.is_open());
    }

    fn importer(&mut self) -> Entity<Importer> {
        self.host
            .read_with(self.cx, |host, _| host.importer.clone())
    }

    fn is_open(&mut self) -> bool {
        self.importer().read_with(self.cx, |it, _| it.is_open())
    }

    fn told(&mut self) -> Vec<String> {
        self.host
            .update(self.cx, |host, _| std::mem::take(&mut host.told))
    }

    fn imported(&mut self) -> Vec<String> {
        self.host
            .read_with(self.cx, |host, _| host.imported.clone())
    }

    /// All that can be read in the dialog.
    fn texts(&mut self) -> Vec<String> {
        let importer = self.importer();
        importer.read_with(self.cx, |importer, cx| {
            importer.asking().unwrap().read(cx).texts(cx)
        })
    }

    fn site(&mut self) -> String {
        let importer = self.importer();
        importer.read_with(self.cx, |importer, cx| {
            importer.asking().unwrap().read(cx).site().to_owned()
        })
    }

    fn focused(&mut self) -> Option<&'static str> {
        let importer = self.importer();
        self.cx.update(|window, cx| {
            let dialog = importer.read(cx).asking()?.clone();
            dialog.read(cx).focused(window, cx)
        })
    }

    /// Whether the ring shows around the control that has the focus.
    fn has_ring(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let focus = window.focused(cx);
            focus.is_some_and(|focus| shows_ring(&focus, window, cx))
        })
    }

    fn is_behind_focused(&mut self) -> bool {
        let host = self.host.clone();
        self.cx
            .update(|window, cx| host.read(cx).behind.is_focused(window))
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    /// The saved sites with where they are from.
    fn saved(&mut self) -> Vec<(String, Option<CookieSource>)> {
        self.cookies.read_with(self.cx, |cookies, _| {
            let sites = cookies.sites().unwrap_or_default().iter();
            sites.map(|site| (site.site.clone(), site.source)).collect()
        })
    }
}

const THREE: [(&str, u64); 3] = [
    ("www.one.example", VALID),
    ("two.example", VALID),
    ("three.example", VALID),
];

#[gpui::test]
fn only_the_chosen_site_is_taken(cx: &mut TestAppContext) {
    let mut stage = open("ck-one", Theme::dark(), cx);
    let file = cookies_txt(&stage.data(), "three.txt", &THREE);
    stage.ask(&file, Some("cdn.two.example"));
    let texts = stage.texts();
    assert_eq!(texts[0], "Import cookies from this file?");
    assert!(texts[1].contains("sent only to two.example."), "{texts:?}");
    // The list is all there is besides: nothing is missing or left out.
    assert_eq!(texts[2..], ["one.example", "three.example", "two.example"]);
    stage.keys("enter");
    assert!(!stage.is_open() && stage.is_behind_focused());
    stage.until("the import", |stage| !stage.imported().is_empty());
    assert_eq!(stage.imported(), ["two.example"]);
    let two = ("two.example".to_owned(), Some(CookieSource::CookiesTxt));
    assert_eq!(stage.saved(), [two]);
    assert_eq!(stage.told(), [""; 0]);
}

#[gpui::test]
fn a_file_of_one_site_names_it_and_says_what_it_replaces(cx: &mut TestAppContext) {
    let mut stage = open("ck-single", Theme::dark(), cx);
    let rows = [("one.example", VALID), ("old.example", PAST)];
    let file = cookies_txt(&stage.data(), "one.txt", &rows);
    fs::write(&file, fs::read_to_string(&file).unwrap() + "no cookie\n").unwrap();
    stage.ask(&file, None);
    let texts = stage.texts();
    assert_eq!(texts[0], "Import cookies for one.example?");
    let left_out = "Left out: 1 expired site and 1 unreadable line.";
    assert_eq!(texts[2..], [left_out]);
    stage.keys("enter");
    stage.until("the import", |stage| stage.imported().len() == 1);

    stage.ask(&file, Some("nowhere.example"));
    let texts = stage.texts();
    assert_eq!(
        texts[2..],
        [
            "There are no cookies for nowhere.example in this file.",
            "They replace the cookies saved for one.example.",
            left_out
        ]
    );
    // Escape takes nothing, and neither does Cancel.
    stage.keys("escape");
    assert!(!stage.is_open() && stage.is_behind_focused());
    stage.ask(&file, None);
    stage.keys("tab space");
    assert!(!stage.is_open());
    stage.ask(&file, Some("old.example"));
    let expired = "The cookies for old.example in this file have expired.";
    assert_eq!(stage.texts()[2], expired);
    stage.keys("escape");
    assert_eq!(stage.imported().len(), 1);
}

#[gpui::test]
fn each_file_of_no_use_has_its_own_sentence(cx: &mut TestAppContext) {
    let mut stage = open("ck-useless", Theme::dark(), cx);
    let data = stage.data();
    let large = data.join("large.txt");
    // Longer than it is on the disk.
    let length = 17 << 20;
    fs::File::create(&large).unwrap().set_len(length).unwrap();
    let files = [
        (
            write(&data, "letter.txt", &format!("Dear {SECRET},\nhello\n")),
            "This isn’t a cookies.txt file.",
        ),
        (
            write(&data, "empty.txt", ""),
            "There are no cookies in this file.",
        ),
        (
            cookies_txt(&data, "comments.txt", &[]),
            "There are no cookies in this file.",
        ),
        (
            cookies_txt(&data, "old.txt", &[("one.example", PAST)]),
            "The cookies in this file have all expired.",
        ),
        (data.join("gone.txt"), "This file can’t be read."),
        (
            large,
            "This file is too large to be a cookies.txt: it has more than 16 MB.",
        ),
        (data.clone(), "This isn’t a cookies.txt file."),
    ];
    for (file, sentence) in files {
        stage.pick(&file, Some("one.example"));
        stage.until("the sentence", |stage| {
            let host = stage.host.clone();
            host.read_with(stage.cx, |host, _| !host.told.is_empty())
        });
        assert_eq!(stage.told(), [sentence], "{}", file.display());
        assert!(!stage.is_open());
    }
    assert_eq!(stage.saved(), []);
}

#[gpui::test]
fn a_file_that_is_gone_by_then_is_said_after_the_dialog(cx: &mut TestAppContext) {
    let mut stage = open("ck-gone", Theme::dark(), cx);
    let file = cookies_txt(&stage.data(), "one.txt", &[("one.example", VALID)]);
    stage.ask(&file, None);
    fs::remove_file(&file).unwrap();
    stage.keys("enter");
    stage.until("the sentence", |stage| {
        let host = stage.host.clone();
        host.read_with(stage.cx, |host, _| !host.told.is_empty())
    });
    let failed = "Couldn’t save the cookies for one.example. Open the log for details.";
    assert_eq!(stage.told(), [failed]);
    assert_eq!((stage.saved(), stage.imported()), (vec![], vec![]));
}

/// What comes of cookies that the extension sent, once that is known.
type Answers = Rc<RefCell<Vec<Result<(), &'static str>>>>;

fn hand_over(
    importer: &Entity<Importer>,
    json: Vec<u8>,
    host: &str,
    cx: &mut VisualTestContext,
) -> Answers {
    let answers = Answers::default();
    let given = answers.clone();
    importer.update_in(cx, |importer, window, cx| {
        let answer = move |it| given.borrow_mut().push(it);
        let window = window.window_handle();
        importer.hand_over(json, host.to_owned(), move |_| Some(window), answer, cx);
    });
    answers
}

#[gpui::test]
fn the_dialog_takes_cookies_that_came_from_no_file(cx: &mut TestAppContext) {
    let mut stage = open("ck-extension", Theme::dark(), cx);
    let importer = stage.importer();
    let cookies = json("www.one.example", VALID);
    let answers = hand_over(&importer, cookies.clone(), "www.one.example", stage.cx);
    // It has to wait for the core.
    assert_eq!(*answers.borrow(), []);
    let second = hand_over(&importer, cookies.clone(), "www.one.example", stage.cx);
    assert_eq!(*second.borrow(), [Err(ONE_AT_A_TIME)]);
    stage.until("the dialog", |stage| stage.is_open());
    // The answer does not wait for what the user says.
    assert_eq!(*answers.borrow(), [Ok(())]);
    let third = hand_over(&importer, cookies.clone(), "www.one.example", stage.cx);
    assert_eq!(*third.borrow(), [Err(ONE_AT_A_TIME)]);
    // Nor is there a second dialog in another window.
    let saved = stage.cookies.clone();
    let other = stage
        .cx
        .new(|cx| Importer::new(saved, Place::Elsewhere, cx));
    let fourth = hand_over(&other, cookies, "www.one.example", stage.cx);
    assert_eq!(*fourth.borrow(), [Err(ONE_AT_A_TIME)]);
    // It names the site they will be sent to, and not the one host.
    let texts = stage.texts();
    assert_eq!(texts[0], "Import cookies for one.example?");
    assert!(texts[1].contains("sent only to one.example."), "{texts:?}");
    stage.keys("enter");
    stage.until("the import", |stage| !stage.imported().is_empty());
    let one = ("one.example".to_owned(), Some(CookieSource::Extension));
    assert_eq!(stage.saved(), [one]);

    for json in [
        json("one.example", PAST),
        json("two.example", VALID),
        b"[]".to_vec(),
    ] {
        let answers = hand_over(&importer, json, "one.example", stage.cx);
        stage.until("the answer", |_| !answers.borrow().is_empty());
        assert_eq!(*answers.borrow(), [Err(NOTHING_HANDED_OVER)]);
        assert!(!stage.is_open() && !other.read_with(stage.cx, |it, _| it.is_busy()));
        // The popup says it, and the window nothing.
        assert_eq!(stage.told(), [""; 0]);
    }
}

/// The keys of a dialog (§5.12, §5.25), in both themes.
#[gpui::test]
fn the_dialog_is_used_with_keys_alone(cx: &mut TestAppContext) {
    for (name, theme) in [("ck-dark", Theme::dark()), ("ck-light", Theme::light())] {
        let mut stage = open(name, theme, cx);
        let file = cookies_txt(&stage.data(), "three.txt", &THREE);
        stage.ask(&file, None);
        assert_eq!(stage.focused(), Some("import"));
        // It was opened with the mouse, as far as anybody knows.
        assert!(!stage.has_ring());
        // Tab goes round inside, in the order of what is read.
        for next in ["site", "cancel", "import", "site"] {
            stage.keys("tab");
            assert_eq!(stage.focused(), Some(next));
            assert!(stage.has_ring());
        }
        for before in ["import", "cancel", "site"] {
            stage.keys("shift-tab");
            assert_eq!(stage.focused(), Some(before));
        }
        // The menu of the select has the keys while it is open.
        assert_eq!(stage.site(), "one.example");
        stage.keys("space down enter");
        assert!(stage.is_open());
        assert_eq!(
            (stage.site(), stage.focused()),
            ("three.example".into(), Some("site"))
        );
        let body = stage.texts().swap_remove(1);
        assert!(body.contains("sent only to three.example."), "{body}");
        stage.keys("down escape");
        assert!(stage.is_open());
        assert_eq!(stage.focused(), Some("site"));
        // Return is the dialog's wherever the focus is, and Escape too.
        stage.keys("escape");
        assert!(!stage.is_open() && stage.is_behind_focused());
        stage.ask(&file, None);
        stage.keys("tab enter");
        assert!(!stage.is_open() && stage.is_behind_focused());
        stage.until("the import", |stage| !stage.imported().is_empty());
        assert_eq!(stage.imported(), ["one.example"]);
    }
}

#[gpui::test]
fn a_press_that_was_meant_for_something_else_is_no_answer(cx: &mut TestAppContext) {
    let mut stage = open("ck-press", Theme::dark(), cx);
    let file = cookies_txt(&stage.data(), "one.txt", &[("one.example", VALID)]);
    stage.ask(&file, None);
    // Return, held down since the picker.
    stage.cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
    });
    assert!(stage.is_open());
    // Beside the dialog.
    let beside = gpui::point(px(5.), px(5.));
    stage.cx.simulate_click(beside, Modifiers::default());
    assert!(stage.is_open());
    // No second dialog, whatever is picked meanwhile.
    let other = cookies_txt(&stage.data(), "two.txt", &[("two.example", VALID)]);
    stage.pick(&other, None);
    stage.cx.run_until_parked();
    assert_eq!(stage.site(), "one.example");
    let at = stage.cx.debug_bounds("cookies import").unwrap().center();
    double_click(at, stage.cx);
    stage.until("the import", |stage| !stage.imported().is_empty());
    assert_eq!(stage.imported(), ["one.example"]);
    assert!(!stage.is_open() && stage.is_behind_focused());
}

#[gpui::test]
fn a_site_leaves_the_list_and_the_others_stay(cx: &mut TestAppContext) {
    let mut stage = open("ck-remove", Theme::dark(), cx);
    let file = cookies_txt(&stage.data(), "three.txt", &THREE);
    for host in ["one.example", "two.example"] {
        let before = stage.imported().len();
        stage.ask(&file, Some(host));
        stage.keys("enter");
        stage.until("the import", |stage| stage.imported().len() > before);
    }
    let cookies = stage.cookies.clone();
    let names = |stage: &mut Stage| {
        let saved = stage.saved().into_iter().map(|(site, _)| site);
        saved.collect::<Vec<_>>()
    };
    assert_eq!(names(&mut stage), ["one.example", "two.example"]);
    cookies.update(stage.cx, |cookies, cx| {
        cookies.remove("one.example".to_owned(), |why, _| panic!("{why}"), cx);
        // At once, and before the core has answered.
        assert!(!cookies.has("one.example") && cookies.has("two.example"));
    });
    let core = cookies.read_with(stage.cx, |cookies, _| cookies.core());
    stage.until("the core", |_| {
        let sites = crate::quit::wait_for(core.cookie_sites(), PATIENCE);
        sites.unwrap().unwrap().len() == 1
    });
    stage.cx.run_until_parked();
    assert_eq!(names(&mut stage), ["two.example"]);
}

/// Neither the name nor the value of a cookie is in what these say of
/// themselves, whatever was read.
#[test]
fn nothing_that_can_be_printed_has_a_cookie_in_it() {
    let offer = super::offer::Offer {
        from: allmedia_core::CookiesFrom::Extension(json("one.example", VALID)),
        sites: vec!["one.example".to_owned()],
        chosen: 0,
        missing: None,
        left_out: None,
    };
    let said = format!("{offer:?}");
    assert!(
        said.contains("one.example") && !said.contains(SECRET),
        "{said}"
    );
}
