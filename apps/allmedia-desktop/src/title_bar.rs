//! The look of what the system draws for the app: the title bar and its own
//! panels, such as the one that picks a folder. They have the system's
//! colours, also when the app's theme is another one. gpui 0.2.2 has no call
//! to change that. Only macOS has one for the whole app.

use std::rc::Rc;

use gpui::{App, Global, WindowAppearance};

use crate::theme::ThemeChoice;

/// Gives the title bar and the panels this look, or the system's own for
/// `None`. The app has it from its start, and a test one that takes notes.
/// Without it nothing happens.
pub(crate) struct SystemLook(pub(crate) Rc<dyn Fn(Option<WindowAppearance>)>);

impl Global for SystemLook {}

impl SystemLook {
    pub(crate) fn new() -> Self {
        Self(Rc::new(set))
    }
}

/// Has them follow the theme: the one that is forced, or the system's.
pub(crate) fn follow(choice: ThemeChoice, cx: &mut App) {
    let Some(SystemLook(set)) = cx.try_global() else {
        return;
    };
    let set = set.clone();
    let look = match choice {
        ThemeChoice::System => None,
        ThemeChoice::Light => Some(WindowAppearance::Light),
        ThemeChoice::Dark => Some(WindowAppearance::Dark),
    };
    if cx.windows().is_empty() {
        set(look);
    } else {
        // From inside this call the system tells each window of its new look,
        // and gpui loses that while the app is in use, as it is here.
        cx.spawn(async move |_| set(look)).detach();
    }
}

#[cfg(target_os = "macos")]
fn set(look: Option<WindowAppearance>) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAppearance, NSAppearanceName, NSApplication};

    // gpui runs the app on the main thread.
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    // These are the names that AppKit's constants have. The constants
    // themselves can't be read without `unsafe`.
    let look = look.and_then(|look| {
        let name = match look {
            WindowAppearance::Light | WindowAppearance::VibrantLight => "NSAppearanceNameAqua",
            WindowAppearance::Dark | WindowAppearance::VibrantDark => "NSAppearanceNameDarkAqua",
        };
        NSAppearance::appearanceNamed(&NSAppearanceName::from_str(name))
    });
    NSApplication::sharedApplication(main_thread).setAppearance(look.as_deref());
}

/// The title bars of the other systems keep the system's colours.
#[cfg(not(target_os = "macos"))]
fn set(_: Option<WindowAppearance>) {}

#[cfg(test)]
pub(crate) mod tests {
    use std::{cell::RefCell, env, fs, process, process::Command};

    use allmedia_core::{
        Settings,
        settings::{Change, ThemeChoice as Chosen},
    };
    use gpui::{Empty, TestAppContext, prelude::*};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::{Start, paths::Paths, settings_window::follow_look, testing::Folders};

    type Looks = Rc<RefCell<Vec<Option<WindowAppearance>>>>;

    /// Notes the looks that are asked for, in place of the system.
    pub(crate) fn take_notes(cx: &mut App) -> Looks {
        let looks = Looks::default();
        let notes = looks.clone();
        cx.set_global(SystemLook(Rc::new(move |look| {
            notes.borrow_mut().push(look);
        })));
        looks
    }

    #[gpui::test]
    fn a_theme_that_is_forced_is_the_look_of_the_title_bar(cx: &mut TestAppContext) {
        let (light, dark) = (WindowAppearance::Light, WindowAppearance::Dark);
        for (forced, chosen, look) in [
            (ThemeChoice::System, Chosen::System, None),
            (ThemeChoice::System, Chosen::Light, Some(light)),
            (ThemeChoice::System, Chosen::Dark, Some(dark)),
            // The environment has the last word.
            (ThemeChoice::Light, Chosen::System, Some(light)),
            (ThemeChoice::Light, Chosen::Dark, Some(light)),
            (ThemeChoice::Dark, Chosen::Light, Some(dark)),
        ] {
            let mut now = Settings::default();
            now.apply(Change::Theme(chosen)).unwrap();
            let looks = cx.update(|cx| {
                let looks = take_notes(cx);
                follow_look(&now, forced, cx);
                looks
            });
            // At once, for the first window to open with it.
            assert_eq!(*looks.borrow(), [look], "{forced:?} {chosen:?}");
        }
    }

    /// With a window the system calls gpui back from inside the call.
    #[gpui::test]
    fn the_app_is_not_in_use_while_a_window_changes_its_look(cx: &mut TestAppContext) {
        cx.add_window(|_, _| Page);
        let is_free: Rc<RefCell<Vec<bool>>> = Rc::default();
        cx.update(|cx| {
            let (free, app) = (is_free.clone(), cx.to_async());
            cx.set_global(SystemLook(Rc::new(move |_| {
                free.borrow_mut().push(app.update(|_| ()).is_ok());
            })));
            follow(ThemeChoice::Dark, cx);
        });
        cx.run_until_parked();
        assert_eq!(*is_free.borrow(), [true]);
    }

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
            Empty
        }
    }

    const ROLE: &str = "ALLMEDIA_DESKTOP_TEST_LOOKS";

    /// A start of the app in a process of its own, for the test below. On its
    /// own it does nothing.
    #[test]
    #[ignore = "a part of another test, which starts it itself"]
    fn role() {
        if env::var_os(ROLE).is_none() {
            return;
        }
        let paths = Paths::detect();
        let start = Start::new(&paths, Vec::new()).unwrap();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let looks = cx.update(|cx| {
            let looks = take_notes(cx);
            start.open(unbounded_channel().1, &paths, cx);
            looks
        });
        cx.run_until_parked();
        println!(
            "looks: {:?}, windows: {}",
            looks.borrow(),
            cx.windows().len()
        );
        // Quitting a start that failed is an error.
        process::exit(0);
    }

    #[test]
    fn the_window_of_a_start_that_failed_has_the_look_too() {
        let folders = Folders::new("title-bar");
        fs::write(
            folders.0.data.join("downloads.sqlite3"),
            "this is no download list ".repeat(400),
        )
        .unwrap();
        for (theme, look) in [
            ("light", "[Some(Light)]"),
            ("dark", "[Some(Dark)]"),
            ("", "[None]"),
        ] {
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", "title_bar::tests::role", "--ignored"])
                .arg("--nocapture")
                .env(ROLE, "1")
                .env(ThemeChoice::ENV, theme)
                .env("ALLMEDIA_DATA_DIR", &folders.0.data)
                .env("ALLMEDIA_DOWNLOAD_DIR", &folders.0.downloads)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            let expected = format!("looks: {look}, windows: 1");
            assert!(said.contains(&expected), "{theme:?}: {said}{output:?}");
        }
    }
}
