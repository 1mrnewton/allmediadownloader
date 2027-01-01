//! The report of a crash in the main window, and how a run of the app ends
//! seen from the next one. What crashes, or says that it did not, is a process
//! of its own: this program, which starts itself again in one of the
//! [`role`]s. It has the app's own start and its window, without a screen.

use std::{
    cell::RefCell,
    env, fs,
    panic::catch_unwind,
    process::{self, Command, Stdio},
};

use allmedia_log::crash::unseen;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::{
    Quit, REPOSITORY, Start,
    crash::tests::{leave_report, message},
};

// ---- in the window ----------------------------------------------------------

impl Screen<'_> {
    /// Offers the report of a crash, as a start does. Returns the links that
    /// are opened from it.
    pub(super) fn offer_report(&mut self, of: &str) -> Rc<RefCell<Vec<String>>> {
        let data = &self.folders.0.data;
        leave_report(data, 1, "yes", of);
        let report = unseen(data.join("crashes")).remove(0);
        let links: Rc<RefCell<Vec<String>>> = Rc::default();
        let open_link = {
            let links = links.clone();
            Rc::new(move |link: &str, _: &mut gpui::App| links.borrow_mut().push(link.into()))
        };
        self.view.update_in(self.cx, |view, window, cx| {
            view.offer_report(report, open_link, window, cx);
        });
        self.cx.run_until_parked();
        links
    }

    pub(super) fn offers_report(&mut self) -> bool {
        self.read(|view| view.crashed.is_some())
    }
}

#[gpui::test]
fn the_dialog_about_a_crash_covers_the_window(cx: &mut TestAppContext) {
    let mut screen = open("crashed-covers", cx);
    screen.show("a.zip", JobState::Paused);
    let links = screen.offer_report("x");
    assert!(screen.offers_report() && !screen.field_has_focus());
    // Nothing behind it takes a key or a click.
    let filter = screen.read(|view| view.filter);
    screen.keys("secondary-2 secondary-l backspace");
    screen.press("row a.zip", MouseButton::Right);
    assert!(!screen.has_menu() && screen.asks().is_none());
    assert!(screen.read(|view| view.filter) == filter);
    assert!(!screen.field_has_focus());

    screen.click("copy");
    assert_eq!(screen.told(), ["Report copied."]);
    assert!(screen.offers_report());
    screen.click("issue");
    assert!(!screen.offers_report() && screen.field_has_focus());
    assert_eq!(links.borrow().len(), 1);
    assert!(links.borrow()[0].starts_with(REPOSITORY));
    screen.keys("secondary-2");
    assert!(screen.read(|view| view.filter) != filter);
}

// ---- from one run to the next -----------------------------------------------

const ROLE: &str = "ALLMEDIA_DESKTOP_TEST_ROLE";
/// Stands before what a role has to say.
const SAYS: &str = "says: ";

/// How a run of the app ends.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// "Quit" in the menu.
    Quit,
    /// The window's close button.
    Close,
    /// The Dock, or logging out.
    System,
    /// A panic that nobody catches.
    Crash,
    /// The process is gone without a word.
    Kill,
}

const ENDS: [End; 5] = [End::Quit, End::Close, End::System, End::Crash, End::Kill];

/// Starts the app over these folders in a process of its own, has it end like
/// this, and returns the message of the report it offered.
fn run(folders: &Folders, end: End) -> Option<String> {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "view::tests::crashed::role", "--ignored"])
        .arg("--nocapture")
        .env(ROLE, format!("{end:?}"))
        .env("ALLMEDIA_DATA_DIR", &folders.0.data)
        .env("ALLMEDIA_DOWNLOAD_DIR", &folders.0.downloads)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + PATIENCE;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("a run that should end with {end:?} goes on");
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8(output.stdout).unwrap();
    // The harness may have written on the same line.
    let mut said = out.lines().filter_map(|line| line.split_once(SAYS));
    let Some((_, said)) = said.next() else {
        panic!("{end:?}: {out}{}", String::from_utf8_lossy(&output.stderr));
    };
    (said != "nothing").then(|| said.to_owned())
}

/// What other tests run in a process of its own. On its own it does nothing.
#[test]
#[ignore = "a part of other tests, which start it themselves"]
fn role() {
    let Ok(role) = env::var(ROLE) else {
        return;
    };
    let end = ENDS.into_iter().find(|end| format!("{end:?}") == role);
    let end = end.unwrap();
    let paths = crate::paths::Paths::detect();
    let start = Start::new(&paths, Vec::new()).unwrap();
    let mut cx = TestAppContext::single();
    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_global(ReduceMotion(true));
        start.open(unbounded_channel().1, &paths, cx);
    });
    cx.run_until_parked();
    let window = cx.windows().remove(0);
    let Some(main) = window.downcast::<MainView>() else {
        println!("{SAYS}failed");
        // It ends the process.
        cx.quit();
        unreachable!("a failed start has its own exit code");
    };
    let shown = main.read_with(&cx, |view, cx| {
        let dialog = view.crashed.as_ref()?.dialog.read(cx);
        Some(message(dialog.report().text()).to_owned())
    });
    println!("{SAYS}{}", shown.unwrap().as_deref().unwrap_or("nothing"));
    match end {
        End::Quit => window
            .update(&mut cx, |_, window, cx| {
                window.dispatch_action(Box::new(Quit), cx);
            })
            .unwrap(),
        End::Close => {
            // gpui closes the window only if it is told to.
            assert!(!VisualTestContext::from_window(window, &cx).simulate_close());
        }
        End::System => {}
        End::Crash => {
            // The harness would catch it. The hook has written the report by
            // then, and an abort would leave a report of the system's behind.
            let _ = catch_unwind(|| panic!("a crash of this run"));
            process::exit(3);
        }
        End::Kill => process::exit(4),
    }
    cx.run_until_parked();
    // The test's platform does not come back with this by itself.
    cx.quit();
}

/// The names of what is in the folder of the crash reports.
fn left(folders: &Folders) -> Vec<String> {
    let files = fs::read_dir(folders.0.data.join("crashes")).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    names.collect()
}

fn log(folders: &Folders) -> String {
    fs::read_to_string(folders.0.data.join("logs/allmedia.log")).unwrap()
}

#[test]
fn a_run_that_ends_as_it_should_leaves_nothing() {
    for end in [End::Quit, End::Close, End::System] {
        let folders = Folders::new(&format!("crashed-{end:?}"));
        for _ in 0..2 {
            assert_eq!(run(&folders, end), None);
            assert!(left(&folders).is_empty(), "{end:?}: {:?}", left(&folders));
        }
        assert!(!log(&folders).contains("the last run"), "{end:?}");
    }
}

#[test]
fn a_crash_is_offered_at_the_next_start_and_not_again() {
    let folders = Folders::new("crashed-once");
    assert_eq!(run(&folders, End::Crash), None);
    assert!(!log(&folders).contains("crash-"));
    // This run is ended while the dialog is open.
    assert_eq!(
        run(&folders, End::Quit).as_deref(),
        Some("a crash of this run")
    );
    let files = left(&folders);
    let [file] = files.as_slice() else {
        panic!("one report, not {files:?}");
    };
    assert!(!file.contains("-new"));
    // The log names the file, as it was and as it is now.
    let log = log(&folders);
    assert!(log.contains(&file.replace(".txt", "-new.txt")), "{log}");
    assert!(log.contains(file), "{log}");
    assert_eq!(run(&folders, End::Quit), None);
}

#[test]
fn an_app_that_crashes_while_it_shows_a_report_starts_without_it() {
    let folders = Folders::new("crashed-again");
    leave_report(&folders.0.data, 1, "yes", "the first");
    assert_eq!(run(&folders, End::Kill).as_deref(), Some("the first"));
    assert_eq!(run(&folders, End::Quit), None);
}

#[test]
fn an_app_that_was_killed_bothers_nobody() {
    let folders = Folders::new("crashed-killed");
    assert_eq!(run(&folders, End::Kill), None);
    assert_eq!(run(&folders, End::Quit), None);
    assert!(left(&folders).is_empty());
    assert!(log(&folders).contains("the last run was ended from outside"));
}

#[test]
fn a_start_that_fails_is_no_crash_and_shows_no_report() {
    let folders = Folders::new("crashed-failed");
    let list = folders.0.data.join("downloads.sqlite3");
    fs::write(&list, "this is no download list ".repeat(400)).unwrap();
    assert_eq!(run(&folders, End::Quit).as_deref(), Some("failed"));
    assert!(left(&folders).is_empty(), "{:?}", left(&folders));
    // Nobody has seen this one, so the next start that works shows it.
    leave_report(&folders.0.data, 1, "yes", "before");
    assert_eq!(run(&folders, End::Quit).as_deref(), Some("failed"));
    fs::remove_file(&list).unwrap();
    assert_eq!(run(&folders, End::Quit).as_deref(), Some("before"));
    assert_eq!(run(&folders, End::Quit), None);
}

/// Links hold logins, saved headers hold cookies, and the log and the reports
/// say what was downloaded.
#[cfg(unix)]
#[test]
fn what_a_run_keeps_can_be_opened_by_its_user_only() {
    use std::{os::unix::fs::PermissionsExt, path::Path};

    fn look(path: &Path, seen: &mut Vec<String>) {
        let about = fs::symlink_metadata(path).unwrap();
        let wanted = if about.is_dir() { 0o700 } else { 0o600 };
        let mode = about.permissions().mode() & 0o777;
        assert_eq!(mode, wanted, "{} has {mode:o}", path.display());
        seen.push(path.file_name().unwrap().to_str().unwrap().to_owned());
        if about.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                look(&entry.unwrap().path(), seen);
            }
        }
    }

    let folders = Folders::new("crashed-private");
    // The app makes it.
    fs::remove_dir(&folders.0.data).unwrap();
    assert_eq!(run(&folders, End::Crash), None);
    let mut seen = Vec::new();
    look(&folders.0.data, &mut seen);
    for name in ["ipc", "allmedia.log", "crashes", "downloads.sqlite3"] {
        assert!(seen.iter().any(|seen| seen == name), "{name}: {seen:?}");
    }
    assert!(seen.iter().any(|name| name.starts_with("crash-")));
}
