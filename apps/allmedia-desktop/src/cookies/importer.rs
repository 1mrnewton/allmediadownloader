//! The way from "Import cookies…" to cookies that are saved: the picker, a
//! look into the file, the dialog. Each window has its own, draws the dialog
//! over everything else, and shows what went wrong in its own place.

use allmedia_core::CookiesFrom;
use gpui::{
    AnyWindowHandle, App, AppContext, Context, DismissEvent, Entity, EventEmitter, SharedString,
    Subscription, Task, Window,
};

use super::{
    dialog::{CookieDialog, Taken},
    offer::Offer,
    saved::Cookies,
    wanted::Wanted,
    words::{self, Place},
};
use crate::settings::{PathKind, PickPath};

/// Why nothing was imported, in a sentence for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotImported(pub(crate) SharedString);

pub(crate) struct Importer {
    cookies: Entity<Cookies>,
    place: Place,
    /// The picker is open, or the core reads what was picked.
    working: Option<Task<()>>,
    asking: Option<Asking>,
}

struct Asking {
    dialog: Entity<CookieDialog>,
    _events: [Subscription; 2],
}

impl EventEmitter<NotImported> for Importer {}

impl Importer {
    pub(crate) fn new(cookies: Entity<Cookies>, place: Place, cx: &mut Context<Self>) -> Self {
        let this = cx.weak_entity();
        cookies.update(cx, |cookies, _| cookies.add_importer(this));
        Self {
            cookies,
            place,
            working: None,
            asking: None,
        }
    }

    /// Whether the dialog is open.
    pub(crate) fn is_open(&self) -> bool {
        self.asking.is_some()
    }

    /// Whether the picker is open, or its file is being read.
    pub(crate) fn is_working(&self) -> bool {
        self.working.is_some()
    }

    /// Lets go of what is asked in the window, because that goes. Nobody waits
    /// for the picker any more, and the dialog is gone without an import. One
    /// that was confirmed is with [`Cookies`], and goes on.
    pub(crate) fn leave_window(&mut self, cx: &mut Context<Self>) {
        let Self {
            cookies: _,
            place: _,
            working,
            asking,
        } = self;
        (*working, *asking) = (None, None);
        cx.notify();
    }

    pub(super) fn is_busy(&self) -> bool {
        self.is_open() || self.is_working()
    }

    pub(crate) fn dialog(&self) -> Option<impl gpui::IntoElement + use<>> {
        self.asking.as_ref().map(|asking| asking.dialog.clone())
    }

    /// Has the user pick a file, and asks about what is in it. `wanted` is
    /// the site it is for, when it is for one.
    pub(crate) fn pick_file(
        &mut self,
        wanted: Option<Wanted>,
        pick_path: &PickPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        let picked = pick_path(PathKind::Cookies, window, cx);
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let from = picked.await.map(CookiesFrom::File);
            let _ = this.update_in(cx, |this, window, cx| {
                this.working = None;
                if let Some(from) = from {
                    this.look_into_file(from, wanted, window, cx);
                }
            });
        }));
    }

    /// Asks about cookies that did not come out of a file: `json` is what the
    /// browser extension sent for the site of `host`, because the user has
    /// asked it to. `bring` has the window for the dialog, and is called only
    /// if there is something to ask. `answer` hears once that the dialog is
    /// open, or why there is none. That is not said here as well: the user
    /// looks at the browser.
    pub(crate) fn hand_over(
        &mut self,
        json: Vec<u8>,
        host: String,
        bring: impl FnOnce(&mut App) -> Option<AnyWindowHandle> + 'static,
        answer: impl FnOnce(Result<(), &'static str>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        if self.is_busy() || self.cookies.read(cx).is_busy_elsewhere(&this, cx) {
            answer(Err(words::ONE_AT_A_TIME));
            return;
        }
        let from = CookiesFrom::Extension(json);
        let read = self.cookies.read(cx).look_into(from.clone(), cx);
        self.working = Some(cx.spawn(async move |this, cx| {
            // An error has been logged, and its words are about a file.
            let offer = read.await.ok();
            let offer = offer.and_then(|read| Offer::handed_over(from, read, &host));
            // It counts as busy until the dialog is there: no sheet opens in
            // front of it in a window that is new.
            let opened = match offer {
                Some(offer) => {
                    let asked = cx.update(|cx| {
                        let ask = |_, window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| this.ask(offer, window, cx))
                        };
                        bring(cx)?.update(cx, ask).ok()?.ok()
                    });
                    asked.ok().flatten().ok_or(words::NO_WINDOW)
                }
                None => Err(words::NOTHING_HANDED_OVER),
            };
            let _ = this.update(cx, |this, _| this.working = None);
            answer(opened);
        }));
    }

    fn look_into_file(
        &mut self,
        from: CookiesFrom,
        wanted: Option<Wanted>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = self.cookies.read(cx).look_into(from.clone(), cx);
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.working = None;
                match read.and_then(|read| Offer::of_file(from, read, wanted.as_ref())) {
                    Ok(offer) => this.ask(offer, window, cx),
                    Err(why) => cx.emit(NotImported(why)),
                }
            });
        }));
    }

    fn ask(&mut self, offer: Offer, window: &mut Window, cx: &mut Context<Self>) {
        let (from, cookies) = (offer.from.clone(), self.cookies.clone());
        let place = self.place;
        let dialog = cx.new(|cx| CookieDialog::open(offer, place, cookies, window, cx));
        let events = [
            cx.subscribe(&dialog, move |this, _, Taken(site), cx| {
                this.import(from.clone(), site.clone(), cx);
            }),
            cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
                this.asking = None;
                cx.notify();
            }),
        ];
        self.asking = Some(Asking {
            dialog,
            _events: events,
        });
        cx.notify();
    }

    fn import(&mut self, from: CookiesFrom, site: String, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let failed = move |why, cx: &mut gpui::App| {
            // Its window may have been closed since.
            let _ = this.update(cx, |_, cx| cx.emit(NotImported(why)));
        };
        self.cookies
            .update(cx, |cookies, cx| cookies.import(from, site, failed, cx));
    }

    /// All that can be read in the dialog, while there is one.
    #[cfg(test)]
    pub(crate) fn texts(&self, cx: &gpui::App) -> Option<Vec<String>> {
        Some(self.asking()?.read(cx).texts(cx))
    }

    /// The dialog, for a look inside.
    #[cfg(test)]
    pub(super) fn asking(&self) -> Option<&Entity<CookieDialog>> {
        self.asking.as_ref().map(|asking| &asking.dialog)
    }
}
