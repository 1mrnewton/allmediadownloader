//! The browsers of this computer as the settings show them: which are here,
//! and what is known of the extension in each. What the native host is asked
//! to do goes through here as well.

use gpui::{Context, EventEmitter, Task, prelude::*};

use super::{
    Browser, Extension, Failure, Found, Setup, Standing, WithPath,
    host::{Before, Installed, Stop},
};
use crate::format::Day;

pub(crate) struct List {
    setup: Setup,
    /// `None` until they were looked for.
    found: Option<Vec<Found>>,
    /// Those that the native host is at work for.
    working: Vec<Browser>,
    /// Both end with the list.
    _looking: Task<()>,
    _listening: Task<()>,
}

/// A setup was given up, and could not be undone: the browser may have another
/// entry now than before.
pub(crate) struct NotUndone {
    pub(crate) browser: Browser,
    pub(crate) why: Failure,
}

impl EventEmitter<NotUndone> for List {}

impl List {
    /// Looks for the browsers at once.
    pub(crate) fn new(setup: Setup, cx: &mut Context<Self>) -> Self {
        let machine = setup.machine.clone();
        let found = cx.background_spawn(async move { machine.browsers() });
        let looking = cx.spawn(async move |list, cx| {
            let found = found.await;
            let _ = list.update(cx, |list, cx| {
                list.found = Some(found);
                cx.notify();
            });
        });
        let mut news = setup.heard.news();
        let listening = cx.spawn(async move |list, cx| {
            while news.changed().await.is_ok() {
                if list.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            setup,
            found: None,
            working: Vec::new(),
            _looking: looking,
            _listening: listening,
        }
    }

    /// The browsers that are here. `None` while nobody knows.
    pub(crate) fn found(&self) -> Option<&[Found]> {
        self.found.as_deref()
    }

    pub(crate) fn standing(&self, browser: Browser) -> Standing {
        let heard = &self.setup.heard;
        heard.standing(browser.as_heard(), (self.setup.now)())
    }

    /// The day that it is by the clock of [`Setup`].
    pub(crate) fn today(&self) -> Option<Day> {
        Day::of((self.setup.now)())
    }

    pub(crate) fn is_working(&self, browser: Browser) -> bool {
        self.working.contains(&browser)
    }

    /// Where the extension for this browser is.
    pub(super) fn extension(&self, browser: Browser) -> Extension {
        self.setup.folders.extension(browser)
    }

    /// What shows a folder in the system's file manager.
    pub(super) fn show(&self) -> WithPath {
        self.setup.show.clone()
    }

    /// Lets the extension with this ID talk to the app. Whoever raises `stop`
    /// sees to it that it is undone ([`Self::put_back`]).
    pub(super) fn connect(
        &mut self,
        browser: Browser,
        id: String,
        stop: Stop,
        cx: &mut Context<Self>,
    ) -> Task<Installed> {
        let host = self.setup.host.clone();
        let done = cx.background_spawn(async move { host.install(browser, &id, &stop) });
        self.work(browser, done, cx)
    }

    /// The user has changed their mind while the native host was at it. The
    /// browser gets the entry again that it had before, or none: an extension
    /// that was set up once can still connect, heard or not.
    pub(super) fn put_back(&mut self, browser: Browser, before: Before, cx: &mut Context<Self>) {
        let host = self.setup.host.clone();
        let done = cx.background_spawn(async move { host.put_back(browser, &before) });
        let done = self.work(browser, done, cx);
        cx.spawn(async move |list, cx| {
            if let Err(why) = done.await {
                // Without a window nobody is told. The log has it.
                let _ = list.update(cx, |_, cx| cx.emit(NotUndone { browser, why }));
            }
        })
        .detach();
    }

    /// Lets no extension of it talk to the app any more. The browser counts as not set up then, until it is
    /// heard again.
    pub(crate) fn disconnect(
        &mut self,
        browser: Browser,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), Failure>> {
        let (host, heard) = (self.setup.host.clone(), self.setup.heard.clone());
        let done = cx.background_spawn(async move {
            host.uninstall(browser)?;
            heard.forget(browser.as_heard());
            heard.save();
            Ok(())
        });
        self.work(browser, done, cx)
    }

    /// Knows of the work until it is done.
    fn work<T: 'static>(
        &mut self,
        browser: Browser,
        done: Task<T>,
        cx: &mut Context<Self>,
    ) -> Task<T> {
        self.working.push(browser);
        cx.notify();
        cx.spawn(async move |list, cx| {
            let done = done.await;
            let _ = list.update(cx, |list, cx| {
                if let Some(at) = list.working.iter().position(|it| *it == browser) {
                    list.working.remove(at);
                }
                cx.notify();
            });
            done
        })
    }
}
