//! Notifications shown by the system the program runs on.

use std::{fmt, sync::Arc};

use crate::{App, Note, Shows, Unavailable};

type Clicked = Arc<dyn Fn() + Send + Sync>;

/// The notifications of this system.
///
/// - **macOS** shows them only for a program in an app bundle, with the name
///   and the icon of the bundle. The first one makes it ask the user whether
///   the app may show any, and [`show`](Shows::show) returns after the answer.
/// - **Windows** shows them under the name and the icon that belong to the
///   app's id (`AppUserModelID`). A shortcut in the Start menu with that id is
///   needed, which an installer makes.
/// - **Linux** needs a notification server on the session's D-Bus, which every
///   large desktop has. The icon is the one installed under the app's id.
pub struct System {
    app: App,
    clicked: Option<Clicked>,
}

impl System {
    pub fn new(app: App) -> Self {
        Self { app, clicked: None }
    }

    /// `clicked` is called when the user clicks a notification, on a thread of
    /// its own. It is meant to bring the app's window to the front.
    ///
    /// Not on macOS, where a click opens the app without its help. On Linux
    /// some servers don't report clicks. On Windows a click counts while the
    /// notification is on screen, and not later in the notification centre.
    #[must_use]
    pub fn on_click(mut self, clicked: impl Fn() + Send + Sync + 'static) -> Self {
        self.clicked = Some(Arc::new(clicked));
        self
    }
}

impl fmt::Debug for System {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("System")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

impl Shows for System {
    fn show(&self, note: Note) -> Result<(), Unavailable> {
        os::show(&note, self.app, self.clicked.as_ref())
    }
}

fn failed(error: notify_rust::error::Error) -> Unavailable {
    Unavailable::System(error.to_string())
}

#[cfg(target_os = "macos")]
mod os {
    use std::{env, path::Path};

    use notify_rust::Notification;

    use super::{App, Clicked, Note, Unavailable, failed};

    /// The name and the icon are the bundle's, and a click opens the app: both
    /// are the system's work. Hearing of clicks would take a question every half
    /// second for as long as the notification lies in the notification centre.
    pub(super) fn show(
        note: &Note,
        _app: App,
        _clicked: Option<&Clicked>,
    ) -> Result<(), Unavailable> {
        // Outside a bundle the notification centre ends the program, so nothing
        // of it may be touched before this. A bare program can have an
        // identifier of its own, hence the look at its place.
        let bundled = env::current_exe().is_ok_and(|program| in_bundle(&program));
        if !bundled || notify_rust::check_bundle().is_err() {
            return Err(Unavailable::NoBundle);
        }
        // Asks the user the first time and gives the answer from then on, also
        // after it was changed in the system's settings.
        match notify_rust::request_auth_blocking() {
            Ok(true) => {}
            Ok(false) => return Err(Unavailable::NotAllowed),
            Err(error) => return Err(Unavailable::System(error.to_string())),
        }
        let mut shown = Notification::new();
        shown.summary(note.title()).body(note.body());
        shown.show().map(drop).map_err(failed)
    }

    /// Whether this is the place of a program in an app: `X.app/Contents/MacOS`.
    fn in_bundle(program: &Path) -> bool {
        let app = program
            .parent()
            .filter(|folder| folder.ends_with("Contents/MacOS"))
            .and_then(|folder| folder.ancestors().nth(2));
        app.is_some_and(|app| app.extension().is_some_and(|end| end == "app"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn programs_in_a_bundle_and_others() {
            for program in [
                "/Applications/All Media Downloader.app/Contents/MacOS/allmedia",
                "/a/b/X.app/Contents/MacOS/x",
            ] {
                assert!(in_bundle(Path::new(program)), "{program}");
            }
            for program in [
                "/usr/local/bin/amd",
                "/a/target/debug/allmedia",
                "/a/X.app/Contents/Resources/x",
                "/a/X/Contents/MacOS/x",
                "/a/X.app/x",
                "/Contents/MacOS/x",
                "x",
                "/",
            ] {
                assert!(!in_bundle(Path::new(program)), "{program}");
            }
        }

        /// The tests run without a bundle: nothing of the notification centre is
        /// touched, and nobody is asked.
        #[test]
        fn without_a_bundle_it_says_so() {
            let app = App {
                name: "Test",
                id: "invalid.test",
            };
            let shown = show(&Note::new("a.zip", "Finished"), app, None);
            assert_eq!(shown, Err(Unavailable::NoBundle));
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod os {
    use notify_rust::{Hint, Notification};

    use super::{App, Clicked, Note, Unavailable, click, failed};
    use crate::text;

    pub(super) fn show(
        note: &Note,
        app: App,
        clicked: Option<&Clicked>,
    ) -> Result<(), Unavailable> {
        // A server that reads markup in the body says so. One that does not
        // would show the escapes, and one that can't be asked may read it.
        let markup = notify_rust::get_capabilities()
            .map_or(true, |can| can.iter().any(|what| what == "body-markup"));
        let body = if markup {
            text::escape(note.body())
        } else {
            note.body().to_owned()
        };
        let mut shown = Notification::new();
        shown
            .appname(app.name)
            .icon(app.id)
            .hint(Hint::DesktopEntry(app.id.to_owned()))
            .summary(note.title())
            .body(&body);
        let click = clicked.and_then(click::Click::expect);
        if click.is_some() {
            // The action of a click on the notification itself.
            shown.action("default", "Open");
        }
        let handle = shown.show().map_err(failed)?;
        if let Some(click) = click {
            click.wait(handle);
        }
        Ok(())
    }
}

#[cfg(windows)]
mod os {
    use notify_rust::Notification;

    use super::{App, Clicked, Note, Unavailable, click, failed};

    pub(super) fn show(
        note: &Note,
        app: App,
        clicked: Option<&Clicked>,
    ) -> Result<(), Unavailable> {
        let mut shown = Notification::new();
        shown
            .appname(app.name)
            .app_id(app.id)
            .summary(note.title())
            .body(note.body());
        let handle = shown.show().map_err(failed)?;
        if let Some(click) = clicked.and_then(click::Click::expect) {
            click.wait(handle);
        }
        Ok(())
    }
}

/// Waiting for a click: where the system reports one, it does so to a thread
/// that waits for as long as the notification is there.
#[cfg(not(target_os = "macos"))]
mod click {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    use notify_rust::{NotificationHandle, NotificationResponse};

    use super::Clicked;

    /// So many notifications can be clicked at a time. Some desktops keep them
    /// for days, and each one costs a thread and a connection.
    const MOST: usize = 16;

    static WAITING: AtomicUsize = AtomicUsize::new(0);

    /// The place of one notification among the [`MOST`]. Dropping it gives the
    /// place back.
    pub(super) struct Click {
        clicked: Clicked,
    }

    impl Click {
        /// `None` if there is no place left.
        pub(super) fn expect(clicked: &Clicked) -> Option<Self> {
            let place = |waiting| (waiting < MOST).then_some(waiting + 1);
            WAITING
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, place)
                .ok()?;
            Some(Self {
                clicked: Arc::clone(clicked),
            })
        }

        pub(super) fn wait(self, handle: NotificationHandle) {
            let wait = move || {
                let answered = handle.wait_for_response(|response: &NotificationResponse| {
                    if response.is_default_action() {
                        (self.clicked)();
                    }
                });
                if let Err(error) = answered {
                    tracing::debug!(%error, "couldn't wait for a click");
                }
            };
            let thread = thread::Builder::new().name("allmedia-click".to_owned());
            if let Err(error) = thread.spawn(wait) {
                tracing::debug!(%error, "couldn't start waiting for a click");
            }
        }
    }

    impl Drop for Click {
        fn drop(&mut self) {
            WAITING.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
