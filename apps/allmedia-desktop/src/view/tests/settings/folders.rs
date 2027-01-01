//! Every place that names a folder names the one that a file really goes to:
//! the sheet, the row, the banner, the empty list and the details.

#[cfg(unix)]
use allmedia_core::settings::Category;
use allmedia_core::{Format, FormatKind};

use super::{super::choosing::format, *};
use crate::sheet::{Choice, FormatSheet, Preset};
#[cfg(unix)]
use crate::{theme::WINDOW_MIN, view::model::SEPARATOR};

/// A site with a video, and its sound alone.
fn site_with_sound(ground: &Ground) -> Site {
    let link = |path: &str, len| {
        ground.server.add_file(path, len, "\"v1\"");
        ground.server.url_for(path)
    };
    Site::with(vec![
        format("film", 720, &link("/film.mp4", 90_000)),
        Format {
            kind: FormatKind::AudioOnly,
            ext: "m4a".into(),
            vcodec: None,
            height: None,
            ..format("sound", 0, &link("/sound.m4a", 30_000))
        },
    ])
}

/// Goes through the qualities of the sheet with this key to that one.
fn choose(desk: &mut Desk, sheet: &Entity<FormatSheet>, key: &str, preset: Preset) {
    let wanted = Some(Choice::Preset(preset));
    for _ in 0..4 {
        if sheet.read_with(desk.screen.cx, |sheet, _| sheet.chosen()) == wanted {
            return;
        }
        desk.screen.keys(key);
    }
    panic!("the sheet has no {preset:?}");
}

#[gpui::test]
fn the_sheet_names_the_folder_that_the_chosen_file_goes_to(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-sheet");
    let site = site_with_sound(&ground);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    desk.move_less();
    let downloads = desk.screen.folders.0.downloads.clone();
    let [video, audio] = ["Video", "Audio"].map(|name| downloads.join(name));
    let goes_to = |folder: &PathBuf| GoesTo::Folder(folder.clone());

    desk.screen.paste("film");
    let sheet = desk.screen.until_sheet("film");
    let id = desk.screen.until_waits("film");
    desk.screen.until_goes_to(&sheet, &goes_to(&video));
    // There and back, and what is said last is what counts.
    desk.screen.until_told();
    choose(&mut desk, &sheet, "down", Preset::Audio);
    desk.screen.until_goes_to(&sheet, &goes_to(&audio));
    choose(&mut desk, &sheet, "up", Preset::Best);
    desk.screen.until_goes_to(&sheet, &goes_to(&video));
    desk.screen.keys("enter");
    assert_eq!(desk.folder_of(id), video);

    desk.screen.paste("song");
    let sheet = desk.screen.until_sheet("song");
    let id = desk.screen.until_waits("song");
    desk.screen.until_told();
    choose(&mut desk, &sheet, "down", Preset::Audio);
    desk.screen.until_goes_to(&sheet, &goes_to(&audio));
    desk.screen.keys("enter");
    assert_eq!(desk.folder_of(id), audio);
}

#[gpui::test]
fn a_folder_that_was_picked_in_the_sheet_stays_whatever_is_chosen(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-picked");
    let site = site_with_sound(&ground);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    let own = desk.screen.folders.0.data.join("own");
    fs::create_dir_all(&own).unwrap();

    desk.screen.paste("film");
    let sheet = desk.screen.until_sheet("film");
    let id = desk.screen.until_waits("film");
    desk.picks.replace(Some(own.clone()));
    // Past the table's button and the box to the folder's, and back.
    desk.screen.keys("tab tab tab space");
    let picked = GoesTo::Folder(own.clone());
    desk.screen.until_goes_to(&sheet, &picked);
    desk.screen.keys("shift-tab shift-tab shift-tab");
    desk.screen.until_told();
    for (key, preset) in [
        ("down", Preset::Audio),
        ("up", Preset::Best),
        ("down", Preset::Audio),
    ] {
        choose(&mut desk, &sheet, key, preset);
        desk.screen.a_while();
        let shown = sheet.read_with(desk.screen.cx, |sheet, _| sheet.goes_to());
        assert_eq!(shown.as_ref(), Some(&picked), "with {preset:?}");
    }
    desk.screen.keys("enter");
    assert_eq!(desk.folder_of(id), own);
}

/// Several videos that go to different folders have the download folder in
/// common.
#[gpui::test]
fn a_shared_sheet_says_that_its_files_are_sorted(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-shared");
    let site = Site::new(&ground.server);
    let [film, song] = [("/a.mp4", 90_000), ("/b.mp3", 30_000)].map(|(path, len)| {
        ground.server.add_file(path, len, "\"v1\"");
        ground.server.url_for(path)
    });
    site.list(vec![film, song]);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    let downloads = desk.screen.folders.0.downloads.clone();
    desk.screen.paste("list");
    let sheet = desk.screen.until_sheet("A list");
    let both = GoesTo::Sorted(downloads.clone());
    desk.screen.until_goes_to(&sheet, &both);
    desk.screen.place("save to");
}

// ---- a folder that can't be written to ------------------------------------------

/// As the window writes it: with its middle left out.
#[cfg(unix)]
fn short(folder: &std::path::Path) -> String {
    crate::format::middle(&paths::shown(folder))
}

/// The name of the line of a row that says this, with its path shortened.
#[cfg(unix)]
fn of_hint(said: &str) -> String {
    format!("hint: {SEPARATOR}{said}")
}

impl Desk<'_> {
    /// Whether this stands somewhere, or did. gpui does not forget a name.
    fn has_said(&mut self, name: String) -> bool {
        self.screen.cx.run_until_parked();
        // gpui keeps the names of its last two frames, and a region that has
        // not changed is in only one of them.
        self.screen.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        self.screen.has_drawn(name.leak())
    }

    /// Chooses it in the settings, where the button has the focus.
    fn pick(&mut self, folder: &std::path::Path) {
        self.picks.replace(Some(folder.to_owned()));
        self.pane().expect("the settings window").keys("enter");
        assert!(self.picks.borrow().is_none(), "nobody has asked");
    }

    fn change(&mut self, change: Change) {
        wait(self.screen.core().change_setting(change)).unwrap();
    }
}

/// Only the tests with a folder that can't be written to need these.
#[cfg(unix)]
impl Desk<'_> {
    /// How a line writes this folder in the room it has: at most its first
    /// part and its last two.
    #[track_caller]
    fn drawn(&mut self, line: &str, folder: &std::path::Path) -> String {
        let short = short(folder);
        let end = |count: usize| {
            short
                .rsplitn(count + 1, '/')
                .take(count)
                .collect::<Vec<_>>()
        };
        let end = |count: usize| {
            format!(
                "…/{}",
                end(count).into_iter().rev().collect::<Vec<_>>().join("/")
            )
        };
        let lines = [short.clone(), end(2), end(1)].map(|path| format!("{line}: {path}"));
        let drawn = lines.iter().find(|name| self.has_said((*name).clone()));
        drawn.expect("the path").clone()
    }

    /// The pointer stays on this until there is a tooltip, which says that.
    #[track_caller]
    fn tells(&mut self, name: String, whole: &str) {
        let tip = format!("tip {whole}");
        assert!(!self.has_said(tip.clone()), "it was there before: {tip}");
        self.screen.point_at(name.leak());
        self.screen
            .cx
            .executor()
            .advance_clock(Duration::from_secs(1));
        assert!(self.has_said(tip.clone()), "not there: {tip}");
        self.screen.point_at("link field");
    }

    fn add(&mut self, path: &str, len: usize) -> JobId {
        self.screen.server.add_file(path, len, "\"v1\"");
        let link = self.screen.server.url_for(path);
        wait(self.screen.core().add(AddRequest::new(link))).unwrap()
    }

    fn until_failed(&mut self, id: JobId) {
        self.screen.until("the failure", |view| {
            view.list.get(id).is_some_and(|row| row.has_failed())
        });
    }

    fn until_blocked(&mut self, folder: Option<&std::path::Path>) {
        let until = Instant::now() + PATIENCE;
        loop {
            self.screen.cx.run_until_parked();
            let blocked = |view: &MainView| view.blocked_folder().map(ToOwned::to_owned);
            let blocked = self.screen.read(blocked);
            if blocked.as_deref() == folder {
                return;
            }
            assert!(Instant::now() < until, "{blocked:?} and not {folder:?}");
            // The banner looks again every few seconds of the test's clock.
            self.screen
                .cx
                .executor()
                .advance_clock(Duration::from_secs(1));
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(unix)]
#[gpui::test]
fn a_categorys_folder_that_cannot_be_written_to_is_named_everywhere(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-shut");
    let config = config(&ground);
    let documents = ground.folders.0.downloads.join("Documents");
    close_folder(&documents, 0o555);
    let mut desk = start(ground, config, cx);
    let id = desk.add("/paper.pdf", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&documents));

    // The banner and the row, and the tooltips with all of the path.
    let (short, whole) = (short(&documents), paths::shown(&documents));
    assert!(short.ends_with("/downloads/Documents"), "{short}");
    let sentence = |folder: &str| format!("Can’t write to {folder}.");
    desk.tells(format!("text: {}", sentence(&short)), &sentence(&whole));
    let of_row = |folder: &str| format!("{} Choose another folder in Settings.", sentence(folder));
    desk.tells(of_hint(&of_row(&short)), &of_row(&whole));
    // The details: where it is saved to, and the message.
    desk.screen.select(&[id]);
    desk.screen.keys("secondary-i");
    let narrow = desk.drawn("saved to", &documents);
    desk.tells(narrow, &whole);
    let folder = desk
        .screen
        .read(|view| view.list.get(id).unwrap().folder().map(PathBuf::from));
    assert_eq!(folder.as_ref(), Some(&documents));

    // Another folder for all downloads is no way out, and the categories are.
    desk.screen.press_banner();
    let mut pane = desk.pane().expect("the settings window");
    assert!(pane.rows().contains(&Row::Categories));
    pane.close();
    desk.screen.cx.update(|window, _| window.activate_window());

    close_folder(&documents, 0o755);
    desk.until_blocked(None);
    desk.screen.click("retry paper.pdf");
    assert_eq!(desk.folder_of(id), documents);
}

/// The way out by the settings: the category gets another folder.
#[cfg(unix)]
#[gpui::test]
fn the_banner_of_a_category_follows_its_folder(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-follow");
    let config = config(&ground);
    let downloads = ground.folders.0.downloads.clone();
    let [documents, papers, good] = ["Documents", "Papers", "good"].map(|it| downloads.join(it));
    close_folder(&documents, 0o555);
    close_folder(&papers, 0o555);
    let mut desk = start(ground, config, cx);
    let id = desk.add("/paper.pdf", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&documents));

    let with = |desk: &Desk, name: &str, folder: &str| {
        let mut categories = desk.settings().categories.clone();
        let is_it = |one: &&mut Category| one.types.iter().any(|it| it == "pdf");
        let category = categories.iter_mut().find(is_it).unwrap();
        (category.name, category.folder) = (name.to_owned(), Some(folder.into()));
        Change::Categories(categories)
    };
    // Another name changes nothing.
    let change = with(&desk, "Texts", "Documents");
    desk.change(change);
    desk.until_set("the name", |now| {
        now.categories.iter().any(|it| it.name == "Texts")
    });
    desk.screen.a_while();
    desk.until_blocked(Some(&documents));
    // One that is no better, and one that is.
    let change = with(&desk, "Texts", "Papers");
    desk.change(change);
    desk.until_blocked(Some(&papers));
    let change = with(&desk, "Texts", "good");
    desk.change(change);
    desk.until_blocked(None);
    desk.screen.click("retry paper.pdf");
    assert_eq!(desk.folder_of(id), good);

    // Without the category there is nothing to say about its folder.
    let id = desk.add("/other.pdf", 3000);
    assert_eq!(desk.folder_of(id), good);
    close_folder(&good, 0o555);
    let id = desk.add("/third.pdf", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&good));
    desk.change(Change::Categories(vec![]));
    desk.until_blocked(None);
    for folder in [documents, papers, good] {
        close_folder(&folder, 0o755);
    }
}

/// The folders of the categories are in the download folder: what helps is
/// another one of those.
#[cfg(unix)]
#[gpui::test]
fn the_banner_names_the_download_folder_when_nothing_goes_into_it(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-main");
    let config = config(&ground);
    let downloads = ground.folders.0.downloads.clone();
    close_folder(&downloads, 0o555);
    let mut desk = start(ground, config, cx);
    let good = desk.screen.folders.0.data.join("good");
    let id = desk.add("/paper.pdf", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&downloads));
    desk.picks.replace(Some(good.clone()));
    desk.screen.press_banner();
    desk.until_set("the folder", |now| now.save_to.as_ref() == Some(&good));
    desk.until_blocked(None);
    desk.screen.click("retry paper.pdf");
    assert_eq!(desk.folder_of(id), good.join("Documents"));
    close_folder(&downloads, 0o755);
}

// ---- the folder of the environment ----------------------------------------------

#[cfg(unix)]
#[gpui::test]
fn nothing_is_written_outside_of_the_folder_of_the_environment(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-given");
    let data = ground.folders.0.data.clone();
    let [given, elsewhere] = ["given", "elsewhere"].map(|name| data.join(name));
    let documents = given.join("Documents");
    let config = CoreConfig {
        save_to: Some(given.clone()),
        ..self::config(&ground)
    };
    let mut desk = start(ground, config, cx);
    let mut categories = desk.settings().categories.clone();
    let category = categories.iter_mut().find(|one| one.name == "Documents");
    category.unwrap().folder = Some(elsewhere.clone());
    desk.change(Change::Categories(categories));
    desk.until_set("the folder", |now| {
        now.categories
            .iter()
            .any(|one| one.folder.as_ref() == Some(&elsewhere))
    });
    // The empty list does not speak of a place that nothing goes to.
    let said = format!(
        "Files are saved to {}, sorted by category.",
        paths::shown(&given)
    );
    assert!(desk.has_said(said));

    // Also when the first try has failed, and it looks where it is to go.
    close_folder(&documents, 0o555);
    let id = desk.add("/paper.pdf", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&documents));
    desk.screen.click("retry paper.pdf");
    desk.screen.a_while();
    desk.until_failed(id);
    close_folder(&documents, 0o755);
    desk.until_blocked(None);
    desk.screen.click("retry paper.pdf");
    assert_eq!(desk.folder_of(id), documents);
    assert!(!elsewhere.exists());

    // The settings say so, in the table too.
    let pane = desk.open_at(Row::SaveTo);
    let help = pane.view.read_with(&pane.cx, |view, _| view.save_to_help());
    assert!(
        help.contains("the folders of all categories are in it"),
        "{help}"
    );
    let mut pane = desk.open_at(Row::Categories);
    pane.cx.run_until_parked();
    let name: String = format!("folder: {}", short(&documents));
    assert!(pane.cx.debug_bounds(name.leak()).is_some());
}

// ---- the same folder in the same way --------------------------------------------

#[cfg(unix)]
#[gpui::test]
fn a_path_that_is_too_long_reads_the_same_everywhere(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-long");
    let site = Site::new(&ground.server);
    let config = site.config(&ground);
    let folder = ground.folders.0.data.join("Kept/Talks");
    fs::create_dir_all(&folder).unwrap();
    let mut desk = start(ground, config, cx);
    desk.move_less();
    desk.change(Change::SaveTo(Some(folder.clone())));
    desk.change(Change::Categories(vec![]));
    desk.screen.until("the folder", |view| {
        view.folder == folder && view.settings.categories.is_empty()
    });
    let (short, whole) = (short(&folder), paths::shown(&folder));
    assert!(short.ends_with("/…/Kept/Talks"), "{short}");

    let saved_to = |folder: &str| format!("Files are saved to {folder}.");
    let name = format!("files go to: {}", saved_to(&short));
    desk.tells(name, &saved_to(&whole));

    desk.screen.paste("talk");
    let sheet = desk.screen.until_sheet("talk");
    let goes_to = GoesTo::Folder(folder.clone());
    desk.screen.until_goes_to(&sheet, &goes_to);
    assert!(desk.has_said(format!("folder: {short}")));
    let place = desk.screen.place(format!("folder: {short}").leak());
    desk.screen
        .cx
        .simulate_mouse_move(place.center(), None, Modifiers::default());
    desk.screen
        .cx
        .executor()
        .advance_clock(Duration::from_secs(1));
    assert!(desk.has_said(format!("tip {whole}")));
    desk.screen.keys("escape");
    desk.screen
        .until("the end of the sheet", |view| !view.choosing.is_open());

    // The rest is in the window of a new start.
    let ground = desk.quit();
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    close_folder(&folder, 0o555);
    let id = desk.add("/first.bin", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&folder));
    let sentence = |folder: &str| format!("Can’t write to {folder}.");
    desk.tells(format!("text: {}", sentence(&short)), &sentence(&whole));
    let of_row = |folder: &str| format!("{} Choose another folder in Settings.", sentence(folder));
    desk.tells(of_hint(&of_row(&short)), &of_row(&whole));
    desk.screen.select(&[id]);
    desk.screen.keys("secondary-i");
    desk.tells(format!("saved to: {short}"), &whole);
    close_folder(&folder, 0o755);
}

/// Where a row has no room for what to do, it says at least which folder it
/// is, as the banner over it.
#[cfg(unix)]
#[gpui::test]
fn the_smallest_window_names_the_folder_in_the_row_too(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-small");
    let config = config(&ground);
    let folder = ground
        .folders
        .0
        .data
        .join("Media archive of the whole family/Conference recordings from Accra/Documents");
    let mut desk = start(ground, config, cx);
    desk.change(Change::SaveTo(Some(folder.clone())));
    desk.change(Change::Categories(vec![]));
    desk.screen
        .until("the folder", |view| view.folder == folder);
    close_folder(&folder, 0o555);
    let id = desk.add("/first.bin", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&folder));
    let whole = format!(
        "Can’t write to {}. Choose another folder in Settings.",
        paths::shown(&folder)
    );
    let (width, height) = WINDOW_MIN;
    desk.screen.cx.simulate_resize(size(px(width), px(height)));
    let said = "Can’t write to …/Documents.";
    assert!(desk.has_said(format!("text: {said}")));
    desk.tells(of_hint(said), &whole);
    close_folder(&folder, 0o755);
}

// ---- the empty list ---------------------------------------------------------------

#[gpui::test]
fn the_empty_list_says_where_files_go(cx: &mut TestAppContext) {
    for look in [ThemeChoice::Dark, ThemeChoice::Light] {
        let ground = Ground::new(&format!("folders-empty-{look:?}"));
        let config = config(&ground);
        let downloads = ground.folders.0.downloads.clone();
        let elsewhere = ground.folders.0.data.join("elsewhere");
        let mut desk = start(ground, config, cx);
        desk.screen.cx.update(|window, cx| {
            cx.set_global(look.theme(window.appearance()));
            window.refresh();
        });
        let said = |after: &str| format!("Files are saved to {}{after}", paths::shown(&downloads));
        let [plain, sorted, apart] = [
            ".",
            ", sorted by category.",
            ", or where their category says.",
        ]
        .map(said);
        assert!(desk.has_said(sorted.clone()));
        assert!(!desk.has_said(plain.clone()) && !desk.has_said(apart.clone()));

        // Categories that sort nothing into a folder of their own.
        let mut categories = desk.settings().categories.clone();
        for category in &mut categories {
            category.folder = None;
        }
        desk.change(Change::Categories(categories.clone()));
        desk.screen.until("the categories", |view| {
            view.settings
                .categories
                .iter()
                .all(|one| one.folder.is_none())
        });
        assert!(desk.has_said(plain) && !desk.has_said(apart.clone()));

        // One that is not in the download folder.
        categories[0].folder = Some(elsewhere);
        desk.change(Change::Categories(categories));
        desk.screen.until("the categories", |view| {
            view.settings.categories[0].folder.is_some()
        });
        assert!(desk.has_said(apart));
    }
}

// ---- two folders, one after the other ---------------------------------------------

#[gpui::test]
fn of_two_folders_chosen_quickly_the_second_counts(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-quick");
    let config = config(&ground);
    let [one, two] = ["one", "two"].map(|name| ground.folders.0.data.join(name));
    let mut desk = start(ground, config, cx);
    let (open, gate) = oneshot::channel();
    desk.held.borrow_mut().insert(one.clone(), gate);
    desk.open_at(Row::SaveTo).keys("tab");
    desk.pick(&one);
    desk.pick(&two);
    let end = Instant::now() + PATIENCE;
    while desk.settings().save_to.as_ref() != Some(&two) {
        assert!(Instant::now() < end, "timed out waiting for the second");
        desk.screen.a_while();
    }
    // The look at the first still goes on, and has no answer.
    desk.screen.a_while();
    assert_eq!(desk.pane().unwrap().values(), None);

    open.send(()).unwrap();
    desk.until_set("both answers", |now| now.save_to.as_ref() == Some(&two));
    desk.screen.a_while();
    assert_eq!(desk.settings().save_to.as_ref(), Some(&two));
    let pane = desk.pane().unwrap();
    assert_eq!(pane.values().unwrap().save_to.as_ref(), Some(&two));
    assert_eq!(pane.error(Row::SaveTo), None);
    assert_eq!(desk.screen.read(|view| view.folder.clone()), two);
}

/// The first is no better for having been looked at longer: nothing is said
/// about a folder that nobody wants any more. If the second is no good, the
/// first still counts.
#[cfg(unix)]
#[gpui::test]
fn an_older_choice_of_a_folder_is_answered_quietly(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-late");
    let config = config(&ground);
    let [shut, good, other] = ["shut", "good", "other"].map(|it| ground.folders.0.data.join(it));
    close_folder(&shut, 0o555);
    let mut desk = start(ground, config, cx);
    desk.open_at(Row::SaveTo).keys("tab");
    let (open, gate) = oneshot::channel();
    desk.held.borrow_mut().insert(shut.clone(), gate);
    desk.pick(&shut);
    desk.pick(&good);
    let end = Instant::now() + PATIENCE;
    while desk.settings().save_to.as_ref() != Some(&good) {
        assert!(Instant::now() < end, "timed out waiting for the second");
        desk.screen.a_while();
    }
    open.send(()).unwrap();
    desk.until_set("both answers", |now| now.save_to.as_ref() == Some(&good));
    assert_eq!(desk.pane().unwrap().error(Row::SaveTo), None);

    let (open, gate) = oneshot::channel();
    desk.held.borrow_mut().insert(other.clone(), gate);
    desk.pick(&other);
    desk.pick(&shut);
    desk.screen.a_while();
    open.send(()).unwrap();
    desk.until_set("the first", |now| now.save_to.as_ref() == Some(&other));
    close_folder(&shut, 0o755);
}

/// The banner's button chooses the same folder as the settings do, and what
/// was chosen last counts, whichever window it was in.
#[cfg(unix)]
#[gpui::test]
fn a_folder_chosen_in_the_banner_is_newer_than_one_that_is_looked_at(cx: &mut TestAppContext) {
    let ground = Ground::new("folders-banner-last");
    let config = config(&ground);
    let downloads = ground.folders.0.downloads.clone();
    let [one, two, three] = ["one", "two", "three"].map(|it| ground.folders.0.data.join(it));
    close_folder(&downloads, 0o555);
    let mut desk = start(ground, config, cx);
    let id = desk.add("/first.bin", 3000);
    desk.until_failed(id);
    desk.until_blocked(Some(&downloads));

    let (open, gate) = oneshot::channel();
    desk.held.borrow_mut().insert(one.clone(), gate);
    desk.open_at(Row::SaveTo).keys("tab");
    desk.pick(&one);
    desk.picks.replace(Some(two.clone()));
    desk.screen.press_banner();
    desk.screen.until("the second", |view| view.folder == two);
    open.send(()).unwrap();
    desk.until_set("both answers", |now| now.save_to.as_ref() == Some(&two));
    desk.screen.a_while();
    assert_eq!(desk.settings().save_to.as_ref(), Some(&two));
    let pane = desk.pane().unwrap();
    assert_eq!(pane.values().unwrap().save_to.as_ref(), Some(&two));
    assert_eq!(pane.error(Row::SaveTo), None);

    // And the settings again after the banner.
    desk.pick(&three);
    desk.until_set("the last", |now| now.save_to.as_ref() == Some(&three));
    close_folder(&downloads, 0o755);
}
