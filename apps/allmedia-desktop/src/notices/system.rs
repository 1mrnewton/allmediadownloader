//! What the system is asked for when downloads end. The tests put something
//! else in its place, and can't do otherwise: [`OfSystem`] needs a [`Leave`],
//! and there is none in a test build.

use std::{
    any::Any,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use allmedia_notify::{Awake, Note, Notifier, Shows, Unavailable};
use gpui::{App, AppContext, Task};
use tokio::sync::mpsc;

use super::power::{self, End};
use crate::{APP_ID, APP_NAME, tray};

/// The app, as the notifications name it.
const APP: allmedia_notify::App = allmedia_notify::App {
    name: APP_NAME,
    id: APP_ID,
};

pub(crate) trait System {
    /// Shows a notification, without waiting until it is there.
    fn show(&self, note: Note);

    /// What came of the last notification that the system has answered to.
    fn answer(&self) -> Option<Result<(), Unavailable>>;

    /// Keeps the computer from going to sleep by itself, until this is dropped.
    /// The screen may turn off.
    fn stay_awake(&self) -> Box<dyn Any>;

    /// Opens a file with the app that the system has for it.
    fn open(&self, file: &Path, cx: &mut App);

    /// Shows a file in its folder.
    fn reveal(&self, file: &Path, cx: &mut App);

    /// Puts the computer to sleep or shuts it down. The error is what the
    /// system says.
    fn end(&self, end: End, cx: &mut App) -> Task<Result<(), String>>;

    /// Whether the app is the active one, on a system where that is all that
    /// a click on a notification does.
    fn is_active(&self) -> Option<bool>;
}

/// The leave to ask the real system. Whoever does it holds one.
///
/// In a test build this is a type without a value. So nobody can have one, and
/// what asks for one can't be called: the compiler sees to that, and no test
/// has to try it.
#[cfg(not(test))]
#[derive(Clone, Copy)]
pub(super) struct Leave(());
#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum Leave {}

impl Leave {
    #[cfg(not(test))]
    fn of_this_build() -> Option<Self> {
        Some(Self(()))
    }

    #[cfg(test)]
    fn of_this_build() -> Option<Self> {
        None
    }
}

type Answer = Option<Result<(), Unavailable>>;

/// The system that the app runs on.
pub(crate) struct OfSystem {
    notifier: Notifier,
    answer: Arc<Mutex<Answer>>,
    awake: Awake,
    leave: Leave,
}

impl OfSystem {
    /// `None` in a test build.
    pub(crate) fn here(cx: &mut App) -> Option<Self> {
        let leave = Leave::of_this_build()?;
        let (clicked, mut clicks) = mpsc::unbounded_channel();
        // The notification calls from a thread of its own.
        let shown = allmedia_notify::System::new(APP).on_click(move || {
            // The app has ended if nobody listens.
            let _ = clicked.send(());
        });
        cx.spawn(async move |cx| {
            while clicks.recv().await.is_some() {
                if cx.update(|cx| tray::show(cx).is_some()).is_err() {
                    return;
                }
            }
        })
        .detach();
        let answer = Arc::<Mutex<Answer>>::default();
        let notifier = Notifier::start({
            let answer = answer.clone();
            move |note| {
                let shown = shown.show(note);
                let mut answer = answer.lock().unwrap_or_else(PoisonError::into_inner);
                *answer = Some(shown.clone());
                shown
            }
        });
        Some(Self {
            notifier,
            answer,
            awake: Awake::new(APP),
            leave,
        })
    }
}

impl System for OfSystem {
    fn show(&self, note: Note) {
        self.notifier.show(note);
    }

    fn answer(&self) -> Option<Result<(), Unavailable>> {
        self.answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn stay_awake(&self) -> Box<dyn Any> {
        // The system shows this where it lists what keeps it awake.
        Box::new(self.awake.hold("Downloading"))
    }

    fn open(&self, file: &Path, cx: &mut App) {
        cx.open_with_system(file);
    }

    fn reveal(&self, file: &Path, cx: &mut App) {
        cx.reveal_path(file);
    }

    fn end(&self, end: End, cx: &mut App) -> Task<Result<(), String>> {
        let leave = self.leave;
        cx.background_spawn(async move { power::run(end, leave) })
    }

    #[cfg(target_os = "macos")]
    fn is_active(&self) -> Option<bool> {
        let main = objc2::MainThreadMarker::new()?;
        Some(objc2_app_kit::NSApplication::sharedApplication(main).isActive())
    }

    #[cfg(not(target_os = "macos"))]
    fn is_active(&self) -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    /// No notification can be shown from here, and nothing else of the real
    /// system can be done: there is no value of [`Leave`], and `nobody` would not
    /// compile if there could be one.
    #[test]
    fn nobody_can_ask_the_real_system_in_a_test_build() {
        fn nobody(leave: Leave) -> Infallible {
            match leave {}
        }
        fn of_system(system: OfSystem) -> Infallible {
            nobody(system.leave)
        }
        let _: fn(OfSystem) -> Infallible = of_system;
        // The one place that starts a program for it wants a leave, too.
        let _: fn(End, Leave) -> Result<(), String> = power::run;
        assert!(Leave::of_this_build().is_none());
        assert_eq!(size_of::<Option<Leave>>(), 0, "`Some` needs no room");
    }
}
